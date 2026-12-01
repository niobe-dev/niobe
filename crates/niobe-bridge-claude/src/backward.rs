// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The lines of a regular file read from its end, for a record the CLI
//! appends last and a reader wants without the history before it.
//!
//! What the CLI restores when it resumes a session is in the last record of
//! its kind, nearly always among the file's last few lines, while the file
//! itself can be hundreds of megabytes of the conversation before it. Read
//! from the end, the record costs a few kilobytes whatever came before; read
//! from the start, the whole history has to be held to reach it.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// How much of the file is read at a time.
const CHUNK: usize = 64 * 1024;

/// How a search from the end of a file came out.
#[derive(Debug, PartialEq)]
pub(crate) enum Found<T> {
    /// A line gave this, and no line after it did.
    Line(T),
    /// The whole file was read and no line gave anything.
    Nothing,
    /// No line in the last `reach` bytes gave anything, and the file goes on
    /// before them.
    Beyond,
}

/// The first answer `take` gives, offered the lines of the regular file at
/// `path` from its last to its first, each as text with anything in it that
/// is not UTF-8 read as U+FFFD and a `\r` before its line break left off.
///
/// No more than the last `reach` bytes are read, and of a line longer than
/// `longest` bytes only its first `longest` are offered, so neither a file of
/// any size nor a line of any length is held; a line cut that way reads as
/// one cut off mid-record. A file that is not a regular one is refused
/// without waiting on it, as a FIFO would be waited on. What the file gains
/// after it is opened is not read.
pub(crate) fn find<T>(
    path: &Path,
    reach: u64,
    longest: usize,
    mut take: impl FnMut(&str) -> Option<T>,
) -> std::io::Result<Found<T>> {
    let mut file = crate::spilled::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let end = metadata.len();
    let floor = end.saturating_sub(reach);
    let mut unread = end;
    // Where in the file the line being looked for ends, before its break.
    let mut line_end = end;
    let mut chunk = vec![0; CHUNK];
    while unread > floor {
        let size =
            usize::try_from(unread.saturating_sub(floor)).map_or(CHUNK, |left| left.min(CHUNK));
        unread = unread.saturating_sub(size as u64);
        let read = &mut chunk[..size];
        read_at(&mut file, unread, read)?;
        let mut upto = size;
        while let Some(at) = read[..upto].iter().rposition(|byte| *byte == b'\n') {
            let start = unread.saturating_add(at as u64 + 1);
            let line = line(&mut file, read, unread, start..line_end, longest)?;
            if let Some(found) = take(&text(&line)) {
                return Ok(Found::Line(found));
            }
            line_end = start.saturating_sub(1);
            upto = at;
        }
    }
    if floor > 0 {
        return Ok(Found::Beyond);
    }
    let first = line(&mut file, &chunk[..0], 0, 0..line_end, longest)?;
    match take(&text(&first)) {
        Some(found) => Ok(Found::Line(found)),
        None => Ok(Found::Nothing),
    }
}

/// Fills `into` from `file` at `offset`, failing where the file has become
/// shorter than that since it was measured.
fn read_at(file: &mut File, offset: u64, into: &mut [u8]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(into)
}

/// The first `longest` bytes of the file's `span`: out of `read`, the bytes
/// the file holds from `offset`, where they hold them all, and otherwise read
/// from the file again. A line read that way is read once from its start
/// rather than gathered a chunk at a time from its end, which for a line of a
/// gibibyte would copy what is kept of it once for every chunk.
fn line<'a>(
    file: &mut File,
    read: &'a [u8],
    offset: u64,
    span: std::ops::Range<u64>,
    longest: usize,
) -> std::io::Result<std::borrow::Cow<'a, [u8]>> {
    let length = usize::try_from(span.end.saturating_sub(span.start))
        .map_or(longest, |length| length.min(longest));
    let held = span
        .start
        .checked_sub(offset)
        .and_then(|from| usize::try_from(from).ok())
        .and_then(|from| read.get(from..from.checked_add(length)?));
    match held {
        Some(bytes) => Ok(std::borrow::Cow::Borrowed(bytes)),
        None => {
            let mut bytes = vec![0; length];
            read_at(file, span.start, &mut bytes)?;
            Ok(std::borrow::Cow::Owned(bytes))
        }
    }
}

/// A line's bytes as text, without the `\r` a CRLF break leaves on it.
fn text(line: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line))
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        reason = "test helpers: a failed expectation is the test failing"
    )]

    use super::*;

    fn saved(text: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, text).expect("the temporary directory is writable");
        (dir, path)
    }

    /// Every line offered, last first, until the search ends.
    fn offered(path: &Path, reach: u64, longest: usize) -> (Vec<String>, Found<()>) {
        let mut lines = Vec::new();
        let found = find(path, reach, longest, |line| {
            lines.push(line.to_owned());
            None::<()>
        })
        .expect("the file reads");
        (lines, found)
    }

    #[test]
    fn lines_are_offered_from_the_last_to_the_first_and_the_first_answer_ends_it() {
        let (_dir, path) = saved(b"one\r\ntwo\nthree\nfour\n");

        let (lines, found) = offered(&path, u64::MAX, 100);
        assert_eq!(lines, ["", "four", "three", "two", "one"]);
        assert_eq!(found, Found::Nothing);

        let found = find(&path, u64::MAX, 100, |line| {
            line.starts_with('t').then_some(line.to_owned())
        });
        assert_eq!(
            found.expect("the file reads"),
            Found::Line("three".to_owned())
        );
    }

    #[test]
    fn a_line_across_many_chunks_is_offered_whole() {
        let long = "x".repeat(CHUNK * 3 + 17);
        let (_dir, path) = saved(format!("first\n{long}\nlast").as_bytes());

        let (lines, _) = offered(&path, u64::MAX, usize::MAX);

        assert_eq!(lines, ["last", long.as_str(), "first"]);
    }

    #[test]
    fn a_line_past_the_longest_is_offered_as_its_start() {
        let long = format!("start{}", "y".repeat(CHUNK * 2));
        let (_dir, path) = saved(format!("{long}\nend\n").as_bytes());

        let (lines, _) = offered(&path, u64::MAX, 5);

        assert_eq!(lines, ["", "end", "start"]);
    }

    #[test]
    fn a_search_that_runs_out_of_reach_says_the_file_goes_on() {
        let (_dir, path) = saved(b"wanted\nzz\nend\n");

        let (lines, found) = offered(&path, 6, 100);

        assert_eq!(lines, ["", "end"]);
        assert_eq!(found, Found::Beyond);
        let found = find(&path, 6, 100, |line| (line == "wanted").then_some(()));
        assert_eq!(found.expect("the file reads"), Found::Beyond);
    }

    #[test]
    fn bytes_that_are_not_utf_8_read_as_replacement_characters() {
        let (_dir, path) = saved(b"caf\xc3\nok");

        let (lines, _) = offered(&path, u64::MAX, 100);

        assert_eq!(lines, ["ok", "caf\u{fffd}"]);
    }

    #[test]
    fn an_empty_file_offers_one_empty_line() {
        let (_dir, path) = saved(b"");

        let (lines, found) = offered(&path, u64::MAX, 100);

        assert_eq!(lines, [""]);
        assert_eq!(found, Found::Nothing);
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_refused_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let path = dir.path().join("stuck.jsonl");
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "the FIFO is made");

        let error = find(&path, u64::MAX, 100, |_| Some(())).expect_err("a FIFO is refused");

        assert_eq!(error.to_string(), "not a regular file");
    }
}
