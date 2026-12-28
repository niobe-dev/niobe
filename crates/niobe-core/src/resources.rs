// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What the agent's work has taken from the machine while the session ran:
//! the CPU time, the memory and the disk.
//!
//! The agent's work is the backend's process and everything it starts — the
//! shell commands its tools run, the builds and tests they start, its MCP
//! servers — and not the operator's own `!` commands. A reading is taken by
//! the binary, which can see processes and the disk; the shell draws it and
//! the agent can ask for it. It is a reading of now, never folded or
//! recorded, so a session read back has none.
//!
//! Each part is `None` where it could not be read, which is drawn as an em
//! dash: a `0` would say it was measured and was nothing.

use std::time::{Duration, SystemTime};

/// What the agent's work has taken from the machine so far, as last read.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reading {
    /// The processor time, where the processes could be listed.
    pub cpu: Option<Cpu>,
    /// The memory the processes hold, where they could be listed.
    pub memory: Option<Memory>,
    /// How much the repository grew, where it could be measured.
    pub disk: Option<Disk>,
}

/// An agent at work in a process of its own: an agent's command line started
/// by one of the session's shell commands — `claude -p "…"` — rather than by
/// the backend's own agent tool.
///
/// The backend reports nothing of one but the command that started it, so
/// all that is known is what its command line says. It is seen as the
/// processes are listed, and like a [`Reading`] is never folded or recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProcess {
    /// Its process id.
    pub pid: u32,
    /// The command line it is: `claude`, `codex`, `niobe`.
    pub program: String,
    /// The opening of its prompt, as its command line holds it; `None` where
    /// the prompt is not on it.
    pub task: Option<String>,
    /// The model its command line asks for, where it names one.
    pub model: Option<String>,
    /// When it started.
    pub since: SystemTime,
}

/// A process one of the agent's shell commands left running after the
/// command itself ended: `(node sim.ts &)` from a call that came back at
/// once, a server started with `&`.
///
/// The backend counts the command over, and says nothing of what it left
/// behind, so it is found among the processes as they are listed, by the
/// group the command led still holding it once the command's own process is
/// gone. Like a [`Reading`] it is never folded or recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftRunning {
    /// Its process id.
    pub pid: u32,
    /// Its command line as the process list gives it, its program named
    /// by its file's name alone: `node tools/sim.ts --runs 500`.
    pub command: String,
    /// When it started.
    pub since: SystemTime,
}

/// The processor time the agent's processes used.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cpu {
    /// The CPU time used since the session began: each process's own and
    /// that of every process that ended under it, as the system sums a
    /// child into the parent that waited for it. A process that left the
    /// tree before it ended — one put in the background whose parent went
    /// first — is counted only while it was seen running.
    pub time: Duration,
    /// The share of the machine's processors the processes kept busy
    /// between the last two readings, from 0 to 1; `None` before there were
    /// two. It is what each process still running used since the reading
    /// before, and what the commands that ended since used beyond what was
    /// seen of them — not how far [`Cpu::time`] moved, which a process
    /// ending inside a command takes its time out of until the command's
    /// record puts it back.
    pub busy: Option<f64>,
    /// Whether [`Cpu::time`] counts only what was seen running, so that the
    /// processes that ended between two readings are missing from it: where
    /// nothing measured each shell command as it ended.
    pub floor: bool,
}

/// The memory the agent's processes hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    /// The resident memory the processes hold now, in bytes, summed: pages
    /// two processes share are counted for each.
    pub now: u64,
    /// The most [`Memory::now`] was at any reading, in bytes. Only readings
    /// are seen, so a peak between two of them is not.
    pub peak: u64,
    /// How many processes the agent's work is running now, its backend's
    /// own among them.
    pub processes: u32,
    /// The machine's physical memory, in bytes, where it could be read:
    /// what [`Memory::share`] is a share of.
    pub machine: Option<u64>,
}

impl Memory {
    /// The share of the machine's physical memory the processes hold now —
    /// `None` where the machine's could not be read. Pages two processes
    /// share are counted for each, so it can pass the whole, and is left
    /// there rather than cut to it: the sum is what was measured.
    pub fn share(&self) -> Option<f64> {
        let machine = self.machine.filter(|machine| *machine > 0)?;
        Some(self.now as f64 / machine as f64)
    }
}

/// How much the repository grew while the session ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disk {
    /// The space the repository's directory takes now less what it took as
    /// the session began, in bytes — its build output and everything git
    /// ignores included, and below zero where it shrank. What was written
    /// outside the repository is not in it.
    pub grown: i64,
}

/// A size in bytes as a person reads one: `512 B`, `34 kB`, `1.2 GB`, in
/// powers of a thousand, with a decimal under ten so that `1.2 GB` is not
/// read as `1 GB`.
pub fn bytes(size: u64) -> String {
    const UNITS: [&str; 6] = ["B", "kB", "MB", "GB", "TB", "PB"];
    let mut unit = 0;
    let mut scaled = size as f64;
    while scaled >= 999.95 && unit + 1 < UNITS.len() {
        scaled /= 1000.0;
        unit += 1;
    }
    match unit {
        0 => format!("{size} B"),
        _ if scaled < 9.95 => format!("{scaled:.1} {}", UNITS[unit]),
        _ => format!("{scaled:.0} {}", UNITS[unit]),
    }
}

/// A growth in bytes, signed: `+1.2 GB`, `−34 kB`, and `0 B` for none.
pub fn grown(by: i64) -> String {
    let size = bytes(by.unsigned_abs());
    match by {
        0 => size,
        1.. => format!("+{size}"),
        _ => format!("−{size}"),
    }
}

/// A CPU time as a person reads one: `0.4s` under ten seconds, `45s`,
/// `4m 12s` and `2h 05m`.
pub fn cpu_time(time: Duration) -> String {
    let seconds = time.as_secs();
    match seconds {
        0..10 => format!("{:.1}s", time.as_secs_f64().min(9.9)),
        10..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_reads_in_powers_of_a_thousand_with_a_decimal_under_ten() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(1_000), "1.0 kB");
        assert_eq!(bytes(34_000), "34 kB");
        assert_eq!(bytes(1_234_000_000), "1.2 GB");
        assert_eq!(bytes(9_960_000), "10 MB");
        assert_eq!(bytes(999_960), "1.0 MB", "rounded up, it is not 1000 kB");
        assert_eq!(
            bytes(u64::MAX),
            "18447 PB",
            "past the largest unit, it is counted in it"
        );
    }

    #[test]
    fn a_growth_says_which_way() {
        assert_eq!(grown(0), "0 B");
        assert_eq!(grown(2_100_000_000), "+2.1 GB");
        assert_eq!(grown(-34_000), "−34 kB");
        assert_eq!(grown(i64::MIN), "−9223 PB");
    }

    #[test]
    fn a_share_of_memory_is_of_the_machines_and_unknown_without_it() {
        let held = |machine| Memory {
            now: 4_000_000_000,
            peak: 4_000_000_000,
            processes: 3,
            machine,
        };
        assert_eq!(held(Some(16_000_000_000)).share(), Some(0.25));
        assert_eq!(held(None).share(), None);
        assert_eq!(held(Some(0)).share(), None, "no machine has no memory");
        assert_eq!(
            held(Some(2_000_000_000)).share(),
            Some(2.0),
            "shared pages counted twice are not cut to the whole"
        );
    }

    #[test]
    fn a_cpu_time_reads_in_the_largest_two_units_it_has() {
        assert_eq!(cpu_time(Duration::from_millis(400)), "0.4s");
        assert_eq!(cpu_time(Duration::from_millis(9_990)), "9.9s");
        assert_eq!(cpu_time(Duration::from_secs(45)), "45s");
        assert_eq!(cpu_time(Duration::from_secs(252)), "4m 12s");
        assert_eq!(cpu_time(Duration::from_secs(7_500)), "2h 05m");
    }
}
