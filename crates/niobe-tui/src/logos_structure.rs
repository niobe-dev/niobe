// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What the Logos view's panel says of a component of the structure: what it
//! is for, what it uses and what uses it, each a bar beside its count, what it
//! holds, and its figures. What it is for is the words of whoever named it, so
//! it is said to be written, never known; the uses are read off the code.
//!
//! Every count is Logos' own. A component that is one part of the code graph
//! has that part's facets under this, which its tokens and lines are then left
//! to.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::logos::{Component, Structure, Uses};
use crate::logos_facets::{bar, counted, dim, figure, heading, plain, sided};
use crate::text;
use crate::theme::Theme;

/// The places a component holds that are listed until the detail is asked
/// for.
const HELD_SHOWN: usize = 4;

/// The panel's lines for the component of `structure` called `name`; none
/// where there is none.
pub(crate) fn component_lines(
    structure: &Structure,
    name: &str,
    detail: bool,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let Some(one) = structure.components.iter().find(|one| one.name == name) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    match &one.purpose {
        Some(purpose) => wrapped(&mut lines, purpose, width, plain, theme),
        None => lines.push(dim("What it is for is not written.", width, theme)),
    }
    let uses: Vec<(&str, u64)> = joined(&structure.links, |link| (&link.from, &link.to), name);
    let used: Vec<(&str, u64)> = joined(&structure.links, |link| (&link.to, &link.from), name);
    // One scale for both, so a bar of one is as long as the same count's of
    // the other.
    let most = uses.iter().chain(&used).map(|(_, n)| *n).max().unwrap_or(0);
    for (title, rows) in [("Uses", uses), ("Used by", used)] {
        lines.push(Line::default());
        if rows.is_empty() {
            heading(&mut lines, title, "nothing here", width, theme);
            continue;
        }
        heading(&mut lines, title, "times", width, theme);
        for (other, n) in rows {
            lines.push(sided(
                vec![Span::styled(
                    text::controls_shown(other).into_owned(),
                    Style::default().fg(theme.fg),
                )],
                vec![Span::styled(figure(n), Style::default().fg(theme.fg))],
                width,
            ));
            lines.push(bar(((n, theme.hot), (0, theme.hot)), most, width));
        }
    }
    lines.push(Line::default());
    held_lines(&mut lines, one, detail, width, theme);
    if one.part.is_none() {
        lines.push(Line::default());
        for (what, n) in [
            ("Tokens, shared out", Some(one.tokens)),
            ("Lines changed", one.lines),
        ] {
            lines.push(sided(
                vec![Span::styled(what, Style::default().fg(theme.dim))],
                vec![Span::styled(
                    n.map_or_else(|| "—".to_owned(), figure),
                    Style::default().fg(theme.fg),
                )],
                width,
            ));
        }
    }
    if detail {
        lines.push(Line::default());
        wrapped(&mut lines, &structure.said, width, dim, theme);
        if structure.tests > 0 {
            let said = format!(
                "{} of tests and examples left out.",
                counted(structure.tests as u64, "file")
            );
            wrapped(&mut lines, &said, width, dim, theme);
        }
        for unfit in &structure.unfit {
            wrapped(&mut lines, &format!("• {unfit}"), width, plain, theme);
        }
    }
    lines
}

/// The other end of each of `links` that `name` is an end of, as `ends` tells
/// the two apart, with its uses.
fn joined<'a>(
    links: &'a [Uses],
    ends: impl Fn(&'a Uses) -> (&'a String, &'a String),
    name: &str,
) -> Vec<(&'a str, u64)> {
    links
        .iter()
        .map(|link| (ends(link), link.uses))
        .filter(|((here, _), _)| *here == name)
        .map(|((_, other), n)| (other.as_str(), n))
        .collect()
}

fn held_lines(
    lines: &mut Vec<Line<'static>>,
    one: &Component,
    detail: bool,
    width: usize,
    theme: &Theme,
) {
    let files = counted(one.files as u64, "file");
    heading(lines, "Holds", &files, width, theme);
    let shown = if detail { one.holds.len() } else { HELD_SHOWN };
    for path in one.holds.iter().take(shown) {
        lines.push(dim(&text::controls_shown(path), width, theme));
    }
    let more = one
        .holds
        .len()
        .saturating_sub(shown)
        .saturating_add(one.more_held);
    if more > 0 {
        let how = if detail { "" } else { " · d" };
        lines.push(dim(&format!("{more} more{how}"), width, theme));
    }
}

/// `words` broken between words, each row drawn by `row`.
fn wrapped(
    lines: &mut Vec<Line<'static>>,
    words: &str,
    width: usize,
    row: fn(&str, usize, &Theme) -> Line<'static>,
    theme: &Theme,
) {
    let rows = text::wrap(&text::controls_shown(words), width.max(1));
    lines.extend(rows.iter().map(|words| row(words, width, theme)));
}
