// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A child that leads a process group of its own, seen to end without being
//! reaped, and ended with what is left of its group before it is.
//!
//! A child that has ended is a zombie until it is reaped, and holds its
//! number, and the number of the group it leads, until then. Once it is
//! reaped and its group empties, either number can be given to any new
//! process, which can lead a group of its own; a group killed by that number
//! afterwards could be someone else's. So whatever is left of the group is
//! ended first, while the number is still the child's, and the child reaped
//! after.
//!
//! One kill does not always reach everything, on macOS at least: in a
//! group of a few hundred processes whose leader was forking, or waiting
//! on one of them, a member was left alive by the SIGKILL sent to the
//! group, and ran on, handed to `launchd`, still in it. So once the child
//! is reaped the group is looked at
//! and killed again, each time straight after a look found someone in it:
//! a group's id is not given to a new process while anyone is left in it,
//! so a group seen occupied is still the child's, and one seen empty is
//! never signalled again.

use std::io;
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

/// How long what escaped the group's first kill is looked for and killed
/// once the child is reaped. A process killed is gone within milliseconds,
/// once whoever it was handed to reaps it; this bounds a group whose kills
/// keep missing a member, which none measured did twice.
const ESCAPED: Duration = Duration::from_millis(500);

/// How long between two looks at whether anyone is left in the group.
const LOOK: Duration = Duration::from_millis(5);

/// Starts what `command` starts at the head of a process group of its own,
/// so that [`end_and_reap`] ends what it leaves running with it and nothing
/// else.
#[cfg(unix)]
pub(crate) fn own_group(command: &mut Command) {
    std::os::unix::process::CommandExt::process_group(command, 0);
}

#[cfg(not(unix))]
pub(crate) fn own_group(_command: &mut Command) {}

/// Whether `child` has ended, looked at without reaping it: a zombie keeps
/// its number, and the number of the group it leads, its own.
#[cfg(unix)]
pub(crate) fn has_ended(child: &mut Child) -> io::Result<bool> {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    let seen = waitid(WaitId::Pid(Pid::from_child(child)), options).map_err(io::Error::from)?;
    Ok(seen.is_some())
}

/// Whether `child` has ended. A handle, not a number, names it here, so
/// nothing can be another process's for its having been reaped.
#[cfg(not(unix))]
pub(crate) fn has_ended(child: &mut Child) -> io::Result<bool> {
    Ok(child.try_wait()?.is_some())
}

/// Ends what is left of the group `child` leads, and `child` itself where it
/// has not ended, then reaps it — in that order, since until it is reaped
/// neither number can be another process's — and then ends what the kill
/// of the group did not reach.
pub(crate) fn end_and_reap(child: &mut Child) -> io::Result<ExitStatus> {
    end_group(child);
    // Not yet reaped, which is all `kill` signals: an ended `child` is a
    // zombie, which a signal does nothing to.
    let _ = child.kill();
    let status = child.wait();
    end_what_escaped(child.id(), Instant::now() + ESCAPED);
    status
}

/// Kills whatever is still in the group `leader` led, now that it has been
/// reaped, until the group is seen empty or `until` has passed: each signal
/// sent straight after a look found someone there, for the reason the
/// module gives.
#[cfg(unix)]
fn end_what_escaped(leader: u32, until: Instant) {
    let Some(group) = i32::try_from(leader)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return;
    };
    while rustix::process::test_kill_process_group(group).is_ok() {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        if Instant::now() >= until {
            return;
        }
        std::thread::sleep(LOOK);
    }
}

#[cfg(not(unix))]
fn end_what_escaped(_leader: u32, _until: Instant) {}

/// Kills what is left of the process group `child` leads, which it was
/// started at the head of, while `child` is not yet reaped. A group that is
/// empty is what was wanted.
#[cfg(unix)]
fn end_group(child: &Child) {
    let group = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    if let Some(group) = group {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
}

#[cfg(not(unix))]
fn end_group(_child: &Child) {}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;

    use std::os::unix::process::CommandExt as _;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// How long a test waits for a `sh` to start and end, which a loaded
    /// machine can take seconds over.
    const PATIENCE: Duration = Duration::from_secs(60);

    /// A shell line, deaf to SIGTERM, that fills a group with three hundred
    /// `sleep`s started in the background, writes `built` once they are,
    /// and then starts one more at a time without end, each sent SIGTERM,
    /// which it ignores, and waited on: what one kill of the group failed
    /// to reach every member of on macOS, measured, one `sleep` left alive
    /// in every run with three hundred and in three of ten with a hundred,
    /// where a quiet group of three hundred, or one of a few processes
    /// shaped alike, lost none. Bounded, since an endless loop of `sleep`s in
    /// the background fills the user's process table within a grace of two
    /// seconds, which every other test on the machine then fails to start a
    /// program for.
    pub(crate) fn crowded_group(built: &Path) -> String {
        format!(
            "trap '' TERM; i=0; while [ $i -lt 300 ]; do /bin/sleep 60 & i=$((i+1)); done; \
             : > '{}'; while :; do /bin/sleep 60 & kill $!; wait $!; done",
            built.display()
        )
    }

    /// Waits until the line [`crowded_group`] runs has written `built`.
    pub(crate) fn built_within(built: &Path, patience: Duration) {
        let until = Instant::now() + patience;
        while !built.exists() {
            assert!(Instant::now() < until, "the group was never filled");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Held by each test that runs [`crowded_group`], so that no more
    /// than one such group is alive at once in this binary.
    pub(crate) static FORKING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// [`FORKING`], whatever a test that panicked holding it left.
    pub(crate) fn forking_alone() -> std::sync::MutexGuard<'static, ()> {
        FORKING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A child seen to have ended is still there to be signalled and reaped:
    /// its number, and its group's, are its own until [`end_and_reap`].
    #[test]
    fn a_child_seen_to_end_is_not_reaped_until_its_group_is_ended() {
        let mut child = Command::new("sh")
            .args(["-c", "exit 3"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("sh starts");
        let until = Instant::now() + PATIENCE;
        while !has_ended(&mut child).expect("sh can be looked at") {
            assert!(Instant::now() < until, "sh never ended");
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid = rustix::process::Pid::from_child(&child);

        assert_eq!(
            rustix::process::test_kill_process(pid),
            Ok(()),
            "the ended child was reaped as it was looked at"
        );
        let status = end_and_reap(&mut child).expect("sh is reaped");
        assert_eq!(status.code(), Some(3));
    }

    /// One kill of a crowded group leaves a member alive, on macOS at
    /// least, which runs on reparented: it is ended too, so nothing the
    /// group held outlives it.
    #[test]
    fn what_one_kill_of_a_crowded_group_missed_is_ended_too() {
        let _alone = forking_alone();
        let survivors: Vec<rustix::process::Pid> = (0..2)
            .filter_map(|_| {
                let dir = tempfile::tempdir().expect("a scratch directory");
                let built = dir.path().join("built");
                let mut child = Command::new("/bin/sh")
                    .args(["-c", &crowded_group(&built)])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .spawn()
                    .expect("sh starts");
                built_within(&built, PATIENCE);
                let group = rustix::process::Pid::from_child(&child);
                end_and_reap(&mut child).expect("sh is reaped");
                // Killed processes are reaped by whoever they were handed to,
                // which takes a moment; a live one is still there after it.
                let gone = Instant::now() + Duration::from_secs(2);
                while rustix::process::test_kill_process_group(group).is_ok() {
                    if Instant::now() >= gone {
                        let _ = rustix::process::kill_process_group(
                            group,
                            rustix::process::Signal::KILL,
                        );
                        return Some(group);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                None
            })
            .collect();

        assert_eq!(survivors, Vec::new(), "groups something outlived");
    }
}
