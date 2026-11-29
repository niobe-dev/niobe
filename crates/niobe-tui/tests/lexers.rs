// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The highlighter read as a reader of hostile text: thousands of seeded
//! random lines in every language, made of the pieces its grammars open and
//! close things with and of characters of every width, must read without a
//! panic, and as the Editor relies on them to read.
//!
//! The Editor highlights any file of the repository, on the thread that
//! reads files and on the draw path, so a panic there loses the file queue
//! or the session. Each line's tokens must fall on its character boundaries,
//! in order and apart, and a highlighter picked up at a line from the state
//! the line before left reads the rest as one that read from the top did.
//! A failure names the language and the seed, which is all it needs to be
//! read again.

use niobe_tui::syntax::{Highlighter, Language, MAX_LINE_BYTES, Token};

/// What a grammar opens, closes and escapes things with, in every language
/// the highlighter reads — Markdown's fences, marks and links among them —
/// and the characters a line can hold that are not
/// one cell wide.
const PIECES: &[&str] = &[
    "\"",
    "'",
    "`",
    "\\",
    "\\\"",
    "\\'",
    "/*",
    "*/",
    "//",
    "#",
    "--",
    "<!--",
    "-->",
    "<",
    ">",
    "</",
    "/>",
    "\"\"\"",
    "'''",
    "r\"",
    "r#\"",
    "\"#",
    "r##\"",
    "\"##",
    "b'",
    "${",
    "$(",
    "}",
    "{",
    "(",
    ")",
    "[",
    "]",
    "<<EOF",
    "<<-EOF",
    "<<'EOF'",
    "EOF",
    "\tEOF",
    "\t",
    " ",
    "=",
    ";",
    "fn",
    "let",
    "if",
    "end",
    "0x1F",
    "1e10",
    "3.14",
    "0b",
    "é",
    "日本",
    "\u{200b}",
    "\u{301}",
    "\u{1b}[31m",
    "\u{0}",
    "\u{7f}",
    "%",
    "@",
    "$",
    "&",
    "|",
    "?",
    "!",
    ":",
    "::",
    "->",
    "=>",
    "--[[",
    "]]",
    "[[",
    "{-",
    "-}",
    "(*",
    "*)",
    "#|",
    "|#",
    "{#",
    "#}",
    "{%",
    "%}",
    "<?php",
    "?>",
    "<script>",
    "</script>",
    "<style>",
    "<a href=\"",
    "@@ -1,2 +1,3 @@",
    "+",
    "-",
    "*",
    "~",
    "🦀",
    "\u{feff}",
    "\r",
    "#[",
    "#!",
    "'a",
    "\"\\",
    "\\\\",
    "/",
    "=\"",
    "<!",
    "]]>",
    "<![CDATA[",
    "```",
    "~~~",
    "```rust",
    "````",
    "**",
    "__",
    "_",
    "](",
    "![",
    "> ",
    "# ",
    "- [x] ",
    "1. ",
    "https://",
    "<https://",
    "\\*",
    "[^1]: ",
];

/// A seeded generator, so a failure is replayed by its seed alone.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        let n = u64::try_from(n).unwrap_or(u64::MAX).max(1);
        usize::try_from(self.next() % n).unwrap_or(0)
    }

    /// A character of any kind: a control, ASCII, a combining mark, a wide
    /// one or one from the planes past the first.
    fn char(&mut self) -> char {
        let ranges: [(u32, u32); 6] = [
            (0, 0x20),
            (0x20, 0x7f),
            (0x300, 0x370),
            (0x4e00, 0x4f00),
            (0x1f300, 0x1f400),
            (0x80, 0xd7ff),
        ];
        let (low, high) = ranges[self.below(ranges.len())];
        let offset = u32::try_from(self.next() % u64::from(high - low)).unwrap_or(0);
        char::from_u32(low + offset).unwrap_or('?')
    }

    /// A line of up to `pieces` pieces and characters, now and then one
    /// longer than the highlighter reads, cut mid-character at its limit.
    fn line(&mut self, pieces: usize) -> String {
        let mut line = String::new();
        let long = self.below(40) == 0;
        let count = match long {
            true => MAX_LINE_BYTES,
            false => self.below(pieces),
        };
        for _ in 0..count {
            match self.below(3) {
                0 => line.push(self.char()),
                _ => line.push_str(PIECES[self.below(PIECES.len())]),
            }
            if long && line.len() > MAX_LINE_BYTES + 64 {
                break;
            }
        }
        line
    }
}

/// What a line's tokens must be, whatever the line held.
fn check(tokens: &[Token], line: &str, said: &str) {
    let mut end = 0;
    for token in tokens {
        assert!(
            token.range.start >= end && token.range.start < token.range.end,
            "{said}: tokens out of order or empty: {tokens:?} in {line:?}"
        );
        assert!(token.range.end <= line.len(), "{said}: past the line");
        assert!(
            line.is_char_boundary(token.range.start) && line.is_char_boundary(token.range.end),
            "{said}: off a character boundary: {token:?} in {line:?}"
        );
        end = token.range.end;
    }
}

#[test]
fn random_lines_in_every_language_read_without_a_panic_and_resume_as_they_read() {
    const SEEDS: u64 = 12;
    const LINES: usize = 120;
    for language in Language::ALL {
        for seed in 0..SEEDS {
            let mut random = Seeded(seed ^ (language as u64) << 32);
            let lines: Vec<String> = (0..LINES).map(|_| random.line(60)).collect();
            let said = format!("{language:?}, seed {seed}");

            let mut from_the_top = Highlighter::new(language);
            let mut states = Vec::with_capacity(LINES);
            let mut read = Vec::with_capacity(LINES);
            for line in &lines {
                states.push(from_the_top.state());
                let tokens = from_the_top.line(line);
                check(&tokens, line, &said);
                read.push(tokens);
            }

            let at = random.below(LINES);
            let mut resumed = Highlighter::resume(language, states[at]);
            for (offset, line) in lines[at..].iter().enumerate() {
                assert_eq!(
                    resumed.line(line),
                    read[at + offset],
                    "{said}: picked up at line {at}, line {} read otherwise",
                    at + offset
                );
            }
        }
    }
}
