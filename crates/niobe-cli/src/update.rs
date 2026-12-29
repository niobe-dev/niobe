// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Niobe updating itself to its newest release.
//!
//! The binary starts no program that reaches the network for it: install.sh
//! leaves `niobe-update` beside niobe, a POSIX script that reads which
//! release is the newest and installs it with that release's own install.sh,
//! the archive checked against its published SHA-256, and niobe runs it by
//! its path. A niobe installed any other way has nothing beside it to update
//! it: Homebrew updates its own with `brew upgrade niobe`, which `niobe
//! update` names, and one built from source is left as it is.
//!
//! As a shell opens, where the user's own config leaves `[update] auto` on and
//! [`NO_UPDATE`] is not set, the newest release is asked for at most once a
//! day, on a thread of its own, and installed where it is newer than this
//! binary: renamed over the binary on disk, so the session running keeps the
//! copy it started from and the next start runs the new one, which the
//! session is told as a notice. A release that could not be asked for —
//! no network, say — is tried again the next day and says nothing.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, SystemTime};

use crate::flight::{Flight, Grounding, asked, last_line};
use crate::reaper::Reaper;

/// The updater install.sh leaves beside niobe.
pub(crate) const UPDATER: &str = "niobe-update";

/// The variable that, set to anything, keeps a shell from asking for the
/// newest release: what a CI job or a scripted run sets.
pub(crate) const NO_UPDATE: &str = "NIOBE_NO_UPDATE";

/// The file beside the user's config whose modification time says when the
/// newest release was last asked for.
const STAMP: &str = "update-checked";

/// How long after one ask the next is due.
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// How long the updater may take to say which release is the newest: a
/// redirect and a file of a few bytes.
const ASKING: Duration = Duration::from_secs(30);

/// How long the updater may take to install it: two archives of a few
/// mebibytes, on a slow line.
const INSTALLING: Duration = Duration::from_secs(10 * 60);

/// The most of what the updater prints that is read: a version.
const PRINTED: u64 = 1024;

/// The most of what the updater says on its standard error that is read,
/// the installer's lines among it; only its last line is shown.
const SAID: u64 = 64 * 1024;

/// How this niobe was installed, which decides what updates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Installed {
    /// By install.sh, which left its updater at this path.
    ByInstaller(PathBuf),
    /// By Homebrew, which updates it with `brew upgrade niobe`.
    ByHomebrew,
    /// Some other way — built from source, `cargo install` — with nothing
    /// beside it to update it.
    Otherwise,
}

/// How the niobe binary at `binary`, its links followed, was installed: by
/// Homebrew where it is in a keg of its `Cellar`, by install.sh where the
/// updater is beside it as a regular file, and otherwise some other way.
pub(crate) fn installed(binary: &Path) -> Installed {
    let parts: Vec<_> = binary.components().map(|part| part.as_os_str()).collect();
    if parts
        .windows(2)
        .any(|pair| pair[0] == "Cellar" && pair[1] == niobe_core::APP_NAME)
    {
        return Installed::ByHomebrew;
    }
    let Some(updater) = binary.parent().map(|dir| dir.join(UPDATER)) else {
        return Installed::Otherwise;
    };
    match std::fs::symlink_metadata(&updater) {
        Ok(found) if found.is_file() => Installed::ByInstaller(updater),
        Ok(_) | Err(_) => Installed::Otherwise,
    }
}

/// This process's binary, its links followed, as Homebrew's are into the
/// `Cellar`; `None` where the system cannot say.
pub(crate) fn this_binary() -> Option<PathBuf> {
    std::env::current_exe().and_then(std::fs::canonicalize).ok()
}

/// A release's version, `major.minor.patch`, ordered as releases are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Version([u32; 3]);

impl Version {
    /// The version `text` names — `v1.2.3` as a release is tagged, or
    /// `1.2.3` — or `None` where it is anything else, a pre-release among
    /// it.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts = text.split('.');
        let mut version = [0; 3];
        for slot in &mut version {
            let part = parts.next()?;
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            *slot = part.parse().ok()?;
        }
        parts.next().is_none().then_some(Self(version))
    }

    /// The version of this binary.
    pub(crate) fn this() -> Option<Self> {
        Self::parse(niobe_core::VERSION)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

/// Whether the newest release is due to be asked for at `now`: the stamp at
/// `stamp` was not touched in the last [`EVERY`], or cannot be read, or was
/// touched at a time still to come, as a clock set back leaves it.
fn due(stamp: &Path, now: SystemTime) -> bool {
    match std::fs::metadata(stamp).and_then(|found| found.modified()) {
        Ok(at) => now.duration_since(at).map_or(true, |since| since >= EVERY),
        Err(_) => true,
    }
}

/// Touches the stamp at `stamp`, making the directory it is in where there
/// is none: only where nothing is there or a regular file is, since opening
/// a FIFO someone left there to be written would wait for a reader.
fn touch(stamp: &Path) {
    if let Ok(found) = std::fs::symlink_metadata(stamp)
        && !found.is_file()
    {
        return;
    }
    if let Some(dir) = stamp.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Not written is asked for again at the next start, which is all it costs.
    let _ = std::fs::write(stamp, b"");
}

/// The stamp beside the user's config, from the values of `XDG_CONFIG_HOME`
/// and `HOME`.
fn stamp_path() -> Option<PathBuf> {
    crate::config::user_file(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
        STAMP,
    )
}

/// What the updater at `updater` says the newest release is, given until
/// `deadline` to say it.
fn newest(updater: &Path, flight: &Mutex<Flight>, deadline: Duration) -> Result<Version, String> {
    let mut command = crate::program::command(updater);
    command.arg("latest");
    let answered = asked(&mut command, flight, (UPDATER, deadline), (PRINTED, SAID))?;
    if !answered.status.success() {
        return Err(last_line(&answered.said)
            .unwrap_or_else(|| format!("{UPDATER} failed: {}", answered.status)));
    }
    let printed = String::from_utf8_lossy(&answered.printed);
    Version::parse(printed.trim_end()).ok_or_else(|| format!("{UPDATER} named no version"))
}

/// Has the updater at `updater` install the newest release, given until
/// `deadline` to.
fn install(updater: &Path, flight: &Mutex<Flight>, deadline: Duration) -> Result<(), String> {
    let mut command = crate::program::command(updater);
    command.arg("install");
    let answered = asked(&mut command, flight, (UPDATER, deadline), (PRINTED, SAID))?;
    match answered.status.success() {
        true => Ok(()),
        false => Err(last_line(&answered.said)
            .unwrap_or_else(|| format!("{UPDATER} failed: {}", answered.status))),
    }
}

/// What the session is told of asking the updater at `updater` for a release
/// newer than `this` and installing it: nothing where none could be asked
/// for or none is newer, and otherwise that it was installed or why not.
fn checked(
    updater: &Path,
    this: Version,
    flight: &Mutex<Flight>,
    (asking, installing): (Duration, Duration),
) -> Option<String> {
    let newest = newest(updater, flight, asking).ok()?;
    if newest <= this {
        return None;
    }
    Some(match install(updater, flight, installing) {
        Ok(()) => format!(
            "niobe {newest} is installed; the next start runs it, and this session goes on with {this}."
        ),
        Err(why) => {
            format!(
                "niobe {newest} is out, but it could not be installed: {why}. `niobe update` tries again."
            )
        }
    })
}

/// The shell's side of updating: what the thread that updates niobe has to
/// tell the session, and what ends its updater as the session ends.
#[derive(Debug)]
pub(crate) struct Background {
    said: Option<Receiver<String>>,
    _grounding: Option<Grounding>,
}

impl Background {
    /// Nothing updating.
    fn idle() -> Self {
        Self {
            said: None,
            _grounding: None,
        }
    }
}

impl niobe_tui::Updates for Background {
    fn said(&mut self) -> Option<String> {
        self.said.as_ref()?.try_recv().ok()
    }
}

/// Starts asking for a newer release, where `auto` — the user's config —
/// and the environment allow it, this niobe was installed by install.sh and
/// the last ask was a day ago or more; the updater's groups told to
/// `reaper`.
pub(crate) fn start(auto: bool, reaper: Option<&Reaper>) -> Background {
    if !auto || std::env::var_os(NO_UPDATE).is_some_and(|set| !set.is_empty()) {
        return Background::idle();
    }
    let (Some(binary), Some(this), Some(stamp)) = (this_binary(), Version::this(), stamp_path())
    else {
        return Background::idle();
    };
    let Installed::ByInstaller(updater) = installed(&binary) else {
        return Background::idle();
    };
    if !due(&stamp, SystemTime::now()) {
        return Background::idle();
    }
    // Touched as the ask starts, so that two shells opened together ask once,
    // and a day without the network asks once.
    touch(&stamp);
    let (flight, grounding) = Flight::telling(reaper);
    let (tell, said) = channel();
    std::thread::spawn(move || {
        if let Some(message) = checked(&updater, this, &flight, (ASKING, INSTALLING)) {
            let _ = tell.send(message);
        }
    });
    Background {
        said: Some(said),
        _grounding: Some(grounding),
    }
}

/// `niobe update`: asks for the newest release and installs it where it is
/// newer, the installer saying what it does on the terminal, and hands back
/// what to print once it is done.
pub(crate) fn by_hand() -> Result<String, String> {
    let binary = this_binary().ok_or("cannot tell where this niobe binary is")?;
    let this = Version::this().ok_or("this niobe names no release version")?;
    match installed(&binary) {
        Installed::ByHomebrew => Ok(format!(
            "niobe {this} was installed by Homebrew, which updates it: brew upgrade niobe"
        )),
        Installed::Otherwise => Err(format!(
            "{} was not installed by install.sh, so nothing beside it updates it; \
             install it with:\n  curl -fsSL https://github.com/niobe-dev/niobe/releases/latest/download/install.sh | sh",
            binary.display()
        )),
        Installed::ByInstaller(updater) => {
            if let Some(stamp) = stamp_path() {
                touch(&stamp);
            }
            let newest = newest_on_the_terminal(&updater)?;
            if newest <= this {
                return Ok(format!("niobe {this} is the newest release"));
            }
            install_on_the_terminal(&updater)?;
            Ok(format!(
                "niobe {newest} is installed at {}; the next start runs it",
                binary.display()
            ))
        }
    }
}

/// What the updater at `updater` says the newest release is, asked in the
/// operator's foreground, so that Ctrl+C ends it with niobe.
fn newest_on_the_terminal(updater: &Path) -> Result<Version, String> {
    let output = crate::program::command(updater)
        .arg("latest")
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", updater.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{UPDATER} could not say which release is the newest"
        ));
    }
    let printed = String::from_utf8_lossy(&output.stdout);
    Version::parse(printed.trim_end()).ok_or_else(|| format!("{UPDATER} named no version"))
}

/// Has the updater at `updater` install the newest release in the
/// operator's foreground, saying what it does on the terminal.
fn install_on_the_terminal(updater: &Path) -> Result<(), String> {
    let status = crate::program::command(updater)
        .arg("install")
        .stdin(Stdio::null())
        .status()
        .map_err(|e| format!("cannot run {}: {e}", updater.display()))?;
    match status.success() {
        true => Ok(()),
        false => Err(format!("{UPDATER} could not install the newest release")),
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_version_is_read_as_a_release_is_tagged_and_ordered_as_releases_are() {
        assert_eq!(Version::parse("v0.35.0"), Some(Version([0, 35, 0])));
        assert_eq!(Version::parse("0.35.0"), Some(Version([0, 35, 0])));
        for refused in [
            "",
            "v",
            "0.35",
            "0.35.0.1",
            "0.35.0-rc1",
            "v0..1",
            "0.3a.0",
            "+1.2.3",
            "1.2.3\n",
        ] {
            assert_eq!(Version::parse(refused), None, "{refused:?} was read");
        }
        assert!(Version::parse("0.10.0") > Version::parse("0.9.9"));
        assert!(Version::parse("1.0.0") > Version::parse("0.99.99"));
        assert_eq!(
            Version::parse("v12.3.45").map(|v| v.to_string()).as_deref(),
            Some("12.3.45")
        );
        assert!(Version::this().is_some(), "the workspace names no version");
    }

    #[test]
    fn a_niobe_in_a_homebrew_keg_is_homebrews_to_update() {
        assert_eq!(
            installed(Path::new("/opt/homebrew/Cellar/niobe/0.34.1/bin/niobe")),
            Installed::ByHomebrew
        );
    }

    #[test]
    fn a_niobe_with_the_updater_beside_it_was_installed_by_the_installer() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let binary = dir.path().join("niobe");
        assert_eq!(installed(&binary), Installed::Otherwise);

        std::fs::write(dir.path().join(UPDATER), "#!/bin/sh\n").expect("the directory is writable");

        assert_eq!(
            installed(&binary),
            Installed::ByInstaller(dir.path().join(UPDATER))
        );
    }

    #[test]
    fn an_updater_that_is_a_link_or_a_directory_is_none() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::write(&elsewhere, "#!/bin/sh\n").expect("the directory is writable");
        let linked = dir.path().join("linked");
        std::fs::create_dir(&linked).expect("the directory is writable");
        std::os::unix::fs::symlink(&elsewhere, linked.join(UPDATER)).expect("a link can be made");
        let held = dir.path().join("held");
        std::fs::create_dir_all(held.join(UPDATER)).expect("the directory is writable");

        assert_eq!(installed(&linked.join("niobe")), Installed::Otherwise);
        assert_eq!(installed(&held.join("niobe")), Installed::Otherwise);
    }

    #[test]
    fn the_newest_release_is_due_a_day_after_it_was_last_asked_for() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let stamp = dir.path().join("config/niobe").join(STAMP);
        let now = SystemTime::now();
        assert!(due(&stamp, now), "never asked for, and not due");

        touch(&stamp);

        assert!(!due(&stamp, now + Duration::from_secs(60)));
        assert!(due(&stamp, now + EVERY + Duration::from_secs(60)));
        assert!(
            due(&stamp, now - Duration::from_secs(3600)),
            "a stamp from the future, as a clock set back leaves one, holds the ask off"
        );
    }

    #[test]
    fn a_stamp_that_is_not_a_regular_file_is_left_alone() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let stamp = dir.path().join(STAMP);
        std::fs::create_dir(&stamp).expect("the directory is writable");

        touch(&stamp);

        assert!(stamp.is_dir());
    }

    /// A stand-in updater in `dir` that answers `latest` with `latest` and
    /// `install` with `install`, each a line of `sh`.
    fn updater(dir: &Path, (latest, install): (&str, &str)) -> PathBuf {
        let path = dir.join(UPDATER);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\ncase \"$1\" in\n  latest) {latest} ;;\n  install) {install} ;;\nesac\n"
            ),
        )
        .expect("the directory is writable");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in was just written");
        path
    }

    const QUICK: (Duration, Duration) = (Duration::from_secs(20), Duration::from_secs(20));

    fn checked_with(updater: &Path, this: &str, deadlines: (Duration, Duration)) -> Option<String> {
        let (flight, _grounding) = Flight::telling(None);
        let this = Version::parse(this).expect("the test names a version");
        checked(updater, this, &flight, deadlines)
    }

    #[test]
    fn a_newer_release_is_installed_and_the_session_told_the_next_start_runs_it() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let installed = dir.path().join("installed");
        let updater = updater(
            dir.path(),
            ("echo v9.9.10", &format!("touch '{}'", installed.display())),
        );

        let said = checked_with(&updater, "9.9.9", QUICK);

        assert!(installed.exists(), "the updater was not asked to install");
        assert_eq!(
            said.as_deref(),
            Some(
                "niobe 9.9.10 is installed; the next start runs it, and this session goes on with 9.9.9."
            )
        );
    }

    #[test]
    fn a_release_no_newer_than_this_one_is_not_installed_and_says_nothing() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let installed = dir.path().join("installed");
        let install = format!("touch '{}'", installed.display());
        for newest in ["v9.9.9", "v9.9.8"] {
            let updater = updater(dir.path(), (&format!("echo {newest}"), &install));

            assert_eq!(checked_with(&updater, "9.9.9", QUICK), None);
        }
        assert!(!installed.exists(), "the updater was asked to install");
    }

    #[test]
    fn a_newest_release_that_cannot_be_asked_for_says_nothing() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        for latest in ["echo 'no network' >&2; exit 1", "echo nine", "sleep 30"] {
            let updater = updater(dir.path(), (latest, "exit 0"));

            assert_eq!(
                checked_with(
                    &updater,
                    "9.9.9",
                    (Duration::from_millis(500), Duration::from_secs(20))
                ),
                None,
                "{latest}"
            );
        }
    }

    #[test]
    fn an_install_that_fails_says_why_and_what_tries_again() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let updater = updater(
            dir.path(),
            (
                "echo v9.9.10",
                "echo 'downloading' >&2; echo 'error: curl could not download it' >&2; exit 1",
            ),
        );

        let said = checked_with(&updater, "9.9.9", QUICK);

        assert_eq!(
            said.as_deref(),
            Some(
                "niobe 9.9.10 is out, but it could not be installed: error: curl could not download it. `niobe update` tries again."
            )
        );
    }

    #[test]
    fn an_install_past_its_deadline_is_ended_and_says_so() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let updater = updater(dir.path(), ("echo v9.9.10", "sleep 30"));

        let said = checked_with(
            &updater,
            "9.9.9",
            (Duration::from_secs(20), Duration::from_secs(1)),
        );

        assert_eq!(
            said.as_deref(),
            Some(
                "niobe 9.9.10 is out, but it could not be installed: niobe-update did not answer in 1 s. `niobe update` tries again."
            )
        );
    }
}
