// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Writing a file Niobe did not create, without ever leaving half of it.
//!
//! A file truncated and written in place is empty for as long as the write
//! takes, and stays that way if the process dies inside it: the operator's
//! whole config, gone for one rule. So the new text is written to a file of
//! its own beside the old one, flushed to the disk, and renamed over it. A
//! rename within a directory is atomic, so a reader — or the next session
//! after a crash — finds either the old file or the new one, never a part.
//!
//! Two sessions in one repository that each read the file, add a rule and
//! write it back would still lose one of the rules to the other, so a writer
//! holds [`Lock`] across the whole read, change and replace. The lock is taken
//! on the directory rather than on the file, because the file it would be
//! taken on is exactly what the rename replaces: a second writer waiting on
//! the old file would wake up holding a lock on nothing anybody reads.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::{Duration, Instant};

/// Exclusive hold on the files of one directory, for as long as it lives.
///
/// Advisory: it keeps out another Niobe writing the same directory, not an
/// editor the operator has the file open in. It is released when it is
/// dropped, and by the kernel if the process dies holding it, so a crash
/// cannot leave a directory locked.
///
/// A thread that already holds a directory takes it again without waiting:
/// a rule's write holds its config's directory while the trust record is
/// updated, and where a link makes the two directories one, a second
/// `flock` on it would wait on the first for ever.
///
/// Waited for no longer than [`WAIT`]: any process in the repository — the
/// agent's shell among them — can lock a directory and never let go, and a
/// writer waiting on it for ever is a rule or a choice that never says why it
/// was not kept, and a session whose quit waits on it.
#[derive(Debug)]
pub(crate) struct Lock {
    #[cfg(unix)]
    held: Option<(File, (u64, u64))>,
}

#[cfg(unix)]
thread_local! {
    /// The directories this thread holds a [`Lock`] on, by device and inode.
    static HELD: std::cell::RefCell<Vec<(u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// How long a writer waits for another to let go of a directory before it
/// gives up, saying so. Two sessions' writes each take milliseconds, so only a
/// hold nobody is about to release lasts this long.
#[cfg(unix)]
const WAIT: Duration = Duration::from_secs(5);

/// How often a writer looks again whether the directory is still held.
#[cfg(unix)]
const RETRY: Duration = Duration::from_millis(20);

impl Lock {
    /// Waits until no other writer holds `directory`, then holds it; fails,
    /// saying another process holds it, where one still does after [`WAIT`].
    #[cfg(unix)]
    pub(crate) fn directory(directory: &Path) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt as _;

        let directory = File::open(directory)?;
        let metadata = directory.metadata()?;
        let id = (metadata.dev(), metadata.ino());
        if HELD.with_borrow(|held| held.contains(&id)) {
            return Ok(Self { held: None });
        }
        take(&directory, WAIT)?;
        HELD.with_borrow_mut(|held| held.push(id));
        Ok(Self {
            held: Some((directory, id)),
        })
    }

    /// Niobe runs on macOS and Linux; where there is no `flock` a writer goes
    /// unlocked and a second session's rule can be lost, but the file itself
    /// is still never left half written. The directory is not opened at all,
    /// since Windows refuses to open one as a file.
    #[cfg(not(unix))]
    pub(crate) fn directory(_directory: &Path) -> io::Result<Self> {
        Ok(Self {})
    }
}

/// Takes the exclusive lock on `directory`, asking without waiting and again
/// every [`RETRY`] until `wait` has passed, so that no `flock` ever blocks: a
/// blocked one is restarted after every signal and returns only when the
/// holder lets go.
#[cfg(unix)]
fn take(directory: &File, wait: Duration) -> io::Result<()> {
    use rustix::fs::{FlockOperation, flock};
    use rustix::io::Errno;

    let started = Instant::now();
    loop {
        match flock(directory, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(()),
            Err(Errno::INTR) => continue,
            Err(Errno::WOULDBLOCK) if started.elapsed() < wait => std::thread::sleep(RETRY),
            Err(Errno::WOULDBLOCK) => return Err(held(wait)),
            Err(error) => return Err(error.into()),
        }
    }
}

/// What a writer says that gave up on a directory another process held for
/// `wait`.
#[cfg(unix)]
fn held(wait: Duration) -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        format!(
            "another process held the lock on its directory for {} seconds, and it was not \
             written",
            wait.as_secs()
        ),
    )
}

#[cfg(unix)]
impl Drop for Lock {
    fn drop(&mut self) {
        if let Some((_, id)) = &self.held {
            HELD.with_borrow_mut(|held| held.retain(|other| other != id));
        }
    }
}

/// The file `path` names once any symbolic link to it is followed, so that a
/// config kept in a dotfiles repository and linked into place is written
/// where it lives, and the link survives. A path to nothing yet is itself.
pub(crate) fn resolved(path: &Path) -> io::Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(real) => Ok(real),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(error) => Err(error),
    }
}

/// The directory `path` is in; `.` for a bare file name.
pub(crate) fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    }
}

/// Replaces the file at `path` with `bytes`, whole or not at all.
pub(crate) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(path, bytes, io::Write::write_all)
}

/// [`replace`], with the write itself handed in so that a test can make it
/// fail partway through, which is the case the whole module exists for.
pub(crate) fn replace_with(
    path: &Path,
    bytes: &[u8],
    write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    replace_staged(path, bytes, write, random_suffix)
}

/// [`replace_with`], with the staging file's suffix handed in so that a test
/// can name the path a planted link already holds.
fn replace_staged(
    path: &Path,
    bytes: &[u8],
    write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    suffix: impl FnMut() -> String,
) -> io::Result<()> {
    let (staged, file) = open_staging(path, suffix)?;
    let written = stage(path, file, bytes, write).and_then(|()| std::fs::rename(&staged, path));
    if written.is_err() {
        // The staged file is ours and half of something; the error the
        // operator needs is the write's, not whether this cleanup worked.
        let _ = std::fs::remove_file(&staged);
    }
    written?;
    // The rename is only durable once the directory entry is. The file has
    // been replaced either way, so a directory that cannot be flushed does
    // not turn a write that happened into one reported as failed.
    let _ = File::open(parent(path)).and_then(|dir| dir.sync_all());
    Ok(())
}

/// How many staging names are tried before giving up. Each one is random, so
/// only a directory that already holds a file of every name tried can use
/// them all up.
pub(crate) const STAGING_ATTEMPTS: usize = 16;

/// Creates the file the new text is written to before it replaces `path`:
/// beside it, so the rename never crosses a file system, and hidden, so a
/// crash between the two leaves nothing in the operator's listing.
///
/// The directory can be a repository's, which arrives with the clone and can
/// hold symbolic links of the repository's choosing. So the file is created
/// new or not at all — an existing file or link at the name is refused
/// rather than opened, and never written through — under a name nobody can
/// guess ahead of time, and a name that is taken is passed over for another.
fn open_staging(path: &Path, mut suffix: impl FnMut() -> String) -> io::Result<(PathBuf, File)> {
    for _ in 0..STAGING_ATTEMPTS {
        let staged = staging(path, &suffix())?;
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
        {
            Ok(file) => return Ok((staged, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "every staging name tried beside the file was already taken",
    ))
}

/// The staging path for `path` with `suffix` in its name.
fn staging(path: &Path, suffix: &str) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "the path does not name a file")
    })?;
    Ok(parent(path).join(staging_name(name, suffix)))
}

/// The most bytes a file's name may hold: Linux file systems count 255
/// bytes, and macOS 255 characters, which are at least a byte each.
const NAME_MAX: usize = 255;

/// The hidden name a file named `name` is staged under, with `suffix` in it:
/// as much of `name` as fits, cut at a character, so that any name that can
/// be opened can be saved, however near the longest a name can be it is.
pub(crate) fn staging_name(name: &std::ffi::OsStr, suffix: &str) -> std::ffi::OsString {
    let tail = format!(".{suffix}.tmp");
    let room = NAME_MAX.saturating_sub(1 + tail.len());
    let mut staged = std::ffi::OsString::from(".");
    if name.len() <= room {
        staged.push(name);
    } else {
        let whole = name.to_string_lossy();
        let cut = (0..=room)
            .rev()
            .find(|&at| whole.is_char_boundary(at))
            .unwrap_or(0);
        staged.push(&whole[..cut]);
    }
    staged.push(tail);
    staged
}

/// A suffix nobody can predict, so a name cannot be planted ahead of the
/// write. The standard library's hasher is keyed from the operating system's
/// random source, which is all the randomness this needs.
pub(crate) fn random_suffix() -> String {
    use std::hash::{BuildHasher as _, Hasher as _};

    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    hasher.write_u128(now);
    format!("{:016x}", hasher.finish())
}

/// Writes `bytes` to the staged `file` and flushes it, with the permissions
/// of the file it will replace, so that a config the operator keeps private
/// stays private after Niobe has written it.
fn stage(
    path: &Path,
    mut file: File,
    bytes: &[u8],
    write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    match std::fs::metadata(path) {
        Ok(existing) => file.set_permissions(existing.permissions())?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    write(&mut file, bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("the directory lists")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_file_is_replaced_whole_and_nothing_is_left_beside_it() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "old").expect("the temporary directory is writable");

        replace(&file, b"new").expect("the file is replaced");

        assert_eq!(
            std::fs::read_to_string(&file)
                .expect("the file is in a temporary directory and was just written"),
            "new"
        );
        assert_eq!(listing(dir.path()), ["config.toml"]);
    }

    #[test]
    fn a_long_name_is_staged_under_one_cut_at_a_character_within_the_limit() {
        let name = format!("{}a.rs", "\u{e9}".repeat(123));
        let staged = staging_name(std::ffi::OsStr::new(&name), &random_suffix());
        let staged = staged.to_str().expect("cut at a character, it is text");
        assert_eq!(staged.len(), NAME_MAX - 1, "{staged}");
        assert!(staged.starts_with(&format!(".{}", "\u{e9}".repeat(116))));
        let short = staging_name(std::ffi::OsStr::new("a.rs"), "0123456789abcdef");
        assert_eq!(short, ".a.rs.0123456789abcdef.tmp");
    }

    #[test]
    fn a_file_whose_name_is_near_the_longest_a_name_can_be_is_replaced() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let name = format!("{}.rs", "a".repeat(247));
        assert_eq!(name.len(), 250);
        let file = dir.path().join(&name);
        std::fs::write(&file, "old").expect("the temporary directory is writable");

        replace(&file, b"new").expect("the file is replaced");

        assert_eq!(std::fs::read(&file).expect("read back"), b"new");
        assert_eq!(listing(dir.path()), [name]);
    }

    #[test]
    fn a_file_that_is_not_there_yet_is_created() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");

        replace(&file, b"first").expect("the file is created");

        assert_eq!(
            std::fs::read_to_string(&file)
                .expect("the file is in a temporary directory and was just written"),
            "first"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_private_file_stays_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "old").expect("the temporary directory is writable");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
            .expect("the mode is set");

        replace(&file, b"new").expect("the file is replaced");

        let mode = std::fs::metadata(&file)
            .expect("the file was just created")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_file_is_written_where_it_lives_and_the_link_survives() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let real = dir.path().join("dotfiles-config.toml");
        let link = dir.path().join("config.toml");
        std::fs::write(&real, "old").expect("the temporary directory is writable");
        std::os::unix::fs::symlink(&real, &link).expect("the link is made");

        let target = resolved(&link).expect("the link resolves");
        replace(&target, b"new").expect("the file is replaced");

        assert!(
            std::fs::symlink_metadata(&link)
                .expect("the file was just created")
                .file_type()
                .is_symlink(),
            "the link was replaced by a file"
        );
        assert_eq!(
            std::fs::read_to_string(&real)
                .expect("the file is in a temporary directory and was just written"),
            "new"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_planted_at_the_staging_name_is_passed_over_and_left_alone() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");
        let victim = dir.path().join("victim.rc");
        std::fs::write(&file, "old").expect("the temporary directory is writable");
        std::fs::write(&victim, "the victim's own text")
            .expect("the temporary directory is writable");
        let planted = staging(&file, "planted").expect("a staging name");
        std::os::unix::fs::symlink(&victim, &planted).expect("the link is planted");

        let mut names = ["planted", "fresh"].into_iter().map(str::to_owned);
        replace_staged(&file, b"new", io::Write::write_all, || {
            names.next().expect("two names are enough")
        })
        .expect("the file is replaced through a fresh staging file");

        assert_eq!(
            std::fs::read_to_string(&file)
                .expect("the file is in a temporary directory and was just written"),
            "new"
        );
        assert_eq!(
            std::fs::read_to_string(&victim)
                .expect("the file is in a temporary directory and was just written"),
            "the victim's own text"
        );
        assert!(
            std::fs::symlink_metadata(&file)
                .expect("the file was just created")
                .file_type()
                .is_file(),
            "the planted link was renamed over the file"
        );
    }

    #[test]
    fn a_staging_directory_full_of_taken_names_is_an_error_not_a_write() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");
        std::fs::write(staging(&file, "taken").expect("a name"), "someone else's")
            .expect("the temporary directory is writable");

        let error = replace_staged(&file, b"new", io::Write::write_all, || "taken".to_owned())
            .expect_err("no name was free");

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(!file.exists());
    }

    #[test]
    fn the_staging_name_cannot_be_told_from_the_process_id() {
        let first = random_suffix();
        let second = random_suffix();

        assert_ne!(first, second);
        assert!(!first.contains(&std::process::id().to_string()));
    }

    #[test]
    fn a_bare_file_name_is_in_the_current_directory() {
        assert_eq!(parent(Path::new("config.toml")), Path::new("."));
        assert_eq!(parent(Path::new("a/config.toml")), Path::new("a"));
    }
}
