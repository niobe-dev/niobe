// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A literal search of text and its replacement, by one rule wherever it is
//! made: the binary's search of the repository, what the shell lists of it
//! and previews replaced, and the replacement the binary writes — so what is
//! written is what was shown.
//!
//! The query is literal, never a pattern. Its case is ignored unless it holds
//! a capital, as an editor's search does, and ignored for ASCII letters
//! only: folding another letter can change its length, and an occurrence is
//! a range of the line's own bytes. A query never spans a line.

use std::ops::Range;

/// Whether `query` is matched with case ignored: it holds no capital.
pub fn ignores_case(query: &str) -> bool {
    !query.chars().any(char::is_uppercase)
}

/// Where `query` occurs in `line`, left to right and apart, by its bytes.
/// An empty query, or one that holds a line break, occurs nowhere.
pub fn occurrences(line: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() || query.contains(['\n', '\r']) {
        return Vec::new();
    }
    let ranges = |haystack: &str, needle: &str| -> Vec<Range<usize>> {
        haystack
            .match_indices(needle)
            .map(|(at, found)| at..at + found.len())
            .collect()
    };
    match ignores_case(query) {
        true => ranges(&line.to_ascii_lowercase(), &query.to_ascii_lowercase()),
        false => ranges(line, query),
    }
}

/// `line` with each occurrence of `query` made `with`, and how many there
/// were.
pub fn replaced_line(line: &str, query: &str, with: &str) -> (String, usize) {
    let found = occurrences(line, query);
    let mut out = String::with_capacity(line.len());
    let mut from = 0;
    for range in &found {
        out.push_str(line.get(from..range.start).unwrap_or_default());
        out.push_str(with);
        from = range.end;
    }
    out.push_str(line.get(from..).unwrap_or_default());
    (out, found.len())
}

/// `text` with each occurrence of `query` on each of its lines made `with`,
/// its line breaks kept as they were, and how many there were.
pub fn replaced(text: &str, query: &str, with: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut count = 0usize;
    for piece in text.split_inclusive('\n') {
        let body = piece.trim_end_matches(['\n', '\r']);
        let (line, here) = replaced_line(body, query, with);
        out.push_str(&line);
        out.push_str(piece.get(body.len()..).unwrap_or_default());
        count = count.saturating_add(here);
    }
    (out, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_without_a_capital_ignores_case_and_one_with_one_does_not() {
        assert_eq!(occurrences("Beta beta BETA", "beta"), [0..4, 5..9, 10..14]);
        assert_eq!(occurrences("Beta beta BETA", "Beta"), vec![(0..4)]);
        assert_eq!(
            occurrences("aaaa", "aa"),
            [0..2, 2..4],
            "apart, not overlapping"
        );
        assert_eq!(occurrences("x", ""), []);
        assert_eq!(occurrences("a\nb", "a\nb"), [], "never across a line");
    }

    #[test]
    fn case_is_ignored_for_ascii_letters_only_so_a_range_is_the_lines_own_bytes() {
        assert_eq!(occurrences("Été été", "été"), vec![(6..11)]);
        assert_eq!(occurrences("ΑΒ αβ", "αβ"), vec![(5..9)]);
    }

    #[test]
    fn a_replacement_keeps_every_line_break_and_counts_what_it_replaced() {
        let (text, count) = replaced("Beta\r\nbeta beta\nno\nbeta", "beta", "gamma");
        assert_eq!(text, "gamma\r\ngamma gamma\nno\ngamma");
        assert_eq!(count, 4);
        assert_eq!(replaced("none\n", "beta", "x"), ("none\n".to_owned(), 0));
        assert_eq!(replaced_line("a.b.c", ".", ".."), ("a..b..c".to_owned(), 2));
    }
}
