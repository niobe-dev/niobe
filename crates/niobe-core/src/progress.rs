// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! How far a build or a test run has got, read off its output as it prints.
//!
//! [`crate::test_run`] reads a run's counts once it has ended, from its whole
//! output and its exit status, and refuses anything less. This reads the
//! same output while the run goes on, from whatever has been printed so far,
//! so what it counts is what has finished up to now and nothing about the
//! run as a whole: a test that passed is one the runner printed as passed,
//! and a crate compiled is one cargo printed as compiled. Every figure is
//! counted off a line the runner wrote, never estimated; where a runner says
//! nothing of a figure — how many test binaries `cargo test` will run — it
//! is not known here either.
//!
//! What it reads: `cargo test`'s libtest lines (`test x ... ok`, `test
//! result:`), cargo's `Compiling` and `Checking` lines, pytest's progress
//! lines (`tests/x.py ..F. [ 40%]`, and `PASSED` and the rest under `-v`)
//! and its `collected` line, and jest's `PASS` and `FAIL` lines, its
//! verbose `✓` and `✕` lines and its closing `Tests:` line. Which of those a
//! line is, is read from the line: the caller decides which commands are
//! read at all (a build or a test run, by [`crate::work`]), so a line that
//! happens to look like one of these in some other program's output is not
//! counted.
//!
//! It is fed bytes as they arrive, in pieces of any size: a line cut between
//! two pieces is read once it is whole, a carriage return ends a line as a
//! line break does (pytest and cargo redraw a line with one), colour codes
//! are read past, and a line longer than [`LONGEST_LINE`] is passed over
//! rather than held, so what is held is bounded however long the run.

use serde::{Deserialize, Serialize};

/// The longest line read. A runner's status lines are short; one longer is
/// a test's own output, which is passed over rather than held whole.
pub const LONGEST_LINE: usize = 4096;

/// What a build or test run has printed as done so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tally {
    /// Tests printed as passed.
    pub passed: u64,
    /// Tests printed as failed, an error among them.
    pub failed: u64,
    /// Tests printed as skipped or ignored.
    pub skipped: u64,
    /// How many tests the run said it would run, where it said: pytest's
    /// `collected` line, or jest's closing count.
    pub total: Option<u64>,
    /// Suites printed as finished: a `cargo test` binary at its `test
    /// result:` line, a jest file at its `PASS` or `FAIL` line.
    pub suites: u64,
    /// Crates cargo printed as compiled or checked.
    pub compiled: u64,
}

impl Tally {
    /// Whether anything has been counted: a run that printed nothing this
    /// reads has nothing to show.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Tests printed as done, whatever their outcome.
    pub fn tests(&self) -> u64 {
        self.passed
            .saturating_add(self.failed)
            .saturating_add(self.skipped)
    }
}

/// The longest command a [`Followed`] carries, in bytes: one longer is cut,
/// at a character's edge, by whoever follows it.
pub const COMMAND_BYTES: usize = 4096;

/// A build or a test run still running whose output is being followed, and
/// what it has printed as done so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Followed {
    /// The command, as the backend was asked to run it, cut to
    /// [`COMMAND_BYTES`].
    pub command: String,
    /// What its output has counted so far.
    pub tally: Tally,
}

impl Followed {
    /// Whether this is the command a call names by `what`: the command's
    /// first line, with a ` …` after it where more lines follow, read word
    /// by word, since a call's one-line summary keeps the words and not the
    /// spaces between them. A command cut to [`COMMAND_BYTES`] inside its
    /// first line names every call whose words open with the ones it kept
    /// whole.
    pub fn is(&self, what: &str) -> bool {
        let what = what.strip_suffix(" …").unwrap_or(what);
        let first = self.command.trim().lines().next().unwrap_or_default();
        let cut = self.command.len() >= COMMAND_BYTES - 4 && !self.command.contains('\n');
        let mut said = what.split_whitespace();
        let mut words = first.split_whitespace().peekable();
        while let Some(word) = words.next() {
            match (said.next(), words.peek().is_none() && cut) {
                (Some(said), false) if said == word => {}
                (Some(said), true) if said.starts_with(word) => return true,
                _ => return false,
            }
        }
        said.next().is_none() && !first.trim().is_empty()
    }
}

/// Reads a run's output as it arrives, into a [`Tally`].
#[derive(Debug, Clone, Default)]
pub struct Progress {
    tally: Tally,
    /// The line read so far, not yet ended.
    line: Vec<u8>,
    /// Whether the line being read grew past [`LONGEST_LINE`], so the rest
    /// of it is passed over up to its end.
    overlong: bool,
}

impl Progress {
    /// A reader that has read nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads `bytes`, the next piece of the output.
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while !rest.is_empty() {
            let end = rest.iter().position(|&b| b == b'\n' || b == b'\r');
            let (piece, after) = match end {
                Some(at) => (&rest[..at], Some(&rest[at + 1..])),
                None => (rest, None),
            };
            self.hold(piece);
            match after {
                Some(after) => {
                    self.end_line();
                    rest = after;
                }
                None => rest = &[],
            }
        }
    }

    /// What has been counted so far.
    pub fn tally(&self) -> Tally {
        self.tally
    }

    /// Holds `piece` of the line being read, unless the line is already past
    /// the longest read.
    fn hold(&mut self, piece: &[u8]) {
        if self.overlong {
            return;
        }
        if self.line.len().saturating_add(piece.len()) > LONGEST_LINE {
            self.line.clear();
            self.overlong = true;
            return;
        }
        self.line.extend_from_slice(piece);
    }

    /// Reads the line held, which a line break or a carriage return ended.
    fn end_line(&mut self) {
        if !self.overlong
            && let Ok(text) = std::str::from_utf8(&self.line)
        {
            count(&mut self.tally, &uncoloured(text));
        }
        self.line.clear();
        self.overlong = false;
    }
}

/// `text` without the `ESC [ … letter` sequences a runner colours its status
/// words with.
fn uncoloured(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('\x1b') {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut kept = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            kept.push(c);
            continue;
        }
        if chars.next() != Some('[') {
            continue;
        }
        for c in chars.by_ref() {
            if ('\x40'..='\x7e').contains(&c) {
                break;
            }
        }
    }
    std::borrow::Cow::Owned(kept)
}

/// Counts what `line`, one whole line without its colours, says is done.
fn count(tally: &mut Tally, line: &str) {
    let line = line.trim_end();
    if line.starts_with("test result: ") {
        tally.suites = tally.suites.saturating_add(1);
    } else if let Some(test) = line.strip_prefix("test ") {
        libtest(tally, test);
    } else if let Some(collected) = line.strip_prefix("collected ") {
        tally.total = collected_total(collected).or(tally.total);
    } else if let Some(head) = pytest_progress(line) {
        pytest(tally, head);
    } else {
        let trimmed = line.trim_start();
        if compiled(trimmed) {
            tally.compiled = tally.compiled.saturating_add(1);
        } else if jest_suite(trimmed) {
            tally.suites = tally.suites.saturating_add(1);
        } else if let Some(counts) = trimmed.strip_prefix("Tests:") {
            jest_closing(tally, counts);
        } else {
            jest_test(tally, trimmed);
        }
    }
}

/// `x ... ok`, a libtest line after its `test `.
fn libtest(tally: &mut Tally, test: &str) {
    let Some((_, outcome)) = test.rsplit_once(" ... ") else {
        return;
    };
    if outcome == "ok" {
        tally.passed = tally.passed.saturating_add(1);
    } else if outcome == "FAILED" {
        tally.failed = tally.failed.saturating_add(1);
    } else if outcome == "ignored" || outcome.starts_with("ignored, ") {
        tally.skipped = tally.skipped.saturating_add(1);
    }
}

/// The tests pytest's `collected` line says it will run: those it selected
/// where it deselected some, and otherwise those it collected.
fn collected_total(collected: &str) -> Option<u64> {
    let mut parts = collected.split(" / ");
    let first = parts.next()?;
    let (number, unit) = first.split_once(' ')?;
    if !unit.starts_with("item") {
        return None;
    }
    let selected = parts.find_map(|part| part.strip_suffix(" selected"));
    selected.unwrap_or(number).parse().ok()
}

/// What comes before the `[ 40%]` a pytest progress line ends with, where
/// `line` is one.
fn pytest_progress(line: &str) -> Option<&str> {
    let open = line.strip_suffix("%]")?;
    let at = open.rfind('[')?;
    let percent = open[at + 1..].trim_start();
    if percent.is_empty() || percent.len() > 3 || !percent.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(open[..at].trim_end())
}

/// A pytest progress line's head: `path marks`, a line of marks alone under
/// `-q`, or `path::test OUTCOME` under `-v`.
fn pytest(tally: &mut Tally, head: &str) {
    let mut words = head.split_whitespace();
    let (Some(first), second) = (words.next(), words.next()) else {
        return;
    };
    match second {
        None if is_marks(first) => marks(tally, first),
        Some(second) if first.contains("::") => outcome_word(tally, second),
        Some(second) if words.next().is_none() && is_marks(second) => marks(tally, second),
        _ => {}
    }
}

fn is_marks(word: &str) -> bool {
    word.bytes()
        .all(|b| matches!(b, b'.' | b'F' | b'E' | b's' | b'x' | b'X'))
}

/// Counts each of pytest's marks: `.` and `X` passed, `F` and `E` failed,
/// `s` and `x` skipped.
fn marks(tally: &mut Tally, marks: &str) {
    for mark in marks.bytes() {
        let counter = match mark {
            b'.' | b'X' => &mut tally.passed,
            b'F' | b'E' => &mut tally.failed,
            _ => &mut tally.skipped,
        };
        *counter = counter.saturating_add(1);
    }
}

/// Counts the outcome pytest names under `-v`.
fn outcome_word(tally: &mut Tally, word: &str) {
    let counter = match word {
        "PASSED" | "XPASS" => &mut tally.passed,
        "FAILED" | "ERROR" => &mut tally.failed,
        "SKIPPED" | "XFAIL" => &mut tally.skipped,
        _ => return,
    };
    *counter = counter.saturating_add(1);
}

/// Whether `line` is cargo's `Compiling name vX` or `Checking name vX`.
fn compiled(line: &str) -> bool {
    let mut words = line.split(' ');
    let (Some(verb), Some(_name), Some(version)) = (words.next(), words.next(), words.next())
    else {
        return false;
    };
    matches!(verb, "Compiling" | "Checking")
        && version
            .strip_prefix('v')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether `line` is jest's `PASS path` or `FAIL path`.
fn jest_suite(line: &str) -> bool {
    let Some(rest) = line
        .strip_prefix("PASS ")
        .or_else(|| line.strip_prefix("FAIL "))
    else {
        return false;
    };
    rest.split_whitespace()
        .next()
        .is_some_and(|path| path.contains('/') || path.contains('.'))
}

/// Counts jest's verbose `✓ name`, `✕ name` and `○ skipped name`.
fn jest_test(tally: &mut Tally, line: &str) {
    let counter = if line.starts_with("\u{2713} ") {
        &mut tally.passed
    } else if line.starts_with("\u{2715} ") {
        &mut tally.failed
    } else if line.starts_with("\u{25cb} ") {
        &mut tally.skipped
    } else {
        return;
    };
    *counter = counter.saturating_add(1);
}

/// Takes jest's closing `Tests: 1 failed, 2 skipped, 10 passed, 13 total`
/// as the counts, since it counts what a run without `--verbose` never
/// listed.
fn jest_closing(tally: &mut Tally, counts: &str) {
    let mut read = Tally {
        suites: tally.suites,
        compiled: tally.compiled,
        ..Tally::default()
    };
    for part in counts.split(',') {
        let Some((number, what)) = part.trim().split_once(' ') else {
            return;
        };
        let Ok(number) = number.parse::<u64>() else {
            return;
        };
        match what {
            "passed" => read.passed = number,
            "failed" => read.failed = number,
            "skipped" => read.skipped = number,
            "total" => read.total = Some(number),
            _ => {}
        }
    }
    if read.total.is_some() {
        *tally = read;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn followed(command: &str) -> Followed {
        Followed {
            command: command.to_owned(),
            tally: Tally::default(),
        }
    }

    #[test]
    fn a_followed_command_is_the_call_its_first_line_names() {
        assert!(followed("cargo test -p a").is("cargo test -p a"));
        assert!(followed("cargo  test\t-p a ").is("cargo test -p a"));
        assert!(followed("cargo test\necho done").is("cargo test …"));
        assert!(!followed("cargo test -p a").is("cargo test -p b"));
        assert!(!followed("cargo test -p a").is("cargo test"));
        assert!(!followed("cargo test").is("cargo test -p a"));
        assert!(!followed("").is(""));
    }

    #[test]
    fn a_command_cut_in_its_first_line_names_the_call_its_kept_words_open() {
        let long = format!("cargo test {}", "x".repeat(COMMAND_BYTES - 11));
        let what = format!("cargo test {}yz --more", "x".repeat(COMMAND_BYTES - 11));
        assert!(followed(&long).is(&what));
        assert!(!followed(&long).is("cargo build xx"));
    }

    fn read(output: &str) -> Tally {
        let mut progress = Progress::new();
        progress.feed(output.as_bytes());
        progress.tally()
    }

    #[test]
    fn cargo_test_counts_each_test_line_and_each_binary_at_its_result() {
        let tally = read(
            "   Compiling niobe-core v0.34.1 (/w/crates/niobe-core)\n\
             \x20   Finished `test` profile [unoptimized + debuginfo] target(s) in 4.10s\n\
             \x20    Running unittests src/lib.rs (target/debug/deps/niobe_core-1)\n\
             \n\
             running 4 tests\n\
             test a::passes ... ok\n\
             test a::fails ... FAILED\n\
             test a::waits ... ignored\n\
             test a::waits_why ... ignored, needs a terminal\n\
             \n\
             test result: FAILED. 1 passed; 1 failed; 2 ignored; 0 measured; 0 filtered out\n\
             \n\
             \x20    Running tests/fold.rs (target/debug/deps/fold-2)\n\
             \n\
             running 2 tests\n\
             test folds ... ok\n",
        );
        assert_eq!(
            tally,
            Tally {
                passed: 2,
                failed: 1,
                skipped: 2,
                total: None,
                suites: 1,
                compiled: 1,
            }
        );
    }

    #[test]
    fn a_doc_test_and_a_should_panic_test_are_counted_as_tests() {
        let tally = read(
            "test src/lib.rs - Tally (line 12) ... ok\n\
             test panics - should panic ... ok\n\
             test src/lib.rs - Progress (line 40) - compile fail ... FAILED\n",
        );
        assert_eq!((tally.passed, tally.failed), (2, 1));
    }

    #[test]
    fn cargo_counts_each_crate_compiled_or_checked() {
        let tally = read(
            "   Compiling serde v1.0.228\n\
             \x20   Checking niobe-core v0.34.1 (/w/crates/niobe-core)\n\
             \x20 Downloaded rustix v1.1.2\n\
             \x20   Finished `dev` profile in 9.2s\n",
        );
        assert_eq!(tally.compiled, 2);
        assert_eq!(tally.tests(), 0);
    }

    #[test]
    fn pytest_counts_each_mark_of_its_progress_lines_against_what_it_collected() {
        let tally = read(
            "============================= test session starts ==============================\n\
             platform linux -- Python 3.12.3, pytest-8.3.3\n\
             collected 9 items\n\
             \n\
             tests/test_cart.py ..F.                                                   [ 44%]\n\
             tests/test_tax.py sxXE.                                                   [100%]\n",
        );
        assert_eq!(
            tally,
            Tally {
                passed: 5,
                failed: 2,
                skipped: 2,
                total: Some(9),
                suites: 0,
                compiled: 0,
            }
        );
    }

    #[test]
    fn pytest_counts_what_it_selected_where_it_deselected_some() {
        let tally = read("collected 12 items / 4 deselected / 8 selected\n");
        assert_eq!(tally.total, Some(8));
    }

    #[test]
    fn pytest_verbose_counts_each_outcome_word() {
        let tally = read(
            "tests/test_cart.py::test_adds PASSED                                      [ 25%]\n\
             tests/test_cart.py::test_drops FAILED                                     [ 50%]\n\
             tests/test_cart.py::test_waits SKIPPED (no network)                       [ 75%]\n\
             tests/test_cart.py::test_breaks ERROR                                     [100%]\n",
        );
        assert_eq!((tally.passed, tally.failed, tally.skipped), (1, 2, 1));
    }

    #[test]
    fn pytest_quiet_counts_a_line_of_marks_alone() {
        let tally = read(
            "..F..s                                                                   [ 60%]\n",
        );
        assert_eq!((tally.passed, tally.failed, tally.skipped), (4, 1, 1));
    }

    #[test]
    fn jest_counts_each_file_as_a_suite_and_takes_its_closing_counts() {
        let tally = read(
            "PASS src/cart.test.js\n\
             \x20 cart\n\
             \x20   \u{2713} adds an item (3 ms)\n\
             \x20   \u{2715} drops an item (2 ms)\n\
             \x20   \u{25cb} skipped waits\n\
             FAIL src/tax.test.js (5.2 s)\n",
        );
        assert_eq!(
            tally,
            Tally {
                passed: 1,
                failed: 1,
                skipped: 1,
                total: None,
                suites: 2,
                compiled: 0,
            }
        );
        let closed = read(
            "PASS src/cart.test.js\n\
             Test Suites: 1 failed, 4 passed, 5 total\n\
             Tests:       1 failed, 2 skipped, 10 passed, 13 total\n",
        );
        assert_eq!(
            (closed.passed, closed.failed, closed.skipped, closed.total),
            (10, 1, 2, Some(13))
        );
    }

    #[test]
    fn a_line_cut_between_two_pieces_is_read_once_it_is_whole() {
        let mut progress = Progress::new();
        for piece in [
            "test a ... o",
            "k\ntest b",
            " ... FAI",
            "LED\n",
            "test c ... ok",
        ] {
            progress.feed(piece.as_bytes());
        }
        assert_eq!((progress.tally().passed, progress.tally().failed), (1, 1));
    }

    #[test]
    fn colour_codes_and_carriage_returns_are_read_past() {
        let tally = read(
            "test a ... \x1b[32mok\x1b[0m\n\
             \x1b[1m\x1b[32m   Compiling\x1b[0m serde v1.0.228\r\
             \x1b[1m\x1b[32m   Compiling\x1b[0m libc v0.2.170\r\n",
        );
        assert_eq!((tally.passed, tally.compiled), (1, 2));
    }

    #[test]
    fn a_line_past_the_longest_read_is_passed_over_and_the_next_is_read() {
        let mut progress = Progress::new();
        progress.feed(format!("test long ... {}", "x".repeat(LONGEST_LINE)).as_bytes());
        progress.feed(b" ok\ntest short ... ok\n");
        assert_eq!(progress.tally().passed, 1);
    }

    #[test]
    fn a_line_that_is_not_utf_8_is_passed_over() {
        let mut progress = Progress::new();
        progress.feed(b"test \xff ... ok\ntest b ... ok\n");
        assert_eq!(progress.tally().passed, 1);
    }

    #[test]
    fn what_merely_mentions_a_status_word_is_not_counted() {
        let tally = read(
            "thread 'a' panicked at src/lib.rs:3:5: test x ... ok\n\
             PASSED is a word\n\
             the PASS rate fell\n\
             running tests now\n\
             . [ 40%] trailing\n",
        );
        assert!(tally.is_empty(), "{tally:?}");
    }
}
