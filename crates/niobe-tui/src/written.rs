// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Words the operator writes at a question — an answer of their own, or
//! notes on the one they choose — with a cursor in them.
//!
//! The cursor is a byte offset that is always on a glyph's boundary, so it
//! never stands inside a character, an accent and its letter, or a flag;
//! every move and every edit ends on one. Lines are the text's own line
//! breaks: Up and Down move between them, not between the rows a narrow pane
//! wraps one into.

use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

/// The text written and where in it the next character goes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Written {
    text: String,
    /// A byte offset into `text` on a glyph boundary.
    cursor: usize,
}

impl Written {
    /// The text written.
    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    /// The byte offset of the cursor in [`Written::as_str`], on a glyph
    /// boundary.
    pub(crate) fn cursor(&self) -> usize {
        self.cursor
    }

    /// How many bytes are written.
    pub(crate) fn len(&self) -> usize {
        self.text.len()
    }

    /// Everything written taken out, leaving nothing.
    pub(crate) fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    /// Nothing written.
    pub(crate) fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    /// The glyph before the cursor, or nothing at the start of a line.
    pub(crate) fn glyph_before(&self) -> &str {
        self.text[..self.cursor]
            .graphemes(true)
            .next_back()
            .filter(|glyph| !matches!(*glyph, "\n" | "\r\n"))
            .unwrap_or("")
    }

    /// `words` put in at the cursor, which goes on past them — to the end of
    /// the glyph they finish where they join the one after into one, as a
    /// regional indicator typed before another makes a flag.
    pub(crate) fn insert(&mut self, words: &str) {
        self.text.insert_str(self.cursor, words);
        let after = self.cursor.saturating_add(words.len());
        self.cursor = match self.is_boundary(after) {
            true => after,
            false => self.next_boundary(after),
        };
    }

    /// The glyph before the cursor taken out, as Backspace does.
    pub(crate) fn erase_back(&mut self) {
        let from = self.previous_boundary(self.cursor);
        self.text.replace_range(from..self.cursor, "");
        self.cursor = from;
    }

    /// The glyph after the cursor taken out, as Delete does.
    pub(crate) fn erase_forward(&mut self) {
        let to = self.next_boundary(self.cursor);
        self.text.replace_range(self.cursor..to, "");
    }

    /// The cursor one glyph back, a line break being one.
    pub(crate) fn left(&mut self) {
        self.cursor = self.previous_boundary(self.cursor);
    }

    /// The cursor one glyph on, a line break being one.
    pub(crate) fn right(&mut self) {
        self.cursor = self.next_boundary(self.cursor);
    }

    /// The cursor to the start of its line.
    pub(crate) fn home(&mut self) {
        self.cursor = self.line_start(self.cursor);
    }

    /// The cursor to the end of its line.
    pub(crate) fn end(&mut self) {
        self.cursor = self.line_end(self.cursor);
    }

    /// The cursor to the line above, as many glyphs into it as it is into
    /// its own or to its end where it is shorter; on the first line it stays.
    pub(crate) fn up(&mut self) {
        let start = self.line_start(self.cursor);
        if start == 0 {
            return;
        }
        let column = self.column();
        self.cursor = self.offset_in_line(self.line_start(start - 1), column);
    }

    /// The cursor to the line below, as [`Written::up`] moves it to the one
    /// above; on the last line it stays.
    pub(crate) fn down(&mut self) {
        let end = self.line_end(self.cursor);
        if end == self.text.len() {
            return;
        }
        let column = self.column();
        self.cursor = self.offset_in_line(self.after_break(end), column);
    }

    /// How many glyphs the cursor is into its line.
    fn column(&self) -> usize {
        self.text[self.line_start(self.cursor)..self.cursor]
            .graphemes(true)
            .count()
    }

    /// The offset `column` glyphs into the line starting at `start`, or its
    /// end where it holds fewer.
    fn offset_in_line(&self, start: usize, column: usize) -> usize {
        let line = &self.text[start..self.line_end(start)];
        line.grapheme_indices(true)
            .nth(column)
            .map_or(start + line.len(), |(at, _)| start + at)
    }

    /// Where the line holding `at` starts.
    fn line_start(&self, at: usize) -> usize {
        self.text[..at].rfind('\n').map_or(0, |found| found + 1)
    }

    /// Where the line holding `at` ends, before its line break — before the
    /// `\r` of a `\r\n`, which is one glyph the cursor never stands inside.
    fn line_end(&self, at: usize) -> usize {
        let end = self.text[at..]
            .find('\n')
            .map_or(self.text.len(), |found| at + found);
        match self.text[at..end].ends_with('\r') {
            true => end - 1,
            false => end,
        }
    }

    /// Where the next line starts, past the line break at `end`, a line's
    /// end that is not the text's.
    fn after_break(&self, end: usize) -> usize {
        match self.text[end..].starts_with("\r\n") {
            true => end + 2,
            false => end + 1,
        }
    }

    /// Whether `at`, a character boundary, is a glyph's.
    fn is_boundary(&self, at: usize) -> bool {
        self.text.is_char_boundary(at)
            && GraphemeCursor::new(at, self.text.len(), true)
                .is_boundary(&self.text, 0)
                .unwrap_or(true)
    }

    /// The first glyph boundary after `at`, a character boundary, or the
    /// end. Handed the whole text as its one chunk, the segmenter never asks
    /// for more of it.
    fn next_boundary(&self, at: usize) -> usize {
        GraphemeCursor::new(at, self.text.len(), true)
            .next_boundary(&self.text, 0)
            .ok()
            .flatten()
            .unwrap_or(self.text.len())
    }

    /// The last glyph boundary before `at`, a glyph boundary, or the start.
    fn previous_boundary(&self, at: usize) -> usize {
        GraphemeCursor::new(at, self.text.len(), true)
            .prev_boundary(&self.text, 0)
            .ok()
            .flatten()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(text: &str) -> Written {
        let mut written = Written::default();
        written.insert(text);
        written
    }

    #[test]
    fn a_character_goes_in_where_the_cursor_is() {
        let mut words = written("helo");
        words.left();
        words.insert("l");
        assert_eq!(words.as_str(), "hello");
        assert_eq!(words.cursor(), 4);
    }

    #[test]
    fn backspace_and_delete_take_the_glyph_on_either_side() {
        let mut words = written("abcd");
        words.left();
        words.left();
        words.erase_back();
        assert_eq!((words.as_str(), words.cursor()), ("acd", 1));
        words.erase_forward();
        assert_eq!((words.as_str(), words.cursor()), ("ad", 1));
    }

    #[test]
    fn the_cursor_steps_over_a_glyph_of_several_characters_whole() {
        let accented = "e\u{301}";
        let family = "👨\u{200d}👩\u{200d}👧";
        let mut words = written(&format!("a{accented}{family}b"));
        words.left();
        words.left();
        assert_eq!(words.cursor(), 1 + accented.len());
        words.left();
        assert_eq!(words.cursor(), 1);
        words.right();
        words.erase_forward();
        assert_eq!(words.as_str(), format!("a{accented}b"));
        words.erase_back();
        assert_eq!(words.as_str(), "ab");
    }

    #[test]
    fn the_cursor_stops_at_either_end() {
        let mut words = written("ab");
        words.right();
        assert_eq!(words.cursor(), 2);
        words.erase_forward();
        words.home();
        words.left();
        words.erase_back();
        assert_eq!((words.as_str(), words.cursor()), ("ab", 0));
    }

    #[test]
    fn a_character_that_joins_the_glyph_after_it_leaves_the_cursor_past_both() {
        let mut words = written("\u{1F1EA}");
        words.home();
        words.insert("\u{1F1FA}");
        assert_eq!(words.as_str(), "\u{1F1FA}\u{1F1EA}");
        assert_eq!(words.cursor(), words.len(), "the flag is one glyph");
    }

    #[test]
    fn home_and_end_go_to_the_ends_of_the_cursors_line() {
        let mut words = written("one\ntwo\nthree");
        words.up();
        words.home();
        assert_eq!(words.cursor(), 4);
        words.end();
        assert_eq!(words.cursor(), 7);
    }

    #[test]
    fn up_and_down_keep_the_column_where_the_line_is_long_enough() {
        let mut words = written("abcdef\nxy\n123456");
        words.left();
        words.left();
        assert_eq!(words.column(), 4);
        words.up();
        assert_eq!(
            words.cursor(),
            "abcdef\nxy".len(),
            "to the shorter line's end"
        );
        words.up();
        assert_eq!(words.cursor(), 2, "the column is the one it stands at now");
        words.up();
        assert_eq!(words.cursor(), 2, "the first line has none above");
        words.down();
        words.down();
        assert_eq!(words.cursor(), "abcdef\nxy\n12".len());
        words.down();
        assert_eq!(words.cursor(), "abcdef\nxy\n12".len(), "nor the last below");
    }

    #[test]
    fn the_glyph_before_the_cursor_is_none_at_a_lines_start() {
        let mut words = written("ab\ncd");
        words.home();
        assert_eq!(words.glyph_before(), "");
        words.right();
        assert_eq!(words.glyph_before(), "c");
    }

    /// A pasted Windows line break is one glyph: the cursor stands before
    /// or after it, never inside it, however it reaches the line's end.
    #[test]
    fn the_cursor_never_stands_between_a_carriage_return_and_its_line_feed() {
        let mut words = written("a\r\nxyz");

        words.up();
        assert_eq!(
            words.cursor(),
            1,
            "up to a shorter line ends before its break"
        );
        words.home();
        words.end();
        assert_eq!(words.cursor(), 1, "end of the line is before its break");
        words.down();
        assert_eq!(
            words.cursor(),
            4,
            "down from its end goes past the whole break"
        );
        assert_eq!(words.glyph_before(), "x");
        words.home();
        assert_eq!(
            words.glyph_before(),
            "",
            "the line break is not a glyph of the line"
        );
        words.end();
        words.up();
        assert_eq!(words.cursor(), 1);
    }

    #[test]
    fn taking_the_words_leaves_nothing_and_the_cursor_at_the_start() {
        let mut words = written("ab");
        assert_eq!(words.take(), "ab");
        assert_eq!(words, Written::default());
        words.insert("cd");
        words.clear();
        assert_eq!(words, Written::default());
    }
}
