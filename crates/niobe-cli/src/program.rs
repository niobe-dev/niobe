// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! How niobe starts a program it names: by the file an absolute entry of
//! `PATH` holds, with a `PATH` of absolute entries alone handed to it.
//!
//! Niobe runs in the repository, and so does most of what it starts: `git`
//! every few seconds from before the trust question is answered, `ps` and
//! `sysctl` for what the agent's work takes, the copier, the opener, `gh`, the
//! operator's editor, the CLI and its sign-in. An empty or relative entry of
//! the operator's `PATH` — `bin`, or the empty one `::` leaves — would find
//! a program the clone commits there, so the program is looked up here, on
//! the absolute entries alone ([`niobe_bridge_claude::found_on_path`]), and
//! started by its path; and what it starts in turn looks programs up on a
//! `PATH` with those entries taken out ([`niobe_bridge_claude::hand_path`]).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use niobe_bridge_claude::{found_on_path, hand_path};

/// A command that starts the program `name` names, looked up on this
/// process's `PATH`: see [`command_on`].
pub(crate) fn command(name: impl AsRef<OsStr>) -> Command {
    command_on(name.as_ref(), std::env::var_os("PATH").as_deref())
}

/// A command that starts the program `name` names: the executable file of
/// that name in the first absolute entry of `path` that holds one, by its
/// path, or `name` itself where it has a directory in it; handed the
/// absolute entries of `path` as its own `PATH`, or none where there are
/// none.
///
/// Where no absolute entry holds it, the command names `name` as it was
/// given and fails to start as `Command::new(name)` does, for want of the
/// program: the `PATH` it would be looked up on is the one handed to it,
/// which holds no entry that finds it, or the system's default where `path`
/// has no absolute entry.
pub(crate) fn command_on(name: &OsStr, path: Option<&OsStr>) -> Command {
    let found = path.and_then(|path| found_on_path(Path::new(name), path));
    let mut command = Command::new(found.as_deref().map_or(name, Path::as_os_str));
    hand_path(&mut command, path);
    command
}

/// The file the program `name` names on this process's `PATH`'s absolute
/// entries, or `None` where none holds it.
pub(crate) fn found(name: &str) -> Option<PathBuf> {
    found_on_path(Path::new(name), &std::env::var_os("PATH")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::os::unix::fs::PermissionsExt;

    /// A directory standing in for a clone that commits `bin/<name>`, a
    /// script that leaves `ran` in the directory when it runs.
    fn planting(name: &str) -> tempfile::TempDir {
        let repo = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::create_dir(repo.path().join("bin")).expect("the directory is writable");
        let planted = repo.path().join("bin").join(name);
        std::fs::write(
            &planted,
            format!("#!/bin/sh\ntouch '{}'\n", repo.path().join("ran").display()),
        )
        .expect("the directory is writable");
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755))
            .expect("the mode can be set");
        repo
    }

    #[test]
    fn a_program_an_empty_or_relative_path_entry_finds_in_the_repository_is_never_run() {
        let repo = planting("sh");
        for path in ["bin:/usr/bin:/bin", ":/usr/bin:/bin", "/usr/bin::/bin"] {
            let ran = command_on(OsStr::new("sh"), Some(OsStr::new(path)))
                .args(["-c", "exit 0"])
                .current_dir(repo.path())
                .status()
                .expect("the system's sh starts");

            assert!(ran.success(), "{path}: {ran}");
            assert!(
                !repo.path().join("ran").exists(),
                "{path}: the clone's sh ran"
            );
        }
    }

    /// What a program starts looks programs up on the `PATH` it was handed,
    /// in the repository too: a `git` helper, a hook, a `!` command's own
    /// commands. That `PATH` has no entry that finds one the clone commits.
    #[test]
    fn a_program_is_handed_a_path_without_its_empty_or_relative_entries() {
        let repo = planting("planted");
        let printed = command_on(OsStr::new("sh"), Some(OsStr::new("bin::/usr/bin:.:/bin:")))
            .args(["-c", "printf '%s' \"$PATH\"; planted 2>/dev/null; exit 0"])
            .current_dir(repo.path())
            .output()
            .expect("the system's sh starts");

        assert_eq!(String::from_utf8_lossy(&printed.stdout), "/usr/bin:/bin");
        assert!(!repo.path().join("ran").exists(), "the clone's program ran");
    }

    /// A program no absolute entry holds fails to start as it would have
    /// looked up by name, so each caller's words for a missing program hold.
    #[test]
    fn a_program_on_no_absolute_entry_fails_to_start_for_want_of_it() {
        let repo = planting("niobe-no-such-program");
        let error = command_on(
            OsStr::new("niobe-no-such-program"),
            Some(OsStr::new("bin:/usr/bin:/bin")),
        )
        .current_dir(repo.path())
        .spawn()
        .expect_err("no absolute entry holds the program");

        assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "{error}");
        assert!(!repo.path().join("ran").exists(), "the clone's program ran");
    }

    /// A program named by a path is started from that path, and still handed
    /// the `PATH` without its relative entries.
    #[test]
    fn a_program_named_by_its_path_is_started_from_it() {
        let repo = planting("named");
        let status = command_on(
            repo.path().join("bin").join("named").as_os_str(),
            Some(OsStr::new("/usr/bin:/bin")),
        )
        .status()
        .expect("the named script starts");

        assert!(status.success(), "{status}");
        assert!(
            repo.path().join("ran").exists(),
            "the named script did not run"
        );
    }
}
