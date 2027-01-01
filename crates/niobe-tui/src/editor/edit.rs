// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Editing a file open in the Editor, and taking an edit back.
//!
//! Every change is one replacement — the text between two spots made into
//! other text ([`crate::files::Text::replace`]) — and the keys are made of
//! it: a character typed replaces the selection or nothing, a line broken
//! puts in a line break and the indentation the line had, an indent or a
//! comment replaces the lines it covers whole. So the [`History`] that takes
//! a change back keeps one shape of step, the spot it started at, what it
//! took out and what it put in, and undoing a step is the replacement the
//! other way round.
//!
//! The history knows which of its steps the file on disk holds, and which a
//! save on its way will have it hold, so a buffer is unsaved exactly while
//! what it holds is not what was read or last saved, or is not what a save
//! still being written puts there: undone back to there, it is saved again.

use std::collections::VecDeque;

use crate::files::{Content, Spot, Text};

use super::buffer::{Buffer, glyphs};

/// The most steps a buffer keeps to undo: past them, the oldest is
/// forgotten. A step holds what it took out, so a history of pastes is held
/// to what the operator could have typed or pasted that many times.
pub(crate) const MOST_STEPS: usize = 10_000;

/// Where the cursor was, and the selection's other end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    cursor: (usize, usize),
    anchor: Option<(usize, usize)>,
}

/// One change, as undo takes it back and redo makes it again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Step {
    /// Where the text it took out started.
    from: Spot,
    removed: String,
    inserted: String,
    /// Where the cursor was before it, which undo puts it back to.
    before: Place,
    /// And after it, which redo puts it at.
    after: Place,
    /// Whether it is a character typed, which joins the character typed
    /// before it into one step, so undo takes back a word at a time.
    typed: bool,
}

/// The changes made to a buffer, to undo and redo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct History {
    done: VecDeque<Step>,
    undone: Vec<Step>,
    /// How many of `done` the file on disk holds, where some number does: a
    /// step taken out of it since, or one made after undoing past it, leaves
    /// none that does.
    clean: Option<usize>,
    /// Where a save is on its way, how many of `done` it writes, kept as
    /// `clean` is — `Some(None)` where no number reaches it any more. Once
    /// it is written, that is what the file holds.
    writing: Option<Option<usize>>,
}

impl History {
    /// A history with nothing to undo whose text the file on disk does not
    /// hold: edits recovered over a file that changed since they were made.
    pub(crate) fn unsaved() -> Self {
        Self {
            clean: None,
            ..Self::default()
        }
    }

    /// Forgets every step, for text read in place of the buffer's, which
    /// the file holds. A save on its way stays on its way, though no state
    /// of the history is known to be what it writes.
    pub(crate) fn read_again(&mut self) {
        *self = Self {
            writing: self.writing.map(|_| None),
            ..Self::default()
        };
    }
}

impl Default for History {
    fn default() -> Self {
        Self {
            done: VecDeque::new(),
            undone: Vec::new(),
            clean: Some(0),
            writing: None,
        }
    }
}

impl History {
    /// Whether the buffer holds what the file on disk does not, or will not
    /// once the save on its way is written.
    pub(crate) fn is_dirty(&self) -> bool {
        let now = Some(self.done.len());
        self.clean != now || self.writing.is_some_and(|writing| writing != now)
    }

    /// Whether a save is on its way.
    pub(crate) fn is_saving(&self) -> bool {
        self.writing.is_some()
    }

    /// A save of what the buffer holds now is on its way.
    pub(crate) fn save_sent(&mut self) {
        self.writing = Some(Some(self.done.len()));
    }

    /// The save on its way was written: the file holds the state it was
    /// sent from, wherever undo and redo have moved the buffer since — or
    /// none the history reaches, where a step made since took that away.
    pub(crate) fn save_written(&mut self) {
        if let Some(writing) = self.writing.take() {
            self.clean = writing;
        }
    }

    /// The save on its way was not written: the file holds what it did.
    pub(crate) fn save_not_written(&mut self) {
        self.writing = None;
    }

    /// Whether the file holds, or a save on its way writes, the state
    /// `at` steps in.
    fn on_disk(&self, at: usize) -> bool {
        self.clean == Some(at) || self.writing == Some(Some(at))
    }

    /// The states the file holds or a save on its way writes, to keep as
    /// the steps move under them.
    fn disk_states(&mut self) -> impl Iterator<Item = &mut Option<usize>> {
        std::iter::once(&mut self.clean).chain(self.writing.as_mut())
    }

    /// Records `step`, joining it to the one before where both are
    /// characters typed one after the other — but never across a state
    /// the file on disk holds or a save on its way writes, which undo has
    /// to be able to stop at, and never a space typed after something else,
    /// so a step is a word.
    fn push(&mut self, step: Step) {
        self.undone.clear();
        let now = self.done.len();
        for state in self.disk_states() {
            *state = state.filter(|at| *at <= now);
        }
        let on_disk = self.on_disk(now);
        if let Some(last) = self.done.back_mut()
            && !on_disk
            && joins(last, &step)
        {
            last.inserted.push_str(&step.inserted);
            last.after = step.after;
            return;
        }
        self.done.push_back(step);
        if self.done.len() > MOST_STEPS {
            self.done.pop_front();
            for state in self.disk_states() {
                *state = state.and_then(|at| at.checked_sub(1));
            }
        }
    }
}

/// Whether `next`, typed after `last`, is part of the same word.
fn joins(last: &Step, next: &Step) -> bool {
    let starts_word = next.inserted.starts_with(char::is_whitespace)
        && !last.inserted.ends_with(char::is_whitespace);
    last.typed
        && next.typed
        && last.removed.is_empty()
        && next.removed.is_empty()
        && !next.inserted.contains('\n')
        && !starts_word
        && end_of(last.from, &last.inserted) == next.from
}

/// The spot after `text` put in at `from`.
fn end_of(from: Spot, text: &str) -> Spot {
    match text.rfind('\n') {
        Some(at) => Spot {
            line: from.line + text.matches('\n').count(),
            byte: text.len() - at - 1,
        },
        None => Spot {
            line: from.line,
            byte: from.byte + text.len(),
        },
    }
}

impl Buffer {
    /// Its text, where it was read as text.
    fn text(&self) -> Option<&Text> {
        match &self.content {
            Some(Content::Text(text)) => Some(text),
            Some(
                Content::Image(_)
                | Content::Binary { .. }
                | Content::TooLarge { .. }
                | Content::TooManyLines { .. }
                | Content::Unreadable(_),
            )
            | None => None,
        }
    }

    /// Whether it can be edited: it was read as text.
    pub(crate) fn is_editable(&self) -> bool {
        self.text().is_some()
    }

    /// The spot of the glyph that starts in `column` of `line` as drawn, or
    /// the end of what is drawn of the line where `column` is past it.
    pub(super) fn spot_at(&self, line: usize, column: usize) -> Spot {
        let held = self.lines().get(line).map_or("", String::as_str);
        let drawn = glyphs(held);
        let byte = drawn
            .iter()
            .find(|glyph| column < glyph.cell + glyph.width)
            .map_or(crate::files::laid_out(held).len(), |glyph| glyph.byte);
        Spot { line, byte }
    }

    /// The column `spot` is drawn at: after the glyph it falls in or ends.
    pub(super) fn column_at(&self, spot: Spot) -> usize {
        let held = self.lines().get(spot.line).map_or("", String::as_str);
        glyphs(held)
            .iter()
            .take_while(|glyph| glyph.byte < spot.byte)
            .last()
            .map_or(0, |glyph| glyph.cell + glyph.width)
    }

    fn place(&self) -> Place {
        Place {
            cursor: (self.line, self.column),
            anchor: self.anchor,
        }
    }

    fn put(&mut self, place: Place) {
        (self.line, self.column) = place.cursor;
        self.anchor = place.anchor;
        self.follow_cursor = true;
    }

    /// The selection, its start first, where something is selected.
    pub(super) fn selected(&self) -> Option<(Spot, Spot)> {
        let anchor = self.anchor?;
        let ends = (
            self.spot_at(anchor.0, anchor.1),
            self.spot_at(self.line, self.column),
        );
        let (from, to) = (ends.0.min(ends.1), ends.0.max(ends.1));
        (from != to).then_some((from, to))
    }

    /// What is selected, where anything is.
    pub(super) fn selected_text(&self) -> Option<String> {
        let (from, to) = self.selected()?;
        Some(self.text()?.slice(from, to))
    }

    /// Selects every line.
    pub(super) fn select_all(&mut self) {
        let Some(end) = self.text().map(Text::end) else {
            return;
        };
        self.anchor = Some((0, 0));
        self.line = end.line;
        self.column = self.column_at(end);
        self.follow_cursor = true;
    }

    /// The text from `from` to `to` made `with`, the cursor put after it
    /// and nothing selected, recorded to undo. Returns whether it was made:
    /// not where the buffer is not text, or the text would pass the most
    /// lines the Editor holds.
    fn edit(&mut self, from: Spot, to: Spot, with: &str, typed: bool) -> bool {
        let before = self.place();
        let Some(Content::Text(text)) = self.content.as_mut() else {
            return false;
        };
        let (from, to) = (text.clamped(from.min(to)), text.clamped(from.max(to)));
        let Some((removed, end)) = text.replace(from, to, with) else {
            return false;
        };
        self.anchor = None;
        self.line = end.line;
        self.column = self.column_at(end);
        self.follow_cursor = true;
        self.moved(from, to, end);
        if self.lexed.is_some_and(|(line, _)| from.line < line) {
            self.lexed = None;
        }
        let after = self.place();
        self.history.push(Step {
            from,
            removed,
            inserted: with.to_owned(),
            before,
            after,
            typed,
        });
        true
    }

    /// `text` put in at the cursor, over what is selected. `typed` where it
    /// is one character typed, which undo takes back a word at a time.
    pub(super) fn put_in(&mut self, text: &str, typed: bool) -> bool {
        let (from, to) = self.selected().unwrap_or_else(|| {
            let here = self.spot_at(self.line, self.column);
            (here, here)
        });
        self.edit(from, to, text, typed)
    }

    /// Enter: a line break over what is selected, the new line indented as
    /// far as the one it was broken from.
    pub(super) fn break_line(&mut self) -> bool {
        let (from, _) = self.selected().unwrap_or_else(|| {
            let here = self.spot_at(self.line, self.column);
            (here, here)
        });
        let held = self.lines().get(from.line).map_or("", String::as_str);
        let indent: String = held
            .get(..from.byte)
            .unwrap_or_default()
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        self.put_in(&format!("\n{indent}"), false)
    }

    /// Backspace: what is selected, or the glyph before the cursor, or the
    /// line break before its line.
    pub(super) fn delete_back(&mut self) -> bool {
        if let Some((from, to)) = self.selected() {
            return self.edit(from, to, "", false);
        }
        let here = self.spot_at(self.line, self.column);
        let held = self.lines().get(here.line).map_or("", String::as_str);
        let from = match glyphs(held).iter().rfind(|glyph| glyph.byte < here.byte) {
            Some(glyph) => Spot {
                line: here.line,
                byte: glyph.byte,
            },
            None if here.line > 0 => Spot {
                line: here.line - 1,
                byte: self.lines().get(here.line - 1).map_or(0, String::len),
            },
            None => return false,
        };
        self.edit(from, here, "", false)
    }

    /// Delete: what is selected, or the glyph under the cursor, or the line
    /// break after its line. A line longer than is drawn ends where it is
    /// cut: the last glyph shown is taken alone, and at the cut nothing is,
    /// since what follows it nobody was shown.
    pub(super) fn delete_on(&mut self) -> bool {
        if let Some((from, to)) = self.selected() {
            return self.edit(from, to, "", false);
        }
        let here = self.spot_at(self.line, self.column);
        let held = self.lines().get(here.line).map_or("", String::as_str);
        let shown = crate::files::laid_out(held).len();
        let to = match glyphs(held).iter().find(|glyph| glyph.byte > here.byte) {
            Some(glyph) => Spot {
                line: here.line,
                byte: glyph.byte,
            },
            None if here.byte < shown => Spot {
                line: here.line,
                byte: shown,
            },
            None if shown < held.len() => return false,
            None if here.line + 1 < self.lines().len() => Spot {
                line: here.line + 1,
                byte: 0,
            },
            None => return false,
        };
        self.edit(here, to, "", false)
    }

    /// The lines a change to whole lines covers: the selection's, but not a
    /// last line it only reaches the start of, or the cursor's.
    fn covered_lines(&self) -> (usize, usize) {
        match self.selected() {
            Some((from, to)) if to.line > from.line && to.byte == 0 => (from.line, to.line - 1),
            Some((from, to)) => (from.line, to.line),
            None => (self.line, self.line),
        }
    }

    /// The lines from `first` to `last` made what `change` makes each of
    /// them, as one step, and selected where they were or the cursor kept
    /// on its line, moved by what its line gained or lost before it.
    fn change_lines(
        &mut self,
        (first, last): (usize, usize),
        change: impl Fn(&str) -> String,
    ) -> bool {
        let had_selection = self.selected().is_some();
        let old: Vec<String> = self.lines().get(first..=last).unwrap_or_default().to_vec();
        let new: Vec<String> = old.iter().map(|line| change(line)).collect();
        if new == old {
            return false;
        }
        let cursor_line = self.line;
        let cursor_byte = self.spot_at(self.line, self.column).byte;
        let end = Spot {
            line: last,
            byte: old.last().map_or(0, String::len),
        };
        if !self.edit(
            Spot {
                line: first,
                byte: 0,
            },
            end,
            &new.join("\n"),
            false,
        ) {
            return false;
        }
        if had_selection {
            self.anchor = Some((first, 0));
            let end = Spot {
                line: last,
                byte: new.last().map_or(0, String::len),
            };
            (self.line, self.column) = (end.line, self.column_at(end));
        } else {
            let (was, now) = (
                old.get(cursor_line - first).map_or(0, String::len),
                new.get(cursor_line - first).map_or(0, String::len),
            );
            let byte = (cursor_byte + now).saturating_sub(was);
            self.line = cursor_line;
            self.column = self.column_at(Spot {
                line: cursor_line,
                byte,
            });
        }
        if let Some(step) = self.history.done.back_mut() {
            step.after = Place {
                cursor: (self.line, self.column),
                anchor: self.anchor,
            };
        }
        true
    }

    /// Tab: with something selected, every line it covers indented by
    /// `unit`; with nothing, `unit` put in at the cursor.
    pub(super) fn indent(&mut self, unit: &str) -> bool {
        if self.selected().is_none() {
            return self.put_in(unit, false);
        }
        self.change_lines(self.covered_lines(), |line| match line.is_empty() {
            true => String::new(),
            false => format!("{unit}{line}"),
        })
    }

    /// Shift+Tab: every line the selection covers, or the cursor's, with a
    /// tab or up to `unit`'s width of spaces taken off its start.
    pub(super) fn outdent(&mut self, unit: &str) -> bool {
        let width = unit.chars().count().max(1);
        self.change_lines(self.covered_lines(), |line| {
            let cut = match line.starts_with('\t') {
                true => 1,
                false => line.bytes().take(width).take_while(|b| *b == b' ').count(),
            };
            line.get(cut..).unwrap_or(line).to_owned()
        })
    }

    /// Ctrl+/: every line the selection covers, or the cursor's, made a
    /// comment with `marker`, or, where every one of them that holds
    /// anything already is, made code again.
    pub(super) fn toggle_comment(&mut self, marker: &str) -> bool {
        let lines = self.covered_lines();
        let held: Vec<&String> = self
            .lines()
            .get(lines.0..=lines.1)
            .unwrap_or_default()
            .iter()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let commented = !held.is_empty()
            && held
                .iter()
                .all(|line| line.trim_start().starts_with(marker));
        let indent = held
            .iter()
            .map(|line| line.len() - line.trim_start().len())
            .min()
            .unwrap_or(0);
        self.change_lines(lines, |line| {
            if line.trim().is_empty() {
                return line.to_owned();
            }
            match commented {
                true => {
                    let start = line.len() - line.trim_start().len();
                    let after = line.get(start + marker.len()..).unwrap_or_default();
                    let after = after.strip_prefix(' ').unwrap_or(after);
                    format!("{}{after}", line.get(..start).unwrap_or_default())
                }
                false => {
                    // The least indent counts bytes, and lines indented with
                    // different whitespace — a tab beside a no-break space —
                    // may not break there: each is cut where its own
                    // characters allow, which is never past its indent.
                    let at = (0..=indent.min(line.len()))
                        .rev()
                        .find(|at| line.is_char_boundary(*at))
                        .unwrap_or(0);
                    let (before, after) = line.split_at(at);
                    format!("{before}{marker} {after}")
                }
            }
        })
    }

    /// Takes the last step back. Returns whether there was one.
    pub(super) fn undo(&mut self) -> bool {
        let Some(step) = self.history.done.pop_back() else {
            return false;
        };
        let Some(Content::Text(text)) = self.content.as_mut() else {
            self.history.done.push_back(step);
            return false;
        };
        let end = end_of(step.from, &step.inserted);
        let Some((_, put_back)) = text.replace(step.from, end, &step.removed) else {
            self.history.done.push_back(step);
            return false;
        };
        self.put(step.before);
        self.after_history();
        self.moved(step.from, end, put_back);
        self.history.undone.push(step);
        true
    }

    /// Makes the last step undone again. Returns whether there was one.
    pub(super) fn redo(&mut self) -> bool {
        let Some(step) = self.history.undone.pop() else {
            return false;
        };
        let Some(Content::Text(text)) = self.content.as_mut() else {
            self.history.undone.push(step);
            return false;
        };
        let end = end_of(step.from, &step.removed);
        let Some((_, made)) = text.replace(step.from, end, &step.inserted) else {
            self.history.undone.push(step);
            return false;
        };
        self.put(step.after);
        self.after_history();
        self.moved(step.from, end, made);
        self.history.done.push_back(step);
        true
    }

    /// What an undo or a redo leaves owed: its lines laid out again.
    fn after_history(&mut self) {
        self.lexed = None;
    }

    /// What Tab puts in: a tab where the file's indented lines open with
    /// tabs, and otherwise as many spaces as the least of its indented lines
    /// opens with, two at the least and four where none is indented.
    pub(super) fn indent_unit(&self) -> String {
        let lines = self.lines();
        let mut tabs = 0usize;
        let mut spaces = 0usize;
        let mut least = usize::MAX;
        for line in lines.iter().take(INDENT_SAMPLE) {
            if line.starts_with('\t') {
                tabs += 1;
            } else if line.starts_with(' ') && !line.trim().is_empty() {
                spaces += 1;
                let width = line.len() - line.trim_start_matches(' ').len();
                if width >= 2 {
                    least = least.min(width);
                }
            }
        }
        match (tabs > spaces, least) {
            (true, _) => "\t".to_owned(),
            (false, usize::MAX) => "    ".to_owned(),
            (false, width) => " ".repeat(width.min(8)),
        }
    }
}

/// The lines from the top a file's indentation is read from.
const INDENT_SAMPLE: usize = 2_000;

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(held: &str) -> Buffer {
        let mut buffer = Buffer::reading("a.rs");
        let _ = buffer.landed(Content::of("a.rs", held.as_bytes().to_vec()), None, None);
        buffer
    }

    fn held(buffer: &Buffer) -> String {
        match buffer.content() {
            Some(Content::Text(text)) => String::from_utf8(text.bytes()).expect("text"),
            other => panic!("not text: {other:?}"),
        }
    }

    fn at(buffer: &mut Buffer, line: usize, column: usize) {
        buffer.line = line;
        buffer.column = column;
        buffer.anchor = None;
    }

    #[test]
    fn a_character_typed_goes_in_at_the_cursor_and_over_a_selection() {
        let mut file = buffer("let a;\n");
        at(&mut file, 0, 4);
        assert!(file.put_in("b", true));
        assert_eq!(held(&file), "let ba;\n");
        assert_eq!(file.cursor(), (0, 5));
        file.anchor = Some((0, 0));
        assert!(file.put_in("x", true));
        assert_eq!(held(&file), "xa;\n");
        assert!(file.is_dirty());
    }

    #[test]
    fn enter_breaks_the_line_and_indents_the_new_one_as_the_old() {
        let mut file = buffer("    let a = 1;\n");
        at(&mut file, 0, 14);
        assert!(file.break_line());
        assert_eq!(held(&file), "    let a = 1;\n    \n");
        assert_eq!(file.cursor(), (1, 4));
    }

    #[test]
    fn backspace_and_delete_take_a_whole_glyph_or_the_line_break() {
        let mut file = buffer("ae\u{301}b\ncd\n");
        at(&mut file, 0, 2);
        assert!(file.delete_back(), "the e and its accent");
        assert_eq!(held(&file), "ab\ncd\n");
        at(&mut file, 1, 0);
        assert!(file.delete_back(), "the line break");
        assert_eq!(held(&file), "abcd\n");
        assert_eq!(file.cursor(), (0, 2));
        at(&mut file, 0, 4);
        assert!(!file.delete_on(), "nothing after the last line");
        at(&mut file, 0, 0);
        assert!(file.delete_on());
        assert_eq!(held(&file), "bcd\n");
        at(&mut file, 0, 0);
        assert!(!file.delete_back(), "nothing before the first");
    }

    /// A line longer than is drawn ends, as far as Delete goes, where it is
    /// cut: the last glyph shown is taken alone, and at the cut nothing is,
    /// rather than every byte nobody was shown going in one key.
    #[test]
    fn delete_at_the_cut_of_a_long_line_takes_nothing_not_shown() {
        let shown = crate::files::SHOWN_LINE_BYTES;
        let long = format!("{}\nnext\n", "x".repeat(shown * 4));
        let mut file = buffer(&long);
        at(&mut file, 0, usize::MAX);
        assert!(!file.delete_on(), "nothing is shown after the cut");
        assert_eq!(held(&file), long);
        at(&mut file, 0, shown - 1);
        assert!(file.delete_on(), "the last glyph shown");
        assert_eq!(held(&file).len(), long.len() - 1, "and only that glyph");
        let short = "ab\ncd\n";
        let mut file = buffer(short);
        at(&mut file, 0, 1);
        assert!(file.delete_on());
        assert_eq!(
            held(&file),
            "a\ncd\n",
            "a line drawn whole loses its last glyph"
        );
    }

    /// Lines holding characters that draw as nothing, which the Editor draws
    /// as `�` — a byte order mark, a zero-width space, a joiner between two
    /// letters of ASCII, a variation selector that selects nothing, a tag, a
    /// soft hyphen — and a run of accents longer than is drawn.
    const HIDDEN: [&str; 7] = [
        "\u{feff}using System;",
        "a\u{200b}b",
        "x\u{200d}y\u{200c}z",
        "a\u{fe00}b",
        "a\u{e0041}b",
        "co\u{ad}op",
        "e\u{301}\u{301}\u{301}\u{301}\u{301}\u{301}\u{301}\u{301}\u{301}\u{301}\u{301}\u{301}z",
    ];

    /// What `before` lost to become `after`, one run of whole characters.
    fn removed(before: &str, after: &str) -> String {
        let mut from = before
            .bytes()
            .zip(after.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        while !before.is_char_boundary(from) {
            from -= 1;
        }
        let to = from + (before.len() - after.len());
        before
            .get(from..to)
            .expect("a deletion takes whole characters")
            .to_owned()
    }

    /// Every glyph the Editor draws of a line, at the cell it is drawn in,
    /// is the glyph Delete takes with the cursor there, and End stands past
    /// the last of them: the cursor is never drawn on one glyph while it
    /// edits another. What is drawn shows each character of the line by one
    /// of its own, so the characters a glyph drawn stands for are the
    /// line's at the same places.
    #[test]
    fn delete_takes_the_glyph_drawn_under_the_cursor_where_a_line_holds_what_draws_as_nothing() {
        for line in HIDDEN {
            let held_before = format!("{line}\nnext\n");
            let shown = crate::files::shown(line);
            let chars: Vec<char> = line.chars().collect();
            let (mut cell, mut char_at) = (0, 0);
            for (drawn, width) in crate::text::graphemes(&shown) {
                let count = drawn.chars().count();
                let stands_for: String = chars.iter().skip(char_at).take(count).collect();
                let mut file = buffer(&held_before);
                at(&mut file, 0, cell);
                assert!(file.delete_on(), "{line:?} at {cell}");
                assert_eq!(
                    removed(&held_before, &held(&file)),
                    stands_for,
                    "{line:?}: the cursor drawn on {drawn:?} at {cell}"
                );
                (cell, char_at) = (cell + width, char_at + count);
            }
            let file = buffer(&held_before);
            let end = file.column_at(Spot {
                line: 0,
                byte: line.len(),
            });
            assert_eq!(end, cell, "{line:?}: End stands past what is drawn");
        }
    }

    /// Lines whose indents begin with different whitespace — a tab beside a
    /// no-break space, which is two bytes — are commented where each line's
    /// own characters allow, and none loses its text.
    #[test]
    fn commenting_lines_indented_with_wide_whitespace_keeps_their_text() {
        let mut file = buffer("\tfoo\n\u{a0}bar\n\u{3000}baz\n");
        file.anchor = Some((0, 0));
        (file.line, file.column) = (2, 3);
        assert!(file.toggle_comment("//"));
        assert_eq!(held(&file), "\t// foo\n// \u{a0}bar\n// \u{3000}baz\n");
    }

    #[test]
    fn a_tab_counts_as_the_cells_it_reaches_and_the_cursor_lands_after_it() {
        let mut file = buffer("\tx\n");
        at(&mut file, 0, 4);
        assert_eq!(file.spot_at(0, 4), Spot { line: 0, byte: 1 });
        assert_eq!(
            file.spot_at(0, 2),
            Spot { line: 0, byte: 0 },
            "inside the tab"
        );
        assert_eq!(file.column_at(Spot { line: 0, byte: 1 }), 4);
        assert!(file.delete_back());
        assert_eq!(held(&file), "x\n");
    }

    #[test]
    fn tab_and_shift_tab_indent_and_outdent_every_line_selected_as_one_step() {
        let mut file = buffer("a\n\nb\nc\n");
        file.anchor = Some((0, 0));
        (file.line, file.column) = (3, 0);
        assert!(file.indent("  "));
        assert_eq!(
            held(&file),
            "  a\n\n  b\nc\n",
            "the last line is only reached"
        );
        assert!(file.outdent("  "));
        assert_eq!(held(&file), "a\n\nb\nc\n");
        assert!(file.undo());
        assert_eq!(held(&file), "  a\n\n  b\nc\n", "one step each");
        at(&mut file, 0, 3);
        assert!(file.outdent("  "));
        assert_eq!(held(&file), "a\n\n  b\nc\n");
        assert_eq!(
            file.cursor(),
            (0, 1),
            "the cursor keeps its place in the line"
        );
    }

    #[test]
    fn a_comment_is_put_at_the_least_indentation_and_taken_off_again() {
        let mut file = buffer("  a\n\n    b\n");
        file.anchor = Some((0, 0));
        (file.line, file.column) = (2, 5);
        assert!(file.toggle_comment("//"));
        assert_eq!(held(&file), "  // a\n\n  //   b\n");
        assert!(file.toggle_comment("//"));
        assert_eq!(held(&file), "  a\n\n    b\n");
    }

    #[test]
    fn the_indentation_tab_puts_in_is_the_files_own() {
        assert_eq!(buffer("fn a() {\n\tb();\n}\n").indent_unit(), "\t");
        assert_eq!(buffer("a:\n  b:\n    c\n").indent_unit(), "  ");
        assert_eq!(buffer("a\nb\n").indent_unit(), "    ");
        assert_eq!(buffer("/*\n * doc\n */\n").indent_unit(), "    ");
    }

    #[test]
    fn characters_typed_one_after_another_undo_a_word_at_a_time() {
        let mut file = buffer("\n");
        for c in "let ab".chars() {
            let _ = file.put_in(&c.to_string(), true);
        }
        assert!(file.undo());
        assert_eq!(held(&file), "let\n");
        assert!(file.undo());
        assert_eq!(held(&file), "\n");
        assert!(!file.undo());
        assert!(!file.is_dirty(), "undone back to what was read");
        assert!(file.redo() && file.redo());
        assert_eq!(held(&file), "let ab\n");
        assert_eq!(file.cursor(), (0, 6));
    }

    #[test]
    fn a_saved_state_is_clean_until_left_and_clean_again_when_undone_back_to() {
        let mut file = buffer("a\n");
        at(&mut file, 0, 1);
        let _ = file.put_in("b", true);
        file.history.save_sent();
        file.history.save_written();
        assert!(!file.is_dirty());
        let _ = file.put_in("c", true);
        assert!(file.is_dirty(), "not joined to the saved step");
        assert!(file.undo());
        assert!(!file.is_dirty());
        assert!(file.undo());
        assert!(
            file.is_dirty(),
            "before the save is not what the file holds"
        );
    }

    #[test]
    fn a_save_written_after_another_edit_leaves_the_buffer_unsaved() {
        let mut file = buffer("a\n");
        let _ = file.put_in("b", true);
        file.history.save_sent();
        let _ = file.put_in("c", true);
        file.history.save_written();
        assert!(file.is_dirty());
    }

    #[test]
    fn a_save_on_its_way_past_the_most_steps_lands_on_the_state_it_was_sent_from() {
        let mut file = buffer("\n");
        let _ = file.put_in("x\n", false);
        file.history.save_sent();
        for _ in 0..MOST_STEPS {
            let _ = file.put_in("y\n", false);
        }
        file.history.save_written();
        assert!(file.is_dirty());
        assert!(file.undo());
        assert!(file.is_dirty());
        while file.undo() {}
        assert_eq!(held(&file), "x\n\n", "the oldest step kept is the first y");
        assert!(!file.is_dirty(), "as the save wrote it");
    }

    #[test]
    fn a_save_on_its_way_of_steps_undone_and_made_over_reaches_no_state() {
        let mut file = buffer("a\n");
        let _ = file.put_in("b", true);
        file.history.save_sent();
        assert!(file.undo());
        let _ = file.put_in("c", true);
        file.history.save_written();
        assert!(file.is_dirty());
        assert!(file.undo());
        assert!(file.is_dirty(), "the file holds the b nothing reaches");
    }

    /// A small seeded generator, so a failing stream can be named by its seed.
    struct Seeded(u64);

    impl Seeded {
        fn below(&mut self, bound: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 % u64::try_from(bound.max(1)).expect("fits")).expect("fits")
        }
    }

    /// One edit of any kind, at a place the stream picks.
    fn random_edit(file: &mut Buffer, random: &mut Seeded) {
        const TYPED: [&str; 6] = ["a", " ", "é", "\t", "界", "x"];
        let lines = file.lines().len();
        let line = random.below(lines);
        let width = glyphs(file.lines().get(line).map_or("", String::as_str))
            .last()
            .map_or(0, |glyph| glyph.cell + glyph.width);
        at(file, line, random.below(width + 2));
        if random.below(4) == 0 {
            let other = random.below(lines);
            file.anchor = Some((other, random.below(6)));
        }
        let _ = match random.below(9) {
            0..=2 => file.put_in(TYPED[random.below(TYPED.len())], true),
            3 => file.break_line(),
            4 => file.delete_back(),
            5 => file.delete_on(),
            6 => file.put_in("pasted\nlines\n", false),
            7 => file.indent("  "),
            _ => file.toggle_comment("//"),
        };
    }

    #[test]
    fn undoing_every_step_of_a_random_edit_stream_gives_back_each_text_and_redo_replays_it() {
        for seed in 1..=300_u64 {
            let mut random = Seeded(seed);
            let mut file = buffer("fn a() {\n\tb();\n}\n\nlet c = \"d\";\n");
            let mut texts = vec![held(&file)];
            for _ in 0..40 {
                // A character joined to the step before it leaves no state
                // between the two for undo to stop at.
                let before = file.history.done.len();
                random_edit(&mut file, &mut random);
                if file.history.done.len() > before {
                    texts.push(held(&file));
                } else if let Some(last) = texts.last_mut() {
                    *last = held(&file);
                }
            }
            let done = texts.len() - 1;
            assert_eq!(file.history.done.len(), done, "seed {seed}");
            for expected in texts.iter().rev().skip(1) {
                assert!(file.undo(), "seed {seed}");
                assert_eq!(&held(&file), expected, "seed {seed}");
            }
            assert!(!file.undo(), "seed {seed}");
            assert!(!file.is_dirty(), "seed {seed}");
            for expected in texts.iter().skip(1) {
                assert!(file.redo(), "seed {seed}");
                assert_eq!(&held(&file), expected, "seed {seed}");
            }
        }
    }

    #[test]
    fn past_the_most_steps_the_oldest_is_forgotten_and_the_file_is_no_state_undo_reaches() {
        let mut file = buffer("\n");
        for _ in 0..=MOST_STEPS {
            let _ = file.put_in("x\n", false);
        }
        assert_eq!(file.history.done.len(), MOST_STEPS);
        while file.undo() {}
        assert!(file.is_dirty(), "what was read is past the oldest kept");
    }
}
