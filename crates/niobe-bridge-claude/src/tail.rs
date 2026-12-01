// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The end of the transcript the CLI keeps appending a session to, which is
//! read where the stream leaves out something the transcript records: a goal
//! found met, and what the CLI started a turn of its own to tell the agent.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// How much of the transcript's end is read. What the CLI writes after the
/// record looked for and before the stream says what follows from it is a
/// line or two of its own bookkeeping; the rest of this is room for a long
/// record.
pub(crate) const TAIL: u64 = 1024 * 1024;

/// What reads the end of a transcript: [`read`] for a live session, a
/// stand-in in tests.
pub(crate) type ReadTail = fn(&Path) -> Option<String>;

/// The last [`TAIL`] bytes of the regular file at `path`, from the first
/// whole line in them, as text. `None` where the file cannot be read or is
/// not a regular file, so a FIFO is refused rather than waited on.
pub(crate) fn read(path: &Path) -> Option<String> {
    let mut file = crate::spilled::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let from = metadata.len().saturating_sub(TAIL);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL).read_to_end(&mut bytes).ok()?;
    let whole = match from {
        0 => &bytes[..],
        _ => {
            let first = bytes.iter().position(|byte| *byte == b'\n')?;
            &bytes[first + 1..]
        }
    };
    Some(String::from_utf8_lossy(whole).into_owned())
}
