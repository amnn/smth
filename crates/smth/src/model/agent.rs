// Copyright (c) Ashok Menon
// SPDX-License-Identifier: Apache-2.0

//! Agent lifecycle state shared by metadata discovery and publishing.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::AddAssign;

use clap::ValueEnum as _;

/// Largest sequence that tmux's double-precision format arithmetic can increment exactly.
pub const MAX_SEQUENCE: u64 = (1 << 53) - 1;

/// `tmux` pane option used to publish lifecycle, signal identity, and acknowledgement.
pub const STATE_OPTION: &str = "@smth.agent.state";

/// A pane's `state [sequence [ . ]]` record. Missing suffixes mean zero and unacknowledged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Agent {
    /// Lifecycle state; `Exit` is an untracked tombstone, invisible to summaries.
    pub state: State,
    /// Retained across all states, including exit, to prevent reuse of a signal identity.
    pub sequence: u64,
    /// Whether smth has selected this signal; independent of the lifecycle state.
    pub acknowledged: bool,
}

/// Counts for one lifecycle state, split by acknowledgement rather than signal identity.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Counts {
    /// Includes non-attention states such as running and idle, not just outstanding attention.
    pub unacknowledged: usize,
    pub acknowledged: usize,
}

/// Lifecycle state published by an agent harness.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Ord, PartialOrd, clap::ValueEnum)]
pub enum State {
    /// The harness is ready, but no agent run has started.
    Idle,

    /// The agent is actively processing a request.
    Running,

    /// The agent is blocked waiting for user input.
    Waiting,

    /// The most recent agent run completed successfully.
    Succeeded,

    /// The most recent agent run failed.
    Failed,

    /// The agent has exited.
    Exit,
}

/// Counts grouped by lifecycle state, independent of signal sequence numbers.
pub type Summary = BTreeMap<State, Counts>;

impl Agent {
    /// Read a legacy bare state or optional space-separated sequence and `.` suffix.
    /// Reject malformed records, non-attention acknowledgements, and inexact sequence arithmetic.
    pub fn parse(value: &str) -> Option<Self> {
        let mut fields = value.split(' ');

        let state = State::parse(fields.next()?)?;
        let sequence = fields.next().map_or(Some(0), parse_sequence)?;
        let acknowledged = match fields.next() {
            None => false,
            Some(".") if state.needs_attention() => true,
            Some(_) => return None,
        };

        if fields.next().is_some() {
            return None;
        }

        Some(Self {
            state,
            sequence,
            acknowledged,
        })
    }

    /// Whether this record represents outstanding attention, rather than an acknowledged signal.
    pub fn needs_attention(self) -> bool {
        self.state.needs_attention() && !self.acknowledged
    }

    /// Serialize a record with an explicit sequence and an optional acknowledgement marker.
    pub fn value(self) -> String {
        let mut value = format!("{} {}", self.state.value(), self.sequence);
        if self.acknowledged {
            value.push_str(" .");
        }

        value
    }
}

impl Counts {
    /// Total agents in this lifecycle state, regardless of acknowledgement.
    pub fn total(self) -> usize {
        self.unacknowledged + self.acknowledged
    }
}

impl State {
    /// Parse a bare lifecycle name, without the optional signal and acknowledgement suffixes.
    pub fn parse(value: &str) -> Option<Self> {
        Self::from_str(value, false).ok()
    }

    /// Whether this state indicates that the agent needs attending to by the user to continue
    /// making progress.
    pub fn needs_attention(self) -> bool {
        matches!(self, Self::Waiting | Self::Succeeded | Self::Failed)
    }

    /// Return the stable lifecycle name stored at the start of the tmux pane option.
    pub fn value(self) -> String {
        self.to_possible_value()
            .expect("agent state variants should have clap values")
            .get_name()
            .to_owned()
    }
}

impl AddAssign for Counts {
    fn add_assign(&mut self, other: Self) {
        self.unacknowledged += other.unacknowledged;
        self.acknowledged += other.acknowledged;
    }
}

impl fmt::Display for State {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let summary = match self {
            Self::Idle => "Agent is idle",
            Self::Running => "Agent is running",
            Self::Waiting => "Agent is waiting for input",
            Self::Succeeded => "Agent completed successfully",
            Self::Failed => "Agent failed",
            Self::Exit => "Agent has exited",
        };
        formatter.write_str(summary)
    }
}

/// Parse a sequence number.
///
/// Sequence numbers aer non-negative integers that fit in an `f64` without loss of precision.
fn parse_sequence(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let sequence = value.parse().ok()?;
    if sequence > MAX_SEQUENCE {
        return None;
    }

    Some(sequence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attention_records_accept_optional_suffixes() {
        for (value, sequence, acknowledged) in [
            ("waiting", 0, false),
            ("waiting 7", 7, false),
            ("waiting 0 .", 0, true),
            ("waiting 7 .", 7, true),
        ] {
            let agent = Agent::parse(value).unwrap();

            assert_eq!(agent.state, State::Waiting);
            assert_eq!(agent.sequence, sequence);
            assert_eq!(agent.acknowledged, acknowledged);
            assert_eq!(agent.needs_attention(), !acknowledged);
            assert_eq!(Agent::parse(&agent.value()), Some(agent));
        }

        for state in State::value_variants() {
            for (suffix, sequence) in [("", 0), (" 0", 0), (" 7", 7)] {
                let value = format!("{}{suffix}", state.value());
                let agent = Agent::parse(&value).unwrap();

                assert_eq!(agent.state, *state);
                assert_eq!(agent.value(), format!("{} {sequence}", state.value()));
                assert_eq!(Agent::parse(&agent.value()), Some(agent));
            }
        }

        for value in ["exit", "exit 7"] {
            let agent = Agent::parse(value).unwrap();

            assert_eq!(agent.state, State::Exit);
            assert!(!agent.needs_attention());
            assert_eq!(agent.value(), format!("exit {}", agent.sequence));
        }
    }

    #[test]
    fn counts_preserve_both_groups_when_aggregating() {
        let mut counts = Counts::default();
        assert_eq!(counts.total(), 0);
        counts += Counts {
            unacknowledged: 1,
            acknowledged: 2,
        };
        counts += Counts {
            unacknowledged: 3,
            acknowledged: 4,
        };
        assert_eq!(
            counts,
            Counts {
                unacknowledged: 4,
                acknowledged: 6
            }
        );
        assert_eq!(counts.total(), 10);
    }

    #[test]
    fn display_returns_default_summary() {
        assert_eq!(State::Idle.to_string(), "Agent is idle");
        assert_eq!(State::Running.to_string(), "Agent is running");
        assert_eq!(State::Waiting.to_string(), "Agent is waiting for input");
        assert_eq!(State::Succeeded.to_string(), "Agent completed successfully");
        assert_eq!(State::Failed.to_string(), "Agent failed");
        assert_eq!(State::Exit.to_string(), "Agent has exited");
    }

    #[test]
    fn invalid_attention_records_are_ignored() {
        for value in [
            "",
            "unknown",
            "waiting .",
            "waiting -1",
            "waiting +1",
            "waiting 9007199254740992",
            "waiting 18446744073709551616",
            "waiting 1 true",
            "waiting 1 . extra",
            "running 1 .",
            "exit 1 .",
            "waiting  1",
            "waiting ",
        ] {
            assert_eq!(Agent::parse(value), None, "{value}");
        }
        assert!(Agent::parse(&format!("waiting {MAX_SEQUENCE}")).is_some());
    }

    #[test]
    fn option_values_round_trip() {
        for state in State::value_variants() {
            assert_eq!(State::parse(&state.value()), Some(*state));
        }
    }

    #[test]
    fn unknown_option_value_is_ignored() {
        assert_eq!(State::parse("unknown"), None);
    }
}
