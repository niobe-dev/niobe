// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The agents at work, as the Agents pane under the Editor's tree lists
//! them: a row for each, for as long as it is at work — the session's own
//! while a turn runs, a sub-agent while it runs — not for each call.
//!
//! A row is what the agent is doing, opened by a glyph — `✎` changing a
//! file, `»` reading or searching one, `$` running a shell command, a dim
//! `·` between calls — then its tag, the file or command, and how long it
//! has been at work. Where the pane is narrow the file or command is cut
//! first, a path at its front so its name stays, then the time; never the
//! tag, which is what tells one row from another.

use std::collections::HashMap;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use niobe_core::OpenTouch;
use niobe_core::{AgentId, SessionState, ToolCallId};

use super::marks::Doing;
use crate::app::Call;
use crate::clock::{self, Stamp};
use crate::text;
use crate::theme::Theme;

/// The most of what an agent does a row keeps, in bytes: a shell command's
/// first line can be megabytes, and the row is drawn every frame.
pub(crate) const MOST_DOING_BYTES: usize = 4 * 1024;

/// The most agents the pane lists; past it the last row counts the rest.
pub(crate) const MOST_ROWS: usize = 6;

/// The cells the time an agent has been at work is right-aligned in: as
/// wide as `59m 59s` and as `running`.
const ELAPSED: usize = 7;

/// The cells between an agent's tag and what it is doing.
const GAP: usize = 2;

/// What an agent at work is doing, as its row's glyph says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Glyph {
    /// At work on a file or directory, or in a call that names none: what
    /// it does there, an edit a question waits on being reading.
    At(Doing),
    /// Running a shell command.
    Shell,
    /// No call open: thinking, or writing its reply.
    Between,
}

/// One agent at work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentRow {
    /// What it is doing.
    pub(crate) glyph: Glyph,
    /// The tag the transcript names it by.
    pub(crate) tag: String,
    /// The file it works in, the command it runs, or the call in a few
    /// words; empty between calls.
    pub(crate) doing: String,
    /// Whether [`AgentRow::doing`] is a path, which is cut at its front.
    pub(crate) path: bool,
    /// When it started this stretch of work, where the shell had a clock.
    pub(crate) since: Option<Stamp>,
}

/// What a call at work is, as the shell keeps it: the tool its row heads
/// with, and the call.
pub(crate) type CallOf<'a> = (&'a str, &'a Call);

/// The agents at work, as the pane lists them: the session's own while a
/// turn runs, at work since `turn_since`, then each sub-agent `running`, in
/// the order they started, with the time each started.
///
/// What each does is its newest call in flight, by the fold
/// ([`SessionState::newest_in_flight_by_agent`], read once for every row):
/// where `touches` — the fold's
/// [`SessionState::open_touches`] — say that call works, or else what `call`
/// says of it, and between calls where it has none. `tag` names an agent:
/// the session's own for `None`.
pub(crate) fn at_work<'a>(
    session: &SessionState,
    touches: &[OpenTouch<'_>],
    turn_since: Option<Stamp>,
    running: impl IntoIterator<Item = (&'a AgentId, Option<Stamp>)>,
    call: impl Fn(&ToolCallId) -> Option<CallOf<'a>>,
    tag: impl Fn(Option<&AgentId>) -> String,
) -> Vec<AgentRow> {
    let mut first: HashMap<&ToolCallId, &OpenTouch<'_>> = HashMap::new();
    for touch in touches {
        first.entry(touch.call).or_insert(touch);
    }
    let newest = session.newest_in_flight_by_agent();
    let row_of = |agent: Option<&AgentId>, since: Option<Stamp>| {
        let open = newest.get(&agent).copied().and_then(|id| {
            let (head, call) = call(id).filter(|(_, call)| call.running())?;
            Some((id, head, call))
        });
        let (glyph, doing, path) = match open {
            None => (Glyph::Between, String::new(), false),
            Some((id, head, call)) => match first.get(id) {
                Some(touch) => (
                    Glyph::At(Doing::of(touch.kind, call.asked)),
                    held(touch.path),
                    true,
                ),
                None if call.programs.is_some() && !call.asked => {
                    (Glyph::Shell, held(&call.what), false)
                }
                None => (
                    Glyph::At(Doing::Reading),
                    held(&crate::doing::brief(head, call)),
                    false,
                ),
            },
        };
        AgentRow {
            glyph,
            tag: tag(agent),
            doing,
            path,
            since,
        }
    };
    let mut rows = Vec::new();
    if session.turn_running() {
        rows.push(row_of(None, turn_since));
    }
    rows.extend(
        running
            .into_iter()
            .map(|(agent, since)| row_of(Some(agent), since)),
    );
    rows
}

/// The start of `doing` a row keeps: all of it, or its first
/// [`MOST_DOING_BYTES`] cut at a character's boundary.
fn held(doing: &str) -> String {
    let mut end = doing.len().min(MOST_DOING_BYTES);
    while !doing.is_char_boundary(end) {
        end -= 1;
    }
    doing.get(..end).unwrap_or_default().to_owned()
}

/// The pane's rows for `agents`, `width` cells wide, the time each has been
/// at work read against `now`: the first [`MOST_ROWS`] of them, or one fewer
/// and a row counting the rest.
pub(crate) fn rows(
    agents: &[AgentRow],
    width: usize,
    now: Option<Stamp>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let tags = agents
        .iter()
        .map(|agent| text::width(&text::controls_shown(&agent.tag)))
        .max()
        .unwrap_or(0);
    let shown = match agents.len() > MOST_ROWS {
        true => MOST_ROWS - 1,
        false => agents.len(),
    };
    let mut rows: Vec<Line<'static>> = agents
        .iter()
        .take(shown)
        .map(|agent| row(agent, tags, width, now, theme))
        .collect();
    if agents.len() > shown {
        rows.push(Line::styled(
            format!("+{} more", agents.len() - shown),
            Style::new().fg(theme.dim),
        ));
    }
    rows
}

/// One agent's row, its tag padded to `tags` cells: see [`rows`].
fn row(
    agent: &AgentRow,
    tags: usize,
    width: usize,
    now: Option<Stamp>,
    theme: &Theme,
) -> Line<'static> {
    let (glyph, style) = glyph(agent.glyph, theme);
    let tag = text::pad(&text::controls_shown(&agent.tag), tags);
    let lead = text::width(glyph) + 1 + text::width(&tag);
    let elapsed = agent
        .since
        .zip(now)
        .and_then(|(since, now)| now.since(since))
        .map_or_else(|| "running".to_owned(), clock::spent);
    // The time keeps its column while what the agent does has a cell left
    // beside it, and goes before the tag would have to.
    let timed = width > lead + GAP + 1 + ELAPSED;
    let room = match timed {
        true => width - lead - GAP - 1 - ELAPSED,
        false => width.saturating_sub(lead + GAP),
    };
    let said = text::controls_shown(&agent.doing);
    let doing = match agent.path {
        true => text::truncate_start(&said, room),
        false => text::truncate(&said, room),
    };
    let mut spans = vec![
        Span::styled(glyph, style),
        Span::raw(" "),
        Span::styled(tag, Style::new().fg(theme.fg)),
    ];
    if !doing.is_empty() || timed {
        spans.push(Span::raw(" ".repeat(GAP)));
        spans.push(Span::styled(doing.clone(), Style::new().fg(theme.fg)));
    }
    if timed {
        let fill = room.saturating_sub(text::width(&doing)) + 1;
        spans.push(Span::raw(" ".repeat(fill)));
        spans.push(Span::styled(
            format!("{elapsed:>ELAPSED$}"),
            Style::new().fg(theme.dim),
        ));
    }
    Line::from(spans)
}

/// The glyph a row opens with, and its style.
fn glyph(glyph: Glyph, theme: &Theme) -> (&'static str, Style) {
    match glyph {
        Glyph::At(Doing::Editing) => ("✎", Style::new().fg(theme.hot).add_modifier(Modifier::BOLD)),
        Glyph::At(Doing::Reading) => ("»", Style::new().fg(theme.tool)),
        Glyph::Shell => ("$", Style::new().fg(theme.command)),
        Glyph::Between => ("·", Style::new().fg(theme.dim)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn row(glyph: Glyph, tag: &str, doing: &str, path: bool) -> AgentRow {
        AgentRow {
            glyph,
            tag: tag.to_owned(),
            doing: doing.to_owned(),
            path,
            since: Some(Stamp::new(SystemTime::UNIX_EPOCH, None)),
        }
    }

    fn drawn(agents: &[AgentRow], width: usize, seconds: u64) -> Vec<String> {
        let now = Stamp::new(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds), None);
        rows(agents, width, Some(now), &crate::theme::cyber())
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn each_row_is_a_glyph_the_tag_padded_what_it_does_and_the_time_at_the_edge() {
        let agents = [
            row(Glyph::At(Doing::Editing), "claude", "src/lib.rs", true),
            row(Glyph::Shell, "review", "cargo test", false),
            row(Glyph::Between, "explore", "", false),
        ];
        let rows = drawn(&agents, 40, 75);
        assert!(
            rows.iter().all(|row| text::width(row) == 40),
            "each row fills the pane: {rows:?}"
        );
        assert_eq!(
            rows,
            [
                "✎ claude   src/lib.rs             1m 15s",
                "$ review   cargo test             1m 15s",
                "· explore                         1m 15s",
            ]
        );
    }

    #[test]
    fn a_narrow_pane_cuts_the_path_at_its_front_then_drops_the_time_but_never_the_tag() {
        let agents = [row(
            Glyph::At(Doing::Reading),
            "claude",
            "crates/niobe-tui/src/editor.rs",
            true,
        )];
        assert_eq!(drawn(&agents, 30, 5), ["» claude  …c/editor.rs      5s"]);
        assert_eq!(drawn(&agents, 14, 5), ["» claude  ….rs"]);
        assert_eq!(drawn(&agents, 9, 5), ["» claude"]);
    }

    #[test]
    fn a_command_is_cut_at_its_end() {
        let agents = [row(Glyph::Shell, "claude", "cargo test --workspace", false)];
        assert_eq!(drawn(&agents, 28, 5), ["$ claude  cargo tes…      5s"]);
    }

    #[test]
    fn past_the_most_rows_the_last_counts_the_rest() {
        let agents: Vec<AgentRow> = (0..9)
            .map(|n| row(Glyph::Between, &format!("a{n}"), "", false))
            .collect();
        let rows = drawn(&agents, 20, 1);
        assert_eq!(rows.len(), MOST_ROWS);
        assert_eq!(rows[MOST_ROWS - 1], "+4 more");
        assert_eq!(drawn(&agents[..MOST_ROWS], 20, 1).len(), MOST_ROWS);
    }

    #[test]
    fn without_a_clock_the_time_says_the_agent_is_running() {
        let mut agent = row(Glyph::At(Doing::Reading), "claude", "a.rs", true);
        agent.since = None;
        let rows: Vec<String> = rows(&[agent], 24, None, &crate::theme::cyber())
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();
        assert_eq!(rows, ["» claude  a.rs   running"]);
    }

    /// The terminal is kept safe frame-wide, which drops a control; the row
    /// shows it instead, so the operator reads what the command holds.
    #[test]
    fn a_control_in_what_an_agent_does_is_shown_rather_than_dropped() {
        let agents = [row(Glyph::Shell, "claude", "printf '\x1b[31m'", false)];
        let rows = drawn(&agents, 40, 5);
        assert!(rows[0].contains("printf '\u{241b}[31m'"), "{rows:?}");
    }

    #[test]
    fn what_an_agent_does_is_held_to_its_most_at_a_characters_boundary() {
        let long = format!("a{}", "é".repeat(MOST_DOING_BYTES));
        let kept = held(&long);
        assert_eq!(kept.len(), MOST_DOING_BYTES - 1);
        assert_eq!(held("cargo test"), "cargo test");
    }

    #[test]
    fn the_glyph_says_in_its_colour_what_the_agent_does() {
        let theme = &crate::theme::cyber();
        let glyph_style =
            |glyph| rows(&[row(glyph, "claude", "x", false)], 30, None, theme)[0].spans[0].style;
        assert_eq!(
            glyph_style(Glyph::At(Doing::Editing)),
            Style::new().fg(theme.hot).add_modifier(Modifier::BOLD)
        );
        assert_eq!(
            glyph_style(Glyph::At(Doing::Reading)),
            Style::new().fg(theme.tool)
        );
        assert_eq!(glyph_style(Glyph::Shell), Style::new().fg(theme.command));
        assert_eq!(glyph_style(Glyph::Between), Style::new().fg(theme.dim));
    }
}
