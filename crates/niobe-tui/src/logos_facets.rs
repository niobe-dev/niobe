// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The facets of one part as rows: its decisions, the work done on it, and
//! the tokens each model spent on it. The Logos view's panel and the
//! Editor's card draw them alike, from the one answer.
//!
//! What is compared is a bar and what is read is the figure beside it: the
//! work by type, each bar as long as the lines it changed, added and removed
//! in a diff's colours; and the tokens by model, the most first. A bar is the
//! upper half of a row under the row that names it, so no two bars touch
//! however many follow each other, and each reads as its name's.
//!
//! Every figure is Logos' own. The one sum made here is the tokens a model's
//! bar stands for, input, output and cache writes together, which is what
//! Logos counts as a part's tokens ([`crate::logos::Totals::tokens`]); the
//! parts of it are listed with the rest of the detail.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::logos::{Decided, Facets, ModelTokens, Whose};
use crate::text;
use crate::theme::Theme;
use crate::ui::compact;
use crate::usage;

/// How many decisions are listed before the detail lists them all.
const DECISIONS_SHOWN: usize = 3;

/// The column the commits start at, past the longest type of work's name.
const WORK_NAME: usize = 12;

/// The Editor's card as the lines it draws, `width` cells wide: the facets
/// of the part `asked` names, as the view's panel draws a part's, under the
/// part Logos found holding the line, or that it is being read, or why it
/// could not be.
pub(crate) fn card_lines(
    asked: &str,
    read: Option<&Result<Facets, String>>,
    detail: bool,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let asked_line = |kind: &str| named(asked, kind, width, theme);
    match read {
        None => vec![
            asked_line("card"),
            dim("Reading the part from Logos…", width, theme),
        ],
        Some(Err(why)) => vec![
            asked_line("card"),
            dim(
                &format!("Logos could not read the part: {why}"),
                width,
                theme,
            ),
        ],
        Some(Ok(facets)) => {
            let mut lines = vec![
                named(&facets.part, &facets.kind, width, theme),
                Line::default(),
            ];
            lines.extend(facet_lines(facets, detail, width, theme));
            lines.push(Line::default());
            lines.push(dim(
                "d detail · PgUp PgDn scroll · l or Esc closes",
                width,
                theme,
            ));
            lines
        }
    }
}

/// A part's name and kind in one line of text, as a title says them.
pub(crate) fn part_title(part: &str, kind: &str) -> String {
    format!(
        "{} · {}",
        text::controls_shown(part),
        text::controls_shown(kind)
    )
}

fn named(part: &str, kind: &str, width: usize, theme: &Theme) -> Line<'static> {
    Line::styled(
        text::truncate(&part_title(part, kind), width),
        Style::default()
            .fg(theme.title)
            .add_modifier(Modifier::BOLD),
    )
}

/// The facets of a part, each under a rule but the first; with `detail`,
/// every decision with its reason, and each model's tokens by kind.
pub(crate) fn facet_lines(
    facets: &Facets,
    detail: bool,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    decision_lines(&mut lines, facets, detail, width, theme);
    lines.push(rule(width, theme));
    work_lines(&mut lines, facets, width, theme);
    lines.push(rule(width, theme));
    token_lines(&mut lines, facets, detail, width, theme);
    lines
}

pub(crate) fn rule(width: usize, theme: &Theme) -> Line<'static> {
    Line::styled("─".repeat(width), Style::default().fg(theme.frame))
}

pub(crate) fn dim(words: &str, width: usize, theme: &Theme) -> Line<'static> {
    Line::styled(text::truncate(words, width), Style::default().fg(theme.dim))
}

pub(crate) fn plain(words: &str, width: usize, theme: &Theme) -> Line<'static> {
    Line::styled(text::truncate(words, width), Style::default().fg(theme.fg))
}

/// A row of `left` from its first cell and `right` against its last, `left`
/// cut where the two would meet: the figures are what a row is read for.
pub(crate) fn sided(
    left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    width: usize,
) -> Line<'static> {
    let taken: usize = right.iter().map(|span| text::width(&span.content)).sum();
    let mut room = width.saturating_sub(taken + usize::from(taken > 0));
    let mut spans = Vec::with_capacity(left.len() + right.len() + 1);
    for span in left {
        let words = text::truncate(&span.content, room);
        room = room.saturating_sub(text::width(&words));
        spans.push(Span::styled(words, span.style));
    }
    spans.push(Span::raw(" ".repeat(room + usize::from(taken > 0))));
    spans.extend(right);
    Line::from(spans)
}

/// Pushes a facet's heading: its name, and what is to be known of its
/// figures beside it, or under it where the row has no room for both, since
/// a figure's label is not to be cut away.
pub(crate) fn heading(
    lines: &mut Vec<Line<'static>>,
    name: &str,
    note: &str,
    width: usize,
    theme: &Theme,
) {
    let name_span = Span::styled(
        text::truncate(name, width),
        Style::default().fg(theme.hot).add_modifier(Modifier::BOLD),
    );
    if text::width(name) + 1 + text::width(note) <= width {
        let note = Span::styled(note.to_owned(), Style::default().fg(theme.dim));
        lines.push(sided(vec![name_span], vec![note], width));
        return;
    }
    lines.push(Line::from(name_span));
    lines.push(dim(note, width, theme));
}

/// A figure as the panel writes it: grouped in thousands.
pub(crate) fn figure(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `n` of what `one` names, with an `s` where there are others than one.
pub(crate) fn counted(n: u64, one: &str) -> String {
    let plural = if n == 1 { "" } else { "s" };
    format!("{} {one}{plural}", figure(n))
}

/// The bar of a figure made of two, `width` cells long where they add up to
/// `most`: the first in its colour, then the second in its own. It is drawn
/// to the half cell and in the upper half of its row, and a figure that is
/// anything at all has some of it.
pub(crate) fn bar(
    (first, second): ((u64, Color), (u64, Color)),
    most: u64,
    width: usize,
) -> Line<'static> {
    let total = u128::from(first.0) + u128::from(second.0);
    let cells = width as u128;
    // Counted in half cells, to the nearest, but some for any figure at all,
    // and no longer than the row whatever `most` says.
    let halves = match (total, u128::from(most)) {
        (0, _) | (_, 0) => 0,
        (total, most) => ((total * cells * 2 + most / 2) / most).clamp(1, (cells * 2).max(1)),
    };
    // The two part between cells, since half a cell holds one colour: the
    // first by its share, and never all of a bar the second is in.
    let share = match total {
        0 => 0,
        total => (halves * u128::from(first.0) + total) / (total * 2),
    };
    let least = u128::from(first.0 > 0 && halves > 2);
    let whole = match second.0 {
        0 => halves / 2,
        _ => share.max(least).min(halves.saturating_sub(1) / 2),
    };
    let rest = halves - whole * 2;
    let blocks = |n: u128| "▀".repeat(usize::try_from(n).unwrap_or(0));
    let half = if rest % 2 == 1 { "▘" } else { "" };
    let after = if second.0 == 0 { first.1 } else { second.1 };
    Line::from(vec![
        Span::styled(blocks(whole), Style::default().fg(first.1)),
        Span::styled(
            format!("{}{half}", blocks(rest / 2)),
            Style::default().fg(after),
        ),
    ])
}

fn decision_lines(
    lines: &mut Vec<Line<'static>>,
    facets: &Facets,
    detail: bool,
    width: usize,
    theme: &Theme,
) {
    let more = match detail {
        true => "d fewer",
        false if facets.decisions_total > DECISIONS_SHOWN => "d all",
        false => "",
    };
    heading(
        lines,
        &format!("Decisions {}", figure(facets.decisions_total as u64)),
        more,
        width,
        theme,
    );
    let shown = if detail {
        facets.decisions.len()
    } else {
        DECISIONS_SHOWN
    };
    for decided in facets.decisions.iter().take(shown) {
        decided_lines(lines, decided, detail, width, theme);
    }
    if detail {
        lines.extend(unlisted(facets, width, theme));
    }
}

/// Pushes one decision: what was decided, with `detail` whole and why, then
/// whose it is, who decided it and when.
pub(crate) fn decided_lines(
    lines: &mut Vec<Line<'static>>,
    decided: &Decided,
    detail: bool,
    width: usize,
    theme: &Theme,
) {
    let rows = text::wrap(
        &text::controls_shown(&decided.what),
        width.saturating_sub(2).max(1),
    );
    let kept = if detail { rows.len() } else { 2 };
    for (at, row) in rows.iter().take(kept).enumerate() {
        let mark = if at == 0 { "• " } else { "  " };
        lines.push(plain(&format!("{mark}{row}"), width, theme));
    }
    if detail && let Some(why) = &decided.why {
        for row in text::wrap(&text::controls_shown(why), width.saturating_sub(4).max(1)) {
            lines.push(dim(&format!("    {row}"), width, theme));
        }
    }
    let whose = whose_said(decided.whose).map_or_else(String::new, |said| format!("{said} · "));
    lines.push(dim(
        &format!(
            "  {whose}{}, {}",
            text::controls_shown(&decided.by),
            text::controls_shown(&decided.at)
        ),
        width,
        theme,
    ));
    if decided.superseded_by_others > 0 {
        let records = match decided.superseded_by_others {
            1 => "1 record not yours claims".to_owned(),
            n => format!("{} records not yours claim", figure(n as u64)),
        };
        lines.push(dim(&format!("  {records} to supersede it"), width, theme));
    }
}

/// How many of a part's decisions Logos counted and did not list, where
/// there are any.
pub(crate) fn unlisted(facets: &Facets, width: usize, theme: &Theme) -> Option<Line<'static>> {
    let left = facets
        .decisions_total
        .checked_sub(facets.decisions.len())
        .filter(|left| *left > 0)?;
    Some(dim(
        &format!("  {} more Logos did not list", figure(left as u64)),
        width,
        theme,
    ))
}

/// Whose a decision is, in the words its byline opens with — first, so a
/// narrow panel cuts the time rather than them — or nothing where it is the
/// operator's: a decision is drawn as theirs only where Logos said it is.
fn whose_said(whose: Whose) -> Option<&'static str> {
    match whose {
        Whose::Yours => None,
        Whose::SomeoneElse => Some("someone else's"),
        Whose::NotKnown => Some("whose not known"),
        Whose::NotCommitted => Some("not committed"),
        Whose::ThisMachine => Some("this machine only"),
    }
}

/// The work done on the part: each type of work with its commits and the
/// lines they changed, a bar as long as those lines, then the agents' own
/// edits, which are not a type of work and have no bar: the commits hold
/// most of the same lines, and one beside the others would count them twice.
fn work_lines(lines: &mut Vec<Line<'static>>, facets: &Facets, width: usize, theme: &Theme) {
    if let Some(why) = &facets.work_unread {
        heading(lines, "Work", "— commits read", width, theme);
        unread(lines, why, width, theme);
    } else {
        let read = match facets.commits_read == facets.commits_in_all {
            true => format!("{} read", counted(facets.commits_read, "commit")),
            false => format!(
                "{} of {} read",
                figure(facets.commits_read),
                counted(facets.commits_in_all, "commit")
            ),
        };
        heading(lines, "Work", &read, width, theme);
        if facets.work.is_empty() {
            lines.push(dim("no commits here", width, theme));
        }
        let most = facets
            .work
            .iter()
            .map(|row| row.added.saturating_add(row.removed))
            .max()
            .unwrap_or(0);
        for row in &facets.work {
            let name = text::truncate(&text::controls_shown(&row.work), WORK_NAME - 1);
            lines.push(sided(
                vec![
                    Span::styled(text::pad(&name, WORK_NAME), Style::default().fg(theme.fg)),
                    Span::styled(
                        counted(row.commits, "commit"),
                        Style::default().fg(theme.dim),
                    ),
                ],
                changed(row.added, row.removed, theme),
                width,
            ));
            lines.push(bar(
                ((row.added, theme.add), (row.removed, theme.del)),
                most,
                width,
            ));
        }
    }
    let agents = facets.agents;
    let name = Span::styled(
        text::pad("by agents", WORK_NAME),
        Style::default().fg(theme.fg),
    );
    let said = |words: String| Span::styled(words, Style::default().fg(theme.dim));
    lines.push(match agents.edits {
        _ if facets.tokens_unread.is_some() => sided(vec![name, said("—".into())], vec![], width),
        0 => sided(vec![name, said("no edits".into())], vec![], width),
        edits => {
            let edits_said = counted(edits, "edit");
            let words = match agents.counted == edits {
                true => edits_said,
                false => format!("{edits_said}, {} counted", figure(agents.counted)),
            };
            sided(
                vec![name, said(words)],
                changed(agents.added, agents.removed, theme),
                width,
            )
        }
    });
}

/// Lines added and removed, in a diff's colours.
fn changed(added: u64, removed: u64, theme: &Theme) -> Vec<Span<'static>> {
    vec![
        Span::styled(
            format!("+{}", figure(added)),
            Style::default().fg(theme.add),
        ),
        Span::styled(
            format!(" −{}", figure(removed)),
            Style::default().fg(theme.del),
        ),
    ]
}

/// The tokens a model's bar stands for, as Logos counts a part's tokens:
/// what was read fresh, written, and written to the cache.
const fn spent(row: &ModelTokens) -> u64 {
    row.input
        .saturating_add(row.output)
        .saturating_add(row.cache_write)
}

/// The tokens shared out to the part by model, the most first, each with a
/// bar; the cache reads, tens of times as many, are said beside them and are
/// in no bar.
fn token_lines(
    lines: &mut Vec<Line<'static>>,
    facets: &Facets,
    detail: bool,
    width: usize,
    theme: &Theme,
) {
    heading(lines, "Tokens", "shared out · an estimate", width, theme);
    if let Some(why) = &facets.tokens_unread {
        unread(lines, why, width, theme);
        return;
    }
    if facets.tokens.is_empty() {
        lines.push(dim("none spent here", width, theme));
        return;
    }
    let names = usage::labels(facets.tokens.iter().map(|row| row.model.as_str()));
    let mut rows: Vec<(&ModelTokens, String)> = facets.tokens.iter().zip(names).collect();
    rows.sort_by(|(a, _), (b, _)| {
        spent(b)
            .cmp(&spent(a))
            .then_with(|| b.cache_read.cmp(&a.cache_read))
            .then_with(|| a.model.cmp(&b.model))
    });
    let most = rows.first().map_or(0, |(row, _)| spent(row));
    for (row, name) in rows {
        lines.push(sided(
            vec![Span::styled(
                text::controls_shown(&name).into_owned(),
                Style::default().fg(theme.fg),
            )],
            vec![
                Span::styled(compact(spent(row)), Style::default().fg(theme.fg)),
                Span::styled(
                    format!(" · cache reads {}", compact(row.cache_read)),
                    Style::default().fg(theme.dim),
                ),
            ],
            width,
        ));
        lines.push(bar(
            ((spent(row), theme.tool), (0, theme.tool)),
            most,
            width,
        ));
        if detail {
            lines.push(dim(
                &format!(
                    "  in {} · out {} · cache write {}",
                    figure(row.input),
                    figure(row.output),
                    figure(row.cache_write)
                ),
                width,
                theme,
            ));
            lines.push(dim(
                &format!("  cache read {}", figure(row.cache_read)),
                width,
                theme,
            ));
        }
    }
}

/// An em dash, and why Logos did not read what the facet is drawn from.
fn unread(lines: &mut Vec<Line<'static>>, why: &str, width: usize, theme: &Theme) {
    lines.push(dim("—", width, theme));
    for row in text::wrap(&text::controls_shown(why), width.saturating_sub(2).max(1)) {
        lines.push(dim(&format!("  {row}"), width, theme));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logos::{Edits, WorkRow};

    fn decided(whose: Whose, superseded_by_others: usize) -> crate::logos::Decided {
        crate::logos::Decided {
            record: "aa.md".to_owned(),
            what: "Keep it.".to_owned(),
            why: None,
            by: "a person".to_owned(),
            at: "2026-12-27T07:24:38.196Z".to_owned(),
            whose,
            committed: matches!(whose, Whose::Yours | Whose::SomeoneElse),
            superseded_by_others,
        }
    }

    fn decisions_drawn(decisions: Vec<crate::logos::Decided>, width: usize) -> Vec<String> {
        let facets = Facets {
            part: "src/a.rs".to_owned(),
            kind: "file".to_owned(),
            decisions_total: decisions.len(),
            decisions,
            work: Vec::new(),
            commits_read: 0,
            commits_in_all: 0,
            work_unread: None,
            tokens: Vec::new(),
            tokens_unread: None,
            agents: Edits::default(),
        };
        let mut lines = Vec::new();
        decision_lines(&mut lines, &facets, true, width, &Theme::default());
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_decision_not_the_operators_opens_its_byline_with_whose_however_narrow_the_panel() {
        let drawn = decisions_drawn(
            vec![
                decided(Whose::SomeoneElse, 0),
                decided(Whose::NotKnown, 0),
                decided(Whose::Yours, 0),
            ],
            24,
        );
        let bylines: Vec<_> = drawn
            .iter()
            .filter(|line| line.starts_with("  ") && !line.starts_with("  Keep"))
            .map(|line| line.trim_end())
            .collect();
        assert_eq!(
            bylines,
            [
                "  someone else's · a pe…",
                "  whose not known · a p…",
                "  a person, 2026-12-27T…",
            ],
            "{drawn:#?}"
        );
    }

    #[test]
    fn records_not_the_operators_that_claim_to_supersede_a_decision_are_counted() {
        let drawn = decisions_drawn(vec![decided(Whose::Yours, 1), decided(Whose::Yours, 2)], 60);
        let claims: Vec<_> = drawn
            .iter()
            .filter(|line| line.contains("supersede"))
            .map(|line| line.trim_end())
            .collect();
        assert_eq!(
            claims,
            [
                "  1 record not yours claims to supersede it",
                "  2 records not yours claim to supersede it",
            ]
        );
    }

    #[test]
    fn figures_are_grouped_in_thousands() {
        assert_eq!(figure(0), "0");
        assert_eq!(figure(999), "999");
        assert_eq!(figure(1_000), "1,000");
        assert_eq!(figure(1_234_567), "1,234,567");
    }

    fn words(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    fn facets() -> Facets {
        let work = |work: &str, commits, added, removed| WorkRow {
            work: work.to_owned(),
            commits,
            added,
            removed,
        };
        let tokens = |model: &str, input, output, cache_write, cache_read| ModelTokens {
            model: model.to_owned(),
            input,
            output,
            cache_write,
            cache_read,
        };
        Facets {
            part: "crates/config".to_owned(),
            kind: "folder".to_owned(),
            decisions: Vec::new(),
            decisions_total: 0,
            work: vec![
                work("feature", 36, 300, 100),
                work("bug fix", 45, 150, 50),
                work("docs", 1, 1, 0),
                work("upkeep", 1, 0, 0),
            ],
            commits_read: 5_000,
            commits_in_all: 7_210,
            work_unread: None,
            tokens: vec![
                tokens("claude-haiku-5-5", 10, 20, 70, 9_000_000),
                tokens("claude-opus-5-5", 100, 200, 700, 5),
            ],
            tokens_unread: None,
            agents: Edits {
                edits: 12,
                counted: 11,
                added: 7,
                removed: 2,
            },
        }
    }

    /// Each segment of a bar as its cells, a half cell a half, and colour.
    fn segments(line: &Line<'_>) -> Vec<(f64, Color)> {
        line.spans
            .iter()
            .filter(|span| !span.content.is_empty())
            .map(|span| {
                let cells = span
                    .content
                    .chars()
                    .map(|glyph| if glyph == '▘' { 0.5 } else { 1.0 })
                    .sum();
                (cells, span.style.fg.expect("a bar is coloured"))
            })
            .collect()
    }

    #[test]
    fn a_bar_is_as_long_as_its_figure_and_parts_where_its_two_figures_do() {
        let (add, del) = (Color::Green, Color::Red);
        let drawn = |added, removed, most, width| {
            segments(&bar(((added, add), (removed, del)), most, width))
        };
        assert_eq!(drawn(300, 100, 400, 40), [(30.0, add), (10.0, del)]);
        assert_eq!(drawn(150, 50, 400, 40), [(15.0, add), (5.0, del)]);
        assert_eq!(drawn(5, 0, 400, 40), [(0.5, add)]);
        assert_eq!(drawn(0, 5, 400, 40), [(0.5, del)]);
        assert_eq!(drawn(0, 0, 400, 40), []);
        assert_eq!(drawn(0, 0, 0, 40), []);
        // The smaller of the two is in the bar however small it is.
        assert_eq!(drawn(399, 1, 400, 40), [(39.0, add), (1.0, del)]);
        assert_eq!(drawn(1, 399, 400, 40), [(1.0, add), (39.0, del)]);
        // Never longer than its row, whatever the figures are.
        assert_eq!(drawn(u64::MAX, 0, 1, 40), [(40.0, add)]);
        let huge: f64 = drawn(u64::MAX, u64::MAX, u64::MAX, 40)
            .iter()
            .map(|(cells, _)| cells)
            .sum();
        assert!((huge - 40.0).abs() < f64::EPSILON, "{huge}");
    }

    #[test]
    fn no_two_bars_touch_and_each_is_under_the_row_that_names_it() {
        for detail in [false, true] {
            let lines: Vec<String> = facet_lines(&facets(), detail, 46, &Theme::default())
                .iter()
                .map(words)
                .collect();
            let is_bar = |line: &String| line.starts_with(['▀', '▘']);
            assert_eq!(lines.iter().filter(|line| is_bar(line)).count(), 5);
            for pair in lines.windows(2) {
                assert!(!(is_bar(&pair[0]) && is_bar(&pair[1])), "{lines:#?}");
            }
            // The half of the row under a bar is empty: only upper halves.
            for line in lines.iter().filter(|line| is_bar(line)) {
                assert!(line.trim_end().chars().all(|c| "▀▘".contains(c)), "{line}");
            }
        }
    }

    #[test]
    fn the_work_is_one_section_with_each_types_commits_and_lines_together() {
        let lines: Vec<String> = facet_lines(&facets(), false, 46, &Theme::default())
            .iter()
            .map(words)
            .collect();
        assert_eq!(
            lines,
            [
                "Decisions 0                                   ",
                "──────────────────────────────────────────────",
                "Work               5,000 of 7,210 commits read",
                "feature     36 commits               +300 −100",
                "▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀",
                "bug fix     45 commits                +150 −50",
                "▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀",
                "docs        1 commit                     +1 −0",
                "▘",
                "upkeep      1 commit                     +0 −0",
                "",
                "by agents   12 edits, 11 counted         +7 −2",
                "──────────────────────────────────────────────",
                "Tokens                shared out · an estimate",
                "opus-5-5                  1000 · cache reads 5",
                "▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀",
                "haiku-5-5               100 · cache reads 9.0M",
                "▀▀▀▀▘",
            ]
        );
    }

    #[test]
    fn a_models_tokens_by_kind_are_in_the_detail_alone() {
        let drawn = |detail| {
            facet_lines(&facets(), detail, 46, &Theme::default())
                .iter()
                .map(words)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let split = "in 100 · out 200 · cache write 700";
        assert!(!drawn(false).contains(split));
        assert!(drawn(true).contains(split), "{}", drawn(true));
        assert!(drawn(true).contains("cache read 9,000,000"));
    }

    #[test]
    fn a_narrow_panel_says_the_tokens_are_an_estimate_on_a_row_of_its_own() {
        let lines: Vec<String> = facet_lines(&facets(), false, 28, &Theme::default())
            .iter()
            .map(words)
            .collect();
        let at = lines
            .iter()
            .position(|line| line.starts_with("Tokens"))
            .expect("the tokens' heading");
        assert_eq!(lines[at + 1].trim_end(), "shared out · an estimate");
        for line in &lines {
            assert!(text::width(line) <= 28, "`{line}` is past the panel");
        }
    }
}
