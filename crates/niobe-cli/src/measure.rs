// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The wrapper every shell command the agent runs goes through, which says
//! what the command took once it ends: its CPU time and the most memory one
//! of its processes held.
//!
//! The `claude` CLI runs each command its Bash tool is given, each hook and
//! each MCP server through the program `CLAUDE_CODE_SHELL_PREFIX` names, with
//! the line its own shell would have run as the one argument. Niobe names
//! itself there and [`RECORDS_VAR`] the file to say it in, so `niobe` started
//! with that variable set and one argument is this wrapper: it runs the line
//! in the shell the CLI would have, waits for it, and appends what
//! `getrusage(2)` says the shell and everything it waited for took. Reading
//! the processes while they run cannot see that: on macOS a process that has
//! ended takes its CPU time with it, and a build's compilers and a test
//! run's binaries mostly end between two readings.
//!
//! What the line does is untouched: the same shell, the same standard input
//! and output, the same environment but for the two variables that are the
//! wrapper's own and the prefix, which is the operator's again or gone as
//! it was before Niobe named itself there, and the same way out — the shell's exit status, or the
//! signal that ended it. The CLI ends a Bash tool command by signalling the
//! process group the wrapper leads, which the shell is in, so there the
//! wrapper only outlives the signal, to write the record and leave as it did,
//! and passes nothing on: the shell has had it, and zsh runs a trap again
//! for a second delivery that comes after it took the first. A stdio MCP server's wrapper is in the CLI's own group,
//! and the CLI ends the server by signalling the pid it started alone —
//! SIGINT, SIGTERM 100 ms later, SIGKILL some hundreds of milliseconds after
//! that — so a wrapper that leads no group passes each signal it outlives on
//! to the shell, which runs a lone command as that command, and goes on
//! waiting for it; otherwise the server would never hear of its end, and the
//! SIGKILL would leave it running without its wrapper.

#[cfg(unix)]
use signal_hook::consts::SIGCHLD;
#[cfg(unix)]
use signal_hook::iterator::Signals;
#[cfg(unix)]
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::process::{Command, ExitCode, ExitStatus};
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

/// The variable that names the file a command's record is appended to, and
/// whose being set with one argument makes `niobe` the wrapper. Taken out of
/// the environment the line runs in, so a `niobe` the line runs is itself.
pub const RECORDS_VAR: &str = "NIOBE_MEASURE";

/// The variable that holds the prefix the operator had set before Niobe put
/// itself there, which the wrapper runs the line through in place of the
/// shell, so that their wrapping still happens.
pub const BEFORE_VAR: &str = "NIOBE_SHELL_PREFIX_BEFORE";

/// The variable the CLI reads the program to run each command through from.
pub const PREFIX_VAR: &str = "CLAUDE_CODE_SHELL_PREFIX";

/// The signals the CLI ends a command with, which the wrapper outlives so it
/// can write the record, rather than leaving with the line still running,
/// and passes on to the line where it leads no process group of its own.
#[cfg(unix)]
const OUTLIVED: [i32; 4] = [
    signal_hook::consts::SIGTERM,
    signal_hook::consts::SIGINT,
    signal_hook::consts::SIGHUP,
    signal_hook::consts::SIGQUIT,
];

/// What a command and everything it waited for took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Measured {
    /// User and system CPU time, summed.
    pub cpu: Duration,
    /// The most memory one of its processes held resident, in bytes: the
    /// largest of them, not their sum.
    pub peak: u64,
    /// How long it ran.
    pub wall: Duration,
    /// The wrapper's process id, which every process of the command
    /// descends from; `None` in a record written before records named it.
    pub pid: Option<u32>,
}

impl Measured {
    /// The record as one line: a version, then the CPU time in
    /// microseconds, the peak in bytes and the run in milliseconds, and in
    /// the second version the wrapper's process id.
    pub fn line(&self) -> String {
        let (cpu, peak, wall) = (self.cpu.as_micros(), self.peak, self.wall.as_millis());
        match self.pid {
            Some(pid) => format!("2 {cpu} {peak} {wall} {pid}\n"),
            None => format!("1 {cpu} {peak} {wall}\n"),
        }
    }

    /// A record [`Measured::line`] wrote, without its line break, in either
    /// version — a wrapper from before a `niobe` upgrade may still be
    /// running a command; `None` for anything else, which a reader passes
    /// over.
    pub fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split(' ');
        let named = match fields.next()? {
            "1" => false,
            "2" => true,
            _ => return None,
        };
        let cpu = fields.next()?.parse::<u64>().ok()?;
        let peak = fields.next()?.parse::<u64>().ok()?;
        let wall = fields.next()?.parse::<u64>().ok()?;
        let pid = match named {
            true => Some(fields.next()?.parse::<u32>().ok()?),
            false => None,
        };
        if fields.next().is_some() {
            return None;
        }
        Some(Self {
            cpu: Duration::from_micros(cpu),
            peak,
            wall: Duration::from_millis(wall),
            pid,
        })
    }
}

/// The line `script` run as the CLI would have run it, waited for, and its
/// record appended to `records`; exits as the line did.
#[cfg(unix)]
pub fn run(records: &OsStr, script: OsString) -> ExitCode {
    // Registered before the line starts, so no signal falls between and its
    // end cannot pass unseen; a handler rather than an ignored signal, since
    // an ignored one would be ignored by the shell too.
    let signals = Signals::new(OUTLIVED.into_iter().chain([SIGCHLD])).ok();
    let started = Instant::now();
    let before = std::env::var_os(BEFORE_VAR);
    let mut command = command_for(
        &script,
        before.clone(),
        std::env::var_os("CLAUDE_CODE_SHELL"),
        std::env::var_os("SHELL"),
    );
    command.env_remove(RECORDS_VAR).env_remove(BEFORE_VAR);
    // The prefix names this wrapper, which is no wrapper once the variable
    // above is gone: a `claude` the line starts would run each of its
    // commands as `niobe "<line>"` and have it refused. The line gets the
    // prefix the operator had, or none.
    match before.filter(|prefix| !prefix.is_empty()) {
        Some(prefix) => command.env(PREFIX_VAR, prefix),
        None => command.env_remove(PREFIX_VAR),
    };
    let status = match waited_for(command, signals) {
        Ok(status) => status,
        Err(error) => {
            let _ = writeln!(
                std::io::stderr(),
                "niobe could not run this command's shell: {error}"
            );
            return ExitCode::from(127);
        }
    };
    if let Some(measured) = children_took(started.elapsed()) {
        append(Path::new(records), &measured);
    }
    leave_as(status)
}

/// Runs `command` and waits for it, passing each of [`OUTLIVED`] that reaches
/// the wrapper on to it where the wrapper leads no process group: one it
/// leads is signalled whole, the shell with it.
#[cfg(unix)]
fn waited_for(mut command: Command, signals: Option<Signals>) -> std::io::Result<ExitStatus> {
    let Some(mut signals) = signals else {
        return command.status();
    };
    let mut child = command.spawn()?;
    let pass_on = rustix::process::getpgrp() != rustix::process::getpid();
    let pid = rustix::process::Pid::from_child(&child);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        // Only this loop reaps the child, and it has not yet, so the pid is
        // still the child's — a zombie at worst — and never a process that
        // took the number over.
        for signal in signals.wait() {
            let passed = (pass_on && signal != SIGCHLD)
                .then(|| rustix::process::Signal::from_named_raw(signal))
                .flatten();
            if let Some(passed) = passed {
                let _ = rustix::process::kill_process(pid, passed);
            }
        }
    }
}

/// What the line is run with: the operator's own prefix where they had one,
/// handed the line as the CLI would hand it; or else the shell the CLI would
/// run it in, with `-c`.
#[cfg(unix)]
fn command_for(
    script: &OsStr,
    before: Option<OsString>,
    claude_shell: Option<OsString>,
    login_shell: Option<OsString>,
) -> Command {
    if let Some(prefix) = before.filter(|prefix| !prefix.is_empty()) {
        let mut command = crate::program::command(prefix);
        command.arg(script);
        return command;
    }
    let mut command = crate::program::command(shell_for(
        &script.to_string_lossy(),
        claude_shell,
        login_shell,
    ));
    command.arg("-c").arg(script);
    command
}

/// The shell the CLI wrote `script` for.
///
/// A Bash tool command opens by sourcing the snapshot the CLI took of a
/// shell, whose name says which. Otherwise — a hook, an MCP server — it is
/// the shell the CLI runs commands in: the one `CLAUDE_CODE_SHELL` names, or
/// the login shell where that is bash or zsh, or else bash.
#[cfg(unix)]
fn shell_for(
    script: &str,
    claude_shell: Option<OsString>,
    login_shell: Option<OsString>,
) -> OsString {
    let wanted = ["zsh", "bash"]
        .into_iter()
        .find(|shell| script.contains(&format!("/shell-snapshots/snapshot-{shell}-")));
    if let Some(shell) = claude_shell.filter(|shell| !shell.is_empty()) {
        let fits = wanted.is_none_or(|wanted| named(&shell) == wanted);
        if fits {
            return shell;
        }
    }
    if let Some(shell) = login_shell {
        let fits = match wanted {
            Some(wanted) => named(&shell) == wanted,
            None => matches!(named(&shell).as_str(), "bash" | "zsh"),
        };
        if fits {
            return shell;
        }
    }
    OsString::from(wanted.unwrap_or("bash"))
}

/// The name of the program `path` names, without its directory.
#[cfg(unix)]
fn named(path: &OsStr) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// What the children this process waited for took, which is the shell and
/// everything it waited for in turn.
#[cfg(unix)]
fn children_took(wall: Duration) -> Option<Measured> {
    use nix::sys::resource::{UsageWho, getrusage};
    let usage = getrusage(UsageWho::RUSAGE_CHILDREN).ok()?;
    // A time or a size below nothing is no reading, and no record is better
    // than one that counts it as nothing.
    let micros = |time: nix::sys::time::TimeVal| -> Option<u64> {
        let seconds = u64::try_from(time.tv_sec()).ok()?;
        let micros = u64::try_from(time.tv_usec()).ok()?;
        Some(seconds.saturating_mul(1_000_000).saturating_add(micros))
    };
    let cpu = micros(usage.user_time())?.saturating_add(micros(usage.system_time())?);
    let peak = u64::try_from(usage.max_rss()).ok()?;
    Some(Measured {
        cpu: Duration::from_micros(cpu),
        peak: peak.saturating_mul(RSS_UNIT),
        wall,
        pid: Some(std::process::id()),
    })
}

/// What `ru_maxrss` counts in: bytes on macOS, kibibytes elsewhere.
#[cfg(all(unix, target_os = "macos"))]
const RSS_UNIT: u64 = 1;
#[cfg(all(unix, not(target_os = "macos")))]
const RSS_UNIT: u64 = 1024;

/// Appends `measured` to `records`, only where it is a regular file already:
/// the session made it, and a link, a FIFO — which would hold every command
/// up waiting for a reader — or a file gone since is not written.
#[cfg(unix)]
fn append(records: &Path, measured: &Measured) {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::WRONLY | OFlags::APPEND | OFlags::NONBLOCK | OFlags::NOFOLLOW;
    let Ok(fd) = rustix::fs::open(records, flags | OFlags::CLOEXEC, Mode::empty()) else {
        return;
    };
    let regular = rustix::fs::fstat(&fd)
        .is_ok_and(|stat| rustix::fs::FileType::from_raw_mode(stat.st_mode).is_file());
    if !regular {
        return;
    }
    // One write, so two commands ending at once do not interleave a line.
    let _ = std::fs::File::from(fd).write_all(measured.line().as_bytes());
}

/// Leaves as the line did: with its exit status, or ended by the signal that
/// ended it, so that what the CLI reads of the command is what the shell did.
#[cfg(unix)]
fn leave_as(status: ExitStatus) -> ExitCode {
    if let Some(code) = status.code() {
        return ExitCode::from(u8::try_from(code & 0xff).unwrap_or(1));
    }
    let signal = status.signal().unwrap_or(signal_hook::consts::SIGTERM);
    let _ = signal_hook::low_level::emulate_default_handler(signal);
    ExitCode::from(u8::try_from(128 + (signal & 0x7f)).unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    const ZSH_LINE: &str = "source /home/u/.claude/shell-snapshots/snapshot-zsh-1-ab.sh \
                            2>/dev/null || true && eval 'echo hi' < /dev/null";
    #[cfg(unix)]
    const BASH_LINE: &str = "source /home/u/.claude/shell-snapshots/snapshot-bash-1-ab.sh \
                             2>/dev/null || true && eval 'echo hi' < /dev/null";

    #[cfg(unix)]
    fn os(text: &str) -> Option<OsString> {
        Some(OsString::from(text))
    }

    #[test]
    fn a_record_reads_back_as_it_was_written() {
        let measured = Measured {
            cpu: Duration::from_micros(4_200_017),
            peak: 812_000_000,
            wall: Duration::from_millis(9_031),
            pid: None,
        };
        assert_eq!(Measured::parse("1 4200017 812000000 9031"), Some(measured));
        let named = Measured {
            pid: Some(4242),
            ..measured
        };
        assert_eq!(named.line(), "2 4200017 812000000 9031 4242\n");
        assert_eq!(
            Measured::parse("2 4200017 812000000 9031 4242"),
            Some(named)
        );
    }

    #[test]
    fn a_line_that_is_not_a_record_is_passed_over() {
        for line in [
            "",
            "2 1 2 3",
            "2 1 2 3 4 5",
            "2 1 2 3 -4",
            "3 1 2 3 4",
            "1 1 2",
            "1 1 2 3 4",
            "1 -1 2 3",
            "1 a 2 3",
            "1  1 2 3",
        ] {
            assert_eq!(Measured::parse(line), None, "{line:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_bash_tool_command_runs_in_the_shell_its_snapshot_was_taken_of() {
        assert_eq!(shell_for(ZSH_LINE, None, os("/bin/bash")), "zsh");
        assert_eq!(
            shell_for(ZSH_LINE, None, os("/usr/local/bin/zsh")),
            "/usr/local/bin/zsh"
        );
        assert_eq!(shell_for(BASH_LINE, None, os("/bin/zsh")), "bash");
        assert_eq!(
            shell_for(BASH_LINE, os("/opt/bash"), os("/bin/zsh")),
            "/opt/bash"
        );
        assert_eq!(shell_for(BASH_LINE, os("/opt/zsh"), None), "bash");
    }

    #[cfg(unix)]
    #[test]
    fn another_line_runs_in_the_shell_the_cli_runs_commands_in() {
        let hook = "/home/u/.claude/hooks/check.sh";
        assert_eq!(shell_for(hook, os("/opt/zsh"), os("/bin/bash")), "/opt/zsh");
        assert_eq!(shell_for(hook, None, os("/bin/zsh")), "/bin/zsh");
        assert_eq!(shell_for(hook, None, os("/usr/bin/fish")), "bash");
        assert_eq!(shell_for(hook, None, None), "bash");
        assert_eq!(shell_for(hook, os(""), None), "bash");
    }

    #[cfg(unix)]
    #[test]
    fn the_operators_own_prefix_is_handed_the_line_in_place_of_the_shell() {
        let line = OsString::from("echo hi");
        let theirs = command_for(&line, os("/opt/audit"), None, os("/bin/zsh"));
        assert_eq!(theirs.get_program(), "/opt/audit");
        assert_eq!(theirs.get_args().collect::<Vec<_>>(), ["echo hi"]);
        let ours = command_for(&line, os(""), None, os("/bin/zsh"));
        assert_eq!(ours.get_program(), "/bin/zsh");
        assert_eq!(ours.get_args().collect::<Vec<_>>(), ["-c", "echo hi"]);
    }
}
