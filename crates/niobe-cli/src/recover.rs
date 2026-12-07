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
//! regular file, no larger than [`MOST_KEPT`]. What the next session is
//! handed is taken out of the directory as it is read: that session keeps
//! again whatever it still holds unsaved when it ends.
//!
//! A keep writes the files it holds and removes nothing, since two sessions
//! can run in one repository and what one kept as it ended is still to be
//! handed on when the other ends. Of one file kept by two sessions, the
//! later keep is the one handed on: it comes from the session the operator
//! could still work in after the other had ended.

use std::path::{Path, PathBuf};

use niobe_config::read::{self, Held};
use niobe_tui::{Unsaved, Version};

/// The most of one kept file that is read back, in bytes: the most the
/// Editor opens, written as JSON, whose escapes can make a text of controls
/// six times as long.
const MOST_KEPT: u64 = 6 * crate::files::LIMIT;

/// The most files of one repository that are kept, which is the most the
/// Editor holds open.
const MOST_FILES: usize = 32;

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
/// before of the same file. Returns why anything could not be, for the
/// caller to say.
pub fn keep(root: &Path, unsaved: &[Unsaved]) -> Result<(), String> {
    let base = base().ok_or("there is no home directory to keep them in")?;
    keep_in(&base, root, unsaved)
}

/// The edits kept for the repository rooted at `root` by the session before,
/// taken out of where they were kept.
pub fn recovered(root: &Path) -> Vec<Unsaved> {
    base().map_or_else(Vec::new, |base| recovered_from(&base, root))
}

fn keep_in(base: &Path, root: &Path, unsaved: &[Unsaved]) -> Result<(), String> {
    let dir = kept_for(base, root);
    if unsaved.is_empty() {
        return Ok(());
    }
    make_private_dir(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let dir = dir
        .canonicalize()
        .map_err(|error| format!("{}: {error}", dir.display()))?;
    for kept in unsaved.iter().take(MOST_FILES) {
        let Ok(text) = std::str::from_utf8(&kept.bytes) else {
            continue;
        };
        let json = serde_json::json!({
            "path": kept.path,
            "base": kept.base.as_ref().map(Version::as_str),
            "text": text,
        });
        let name = format!("{}.json", name_of(kept.path.as_bytes()));
        niobe_config::inside::replace(
            &dir,
            Path::new(&name),
            json.to_string().as_bytes(),
            MOST_KEPT,
            |_| true,
        )
        .map_err(|error| format!("{}: {error}", kept.path))?;
    }
    Ok(())
}

fn recovered_from(base: &Path, root: &Path) -> Vec<Unsaved> {
    let dir = kept_for(base, root);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    // Sorted before the most are taken, so which wait for the session after
    // is decided by their names and not by the order the directory lists them.
    names.sort();
    let kept = names
        .iter()
        .take(MOST_FILES)
        .filter_map(|path| take(path))
        .collect();
    // Only once nothing is left in it: what is past the most handed on
    // waits for the session after.
    let _ = std::fs::remove_dir(&dir);
    kept
}

/// What the file at `path` keeps, read and then removed, so it is handed on
/// once; one that does not hold what [`keep_in`] writes is removed too.
fn take(path: &Path) -> Option<Unsaved> {
    let kept = read_kept(path);
    let _ = std::fs::remove_file(path);
    kept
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

    #[test]
    fn what_a_session_keeps_the_next_is_handed_once_byte_for_byte() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        let kept = [
            unsaved("src/a.rs", "one\r\ntwo\u{1b}[31m", Some("abc")),
            unsaved("b.txt", "", None),
        ];
        keep_in(base.path(), root.path(), &kept).expect("kept");

        let mut back = recovered_from(base.path(), root.path());
        back.sort_by(|one, other| one.path.cmp(&other.path));
        let mut expected = kept.to_vec();
        expected.sort_by(|one, other| one.path.cmp(&other.path));
        assert_eq!(back, expected);
        assert_eq!(
            recovered_from(base.path(), root.path()),
            [],
            "handed on once"
        );
    }

    #[test]
    fn a_session_that_keeps_nothing_leaves_what_another_session_kept() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        keep_in(base.path(), root.path(), &[unsaved("a.rs", "mine", None)]).expect("kept");
        keep_in(base.path(), root.path(), &[]).expect("kept");
        assert_eq!(
            recovered_from(base.path(), root.path()),
            [unsaved("a.rs", "mine", None)]
        );
        assert!(!kept_for(base.path(), root.path()).exists(), "taken whole");
    }

    #[test]
    fn two_sessions_keeping_different_files_are_both_handed_on() {
        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        keep_in(base.path(), root.path(), &[unsaved("a.rs", "one", None)]).expect("kept");
        keep_in(base.path(), root.path(), &[unsaved("b.rs", "two", None)]).expect("kept");
        let mut back = recovered_from(base.path(), root.path());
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
        keep_in(base.path(), root.path(), &[unsaved("a.rs", "old", None)]).expect("kept");
        keep_in(base.path(), root.path(), &[unsaved("a.rs", "new", None)]).expect("kept");
        assert_eq!(
            recovered_from(base.path(), root.path()),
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
        keep_in(base.path(), root.path(), &first).expect("kept");
        keep_in(base.path(), root.path(), &[unsaved("b.rs", "y", None)]).expect("kept");
        let handed = recovered_from(base.path(), root.path());
        assert_eq!(handed.len(), MOST_FILES);
        let rest = recovered_from(base.path(), root.path());
        assert_eq!(rest.len(), 1, "nothing lost");
        assert_eq!(recovered_from(base.path(), root.path()), []);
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
        keep_in(base.path(), root.path(), one).expect("kept");
        keep_in(base.path(), root.path(), other).expect("kept");
        let mut by_name: Vec<&str> = all.iter().map(|kept| kept.path.as_str()).collect();
        by_name.sort_by_key(|path| name_of(path.as_bytes()));

        let handed: Vec<String> = recovered_from(base.path(), root.path())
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
        keep_in(base.path(), one.path(), &[unsaved("a.rs", "mine", None)]).expect("kept");
        assert_eq!(recovered_from(base.path(), other.path()), []);

        let dir = kept_for(base.path(), one.path());
        std::fs::write(dir.join("junk.json"), "not json").expect("written");
        assert_eq!(
            recovered_from(base.path(), one.path()),
            [unsaved("a.rs", "mine", None)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn what_is_kept_is_readable_by_the_operator_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        let base = tempfile::tempdir().expect("a temporary directory");
        let root = tempfile::tempdir().expect("a temporary directory");
        keep_in(base.path(), root.path(), &[unsaved("a.rs", "x", None)]).expect("kept");
        let dir = kept_for(base.path(), root.path());
        let mode = std::fs::metadata(&dir).expect("there").permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
