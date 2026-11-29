// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Every grammar reads a line in time linear in its length: a line four
//! times as long takes about four times as long, not sixteen.
//!
//! The Editor highlights the rows on screen at every frame it lays them out,
//! and a line runs to the [`MAX_LINE_BYTES`] the highlighter reads, so a
//! grammar that went back over what it read for each piece would cost a
//! frame on one line of a file anyone can commit. Each line here is one
//! piece a grammar opens, closes or escapes something with, repeated: the
//! shape that drives a reader back over itself.
//!
//! Each line and the one four times as long are read in turn, seven times,
//! and the fastest of each compared, as `niobe-core`'s `tests/linear.rs`
//! does. Timed only in an optimised build,
//! `cargo test --release -p niobe-tui --test lexer_linear`, which the gate
//! runs; the debug suite reports it ignored.

use std::time::{Duration, Instant};

use niobe_tui::syntax::{Highlighter, Language, MAX_LINE_BYTES};

/// How many times each line is read. The fastest of them is compared.
const READINGS: usize = 7;

/// How long one reading of the shorter line takes at the least: it reads
/// the line as many times as that takes, since a reading of a few
/// microseconds is as much the clock and the scheduler as the grammar.
const LEAST: Duration = Duration::from_micros(100);

/// The ratio the longer line's time may reach over the shorter's: linear is
/// 4 and quadratic 16, and noise on a loaded machine lands above 4.
const RATIO: f64 = 8.0;

/// The pieces repeated: what each grammar's strings, comments, raw strings,
/// tags, heredocs, interpolations and escapes open with or are made of, and
/// Markdown's spans, which a reader that searched ahead from every mark
/// would read in quadratic time.
const PIECES: &[&str] = &[
    "\"", "'", "`", "\\", "\"\\", "/*", "*/", "//", "#", "--", "<!--", "<", "</a", "<a b=\"",
    "r#\"", "r##", "\"\"\"", "'''", "${", "$(", "{", "(*", "{-", "--[[", "#|", "<<EOF ", "0x",
    "1.", "a", "é", "日", " ", "\t", "<?", "{%", "@@ ", "+", "\\\\", "'\\'", "*a", "a*", "_a",
    "**a", "[", "[a](", "[a][", "![", "`a", "``a`", "<ab:", "https://", "\\`", "> ", "```",
];

fn read(language: Language, line: &str, passes: u32) -> Duration {
    let started = Instant::now();
    for _ in 0..passes {
        std::hint::black_box(Highlighter::new(language).line(std::hint::black_box(line)));
    }
    started.elapsed()
}

/// `piece` repeated to about `bytes` bytes.
fn repeated(piece: &str, bytes: usize) -> String {
    piece.repeat(bytes / piece.len().max(1))
}

#[test]
#[cfg_attr(debug_assertions, ignore = "time is measured in an optimised build")]
fn every_grammar_reads_a_line_four_times_as_long_in_about_four_times_the_time() {
    let long_bytes = MAX_LINE_BYTES - 64;
    for language in Language::ALL {
        for piece in PIECES {
            let short = repeated(piece, long_bytes / 4);
            let long = repeated(piece, long_bytes);
            let once = read(language, &short, 1).max(Duration::from_nanos(100));
            let passes = u32::try_from(LEAST.as_nanos() / once.as_nanos())
                .unwrap_or(u32::MAX)
                .clamp(1, 10_000);
            let (fast, slow) = (0..READINGS).fold((Duration::MAX, Duration::MAX), |(f, s), _| {
                (
                    f.min(read(language, &short, passes)),
                    s.min(read(language, &long, passes)),
                )
            });
            let ratio = slow.as_secs_f64() / fast.as_secs_f64().max(f64::EPSILON);
            assert!(
                ratio < RATIO,
                "{language:?} reading {piece:?} repeated: {fast:?} for {} bytes, {slow:?} for {} \
                 bytes, {ratio:.1}× for four times the line",
                short.len(),
                long.len()
            );
        }
    }
}
