// Copyright (c) Ashok Menon
// SPDX-License-Identifier: Apache-2.0

//! Helpers for querying and invoking tmux.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::future::Future;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context as _;
use anyhow::ensure;
use tokio::process::Command;
use tokio::try_join;
use which::which;

use crate::cmd::custom::Cmd;
use crate::model::agent;
use crate::model::agent::MAX_SEQUENCE;
use crate::model::agent::STATE_OPTION;
use crate::model::tag::Tag;
use crate::model::tag::Tags;

/// One eligible interactive tmux client and the pane it currently displays.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientInfo {
    /// Tmux's last-activity timestamp for this client, not for its displayed pane.
    pub activity: u64,

    /// Pane currently displayed by the client.
    pub pane: String,

    /// TTY connecting tmux to the outer terminal.
    pub tty: String,

    /// True exactly when the terminal supports focus reporting, tmux focus events are enabled,
    /// and the client flags do not contain `focused`.
    pub unfocussed: bool,
}

/// All eligible interactive tmux clients captured from one query.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientSnapshot {
    /// Eligible clients, excluding control, suspended, and tty-less clients.
    pub clients: Vec<ClientInfo>,
}

/// Metadata for a live tmux session.
#[derive(Debug, Default)]
pub struct SessionInfo {
    /// Agent harnesses running in panes in this session.
    pub agents: agent::Summary,

    /// Windows with an active bell alert or unacknowledged agent attention.
    pub alerts: BTreeSet<String>,

    /// Whether a tmux client is currently attached to the session.
    pub attached: bool,

    /// Whether the session has been manually flagged by the user.
    pub flagged: bool,

    /// Independent single-letter session memberships.
    pub tags: Tags,

    /// Time the session was most recently attached to a tmux client.
    pub last_attached: Option<u64>,

    /// Optional jj repository attached to the session.
    pub repo: Option<PathBuf>,
}

/// A discovery snapshot's private routing and acknowledgement state.
/// Switching uses this snapshot without querying panes again.
pub struct Tmux {
    targets: BTreeMap<String, Target>,
}

/// One entry target and its agent record captured during session discovery.
struct Target {
    /// Stable tmux session ID, including its `$` prefix.
    session: String,
    /// Stable tmux window ID, including its `@` prefix.
    window_id: String,
    /// Stable tmux pane ID, including its `%` prefix.
    pane_id: String,
    /// Numeric window/pane indices used to order attention targets within the session.
    index: (u32, u32),
    /// Exact agent-state option value captured at discovery; absent for bell-only targets.
    state: Option<String>,
    /// Parsed agent requiring attention; absent for bell-only targets.
    agent: Option<agent::Agent>,
}

impl Tmux {
    /// Discover session metadata and construct the backend with its matching entry targets.
    /// Returns an error if tmux cannot be queried or pane indices cannot be parsed.
    pub async fn discover() -> anyhow::Result<(Self, BTreeMap<String, SessionInfo>)> {
        let mut sessions_format: String = ('a'..='z')
            .map(|letter| format!("#{{@smth.tag.{letter}}}\t"))
            .collect();

        sessions_format.push_str(concat!(
            "#{session_name}\t#{session_attached}\t#{@smth.flag}\t",
            "#{session_last_attached}\t#{@smth.repo}",
        ));

        let panes_format = concat!(
            "#{session_name}\t#{session_id}\t",
            "#{window_id}\t#{window_index}\t",
            "#{pane_id}\t#{pane_index}\t#{pane_active}\t",
            "#{window_bell_flag}\t#{@smth.agent.state}",
        );

        let (sessions_output, panes_output) = try_join!(
            Command::new("tmux")
                .args(["list-sessions", "-F", &sessions_format])
                .output(),
            Command::new("tmux")
                .args(["list-panes", "-a", "-F", panes_format])
                .output(),
        )
        .context("failed to discover tmux session and pane information")?;

        ensure!(
            sessions_output.status.success(),
            "error running 'tmux list-sessions': {}",
            String::from_utf8_lossy(&sessions_output.stderr),
        );

        ensure!(
            panes_output.status.success(),
            "error running 'tmux list-panes': {}",
            String::from_utf8_lossy(&panes_output.stderr),
        );

        let mut sessions = BTreeMap::new();
        let mut targets: BTreeMap<String, Target> = BTreeMap::new();
        for line in String::from_utf8_lossy(&sessions_output.stdout).lines() {
            let mut fields = line.splitn(31, '\t');

            let mut tags = Tags::default();
            for letter in 'a'..='z' {
                if fields.next().is_some_and(is_flag_set) {
                    tags.set(letter.to_string().parse()?, true);
                }
            }

            let fields: Vec<_> = fields.collect();
            let [session, attached, flag, last_attached, repo] = fields[..] else {
                continue;
            };

            let session = session.trim();
            if session.is_empty() {
                continue;
            }

            let attached: usize = attached.trim().parse().unwrap_or_default();
            let repo = repo.trim();
            let repo = if repo.is_empty() {
                None
            } else {
                Some(PathBuf::from(repo))
            };

            sessions.insert(
                session.to_owned(),
                SessionInfo {
                    agents: BTreeMap::new(),
                    alerts: BTreeSet::new(),
                    attached: attached != 0,
                    flagged: is_flag_set(flag),
                    tags,
                    last_attached: last_attached.trim().parse().ok(),
                    repo,
                },
            );
        }

        for line in String::from_utf8_lossy(&panes_output.stdout).lines() {
            let fields: Vec<_> = line.splitn(9, '\t').collect();
            let [
                session,
                session_id,
                window_id,
                window_ix,
                pane_id,
                pane_ix,
                active,
                bell,
                state,
            ] = fields[..]
            else {
                continue;
            };

            let session = session.trim();
            let Some(info) = sessions.get_mut(session) else {
                continue;
            };

            let window_ix = window_ix.trim();
            if bell.trim() == "1" {
                info.alerts.insert(window_ix.to_owned());
            }

            let agent = agent::Agent::parse(state);
            let attention = agent.filter(|a| a.needs_attention());
            if attention.is_some() || (bell == "1" && active == "1") {
                let index = (window_ix.parse()?, pane_ix.parse()?);
                if targets.get(session).is_none_or(|t| index < t.index) {
                    targets.insert(
                        session.to_owned(),
                        Target {
                            session: session_id.to_owned(),
                            window_id: window_id.to_owned(),
                            pane_id: pane_id.to_owned(),
                            index,
                            // Store the raw input state to check during a CAS. Parsing may
                            // normalise the value which would break the CAS check.
                            state: attention.map(|_| state.to_owned()),
                            agent: attention,
                        },
                    );
                }
            }

            let Some(agent) = agent else {
                continue;
            };

            if agent.state == agent::State::Exit {
                continue;
            }

            if agent.needs_attention() {
                info.alerts.insert(window_ix.to_owned());
            }

            let counts = info.agents.entry(agent.state).or_default();
            if agent.acknowledged {
                counts.acknowledged += 1;
            } else {
                counts.unacknowledged += 1;
            }
        }

        Ok((Self { targets }, sessions))
    }

    /// Construct an empty routing snapshot for unit-test fixtures without invoking tmux.
    #[cfg(test)]
    pub(crate) fn empty_for_test() -> Self {
        Self {
            targets: BTreeMap::new(),
        }
    }

    /// Query eligible tmux clients and their derived focus state.
    pub async fn client_snapshot() -> anyhow::Result<ClientSnapshot> {
        let format = concat!(
            "#{client_activity}\t#{client_control_mode}\t#{client_flags}\t",
            "#{client_termfeatures}\t#{focus-events}\t#{client_tty}\t#{pane_id}",
        );

        let output = Command::new("tmux")
            .args(["list-clients", "-F", format])
            .output()
            .await
            .context("failed to discover tmux clients")?;

        ensure!(
            output.status.success(),
            "error running 'tmux list-clients': {}",
            String::from_utf8_lossy(&output.stderr),
        );

        let clients = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let fields: Vec<_> = line.splitn(7, '\t').collect();
                let [activity, control, flags, features, focus_events, tty, pane] = fields[..]
                else {
                    return None;
                };

                let flags: BTreeSet<_> = flags.split(',').collect();
                let tty = tty.trim();
                if control.trim() == "1" || flags.contains("suspended") || tty.is_empty() {
                    return None;
                }

                let supports_focus = features.split(',').any(|feature| feature == "focus");
                Some(ClientInfo {
                    activity: activity.trim().parse().unwrap_or_default(),
                    pane: pane.trim().to_owned(),
                    tty: tty.to_owned(),
                    unfocussed: supports_focus
                        && is_flag_set(focus_events)
                        && !flags.contains("focused"),
                })
            })
            .collect();

        Ok(ClientSnapshot { clients })
    }

    /// Validate that `tmux` is available on `$PATH`.
    pub fn ensure() -> anyhow::Result<()> {
        ensure!(which("tmux").is_ok(), "'tmux' not found in PATH");
        Ok(())
    }

    /// Identify the session containing the invoking pane, not an arbitrary attached client.
    ///
    /// Popups omit `TMUX_PANE`; use the session ID carried in `TMUX` in that case. Returns `None`
    /// outside tmux, or an error if tmux cannot be run, lookup fails, or output is not valid UTF-8.
    pub async fn invoking_session() -> anyhow::Result<Option<String>> {
        let target = env::var_os("TMUX_PANE").or_else(|| {
            let tmux = env::var("TMUX").ok()?;
            let (_, session) = tmux.rsplit_once(',')?;
            Some(format!("${session}").into())
        });

        let Some(target) = target else {
            return Ok(None);
        };

        let output = Command::new("tmux")
            .args(["display-message", "-p", "-t"])
            .arg(target)
            .arg("#{session_name}")
            .output()
            .await
            .context("failed to identify invoking tmux session")?;

        ensure!(
            output.status.success(),
            "could not identify invoking tmux session: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        Ok(Some(
            String::from_utf8(output.stdout)?
                .trim_end_matches('\n')
                .to_owned(),
        ))
    }

    /// Kill an existing tmux session.
    pub async fn kill_session(session: &str) -> anyhow::Result<()> {
        let target = format!("={session}");
        let output = Command::new("tmux")
            .args(["kill-session", "-t", &target])
            .output()
            .await
            .context("failed to kill tmux session")?;

        ensure!(
            output.status.success(),
            "error running 'tmux kill-session': {}",
            String::from_utf8_lossy(&output.stderr),
        );

        Ok(())
    }

    /// Create a detached tmux session.
    pub async fn new_session(session: &str, cwd: &Path) -> anyhow::Result<()> {
        let output = Command::new("tmux")
            .args(["new-session", "-d", "-s", session, "-c"])
            .arg(cwd)
            .output()
            .await
            .context("failed to create tmux session")?;

        ensure!(
            output.status.success(),
            "error running 'tmux new-session': {}",
            String::from_utf8_lossy(&output.stderr),
        );

        Ok(())
    }

    /// Read a tmux user option from one pane.
    pub async fn pane_option(pane: &str, option: &str) -> anyhow::Result<Option<String>> {
        let output = Command::new("tmux")
            .args(["show-options", "-p", "-qv", "-t", pane, option])
            .output()
            .await
            .context("failed to read tmux pane option")?;

        ensure!(
            output.status.success(),
            "error running 'tmux show-options -p': {}",
            String::from_utf8_lossy(&output.stderr),
        );

        let value = String::from_utf8_lossy(&output.stdout);
        let value = value.trim();
        Ok((!value.is_empty()).then(|| value.to_owned()))
    }

    /// Return the name of the session containing `pane`.
    ///
    /// Returns an error if tmux cannot be run, lookup fails, or output is not valid UTF-8.
    pub async fn pane_session(pane: &str) -> anyhow::Result<String> {
        let output = Command::new("tmux")
            .args(["display-message", "-p", "-t", pane, "#{session_name}"])
            .output()
            .await
            .context("failed to identify pane's tmux session")?;

        ensure!(
            output.status.success(),
            "could not identify pane's tmux session: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        Ok(String::from_utf8(output.stdout)?
            .trim_end_matches('\n')
            .to_owned())
    }

    /// Run a shell script in the context of a target pane.
    pub async fn run_shell(target: &str, cwd: &Path, script: &str) -> anyhow::Result<()> {
        let output = Command::new("tmux")
            .args(["run-shell", "-t", target, "-c"])
            .arg(cwd)
            .arg(script)
            .output()
            .await
            .context("failed to run tmux shell command")?;

        ensure!(
            output.status.success(),
            "error running 'tmux run-shell': {}",
            String::from_utf8_lossy(&output.stderr),
        );

        Ok(())
    }

    /// Publish lifecycle and attention metadata with server-side sequence allocation.
    /// Non-attention states and the exit tombstone retain the sequence to prevent identity reuse.
    /// Return an error without publishing if sequence allocation would exceed `MAX_SEQUENCE`,
    /// or if the tmux command fails.
    pub async fn set_agent_state(pane: &str, state: agent::State) -> anyhow::Result<()> {
        let sequence = ifexpr(
            &matchr(STATE_OPTION, r#"^[^ ]+ [0-9]+( \.)?$"#),
            &extract(STATE_OPTION, r#"[^0-9]"#, ""),
            "0",
        );

        let name = state.value();
        let attention = state.needs_attention();
        let value = if attention {
            format!("{name} {}", binop("e|+|0", &sequence, "1"))
        } else {
            format!("{name} {sequence}")
        };

        let arg = |value: &str| Cmd::String(value.to_owned());
        let args = |args: &[&str]| Cmd::Array(args.iter().map(|a| arg(a)).collect());
        let update = args(&["set-option", "-pF", "-t", pane, STATE_OPTION, &value]);

        let command = if attention {
            let condition = binop("e|<=", &sequence, &(MAX_SEQUENCE - 1).to_string());
            let error = args(&["display-message", "-p", "agent sequence exhausted"]);

            Cmd::Array(vec![
                arg("if-shell"),
                arg("-F"),
                arg("-t"),
                arg(pane),
                arg(&condition),
                update,
                error,
            ])
        } else {
            update
        };

        let output = Command::new("tmux")
            .args(command.args(&BTreeMap::new())?)
            .output()
            .await
            .context("failed to publish agent state")?;

        ensure!(
            output.status.success(),
            "failed to publish agent state: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        ensure!(
            output.stdout.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stdout).trim()
        );

        Ok(())
    }

    /// Set or clear smth's manual flag on a tmux session.
    pub async fn set_flag(session: &str, flagged: bool) -> anyhow::Result<()> {
        let value = if flagged { "1" } else { "" };
        Self::set_option(session, "@smth.flag", value).await
    }

    /// Set a tmux session option.
    pub async fn set_option<V: AsRef<OsStr> + ?Sized>(
        session: &str,
        option: &str,
        value: &V,
    ) -> anyhow::Result<()> {
        let output = Command::new("tmux")
            .args(["set-option", "-t", &format!("={session}:"), option])
            .arg(value)
            .output()
            .await
            .context("failed to set tmux session option")?;

        ensure!(
            output.status.success(),
            "error running 'tmux set-option': {}",
            String::from_utf8_lossy(&output.stderr),
        );

        Ok(())
    }

    /// Set a tmux pane option.
    pub async fn set_pane_option<V: AsRef<OsStr> + ?Sized>(
        pane: &str,
        option: &str,
        value: &V,
    ) -> anyhow::Result<()> {
        let output = Command::new("tmux")
            .args(["set-option", "-p", "-t", pane, option])
            .arg(value)
            .output()
            .await
            .context("failed to set tmux pane option")?;

        ensure!(
            output.status.success(),
            "error running 'tmux set-option -p': {}",
            String::from_utf8_lossy(&output.stderr),
        );

        Ok(())
    }

    /// Set one session tag without reading or replacing any other membership.
    pub async fn set_tag(session: &str, tag: Tag, enabled: bool) -> anyhow::Result<()> {
        Self::set_option(
            session,
            &format!("@smth.tag.{tag}"),
            if enabled { "1" } else { "" },
        )
        .await
    }

    /// Return the active tmux server socket path.
    pub async fn socket_path() -> anyhow::Result<String> {
        let output = Command::new("tmux")
            .args(["display-message", "-p", "#{socket_path}"])
            .output()
            .await
            .context("failed to discover tmux socket path")?;

        ensure!(
            output.status.success(),
            "error running 'tmux display-message': {}",
            String::from_utf8_lossy(&output.stderr),
        );

        let socket = String::from_utf8_lossy(&output.stdout);
        let socket = socket.trim();
        ensure!(!socket.is_empty(), "tmux returned an empty socket path");
        Ok(socket.to_owned())
    }

    /// Prepare an owned switch command from the cached target and acknowledgement receipt.
    /// Later discovery cannot change the command. Without a target, preserve the active pane.
    /// The returned future executes the command and reports any switch failure.
    pub fn switch_client(
        &self,
        session: &str,
    ) -> impl Future<Output = anyhow::Result<()>> + Send + use<> {
        let attention = self.targets.get(session);
        let target = attention.map_or_else(|| format!("={session}:"), Target::target);

        let mut command = Command::new("tmux");
        command.args(["switch-client", "-t", &target]);

        if let Some(Target {
            pane_id,
            state: Some(state),
            agent: Some(agent),
            ..
        }) = attention
        {
            let mut agent = *agent;
            agent.acknowledged = true;

            let current = format!("#{{{STATE_OPTION}}}");
            let acknowledgement = ifexpr(&binop("==", &current, state), &agent.value(), &current);
            command.args([
                ";",
                "set-option",
                "-pF",
                "-t",
                pane_id,
                STATE_OPTION,
                &acknowledgement,
            ]);
        }

        async move {
            let output = command
                .output()
                .await
                .context("failed to switch tmux client")?;

            ensure!(
                output.status.success(),
                "error running 'tmux switch-client': {}",
                String::from_utf8_lossy(&output.stderr),
            );

            Ok(())
        }
    }

    /// Unset a tmux pane option.
    pub async fn unset_pane_option(pane: &str, option: &str) -> anyhow::Result<()> {
        let output = Command::new("tmux")
            .args(["set-option", "-p", "-u", "-t", pane, option])
            .output()
            .await
            .context("failed to unset tmux pane option")?;

        ensure!(
            output.status.success(),
            "error running 'tmux set-option -p -u': {}",
            String::from_utf8_lossy(&output.stderr),
        );

        Ok(())
    }
}

impl Target {
    /// Format the stable session/window/pane address for tmux commands.
    fn target(&self) -> String {
        format!("{}:{}.{}", self.session, self.window_id, self.pane_id)
    }
}

/// Build a binary tmux format expression; numeric operators include the `e|` prefix.
fn binop(op: &str, left: &str, right: &str) -> String {
    format!("#{{{op}:{left},{right}}}")
}

/// Build a tmux regex substitution over an option's value.
fn extract(opt: &str, patt: &str, repl: &str) -> String {
    format!("#{{s/{patt}/{repl}/:{opt}}}")
}

/// Build a tmux conditional expression selecting between two values.
fn ifexpr(cond: &str, then: &str, else_: &str) -> String {
    format!("#{{?{cond},{then},{else_}}}")
}

/// Return whether a tmux user option value counts as an enabled flag.
fn is_flag_set(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty() && !matches!(value, "0" | "false" | "no" | "off")
}

/// Build a tmux regex-match expression over an option's value.
fn matchr(opt: &str, patt: &str) -> String {
    format!("#{{m/r:{patt},#{{{opt}}}}}")
}
