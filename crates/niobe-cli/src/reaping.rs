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
//! One kill does not reach everything, on macOS at least: a child the
//! leader was forking as the group was killed is not yet among the
//! processes the signal is delivered to, and runs on, handed to `launchd`,
//! still in the group. So once the child is reaped the group is looked at
//! and killed again, each time straight after a look found someone in it:
//! a group's id is not given to a new process while anyone is left in it,
//! so a group seen occupied is still the child's, and one seen empty is
//! never signalled again.

use std::io;
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

/// How long what escaped the group's first kill is looked for and killed
/// once the child is reaped. A process killed is gone within milliseconds,
/// once whoever it was handed to reaps it; this bounds a fork that keeps
/// slipping past the kill, which nothing but a process forking without end
/// does.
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
/// neither number can be another process's — and then ends what a fork
/// under way as the group was killed left in it.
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
mod tests {
    use super::*;

    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// How long a test waits for a `sh` to start and end, which a loaded
    /// machine can take seconds over.
    const PATIENCE: Duration = Duration::from_secs(60);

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

    /// A child the leader was forking as its group was killed is not among
    /// those the kill reached, on macOS at least, and runs on reparented: it
    /// is ended too, so nothing the group held outlives it.
    #[test]
    fn what_a_fork_under_way_as_the_group_was_killed_left_is_ended_too() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let started = dir.path().join("started");
        let survivors: Vec<rustix::process::Pid> = (0..5)
            .filter_map(|_| {
                let _ = std::fs::remove_file(&started);
                let mut child = Command::new("/bin/sh")
                    .args([
                        "-c",
                        "/usr/bin/touch \"$0\"; while :; do /bin/sleep 60 & done",
                    ])
                    .arg(&started)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .spawn()
                    .expect("sh starts");
                let until = Instant::now() + PATIENCE;
                while !started.exists() {
                    assert!(Instant::now() < until, "sh never started forking");
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(20));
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
