// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The Editor's unsaved edits, kept when a session ends with nobody to ask
//! whether to keep them — a SIGTERM, a terminal window closed — and handed to
//! the next session in the same repository, which offers them back.
//!
//! They are kept beside the operator's own config, under `recover/`, one
//! directory a repository named by the SHA-256 of its root and one file an
//! edited file named by that of its path: never in the repository, whose
//! directories arrive with a clone and whose files git would list. Each file
//! is written whole or not at all, by the directories on the way without
//! following a link ([`niobe_config::inside::replace`]), and read only as a
//! regular file, no larger than [`MOST_KEPT`].
//!
//! What the next session is handed is moved, as it starts, into a directory
//! of that session's own beside them, which it holds while it runs by the
//! lock on a file in it ([`Taken`]) — a file opened for writing, since an NFS
//! mount locks nothing else — and lets go of only once it has kept again
//! whatever it still holds unsaved as it ends. A session that ends any other
//! way — a panic, an error before its first frame, a kill, the power going —
//! leaves them there, its lock let go of by the kernel, and the session
//! after takes them as it would have from the session before. A move is a
//! rename, so two sessions starting at once are never both handed one file.
//! Where nothing can be locked, they are read where they were kept and
//! removed, as they were before sessions held them: a session that ends
//! there without keeping its own loses them.
//!
//! The repository's directory is never removed once made, since a session
//! keeping into it may have made it a moment before.
//!
//! A keep writes the files it holds and removes nothing, since two sessions
//! can run in one repository and what one kept as it ended is still to be
//! handed on when the other ends. Of one file kept twice — by two sessions,
//! or by a session that took it and then kept it again — the one written
//! later is the one handed on: it comes from the session the operator could
//! still work in after the other had ended.

use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use niobe_config::read::{self, Held};
use niobe_tui::{Unsaved, Version};

/// The most of one kept file that is read back, in bytes: the most the
/// Editor opens, written as JSON, whose escapes can make a text of controls
/// six times as long.
const MOST_KEPT: u64 = 6 * crate::files::LIMIT;

/// The most files of one repository that are kept, which is the most the
/// Editor holds open.
const MOST_FILES: usize = 32;

/// How the directory a session moves what it takes into is named, before
/// what makes it its own.
const TAKEN: &str = "taken-";

/// The file in a taken directory whose lock holds it.
const LOCK: &str = "lock";

/// How many names a session tries for its own directory before it takes
/// nothing, leaving what was kept for the session after.
const ATTEMPTS: usize = 16;

/// A file's unsaved edits that could not be kept for the next session, and
/// why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unkept {
    /// The file's path, as the Editor names it.
    pub path: String,
    /// Why it was not kept, in words the operator reads.
    pub why: String,
}

/// The edits one session took as it started, held where they were moved to
/// until it has kept what it still holds unsaved: let go of without
/// [`Taken::release`], they are the next session's to take.
#[derive(Debug)]
pub struct Taken {
    /// The directory they were moved into, the session's own.
    dir: PathBuf,
    /// Each edit's path, as the Editor names it, and the file it is in.
    files: Vec<(String, PathBuf)>,
    /// The lock on the file [`LOCK`] in `dir`, which tells a session
    /// starting meanwhile that this one still runs; let go of with it, or by
    /// the kernel as the process ends however it ends.
    _held: File,
}

impl Taken {
    /// Lets go of what was taken, now that the session has kept what it
    /// still held unsaved: each file but those `unkept` names — whose edits
    /// are kept nowhere newer, and wait for the next session where they
    /// were — and its lock file, and its directory once empty. The
    /// repository's directory is left: a session ending at this moment may
    /// have made it and be about to keep into it.
    pub fn release(self, unkept: &[Unkept]) {
        for (path, file) in &self.files {
            if !unkept.iter().any(|failed| failed.path == *path) {
                // One that cannot be removed is offered again, which the
                // operator can discard; nothing is lost.
                let _ = std::fs::remove_file(file);
            }
        }
        let _ = std::fs::remove_file(self.dir.join(LOCK));
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// Where what is kept for the repository rooted at `root` goes, under the
/// directory `base`: one directory for the repository.
fn kept_for(base: &Path, root: &Path) -> PathBuf {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    base.join(name_of(root.to_string_lossy().as_bytes()))
}

/// A short name for `bytes`: the first sixteen hex digits of their SHA-256.
fn name_of(bytes: &[u8]) -> String {
    read::digest_of(bytes).chars().take(16).collect()
}

/// The directory everything kept goes under: `recover/` beside the user's
/// config file, where there is a home to put one.
fn base() -> Option<PathBuf> {
    let config = crate::config::user_path(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )?;
    Some(config.parent()?.join("recover"))
}

/// Keeps `unsaved`, from the session in the repository rooted at `root`,
/// beside what another session kept there, each in place of what was kept
/// before of the same file. Returns each that could not be, with why, for
/// the caller to say; one that fails stops none after it.
pub fn keep(root: &Path, unsaved: &[Unsaved]) -> Vec<Unkept> {
    match base() {
        Some(base) => keep_in(&base, root, unsaved),
        None => unkept_all(unsaved, "there is no home directory to keep them in"),
    }
}

/// The edits kept for the repository rooted at `root` by the sessions
/// before, moved out of where they were kept into a directory of this
/// session's own, and that directory, held until [`Taken::release`].
pub fn take(root: &Path) -> (Vec<Unsaved>, Option<Taken>) {
    base().map_or_else(
        || (Vec::new(), None),
        |base| take_from(&base, root, lock_now),
    )
}

/// Takes the lock on `file` without waiting: an error of kind
/// [`std::io::ErrorKind::WouldBlock`] where another holds it.
type Lock = fn(&File) -> std::io::Result<()>;

/// The lock the operating system gives: `flock`, taken without waiting.
fn lock_now(file: &File) -> std::io::Result<()> {
    use rustix::fs::{FlockOperation, flock};

    flock(file, FlockOperation::NonBlockingLockExclusive).map_err(std::io::Error::from)
}

fn keep_in(base: &Path, root: &Path, unsaved: &[Unsaved]) -> Vec<Unkept> {
    if unsaved.is_empty() {
        return Vec::new();
    }
    let dir = kept_for(base, root);
    let dir = match make_private_dir(&dir).and_then(|()| dir.canonicalize()) {
        Ok(dir) => dir,
        Err(error) => return unkept_all(unsaved, &format!("{}: {error}", dir.display())),
    };
    let (kept, past) = unsaved.split_at(unsaved.len().min(MOST_FILES));
    let mut unkept: Vec<Unkept> = kept
        .iter()
        .filter_map(|kept| {
            keep_one(&dir, kept).err().map(|why| Unkept {
                path: kept.path.clone(),
                why,
            })
        })
        .collect();
    unkept.extend(unkept_all(
        past,
        &format!("no more than {MOST_FILES} files are kept for one repository"),
    ));
    unkept
}

/// Keeps `kept` in `dir`, in place of what was kept of the same file.
fn keep_one(dir: &Path, kept: &Unsaved) -> Result<(), String> {
    let text = std::str::from_utf8(&kept.bytes)
        .map_err(|_| "what it holds is not UTF-8 text".to_owned())?;
    let json = serde_json::json!({
        "path": kept.path,
        "base": kept.base.as_ref().map(Version::as_str),
        "text": text,
    });
    let name = format!("{}.json", name_of(kept.path.as_bytes()));
    niobe_config::inside::replace(
        dir,
        Path::new(&name),
        json.to_string().as_bytes(),
        MOST_KEPT,
        |_| true,
    )
    .map(drop)
    .map_err(|error| error.to_string())
}

/// Each of `unsaved`, not kept for `why`.
fn unkept_all(unsaved: &[Unsaved], why: &str) -> Vec<Unkept> {
    unsaved
        .iter()
        .map(|kept| Unkept {
            path: kept.path.clone(),
            why: why.to_owned(),
        })
        .collect()
}

fn take_from(base: &Path, root: &Path, lock: Lock) -> (Vec<Unsaved>, Option<Taken>) {
    let dir = kept_for(base, root);
    let Some((kept, taken_before)) = listed(&dir) else {
        return (Vec::new(), None);
    };
    // What a session took is the next one's only where no session holds it:
    // one that did ended without keeping, and the kernel let go of its lock.
    let left: Vec<(PathBuf, Claim)> = taken_before
        .into_iter()
        .filter_map(|taken| claim(&taken, lock).map(|claimed| (taken, claimed)))
        .collect();
    let mut newest = Newest::default();
    kept.into_iter().for_each(|path| newest.offer(path));
    for (taken, _) in &left {
        kept_files(taken)
            .into_iter()
            .for_each(|path| newest.offer(path));
    }
    let chosen = newest.first(MOST_FILES);
    let own = if chosen.is_empty() {
        None
    } else {
        make_taken(&dir, lock)
    };
    let (edits, taken) = match own {
        Some(Own::Held(own, held)) => {
            let (edits, files) = move_into(&own, &chosen);
            let taken = Taken {
                dir: own,
                files,
                _held: held,
            };
            (edits, Some(taken))
        }
        Some(Own::Unlockable) => (read_and_remove(&chosen), None),
        None => (Vec::new(), None),
    };
    // Each only once nothing else is left in it: what is past the most
    // handed on waits for the session after. The repository's directory is
    // left where it is, empty or not: a session ending at this moment may
    // have made it and be about to keep into it.
    for (taken, claimed) in left {
        let_go(&taken, &claimed);
    }
    (edits, taken)
}

/// What `dir` holds: the files kept there, and the directories sessions
/// took into; `None` where it cannot be listed.
fn listed(dir: &Path) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut kept = Vec::new();
    let mut taken = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_file() && is_kept(&entry.path()) {
            kept.push(entry.path());
        } else if kind.is_dir() && entry.file_name().to_string_lossy().starts_with(TAKEN) {
            taken.push(entry.path());
        }
    }
    Some((kept, taken))
}

/// Of the files kept, by their names, every one of each name: a later keep
/// of the same file replaces what was kept before, but only once it is read.
#[derive(Default)]
struct Newest(std::collections::BTreeMap<OsString, Vec<(PathBuf, Option<SystemTime>)>>);

impl Newest {
    fn offer(&mut self, path: PathBuf) {
        let Some(name) = path.file_name().map(OsString::from) else {
            return;
        };
        let written = std::fs::symlink_metadata(&path)
            .and_then(|meta| meta.modified())
            .ok();
        self.0.entry(name).or_default().push((path, written));
    }

    /// The files of the first `most` names, each name's the one written last
    /// first — of two written at once, the one offered first. First by name,
    /// so which wait for the session after is decided by their names and not
    /// by the order a directory lists them.
    fn first(self, most: usize) -> Vec<Vec<PathBuf>> {
        self.0
            .into_values()
            .take(most)
            .map(|mut files| {
                files.sort_by_key(|(_, written)| std::cmp::Reverse(*written));
                files.into_iter().map(|(path, _)| path).collect()
            })
            .collect()
    }
}

/// Whether `path` is named as [`keep_in`] names what it writes.
fn is_kept(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "json")
}

/// The regular files in `dir` named as [`keep_in`] names what it writes.
fn kept_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| is_kept(path))
        .collect()
}

/// Each file of `chosen` moved into `own` and read there: what it keeps,
/// and where.
fn move_into(own: &Path, chosen: &[Vec<PathBuf>]) -> (Vec<Unsaved>, Vec<(String, PathBuf)>) {
    chosen
        .iter()
        .filter_map(|files| move_newest(own, files))
        .map(|(edit, moved)| {
            let path = edit.path.clone();
            (edit, (path, moved))
        })
        .unzip()
}

/// The newest of one file's `files`, newest first, that holds what
/// [`keep_in`] writes, moved into `own` and read there, and where it is. Each
/// moved that does not hold it is removed, and each older one once one does;
/// `None` where none does, or where another session moved one first, whose
/// the rest then are.
fn move_newest(own: &Path, files: &[PathBuf]) -> Option<(Unsaved, PathBuf)> {
    let mut files = files.iter();
    while let Some(path) = files.next() {
        let moved = own.join(path.file_name()?);
        std::fs::rename(path, &moved).ok()?;
        match read_kept(&moved) {
            Some(edit) => {
                files.for_each(|older| {
                    let _ = std::fs::remove_file(older);
                });
                return Some((edit, moved));
            }
            None => {
                let _ = std::fs::remove_file(&moved);
            }
        }
    }
    None
}

/// What each file of `chosen` keeps, read where it is, and then every file
/// of it removed: how edits are handed on where nothing can be locked, and
/// so nothing held for a session that ends before it keeps its own.
fn read_and_remove(chosen: &[Vec<PathBuf>]) -> Vec<Unsaved> {
    chosen
        .iter()
        .filter_map(|files| {
            let edit = files.iter().find_map(|path| read_kept(path));
            for path in files {
                let _ = std::fs::remove_file(path);
            }
            edit
        })
        .collect()
}

/// The directory a session moves what it takes into.
enum Own {
    /// Made, and held by the lock on the file [`LOCK`] in it.
    Held(PathBuf, File),
    /// None made: nothing here can be locked, so none would be held.
    Unlockable,
}

/// A directory of this session's own under `dir`, readable by the operator
/// alone, and the lock on it held; or that nothing here can be locked; or
/// `None` where none could be made.
fn make_taken(dir: &Path, lock: Lock) -> Option<Own> {
    use std::os::unix::fs::DirBuilderExt as _;

    for _ in 0..ATTEMPTS {
        let own = dir.join(format!("{TAKEN}{}", unique()));
        match std::fs::DirBuilder::new().mode(0o700).create(&own) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
        match hold(&own, lock) {
            Ok(held) => return Some(Own::Held(own, held)),
            Err(Unheld::Unlockable) => {
                let _ = std::fs::remove_dir(&own);
                return Some(Own::Unlockable);
            }
            // Removed where nothing was put in it; one another session is
            // letting go of goes with that session.
            Err(Unheld::Lost) => {
                let _ = std::fs::remove_dir(&own);
            }
        }
    }
    None
}

/// Why a directory just made is not held.
enum Unheld {
    /// Nothing here can be locked.
    Unlockable,
    /// Another session starting at this moment found it before it was held,
    /// took it for one a session left, and is letting go of it.
    Lost,
}

/// The lock on the directory `own`, just made: on a file in it, made new and
/// opened for writing, since an NFS mount locks only a file open for
/// writing, which a directory never is. Looked at again once held to be the
/// file made.
fn hold(own: &Path, lock: Lock) -> Result<File, Unheld> {
    let path = own.join(LOCK);
    let held = open_lock(&path, true).map_err(|_| Unheld::Lost)?;
    match lock(&held) {
        Ok(()) if is_same(&path, &held) => Ok(held),
        Ok(()) => Err(Unheld::Lost),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Err(Unheld::Lost),
        Err(_) => {
            if is_same(&path, &held) {
                let _ = std::fs::remove_file(&path);
            }
            Err(Unheld::Unlockable)
        }
    }
}

/// How a session starting found a directory another session took into,
/// which no session still running holds.
enum Claim {
    /// Its lock file, locked by this session.
    Locked(File),
    /// Its lock file, where nothing can be locked.
    Unlockable(File),
    /// No lock file that can be opened or made in it, which nothing can
    /// hold it by.
    Missing,
}

/// How the directory `taken` stands for this session: `None` where a
/// session still running holds it, and its to take otherwise. A lock file
/// not there yet is made: the directory is one another session has just
/// made, and whichever of the two makes the file holds it.
fn claim(taken: &Path, lock: Lock) -> Option<Claim> {
    let Ok(file) = open_lock(&taken.join(LOCK), false) else {
        return Some(Claim::Missing);
    };
    match lock(&file) {
        Ok(()) => Some(Claim::Locked(file)),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => None,
        Err(_) => Some(Claim::Unlockable(file)),
    }
}

/// Removes `taken`, claimed as `claimed`, where nothing but its lock file is
/// left in it: the lock file only where it is the one this session opened.
fn let_go(taken: &Path, claimed: &Claim) {
    let lock = taken.join(LOCK);
    match claimed {
        Claim::Locked(file) | Claim::Unlockable(file) if is_same(&lock, file) => {
            let _ = std::fs::remove_file(&lock);
        }
        Claim::Locked(_) | Claim::Unlockable(_) | Claim::Missing => {}
    }
    let _ = std::fs::remove_dir(taken);
}

/// The lock file at `path`, opened for reading and writing without following
/// a link, readable by the operator alone: made where it is not there, and
/// refused where it is and `new` says it must be made.
fn open_lock(path: &Path, new: bool) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    // The flag's bits are a small positive number, so they fit an `i32`;
    // were they not to, `create_new` still refuses a link, and the directory
    // a link would have to be planted in is the operator's alone.
    let nofollow = i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits()).unwrap_or(0);
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .create_new(new)
        .mode(0o600)
        .custom_flags(nofollow)
        .open(path)
}

/// Whether `path` still names the file `held` has open.
fn is_same(path: &Path, held: &File) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    match (std::fs::symlink_metadata(path), held.metadata()) {
        (Ok(named), Ok(open)) => named.dev() == open.dev() && named.ino() == open.ino(),
        _ => false,
    }
}

/// A name no other session's directory has: this process's id, and a
/// number from the operating system's random source, which the standard
/// library's hasher is keyed from.
fn unique() -> String {
    use std::hash::{BuildHasher as _, Hasher as _};

    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    format!("{}-{:016x}", std::process::id(), hasher.finish())
}

/// What the file at `path` keeps, where it is a regular file no larger than
/// [`MOST_KEPT`] holding what [`keep_in`] writes.
fn read_kept(path: &Path) -> Option<Unsaved> {
    let Ok(Held::Bytes(bytes)) = read::up_to(path, MOST_KEPT) else {
        return None;
    };
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let path = json.get("path")?.as_str()?.to_owned();
    let text = json.get("text")?.as_str()?;
    let base = json
        .get("base")
        .and_then(serde_json::Value::as_str)
        .map(|base| Version::new(base.to_owned()));
    Some(Unsaved {
        path,
        bytes: text.as_bytes().to_vec(),
        base,
    })
}

/// `dir` and the directories above it, made where they are not, the last
/// two readable by the operator alone: what is kept is the text of their
/// files.
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let private = std::fs::Permissions::from_mode(0o700);
        if let Some(parent) = dir.parent() {
            std::fs::set_permissions(parent, private.clone())?;
        }
        std::fs::set_permissions(dir, private)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unsaved(path: &str, text: &str, base: Option<&str>) -> Unsaved {
        Unsaved {
            path: path.to_owned(),
            bytes: text.as_bytes().to_vec(),
            base: base.map(|base| Version::new(base.to_owned())),
        }
    }

    /// What a session starting in the repository rooted at `root` is handed,
    /// once it has ended keeping nothing, its own taken let go of.
    fn handed_on(base: &Path, root: &Path) -> Vec<Unsaved> {
        handed_on_locking(base, root, lock_now)
    }

    /// [`handed_on`], on a filesystem that locks as `lock` does.
    fn handed_on_locking(base: &Path, root: &Path, lock: Lock) -> Vec<Unsaved> {
        let (edits, taken) = take_from(base, root, lock);
        if let Some(taken) = taken {
            taken.release(&[]);
        }
        edits
    }

    /// Locks as an NFS mount emulates `flock`, with a byte-range lock: only
    /// a file open for writing, which a directory never is, can be locked;
    /// anything else is refused with `EBADF`.
    fn lock_as_nfs_does(file: &File) -> std::io::Result<()> {
        use rustix::fs::OFlags;

        let flags = rustix::fs::fcntl_getfl(file).map_err(std::io::Error::from)?;
        if !flags.intersects(OFlags::RDWR | OFlags::WRONLY) {
            return Err(rustix::io::Errno::BADF.into());
        }
        lock_now(file)
    }

    /// Locks as a filesystem with no locking at all does, a FUSE mount
    /// without `flock` among them.
    fn lock_nowhere(_: &File) -> std::io::Result<()> {
        Err(rustix::io::Errno::NOLCK.into())
    }

    /// What is left in the repository's directory, by name.
    fn left_in(base: &Path, root: &Path) -> Vec<String> {
        let mut left: Vec<String> = std::fs::read_dir(kept_for(base, root))
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        left.sort();
        left
    }

    /// Where a directory cannot be locked — an NFS home, whose locks need a
    /// file open for writing — a session still holds what it took, and
    /// what a session before it left, its lock file never made, is offered.
    #[test]
    fn where_a_directory_cannot_be_locked_edits_are_offered_held_and_nothing_is_left() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "mine", None)]),
            []
        );
        let leftover = kept_for(base.path(), root.path()).join(format!("{TAKEN}1-left"));
        std::fs::create_dir(&leftover).expect("a directory can be made");
        std::fs::rename(
            kept_for(base.path(), root.path()).join(format!("{}.json", name_of(b"a.rs"))),
            leftover.join(format!("{}.json", name_of(b"a.rs"))),
        )
        .expect("moved as a session before this one moved it");

        let (first, taken) = take_from(base.path(), root.path(), lock_as_nfs_does);

        assert_eq!(first, [unsaved("a.rs", "mine", None)], "offered");
        assert_eq!(
            handed_on_locking(base.path(), root.path(), lock_as_nfs_does),
            [],
            "held by the session that took it"
        );
        taken.expect("taken").release(&[]);
        assert_eq!(left_in(base.path(), root.path()), Vec::<String>::new());
    }

    /// A directory another session has just made, found before its lock
    /// file is: whichever of the two makes the lock file holds it, so the
    /// one making it cannot go on to move edits in where this one takes them.
    #[test]
    fn a_directory_found_before_its_lock_file_is_made_is_held_by_one_session_alone() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let own = base.path().join(format!("{TAKEN}1-new"));
        std::fs::create_dir(&own).expect("a directory can be made");

        let claimed = claim(&own, lock_now);

        assert!(matches!(claimed, Some(Claim::Locked(_))), "claimed");
        assert!(
            matches!(hold(&own, lock_now), Err(Unheld::Lost)),
            "held by the session that made it as well"
        );
    }

    /// Where nothing can be locked at all, edits are handed on as they were
    /// before sessions held what they took: read, and removed.
    #[test]
    fn where_nothing_can_be_locked_edits_are_offered_once_and_nothing_is_left() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "mine", None)]),
            []
        );

        assert_eq!(
            handed_on_locking(base.path(), root.path(), lock_nowhere),
            [unsaved("a.rs", "mine", None)]
        );
        assert_eq!(left_in(base.path(), root.path()), Vec::<String>::new());
        assert_eq!(
            handed_on_locking(base.path(), root.path(), lock_nowhere),
            [],
            "and once"
        );
    }

    /// A session ending as another starts: the one keeping has made the
    /// repository's directory, and the other lets go of what it took before
    /// the first writes into it.
    #[test]
    fn a_keep_under_way_as_another_session_lets_go_still_finds_its_directory() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "one", None)]),
            []
        );
        let dir = kept_for(base.path(), root.path());
        make_private_dir(&dir).expect("made");
        let dir = dir.canonicalize().expect("there");

        assert_eq!(
            handed_on(base.path(), root.path()),
            [unsaved("a.rs", "one", None)]
        );

        assert_eq!(keep_one(&dir, &unsaved("b.rs", "two", None)), Ok(()));
    }

    /// Of one file kept twice, the newer that cannot be read is no reason
    /// to lose the older.
    #[test]
    fn of_a_file_kept_twice_the_older_is_offered_where_the_newer_cannot_be_read() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "old", None)]),
            []
        );
        let (_, taken) = take_from(base.path(), root.path(), lock_now);
        drop(taken);
        // Written a moment later than what was taken, on any clock.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let newer = kept_for(base.path(), root.path()).join(format!("{}.json", name_of(b"a.rs")));
        std::fs::write(&newer, "cut off mid-wri").expect("written");

        assert_eq!(
            handed_on(base.path(), root.path()),
            [unsaved("a.rs", "old", None)]
        );
        assert_eq!(handed_on(base.path(), root.path()), []);
    }

    /// Past the most kept for one repository, each file is said not kept
    /// rather than passed over in silence.
    #[test]
    fn past_the_most_kept_the_rest_are_said_not_kept() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        let many: Vec<Unsaved> = (0..=MOST_FILES)
            .map(|n| unsaved(&format!("f{n}.rs"), "x", None))
            .collect();

        let unkept = keep_in(base.path(), root.path(), &many);

        let unkept: Vec<&str> = unkept.iter().map(|failed| failed.path.as_str()).collect();
        assert_eq!(unkept, [format!("f{MOST_FILES}.rs")]);
    }

    #[test]
    fn what_a_session_keeps_the_next_is_handed_once_byte_for_byte() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        let kept = [
            unsaved("src/a.rs", "one\r\ntwo\u{1b}[31m", Some("abc")),
            unsaved("b.txt", "", None),
        ];
        assert_eq!(keep_in(base.path(), root.path(), &kept), []);

        let mut back = handed_on(base.path(), root.path());
        back.sort_by(|one, other| one.path.cmp(&other.path));
        let mut expected = kept.to_vec();
        expected.sort_by(|one, other| one.path.cmp(&other.path));
        assert_eq!(back, expected);
        assert_eq!(handed_on(base.path(), root.path()), [], "handed on once");
    }

    /// A session that took the edits and ended without keeping its own — a
    /// panic, a kill, the power going — leaves them for the session after.
    #[test]
    fn edits_taken_by_a_session_that_never_kept_its_own_are_offered_again() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "mine", None)]),
            []
        );

        let (first, taken) = take_from(base.path(), root.path(), lock_now);
        assert_eq!(first, [unsaved("a.rs", "mine", None)]);
        // The session ends as a crash ends it: nothing kept, nothing let go.
        drop(taken);

        assert_eq!(
            handed_on(base.path(), root.path()),
            [unsaved("a.rs", "mine", None)],
            "offered again after a crash"
        );
        assert_eq!(handed_on(base.path(), root.path()), [], "and then once");
    }

    /// A session still running holds what it took: one starting beside it
    /// is not handed the same edits.
    #[test]
    fn edits_a_running_session_took_are_not_handed_to_another_starting_beside_it() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "mine", None)]),
            []
        );

        let (first, taken) = take_from(base.path(), root.path(), lock_now);
        assert_eq!(first, [unsaved("a.rs", "mine", None)]);
        assert_eq!(handed_on(base.path(), root.path()), [], "held by the first");

        taken.expect("taken").release(&[]);
        assert_eq!(
            handed_on(base.path(), root.path()),
            [],
            "let go of once kept"
        );
        assert_eq!(
            left_in(base.path(), root.path()),
            Vec::<String>::new(),
            "nothing left"
        );
    }

    /// A session that took a file's edits and kept them again, but did not
    /// live to let go of what it took, leaves both: the one it kept, written
    /// later, is handed on, and once.
    #[test]
    fn of_a_file_both_taken_and_kept_again_the_later_is_handed_on_once() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "old", None)]),
            []
        );
        let (_, taken) = take_from(base.path(), root.path(), lock_now);
        // Written a moment later than what was taken, on any clock.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "new", None)]),
            []
        );
        drop(taken);

        assert_eq!(
            handed_on(base.path(), root.path()),
            [unsaved("a.rs", "new", None)]
        );
        assert_eq!(handed_on(base.path(), root.path()), []);
    }

    /// What could not be kept again as the session ended is not let go of:
    /// the edits it was handed wait for the next session where they were.
    #[test]
    fn edits_taken_and_not_kept_again_wait_for_the_next_session() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(
                base.path(),
                root.path(),
                &[unsaved("a.rs", "one", None), unsaved("b.rs", "two", None)]
            ),
            []
        );
        let (_, taken) = take_from(base.path(), root.path(), lock_now);

        taken.expect("taken").release(&[Unkept {
            path: "a.rs".to_owned(),
            why: "the disk is full".to_owned(),
        }]);

        assert_eq!(
            handed_on(base.path(), root.path()),
            [unsaved("a.rs", "one", None)]
        );
    }

    /// A file that cannot be kept stops none after it from being kept.
    #[test]
    fn a_file_that_cannot_be_kept_leaves_the_rest_kept() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        let dir = kept_for(base.path(), root.path());
        // Where the first would be written is a directory, which no file
        // replaces.
        let blocked = dir.join(format!("{}.json", name_of(b"a.rs"))).join("x");
        std::fs::create_dir_all(&blocked).expect("a directory can be made");

        let unkept = keep_in(
            base.path(),
            root.path(),
            &[unsaved("a.rs", "lost", None), unsaved("b.rs", "kept", None)],
        );

        let unkept: Vec<&str> = unkept.iter().map(|failed| failed.path.as_str()).collect();
        assert_eq!(unkept, ["a.rs"]);
        assert_eq!(
            handed_on(base.path(), root.path()),
            [unsaved("b.rs", "kept", None)]
        );
    }

    #[test]
    fn a_session_that_keeps_nothing_leaves_what_another_session_kept() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "mine", None)]),
            []
        );
        assert_eq!(keep_in(base.path(), root.path(), &[]), []);
        assert_eq!(
            handed_on(base.path(), root.path()),
            [unsaved("a.rs", "mine", None)]
        );
        assert_eq!(
            left_in(base.path(), root.path()),
            Vec::<String>::new(),
            "taken whole"
        );
    }

    #[test]
    fn two_sessions_keeping_different_files_are_both_handed_on() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "one", None)]),
            []
        );
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("b.rs", "two", None)]),
            []
        );
        let mut back = handed_on(base.path(), root.path());
        back.sort_by(|one, other| one.path.cmp(&other.path));
        assert_eq!(
            back,
            [unsaved("a.rs", "one", None), unsaved("b.rs", "two", None)]
        );
    }

    #[test]
    fn of_one_file_kept_twice_the_session_that_ended_last_is_handed_on() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "old", None)]),
            []
        );
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "new", None)]),
            []
        );
        assert_eq!(
            handed_on(base.path(), root.path()),
            [unsaved("a.rs", "new", None)]
        );
    }

    #[test]
    fn past_the_most_the_editor_holds_the_rest_wait_for_the_session_after() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        let first: Vec<Unsaved> = (0..MOST_FILES)
            .map(|n| unsaved(&format!("a{n}.rs"), "x", None))
            .collect();
        assert_eq!(keep_in(base.path(), root.path(), &first), []);
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("b.rs", "y", None)]),
            []
        );
        let handed = handed_on(base.path(), root.path());
        assert_eq!(handed.len(), MOST_FILES);
        let rest = handed_on(base.path(), root.path());
        assert_eq!(rest.len(), 1, "nothing lost");
        assert_eq!(handed_on(base.path(), root.path()), []);
    }

    /// Which of the files kept past the most are handed on first is decided
    /// by their names, not by the order the directory happens to list them.
    #[test]
    fn past_the_most_the_files_handed_on_first_are_the_first_by_name() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        let all: Vec<Unsaved> = (0..MOST_FILES * 2)
            .map(|n| unsaved(&format!("f{n}.rs"), "x", None))
            .collect();
        let (one, other) = all.split_at(MOST_FILES);
        assert_eq!(keep_in(base.path(), root.path(), one), []);
        assert_eq!(keep_in(base.path(), root.path(), other), []);
        let mut by_name: Vec<&str> = all.iter().map(|kept| kept.path.as_str()).collect();
        by_name.sort_by_key(|path| name_of(path.as_bytes()));

        let handed: Vec<String> = handed_on(base.path(), root.path())
            .into_iter()
            .map(|kept| kept.path)
            .collect();

        assert_eq!(handed, by_name[..MOST_FILES]);
    }

    #[test]
    fn another_repositorys_edits_are_not_handed_over_and_junk_is_passed_over() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let one = tempfile::tempdir().expect("a temporary directory");
        let other = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), one.path(), &[unsaved("a.rs", "mine", None)]),
            []
        );
        assert_eq!(handed_on(base.path(), other.path()), []);

        let dir = kept_for(base.path(), one.path());
        std::fs::write(dir.join("junk.json"), "not json").expect("written");
        assert_eq!(
            handed_on(base.path(), one.path()),
            [unsaved("a.rs", "mine", None)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn what_is_kept_is_readable_by_the_operator_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        assert_eq!(
            keep_in(base.path(), root.path(), &[unsaved("a.rs", "x", None)]),
            []
        );
        let dir = kept_for(base.path(), root.path());
        let mode = std::fs::metadata(&dir).expect("there").permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
