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

use std::io;
use std::process::{Child, Command, ExitStatus};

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
/// neither number can be another process's.
pub(crate) fn end_and_reap(child: &mut Child) -> io::Result<ExitStatus> {
    end_group(child);
    // Not yet reaped, which is all `kill` signals: an ended `child` is a
    // zombie, which a signal does nothing to.
    let _ = child.kill();
    child.wait()
}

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
}
