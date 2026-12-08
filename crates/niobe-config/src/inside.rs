// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Writing a file inside a directory the write must not leave: a file the
//! operator edited in a repository, saved into it.
//!
//! The path is found first, links followed, and checked to lead inside the
//! directory; but a repository's directories are whatever it holds, and one
//! along the path changed for a link to somewhere else between that check
//! and the write would take the write there. So the write does not go by
//! the path at all: each directory on the way is opened from the one above
//! it without following a link, so a link put in place of one is refused,
//! and the file is staged, renamed into place and flushed inside the last
//! one opened. What the file holds is read from there too, and handed to the
//! caller to decide whether the write goes ahead — so that a file someone
//! else changed since it was read is not written over unseen.
//!
//! A file the Editor opens is read the same way ([`read`]), so a directory
//! changed for a link between finding the path and opening the file is not
//! read through either.
//!
//! Between that reading and the rename a write by someone else can still
//! land and be replaced: nothing short of a lock every writer takes closes
//! that, and the agent's tools take none. The window is the time a flushed
//! write of the file takes.

use std::io;
use std::path::Path;

use crate::read::Held;

/// What the file to be replaced held when it was looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// Nothing is there.
    Absent,
    /// A regular file, which holds this.
    Held(Held),
}

/// What [`replace`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Replaced {
    /// The file holds the bytes now.
    Written,
    /// Nothing was written, since the caller said not to go ahead over what
    /// was found.
    Kept(Found),
}

/// Replaces the file at `relative` under `root` with `bytes`, whole or not
/// at all, where `go_ahead` says to over what it holds now, read up to
/// `limit` bytes. A file that is there keeps its permissions; one that is
/// not is made, as the process makes files.
///
/// The bytes are staged in a new file beside it, flushed, and renamed over
/// it — but where the file has other names, which a new file would leave
/// holding the old bytes, or another owner, whose file a new one would stop
/// being, they are then written over it in place, and the staged copy, of
/// use only to a write cut short, removed.
///
/// `root` is the directory, its links followed already, and `relative` the
/// file's path inside it, every part a name: a link along it, a directory
/// changed for one, is refused, and so is anything there but a regular file
/// — a FIFO is not waited on.
pub fn replace(
    root: &Path,
    relative: &Path,
    bytes: &[u8],
    limit: u64,
    go_ahead: impl FnOnce(&Found) -> bool,
) -> io::Result<Replaced> {
    let (dirs, name) = parts(relative)?;
    replace_in(root, &dirs, name, bytes, limit, go_ahead)
}

/// What the file at `relative` under `root` holds, read up to `limit`
/// bytes, on the terms [`replace`] looks at it: every directory on the way
/// opened from the one above without following a link, and only a regular
/// file read, without waiting on it. A file that is not there is
/// [`io::ErrorKind::NotFound`].
pub fn read(root: &Path, relative: &Path, limit: u64) -> io::Result<Held> {
    let (dirs, name) = parts(relative)?;
    read_in(root, &dirs, name, limit)
}

/// The directories of `relative`, and its file's name: each a name, and
/// never `..`, `.` or a root.
fn parts(relative: &Path) -> io::Result<(Vec<&std::ffi::OsStr>, &std::ffi::OsStr)> {
    let mut names = Vec::new();
    for component in relative.components() {
        match component {
            std::path::Component::Normal(name) => names.push(name),
            std::path::Component::Prefix(_)
            | std::path::Component::RootDir
            | std::path::Component::CurDir
            | std::path::Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "not a path inside the directory",
                ));
            }
        }
    }
    let name = names
        .pop()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path names no file"))?;
    Ok((names, name))
}

#[cfg(unix)]
fn replace_in(
    root: &Path,
    dirs: &[&std::ffi::OsStr],
    name: &std::ffi::OsStr,
    bytes: &[u8],
    limit: u64,
    go_ahead: impl FnOnce(&Found) -> bool,
) -> io::Result<Replaced> {
    let dir = walk(root, dirs)?;
    let (found, there) = look(&dir, name, limit)?;
    if !go_ahead(&found) {
        return Ok(Replaced::Kept(found));
    }
    let (staged, file) = stage_in(&dir, name)?;
    let unstage = || {
        let _ = rustix::fs::unlinkat(&dir, &staged, rustix::fs::AtFlags::empty());
    };
    // The copy was made by this process, so it is owned as what the process
    // makes is: what a file renamed over the old one would be owned by.
    let me = match rustix::fs::fstat(&file) {
        Ok(made) => made.st_uid,
        Err(errno) => {
            unstage();
            return Err(errno.into());
        }
    };
    if let Err(error) = write_staged(file, there.map(|stat| stat.st_mode & 0o7777), bytes) {
        // The staged file is ours and half of something; the error the
        // operator needs is the write's.
        unstage();
        return Err(error);
    }
    match there {
        Some(stat) if in_place(stat.st_nlink > 1, stat.st_uid, me) => {
            match write_in_place(&dir, name, &stat, bytes, &staged) {
                Ok(()) => unstage(),
                Err(Unwritten::Untouched(error)) => {
                    unstage();
                    return Err(error);
                }
                Err(Unwritten::Partly(error)) => return Err(error),
            }
        }
        Some(_) | None => {
            if let Err(error) = rustix::fs::renameat(&dir, &staged, &dir, name) {
                unstage();
                return Err(error.into());
            }
        }
    }
    // The rename, and the copy's removal, are only durable once the
    // directory is; the file has been replaced either way.
    let _ = rustix::fs::fsync(&dir);
    Ok(Replaced::Written)
}

/// Whether a file with other names than this one, where `other_names`,
/// owned by `owner`, is written in place rather than replaced by a new file
/// renamed over it, the process being `me`: a new file would leave its other names holding the old bytes, and
/// would be `me`'s rather than its owner's.
#[cfg(unix)]
fn in_place(other_names: bool, owner: u32, me: u32) -> bool {
    other_names || owner != me
}

/// `bytes` written over what `name` in `dir` holds, the file `there` looked
/// at, once the whole of them is flushed in the copy `staged` beside it: a
/// write cut short leaves part of them in the file and all of them in the
/// copy, which the error names and which is kept for it.
#[cfg(unix)]
fn write_in_place(
    dir: &rustix::fd::OwnedFd,
    name: &std::ffi::OsStr,
    there: &rustix::fs::Stat,
    bytes: &[u8],
    staged: &std::ffi::OsStr,
) -> Result<(), Unwritten> {
    use rustix::fs::{Mode, OFlags};

    let write = OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let handle = rustix::fs::openat(dir, name, write, Mode::empty())
        .map_err(|errno| Unwritten::Untouched(errno.into()))?;
    let opened = rustix::fs::fstat(&handle).map_err(|errno| Unwritten::Untouched(errno.into()))?;
    if (opened.st_dev, opened.st_ino) != (there.st_dev, there.st_ino) {
        return Err(Unwritten::Untouched(io::Error::other(
            "it changed while it was saved",
        )));
    }
    let mut file = std::fs::File::from(handle);
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    io::Write::write_all(&mut file, bytes)
        .and_then(|()| file.set_len(len))
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            Unwritten::Partly(io::Error::new(
                error.kind(),
                format!(
                    "written only in part ({error}); the whole of it is in {}",
                    staged.to_string_lossy()
                ),
            ))
        })
}

/// Why a file was not written in place, and whether any of it was.
#[cfg(unix)]
enum Unwritten {
    /// Nothing of it was written: the copy beside it is of no use.
    Untouched(io::Error),
    /// Part of it may have been: the copy holds all of it.
    Partly(io::Error),
}

#[cfg(unix)]
fn read_in(
    root: &Path,
    dirs: &[&std::ffi::OsStr],
    name: &std::ffi::OsStr,
    limit: u64,
) -> io::Result<Held> {
    let dir = walk(root, dirs)?;
    match look(&dir, name, limit)? {
        (Found::Held(held), _) => Ok(held),
        (Found::Absent, _) => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "the file is not there",
        )),
    }
}

/// The last of `dirs` under `root`, each opened from the one above it
/// without following a link.
#[cfg(unix)]
fn walk(root: &Path, dirs: &[&std::ffi::OsStr]) -> io::Result<rustix::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags};

    let walk = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC;
    let mut dir = rustix::fs::openat(rustix::fs::CWD, root, walk, Mode::empty())?;
    for part in dirs {
        dir =
            rustix::fs::openat(&dir, *part, walk, Mode::empty()).map_err(|errno| match errno {
                rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR => io::Error::other(
                    "a directory on the way is not one any more: it changed since the path was found",
                ),
                other => other.into(),
            })?;
    }
    Ok(dir)
}

/// What `name` in `dir` is, and what was seen of it where it is a file:
/// looked at without following a link, and read through a handle checked
/// to be the file looked at.
#[cfg(unix)]
fn look(
    dir: &rustix::fd::OwnedFd,
    name: &std::ffi::OsStr,
    limit: u64,
) -> io::Result<(Found, Option<rustix::fs::Stat>)> {
    use rustix::fs::{AtFlags, FileType, Mode, OFlags};

    let stat = match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(rustix::io::Errno::NOENT) => return Ok((Found::Absent, None)),
        Err(errno) => return Err(errno.into()),
    };
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let read = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let handle = rustix::fs::openat(dir, name, read, Mode::empty())?;
    let opened = rustix::fs::fstat(&handle)?;
    if (opened.st_dev, opened.st_ino) != (stat.st_dev, stat.st_ino) {
        return Err(io::Error::other("it changed while it was looked at"));
    }
    let file = std::fs::File::from(handle);
    let metadata = file.metadata()?;
    let held = crate::read::read_up_to(file, &metadata, limit)?;
    Ok((Found::Held(held), Some(stat)))
}

/// A file of our own beside `name` in `dir`, made new under a name nobody
/// can guess: one at a name already taken — a file or a link a repository
/// planted — is passed over, never opened.
#[cfg(unix)]
fn stage_in(
    dir: &rustix::fd::OwnedFd,
    name: &std::ffi::OsStr,
) -> io::Result<(std::ffi::OsString, std::fs::File)> {
    use rustix::fs::{Mode, OFlags};

    let create =
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for _ in 0..crate::replace::STAGING_ATTEMPTS {
        let staged = crate::replace::staging_name(name, &crate::replace::random_suffix());
        match rustix::fs::openat(dir, &staged, create, Mode::from_raw_mode(0o666)) {
            Ok(handle) => return Ok((staged, std::fs::File::from(handle))),
            Err(rustix::io::Errno::EXIST) => {}
            Err(errno) => return Err(errno.into()),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "every staging name tried beside the file was already taken",
    ))
}

/// `bytes` written to the staged `file` with `mode`, the permissions of the
/// file it will replace where there is one, and flushed.
#[cfg(unix)]
fn write_staged(
    mut file: std::fs::File,
    mode: Option<rustix::fs::RawMode>,
    bytes: &[u8],
) -> io::Result<()> {
    if let Some(mode) = mode {
        rustix::fs::fchmod(&file, rustix::fs::Mode::from_raw_mode(mode))?;
    }
    io::Write::write_all(&mut file, bytes)?;
    file.sync_all()
}

/// Where no directory can be opened as a handle, the read goes by the path,
/// on [`crate::read::up_to`]'s terms.
#[cfg(not(unix))]
fn read_in(
    root: &Path,
    dirs: &[&std::ffi::OsStr],
    name: &std::ffi::OsStr,
    limit: u64,
) -> io::Result<Held> {
    let mut path = root.to_path_buf();
    path.extend(dirs);
    path.push(name);
    crate::read::up_to(&path, limit)
}

/// Where no directory can be opened as a handle, the write goes by the
/// path, and a directory changed for a link between the caller's check and
/// the write is not caught; the file itself is still never left half
/// written.
#[cfg(not(unix))]
fn replace_in(
    root: &Path,
    dirs: &[&std::ffi::OsStr],
    name: &std::ffi::OsStr,
    bytes: &[u8],
    limit: u64,
    go_ahead: impl FnOnce(&Found) -> bool,
) -> io::Result<Replaced> {
    let mut path = root.to_path_buf();
    path.extend(dirs);
    path.push(name);
    let found = match crate::read::up_to(&path, limit) {
        Ok(held) => Found::Held(held),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Found::Absent,
        Err(error) => return Err(error),
    };
    if !go_ahead(&found) {
        return Ok(Replaced::Kept(found));
    }
    crate::replace::replace(&path, bytes)?;
    Ok(Replaced::Written)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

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

    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        std::fs::create_dir(dir.path().join("src")).expect("made");
        std::fs::write(dir.path().join("src/a.rs"), "old\n").expect("written");
        dir
    }

    #[test]
    fn a_file_is_replaced_whole_keeping_its_permissions_and_nothing_is_left_beside_it() {
        let dir = repository();
        let path = dir.path().join("src/a.rs");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("set");
        let mut seen = None;
        let done = replace(dir.path(), Path::new("src/a.rs"), b"new\n", 1024, |found| {
            seen = Some(found.clone());
            true
        });
        assert_eq!(done.expect("written"), Replaced::Written);
        assert_eq!(seen, Some(Found::Held(Held::Bytes(b"old\n".to_vec()))));
        assert_eq!(std::fs::read(&path).expect("read"), b"new\n");
        let mode = std::fs::metadata(&path)
            .expect("there")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o640);
        assert_eq!(listing(&dir.path().join("src")), ["a.rs"]);
    }

    #[test]
    fn nothing_is_written_where_the_caller_will_not_go_ahead_over_what_is_there() {
        let dir = repository();
        let done = replace(dir.path(), Path::new("src/a.rs"), b"new\n", 1024, |_| false);
        assert_eq!(
            done.expect("looked at"),
            Replaced::Kept(Found::Held(Held::Bytes(b"old\n".to_vec())))
        );
        assert_eq!(
            std::fs::read(dir.path().join("src/a.rs")).expect("read"),
            b"old\n"
        );
    }

    #[test]
    fn a_file_whose_name_is_near_the_longest_a_name_can_be_is_replaced() {
        let dir = repository();
        let name = format!("{}.rs", "a".repeat(247));
        assert_eq!(name.len(), 250);
        let relative = Path::new("src").join(&name);
        std::fs::write(dir.path().join(&relative), "old\n").expect("written");
        let done = replace(dir.path(), &relative, b"new\n", 1024, |_| true);
        assert_eq!(done.expect("written"), Replaced::Written);
        assert_eq!(
            std::fs::read(dir.path().join(&relative)).expect("read"),
            b"new\n"
        );
        let mut names = vec!["a.rs".to_owned(), name];
        names.sort();
        assert_eq!(listing(&dir.path().join("src")), names);
    }

    #[test]
    fn a_file_that_is_not_there_is_found_absent_and_made() {
        let dir = repository();
        let done = replace(dir.path(), Path::new("src/b.rs"), b"b\n", 1024, |found| {
            *found == Found::Absent
        });
        assert_eq!(done.expect("written"), Replaced::Written);
        assert_eq!(
            std::fs::read(dir.path().join("src/b.rs")).expect("read"),
            b"b\n"
        );
    }

    #[test]
    fn a_directory_changed_for_a_link_out_of_the_root_is_refused_and_nothing_written_there() {
        let outside = tempfile::tempdir().expect("made");
        std::fs::write(outside.path().join("a.rs"), "theirs\n").expect("written");
        let dir = repository();
        std::fs::remove_dir_all(dir.path().join("src")).expect("removed");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("src")).expect("linked");

        let done = replace(dir.path(), Path::new("src/a.rs"), b"new\n", 1024, |_| true);
        assert!(done.is_err(), "{done:?}");
        assert_eq!(
            std::fs::read(outside.path().join("a.rs")).expect("read"),
            b"theirs\n"
        );
        assert_eq!(listing(outside.path()), ["a.rs"]);
    }

    #[test]
    fn a_link_where_the_file_is_and_a_fifo_are_refused_without_writing_or_waiting() {
        let outside = tempfile::tempdir().expect("made");
        std::fs::write(outside.path().join("secret"), "key\n").expect("written");
        let dir = repository();
        std::os::unix::fs::symlink(outside.path().join("secret"), dir.path().join("link"))
            .expect("linked");
        let made = std::process::Command::new("mkfifo")
            .arg(dir.path().join("pipe"))
            .status()
            .expect("mkfifo runs");
        assert!(made.success());

        for name in ["link", "pipe"] {
            let done = replace(dir.path(), Path::new(name), b"x", 1024, |_| true);
            assert!(done.is_err(), "{name}: {done:?}");
        }
        assert_eq!(
            std::fs::read(outside.path().join("secret")).expect("read"),
            b"key\n"
        );
    }

    #[test]
    fn a_path_that_climbs_or_names_no_file_is_refused() {
        let dir = repository();
        for path in ["../a.rs", "src/../a.rs", "/etc/passwd", ""] {
            let done = replace(dir.path(), Path::new(path), b"x", 1024, |_| true);
            assert!(done.is_err(), "{path}: {done:?}");
        }
    }

    #[test]
    fn a_file_is_read_by_the_directories_on_the_way_and_one_changed_for_a_link_is_refused() {
        let dir = repository();
        assert_eq!(
            read(dir.path(), Path::new("src/a.rs"), 1024).expect("read"),
            Held::Bytes(b"old\n".to_vec())
        );
        assert_eq!(
            read(dir.path(), Path::new("src/a.rs"), 2).expect("read"),
            Held::Larger {
                bytes: 4,
                at_least: false
            }
        );
        let absent = read(dir.path(), Path::new("src/b.rs"), 1024).expect_err("not there");
        assert_eq!(absent.kind(), io::ErrorKind::NotFound);

        let outside = tempfile::tempdir().expect("made");
        std::fs::write(outside.path().join("a.rs"), "theirs\n").expect("written");
        std::fs::remove_dir_all(dir.path().join("src")).expect("removed");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("src")).expect("linked");
        let refused = read(dir.path(), Path::new("src/a.rs"), 1024);
        assert!(refused.is_err(), "read through a link: {refused:?}");
    }

    #[test]
    fn a_link_or_a_fifo_where_the_file_is_is_not_read_or_waited_on() {
        let outside = tempfile::tempdir().expect("made");
        std::fs::write(outside.path().join("secret"), "key\n").expect("written");
        let dir = repository();
        std::os::unix::fs::symlink(outside.path().join("secret"), dir.path().join("link"))
            .expect("linked");
        let made = std::process::Command::new("mkfifo")
            .arg(dir.path().join("pipe"))
            .status()
            .expect("mkfifo runs");
        assert!(made.success());
        for name in ["link", "pipe", "../a.rs", ""] {
            let read = read(dir.path(), Path::new(name), 1024);
            assert!(read.is_err(), "{name}: {read:?}");
        }
    }

    #[test]
    fn a_file_with_another_link_is_written_in_place_so_both_hold_the_new_bytes() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = repository();
        let path = dir.path().join("src/a.rs");
        std::fs::hard_link(&path, dir.path().join("twin.rs")).expect("linked");
        let inode = std::fs::metadata(&path).expect("there").ino();

        let done = replace(dir.path(), Path::new("src/a.rs"), b"new\n", 1024, |_| true);
        assert_eq!(done.expect("written"), Replaced::Written);
        assert_eq!(std::fs::read(&path).expect("read"), b"new\n");
        assert_eq!(
            std::fs::read(dir.path().join("twin.rs")).expect("read"),
            b"new\n",
            "the other link holds what was saved too"
        );
        assert_eq!(std::fs::metadata(&path).expect("there").ino(), inode);
        assert_eq!(listing(&dir.path().join("src")), ["a.rs"], "no copy left");
    }

    #[test]
    fn a_shorter_text_written_in_place_leaves_nothing_of_the_longer_one() {
        let dir = repository();
        let path = dir.path().join("src/a.rs");
        std::fs::write(&path, "a much longer old text\n").expect("written");
        std::fs::hard_link(&path, dir.path().join("twin.rs")).expect("linked");

        replace(dir.path(), Path::new("src/a.rs"), b"short\n", 1024, |_| {
            true
        })
        .expect("written");
        assert_eq!(std::fs::read(&path).expect("read"), b"short\n");
    }

    #[test]
    fn a_file_is_written_in_place_only_where_renaming_would_part_it_from_a_link_or_its_owner() {
        let me = 501;
        assert!(
            !in_place(false, me, me),
            "its only link, and ours: renamed over"
        );
        assert!(
            in_place(true, me, me),
            "another link would keep the old bytes"
        );
        assert!(
            in_place(false, 0, me),
            "a file of someone else's would become ours"
        );
    }

    #[test]
    fn a_file_larger_than_the_limit_is_found_as_its_size() {
        let dir = repository();
        let done = replace(dir.path(), Path::new("src/a.rs"), b"x", 2, |_| false);
        assert_eq!(
            done.expect("looked at"),
            Replaced::Kept(Found::Held(Held::Larger {
                bytes: 4,
                at_least: false
            }))
        );
    }
}
