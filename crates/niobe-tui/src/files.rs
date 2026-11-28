// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The repository's files, read for the Editor view.
//!
//! The shell touches no filesystem, so it says what it needs — a file read,
//! by its path in the repository — and the binary hands it something that
//! reads one, as [`crate::watch`] is handed a reader of the repository.
//! [`Files::open`] returns at once, and the file arrives through
//! [`Files::opened`] on a later tick, so a file on a slow disk costs a frame
//! nothing. [`Files::refresh`] asks for one open again where it may have
//! changed, and is answered the same way, or not at all where it did not.
//!
//! What arrives is already laid out for drawing: split into lines, each said
//! to be plain ASCII where it is, and for a language the highlighter reads,
//! with where it stands at every [`CHECKPOINT`]th line ([`Text::of`]). That is work in proportion to the
//! file, done where the file is read rather than on the loop, so that a frame
//! scrolled to the end of a file of a hundred thousand lines highlights the
//! rows on screen and a few hundred above them, not every line before them.

use std::borrow::Cow;

use crate::syntax::{Highlighter, Language, State};
use crate::text;

/// Lines between one kept [`State`] and the next: the most a frame has to
/// highlight above its first row to know how that row starts.
pub const CHECKPOINT: usize = 256;

/// The most of one line the Editor lays out, in bytes. What a longer line
/// holds past it is not drawn, and the line says it was cut: a minified
/// bundle is one line of megabytes, and walking all of it on every key and
/// every frame held the shell up for a second at a time.
pub const SHOWN_LINE_BYTES: usize = 16 * 1024;

/// The most lines the Editor opens a file of.
///
/// A line is a `String` of its own once the file is laid out, so a file of
/// sixteen mebibytes of nothing but line breaks would be sixteen million of
/// them, some four hundred megabytes; a million lines is far past any source
/// file a person reads, and is refused by counting the line breaks before
/// any line is made.
pub const MOST_LINES: usize = 1_000_000;

/// Where the shell gets the repository's files from.
pub trait Files {
    /// Asks for the file at `path`, relative to the repository's root.
    /// Returns at once; the file arrives through [`Files::opened`].
    fn open(&mut self, path: &str);

    /// Asks for the file at `path` again, where it may have changed since
    /// it was read. Returns at once; where it did change, it arrives through
    /// [`Files::opened`] as an opened file does, and where nothing says it
    /// did, a reader may answer nothing at all. One asked for again while it
    /// is still being read is the same request.
    ///
    /// Reads it again whole unless a reader knows better.
    fn refresh(&mut self, path: &str) {
        self.open(path);
    }

    /// A file asked for that has been read since the last call, or `None`.
    /// Never blocks.
    fn opened(&mut self) -> Option<Opened>;
}

/// A file read for the Editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    /// The path it was asked for by.
    pub path: String,
    /// What it holds, or why it is not shown.
    pub content: Content,
}

/// What a file opened in the Editor holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// Text, laid out for drawing.
    Text(Text),
    /// Not text: bytes that are not UTF-8, or that hold a NUL. Its size.
    Binary {
        /// Its size in bytes.
        bytes: u64,
    },
    /// Larger than the Editor opens. Its size.
    TooLarge {
        /// Its size in bytes.
        bytes: u64,
        /// The most the Editor opens, in bytes.
        limit: u64,
        /// Whether `bytes` is what was read of a file that grew while it
        /// was read, which it holds at least, rather than the size it said.
        at_least: bool,
    },
    /// Text of more than [`MOST_LINES`] lines, which the Editor does not
    /// open. How many lines it holds.
    TooManyLines {
        /// Its lines, counted as [`Text::of`] would split them.
        lines: u64,
    },
    /// It could not be read, and why, in words the operator reads: not a
    /// regular file, outside the repository, gone.
    Unreadable(String),
}

impl Content {
    /// What `bytes`, read from `path`, are to the Editor: text where they are
    /// UTF-8 with no NUL in them, and otherwise binary; and text of more
    /// than [`MOST_LINES`] lines is its count, worked out before any line is
    /// laid out.
    ///
    /// A NUL is valid UTF-8, but no text file holds one, and an image or an
    /// archive often happens to be valid UTF-8 for its first few kilobytes.
    pub fn of(path: &str, bytes: Vec<u8>) -> Self {
        let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if bytes.contains(&0) {
            return Content::Binary { bytes: size };
        }
        let Ok(held) = String::from_utf8(bytes) else {
            return Content::Binary { bytes: size };
        };
        match lines_in(&held) {
            lines if lines > MOST_LINES => Content::TooManyLines {
                lines: u64::try_from(lines).unwrap_or(u64::MAX),
            },
            _ => Content::Text(Text::of(path, &held)),
        }
    }
}

/// A text file's lines, and where the highlighter stands every
/// [`CHECKPOINT`] lines of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    lines: Vec<String>,
    /// For each line, whether what [`laid_out`] keeps of it is printable
    /// ASCII and tabs, which draws as itself with the tabs made spaces.
    plain: Vec<bool>,
    language: Option<Language>,
    checkpoints: Vec<State>,
    crlf: bool,
    empty: bool,
}

impl Text {
    /// The text `held`, read from `path`, whose name says what language it
    /// is in.
    ///
    /// A file that ends with a line break has no empty line after it, as an
    /// editor shows it; an empty file is one empty line. A carriage return
    /// before a line break is the line ending, not part of the line. Every
    /// line is made, so [`Content::of`], which counts them first, is how a
    /// file of more than [`MOST_LINES`] is refused.
    pub fn of(path: &str, held: &str) -> Self {
        let body = held.strip_suffix('\n').unwrap_or(held);
        let mut crlf = false;
        let lines: Vec<String> = body
            .split('\n')
            .map(|line| match line.strip_suffix('\r') {
                Some(line) => {
                    crlf = true;
                    line.to_owned()
                }
                None => line.to_owned(),
            })
            .collect();
        let language = Language::from_path(path);
        let checkpoints = language.map_or_else(Vec::new, |language| checkpoints(language, &lines));
        let plain = lines.iter().map(|line| is_plain(laid_out(line))).collect();
        Self {
            lines,
            plain,
            language,
            checkpoints,
            crlf,
            empty: held.is_empty(),
        }
    }

    /// Whether the file holds nothing at all, which is still one empty line
    /// to draw.
    pub fn is_empty(&self) -> bool {
        self.empty
    }

    /// Every line, without its line ending.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Whether line `at`, counted from 0, draws as itself but for its tabs:
    /// worked out where the file is read, so that a search reading every
    /// line at each key reads no byte of one that cannot hold its query.
    pub(crate) fn is_plain(&self, at: usize) -> bool {
        self.plain.get(at).copied().unwrap_or(false)
    }

    /// The language its name says it is in, where the highlighter reads one.
    pub fn language(&self) -> Option<Language> {
        self.language
    }

    /// Whether its lines end in a carriage return and a line break.
    pub fn crlf(&self) -> bool {
        self.crlf
    }

    /// A highlighter that has read every line before `line`, resumed from
    /// the nearest checkpoint at or above it, and the line it stands at:
    /// the caller reads the lines from there to `line` to catch it up.
    pub(crate) fn highlighter_near(&self, line: usize) -> Option<(Highlighter, usize)> {
        let language = self.language?;
        let at = (line / CHECKPOINT).min(self.checkpoints.len().saturating_sub(1));
        let state = self.checkpoints.get(at).copied().unwrap_or_default();
        Some((Highlighter::resume(language, state), at * CHECKPOINT))
    }
}

/// How many lines [`Text::of`] splits `held` into: one more than the line
/// breaks before a last one that ends the file.
fn lines_in(held: &str) -> usize {
    let body = held.strip_suffix('\n').unwrap_or(held);
    body.bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        .saturating_add(1)
}

/// The start of `line` the Editor lays out: all of it, or its first
/// [`SHOWN_LINE_BYTES`] cut at a character's boundary.
pub(crate) fn laid_out(line: &str) -> &str {
    if line.len() <= SHOWN_LINE_BYTES {
        return line;
    }
    let mut end = SHOWN_LINE_BYTES;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line.get(..end).unwrap_or_default()
}

/// What [`laid_out`] keeps of `line` as the Editor draws it, and as its
/// highlighter reads it: every control character shown, since a file is
/// whatever the repository holds and an escape in it would otherwise act on
/// the terminal or read as nothing, and then tabs expanded to their stops,
/// since a cell cannot hold one — in that order, so that a tab counts the
/// cell a control before it is shown in, as the cursor does.
pub(crate) fn shown(line: &str) -> String {
    match text::controls_shown_in_rows(laid_out(line)) {
        Cow::Borrowed(kept) => text::expand_tabs(kept),
        Cow::Owned(kept) => text::expand_tabs(&kept),
    }
}

/// Whether `line` is printable ASCII and tabs.
fn is_plain(line: &str) -> bool {
    line.bytes()
        .all(|byte| (0x20..0x7f).contains(&byte) || byte == b'\t')
}

/// Where a highlighter reading `lines` in `language` stands at the start of
/// every [`CHECKPOINT`]th line.
fn checkpoints(language: Language, lines: &[String]) -> Vec<State> {
    let mut highlighter = Highlighter::new(language);
    let mut kept = Vec::with_capacity(lines.len() / CHECKPOINT + 1);
    for (at, line) in lines.iter().enumerate() {
        if at % CHECKPOINT == 0 {
            kept.push(highlighter.state());
        }
        let _ = highlighter.line(&shown(line));
    }
    if kept.is_empty() {
        kept.push(highlighter.state());
    }
    kept
}

/// Files read from nowhere: a recorded log being looked at, or a session
/// running outside any repository. Every file asked for is answered as one
/// that could not be read.
#[derive(Debug, Default)]
pub struct Unfiled {
    asked: Vec<String>,
}

impl Files for Unfiled {
    fn open(&mut self, path: &str) {
        self.asked.push(path.to_owned());
    }

    fn opened(&mut self) -> Option<Opened> {
        let path = self.asked.pop()?;
        Some(Opened {
            path,
            content: Content::Unreadable("this session reads no files".to_owned()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(path: &str, held: &str) -> Text {
        match Content::of(path, held.as_bytes().to_vec()) {
            Content::Text(text) => text,
            other => panic!("{path} read as {other:?}"),
        }
    }

    #[test]
    fn a_file_is_its_lines_without_their_endings_or_a_last_empty_one() {
        assert_eq!(text("a.txt", "one\ntwo\n").lines(), ["one", "two"]);
        assert_eq!(text("a.txt", "one\ntwo").lines(), ["one", "two"]);
        assert_eq!(text("a.txt", "").lines(), [""]);
        assert_eq!(text("a.txt", "\n\n").lines(), ["", ""]);
        let crlf = text("a.txt", "one\r\ntwo\r\n");
        assert_eq!(crlf.lines(), ["one", "two"]);
        assert!(crlf.crlf());
        assert!(!text("a.txt", "one\n").crlf());
    }

    /// A file of nothing but line breaks is as many lines as it has bytes,
    /// each a `String` of its own: past the most the Editor opens it is
    /// refused before one is made, and quickly.
    #[test]
    fn a_file_of_more_lines_than_the_editor_opens_is_its_count_and_one_at_the_most_is_text() {
        let refused = Content::of("a.txt", vec![b'\n'; MOST_LINES + 1]);
        let over = u64::try_from(MOST_LINES + 1).expect("a million fits");
        assert!(
            matches!(refused, Content::TooManyLines { lines } if lines == over),
            "laid out as text rather than counted"
        );

        let mut most = vec![b'\n'; MOST_LINES - 1];
        most.push(b'x');
        match Content::of("a.txt", most) {
            Content::Text(text) => assert_eq!(text.lines().len(), MOST_LINES),
            other => panic!("refused: {other:?}"),
        }
    }

    #[test]
    fn a_line_of_printable_ascii_and_tabs_is_plain_and_any_other_is_not() {
        let file = text("a.txt", "let a = 1;\tok\ncaf\u{e9}\na\u{1b}b\n\u{7f}\n");
        let plain: Vec<bool> = (0..5).map(|at| file.is_plain(at)).collect();
        assert_eq!(plain, [true, false, false, false, false]);
    }

    #[test]
    fn an_empty_file_is_empty_and_a_file_of_one_empty_line_is_not() {
        assert!(text("a.txt", "").is_empty());
        assert!(!text("a.txt", "\n").is_empty());
        assert!(!text("a.txt", "x").is_empty());
    }

    #[test]
    fn bytes_that_are_not_utf_8_or_hold_a_nul_are_binary_with_their_size() {
        assert_eq!(
            Content::of("a.png", vec![0x89, b'P', b'N', b'G', 0xff]),
            Content::Binary { bytes: 5 }
        );
        assert_eq!(
            Content::of("a.txt", b"text\0more".to_vec()),
            Content::Binary { bytes: 9 }
        );
    }

    #[test]
    fn a_highlighter_resumed_from_a_checkpoint_reads_a_line_as_one_from_the_top_does() {
        // A block comment opened far above and closed far below every
        // checkpoint between: a highlighter that started fresh at a
        // checkpoint would read the lines inside it as code.
        let mut held = String::from("/*\n");
        for n in 0..(CHECKPOINT * 3) {
            held.push_str(&format!("let x{n} = \"{n}\"; // a\tb\n"));
        }
        held.push_str("*/\nfn after() {}\n");
        let file = text("long.rs", &held);
        assert_eq!(file.language(), Language::from_path("a.rs"));

        let mut from_top = Highlighter::new(file.language().expect("a language"));
        for (at, line) in file.lines().iter().enumerate() {
            let expected = from_top.line(&shown(line));
            let (mut near, start) = file.highlighter_near(at).expect("a language");
            for before in file.lines().get(start..at).expect("in the file") {
                let _ = near.line(&shown(before));
            }
            assert_eq!(near.line(&shown(line)), expected, "line {at}");
        }
    }

    #[test]
    fn a_file_in_no_language_the_highlighter_reads_has_no_highlighter() {
        assert_eq!(text("notes.unknownext", "a\n").highlighter_near(0), None);
    }

    #[test]
    fn a_line_is_drawn_with_its_tabs_expanded_and_its_controls_shown() {
        assert_eq!(shown("\tx"), "    x");
        let escaped = shown("a\u{1b}[31mb");
        assert!(!escaped.contains('\u{1b}'), "{escaped:?}");
        assert!(
            escaped.starts_with('a') && escaped.ends_with("[31mb"),
            "{escaped:?}"
        );
    }

    #[test]
    fn a_control_before_a_tab_is_a_cell_the_tab_counts_from() {
        assert_eq!(shown("\u{1}\tx"), "\u{2401}   x");
    }

    #[test]
    fn a_line_past_the_most_laid_out_is_cut_at_a_characters_boundary() {
        let short = "ab";
        assert_eq!(laid_out(short), short);
        let long = format!("{}é{}", "a".repeat(SHOWN_LINE_BYTES - 1), "b".repeat(10));
        let kept = laid_out(&long);
        assert_eq!(
            kept.len(),
            SHOWN_LINE_BYTES - 1,
            "é straddles the limit and is left off"
        );
        assert_eq!(shown(&long).len(), SHOWN_LINE_BYTES - 1);
    }

    #[test]
    fn a_session_that_reads_no_files_answers_each_as_unreadable() {
        let mut files = Unfiled::default();
        assert_eq!(files.opened(), None);
        files.open("src/lib.rs");
        let opened = files.opened().expect("an answer");
        assert_eq!(opened.path, "src/lib.rs");
        assert!(matches!(opened.content, Content::Unreadable(_)));
        assert_eq!(files.opened(), None);
    }
}
