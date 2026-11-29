// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Reading a config file that arrived with a clone, or any other file a
//! repository holds.
//!
//! A repository's `.niobe/config.toml` is whatever the repository committed,
//! and git commits a symlink as readily as a file: one to `/dev/zero` reads
//! forever and fills memory, and one to a FIFO blocks the open until something
//! writes to it. So the file is opened without waiting, is read only if the
//! handle is a regular file, and is read no further than a config could run.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// The most a config file may hold, in bytes.
///
/// A hand-written config is a few kilobytes; a mebibyte is room for any the
/// operator could have written, and small enough that reading one is instant.
pub const LIMIT: u64 = 1024 * 1024;

/// The text of the file at `path`, as [`std::fs::read_to_string`] would give
/// it, but only where `path` is a regular file no larger than [`LIMIT`].
///
/// A file that is not there is an error of kind
/// [`io::ErrorKind::NotFound`], as it is for the standard library, so a caller
/// can still tell no file from a file it cannot read. Anything else — a
/// device, a FIFO, a directory, a file past the limit — is an error that says
/// which, returned without waiting on the file or reading past the limit.
pub fn text(path: &Path) -> io::Result<String> {
    let bytes = bounded(path, ", which no config is")?;
    String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// The bytes of the file at `path`, on the terms [`text`] reads it: only
/// where it is a regular file no larger than [`LIMIT`], and without waiting
/// on it. For a file the repository holds that need not be text.
pub fn bytes(path: &Path) -> io::Result<Vec<u8>> {
    bounded(path, "")
}

/// What [`up_to`] found in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    /// Everything it holds.
    Bytes(Vec<u8>),
    /// It holds more than the limit.
    Larger {
        /// As many bytes as it said it holds; or, where it grew past the
        /// limit while it was read, as many as were read before the limit
        /// was passed.
        bytes: u64,
        /// Whether `bytes` is what was read of a file that grew, which it
        /// holds at least, rather than the size it said.
        at_least: bool,
    },
}

/// Which file a handle or a path is: its device and inode, so that a file
/// opened can be checked to be the one a path was found to lead to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Identity {
    device: u64,
    inode: u64,
}

impl Identity {
    /// Which file `metadata` is of.
    ///
    /// On a system that does not say — Windows, where the standard library
    /// keeps a file's index behind an unstable interface — every file is
    /// the same one, so a comparison there tells none apart.
    #[cfg(unix)]
    pub fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }

    /// Which file `metadata` is of: nothing here says, so every file is the
    /// same one.
    #[cfg(not(unix))]
    pub fn of(_: &std::fs::Metadata) -> Self {
        Self {
            device: 0,
            inode: 0,
        }
    }
}

/// The bytes of the file at `path`, on the terms [`text`] reads a file —
/// only a regular file, without waiting on it — where it holds no more than
/// `limit` bytes, and otherwise how large it is, read no further than one
/// byte past the limit.
///
/// For a file the operator opens to read, where one too large is not an error
/// to report but a size to show.
pub fn up_to(path: &Path, limit: u64) -> io::Result<Held> {
    let file = open(path)?;
    let metadata = file.metadata()?;
    read_up_to(file, &metadata, limit)
}

/// [`up_to`], but only where the file opened is `expected`: the one a caller
/// found `path` to lead to, links followed, before it opened it.
///
/// A caller that checks where a path leads and then opens it leaves a moment
/// between the two in which a link along the path can be changed to lead
/// elsewhere; the file opened is refused, as `it changed while it was read`,
/// where it is not the one the check found. Where the system does not say
/// which file is which ([`Identity::of`]), nothing is refused.
pub fn up_to_same(path: &Path, limit: u64, expected: Identity) -> io::Result<Held> {
    let file = open(path)?;
    let metadata = file.metadata()?;
    if Identity::of(&metadata) != expected {
        return Err(io::Error::other("it changed while it was read"));
    }
    read_up_to(file, &metadata, limit)
}

/// What `file`, opened and found to be `metadata`, holds up to `limit`.
pub(crate) fn read_up_to(file: File, metadata: &std::fs::Metadata, limit: u64) -> io::Result<Held> {
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if metadata.len() > limit {
        return Ok(Held::Larger {
            bytes: metadata.len(),
            at_least: false,
        });
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok(held(bytes, metadata.len(), limit))
}

/// What `bytes`, read no further than one past `limit` from a file that
/// said it held `said`, are: all of it, or a file that grew past the limit
/// between its size being read and its bytes, which holds at least what was
/// read.
fn held(bytes: Vec<u8>, said: u64, limit: u64) -> Held {
    let read = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    match read > limit {
        true => Held::Larger {
            bytes: read.max(said),
            at_least: true,
        },
        false => Held::Bytes(bytes),
    }
}

/// The SHA-256 of the file at `path`, in lowercase hex, read a block at a
/// time on the terms [`text`] reads a file — only a regular file, without
/// waiting on it — and only where it holds no more than `limit` bytes.
///
/// For a file a trusted config names that need not be text or small, such as
/// one under a directory of plugins: what is agreed to is what it holds, and
/// it is never held whole.
pub fn digest(path: &Path, limit: u64) -> io::Result<String> {
    use sha2::{Digest as _, Sha256};

    let file = open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut hasher = Sha256::new();
    let mut reader = file.take(limit.saturating_add(1));
    let mut block = [0u8; 64 * 1024];
    let mut read = 0u64;
    loop {
        let n = reader.read(&mut block)?;
        if n == 0 {
            break;
        }
        read = read.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        hasher.update(block.get(..n).unwrap_or_default());
    }
    if read > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("larger than {limit} bytes"),
        ));
    }
    Ok(hex_of(&hasher.finalize()))
}

/// The SHA-256 of `bytes`, in lowercase hex, as [`digest`] gives a file's.
pub fn digest_of(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    hex_of(&Sha256::digest(bytes))
}

/// `digest` in lowercase hex.
fn hex_of(digest: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// The file's bytes, or an error that says why not; `too_large` ends the
/// message for a file past [`LIMIT`].
fn bounded(path: &Path, too_large: &str) -> io::Result<Vec<u8>> {
    let file = open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(LIMIT.saturating_add(1)).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("larger than {} MiB{too_large}", LIMIT / (1024 * 1024)),
        ));
    }
    Ok(bytes)
}

/// Opens `path` for reading without waiting for a writer, which opening a FIFO
/// otherwise does. On a regular file the flag changes nothing.
#[cfg(unix)]
fn open(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // The flag's bits are a small positive number, so they fit an `i32`; were
    // they not to, opening without it would still refuse a FIFO afterwards,
    // only after waiting for a writer.
    let nonblock = i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).unwrap_or(0);
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nonblock)
        .open(path)
}

#[cfg(not(unix))]
fn open(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// How long a refusal may take: long enough for a loaded machine, far
    /// shorter than reading `/dev/zero` into memory or waiting on a FIFO.
    const FAST: Duration = Duration::from_secs(2);

    /// The refusal of `path`, read on a thread of its own so that a read
    /// that waits fails the test at the deadline rather than holding it up.
    fn refused(path: &Path) -> io::Error {
        let (sender, received) = std::sync::mpsc::channel();
        let path = path.to_path_buf();
        std::thread::spawn(move || sender.send(text(&path)));
        received
            .recv_timeout(FAST)
            .expect("the read returns without waiting on the file")
            .expect_err("the file is refused")
    }

    #[test]
    fn a_files_digest_is_the_sha256_of_what_it_holds_up_to_the_limit() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("plugin.js");
        std::fs::write(&path, "abc").expect("the file is written");

        // The SHA-256 of `abc`, from FIPS 180-2's own example.
        assert_eq!(
            digest(&path, 3).expect("it reads"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            digest(&path, 2).expect_err("past the limit").to_string(),
            "larger than 2 bytes"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_has_no_digest_and_is_not_waited_on() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("plugin.js");
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "the FIFO is made");
        let (sender, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || sender.send(digest(&path, LIMIT)));

        let refused = received
            .recv_timeout(FAST)
            .expect("the read returns without waiting on the file")
            .expect_err("the file is refused");

        assert_eq!(refused.to_string(), "not a regular file");
    }

    #[test]
    fn a_regular_file_reads_as_its_text() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "default_profile = \"a\"\n").expect("the file is written");

        assert_eq!(text(&path).expect("it reads"), "default_profile = \"a\"\n");
    }

    #[test]
    fn a_missing_file_is_not_found_as_it_is_for_the_standard_library() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        let error = text(&dir.path().join("config.toml")).expect_err("there is no file");

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_dev_zero_is_refused_without_reading_it() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("config.toml");
        std::os::unix::fs::symlink("/dev/zero", &path).expect("the link is made");

        assert_eq!(refused(&path).to_string(), "not a regular file");
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_refused_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("config.toml");
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "the FIFO is made");

        assert_eq!(refused(&path).to_string(), "not a regular file");
    }

    #[test]
    fn a_file_past_the_limit_is_refused_without_reading_it_all() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, vec![b'#'; 10 * 1024 * 1024]).expect("the file is written");

        assert_eq!(
            refused(&path).to_string(),
            "larger than 1 MiB, which no config is"
        );
    }

    #[test]
    fn a_file_exactly_at_the_limit_still_reads() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("config.toml");
        let limit = usize::try_from(LIMIT).expect("a mebibyte fits a usize");
        std::fs::write(&path, vec![b'#'; limit]).expect("the file is written");

        assert_eq!(text(&path).expect("it reads").len(), limit);
    }

    #[test]
    fn a_file_read_up_to_a_limit_is_its_bytes_or_its_size_past_the_limit() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("big.rs");
        std::fs::write(&path, vec![b'x'; 100]).expect("the file is written");

        assert_eq!(
            up_to(&path, 100).expect("it reads"),
            Held::Bytes(vec![b'x'; 100])
        );
        assert_eq!(
            up_to(&path, 99).expect("it is sized"),
            Held::Larger {
                bytes: 100,
                at_least: false
            }
        );
    }

    #[test]
    fn a_file_that_grew_past_the_limit_while_it_was_read_is_sized_as_at_least_what_was_read() {
        assert_eq!(
            held(vec![b'x'; 11], 8, 10),
            Held::Larger {
                bytes: 11,
                at_least: true
            }
        );
        assert_eq!(held(vec![b'x'; 10], 8, 10), Held::Bytes(vec![b'x'; 10]));
    }

    #[test]
    fn a_file_read_as_the_one_a_path_led_to_is_refused_where_it_is_another() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let (path, other) = (dir.path().join("a.rs"), dir.path().join("b.rs"));
        std::fs::write(&path, "a").expect("the file is written");
        std::fs::write(&other, "b").expect("the file is written");
        let identity = |path: &Path| Identity::of(&std::fs::metadata(path).expect("it is there"));

        assert_eq!(
            up_to_same(&path, 10, identity(&path)).expect("the same file"),
            Held::Bytes(b"a".to_vec())
        );
        #[cfg(unix)]
        assert_eq!(
            up_to_same(&path, 10, identity(&other))
                .expect_err("another file")
                .to_string(),
            "it changed while it was read"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_read_up_to_a_limit_is_refused_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("pipe.rs");
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "the FIFO is made");
        let (sender, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || sender.send(up_to(&path, LIMIT)));

        let refused = received
            .recv_timeout(FAST)
            .expect("the read returns without waiting on the file")
            .expect_err("the file is refused");

        assert_eq!(refused.to_string(), "not a regular file");
    }

    // Windows refuses to open a directory as a file at all, so the refusal
    // there is the open's own, in the system's words.
    #[cfg(unix)]
    #[test]
    fn a_directory_is_refused() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        assert_eq!(refused(dir.path()).to_string(), "not a regular file");
    }
}
