// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! One program at a time, asked on a thread of the session's own: started at
//! the head of a process group of its own, given until a deadline to answer,
//! and killed with all it started past it, or as the session ends.
//!
//! The thread asking it ends with the process wherever it stands, so what
//! ends the program as the session ends is a [`Grounding`] the session's own
//! thread holds; and the session's reaper is told of the group while it
//! runs, so a session killed outright, which drops nothing, ends it too.
//! `gh`, asked for the branch's pull requests, and the updater the installer
//! leaves beside niobe are asked this way.

use std::io::Read as _;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::reaper::Reaper;
use crate::reaping::{end_and_reap, has_ended, own_group};

/// The program being asked, as the thread asking it and the session that
/// ends it both see it.
#[derive(Debug, Default)]
pub(crate) struct Flight {
    /// The process group the program being asked leads, from its start
    /// until that group is ended, which is before its leader is reaped:
    /// until then the number can be no other group's.
    group: Option<u32>,
    /// Whether the session has ended, after which nothing is started.
    ended: bool,
    /// Told of each group while it runs, so that a session killed outright,
    /// which drops nothing, still has it ended.
    reaper: Option<Reaper>,
}

impl Flight {
    /// A flight nothing is asked in yet, its groups told to `reaper`; and
    /// what ends the one asked once the session drops it.
    pub(crate) fn telling(reaper: Option<&Reaper>) -> (Arc<Mutex<Self>>, Grounding) {
        let flight = Arc::new(Mutex::new(Self {
            reaper: reaper.cloned(),
            ..Self::default()
        }));
        (flight.clone(), Grounding(flight))
    }

    /// The process group the program being asked leads, if one is.
    #[cfg(test)]
    pub(crate) fn group(&self) -> Option<u32> {
        self.group
    }
}

/// Ends the program being asked, and what it started, when it is dropped
/// with the session: the thread asking it would kill it only at its
/// deadline, and that thread ends with the process wherever it stands.
#[derive(Debug)]
pub(crate) struct Grounding(Arc<Mutex<Flight>>);

impl Drop for Grounding {
    fn drop(&mut self) {
        let mut flight = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        flight.ended = true;
        if let Some(group) = flight.group {
            kill_group(group);
        }
        // The session's own way out is what ends the reaper, which this clone
        // would otherwise keep alive in the thread asking.
        flight.reaper = None;
    }
}

/// What a program asked through [`asked`] did: how it ended, and what it
/// printed and said, each to the bound it was asked with.
#[derive(Debug)]
pub(crate) struct Answered {
    pub(crate) status: ExitStatus,
    pub(crate) printed: Vec<u8>,
    pub(crate) said: Vec<u8>,
}

/// What `command`, the program `name`, answered: started in a process group
/// of its own with nothing on its standard input, kept in `flight` while it
/// runs, killed whole past `deadline`, and read to `printed` bytes of its
/// standard output and `said` of its standard error.
pub(crate) fn asked(
    command: &mut Command,
    flight: &Mutex<Flight>,
    (name, deadline): (&str, Duration),
    (printed, said): (u64, u64),
) -> Result<Answered, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    own_group(command);
    let mut child = flown(command, flight, name)?;
    let stdout = drained(child.stdout.take(), printed);
    let stderr = drained(child.stderr.take(), said);
    let started = Instant::now();
    let answered = loop {
        match has_ended(&mut child) {
            Ok(true) => break true,
            Ok(false) if started.elapsed() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(false) | Err(_) => break false,
        }
    };
    let reaped = landed(flight, &mut child);
    if !answered {
        return Err(format!("{name} did not answer in {} s", deadline.as_secs()));
    }
    let status = reaped.map_err(|e| format!("cannot wait for {name}: {e}"))?;
    Ok(Answered {
        status,
        printed: stdout
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default(),
        said: stderr
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default(),
    })
}

/// `command` started, its group kept in `flight` and told to the reaper.
///
/// Started while `flight` is held, so that a session ending meanwhile either
/// finds the group there to kill or keeps it from starting at all.
fn flown(command: &mut Command, flight: &Mutex<Flight>, name: &str) -> Result<Child, String> {
    let mut flight = flight.lock().unwrap_or_else(PoisonError::into_inner);
    if flight.ended {
        return Err("the session has ended".to_owned());
    }
    let child = command.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{name} is not installed"),
        _ => format!("cannot run {name}: {e}"),
    })?;
    flight.group = Some(child.id());
    if let Some(reaper) = &flight.reaper {
        reaper.watch(child.id());
    }
    Ok(child)
}

/// `child`, which has ended or is past its deadline, reaped once what is
/// left of the group it leads is ended ([`end_and_reap`]): a program that
/// answered may have left something it started, and one past its deadline
/// is killed with all of it.
///
/// The group is taken out of `flight` first, so that the session ending
/// meanwhile never signals its number after the reap; and the reaper is told
/// it is gone once it is seen empty, while one that is not stays the
/// reaper's to end.
fn landed(flight: &Mutex<Flight>, child: &mut Child) -> std::io::Result<ExitStatus> {
    let group = child.id();
    flight.lock().unwrap_or_else(PoisonError::into_inner).group = None;
    let reaped = end_and_reap(child);
    if emptied(group) {
        let flight = flight.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(reaper) = &flight.reaper {
            reaper.forget(group);
        }
    }
    reaped
}

/// What `pipe` carries, read on a thread of its own up to `bound` bytes.
pub(crate) fn drained(
    pipe: Option<impl std::io::Read + Send + 'static>,
    bound: u64,
) -> Option<std::thread::JoinHandle<Vec<u8>>> {
    pipe.map(|pipe| {
        std::thread::spawn(move || {
            let mut read = Vec::new();
            let _ = pipe.take(bound).read_to_end(&mut read);
            read
        })
    })
}

/// The first line of what a failed program said that holds anything.
pub(crate) fn first_line(said: &[u8]) -> Option<String> {
    String::from_utf8_lossy(said)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// The last line of what a failed program said that holds anything: where
/// a script that says what it is doing as it goes says why it stopped.
pub(crate) fn last_line(said: &[u8]) -> Option<String> {
    String::from_utf8_lossy(said)
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map(str::to_owned)
}

/// Whether the group a reaped program led, `group`, is gone, looked at until
/// it is or [`GROUP_LOOKS`] times, ten milliseconds apart, so a second at
/// most, spent only on the thread that asks: what was in it was killed
/// while its leader held its number, and a process on its way out keeps it
/// a moment.
///
/// Looked at with no signal, since its leader is reaped: a number given to
/// another group meanwhile is only taken for this one not yet gone. Until
/// nothing is left, and only that ends it: macOS refuses a look at a group
/// with `EPERM` while it still holds a process on its way out, which a loop
/// that stopped at any error would read as a group already gone.
#[cfg(unix)]
fn emptied(group: u32) -> bool {
    let Some(group) = group_of(group) else {
        return false;
    };
    for _ in 0..GROUP_LOOKS {
        match rustix::process::test_kill_process_group(group) {
            Err(rustix::io::Errno::SRCH) => return true,
            Ok(()) | Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    false
}

/// Kills the process group `group` leads, once and without waiting: what the
/// session's own thread does as it ends, where the thread asking reaps it if
/// it is still there to.
#[cfg(unix)]
fn kill_group(group: u32) {
    if let Some(group) = group_of(group) {
        // A group already gone is what this was for.
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
}

/// The process group a process numbered `leader` leads.
#[cfg(unix)]
fn group_of(leader: u32) -> Option<rustix::process::Pid> {
    i32::try_from(leader)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
}

/// The most times a reaped program's group is looked at before it is left
/// to the reaper.
#[cfg(unix)]
const GROUP_LOOKS: usize = 100;

#[cfg(not(unix))]
fn emptied(_group: u32) -> bool {
    false
}

#[cfg(not(unix))]
fn kill_group(_group: u32) {}
