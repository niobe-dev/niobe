// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Markdown, read a line at a time: what opens the line — a heading, a
//! list's or a quote's mark, a rule, a fence — and then the spans the rest
//! holds — code, strong and plain emphasis, links and addresses.
//!
//! A fence's code is read in the language its label names, by that
//! language's own reader, with what that code leaves open carried in the
//! [`State`] beside the fence, so a block comment in a fenced block of C
//! runs over lines there as it does in a `.c` file. A fence labelled
//! Markdown, or in a language the highlighter does not read, holds its lines
//! as code, unread. A line that opens with a tag or an HTML comment is read
//! as markup, as the HTML reader reads it, and a comment or a tag it leaves
//! open goes on to the next line.
//!
//! It is a reader of lines, not a parser of the document: it does not know
//! the line before, so a setext heading's words are plain and only its
//! underline is marked, a line indented four blanks is read as text, as a
//! list item's would be, rather than as code, a fence opens and closes at
//! any indentation, as one inside a list item does, and a span opened on one
//! line is closed on that line or not at all. Every search ahead for what closes
//! a span starts where the last one of its kind stopped, so a line of marks
//! that close nothing is read in one pass.

use std::ops::Range;

use super::{Fence, Language, State, Token, TokenKind, Within, markup, read_line};

/// The longest run of backticks that opens a code span: a longer one is
/// plain, which spares the reader a search of the line for every length.
const MAX_TICKS: usize = 16;

/// The most blanks a heading or a rule is indented by; four make the line a
/// code block's.
const MAX_INDENT: usize = 3;

/// The tokens of `line` read from `state`, and the state the next line
/// starts in.
pub(super) fn line(line: &str, state: State) -> (Vec<Token>, State) {
    if let Some(fence) = state.fence {
        return fenced(line, fence, state.within);
    }
    match state.within {
        Within::Comment { .. } | Within::Tag => markup::line(line, state),
        Within::Code | Within::Quote { .. } | Within::Raw { .. } | Within::Heredoc { .. } => {
            let mut tokens = Vec::new();
            let state = block(line, &mut tokens);
            (tokens, state)
        }
    }
}

/// A line inside `fence`, whose code left `within` open: the fence's close,
/// or a line of its code.
fn fenced(line: &str, fence: Fence, within: Within) -> (Vec<Token>, State) {
    let start = indent_end(line, 0);
    let end = line.trim_end().len().max(start);
    if closes(&line[start..], fence) {
        return (token(start..end, TokenKind::Attribute), State::default());
    }
    match fence.language {
        Some(language) => {
            let (tokens, inner) = read_line(language, line, State::within(within));
            (tokens, inner.with_fence(Some(fence)))
        }
        None => (
            token(start..end, TokenKind::String),
            State::within(Within::Code).with_fence(Some(fence)),
        ),
    }
}

/// Whether `rest`, a line with its indentation taken off, closes `fence`:
/// as many of its marks or more, and nothing after them but blanks.
fn closes(rest: &str, fence: Fence) -> bool {
    let run = run_of(rest.as_bytes(), 0, fence.mark);
    run >= usize::from(fence.length) && rest[run..].trim().is_empty()
}

/// The marks that open `line` and the spans after them, into `tokens`, and
/// the state the next line starts in.
fn block(line: &str, tokens: &mut Vec<Token>) -> State {
    let bytes = line.as_bytes();
    let indent = indent_end(line, 0);
    let mut at = indent;
    let mut quoted = false;
    while bytes.get(at) == Some(&b'>') {
        push(tokens, at..at + 1, TokenKind::Keyword);
        at = indent_end(line, at + 1);
        quoted = true;
    }
    let rest = &line[at..];
    let end = line.trim_end().len().max(at);
    if !quoted {
        if let Some(fence) = fence_opened(rest) {
            push(tokens, at..end, TokenKind::Attribute);
            return State::default().with_fence(Some(fence));
        }
        if opens_markup(rest) {
            let (mut read, state) = markup::line(line, State::default());
            tokens.append(&mut read);
            return state;
        }
    }
    let shallow = quoted || columns(&line[..indent]) <= MAX_INDENT;
    if shallow && let Some(kind) = whole_line(&line[at..end]) {
        push(tokens, at..end, kind);
        return State::default();
    }
    if let Some(marker) = list_marker(rest) {
        push(tokens, at..at + marker, TokenKind::Keyword);
        at = indent_end(line, at + marker);
        if let Some(task) = task_box(&line[at..]) {
            push(tokens, at..at + task, TokenKind::Constant);
            at += task;
        }
    } else if let Some(read) = definition(line, at, tokens) {
        at = read;
    }
    Spans::new(line, tokens).read(at);
    State::default()
}

/// The fence `rest` opens, where it opens one: three or more backticks or
/// tildes and a label, which for backticks holds none.
fn fence_opened(rest: &str) -> Option<Fence> {
    let mark = *rest
        .as_bytes()
        .first()
        .filter(|c| matches!(c, b'`' | b'~'))?;
    let run = run_of(rest.as_bytes(), 0, mark);
    let label = &rest[run..];
    if run < 3 || (mark == b'`' && label.contains('`')) {
        return None;
    }
    Some(Fence {
        mark,
        length: u8::try_from(run).ok()?,
        language: Language::from_label(label).filter(|language| *language != Language::Markdown),
    })
}

/// Whether `rest` opens with a tag or a comment, rather than an address in
/// angle brackets.
fn opens_markup(rest: &str) -> bool {
    let mut bytes = rest.bytes();
    bytes.next() == Some(b'<')
        && bytes
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, b'/' | b'!' | b'?'))
        && address_in_brackets(rest).is_none()
}

/// What `text`, a line from its first mark to its last, is where the whole
/// of it is one thing: a heading, a setext heading's underline, a rule or a
/// table's row of alignments.
fn whole_line(text: &str) -> Option<TokenKind> {
    let bytes = text.as_bytes();
    let hashes = run_of(bytes, 0, b'#');
    if (1..=6).contains(&hashes) && bytes.get(hashes).is_none_or(|c| is_blank(*c)) {
        return Some(TokenKind::Heading);
    }
    let first = *bytes.first()?;
    if first == b'=' && bytes.iter().all(|c| *c == b'=') {
        return Some(TokenKind::Heading);
    }
    let is_rule = matches!(first, b'-' | b'*' | b'_')
        && bytes.iter().all(|c| *c == first || is_blank(*c))
        && bytes.iter().filter(|c| **c == first).count() >= 3;
    let is_alignment = bytes.contains(&b'|')
        && bytes.contains(&b'-')
        && bytes
            .iter()
            .all(|c| matches!(c, b'|' | b':' | b'-') || is_blank(*c));
    (is_rule || is_alignment).then_some(TokenKind::Keyword)
}

/// How long the list item's mark that opens `rest` is: `-`, `*` or `+`, or
/// up to nine digits and `.` or `)`, followed by a blank or nothing.
fn list_marker(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let digits = bytes.iter().take_while(|c| c.is_ascii_digit()).count();
    let marker = match bytes.first()? {
        b'-' | b'*' | b'+' => 1,
        _ if (1..=9).contains(&digits) && matches!(bytes.get(digits), Some(b'.' | b')')) => {
            digits + 1
        }
        _ => return None,
    };
    bytes
        .get(marker)
        .is_none_or(|c| is_blank(*c))
        .then_some(marker)
}

/// How long the task's box that opens `rest` is — `[ ]`, `[x]` — where one
/// does, followed by a blank or nothing.
fn task_box(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let is_box = matches!(bytes.get(..3), Some(b"[ ]" | b"[x]" | b"[X]"))
        && bytes.get(3).is_none_or(|c| is_blank(*c));
    is_box.then_some(3)
}

/// A link's or a footnote's definition from `at` — `[label]: address`,
/// `[^1]: words` — its label and its address into `tokens`, and where what
/// follows them starts, where the line defines one.
fn definition(line: &str, at: usize, tokens: &mut Vec<Token>) -> Option<usize> {
    let rest = line.get(at..)?;
    let close = rest.strip_prefix('[')?.find(']')? + 1;
    if !rest[close + 1..].starts_with(':') {
        return None;
    }
    push(tokens, at..at + close + 1, TokenKind::Link);
    let after = at + close + 2;
    if rest.starts_with("[^") {
        return Some(after);
    }
    let start = indent_end(line, after);
    let end = line[start..]
        .find(|c: char| c.is_whitespace())
        .map_or(line.len(), |found| start + found);
    push(tokens, start..end, TokenKind::String);
    Some(end)
}

/// The spans of one line: code, emphasis, links and addresses, each closed
/// on the line or read as plain.
struct Spans<'a> {
    line: &'a str,
    bytes: &'a [u8],
    tokens: &'a mut Vec<Token>,
    /// The next run of exactly `n + 1` backticks, for each `n`.
    ticks: [Ahead; MAX_TICKS],
    /// The next mark that closes strong emphasis, for `*` and for `_`.
    strong: [Ahead; 2],
    /// The next mark that closes plain emphasis, for `*` and for `_`.
    emphasis: [Ahead; 2],
    /// The next `]`.
    bracket: Ahead,
    /// The next `)`.
    paren: Ahead,
}

/// Where the next place a search looks for is, as one search found it from
/// a point of the line: the same answer for any later point up to it, so a
/// search is made again only from past what it found.
#[derive(Debug, Clone, Copy, Default)]
struct Ahead(Option<(usize, Option<usize>)>);

impl Ahead {
    /// The first place at or after `from` that `is` holds for.
    fn from(
        &mut self,
        from: usize,
        bytes: &[u8],
        is: impl Fn(&[u8], usize) -> bool,
    ) -> Option<usize> {
        if let Some((asked, found)) = self.0
            && asked <= from
            && found.is_none_or(|found| found >= from)
        {
            return found;
        }
        let found = (from..bytes.len()).find(|&at| is(bytes, at));
        self.0 = Some((from, found));
        found
    }
}

impl<'a> Spans<'a> {
    fn new(line: &'a str, tokens: &'a mut Vec<Token>) -> Self {
        Self {
            line,
            bytes: line.as_bytes(),
            tokens,
            ticks: [Ahead::default(); MAX_TICKS],
            strong: [Ahead::default(); 2],
            emphasis: [Ahead::default(); 2],
            bracket: Ahead::default(),
            paren: Ahead::default(),
        }
    }

    /// Reads the line from `at` to its end.
    fn read(mut self, mut at: usize) {
        while let Some(&c) = self.bytes.get(at) {
            let read = match c {
                b'\\' if self.bytes.get(at + 1).is_some_and(u8::is_ascii_punctuation) => {
                    Some(at + 2)
                }
                b'`' => Some(self.code(at)),
                b'*' | b'_' => Some(self.emphasis(at, c)),
                b'[' | b'!' => self.link(at),
                b'<' => self.address_in_brackets(at),
                b'h' => self.address(at),
                _ => None,
            };
            at = read.unwrap_or_else(|| self.after_character(at));
        }
    }

    /// Where the character at `at` ends.
    fn after_character(&self, at: usize) -> usize {
        at + self.line[at..].chars().next().map_or(1, char::len_utf8)
    }

    /// A code span from the run of backticks at `at`, closed by the next run
    /// as long, and where reading goes on.
    fn code(&mut self, at: usize) -> usize {
        let run = run_of(self.bytes, at, b'`');
        // A run longer than the reader closes has no search of its own.
        let ahead = run.checked_sub(1).and_then(|n| self.ticks.get_mut(n));
        let close = ahead.and_then(|ahead| {
            ahead.from(at + run, self.bytes, |bytes, p| ticks_at(bytes, p) == run)
        });
        match close {
            Some(close) => {
                push(self.tokens, at..close + run, TokenKind::String);
                close + run
            }
            None => at + run,
        }
    }

    /// Emphasis from the run of `mark` at `at` — strong for two or more —
    /// closed by the next run that can close it, and where reading goes on.
    fn emphasis(&mut self, at: usize, mark: u8) -> usize {
        let run = run_of(self.bytes, at, mark);
        let opens = self.bytes.get(at + run).is_some_and(|c| !is_blank(*c))
            && (mark == b'*' || at == 0 || !is_word(self.bytes[at - 1]));
        if !opens {
            return at + run;
        }
        let strong = run >= 2;
        let which = usize::from(mark == b'_');
        let ahead = match strong {
            true => &mut self.strong[which],
            false => &mut self.emphasis[which],
        };
        let close = ahead.from(at + run, self.bytes, |bytes, p| {
            closes_emphasis(bytes, p, mark).is_some_and(|length| (length >= 2) == strong)
        });
        match close {
            Some(close) => {
                let end = close + run_of(self.bytes, close, mark);
                let kind = match strong {
                    true => TokenKind::Strong,
                    false => TokenKind::Emphasis,
                };
                push(self.tokens, at..end, kind);
                end
            }
            None => at + run,
        }
    }

    /// A link from `at` — `[words](address)`, `![words](image)`,
    /// `[words][label]` — its words and its address into the tokens, and
    /// where reading goes on, where one is there.
    fn link(&mut self, at: usize) -> Option<usize> {
        let open = match self.bytes.get(at..at + 2) {
            Some(b"![") => at + 1,
            _ if self.bytes[at] == b'[' => at,
            _ => return None,
        };
        let is = |c: u8| move |bytes: &[u8], p: usize| bytes[p] == c;
        let close = self.bracket.from(open + 1, self.bytes, is(b']'))?;
        match self.bytes.get(close + 1) {
            Some(b'(') => {
                let end = self.paren.from(close + 2, self.bytes, is(b')'))?;
                push(self.tokens, at..close + 1, TokenKind::Link);
                push(self.tokens, close + 1..end + 1, TokenKind::String);
                Some(end + 1)
            }
            Some(b'[') => {
                let end = self.bracket.from(close + 2, self.bytes, is(b']'))?;
                push(self.tokens, at..end + 1, TokenKind::Link);
                Some(end + 1)
            }
            _ => None,
        }
    }

    /// An address in angle brackets at `at`, and where reading goes on.
    fn address_in_brackets(&mut self, at: usize) -> Option<usize> {
        let end = at + address_in_brackets(&self.line[at..])?;
        push(self.tokens, at..end, TokenKind::Link);
        Some(end)
    }

    /// An address written out at `at` — `https://…` at a word's start — to
    /// the blank after it, less the marks a sentence ends it with, and where
    /// reading goes on.
    fn address(&mut self, at: usize) -> Option<usize> {
        let rest = &self.line[at..];
        let starts = (at == 0 || !is_word(self.bytes[at - 1]))
            && (rest.starts_with("https://") || rest.starts_with("http://"));
        if !starts {
            return None;
        }
        let length = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>'))
            .unwrap_or(rest.len());
        let address = rest[..length].trim_end_matches(ends_a_sentence);
        let end = at + address.len();
        push(self.tokens, at..end, TokenKind::Link);
        Some(end)
    }
}

// Searched with a named function rather than a char array: a `[char; N]`
// pattern shares its searcher with every other one of that length in the
// crate, and under the release profile's `opt-level = "z"` one more caller
// stopped it being inlined into `text::one_line`, which a megabyte prompt
// runs through on every frame.
/// Whether `c` is a mark a sentence can end an address with, which is the
/// sentence's rather than the address's.
fn ends_a_sentence(c: char) -> bool {
    matches!(
        c,
        '.' | ',' | ';' | ':' | '!' | '?' | ')' | '"' | '\'' | '*' | '_'
    )
}

/// How long the address in angle brackets that opens `text` is —
/// `<https://…>`, `<mailto:…>` — with its brackets: a scheme of letters, a
/// `:`, and no blank or `<` before the `>`.
fn address_in_brackets(text: &str) -> Option<usize> {
    let inside = text.strip_prefix('<')?;
    let scheme = inside
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
        .count();
    let starts_with_letter = inside
        .bytes()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic());
    if !(2..=32).contains(&scheme) || !starts_with_letter || !inside[scheme..].starts_with(':') {
        return None;
    }
    let end = inside.find(|c: char| c.is_whitespace() || matches!(c, '<' | '>'))?;
    inside[end..].starts_with('>').then_some(end + 2)
}

/// How long the run of backticks that starts at `at` is, where one starts
/// there and not inside a longer one: none otherwise.
fn ticks_at(bytes: &[u8], at: usize) -> usize {
    match at > 0 && bytes[at - 1] == b'`' {
        true => 0,
        false => run_of(bytes, at, b'`'),
    }
}

/// How long the run of `mark` at `at` is, where it closes emphasis: it
/// starts there, after something that is not a blank, and for `_`, ends a
/// word.
fn closes_emphasis(bytes: &[u8], at: usize, mark: u8) -> Option<usize> {
    let before = *bytes.get(at.checked_sub(1)?)?;
    if bytes.get(at) != Some(&mark) || before == mark || is_blank(before) {
        return None;
    }
    let run = run_of(bytes, at, mark);
    let ends_word = mark == b'*' || bytes.get(at + run).is_none_or(|c| !is_word(*c));
    ends_word.then_some(run)
}

/// How many of `mark` there are in a row in `bytes` from `at`.
fn run_of(bytes: &[u8], at: usize, mark: u8) -> usize {
    bytes
        .get(at..)
        .unwrap_or_default()
        .iter()
        .take_while(|c| **c == mark)
        .count()
}

/// Where the blanks from `at` in `line` end.
fn indent_end(line: &str, at: usize) -> usize {
    at + run_while(line.as_bytes().get(at..).unwrap_or_default(), is_blank)
}

fn run_while(bytes: &[u8], is: impl Fn(u8) -> bool) -> usize {
    bytes.iter().take_while(|c| is(**c)).count()
}

/// How many columns the blanks `indent` take, a tab to the next stop of
/// four.
fn columns(indent: &str) -> usize {
    indent.bytes().fold(0, |columns, c| match c {
        b'\t' => columns + 4 - columns % 4,
        _ => columns + 1,
    })
}

fn is_blank(c: u8) -> bool {
    matches!(c, b' ' | b'\t')
}

/// Whether `c` is part of a word: an ASCII letter or digit, or a byte of a
/// character outside ASCII, which a letter of another script is.
fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || !c.is_ascii()
}

/// The one token `range` of `kind`, where it holds anything.
fn token(range: Range<usize>, kind: TokenKind) -> Vec<Token> {
    let mut tokens = Vec::new();
    push(&mut tokens, range, kind);
    tokens
}

/// Adds the token `range` of `kind` to `tokens`, where it holds anything.
fn push(tokens: &mut Vec<Token>, range: Range<usize>, kind: TokenKind) {
    if range.end > range.start {
        tokens.push(Token { range, kind });
    }
}

#[cfg(test)]
mod tests {
    use crate::syntax::tests::{read, shown};
    use crate::syntax::{Highlighter, Language, MAX_LINE_BYTES, State, TokenKind};

    fn token(text: &str, kind: TokenKind) -> (String, TokenKind) {
        (text.to_owned(), kind)
    }

    fn markdown(line: &str) -> Vec<(String, TokenKind)> {
        read(Language::Markdown, line)
    }

    /// Each of `lines` read in order as one Markdown file, and the state the
    /// last left.
    fn file(lines: &[&str]) -> (Vec<Vec<(String, TokenKind)>>, State) {
        let mut highlighter = Highlighter::new(Language::Markdown);
        let read = lines
            .iter()
            .map(|line| shown(line, &highlighter.line(line)))
            .collect();
        (read, highlighter.state())
    }

    #[test]
    fn a_heading_is_read_whole_and_only_where_its_marks_are_followed_by_a_blank() {
        assert_eq!(
            markdown("## Usage `x`"),
            vec![token("## Usage `x`", TokenKind::Heading)]
        );
        assert_eq!(markdown("#"), vec![token("#", TokenKind::Heading)]);
        assert_eq!(markdown("#hashtag"), vec![]);
        assert_eq!(markdown("####### seven"), vec![]);
        assert_eq!(
            markdown("    # indented code"),
            vec![],
            "four blanks make it code"
        );
        assert_eq!(markdown("Title"), vec![]);
        assert_eq!(markdown("====="), vec![token("=====", TokenKind::Heading)]);
    }

    #[test]
    fn a_line_reads_its_code_strong_emphasis_links_and_addresses() {
        let line = "Run `cargo test` with **care** and *thought* or _this_, see \
                    [the docs](https://x.y/a \"T\"), ![logo](a.png), [ref][1], \
                    <https://a.b> and https://c.d/e.";
        let tokens = markdown(line);
        let expect = [
            token("`cargo test`", TokenKind::String),
            token("**care**", TokenKind::Strong),
            token("*thought*", TokenKind::Emphasis),
            token("_this_", TokenKind::Emphasis),
            token("[the docs]", TokenKind::Link),
            token("(https://x.y/a \"T\")", TokenKind::String),
            token("![logo]", TokenKind::Link),
            token("(a.png)", TokenKind::String),
            token("[ref][1]", TokenKind::Link),
            token("<https://a.b>", TokenKind::Link),
            token("https://c.d/e", TokenKind::Link),
        ];
        assert_eq!(tokens, expect.to_vec(), "{line}");
    }

    #[test]
    fn a_mark_with_nothing_to_close_it_or_inside_a_word_is_plain() {
        for line in [
            "a snake_case_name and 2 * 3 * 4",
            "an ** opener with a blank after it **",
            "`one backtick and ``two",
            "[brackets] alone and a [link](without its close",
            "\\*escaped\\* and \\`escaped\\`",
            "an <b>inline</b> tag and a <not address>",
        ] {
            assert_eq!(markdown(line), vec![], "{line}");
        }
        assert_eq!(
            markdown("``a ` b`` c"),
            vec![token("``a ` b``", TokenKind::String)],
            "a code span closes at a run as long as its own"
        );
    }

    #[test]
    fn lists_quotes_and_task_boxes_mark_their_lines_and_read_what_follows() {
        assert_eq!(
            markdown("- [x] done *now*"),
            vec![
                token("-", TokenKind::Keyword),
                token("[x]", TokenKind::Constant),
                token("*now*", TokenKind::Emphasis),
            ]
        );
        assert_eq!(
            markdown("  12. twelfth"),
            vec![token("12.", TokenKind::Keyword)]
        );
        assert_eq!(markdown("* item"), vec![token("*", TokenKind::Keyword)]);
        assert_eq!(markdown("-not a list"), vec![]);
        assert_eq!(
            markdown("> > ## quoted"),
            vec![
                token(">", TokenKind::Keyword),
                token(">", TokenKind::Keyword),
                token("## quoted", TokenKind::Heading),
            ]
        );
    }

    #[test]
    fn rules_table_alignments_and_reference_definitions_are_marked() {
        assert_eq!(markdown("---"), vec![token("---", TokenKind::Keyword)]);
        assert_eq!(markdown(" * * *"), vec![token("* * *", TokenKind::Keyword)]);
        assert_eq!(
            markdown("| --- | :-: |"),
            vec![token("| --- | :-: |", TokenKind::Keyword)]
        );
        assert_eq!(markdown("| a | b |"), vec![]);
        assert_eq!(
            markdown("[docs]: https://x.y \"Docs\""),
            vec![
                token("[docs]", TokenKind::Link),
                token("https://x.y", TokenKind::String),
            ]
        );
        assert_eq!(
            markdown("[^1]: a *note*"),
            vec![
                token("[^1]", TokenKind::Link),
                token("*note*", TokenKind::Emphasis),
            ]
        );
    }

    #[test]
    fn a_fence_reads_its_code_in_the_language_it_names_and_ends_at_its_close() {
        let (lines, state) = file(&["```rust", "fn main() {} // run", "```", "# After"]);
        assert_eq!(lines[0], vec![token("```rust", TokenKind::Attribute)]);
        assert_eq!(
            lines[1],
            vec![
                token("fn", TokenKind::Keyword),
                token("main", TokenKind::Function),
                token("// run", TokenKind::Comment),
            ]
        );
        assert_eq!(lines[2], vec![token("```", TokenKind::Attribute)]);
        assert_eq!(lines[3], vec![token("# After", TokenKind::Heading)]);
        assert_eq!(state, State::default());
    }

    #[test]
    fn a_fences_code_carries_what_it_left_open_to_its_next_line() {
        let (lines, state) = file(&["~~~ c", "int x; /* open", "still */ int y;", "~~~"]);
        assert_eq!(
            lines[2],
            vec![
                token("still */", TokenKind::Comment),
                token("int", TokenKind::Type),
            ]
        );
        assert_eq!(lines[3], vec![token("~~~", TokenKind::Attribute)]);
        assert_eq!(state, State::default());
    }

    #[test]
    fn a_fence_closes_only_at_as_many_of_its_own_marks_and_nothing_after() {
        let (lines, state) = file(&["````", "```", "~~~~", "```` x", "  `````  ", "*a*"]);
        assert_eq!(lines[1], vec![token("```", TokenKind::String)]);
        assert_eq!(lines[2], vec![token("~~~~", TokenKind::String)]);
        assert_eq!(lines[3], vec![token("```` x", TokenKind::String)]);
        assert_eq!(lines[4], vec![token("`````", TokenKind::Attribute)]);
        assert_eq!(lines[5], vec![token("*a*", TokenKind::Emphasis)]);
        assert_eq!(state, State::default());
    }

    #[test]
    fn a_fence_in_no_language_it_reads_or_in_markdown_holds_its_lines_as_code() {
        for label in ["text", "markdown", ""] {
            let (lines, state) = file(&[&format!("```{label}"), "# not a heading", "```"]);
            assert_eq!(
                lines[1],
                vec![token("# not a heading", TokenKind::String)],
                "{label}"
            );
            assert_eq!(state, State::default(), "{label}");
        }
        assert_eq!(
            markdown("```inline``` code"),
            vec![token("```inline```", TokenKind::String)],
            "a label with a backtick opens no fence"
        );
    }

    #[test]
    fn a_line_past_the_bound_inside_a_fence_leaves_the_fence_open() {
        let long = "x".repeat(MAX_LINE_BYTES + 10);
        let (lines, state) = file(&["```", &long, "```", "# After"]);
        assert_eq!(lines[3], vec![token("# After", TokenKind::Heading)]);
        assert_eq!(state, State::default());
    }

    #[test]
    fn html_comments_and_tags_are_read_as_markup_across_lines() {
        let (lines, state) = file(&[
            "<!--",
            "SPDX-License-Identifier: Apache-2.0",
            "-->",
            "<p align=\"center\">",
            "# Title",
        ]);
        assert_eq!(lines[0], vec![token("<!--", TokenKind::Comment)]);
        assert_eq!(
            lines[1],
            vec![token(
                "SPDX-License-Identifier: Apache-2.0",
                TokenKind::Comment
            )]
        );
        assert_eq!(lines[2], vec![token("-->", TokenKind::Comment)]);
        assert_eq!(
            lines[3],
            vec![
                token("p", TokenKind::Keyword),
                token("align", TokenKind::Property),
                token("\"center\"", TokenKind::String),
            ]
        );
        assert_eq!(lines[4], vec![token("# Title", TokenKind::Heading)]);
        assert_eq!(state, State::default());
    }
}
