// Copyright (c) Ashok Menon
// SPDX-License-Identifier: Apache-2.0

//! CLI entrypoint for `smth`.

mod agent;
mod help;

use std::collections::BTreeSet;
use std::env;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context as _;
use anyhow::bail;
use anyhow::ensure;
use clap::ArgAction;
use clap::ArgGroup;
use clap::CommandFactory as _;
use clap::Parser as _;

use smth::App;
use smth::Context;
use smth::Model;
use smth::Order;
use smth::cmd::jj;
use smth::cmd::tmux::Tmux;
use smth::config::SmthConfig;
use smth::set_deleting;

/// Non-interactive root operation selected after parsing flat CLI options.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Action {
    /// Print fuzzy matches as names.
    Filter,

    /// Select the next tagged session or session needing attention.
    Next(smth::Target),

    /// Select the previous tagged session or session needing attention.
    Prev(smth::Target),

    /// Print fuzzy matches as structured records.
    Json,

    /// Set the target live session's manual flag.
    Flag(Option<String>),

    /// Clear the target live session's manual flag.
    Unflag(Option<String>),

    /// Set or clear one tag on a live session.
    Tag(String, Option<String>, bool),

    /// Ensure the target session exists without switching to it.
    Create(Option<String>),

    /// Ensure the target session exists and switch to it.
    Switch(Option<String>),

    /// Close the target live session without deleting its checkout.
    Close(Option<String>),

    /// Delete the target named workspace session and close it if live.
    Delete(String),

    /// Persistently stage a named workspace for deletion.
    StageDelete(String),

    /// Remove a named workspace from the persisted deletion selection.
    UnstageDelete(String),

    /// Delete every staged checkout found by discovery, without a base context.
    DeleteStaged,
}

/// Parsed command-line options for interactive and non-interactive operation.
#[derive(Debug, clap::Parser)]
#[command(
    name = "smth",
    version,
    about = "switch to something else",
    styles = help::STYLES
)]
#[command(disable_help_flag = true)]
#[command(group(
    ArgGroup::new("action")
        .args([
            "filter",
            "next",
            "prev",
            "json",
            "flag",
            "unflag",
            "tag",
            "untag",
            "create",
            "switch",
            "close",
            "delete",
            "stage_delete",
            "unstage_delete",
            "delete_staged",
        ])
        .multiple(false)
))]
#[command(group(ArgGroup::new("creation").args(["create", "switch"])))]
struct Args {
    /// Print brief help.
    #[arg(short = 'h', action = ArgAction::SetTrue)]
    help: bool,

    /// Print complete help.
    #[arg(long = "help", action = ArgAction::SetTrue)]
    long_help: bool,

    /// Path to a custom config file.
    #[arg(
        long,
        value_name = "PATH",
        long_help = "Path to a custom config file. When omitted, smth reads \
                     $XDG_CONFIG_HOME/smth/smth.toml, or ~/.config/smth/smth.toml when \
                     $XDG_CONFIG_HOME is unset."
    )]
    config: Option<PathBuf>,

    /// Repository or workspace to use as the base context.
    #[arg(
        short = 'b',
        long,
        value_name = "REPO",
        conflicts_with = "no_base",
        long_help = "Repository or workspace to use as the base context. Named workspace paths use \
                     their default workspace when it is available, matching current-directory \
                     inference. When omitted, smth infers the base from the current working \
                     directory."
    )]
    base: Option<PathBuf>,

    /// Force an empty repository context.
    #[arg(
        short = 'B',
        long = "no-base",
        action = ArgAction::SetTrue,
        long_help = "Force an empty repository context instead of inferring one from the current \
                     working directory."
    )]
    no_base: bool,

    /// Revision used as the base for newly created workspaces.
    #[arg(
        short = 'o',
        long,
        value_name = "REV",
        long_help = "Revision used as the base for newly created workspaces. Defaults to trunk(). \
                     An explicit revision requires a repository base."
    )]
    onto: Option<String>,

    /// Ordering for the picker, filtering, and navigation.
    #[arg(
        long,
        value_name = "ORDER",
        allow_hyphen_values = true,
        long_help = "Whitespace-separated signed comparators: +live, -live, +recency, -recency, \
                     +name, -name, +attn, or -attn. Earlier comparators have higher priority; \
                     omitted comparators are disabled. Empty string disables all comparators. \
                     Overrides ui.order; default: '-live -recency +name'. With a query, fuzzy \
                     score takes precedence and this order breaks score ties. Picker edits last \
                     only for this run. Navigation (--next/--prev) uses the same ordering and \
                     fuzzy-ranked query results."
    )]
    order: Option<Order>,

    /// Seed the initial query.
    #[arg(short = 'q', long, value_name = "STR")]
    query: Option<String>,

    /// Automatically switch when the initial query has only one match.
    #[arg(short = '1', long = "select-1", action = ArgAction::SetTrue)]
    select_1: bool,

    /// Exit without opening the UI if the initial query has no matches.
    #[arg(short = '0', long = "exit-0", action = ArgAction::SetTrue)]
    exit_0: bool,

    /// Filter non-interactively using the initial query.
    #[arg(short = 'f', long, action = ArgAction::SetTrue)]
    filter: bool,

    /// Switch to the next session carrying TAG, or needing attention for -.
    #[arg(
        long,
        value_name = "TAG",
        conflicts_with_all = ["select_1", "exit_0"],
        long_help = "Switch to the next session carrying a lowercase tag a-z, or needing attention \
                     when TAG is an explicit '-'. Uses ui.order unless --order is supplied; \
                     --query filters and fuzzy-ranks destinations as in the picker. Start after \
                     the invoking tmux session and wrap. An absent or filtered-out anchor is after \
                     all matches: next starts at the first match, previous at the last. Lookup reads \
                     the completed snapshot without changing selection. Print the destination only \
                     after a successful switch. An empty ring or an already-selected singleton \
                     succeeds silently."
    )]
    next: Option<smth::Target>,

    /// Switch to the previous session carrying TAG, or needing attention for -.
    #[arg(
        long,
        value_name = "TAG",
        conflicts_with_all = ["select_1", "exit_0"],
        long_help = "Like --next, but traverse the chosen order backward. Requires an explicit \
                     lowercase tag a-z or '-' for attention; supports --order and --query."
    )]
    prev: Option<smth::Target>,

    /// Print structured information about discovered entries.
    #[arg(
        long,
        action = ArgAction::SetTrue,
        conflicts_with_all = ["filter", "select_1"],
        long_help = "Print structured JSON information about discovered live sessions and \
                     repository candidates. The optional query narrows records using the same \
                     fuzzy matcher as the picker."
    )]
    json: bool,

    /// Mark a live session as flagged.
    #[arg(
        long,
        value_name = "SESSION",
        num_args = 0..=1,
        conflicts_with_all = ["query", "select_1", "exit_0"],
        long_help = "Mark a live session as flagged. The optional session name overrides a named \
                     workspace inferred from --base. The target must match the selected repository \
                     family and workspace identity."
    )]
    flag: Option<Option<String>>,

    /// Clear a live session's flag.
    #[arg(
        long,
        value_name = "SESSION",
        num_args = 0..=1,
        conflicts_with_all = ["query", "select_1", "exit_0"],
        long_help = "Clear a live session's flag. The optional session name overrides a named \
                     workspace inferred from --base. The target must match the selected repository \
                     family and workspace identity."
    )]
    unflag: Option<Option<String>>,

    /// Add a tag to a live session.
    #[arg(
        long,
        value_names = ["TAG", "SESSION"],
        num_args = 1..=2,
        conflicts_with_all = ["query", "select_1", "exit_0"],
        long_help = "Add a lowercase tag a-z to a live session. The optional session name overrides \
                     a named workspace inferred from --base. The target must match the selected \
                     repository family and workspace identity. Tags are independent of attention \
                     flags but also disappear when the tmux session is destroyed."
    )]
    tag: Option<Vec<String>>,

    /// Remove a tag from a live session.
    #[arg(
        long,
        value_names = ["TAG", "SESSION"],
        num_args = 1..=2,
        conflicts_with_all = ["query", "select_1", "exit_0"],
        long_help = "Remove a lowercase tag a-z from a live session, preserving all other tags. \
                     Target resolution is the same as --tag. Removing an absent tag is a no-op."
    )]
    untag: Option<Vec<String>>,

    /// Ensure a session exists without switching to it.
    #[arg(
        short = 'c',
        long,
        value_name = "SESSION",
        num_args = 0..=1,
        conflicts_with_all = ["query", "select_1", "exit_0"],
        long_help = "Ensure a session exists without switching to it. Existing repository \
                     checkouts receive a tmux session; missing named workspaces are created at \
                     --onto; plain sessions are created in the process working directory. Prints \
                     the actual tmux name."
    )]
    create: Option<Option<String>>,

    /// Create a fresh repository for the session requested by --create or --switch.
    #[arg(
        long,
        action = ArgAction::SetTrue,
        requires = "creation",
        conflicts_with = "onto",
        long_help = "Create a fresh colocated Git-backed jj repository for --create [SESSION] or \
                     --switch [SESSION]. Takes no argument; requires a non-empty directory name \
                     without path separators (not '.' or '..'). Preserves the directory name \
                     under the repository creation root and rejects occupied paths. Only the \
                     tmux name is sanitized and disambiguated. Requires an empty \
                     repository context; use --no-base to suppress current-directory inference."
    )]
    create_repo: bool,

    /// Ensure a session exists and switch to it.
    #[arg(
        short = 's',
        long = "switch",
        value_name = "SESSION",
        num_args = 0..=1,
        conflicts_with_all = ["query", "select_1", "exit_0"],
        long_help = "Ensure a session exists and switch the current tmux client to it. Creation \
                     follows --create semantics. Entry visits one unvisited agent signal or native \
                     bell alert in window/pane order, otherwise preserving the active pane. \
                     Prints the actual tmux name on success."
    )]
    switch: Option<Option<String>>,

    /// Close a live session without deleting its checkout.
    #[arg(
        short = 'x',
        long,
        value_name = "SESSION",
        num_args = 0..=1,
        conflicts_with_all = ["query", "select_1", "exit_0"],
        long_help = "Close a matching live tmux session without forgetting or removing any \
                     attached workspace. Repository-backed targets are verified against their \
                     normalized family and checkout metadata."
    )]
    close: Option<Option<String>>,

    /// Delete a named workspace session and close it if live.
    #[arg(
        short = 'd',
        long,
        value_name = "SESSION",
        conflicts_with_all = ["query", "select_1", "exit_0"],
        long_help = "Delete a matching named-workspace session from the selected repository \
                     family. The workspace is forgotten from jj, its checkout is removed, and the \
                     tmux session is closed when live, without an interactive confirmation prompt."
    )]
    delete: Option<String>,

    /// Persistently stage a named workspace for deletion.
    #[arg(
        long,
        value_name = "SESSION",
        conflicts_with_all = ["query", "select_1", "exit_0"],
        long_help = "Stage a matching named workspace for deletion without deleting it. The marker \
                     is stored in its checkout and shared with the picker and all session aliases. \
                     Repeated staging is idempotent; use --delete-staged or C-y in the picker to \
                     execute staged deletions. Default workspaces and plain sessions cannot be staged."
    )]
    stage_delete: Option<String>,

    /// Remove a named workspace's pending-deletion marker.
    #[arg(
        long,
        value_name = "SESSION",
        conflicts_with_all = ["query", "select_1", "exit_0"],
        long_help = "Remove a matching named workspace's persisted deletion marker without deleting \
                     its checkout or closing sessions. Repeated unstaging is idempotent."
    )]
    unstage_delete: Option<String>,

    /// Delete all discovered staged workspaces without prompting.
    #[arg(
        long,
        conflicts_with_all = ["base", "no_base", "query", "select_1", "exit_0"],
        long_help = "Delete all staged checkouts discovered through configured repository globs, \
                     --repo globs, and live tmux sessions. There is no base context: --base and \
                     --no-base are rejected, and the current directory is not used to infer one. \
                     Each workspace is forgotten and removed, and its discovered live sessions \
                     are closed. All deletions are awaited and failures are reported together. \
                     No staged checkouts is a successful no-op. This command does not prompt."
    )]
    delete_staged: bool,

    /// Additional repository globs to surface alongside existing tmux sessions.
    #[arg(
        short = 'r',
        long = "repo",
        value_name = "GLOB",
        action = ArgAction::Append,
        long_help = "Additional repository globs to surface alongside existing tmux sessions. \
                     Pass once per glob; these stack with repo.globs from config, and each \
                     matching jj repo can be used as context for new repo-backed workspaces. A \
                     leading ~ path component expands to the user's home directory."
    )]
    repos: Vec<String>,

    /// Parent directory for newly created repositories.
    #[arg(
        long,
        value_name = "PATH",
        long_help = "Parent directory for newly created repositories. Overrides repo.root from \
                     config. A leading ~ path component expands to the user's home directory, and \
                     a relative path is resolved from the process working directory. Defaults to \
                     the process working directory."
    )]
    repo_root: Option<PathBuf>,

    /// Operation to run instead of opening the picker.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    /// Publish agent lifecycle state on the current tmux pane.
    Agent(agent::Args),
}

impl Args {
    /// Return the selected non-interactive root action.
    #[allow(clippy::manual_map)]
    fn action(&self) -> Option<Action> {
        if self.filter {
            Some(Action::Filter)
        } else if let Some(tag) = self.next {
            Some(Action::Next(tag))
        } else if let Some(tag) = self.prev {
            Some(Action::Prev(tag))
        } else if self.json {
            Some(Action::Json)
        } else if let Some(session) = &self.flag {
            Some(Action::Flag(session.clone()))
        } else if let Some(session) = &self.unflag {
            Some(Action::Unflag(session.clone()))
        } else if let Some(values) = &self.tag {
            Some(Action::Tag(values[0].clone(), values.get(1).cloned(), true))
        } else if let Some(values) = &self.untag {
            Some(Action::Tag(
                values[0].clone(),
                values.get(1).cloned(),
                false,
            ))
        } else if let Some(session) = &self.create {
            Some(Action::Create(session.clone()))
        } else if let Some(session) = &self.switch {
            Some(Action::Switch(session.clone()))
        } else if let Some(session) = &self.close {
            Some(Action::Close(session.clone()))
        } else if let Some(session) = &self.delete {
            Some(Action::Delete(session.clone()))
        } else if let Some(session) = &self.stage_delete {
            Some(Action::StageDelete(session.clone()))
        } else if let Some(session) = &self.unstage_delete {
            Some(Action::UnstageDelete(session.clone()))
        } else if self.delete_staged {
            Some(Action::DeleteStaged)
        } else {
            None
        }
    }

    /// The base repository for the current smth invocation.
    ///
    /// Controlled by the `--base` and `--no-base` flags, or inferred from the current working
    /// directory. If `--base` is supplied, it must be a path inside a jj repo. If `--no-base` or
    /// `--delete-staged` is supplied, the base is empty even if the current working directory is
    /// inside a jj repo. Otherwise, a base is set if the current working directory is inside a jj repo.
    fn base(&self, cwd: &Path) -> anyhow::Result<Option<PathBuf>> {
        if self.no_base || self.delete_staged {
            return Ok(None);
        }

        let Some(base) = &self.base else {
            return Ok(jj::repo_root(cwd));
        };

        let canonical = base
            .canonicalize()
            .with_context(|| format!("failed to normalize base '{}'", base.display()))?;

        let Some(root) = jj::repo_root(&canonical) else {
            bail!("--base '{}' is not inside a jj repo", base.display());
        };

        Ok(Some(root))
    }
}

/// Parse CLI arguments, reporting application errors in the same style as clap.
#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

/// Run the requested command or picker.
///
/// Returns the requested process exit code and propagates setup, validation, and action failures.
async fn run() -> anyhow::Result<ExitCode> {
    let args = Args::parse();
    let action = args.action();

    if args.long_help {
        help::write_long_help::<Args>()?;
        return Ok(ExitCode::SUCCESS);
    }

    if args.help {
        Args::command().print_help()?;
        return Ok(ExitCode::SUCCESS);
    }

    let config = SmthConfig::load(args.config.as_deref())?;

    if let Some(Command::Agent(args)) = args.command {
        args.run(&config.notification).await?;
        return Ok(ExitCode::SUCCESS);
    }

    jj::ensure()?;
    Tmux::ensure()?;

    let cwd = env::current_dir().context("failed to resolve current working directory")?;
    let current = args.base(&cwd)?;
    let repo_root = config.repo.resolve_root(&cwd, args.repo_root.as_deref());

    ensure!(
        args.onto.is_none() || current.is_some(),
        "--onto requires a base repository",
    );

    let mut globs = config.repo.globs.clone();
    globs.extend(args.repos);

    let query = args.query.unwrap_or_default();
    let order = args.order.unwrap_or(config.ui.order);
    let mut model = Model::new(&globs, current.as_deref(), query, order).await?;

    match &action {
        Some(Action::Next(tag)) => {
            model.settle();
            if let Some(session) = model.next(*tag) {
                model.switch(session, &cwd, &config.tmux.setup).await?;
                println!("{}", session.name());
            }
            Ok(ExitCode::SUCCESS)
        }

        Some(Action::Prev(tag)) => {
            model.settle();
            if let Some(session) = model.prev(*tag) {
                model.switch(session, &cwd, &config.tmux.setup).await?;
                println!("{}", session.name());
            }
            Ok(ExitCode::SUCCESS)
        }

        Some(Action::Json) => {
            model.settle();
            let sessions = model.matches_json();
            println!("{}", serde_json::to_string_pretty(&sessions)?);
            Ok(ExitCode::SUCCESS)
        }

        Some(Action::Flag(name)) => {
            let session = model
                .session(current.as_deref(), name.as_deref())
                .context("session not found")?;

            ensure!(session.is_live(), "session is not live");
            session.set_flag(true).await?;
            Ok(ExitCode::SUCCESS)
        }

        Some(Action::Unflag(name)) => {
            let session = model
                .session(current.as_deref(), name.as_deref())
                .context("session not found")?;

            ensure!(session.is_live(), "session is not live");
            session.set_flag(false).await?;
            Ok(ExitCode::SUCCESS)
        }

        Some(Action::Tag(tag, name, enabled)) => {
            let tag = tag.parse()?;
            let session = model
                .session(current.as_deref(), name.as_deref())
                .context("session not found")?;
            session.set_tag(tag, *enabled).await?;
            Ok(ExitCode::SUCCESS)
        }

        Some(Action::Create(name) | Action::Switch(name)) => {
            let onto = args.onto.as_deref().unwrap_or(jj::DEFAULT_BASE_REVSET);
            let session = model.session_for_request(
                args.create_repo.then_some(repo_root.as_path()),
                current.as_deref(),
                name.as_deref(),
                onto,
            )?;

            if matches!(action, Some(Action::Create(_))) {
                session.create(&cwd, &config.tmux.setup).await?;
            } else {
                model.switch(&session, &cwd, &config.tmux.setup).await?;
            }

            println!("{}", session.name());
            Ok(ExitCode::SUCCESS)
        }

        Some(Action::Close(name)) => {
            let session = model
                .session(current.as_deref(), name.as_deref())
                .context("session not found")?;

            ensure!(session.is_live(), "session is not live");
            session.close().await?;
            Ok(ExitCode::SUCCESS)
        }

        Some(Action::Delete(name)) => {
            let session = model
                .session(current.as_deref(), Some(name))
                .context("session not found")?;

            ensure!(session.can_delete(), "session cannot be deleted");
            let path = session.repo().context("session has no checkout")?;
            model.set_deletions(BTreeSet::from([path]));
            model.delete().await?;
            Ok(ExitCode::SUCCESS)
        }

        Some(Action::StageDelete(name) | Action::UnstageDelete(name)) => {
            let session = model
                .session(current.as_deref(), Some(name))
                .context("session not found")?;

            ensure!(session.can_delete(), "session cannot be deleted");
            let path = session.repo().context("session has no checkout")?;
            set_deleting(&path, matches!(action, Some(Action::StageDelete(_)))).await?;
            Ok(ExitCode::SUCCESS)
        }

        Some(Action::DeleteStaged) => {
            model.delete().await?;
            Ok(ExitCode::SUCCESS)
        }

        selected @ (Some(Action::Filter) | None) => {
            if selected.is_some() || args.exit_0 || args.select_1 {
                // Only compute matches when they are needed for a non-interactive action, as this
                // operation blocks the UI.
                model.settle();

                let matches = model.matches();
                if args.exit_0 && matches.is_empty() {
                    return Ok(ExitCode::SUCCESS);
                }

                if args.select_1
                    && let [session] = &matches[..]
                {
                    model.switch(session, &cwd, &config.tmux.setup).await?;
                    return Ok(ExitCode::SUCCESS);
                }

                if selected.is_some() {
                    for session in &matches {
                        println!("{}", session.name());
                    }

                    return Ok(if matches.is_empty() {
                        ExitCode::FAILURE
                    } else {
                        ExitCode::SUCCESS
                    });
                }
            }

            let context = Context {
                globs: &globs,
                repo_root: &repo_root,
                setup: &config.tmux.setup,
                sigil: config.ui.sigil,
                tag_alphabet: &config.ui.tags,
            };

            App::new(current, args.onto, model)
                .run(&cwd, context)
                .await?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
