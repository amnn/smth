// Copyright (c) Ashok Menon
// SPDX-License-Identifier: Apache-2.0

//! Session serialization schema for non-interactive inspection.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Serialize;

use crate::model::agent;

/// Serialized counts for one lifecycle state, omitting acknowledgement groups with no agents.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AgentCounts {
    #[serde(skip_serializing_if = "is_zero")]
    pub unacknowledged: usize,

    #[serde(skip_serializing_if = "is_zero")]
    pub acknowledged: usize,
}

/// Serialized metadata for one live session or repository checkout candidate.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SerializedSession {
    /// Normalized default-workspace path used to target this repository family; omitted when
    /// absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<PathBuf>,

    /// Plain tmux session or named workspace; omitted for a default workspace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Existing checkout attached to this entry; omitted when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,

    /// Actual tmux name used by a live session or reserved for this candidate.
    pub tmux: String,

    /// Whether the tmux session currently exists.
    pub live: bool,

    /// Whether this entry represents a named workspace that can be deleted.
    pub deletable: bool,

    /// Whether this checkout has a persisted pending-deletion marker.
    pub pending_deletion: bool,

    /// Manual flag state for live sessions; omitted for non-live candidates.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flagged: Option<bool>,

    /// Alphabetical tag memberships; omitted for non-live candidates.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<char>>,

    /// Tmux windows with native alerts or unacknowledged agent attention.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub attention: BTreeSet<String>,

    /// Nonempty lifecycle counts split by acknowledgement, excluding exit tombstones.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, AgentCounts>,
}

impl AgentCounts {
    /// Convert a lifecycle count to its serialized representation, omitting empty states.
    pub(crate) fn new(counts: agent::Counts) -> Option<Self> {
        if counts.unacknowledged == 0 && counts.acknowledged == 0 {
            return None;
        }

        Some(Self {
            unacknowledged: counts.unacknowledged,
            acknowledged: counts.acknowledged,
        })
    }
}

/// Whether a count should be omitted from serialized output.
fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_counts_are_omitted() {
        assert_eq!(AgentCounts::new(agent::Counts::default()), None);
    }

    #[test]
    fn nonempty_counts_omit_zero_fields() {
        for (unacknowledged, acknowledged, expected) in [
            (1, 0, serde_json::json!({"unacknowledged": 1})),
            (0, 2, serde_json::json!({"acknowledged": 2})),
            (
                1,
                2,
                serde_json::json!({"unacknowledged": 1, "acknowledged": 2}),
            ),
        ] {
            let counts = AgentCounts::new(agent::Counts {
                unacknowledged,
                acknowledged,
            })
            .unwrap();
            assert_eq!(serde_json::to_value(counts).unwrap(), expected);
        }
    }
}
