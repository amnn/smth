// Copyright (c) Ashok Menon
// SPDX-License-Identifier: Apache-2.0

//! Application model for discovered sessions and derived session candidates.

pub mod agent;
pub(crate) mod checkout;
pub(crate) mod delete;
pub(crate) mod order;
pub(crate) mod picker;
pub(crate) mod serialize;
pub(crate) mod session;
pub(crate) mod tag;

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::future::Future;
use std::io::ErrorKind;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context as _;
use anyhow::bail;
use anyhow::ensure;
use futures::future::join_all;
use futures::future::try_join;
use futures::stream::FuturesUnordered;
use futures::stream::StreamExt as _;
use nucleo::Status;

use crate::cmd::jj;
use crate::cmd::tmux::SessionInfo;
use crate::cmd::tmux::Tmux;
use crate::model::order::Order;
use crate::model::picker::Picker;
use crate::model::serialize::SerializedSession;
use crate::model::session::Base;
use crate::model::session::LiveKind;
use crate::model::session::NewKind;
use crate::model::session::Repo;
use crate::model::session::RepoKind;
use crate::model::session::Session;

/// Application-level model for the session picker.
///
/// This owns the discovered session rows, the collision sets used while deriving candidate rows,
/// and the mapping from repository paths to workspace metadata needed by workspace-aware session
/// construction.
pub struct Model {
    /// Backend owning this discovery's routing and acknowledgement state.
    tmux: Tmux,

    /// Ordering shared by interactive and non-interactive matching.
    pub(crate) order: Order,

    /// Fuzzy finder state for discovered sessions.
    picker: Picker<Session>,

    /// The sessions to fuzzy find over.
    sessions: Vec<Session>,

    /// Selected session, retained even when excluded by the current query.
    pub(crate) selected: Option<Session>,

    /// Checkout aggregates rebuilt with each discovery for deletion counts and targets.
    checkouts: checkout::Index,

    /// Lifecycle state counts across all discovered sessions.
    agents: agent::Summary,

    /// Checkout deletions selected by discovery or explicit override, with affected session counts.
    delete: Option<delete::Model>,

    /// Names of live tmux sessions, used to disambiguate candidate session names.
    seen_tmux_names: BTreeSet<String>,

    /// Workspaces found, identified by their root (default) path and workspace name. Used to
    /// disambiguate the creation of new workspaces.
    seen_workspaces: BTreeMap<PathBuf, BTreeSet<String>>,

    /// Mapping from a repository path to optional workspace metadata.
    ///
    /// A present `None` value means workspace discovery succeeded for this path, but no workspace
    /// root was recorded for it.
    workspaces: BTreeMap<PathBuf, Option<Workspace>>,
}

/// Borrowed model state after a matcher refresh, with selection mutable in place.
pub(crate) struct Snapshot<'a> {
    pub(crate) status: Status,
    pub(crate) matches: &'a nucleo::Snapshot<Session>,
    pub(crate) query: &'a str,
    pub(crate) order: &'a Order,
    pub(crate) agents: &'a agent::Summary,
    pub(crate) delete: Option<&'a delete::Model>,
    pub(crate) selected: &'a mut Option<Session>,
}

/// Workspace metadata for a discovered repository.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Workspace {
    /// Workspace name reported by `jj workspace list` for this repository root.
    ///
    /// `None` represents the default workspace.
    name: Option<String>,
    /// Root path for the default workspace in the same jj repository, when available.
    default: Option<PathBuf>,
}

impl Model {
    /// Construct a model with discovered sessions, a seeded fuzzy query, and initial ordering.
    ///
    /// `globs` is a list of glob patterns to search for repositories in. `current` is an
    /// optional current repository path. The model will discover workspace information for all the
    /// repositories found between the two. `query` seeds the model's fuzzy picker, and `order`
    /// supplies its initial comparator stack.
    pub async fn new(
        globs: &[String],
        current: Option<&Path>,
        query: String,
        order: Order,
    ) -> anyhow::Result<Self> {
        let ((tmux, sessions), invoking) =
            try_join(Tmux::discover(), Tmux::invoking_session()).await?;

        let mut model = Self {
            tmux,
            order,
            picker: Picker::new(query),
            sessions: Vec::new(),
            selected: None,
            checkouts: checkout::Index::default(),
            agents: BTreeMap::new(),
            delete: None,
            seen_tmux_names: BTreeSet::new(),
            seen_workspaces: BTreeMap::new(),
            workspaces: BTreeMap::new(),
        };

        model.populate(sessions, globs, current).await?;

        if let Some(invoking) = invoking {
            model.selected = model.session_by_name(&invoking).cloned();
        }

        Ok(model)
    }

    /// Delete selected checkouts concurrently, then concurrently close each checkout's discovered
    /// live sessions after its removal.
    ///
    /// All paths must resolve to discovered named workspaces before deletion starts. Override the
    /// discovered selection with `set_deletions` to delete only explicitly requested paths.
    ///
    /// This is deliberately not an `async fn`: it prepares owned targets synchronously, then
    /// returns an `async move` future. The `use<>` bound excludes the `&self` lifetime from the
    /// future's captures, so the app can retain the task in the background while continuing to
    /// access and refresh the model. An `async fn` taking `&self` would retain that borrow for
    /// the lifetime of its future, even if its body only used `self` to prepare owned targets.
    ///
    /// Failures are aggregated across checkouts and session closures. An error can leave a
    /// workspace forgotten, its checkout removed, or only some associated sessions closed.
    pub fn delete(&self) -> impl Future<Output = anyhow::Result<()>> + Send + use<> {
        let targets: anyhow::Result<BTreeMap<_, _>> = self
            .delete
            .iter()
            .flat_map(|delete| delete.paths())
            .map(|path| {
                let workspace = self.workspace_name(path).with_context(|| {
                    format!("'{}' is not a discovered named workspace", path.display())
                })?;
                let names = self.checkouts.live(path).to_owned();
                Ok((path.clone(), (workspace.to_owned(), names)))
            })
            .collect();

        async move {
            let targets = targets?;
            let results = join_all(targets.iter().map(|(path, (workspace, names))| async move {
                // Dissociate the workspace from `jj`'s perspective.
                jj::forget_workspace(path, workspace).await?;

                // Clean up its files
                match tokio::fs::remove_dir_all(path).await {
                    Ok(()) => {}
                    Err(err) if err.kind() == ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(err).with_context(|| {
                            format!("failed to remove repository '{}'", path.display())
                        });
                    }
                }

                // Kill the sessions that were associated with this workspace.
                let failures: Vec<_> = join_all(names.iter().map(|name| Tmux::kill_session(name)))
                    .await
                    .into_iter()
                    .zip(names)
                    .filter_map(|(result, name)| result.err().map(|err| format!("{name}: {err:#}")))
                    .collect();

                ensure!(
                    failures.is_empty(),
                    "failed to close {} of {} sessions:\n{}",
                    failures.len(),
                    names.len(),
                    failures.join("\n")
                );

                Ok(())
            }))
            .await;

            let failures: Vec<_> = results
                .into_iter()
                .zip(targets.keys())
                .filter_map(|(result, path)| {
                    result
                        .err()
                        .map(|err| format!("{}: {err:#}", path.display()))
                })
                .collect();

            ensure!(
                failures.is_empty(),
                "failed to delete {} of {} workspaces:\n{}",
                failures.len(),
                targets.len(),
                failures.join("\n")
            );
            Ok(())
        }
    }

    /// Return the published matches in picker order without advancing the matcher.
    pub fn matches(&self) -> Vec<Session> {
        self.order
            .matches(self.picker.snapshot())
            .into_iter()
            .map(|item| item.data.clone())
            .collect()
    }

    /// Serialize the published matches without advancing the matcher.
    pub fn matches_json(&self) -> Vec<SerializedSession> {
        let sessions = self.matches();
        sessions
            .iter()
            .map(|session| self.serialize_session(session))
            .collect()
    }

    /// Find the next session matching the target in the model's current snapshot, starting from the
    /// selected session (exclusive). Sessions are traversed according to the model's order,
    /// wrapping round if necessary.
    ///
    /// Returns `None` if there are no eligible sessions matching the target (excluding the current
    /// selection).
    pub fn next(&self, target: tag::Target) -> Option<&Session> {
        let matches = self.order.matches(self.picker.snapshot());
        let Some(start) = matches
            .iter()
            .position(|item| Some(item.data) == self.selected.as_ref())
        else {
            return matches
                .into_iter()
                .map(|item| item.data)
                .find(|session| target.matches(session));
        };

        for offset in 1..matches.len() {
            let session = matches[(start + offset) % matches.len()].data;
            if target.matches(session) {
                return Some(session);
            }
        }

        None
    }

    /// Find the previous session matching the target in the model's current snapshot, starting from
    /// the selected session (exclusive). Sessions are traversed according to the model's order,
    /// wrapping round if necessary.
    ///
    /// Returns `None` if there are no eligible sessions matching the target (excluding the current
    /// selection).
    pub fn prev(&self, target: tag::Target) -> Option<&Session> {
        let matches = self.order.matches(self.picker.snapshot());
        let Some(start) = matches
            .iter()
            .position(|item| Some(item.data) == self.selected.as_ref())
        else {
            return matches
                .into_iter()
                .rev()
                .map(|item| item.data)
                .find(|session| target.matches(session));
        };

        for offset in 1..matches.len() {
            let session = matches[(start + matches.len() - offset) % matches.len()].data;
            if target.matches(session) {
                return Some(session);
            }
        }

        None
    }

    /// Return the discovered session matching an optional repository base and name.
    pub fn session(&self, base: Option<&Path>, name: Option<&str>) -> Option<&Session> {
        match base {
            Some(base) => self.session_by_workspace(base, name),
            None => name.and_then(|name| self.session_by_plain_name(name)),
        }
    }

    /// Return the existing or prospective session represented by an explicit request.
    ///
    /// When `repo_root` is supplied, return a fresh repository candidate below it rather than
    /// reusing an existing session. This requires an empty repository base and a valid, explicit
    /// directory name whose destination is unoccupied.
    pub fn session_for_request(
        &self,
        repo_root: Option<&Path>,
        base: Option<&Path>,
        name: Option<&str>,
        onto: &str,
    ) -> anyhow::Result<Session> {
        if let Some(root) = repo_root {
            ensure!(base.is_none(), "repo creation requires no base");
            let name = name.context("a repository name is required")?;
            return self.new_repo_session(name, root);
        }

        // If a session already exists for this base and name, return it.
        if let Some(session) = self.session(base, name) {
            return Ok(session.clone());
        }

        let Some(base) = base else {
            let name = name.context("a session name is required without a repository base")?;
            return Ok(self.new_session(name, Base::Cwd(None)));
        };

        let name = name.or_else(|| self.workspace_name(base));
        let base = self.repo_context(base.to_owned()).path().to_owned();

        let Some(name) = name else {
            return Ok(self.repo_session(None, base.clone(), base));
        };

        if let Some(checkout) = self.workspace_path(&base, name) {
            return Ok(self.repo_session(Some(name), base, checkout.to_owned()));
        }

        let repo = Repo::new(base).with_revision(onto.to_owned());
        Ok(self.new_session(name, Base::Repo(repo)))
    }

    /// Replace the discovered deletion selection without changing any persisted markers.
    ///
    /// This replaces rather than extends pending paths. `delete` validates the selected paths
    /// against discovered workspace metadata before performing any deletion.
    pub fn set_deletions(&mut self, paths: BTreeSet<PathBuf>) {
        self.delete = delete::Model::new(paths, &self.checkouts);
    }

    /// Wait for pending matching to finish. Interactive callers should refresh once per draw instead.
    pub fn settle(&mut self) {
        while self.picker.refresh().running {}
    }

    /// Prepare a switch using this discovery's backend snapshot, creating the session if needed.
    /// Creation and switch failures are propagated to the caller.
    pub fn switch(
        &self,
        session: &Session,
        cwd: &Path,
        setup: &str,
    ) -> impl Future<Output = anyhow::Result<()>> + Send + use<> {
        let switch = self.tmux.switch_client(&session.name());
        let session = session.clone();
        let cwd = cwd.to_owned();
        let setup = setup.to_owned();

        async move {
            session.create(&cwd, &setup).await?;
            switch.await
        }
    }

    /// Clear the active query string.
    pub(crate) fn clear_query(&mut self) {
        self.picker.clear();
    }

    /// Discover sessions while preserving the current fuzzy query.
    pub(crate) async fn discover(
        &mut self,
        globs: &[String],
        current: Option<&Path>,
    ) -> anyhow::Result<()> {
        let (tmux, sessions) = Tmux::discover().await?;
        self.tmux = tmux;
        self.populate(sessions, globs, current).await
    }

    /// Whether the `path` is staged for deletion.
    pub(crate) fn is_deleting(&self, path: &Path) -> bool {
        self.delete
            .as_ref()
            .is_some_and(|d| d.paths().contains(path))
    }

    /// Remove the trailing character from the active query string.
    pub(crate) fn pop_query(&mut self) {
        self.picker.pop();
    }

    /// Append one character to the active query string.
    ///
    /// Returns whether this character started a new query.
    pub(crate) fn push_query(&mut self, ch: char) -> bool {
        let started = self.picker.query().is_empty();
        self.picker.push(ch);
        started
    }

    /// Advance fuzzy matching once and borrow the resulting state, including mutable selection.
    pub(crate) fn refresh(&mut self) -> Snapshot<'_> {
        let status = self.picker.refresh();
        Snapshot {
            status,
            matches: self.picker.snapshot(),
            query: self.picker.query(),
            order: &self.order,
            agents: &self.agents,
            delete: self.delete.as_ref(),
            selected: &mut self.selected,
        }
    }

    /// Construct a repository context, normalizing it to an existing default workspace when known.
    pub(crate) fn repo_context(&self, path: PathBuf) -> Repo {
        let path = self
            .workspaces
            .get(&path)
            .and_then(Option::as_ref)
            .and_then(existing_default)
            .map(Path::to_owned)
            .unwrap_or(path);

        Repo::new(path)
    }

    /// Clear all cached pending-deletion markers, completing every removal concurrently.
    pub(crate) async fn reset_delete(&self) -> anyhow::Result<()> {
        let Some(delete) = &self.delete else {
            return Ok(());
        };

        let results = join_all(delete.paths().iter().map(|path| set_deleting(path, false))).await;
        results.into_iter().collect()
    }

    /// Return the discovered sessions.
    pub(crate) fn sessions(&self) -> &[Session] {
        &self.sessions
    }

    /// Return prospective sessions for a nonempty query, with the default choice last.
    ///
    /// Without repository context, offer a fresh repository below `repo_root` followed by a plain
    /// session. With context, offer only the usual workspace or checkout-backed candidate.
    pub(crate) fn sessions_for_query(&self, repo: Option<&Repo>, repo_root: &Path) -> Vec<Session> {
        let query = self.picker.query();
        let mut sessions = Vec::new();

        if query.is_empty() {
            return sessions;
        }

        if let Some(repo) = repo {
            let base = if self.workspaces.contains_key(repo.path()) {
                Base::Repo(repo.clone())
            } else {
                Base::Cwd(Some(repo.path().to_owned()))
            };

            sessions.push(self.new_session(query, base))
        } else {
            if let Ok(session) = self.new_repo_session(query, repo_root) {
                sessions.push(session);
            }
            sessions.push(self.new_session(query, Base::Cwd(None)));
        }

        sessions
    }

    /// Toggle a checkout's marker using its pending state from the last discovery.
    pub(crate) async fn toggle_delete(&self, path: &Path) -> anyhow::Result<()> {
        let deleting = self
            .delete
            .as_ref()
            .is_some_and(|delete| delete.paths().contains(path));

        set_deleting(path, !deleting).await
    }

    /// Return the exact jj workspace name for `repo`, if it is a named workspace.
    pub(crate) fn workspace_name(&self, repo: &Path) -> Option<&str> {
        self.workspace_info(repo).and_then(|w| w.name.as_deref())
    }

    /// Construct a fresh repository candidate without changing its requested directory name.
    ///
    /// Reject empty names, `.` and `..`, path separators, NUL, and occupied destinations.
    fn new_repo_session(&self, name: &str, root: &Path) -> anyhow::Result<Session> {
        let mut parts = Path::new(name).components();

        match parts.next() {
            Some(Component::Normal(_)) => {
                ensure!(!name.contains('\0'), "repo names must not contain NUL");
            }

            None => bail!("repo names must be non-empty"),

            Some(Component::Prefix(_) | Component::RootDir) => {
                bail!("repo names must not be absolute paths",)
            }

            Some(Component::CurDir | Component::ParentDir) => {
                bail!("repo names must not be '.' or '..'",)
            }
        }

        if parts.next().is_some() {
            bail!("repository names must not contain path separators");
        }

        let path = root.join(name);
        ensure!(!path.exists(), "repo '{}' already exists", path.display());
        Ok(self.new_session(name, Base::NewRepo(root.to_owned())))
    }

    /// Construct a prospective session from a name and base.
    fn new_session(&self, name: &str, base: Base) -> Session {
        let empty = BTreeSet::new();
        let siblings = match &base {
            Base::Repo(base) => self.seen_workspaces.get(base.path()).unwrap_or(&empty),
            Base::NewRepo(_) | Base::Cwd(_) => &empty,
        };

        let mut session = NewKind::new(name, base);
        session.disambiguate(&self.seen_tmux_names, siblings);
        session.into()
    }

    /// Rebuild session rows and derived state from discovery metadata, preserving the query.
    /// Repository discovery errors propagate to the caller.
    async fn populate(
        &mut self,
        sessions: BTreeMap<String, SessionInfo>,
        globs: &[String],
        current: Option<&Path>,
    ) -> anyhow::Result<()> {
        self.sessions.clear();
        self.checkouts = checkout::Index::default();
        self.agents.clear();
        self.delete = None;
        self.seen_tmux_names.clear();
        self.seen_workspaces.clear();
        self.workspaces.clear();

        let mut tmux_repos = BTreeSet::new();
        for (name, info) in &sessions {
            self.seen_tmux_names.insert(name.clone());
            tmux_repos.extend(info.repo.clone());
        }

        let globbed = jj::repos(globs)?;
        let repos = globbed
            .iter()
            .chain(&tmux_repos)
            .map(PathBuf::as_path)
            .chain(current);

        // Discover workspace names and locations for the repositories found -- this is used to
        // construct workspace-aware session names.
        self.workspaces = workspaces(repos).await;

        for (name, info) in sessions {
            for (&state, &count) in &info.agents {
                *self.agents.entry(state).or_default() += count;
            }

            let workspace = info
                .repo
                .as_ref()
                .and_then(|repo| self.workspace_name(repo))
                .map(str::to_owned);

            let session = LiveKind::new(name, workspace, info);
            self.sessions.push(session.into());
        }

        // Add an entry for every repo found, as long as it's not already associated with a
        // live tmux session.
        for repo in globbed {
            if tmux_repos.contains(&repo) {
                continue;
            }

            let session = if let Some(Some(workspace)) = self.workspaces.get(&repo) {
                self.repo_session(
                    workspace.name.as_deref(),
                    existing_default(workspace).unwrap_or(&repo).to_owned(),
                    repo.to_owned(),
                )
            } else {
                self.repo_session(None, repo.to_owned(), repo.to_owned())
            };

            self.sessions.push(session);
        }

        // Attach information about workspaces seen, to help disambiguate future new workspaces
        // created by the tool.
        for (root, workspace) in &self.workspaces {
            let Some(workspace) = workspace else {
                continue;
            };

            let root = existing_default(workspace).unwrap_or(root);
            let name = workspace.name.as_deref().unwrap_or(jj::DEFAULT_WORKSPACE);

            self.seen_workspaces
                .entry(root.to_owned())
                .or_default()
                .insert(name.to_owned());
        }

        let pending_deletions = join_all(self.sessions.iter().map(Session::repo_pending_deletion))
            .await
            .into_iter()
            .flatten()
            .map(Path::to_owned)
            .collect();

        self.checkouts = checkout::Index::new(&self.sessions);
        self.delete = delete::Model::new(pending_deletions, &self.checkouts);
        self.picker.reset();
        self.picker.inject(self.sessions.clone());

        Ok(())
    }

    /// Construct a session for an existing repository checkout.
    fn repo_session(&self, workspace: Option<&str>, default: PathBuf, path: PathBuf) -> Session {
        let mut session = RepoKind::new(workspace, default, path);
        session.disambiguate(&self.seen_tmux_names);
        session.into()
    }

    /// Convert one picker session into its stable serialized schema.
    fn serialize_session(&self, session: &Session) -> SerializedSession {
        let path = session.repo();
        let (base, name) = if let Some(path) = path.as_deref() {
            if let Some(workspace) = self.workspace_info(path) {
                let base = existing_default(workspace).unwrap_or(path).to_owned();
                (Some(base), workspace.name.clone())
            } else {
                (Some(path.to_owned()), None)
            }
        } else {
            (None, session.is_live().then(|| session.name()))
        };

        let agents: BTreeMap<_, _> = session
            .agents()
            .into_iter()
            .flatten()
            .filter_map(|(state, counts)| {
                let counts = serialize::AgentCounts::new(*counts)?;
                Some((state.value(), counts))
            })
            .collect();

        SerializedSession {
            base,
            name,
            path,
            tmux: session.name(),
            live: session.is_live(),
            deletable: session.can_delete(),
            pending_deletion: self
                .delete
                .as_ref()
                .is_some_and(|delete| delete.contains(session)),
            flagged: session.flag(),
            tags: session
                .tags()
                .map(|tags| tags.iter().map(|tag| tag.letter()).collect()),
            attention: session.attention_windows().cloned().unwrap_or_default(),
            agents,
        }
    }

    /// Return the session matching `name`
    fn session_by_name(&self, name: &str) -> Option<&Session> {
        self.sessions.iter().find(|session| session.name() == name)
    }

    /// Return the plain session matching `name`.
    fn session_by_plain_name(&self, name: &str) -> Option<&Session> {
        self.sessions
            .iter()
            .find(|session| session.repo().is_none() && session.name() == name)
    }

    /// Return the session matching a repository family and workspace name.
    fn session_by_workspace(&self, base: &Path, name: Option<&str>) -> Option<&Session> {
        let selected = self.workspace_info(base)?;
        let name = name.or(selected.name.as_deref());
        let base = existing_default(selected).unwrap_or(base);

        self.sessions.iter().find(|session| {
            let Some(repo) = session.repo() else {
                return false;
            };

            let Some(workspace) = self.workspace_info(&repo) else {
                return false;
            };

            workspace.name.as_deref() == name
                && existing_default(workspace).unwrap_or(&repo) == base
        })
    }

    /// Return the checkout path for a named workspace in a repository family.
    fn workspace_path(&self, base: &Path, name: &str) -> Option<&Path> {
        self.workspaces.iter().find_map(|(path, workspace)| {
            let workspace = workspace.as_ref()?;
            (workspace.name.as_deref() == Some(name)
                && existing_default(workspace).unwrap_or(path) == base)
                .then_some(path.as_path())
        })
    }

    /// Return workspace metadata for `repo`.
    fn workspace_info(&self, repo: &Path) -> Option<&Workspace> {
        self.workspaces.get(repo).and_then(Option::as_ref)
    }
}

/// Persist whether a checkout is staged for deletion.
///
/// Callers must validate that the checkout can be deleted. This operation is idempotent;
/// rediscovery refreshes the in-memory deletion selection afterward.
pub async fn set_deleting(repo: &Path, deleting: bool) -> anyhow::Result<()> {
    let marker = repo.join(".jj").join(delete::MARKER);
    if deleting {
        tokio::fs::File::create(&marker).await.with_context(|| {
            format!(
                "failed to stage workspace '{}' for deletion",
                repo.display()
            )
        })?;
    } else {
        match tokio::fs::remove_file(&marker).await {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed to unstage workspace '{}'", repo.display()));
            }
        }
    }
    Ok(())
}

/// Return the recorded default workspace root when it still exists.
fn existing_default(workspace: &Workspace) -> Option<&Path> {
    workspace.default.as_deref().filter(|root| root.exists())
}

/// Discover workspace metadata for every workspace associated with each repository.
async fn workspaces<'a>(
    repos: impl IntoIterator<Item = &'a Path>,
) -> BTreeMap<PathBuf, Option<Workspace>> {
    let mut tasks: FuturesUnordered<_> = repos
        .into_iter()
        .map(|repo| async move { (repo.to_owned(), jj::workspaces(repo).await) })
        .collect();

    let mut info = BTreeMap::new();
    while let Some((repo, Ok(ws))) = tasks.next().await {
        let default = ws.get(&None).cloned().flatten();
        let mut found = false;
        for (name, root) in ws {
            let Some(root) = root else {
                continue;
            };

            found |= root == repo;
            let default = default.clone();
            info.insert(root, Some(Workspace { name, default }));
        }

        if !found {
            info.insert(repo, None);
        }
    }

    info
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use crate::cmd::tmux;

    use super::*;

    /// Assert result names at the call site after background matching completes.
    macro_rules! assert_matches {
        ($model:expr, $expected:expr) => {{
            ($model).settle();
            let names: Vec<_> = ($model).matches().iter().map(Session::name).collect();
            assert_eq!(names, $expected);
        }};
    }

    /// Construct an empty model fixture without discovering sessions or invoking tmux.
    fn empty() -> Model {
        Model {
            tmux: Tmux::empty_for_test(),
            order: Order::default(),
            picker: Picker::default(),
            sessions: Vec::new(),
            selected: None,
            checkouts: checkout::Index::default(),
            agents: BTreeMap::new(),
            delete: None,
            seen_tmux_names: BTreeSet::new(),
            seen_workspaces: BTreeMap::new(),
            workspaces: BTreeMap::new(),
        }
    }

    /// Seed equal-recency live sessions in the specified discovery order.
    fn ordering_model(names: &[&str]) -> Model {
        let model = empty();
        model.picker.inject(names.iter().map(|name| {
            LiveKind::new(
                (*name).to_owned(),
                None,
                tmux::SessionInfo {
                    agents: BTreeMap::default(),
                    alerts: BTreeSet::default(),
                    attached: false,
                    flagged: false,
                    tags: Default::default(),
                    last_attached: None,
                    repo: None,
                },
            )
            .into()
        }));
        model
    }

    /// Navigation reads published matches without refreshing the matcher or changing selection.
    #[test]
    fn navigation_reads_published_matches_without_changing_selection() {
        let a = "a".parse().unwrap();
        let z = tag::Target::Tag("z".parse().unwrap());

        let mut tags = tag::Tags::default();
        tags.set(a, true);
        let a = tag::Target::Tag(a);

        let mut model = Model {
            order: "+name".parse().unwrap(),
            sessions: ["alpha", "beta", "gamma"]
                .into_iter()
                .map(|name| {
                    LiveKind::new(
                        name.to_owned(),
                        None,
                        tmux::SessionInfo {
                            tags,
                            ..Default::default()
                        },
                    )
                    .into()
                })
                .collect(),
            ..empty()
        };

        model.picker.inject(model.sessions.clone());
        model.selected = model.session_by_name("alpha").cloned();
        assert!(model.next(a).is_none());
        assert!(model.prev(a).is_none());

        model.settle();
        assert_eq!(model.next(a).unwrap().name(), "beta");
        assert_eq!(model.next(a).unwrap().name(), "beta");
        assert_eq!(model.prev(a).unwrap().name(), "gamma");
        assert!(model.next(z).is_none());

        model.order = "-name".parse().unwrap();
        assert_eq!(model.next(a).unwrap().name(), "gamma");
        assert_eq!(model.prev(a).unwrap().name(), "beta");

        model.order = "+name".parse().unwrap();
        model.selected = None;
        assert_eq!(model.next(a).unwrap().name(), "alpha");
        assert_eq!(model.prev(a).unwrap().name(), "gamma");
        model.selected = model.session_by_name("alpha").cloned();

        model.selected = model.next(a).cloned();
        model.push_query('l');
        assert_eq!(model.next(a).unwrap().name(), "gamma");
        assert_eq!(model.prev(a).unwrap().name(), "alpha");

        model.settle();
        assert_eq!(model.next(a).unwrap().name(), "alpha");
        assert_eq!(model.prev(a).unwrap().name(), "alpha");

        model.selected = model.next(a).cloned();
        assert!(model.next(a).is_none());
        assert!(model.prev(a).is_none());

        model.selected = None;
        assert_eq!(model.prev(a).unwrap().name(), "alpha");

        model.selected = model.prev(a).cloned();
        model.push_query('z');
        assert!(model.next(a).is_none());

        model.settle();
        assert!(model.next(a).is_none());
        assert!(model.prev(a).is_none());
    }

    #[test]
    fn disabled_order_uses_fuzzy_ranking_only_with_a_query() {
        let mut model = ordering_model(&["zaz", "a"]);
        model.order = "".parse().unwrap();
        assert_matches!(model, ["zaz", "a"]);
        model.push_query('a');
        assert_matches!(model, ["a", "zaz"]);
        model.clear_query();
        assert_matches!(model, ["zaz", "a"]);
    }

    #[test]
    fn ordering_breaks_equal_query_score_ties() {
        let mut model = ordering_model(&["ac", "ab"]);
        model.push_query('a');
        model.order = "+name".parse().unwrap();
        assert_matches!(model, ["ab", "ac"]);
        model.order = "-name".parse().unwrap();
        assert_matches!(model, ["ac", "ab"]);
        model.order = "".parse().unwrap();
        assert_matches!(model, ["ac", "ab"]);
    }

    #[test]
    fn query_scores_take_precedence_over_configured_order() {
        let mut model = ordering_model(&["zaz", "a"]);
        model.order = "-name".parse().unwrap();
        assert_matches!(model, ["zaz", "a"]);
        model.push_query('a');
        assert_matches!(model, ["a", "zaz"]);
        model.order = "+name".parse().unwrap();
        assert_matches!(model, ["a", "zaz"]);
        model.order = "-name".parse().unwrap();
        assert_matches!(model, ["a", "zaz"]);
        model.clear_query();
        assert_matches!(model, ["zaz", "a"]);
    }

    /// Explicit paths must resolve to named workspace metadata before any deletion is attempted.
    #[tokio::test]
    async fn delete_rejects_unknown_and_default_checkouts() {
        let temp = tempdir().unwrap();
        let default = temp.path().join("repo");
        fs::create_dir(&default).unwrap();
        let mut model = Model {
            workspaces: BTreeMap::from([(
                default.clone(),
                Some(Workspace {
                    name: None,
                    default: None,
                }),
            )]),
            ..empty()
        };

        for path in [temp.path().join("unknown"), default.clone()] {
            model.set_deletions(BTreeSet::from([path.clone()]));
            let error = model.delete().await.unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("'{}' is not a discovered named workspace", path.display())
            );
        }
        assert!(default.is_dir());
    }

    /// Repeated toggles before rediscovery must use the cached pre-state, not the marker on disk.
    #[tokio::test]
    async fn deletion_toggle_uses_discovered_state() {
        let temp = tempdir().unwrap();
        let path = temp.path().to_owned();
        fs::create_dir(path.join(".jj")).unwrap();
        let marker = path.join(".jj").join(delete::MARKER);
        let mut model = empty();

        model.toggle_delete(&path).await.unwrap();
        assert!(marker.exists());
        model.toggle_delete(&path).await.unwrap();
        assert!(marker.exists(), "toggle must not reread the marker");

        model.delete = delete::Model::new(BTreeSet::from([path.clone()]), &model.checkouts);
        model.toggle_delete(&path).await.unwrap();
        assert!(!marker.exists());
        model.toggle_delete(&path).await.unwrap();
        assert!(
            !marker.exists(),
            "toggle must not recreate a removed marker"
        );
    }

    /// Plain and serialized reads retain the published snapshot until matching is advanced.
    #[test]
    fn matches_read_published_snapshot_without_settling() {
        let mut model = ordering_model(&["alpha", "beta"]);
        assert!(model.matches().is_empty());
        assert!(model.matches_json().is_empty());
        model.settle();
        model.push_query('z');

        let names: Vec<_> = model.matches().iter().map(Session::name).collect();
        assert_eq!(names, ["alpha", "beta"]);
        assert_eq!(model.matches_json().len(), 2);

        model.settle();
        assert!(model.matches().is_empty());
        assert!(model.matches_json().is_empty());
    }

    fn model_with_workspace(workspace: &Path, default: PathBuf) -> Model {
        let session = RepoKind::new(Some("feature"), default.clone(), workspace.to_owned()).into();

        let mut workspaces = BTreeMap::from([(
            workspace.to_owned(),
            Some(Workspace {
                name: Some("feature".to_owned()),
                default: Some(default.clone()),
            }),
        )]);

        if default.exists() {
            workspaces.insert(
                default.clone(),
                Some(Workspace {
                    name: None,
                    default: Some(default),
                }),
            );
        }

        let sessions = vec![session];
        Model {
            checkouts: checkout::Index::new(&sessions),
            sessions,
            workspaces,
            ..empty()
        }
    }

    #[test]
    fn new_repo_accepts_single_normal_components() {
        let temp = tempdir().unwrap();
        for (name, expected) in [
            ("foo.bar", "foo-bar"),
            ("project one", "project-one"),
            ("foo/", "foo"),
            ("foo//", "foo"),
            ("foo/.", "foo"),
            ("a\\b", "a-b"),
            ("...", "1"),
        ] {
            let mut model = empty();
            let session = model
                .session_for_request(Some(temp.path()), None, Some(name), jj::DEFAULT_BASE_REVSET)
                .unwrap();

            assert_eq!(session.name(), expected, "{name:?}");
            assert_eq!(session.repo(), Some(temp.path().join(name)), "{name:?}");
            assert!(!session.is_live() && !session.can_delete(), "{name:?}");

            for ch in name.chars() {
                model.push_query(ch);
            }

            let candidates = model.sessions_for_query(None, temp.path());
            assert_eq!(candidates.len(), 2);
            assert_eq!(candidates[0], session);
        }
    }

    #[test]
    fn new_repo_rejects_invalid_names() {
        let temp = tempdir().unwrap();
        for name in [
            None,
            Some(""),
            Some("."),
            Some(".."),
            Some("a/b"),
            Some("a/../b"),
            Some("./a"),
            Some("/absolute"),
            Some("nul\0"),
        ] {
            let mut model = empty();
            assert!(
                model
                    .session_for_request(Some(temp.path()), None, name, jj::DEFAULT_BASE_REVSET)
                    .is_err(),
                "accepted invalid repository name {name:?}"
            );
            for ch in name.unwrap_or_default().chars() {
                model.push_query(ch);
            }
            assert!(
                model
                    .sessions_for_query(None, temp.path())
                    .iter()
                    .all(|s| s.repo().is_none())
            );
        }
    }

    #[test]
    fn new_repo_session_disambiguates_existing_session() {
        let temp = tempdir().unwrap();
        let mut model = empty();
        let existing: Session = LiveKind::new(
            "project".to_owned(),
            None,
            tmux::SessionInfo {
                agents: BTreeMap::new(),
                alerts: BTreeSet::new(),
                attached: false,
                flagged: false,
                tags: Default::default(),
                last_attached: None,
                repo: None,
            },
        )
        .into();
        model.sessions.push(existing.clone());
        model.seen_tmux_names.insert("project".to_owned());

        let reused = model
            .session_for_request(None, None, Some("project"), jj::DEFAULT_BASE_REVSET)
            .unwrap();
        assert_eq!(reused, existing);

        let fresh = model
            .session_for_request(
                Some(temp.path()),
                None,
                Some("project"),
                jj::DEFAULT_BASE_REVSET,
            )
            .unwrap();
        assert_eq!(fresh.name(), "project~1");
        assert_eq!(fresh.repo(), Some(temp.path().join("project")));
        assert!(!fresh.is_live());
    }

    #[test]
    fn new_repo_session_rejects_path_collision() {
        let temp = tempdir().unwrap();
        fs::create_dir(temp.path().join("project")).unwrap();

        for name in ["project", "project/", "project/."] {
            let mut model = empty();
            model.seen_tmux_names.insert("project~1".to_owned());

            let error = model
                .session_for_request(Some(temp.path()), None, Some(name), jj::DEFAULT_BASE_REVSET)
                .unwrap_err();

            assert_eq!(
                error.to_string(),
                format!("repo '{}' already exists", temp.path().join(name).display())
            );

            for ch in name.chars() {
                model.push_query(ch);
            }

            let candidates = model.sessions_for_query(None, temp.path());
            assert_eq!(candidates.len(), 1, "{name:?}");
            assert_eq!(candidates[0].repo(), None, "{name:?}");
        }
    }

    #[test]
    fn new_repo_session_requires_empty_context() {
        let temp = tempdir().unwrap();
        let model = empty();

        let error = model
            .session_for_request(
                Some(temp.path()),
                Some(temp.path()),
                Some("project"),
                jj::DEFAULT_BASE_REVSET,
            )
            .unwrap_err();

        assert_eq!(error.to_string(), "repo creation requires no base");
    }

    /// Repopulation replaces session rows and collision names while retaining the active query.
    #[tokio::test]
    async fn populate_replaces_sessions_and_preserves_query() {
        let mut model = empty();
        model.picker = Picker::new("work".to_owned());

        model
            .populate(
                BTreeMap::from([("work-before".to_owned(), SessionInfo::default())]),
                &[],
                None,
            )
            .await
            .unwrap();
        assert_matches!(model, ["work-before"]);

        model
            .populate(
                BTreeMap::from([("work-after".to_owned(), SessionInfo::default())]),
                &[],
                None,
            )
            .await
            .unwrap();
        assert_eq!(model.picker.query(), "work");
        assert_matches!(model, ["work-after"]);
        assert_eq!(
            model.seen_tmux_names,
            BTreeSet::from(["work-after".to_owned()])
        );
    }

    #[test]
    fn query_candidates_disambiguate_only_session_names() {
        let temp = tempdir().unwrap();
        for (name, sessions, occupied, expected) in [
            ("...", vec![], "1", "1"),
            ("...", vec!["1", "2"], "1", "3"),
            ("...", vec!["1", "3"], "2", "2"),
            (
                "project",
                vec!["project", "project~2"],
                "project~1",
                "project~1",
            ),
        ] {
            let existing = temp.path().join("existing");
            fs::create_dir_all(existing.join(occupied)).unwrap();

            for root in [existing, temp.path().join("missing")] {
                let mut model = Model {
                    seen_tmux_names: sessions.iter().map(|s| (*s).to_owned()).collect(),
                    ..empty()
                };

                let requested = model
                    .session_for_request(Some(&root), None, Some(name), jj::DEFAULT_BASE_REVSET)
                    .unwrap();

                for ch in name.chars() {
                    model.push_query(ch);
                }

                let candidates = model.sessions_for_query(None, &root);
                assert_eq!(candidates.len(), 2, "{name:?}, {sessions:?}");
                assert_eq!(candidates[0], requested);
                assert_eq!(candidates[0].name(), expected);
                assert_eq!(candidates[0].repo(), Some(root.join(name)));
                assert_eq!(candidates[1].name(), expected);
                assert_eq!(candidates[1].repo(), None);
                assert!(candidates.iter().all(|s| !s.is_live() && !s.can_delete()));
                assert!(!root.join(name).exists());
            }
        }
    }

    #[test]
    fn query_candidates_preserve_repository_context() {
        let temp = tempdir().unwrap();
        let base = temp.path().join("repo");
        let repo = Repo::new(base.clone());
        let mut model = empty();
        assert!(
            model
                .sessions_for_query(Some(&repo), temp.path())
                .is_empty()
        );
        for ch in "feature".chars() {
            model.push_query(ch);
        }

        let candidates = model.sessions_for_query(Some(&repo), temp.path());
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].name(), "feature");
        assert_eq!(candidates[0].repo(), None);

        model.workspaces.insert(base, None);
        let candidates = model.sessions_for_query(Some(&repo), temp.path());
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].name(), "repo/feature");
        assert_eq!(candidates[0].repo(), Some(temp.path().join("repo.feature")));
    }

    #[test]
    fn repo_context_keeps_path_when_default_workspace_is_missing() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("repo.feature");
        let default = temp.path().join("repo");
        fs::create_dir(&workspace).unwrap();
        let model = model_with_workspace(&workspace, default);

        assert_eq!(model.repo_context(workspace.clone()).path(), workspace);
    }

    #[test]
    fn repo_context_normalizes_to_existing_default_workspace() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("repo.feature");
        let default = temp.path().join("repo");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&default).unwrap();
        let model = model_with_workspace(&workspace, default.clone());

        assert_eq!(model.repo_context(workspace).path(), default);
    }

    /// A failed removal must not cancel removal of other cached markers.
    #[tokio::test]
    async fn reset_delete_completes_other_removals_after_failure() {
        let temp = tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");

        // Attempting to delete `first` will fail because its marker is a directory, but `second`
        // should still be removed.
        fs::create_dir_all(first.join(".jj").join(delete::MARKER)).unwrap();
        fs::create_dir_all(second.join(".jj")).unwrap();
        fs::write(second.join(".jj").join(delete::MARKER), "").unwrap();

        let model = Model {
            delete: delete::Model::new(
                BTreeSet::from([first, second.clone()]),
                &checkout::Index::default(),
            ),
            ..empty()
        };

        assert!(model.reset_delete().await.is_err());
        assert!(!second.join(".jj").join(delete::MARKER).exists());
    }

    /// Reset uses only the path cache, tolerates missing markers, and leaves other markers alone.
    #[tokio::test]
    async fn reset_delete_uses_cached_paths_without_session_rows() {
        let temp = tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        let unstaged = temp.path().join("unstaged");

        for path in [&first, &second, &unstaged] {
            fs::create_dir_all(path.join(".jj")).unwrap();
            fs::write(path.join(".jj").join(delete::MARKER), "").unwrap();
        }

        let model = Model {
            delete: delete::Model::new(
                BTreeSet::from([first.clone(), second.clone(), temp.path().join("missing")]),
                &checkout::Index::default(),
            ),
            ..empty()
        };

        model.reset_delete().await.unwrap();
        assert!(!first.join(".jj").join(delete::MARKER).exists());
        assert!(!second.join(".jj").join(delete::MARKER).exists());
        assert!(unstaged.join(".jj").join(delete::MARKER).exists());
    }

    #[test]
    fn session_finds_non_live_workspace() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("repo.feature");
        let default = temp.path().join("repo");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&default).unwrap();
        let model = model_with_workspace(&workspace, default.clone());

        let session = model.session(Some(&default), Some("feature")).unwrap();
        assert_eq!(session.repo().as_deref(), Some(workspace.as_path()));
        assert!(!session.is_live());
    }

    #[test]
    fn session_finds_plain_session_by_name() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("repo.feature");
        let default = temp.path().join("repo");
        let mut model = model_with_workspace(&workspace, default);
        let repo = LiveKind::new(
            "scratch".to_owned(),
            Some("feature".to_owned()),
            tmux::SessionInfo {
                agents: BTreeMap::new(),
                alerts: BTreeSet::new(),
                attached: false,
                flagged: false,
                tags: Default::default(),
                last_attached: None,
                repo: Some(workspace),
            },
        );
        let plain = LiveKind::new(
            "scratch".to_owned(),
            None,
            tmux::SessionInfo {
                agents: BTreeMap::new(),
                alerts: BTreeSet::new(),
                attached: false,
                flagged: false,
                tags: Default::default(),
                last_attached: None,
                repo: None,
            },
        );
        model.sessions = vec![repo.into(), plain.into()];

        let session = model.session(None, Some("scratch")).unwrap();
        assert!(session.repo().is_none());
    }

    /// Overriding the discovered selection replaces paths and counts without touching markers.
    #[test]
    fn set_deletions_replaces_selection_without_persisting() {
        let temp = tempdir().unwrap();
        let pending = temp.path().join("repo.pending");
        let requested = temp.path().join("repo.requested");

        fs::create_dir_all(pending.join(".jj")).unwrap();
        fs::create_dir_all(requested.join(".jj")).unwrap();

        let marker = pending.join(".jj").join(delete::MARKER);
        fs::write(&marker, "").unwrap();

        let mut model = model_with_workspace(&requested, temp.path().join("repo"));
        model.delete = delete::Model::new(BTreeSet::from([pending]), &model.checkouts);
        model.set_deletions(BTreeSet::from([requested.clone()]));

        let delete = model.delete.as_ref().unwrap();
        assert_eq!(delete.paths(), &BTreeSet::from([requested.clone()]));
        assert_eq!(delete.pending(), 1);
        assert!(marker.exists());
        assert!(!requested.join(".jj").join(delete::MARKER).exists());

        model.set_deletions(BTreeSet::new());
        assert!(model.delete.is_none());
        assert!(marker.exists());
    }
}
