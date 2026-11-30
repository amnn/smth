// Copyright (c) Ashok Menon
// SPDX-License-Identifier: Apache-2.0

//! CLI support for publishing agent lifecycle state to tmux.

use std::env;

use anyhow::Context as _;
use tracing::debug;

use smth::agent;
use smth::cmd::notify;
use smth::cmd::tmux::Tmux;
use smth::config::NotificationConfig;

/// Arguments for updating agent metadata on the current tmux pane.
#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// Print help.
    #[arg(short, long, action = clap::ArgAction::Help)]
    help: Option<bool>,

    /// Agent tracking action or lifecycle state.
    #[arg(value_enum)]
    action: agent::State,

    /// Optional one-shot title for a notification triggered by this transition.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    title: Option<String>,

    /// Optional one-shot summary for a notification triggered by this transition.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    summary: Option<String>,
}

impl Args {
    /// Apply the requested tracking action or lifecycle state to the pane that invoked `smth`.
    pub(crate) async fn run(self, config: &NotificationConfig) -> anyhow::Result<()> {
        let pane = env::var("TMUX_PANE")
            .context("'smth agent' must be run from inside a tmux pane ($TMUX_PANE is unset)")?;

        Tmux::ensure()?;

        // Try to fetch the previous state to detect whether we need to send a notification.
        let previous = if config.enabled() && self.action.needs_attention() {
            Tmux::pane_option(&pane, agent::STATE_OPTION).await
        } else {
            Ok(None)
        };

        Tmux::set_agent_state(&pane, self.action).await?;

        // If the next action does not need attention, try to clear a pending notification for this
        // pane, and exit early.
        let state = self.action;
        if !state.needs_attention() {
            if !config.clear.is_empty()
                && let Err(err) = notify::clear(&config.clear, &pane).await
            {
                debug!(?err, pane, "failed to clear agent notification");
            }
            return Ok(());
        }

        // A notification is only sent when the state transitions from a non-attention state to an
        // attention state.
        if previous
            .ok()
            .flatten()
            .as_deref()
            .and_then(agent::Agent::parse)
            .map(|agent| agent.state)
            .is_some_and(|a| a.needs_attention())
        {
            return Ok(());
        };

        let summary = self.summary.as_deref().or(match state {
            agent::State::Waiting => Some("Agent is waiting for user input"),
            agent::State::Succeeded => Some("Agent run completed successfully"),
            agent::State::Failed => Some("Agent run failed"),
            _ => None,
        });

        if let Err(err) = notify::send(config, &pane, state, self.title.as_deref(), summary).await {
            debug!(?err, pane, "failed to deliver agent notification");
        }

        Ok(())
    }
}
