// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What changed in a file of the working tree, laid out for its dialog as
//! `git diff` lays it out — a `@@` header for each hunk, then its lines,
//! each opening with the sign git gives it — and each part in the tone it is
//! drawn in.

use niobe_core::diff::{Hunk, Line};

use crate::app::ChangeRead;
use crate::detail::Tone;

/// A line of the dialog, in pieces of the tones they are drawn in.
type Toned = Vec<(String, Tone)>;

/// The lines of the dialog for a change read as `read` says, or saying why
/// it could not be.
pub(crate) fn lines(read: &Result<ChangeRead, String>) -> Vec<Toned> {
    let (hunks, cut) = match read {
        Ok(ChangeRead::Lines { hunks, cut }) => (hunks, *cut),
        Ok(ChangeRead::Binary) => {
            return vec![said("a binary file: the repository shows no lines of it")];
        }
        Err(why) => {
            return vec![vec![(
                format!("git could not read this change: {why}"),
                Tone::Failed,
            )]];
        }
    };
    let mut lines: Vec<Toned> = Vec::new();
    for hunk in hunks {
        lines.push(vec![(header(hunk), Tone::Hint)]);
        lines.extend(hunk.lines().iter().map(line));
    }
    if hunks.is_empty() {
        lines.push(said("no line differs from the last commit"));
    }
    if let Some(kept) = cut {
        lines.push(crate::commit::left_out(kept));
    }
    lines
}

/// A line of the dialog that says something about the change rather than
/// show it.
fn said(what: &str) -> Toned {
    vec![(what.to_owned(), Tone::Dim)]
}

/// The hunk's header as git writes it: `@@ -3,4 +3,5 @@`, a side's length
/// left out where it is one line.
fn header(hunk: &Hunk) -> String {
    let (old, new) = hunk
        .lines()
        .iter()
        .fold((0u64, 0u64), |(old, new), line| match line {
            Line::Context(_) => (old.saturating_add(1), new.saturating_add(1)),
            Line::Removed(_) => (old.saturating_add(1), new),
            Line::Added(_) => (old, new.saturating_add(1)),
        });
    let side = |start: u64, len: u64| match len {
        1 => start.to_string(),
        _ => format!("{start},{len}"),
    };
    format!(
        "@@ -{} +{} @@",
        side(hunk.old_start(), old),
        side(hunk.new_start(), new)
    )
}

/// One line of a hunk, opening with the sign git gives it.
fn line(line: &Line) -> Toned {
    let (sign, tone) = match line {
        Line::Context(_) => (' ', Tone::Plain),
        Line::Removed(_) => ('-', Tone::Removed),
        Line::Added(_) => ('+', Tone::Added),
    };
    vec![(format!("{sign}{}", line.text()), tone)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Toned]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.iter().map(|(said, _)| said.as_str()).collect())
            .collect()
    }

    #[test]
    fn each_hunk_reads_as_git_prints_it_with_its_lines_in_a_diffs_tones() {
        let hunk = Hunk::checked(
            7,
            2,
            7,
            2,
            vec![
                Line::Removed("old".to_owned()),
                Line::Added("new".to_owned()),
                Line::Context("kept".to_owned()),
            ],
        )
        .expect("the lines agree with the header");
        let lines = lines(&Ok(ChangeRead::Lines {
            hunks: vec![hunk],
            cut: None,
        }));
        assert_eq!(text(&lines), ["@@ -7,2 +7,2 @@", "-old", "+new", " kept"]);
        let tones: Vec<Tone> = lines.iter().map(|line| line[0].1).collect();
        assert_eq!(tones, [Tone::Hint, Tone::Removed, Tone::Added, Tone::Plain]);
    }

    #[test]
    fn a_side_one_line_long_is_written_without_its_length_as_git_writes_it() {
        let hunk = Hunk::checked(4, 1, 4, 1, vec![Line::Context("x".to_owned())])
            .expect("the line agrees with the header");
        assert_eq!(header(&hunk), "@@ -4 +4 @@");
    }

    #[test]
    fn a_new_file_reads_as_every_line_added_from_nothing() {
        let hunk = Hunk::created("a\nb\n").expect("the file holds lines");
        let lines = lines(&Ok(ChangeRead::Lines {
            hunks: vec![hunk],
            cut: None,
        }));
        assert_eq!(text(&lines), ["@@ -0,0 +1,2 @@", "+a", "+b"]);
    }

    #[test]
    fn a_binary_file_a_change_of_no_lines_a_cut_read_and_a_failure_each_say_so() {
        assert_eq!(
            text(&lines(&Ok(ChangeRead::Binary))),
            ["a binary file: the repository shows no lines of it"]
        );
        assert_eq!(
            text(&lines(&Ok(ChangeRead::Lines {
                hunks: Vec::new(),
                cut: None
            }))),
            ["no line differs from the last commit"]
        );
        let cut = lines(&Ok(ChangeRead::Lines {
            hunks: vec![Hunk::created("a").expect("one line")],
            cut: Some(4 * 1024 * 1024),
        }));
        assert_eq!(
            text(&cut).last().map(String::as_str),
            Some("… the rest is left out: past 4 MiB of it")
        );
        let failed = lines(&Err("not a path in the repository".to_owned()));
        assert_eq!(
            failed,
            [vec![(
                "git could not read this change: not a path in the repository".to_owned(),
                Tone::Failed
            )]]
        );
    }
}
