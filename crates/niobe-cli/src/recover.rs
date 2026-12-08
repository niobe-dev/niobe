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
//! of that session's own beside them, which it holds locked while it runs
//! ([`Taken`]) and lets go of only once it has kept again whatever it still
//! holds unsaved as it ends. A session that ends any other way — a panic, an
//! error before its first frame, a kill, the power going — leaves them
//! there, its lock let go of by the kernel, and the session after takes them
//! as it would have from the session before. A move is a rename, so two
//! sessions starting at once are never both handed one file.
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
    /// The lock on `dir`, which tells a session starting meanwhile that this
    /// one still runs; let go of with it, or by the kernel as the process
    /// ends however it ends.
    _held: File,
}

impl Taken {
    /// Lets go of what was taken, now that the session has kept what it
    /// still held unsaved: each file but those `unkept` names — whose edits
    /// are kept nowhere newer, and wait for the next session where they
    /// were — and the directories once empty.
    pub fn release(self, unkept: &[Unkept]) {
        for (path, file) in &self.files {
            if !unkept.iter().any(|failed| failed.path == *path) {
                // One that cannot be removed is offered again, which the
                // operator can discard; nothing is lost.
                let _ = std::fs::remove_file(file);
            }
        }
        let _ = std::fs::remove_dir(&self.dir);
        if let Some(repository) = self.dir.parent() {
            let _ = std::fs::remove_dir(repository);
        }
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
    base().map_or_else(|| (Vec::new(), None), |base| take_from(&base, root))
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
    unsaved
        .iter()
        .take(MOST_FILES)
        .filter_map(|kept| {
            keep_one(&dir, kept).err().map(|why| Unkept {
                path: kept.path.clone(),
                why,
            })
        })
        .collect()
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

fn take_from(base: &Path, root: &Path) -> (Vec<Unsaved>, Option<Taken>) {
    let dir = kept_for(base, root);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return (Vec::new(), None);
    };
    let mut kept = Vec::new();
    let mut taken_before = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_file() && is_kept(&entry.path()) {
            kept.push(entry.path());
        } else if kind.is_dir() && entry.file_name().to_string_lossy().starts_with(TAKEN) {
            taken_before.push(entry.path());
        }
    }
    // What a session took is the next one's only where no session holds it:
    // one that did ended without keeping, and the kernel let go of its lock.
    let left: Vec<(PathBuf, File)> = taken_before
        .into_iter()
        .filter_map(|taken| hold(&taken).map(|held| (taken, held)))
        .collect();
    let mut newest = Newest::default();
    kept.into_iter().for_each(|path| newest.offer(path));
    for (taken, _) in &left {
        kept_files(taken)
            .into_iter()
            .for_each(|path| newest.offer(path));
    }
    // Sorted by name before the most are taken, so which wait for the session
    // after is decided by their names and not by the order a directory lists
    // them.
    let chosen: Vec<PathBuf> = newest.0.into_values().map(|(path, _)| path).collect();
    let chosen = chosen.get(..MOST_FILES).unwrap_or(&chosen);
    let own = if chosen.is_empty() {
        None
    } else {
        make_taken(&dir)
    };
    let (edits, files) = own.as_ref().map_or_else(
        || (Vec::new(), Vec::new()),
        |(own, _)| move_into(own, chosen),
    );
    // Only once nothing is left in each: what is past the most handed on
    // waits for the session after.
    for (taken, _) in &left {
        let _ = std::fs::remove_dir(taken);
    }
    drop(left);
    let _ = std::fs::remove_dir(&dir);
    let taken = own.map(|(dir, held)| Taken {
        dir,
        files,
        _held: held,
    });
    (edits, taken)
}

/// Of the files kept, by their names, the one written last of each name;
/// each older one is removed as a newer one is found, since a later keep of
/// the same file replaces it.
#[derive(Default)]
struct Newest(std::collections::BTreeMap<OsString, (PathBuf, Option<SystemTime>)>);

impl Newest {
    fn offer(&mut self, path: PathBuf) {
        let Some(name) = path.file_name().map(OsString::from) else {
            return;
        };
        let written = std::fs::symlink_metadata(&path)
            .and_then(|meta| meta.modified())
            .ok();
        match self.0.get_mut(&name) {
            None => {
                self.0.insert(name, (path, written));
            }
            Some(older) if older.1 < written => {
                let replaced = std::mem::replace(older, (path, written));
                let _ = std::fs::remove_file(replaced.0);
            }
            Some(_) => {
                let _ = std::fs::remove_file(path);
            }
        }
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

/// Each of `chosen` moved into `own` and read there: what it keeps, and
/// where. One another session moved first is passed over, and one that
/// does not hold what [`keep_in`] writes is removed.
fn move_into(own: &Path, chosen: &[PathBuf]) -> (Vec<Unsaved>, Vec<(String, PathBuf)>) {
    let mut edits = Vec::new();
    let mut files = Vec::new();
    for path in chosen {
        let Some(name) = path.file_name() else {
            continue;
        };
        let moved = own.join(name);
        if std::fs::rename(path, &moved).is_err() {
            continue;
        }
        match read_kept(&moved) {
            Some(edit) => {
                files.push((edit.path.clone(), moved));
                edits.push(edit);
            }
            None => {
                let _ = std::fs::remove_file(&moved);
            }
        }
    }
    (edits, files)
}

/// A directory of this session's own under `dir`, readable by the operator
/// alone, and the lock on it held; or `None` where none could be made.
fn make_taken(dir: &Path) -> Option<(PathBuf, File)> {
    use std::os::unix::fs::DirBuilderExt as _;

    for _ in 0..ATTEMPTS {
        let own = dir.join(format!("{TAKEN}{}", unique()));
        match std::fs::DirBuilder::new().mode(0o700).create(&own) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
        // Another session starting at this moment can find it before it is
        // held, take it for one a session left, and remove it: held, it is
        // looked at again to be the one made.
        if let Some(held) = hold(&own)
            && is_same(&own, &held)
        {
            return Some((own, held));
        }
    }
    None
}

/// The lock on the directory `dir`, taken without waiting; `None` where
/// another session holds it or it cannot be opened.
fn hold(dir: &Path) -> Option<File> {
    use rustix::fs::{FlockOperation, flock};

    let held = File::open(dir).ok()?;
    flock(&held, FlockOperation::NonBlockingLockExclusive).ok()?;
    Some(held)
}

/// Whether `path` still names the directory `held` has open.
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
        let (edits, taken) = take_from(base, root);
        if let Some(taken) = taken {
            taken.release(&[]);
        }
        edits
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

        let (first, taken) = take_from(base.path(), root.path());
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

        let (first, taken) = take_from(base.path(), root.path());
        assert_eq!(first, [unsaved("a.rs", "mine", None)]);
        assert_eq!(handed_on(base.path(), root.path()), [], "held by the first");

        taken.expect("taken").release(&[]);
        assert_eq!(
            handed_on(base.path(), root.path()),
            [],
            "let go of once kept"
        );
        assert!(!kept_for(base.path(), root.path()).exists(), "nothing left");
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
        let (_, taken) = take_from(base.path(), root.path());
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
        let (_, taken) = take_from(base.path(), root.path());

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
        assert!(!kept_for(base.path(), root.path()).exists(), "taken whole");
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
