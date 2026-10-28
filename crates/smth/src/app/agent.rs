// Copyright (c) Ashok Menon
// SPDX-License-Identifier: Apache-2.0

//! Compact lifecycle-state summary shared by session rows and their header.

use ratatui::style::Color;
use ratatui::style::Style;
use ratatui::style::Stylize as _;
use ratatui::text::Line;
use ratatui::text::Span;

use crate::model::agent;

const STATES: [agent::State; 5] = [
    agent::State::Waiting,
    agent::State::Failed,
    agent::State::Succeeded,
    agent::State::Running,
    agent::State::Idle,
];

/// Render a right-aligned lifecycle summary, or an empty line when no agents are tracked.
///
/// States appear as waiting, failed, succeeded, running, then idle. Acknowledged groups and
/// separators use dimmed default text; pending groups remain bright. When `selected`, state colours are
/// pre-inverted so the surrounding row inversion keeps them in the foreground.
pub(super) fn summary(summary: &agent::Summary, selected: bool) -> Line<'static> {
    let mut line = Line::default();

    let mut separator = " ";
    for state in STATES {
        let Some(glyph) = glyph(state) else {
            continue;
        };

        let Some(counts) = summary.get(&state) else {
            continue;
        };

        for (count, style) in [
            (counts.unacknowledged, style(state, selected)),
            (counts.acknowledged, Style::new().dim()),
        ] {
            if count == 0 {
                continue;
            }

            line += Span::raw(separator).dim();
            separator = " · ";

            let text = if count == 1 {
                glyph.to_owned()
            } else {
                format!("{glyph} {count}")
            };

            line += Span::styled(text, style);
        }
    }

    if separator != " " {
        line += Span::raw(" ").dim();
    }

    line.right_aligned()
}

/// Return the fixed glyph for a tracked lifecycle state, or none for exit tombstones.
fn glyph(state: agent::State) -> Option<&'static str> {
    Some(match state {
        agent::State::Waiting => "⏸",
        agent::State::Failed => "×",
        agent::State::Succeeded => "✔",
        agent::State::Running => "▶",
        agent::State::Idle => "○",
        agent::State::Exit => return None,
    })
}

/// Return a lifecycle-state style, pre-inverted when rendered on a selected row.
fn style(state: agent::State, selected: bool) -> Style {
    let colour = match state {
        agent::State::Waiting => Color::LightYellow,
        agent::State::Failed => Color::LightRed,
        agent::State::Succeeded => Color::LightGreen,
        agent::State::Running => Color::LightCyan,
        agent::State::Idle | agent::State::Exit => return Style::new(),
    };

    if selected {
        Style::new().bg(colour)
    } else {
        Style::new().fg(colour)
    }
}
