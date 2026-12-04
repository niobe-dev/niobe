// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Selecting the transcript with the mouse, and the links in it.
//!
//! The shell takes the mouse for the wheel and for clicks, and a terminal
//! that reports the mouse to the program in it stops selecting text itself.
//! So the shell selects: a drag over the transcript marks the text it covers,
//! and letting go copies it. A click that does not drag opens the link under
//! it.
//!
//! Both work on the transcript as it is drawn, as a search does, in the
//! wrapped lines counted from the first and the cells of each: what is copied
//! is what the operator saw marked, and a link is the one the pointer was on.

use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation as _;

use crate::text;

/// One cell of the transcript as drawn: its line counted from the first, and
/// its column counted from the pane's left edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Point {
    /// The wrapped transcript line.
    pub(crate) line: usize,
    /// The cell along it.
    pub(crate) column: usize,
}

/// A run of the transcript between the cell a drag started on and the one it
/// is on now, both included, read in the order the lines are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Selection {
    anchor: Point,
    head: Point,
}

impl Selection {
    /// A selection from `anchor` to `head`, whichever comes first.
    pub(crate) fn new(anchor: Point, head: Point) -> Self {
        Self { anchor, head }
    }

    /// The same selection with each end moved to the line `line_now` says
    /// it is drawn on now, its column kept. `None` where either end is no
    /// longer drawn.
    pub(crate) fn moved(self, mut line_now: impl FnMut(usize) -> Option<usize>) -> Option<Self> {
        let mut move_point = |point: Point| {
            line_now(point.line).map(|line| Point {
                line,
                column: point.column,
            })
        };
        Some(Self {
            anchor: move_point(self.anchor)?,
            head: move_point(self.head)?,
        })
    }

    /// The first cell covered and the last.
    fn ends(&self) -> (Point, Point) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    /// The cells of `line` covered, as a first column and the column after
    /// the last, or `None` where none are. The end of a line the selection
    /// runs on past is `usize::MAX`.
    pub(crate) fn columns_on(&self, line: usize) -> Option<(usize, usize)> {
        let (start, end) = self.ends();
        if line < start.line || line > end.line {
            return None;
        }
        let from = if line == start.line { start.column } else { 0 };
        let to = if line == end.line {
            end.column.saturating_add(1)
        } else {
            usize::MAX
        };
        Some((from, to))
    }

    /// The lines covered, from the first to the last.
    pub(crate) fn lines(&self) -> std::ops::RangeInclusive<usize> {
        let (start, end) = self.ends();
        start.line..=end.line
    }

    /// What is covered, as text: `line_at` gives each transcript line as a
    /// copy reads it — see [`CopiedLine`].
    ///
    /// Each line's trailing blanks are dropped, and the indent the lines
    /// share is taken off them all: the transcript draws a gutter before every
    /// line of a message, and copied text is wanted without it. A first line
    /// that starts part way along has no indent of its own to share — nor
    /// has a row going on with a line the selection leaves the start of,
    /// whose blanks before its own text are the cut's mark and not an indent.
    ///
    /// A line that goes on with the one above — a code block's line the
    /// pane cut for room — is joined to it as the one line it was, with no
    /// break between and the blanks either side of the cut kept, since they
    /// are the line's own.
    pub(crate) fn text<L: Into<CopiedLine>>(
        &self,
        mut line_at: impl FnMut(usize) -> Option<L>,
    ) -> String {
        let (start, end) = self.ends();
        let mut lines = self
            .lines()
            .filter_map(|line| Some((line, line_at(line)?.into())))
            .peekable();
        let mut pieces: Vec<(String, bool)> =
            Vec::with_capacity(end.line.saturating_sub(start.line).saturating_add(1));
        while let Some((line, copied)) = lines.next() {
            let copied: CopiedLine = copied;
            let Some((from, to)) = self.columns_on(line) else {
                continue;
            };
            let kept_to_its_end = kept_to_its_end(lines.peek().map(|(_, next)| next));
            let whole = !copied.goes_on() && (line > start.line || start.column == 0);
            let goes_on = copied.goes_on() && !pieces.is_empty();
            let piece = copied.covered(from, to, kept_to_its_end);
            match (goes_on, pieces.last_mut()) {
                (true, Some((above, _))) => above.push_str(&piece),
                _ => pieces.push((piece, whole)),
            }
        }
        let shares_indent = |(piece, whole): &(String, bool)| !piece.is_empty() && *whole;
        let indent = pieces
            .iter()
            .filter(|piece| shares_indent(piece))
            .map(|(piece, _)| piece.len() - piece.trim_start_matches(' ').len())
            .min()
            .unwrap_or(0);
        let mut text = String::with_capacity(pieces.iter().map(|(piece, _)| piece.len() + 1).sum());
        for (at, piece) in pieces.iter().enumerate() {
            if at > 0 {
                text.push('\n');
            }
            text.push_str(match shares_indent(piece) {
                true => piece.0.get(indent..).unwrap_or_default(),
                false => piece.0.as_str(),
            });
        }
        text
    }
}

/// A transcript line as a copy reads it, before a selection takes the cells
/// it covers.
///
/// Most lines are read in the cells they are drawn in. A row of a prompt's
/// bubble a selection takes only some cells of is drawn behind cells that
/// set the bubble against the right edge, which are drawing and not words:
/// it is kept as drawn, so the selection's columns land on the cells the
/// operator marked, and those cells are read as the gutter every other
/// copied line is drawn behind once the selection has taken its part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CopiedLine {
    text: String,
    read: Reading,
}

/// How a copy reads a [`CopiedLine`]'s cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// Every cell as drawn.
    AsDrawn,
    /// The first `drawn` cells are drawing before the words, read as `read`
    /// blanks.
    Behind { drawn: usize, read: usize },
    /// The line goes on with the one above it, its own text starting at
    /// cell `from`, past the mark that says so.
    GoesOn { from: usize },
}

impl CopiedLine {
    /// `text`, as drawn, whose first `drawn` cells are drawing before its
    /// words, read as `read` blanks.
    pub(crate) fn behind(text: String, drawn: usize, read: usize) -> Self {
        Self {
            text,
            read: Reading::Behind { drawn, read },
        }
    }

    /// `text`, as drawn, going on from cell `from` with the line above it,
    /// as a code block's line the pane cut for room does: the cells before
    /// are the cut's mark and the indent of the block.
    pub(crate) fn going_on(text: String, from: usize) -> Self {
        Self {
            text,
            read: Reading::GoesOn { from },
        }
    }

    /// Whether the line goes on with the one above it.
    fn goes_on(&self) -> bool {
        matches!(self.read, Reading::GoesOn { .. })
    }

    /// The whole row, as a copy of all of it reads: as drawn, or its
    /// drawing read as the gutter, or where it goes on with the row above,
    /// its own text past its mark — without trailing blanks, unless
    /// `to_its_end` keeps them for a row the next goes on from.
    fn whole(self, to_its_end: bool) -> String {
        match self.read {
            Reading::AsDrawn => self.text,
            Reading::Behind { .. } | Reading::GoesOn { .. } => {
                self.covered(0, usize::MAX, to_its_end)
            }
        }
    }

    /// What the cells from `from` up to `to` read as, without trailing
    /// blanks unless `to_its_end` keeps them for a line the next goes on
    /// from: the drawing before the words read as the part of the gutter
    /// those cells reach back into, and nothing where they hold no words;
    /// a line going on from the one above as its own text, past its mark.
    fn covered(self, from: usize, to: usize, to_its_end: bool) -> String {
        match self.read {
            Reading::GoesOn { from: own } => covered(self.text, from.max(own), to, to_its_end),
            Reading::Behind { drawn, read } if from < drawn => {
                let words = covered(self.text, drawn, to, to_its_end);
                match words.is_empty() {
                    true => words,
                    false => format!("{}{words}", " ".repeat(read.saturating_sub(from))),
                }
            }
            Reading::AsDrawn | Reading::Behind { .. } => covered(self.text, from, to, to_its_end),
        }
    }
}

/// Whole rows, in order, as a copy of all of them reads: each a line of its
/// own, or where it goes on with the one above, joined onto the end of that
/// one as the one line it was.
pub(crate) fn whole_lines(rows: impl IntoIterator<Item = CopiedLine>) -> Vec<String> {
    let mut rows = rows.into_iter().peekable();
    let mut lines: Vec<String> = Vec::new();
    while let Some(row) = rows.next() {
        let goes_on = row.goes_on();
        let text = row.whole(kept_to_its_end(rows.peek()));
        match (goes_on, lines.last_mut()) {
            (true, Some(above)) => above.push_str(&text),
            _ => lines.push(text),
        }
    }
    lines
}

/// Whether a row keeps its trailing blanks, read before `next`: where `next`
/// goes on with it, they are blanks inside the line the pane cut, and the
/// line's own, on whichever of its rows the cut fell.
fn kept_to_its_end(next: Option<&CopiedLine>) -> bool {
    next.is_some_and(CopiedLine::goes_on)
}

impl From<String> for CopiedLine {
    /// `text`, read in the cells it is drawn in.
    fn from(text: String) -> Self {
        Self {
            text,
            read: Reading::AsDrawn,
        }
    }
}

/// The text of a drawn line, without its styles.
pub(crate) fn plain(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// The text of a drawn line as the terminal shows it: without its styles,
/// the control characters ratatui drops as it lays the line out, the
/// direction marks the draw takes out after, or the tag characters that are
/// not part of a flag they spell.
///
/// For text that leaves the shell, which must be what the operator saw. A
/// reply can hold an escape that ends a bracketed paste, or a carriage
/// return, and both draw as nothing: on the clipboard they would act in the
/// shell the text is pasted into, running a line the operator meant to read
/// first. Tag characters draw as nothing too, and can spell whole words that
/// a model the text is pasted to reads as an instruction. Every character
/// dropped here draws in no cell, so the columns of what is left are the
/// columns it was drawn in.
pub(crate) fn shown(line: &Line<'_>) -> String {
    shown_spans(&line.spans)
}

/// [`shown`] of a run of a line's spans.
pub(crate) fn shown_spans(spans: &[ratatui::text::Span<'_>]) -> String {
    let mut shown = String::new();
    push_shown(&mut shown, spans);
    shown
}

/// [`shown_spans`] of `spans`, written onto the end of `shown`.
pub(crate) fn push_shown(shown: &mut String, spans: &[ratatui::text::Span<'_>]) {
    let drawn = |c: char| !c.is_control() && !crate::ui::is_direction_mark(c);
    // Direction marks and tags are never ASCII, so text that is all ASCII,
    // as most of a transcript is, holds nothing to drop but its controls,
    // which a byte says.
    let keeps_all = |content: &str| match content.is_ascii() {
        true => !content.bytes().any(|byte| byte.is_ascii_control()),
        false => content.chars().all(|c| drawn(c) && !text::is_tag(c)),
    };
    for span in spans {
        // Most spans hold nothing to drop, and are copied whole rather than
        // a character at a time.
        if keeps_all(&span.content) {
            shown.push_str(&span.content);
            continue;
        }
        // A tag is kept only inside the flag it draws, which is one glyph.
        for glyph in span.content.graphemes(true) {
            let flag = text::is_tag_flag(glyph);
            shown.extend(
                glyph
                    .chars()
                    .filter(|&c| drawn(c) && (flag || !text::is_tag(c))),
            );
        }
    }
}

/// [`cells`] of `drawn` without its trailing blanks — but where `to_its_end`
/// keeps them — kept in `drawn`'s own buffer where it is the whole line, as
/// every line but a selection's first and last is: a long selection is
/// otherwise each line copied a second time.
fn covered(mut drawn: String, from: usize, to: usize, to_its_end: bool) -> String {
    let trim = |kept: &str| match to_its_end {
        true => kept.len(),
        false => kept.trim_end().len(),
    };
    let kept = cells(&drawn, from, to);
    let whole = matches!(kept, std::borrow::Cow::Borrowed(kept) if kept.len() == drawn.len());
    if !whole {
        return kept.get(..trim(&kept)).unwrap_or_default().to_owned();
    }
    drawn.truncate(trim(&drawn));
    drawn
}

/// The part of `drawn` in the cells from `from` up to `to`. A character two
/// cells wide is in it where either of its cells is.
fn cells(drawn: &str, from: usize, to: usize) -> std::borrow::Cow<'_, str> {
    // Printable ASCII is a cell a byte, which spares a long selection the
    // grapheme walk of every line it covers: the lines reach here as the
    // terminal shows them, with their control characters gone.
    if drawn
        .bytes()
        .all(|byte| byte.is_ascii_graphic() || byte == b' ')
    {
        let end = to.min(drawn.len());
        return drawn.get(from.min(end)..end).unwrap_or_default().into();
    }
    // A line covered whole, as every line but a selection's first and last
    // is, keeps everything from its first grapheme that takes a cell.
    if from == 0 && to == usize::MAX {
        let mut skipped = 0;
        for (grapheme, width) in text::graphemes(drawn) {
            if width > 0 {
                break;
            }
            skipped += grapheme.len();
        }
        return drawn.get(skipped..).unwrap_or_default().into();
    }
    let mut at = 0;
    let mut kept = String::new();
    for (grapheme, width) in text::graphemes(drawn) {
        let end = at + width;
        if end > from && at < to {
            kept.push_str(grapheme);
        }
        at = end;
    }
    kept.into()
}

/// The characters of `drawn` in the cells from `from` up to `to`, as a first
/// character and a count, which is how a mark is laid on a line.
pub(crate) fn chars_in(drawn: &str, from: usize, to: usize) -> (usize, usize) {
    let mut at = 0;
    let mut first = None;
    let mut count = 0;
    let mut chars = 0;
    for (grapheme, width) in text::graphemes(drawn) {
        let end = at + width;
        let n = grapheme.chars().count();
        if end > from && at < to {
            first.get_or_insert(chars);
            count += n;
        }
        chars += n;
        at = end;
    }
    (first.unwrap_or(chars), count)
}

/// The schemes a link is recognised by. A path or a bare host name is not a
/// link: too much else in a transcript reads like one.
const SCHEMES: [&str; 2] = ["https://", "http://"];

/// Whether `c` can be part of a link as written in text. Anything outside
/// ASCII is left out, so the frame and gutter characters the transcript draws
/// around text never join a link.
fn in_link(c: char) -> bool {
    c.is_ascii_graphic() && !matches!(c, '<' | '>' | '"' | '`' | '{' | '}' | '|' | '\\' | '^')
}

/// The link at cell `column` of line `row` of `lines` — one transcript entry's
/// lines as drawn, `width` cells wide — or `None` where the cell is not on
/// one.
///
/// A link too long for the line was cut where the line ended and carried on
/// at the start of the next, so a link that fills a line from where its text
/// starts takes in the start of the next — and in a code block, whose lines
/// are cut at the width wherever a word stands, a link that fills a line from
/// anywhere along it does, where `said` holds the two parts run together. A
/// link that ends a line the words wrapped on is whole: the next line's first
/// word is another word.
///
/// A link the drawing cut short with `…`, as a row drawn on one line is
/// where it is too wide, is no link: what was drawn is not where it leads.
///
/// A word exactly as wide as the line fills it too, and is drawn just as the
/// first part of a cut one is: the lines alone cannot tell the two apart. So
/// `said`, the text the lines were drawn from, decides: two parts are one
/// word where that text holds them together, and two where it holds the first
/// and never the two run together. Where it holds neither — the drawing
/// changed the text — the lines decide as above.
pub(crate) fn link_at(
    lines: &[String],
    width: usize,
    row: usize,
    column: usize,
    said: &[&str],
) -> Option<String> {
    let drawn = lines.get(row)?;
    let (start, end) = word_at(drawn, column)?;
    let mut word = drawn.get(start..end)?.to_owned();

    let mut at = row;
    let mut from = start;
    while from == lead(lines.get(at)?) && at > 0 {
        let above = lines.get(at - 1)?;
        let this = lines.get(at)?;
        let (Some((before, _)), Some((_, after))) = (
            last_word(above),
            word_at(this, text::width(this.get(..from)?)),
        ) else {
            break;
        };
        let (first, then) = (above.get(before..)?.trim_end(), this.get(from..after)?);
        if !cut_between(above, this, width, held_together(said, first, then))
            || !one_word(said, first, then)
        {
            break;
        }
        word.insert_str(0, first);
        at -= 1;
        from = before;
    }
    if lines.get(at)?.get(..from)?.ends_with(CUT) {
        return None;
    }
    let mut at = row;
    let mut to = end;
    while to == lines.get(at)?.trim_end().len() {
        let (this, Some(below)) = (lines.get(at)?, lines.get(at + 1)) else {
            break;
        };
        let first = lead(below);
        let (Some(next), Some((last, _))) = (
            word_at(below, text::width(below.get(..first)?)),
            last_word(this),
        ) else {
            break;
        };
        let (cut, then) = (this.get(last..to)?, below.get(next.0..next.1)?);
        if !cut_between(this, below, width, held_together(said, cut, then))
            || !one_word(said, cut, then)
        {
            break;
        }
        word.push_str(then);
        at += 1;
        to = next.1;
    }
    if lines.get(at)?.get(to..)?.starts_with(CUT) {
        return None;
    }
    link_in(&word)
}

/// The mark a row drawn on one line ends or starts with where the text was
/// too wide for it ([`text::truncate`], [`text::truncate_start`]). A link
/// against it is not the link the text holds but the part of it that fitted,
/// another address, so it is not opened: a click on a call's row then opens
/// the call, which shows the link whole.
const CUT: char = '…';

/// Whether `first`, which ends a line, and `then`, which starts the next, are
/// one word cut in two, by what `said` holds: they are, unless some of it
/// holds `first` and none of it holds the two run together.
fn one_word(said: &[&str], first: &str, then: &str) -> bool {
    held_together(said, first, then) || !said.iter().any(|text| text.contains(first))
}

/// Whether some of `said` holds `first` and `then` run together.
fn held_together(said: &[&str], first: &str, then: &str) -> bool {
    let together = format!("{first}{then}");
    said.iter().any(|text| text.contains(&together))
}

/// The link a run of link characters holds: from its scheme, without the
/// punctuation a sentence put after it, and without a closing bracket that
/// closes one opened before the link rather than in it.
fn link_in(word: &str) -> Option<String> {
    let (start, scheme) = SCHEMES
        .iter()
        .filter_map(|scheme| Some((word.find(scheme)?, scheme.len())))
        .min()?;
    let mut link = word.get(start..)?;
    loop {
        let unopened = |close: char, open: char| {
            link.ends_with(close) && link.matches(close).count() > link.matches(open).count()
        };
        let trailing = link.ends_with(['.', ',', ';', ':', '!', '?', '\'', '*'])
            || unopened(')', '(')
            || unopened(']', '[');
        if !trailing {
            break;
        }
        link = link.get(..link.len() - 1)?;
    }
    (link.len() > scheme).then(|| link.to_owned())
}

/// The run of link characters at cell `column` of `drawn`, as byte offsets.
///
/// Read by graphemes, as the terminal draws them: an accent drawn over a
/// letter, and a character that draws in no cell at all — a zero-width space,
/// a direction mark — sit between two letters the operator sees as one word,
/// so the run goes on through them rather than end at one and open part of
/// what was drawn. They stay in what is found, which the opener refuses as
/// holding what a link is not drawn with; only those before the run's first
/// letter and after its last are left out, since nothing is drawn there.
fn word_at(drawn: &str, column: usize) -> Option<(usize, usize)> {
    let mut placed = Vec::new();
    let (mut at, mut byte) = (0, 0);
    for (grapheme, width) in text::graphemes(drawn) {
        placed.push((byte, grapheme, width, at));
        at += width;
        byte += grapheme.len();
    }
    let hit = placed
        .iter()
        .position(|&(_, _, width, at)| width > 0 && column >= at && column < at + width)?;
    let joins = |&(_, grapheme, width, _): &(usize, &str, usize, usize)| {
        width == 0 || grapheme.starts_with(in_link)
    };
    let shown = |&(_, _, width, _): &(usize, &str, usize, usize)| width > 0;
    if !placed.get(hit)?.1.starts_with(in_link) {
        return None;
    }
    let first = placed.get(..hit)?.iter().rposition(|place| !joins(place));
    let last = placed.get(hit..)?.iter().position(|place| !joins(place));
    let run = placed.get(first.map_or(0, |at| at + 1)..last.map_or(placed.len(), |at| hit + at))?;
    let from = run.iter().find(|place| shown(place))?;
    let to = run.iter().rfind(|place| shown(place))?;
    Some((from.0, to.0 + to.1.len()))
}

/// The last run of link characters on `drawn`, where the line ends with one.
fn last_word(drawn: &str) -> Option<(usize, usize)> {
    let trimmed = drawn.trim_end();
    let last = trimmed.chars().last()?;
    in_link(last).then_some(())?;
    word_at(drawn, text::width(trimmed).checked_sub(1)?)
}

/// The bytes before the first link character of `drawn`: its blank, and
/// the marks a block draws before its text — a bullet, a quote's bar, a code
/// block's gutter, a table's columns to the left.
fn lead(drawn: &str) -> usize {
    drawn.find(in_link).unwrap_or(drawn.len())
}

/// Whether `below`, the lead of a line, is what a line carrying on the text
/// of the one whose lead is `above` would start with: in each cell, a blank
/// or what `above` has in that cell, or a code row's gutter cut for room under
/// its block's. A quote's bar, a code block's gutter and
/// a table's column rules are drawn on every line of the block, and a
/// bullet's or a number's line goes on under spaces; anything else there is
/// a word of the line's own, which a cut word is not carried on behind.
fn carries_on(above: &str, below: &str) -> bool {
    let above: Vec<(usize, &str)> = placed(above).collect();
    let mark = |grapheme: &str| {
        let mut chars = grapheme.chars();
        chars.next().filter(|_| chars.next().is_none())
    };
    let under = |at: usize, grapheme: &str| {
        above.iter().any(|&(over, drawn)| {
            over == at
                && (drawn == grapheme
                    || mark(drawn)
                        .zip(mark(grapheme))
                        .is_some_and(|(drawn, grapheme)| {
                            crate::markdown::carries_on(drawn, grapheme)
                        }))
        })
    };
    placed(below).all(|(at, grapheme)| grapheme.trim().is_empty() || under(at, grapheme))
}

/// Each grapheme of `drawn` beside the column it is drawn from.
fn placed(drawn: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut column = 0;
    text::graphemes(drawn).map(move |(grapheme, width)| {
        let at = column;
        column += width;
        (at, grapheme)
    })
}

/// Whether `above` and `below` are one word the line's width cut in two.
///
/// The wrappers break a line inside a word only where the word is wider than
/// the line, and then start it on a line of its own and fill each line with
/// it. So `above` must end in a link character with no break before it since
/// where its text starts — the column `below`'s text starts at, past a bullet,
/// a quote's bar, a code block's gutter or a table's columns as well as an
/// indent, which `below` carries on behind ([`carries_on`]) — and must be
/// filled to the width, or to one cell short of it where a two-cell character
/// did not fit in the last. A word that merely did not fit after the others
/// is an ordinary wrap, not a cut.
///
/// A code block's line is cut where the pane ends rather than wrapped between
/// words, so a word on it is cut wherever it stands — a link after the
/// command that fetches it as much as one alone on its line. Where `said`, the
/// text the lines were drawn from, holds the two parts run together
/// (`held_together`), the word may start anywhere on `above`; a word wrapped
/// whole to the next line never leaves its parts run together in that text.
fn cut_between(above: &str, below: &str, width: usize, held_together: bool) -> bool {
    let ends = above.trim_end();
    let Some((word, _)) = last_word(above) else {
        return false;
    };
    let starts = lead(below);
    let text_column = |line: &str, byte: usize| line.get(..byte).map(text::width);
    starts < below.len()
        && (held_together || text_column(above, word) == text_column(below, starts))
        && above
            .get(..word)
            .zip(below.get(..starts))
            .is_some_and(|(above, below)| carries_on(above, below))
        && text::width(ends) + 2 > width
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(line: usize, column: usize) -> Point {
        Point { line, column }
    }

    fn drawn<'a>(lines: &'a [&'a str]) -> impl Fn(usize) -> Option<String> + 'a {
        |line| lines.get(line).map(|line| (*line).to_owned())
    }

    #[test]
    fn a_line_as_shown_leaves_out_tags_wherever_they_stand_but_keeps_those_of_a_flag() {
        let tags = |words: &str| -> String {
            words
                .chars()
                .filter_map(|c| char::from_u32(0xE0000 + u32::from(c)))
                .collect()
        };
        let scotland = format!("\u{1f3f4}{}\u{e007f}", tags("gbsct"));
        let line = Line::from(vec![
            ratatui::text::Span::raw(format!("{}run{}", tags("rm"), tags(" -rf"))),
            ratatui::text::Span::raw(format!("{} it {scotland}", tags("x"))),
            ratatui::text::Span::raw(format!("\u{1f3f4}{}\u{e007f}", tags("ignoreall"))),
        ]);

        assert_eq!(shown(&line), format!("run it {scotland}\u{1f3f4}"));
    }

    #[test]
    fn a_selection_reads_the_same_whichever_way_it_was_dragged() {
        let lines = ["  one two three", "  four five"];
        let down = Selection::new(at(0, 6), at(1, 5));
        let up = Selection::new(at(1, 5), at(0, 6));
        assert_eq!(down.text(drawn(&lines)), "two three\nfour");
        assert_eq!(up.text(drawn(&lines)), "two three\nfour");
    }

    /// Ten cells of drawing before the words, read as a gutter of two.
    #[test]
    fn a_rows_drawing_reads_as_the_part_of_the_gutter_a_cut_reaches_back_into() {
        let row = |from, to| {
            CopiedLine::behind(format!("{}words 漢字  ", " ".repeat(10)), 10, 2)
                .covered(from, to, false)
        };
        assert_eq!(row(0, usize::MAX), "  words 漢字");
        assert_eq!(row(1, usize::MAX), " words 漢字");
        assert_eq!(row(5, usize::MAX), "words 漢字");
        assert_eq!(row(12, usize::MAX), "rds 漢字");
        assert_eq!(row(0, 8), "", "a cut ending in the drawing takes no words");
        assert_eq!(row(0, 13), "  wor");
        assert_eq!(row(0, 17), "  words 漢", "a wide character in either cell");
        assert_eq!(
            whole_lines([CopiedLine::behind(" ".repeat(10), 10, 2)]),
            [""],
            "a row of nothing but drawing"
        );
    }

    #[test]
    fn whole_lines_lose_the_gutter_they_share_and_keep_their_own_indent() {
        let lines = ["  fn main() {", "      run();", "  }", ""];
        let selection = Selection::new(at(0, 0), at(3, 40));
        assert_eq!(
            selection.text(drawn(&lines)),
            "fn main() {\n    run();\n}\n"
        );
    }

    /// Rows the pane cut a code line into, read as the copy reads them: the
    /// gutter as blanks, and every row after the first going on from where
    /// its mark ends.
    fn cut_rows() -> Vec<CopiedLine> {
        vec![
            CopiedLine::from("    one tw".to_owned()),
            CopiedLine::going_on("    o thr".to_owned(), 4),
            CopiedLine::going_on("    ee ".to_owned(), 4),
            CopiedLine::from("    next".to_owned()),
        ]
    }

    #[test]
    fn rows_a_line_was_cut_into_for_room_copy_as_that_line() {
        let rows = cut_rows();
        let line_at = |line: usize| rows.get(line).cloned();

        assert_eq!(
            Selection::new(at(0, 0), at(3, 40)).text(line_at),
            "one two three\nnext"
        );
        assert_eq!(
            Selection::new(at(0, 8), at(2, 5)).text(line_at),
            "two three",
            "from part way along the first row, to part way along the last"
        );
        assert_eq!(
            Selection::new(at(1, 6), at(2, 40)).text(line_at),
            "three",
            "a selection that starts on a row going on has nothing to join it to"
        );
        assert_eq!(
            Selection::new(at(1, 0), at(3, 40)).text(line_at),
            "o three\nnext",
            "a row going on starts part way along its line, with no indent to share"
        );
        assert_eq!(
            Selection::new(at(1, 0), at(1, 40)).text(line_at),
            "o thr",
            "the mark before a row's own text is not copied"
        );

        assert_eq!(whole_lines(cut_rows()), ["    one two three", "    next"]);
    }

    /// The blanks at a cut are the line's own, on whichever row of it the
    /// cut falls, and the blanks that end the line are not.
    #[test]
    fn a_whole_copy_keeps_the_blanks_at_every_cut_of_a_line() {
        let rows = vec![
            CopiedLine::from("    one t".to_owned()),
            CopiedLine::going_on("    wo ".to_owned(), 4),
            CopiedLine::going_on("    three".to_owned(), 4),
            CopiedLine::from("    four ".to_owned()),
            CopiedLine::going_on("    five ".to_owned(), 4),
            CopiedLine::from("    next".to_owned()),
        ];
        assert_eq!(
            whole_lines(rows),
            ["    one two three", "    four five", "    next"]
        );
    }

    #[test]
    fn the_cells_of_a_line_read_the_same_by_every_path_to_them() {
        let walked = |drawn: &str, from: usize, to: usize| {
            let mut at = 0;
            let mut kept = String::new();
            for (grapheme, width) in text::graphemes(drawn) {
                if at + width > from && at < to {
                    kept.push_str(grapheme);
                }
                at += width;
            }
            kept
        };
        for drawn in [
            "",
            "  plain ascii line ",
            "\u{301}\u{301}e\u{301}x",
            "a日本b",
            "│ gutter",
        ] {
            for (from, to) in [(0, usize::MAX), (0, 3), (2, 5), (4, usize::MAX), (40, 60)] {
                assert_eq!(
                    cells(drawn, from, to),
                    walked(drawn, from, to),
                    "{drawn:?} {from}..{to}"
                );
            }
        }
    }

    #[test]
    fn a_wide_character_is_copied_where_either_of_its_cells_is_covered() {
        let lines = ["a日本b"];
        assert_eq!(
            Selection::new(at(0, 2), at(0, 3)).text(drawn(&lines)),
            "日本"
        );
        assert_eq!(chars_in("a日本b", 2, 4), (1, 2));
    }

    #[test]
    fn the_cells_of_a_line_are_its_characters_for_the_mark() {
        assert_eq!(chars_in("  hello", 2, usize::MAX), (2, 5));
        assert_eq!(chars_in("  hello", 10, 12), (7, 0));
    }

    fn link(lines: &[&str], width: usize, row: usize, column: usize) -> Option<String> {
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        link_at(&lines, width, row, column, &[])
    }

    #[test]
    fn a_link_exactly_as_wide_as_its_line_is_not_joined_to_the_word_after_it() {
        let lines = ["  https://example.com/aaaa", "  nextword here"];
        let said = ["https://example.com/aaaa nextword here"];
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        assert_eq!(
            link_at(&lines, 26, 0, 5, &said).as_deref(),
            Some("https://example.com/aaaa")
        );
        assert_eq!(link_at(&lines, 26, 1, 4, &said), None);
    }

    #[test]
    fn a_link_its_text_holds_whole_is_joined_across_the_cut() {
        let lines = ["  https://example.com/aaaa", "  bbb/end here"];
        let said = ["see https://example.com/aaaabbb/end here"];
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        let whole = Some("https://example.com/aaaabbb/end".to_owned());
        assert_eq!(link_at(&lines, 26, 0, 5, &said), whole);
        assert_eq!(link_at(&lines, 26, 1, 4, &said), whole);
    }

    #[test]
    fn a_click_on_a_link_finds_all_of_it_and_none_of_the_sentence_around_it() {
        let line = "  see https://example.com/a?b=1. Then";
        assert_eq!(
            link(&[line], 80, 0, 10).as_deref(),
            Some("https://example.com/a?b=1")
        );
        assert_eq!(link(&[line], 80, 0, 3), None);
        assert_eq!(link(&[line], 80, 0, 34), None);
    }

    #[test]
    fn a_link_in_quotes_angle_brackets_or_a_list_leaves_the_punctuation_out() {
        let line = "  \"https://example.com/a\" <https://example.com/b> https://example.com/c, end";
        assert_eq!(
            link(&[line], 80, 0, 5).as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            link(&[line], 80, 0, 30).as_deref(),
            Some("https://example.com/b")
        );
        assert_eq!(
            link(&[line], 80, 0, 55).as_deref(),
            Some("https://example.com/c")
        );
    }

    #[test]
    fn a_link_drawn_after_its_text_in_brackets_leaves_the_bracket_out() {
        let line = "  the docs (https://example.com/wiki/Rust_(language)) say";
        assert_eq!(
            link(&[line], 80, 0, 20).as_deref(),
            Some("https://example.com/wiki/Rust_(language)")
        );
    }

    #[test]
    fn a_link_cut_at_the_end_of_a_line_is_found_from_either_half() {
        let lines = ["  https://example.com/a/very/lo", "  ng/path and more"];
        let whole = Some("https://example.com/a/very/long/path".to_owned());
        assert_eq!(link(&lines, 32, 0, 5), whole);
        assert_eq!(link(&lines, 32, 1, 3), whole);
    }

    #[test]
    fn a_link_that_ends_a_line_with_room_left_is_not_joined_to_the_next() {
        let lines = ["  go to https://example.com", "  next line"];
        assert_eq!(
            link(&lines, 80, 0, 10).as_deref(),
            Some("https://example.com")
        );
    }

    #[test]
    fn a_link_that_ends_a_word_wrapped_line_is_not_joined_to_the_next_word() {
        let lines = ["  read https://example.com/x", "  documentation now"];
        assert_eq!(
            link(&lines, 30, 0, 10).as_deref(),
            Some("https://example.com/x")
        );
    }

    #[test]
    fn a_link_alone_on_a_line_it_does_not_fill_is_not_joined_to_the_next_word() {
        let lines = ["  https://example.com/x", "  documentation now"];
        assert_eq!(
            link(&lines, 30, 0, 5).as_deref(),
            Some("https://example.com/x")
        );
        assert_eq!(link(&lines, 30, 1, 4), None);
    }

    #[test]
    fn a_link_cut_under_a_bullet_is_found_from_either_half() {
        let lines = ["• https://example.com/a/very/lon", "  g/path and more"];
        let whole = Some("https://example.com/a/very/long/path".to_owned());
        assert_eq!(link(&lines, 32, 0, 5), whole);
        assert_eq!(link(&lines, 32, 1, 3), whole);
    }

    /// Every cell of every line of `source` drawn as the transcript draws a
    /// reply, `width` cells wide behind its two-cell gutter, and the link a
    /// click there opens, where it opens one.
    fn links_clicked(source: &str, width: usize) -> Vec<String> {
        let lines: Vec<String> =
            crate::markdown::render(source, width - 2, &crate::theme::classic())
                .iter()
                .map(|line| format!("  {}", shown(line)))
                .collect();
        let mut opened = Vec::new();
        for (row, line) in lines.iter().enumerate() {
            for column in 0..text::width(line) {
                opened.extend(link_at(&lines, width, row, column, &[source]));
            }
        }
        opened.dedup();
        opened
    }

    #[test]
    fn a_link_cut_in_a_quote_a_code_block_or_a_table_opens_whole_from_every_part() {
        let whole = "https://example.com/a/very/long/path/that/wraps/here";
        for source in [
            format!("> see {whole} end"),
            format!("> - see {whole} end"),
            format!("```\n{whole}\n```"),
            format!("| a | b |\n|---|---|\n| x | {whole} |"),
        ] {
            assert_eq!(links_clicked(&source, 26), [whole], "{source}");
        }
    }

    /// A code block's line is cut where the pane ends, wherever a word is on
    /// it, so a link after a command is cut part way along its line rather
    /// than starting one of its own, as a cut word does in prose.
    #[test]
    fn a_link_cut_after_other_words_on_a_code_line_opens_whole_from_every_part() {
        let whole = "https://example.com/a/very/long/path/that/wraps/here";
        for source in [
            format!("```\ncurl -sL {whole}\n```"),
            format!("```\ngit clone {whole} out\n```"),
            format!("> ```\n> curl {whole}\n> ```"),
        ] {
            assert_eq!(links_clicked(&source, 26), [whole], "{source}");
        }
    }

    #[test]
    fn a_word_after_a_quote_bar_is_not_joined_to_a_link_that_filled_the_line_above() {
        let lines = ["  ▎ https://example.com/aaaa", "  ▎ nextword here"];
        let said = ["> https://example.com/aaaa nextword here"];
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        assert_eq!(
            link_at(&lines, 28, 0, 6, &said).as_deref(),
            Some("https://example.com/aaaa")
        );
        assert_eq!(link_at(&lines, 28, 1, 6, &said), None);
    }

    #[test]
    fn a_click_never_opens_part_of_a_link_a_character_that_draws_as_nothing_splits() {
        // Each draws in no cell, so the terminal shows `https://github.com/x`
        // and `https://example.com/y` with nothing between their letters.
        for hidden in ['\u{200b}', '\u{200e}', '\u{2060}', '\u{feff}'] {
            let line = format!("  see https://github.co{hidden}m/x now");
            for column in 6..26 {
                let opened = link(&[line.as_str()], 80, 0, column);
                assert!(
                    opened.as_ref().is_none_or(|link| link.contains(hidden)),
                    "{hidden:?} at {column} opened {opened:?}"
                );
            }
        }
    }

    #[test]
    fn a_click_never_opens_part_of_a_link_an_accent_is_drawn_over() {
        let line = "  see https://exam\u{301}ple.com/y now";
        for column in 6..27 {
            let opened = link(&[line], 80, 0, column);
            assert!(
                opened.as_ref().is_none_or(|link| link.contains('\u{301}')),
                "at {column} opened {opened:?}"
            );
        }
    }

    #[test]
    fn a_character_that_draws_as_nothing_after_a_link_is_left_out_of_it() {
        let line = "  see https://example.com/x\u{200b} now";
        assert_eq!(
            link(&[line], 80, 0, 10).as_deref(),
            Some("https://example.com/x")
        );
    }

    #[test]
    fn a_scheme_with_nothing_after_it_is_no_link() {
        assert_eq!(link(&["  https:// alone"], 80, 0, 4), None);
    }

    #[test]
    fn a_link_a_row_was_cut_short_at_is_not_opened_from_the_part_drawn() {
        let cut = "⚙ WebFetch  https://example.com/docs/a/lo…  8 B";
        assert_eq!(link(&[cut], 80, 0, 20), None);
        let front = "⚙ Read  …?next=https://example.com/b  8 B";
        assert_eq!(link(&[front], 80, 0, 25), None);
        let after = "⚙ WebFetch  https://example.com/docs …more";
        assert_eq!(
            link(&[after], 80, 0, 20).as_deref(),
            Some("https://example.com/docs")
        );
    }
}
