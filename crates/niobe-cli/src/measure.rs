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
//!
//! A build or a test run whose output the CLI writes to a regular file is
//! named first, before the line starts, in a [`Started`] record: the file,
//! which the sampler follows to count what the run has printed as done while
//! it runs, and the command it is matched to the call by. Nothing the line
//! reads or writes changes for it.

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
use std::path::{Path, PathBuf};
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

pub use niobe_core::progress::COMMAND_BYTES;

/// A build or a test run the wrapper started whose output the CLI is
/// writing to a regular file, which the sampler follows to count what the
/// run has done so far. Written before the line starts, so the record of its
/// end, which names the same `pid`, always comes after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    /// The wrapper's process id, which its [`Measured`] record names too.
    pub pid: u32,
    /// The file the command's output goes to.
    pub output: PathBuf,
    /// The command the CLI was asked to run, at most [`COMMAND_BYTES`].
    pub command: String,
}

impl Started {
    /// The record as one line: `o` and the record as JSON, which escapes any
    /// line break in the path or the command. `None` where the path is not
    /// UTF-8, which JSON cannot carry.
    pub fn line(&self) -> Option<String> {
        let json = serde_json::json!({
            "pid": self.pid,
            "output": self.output.to_str()?,
            "command": self.command,
        });
        Some(format!("o {json}\n"))
    }

    /// A record [`Started::line`] wrote, without its line break; `None` for
    /// anything else.
    pub fn parse(line: &str) -> Option<Self> {
        let json: serde_json::Value = serde_json::from_str(line.strip_prefix("o ")?).ok()?;
        let command = json.get("command")?.as_str()?;
        if command.len() > COMMAND_BYTES {
            return None;
        }
        Some(Self {
            pid: u32::try_from(json.get("pid")?.as_u64()?).ok()?,
            output: PathBuf::from(json.get("output")?.as_str()?),
            command: command.to_owned(),
        })
    }
}

/// One line of the records file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    /// A build or a test run began, its output followed.
    Started(Started),
    /// A command ended, with what it took.
    Ended(Measured),
}

impl Record {
    /// The record `line` holds, of either kind; `None` for anything else,
    /// which a reader passes over.
    pub fn parse(line: &str) -> Option<Self> {
        match line.starts_with("o ") {
            true => Started::parse(line).map(Self::Started),
            false => Measured::parse(line).map(Self::Ended),
        }
    }
}

/// The command the CLI was asked to run, read out of the line it hands the
/// shell: a Bash tool command is the text inside `eval '…'`, each `'\''` in
/// it a quote, after the CLI's own preamble; any other line is the command
/// itself. Cut to [`COMMAND_BYTES`], and read no further than that.
pub fn evaluated(script: &str) -> String {
    const EVAL: &str = "eval '";
    const QUOTE: &str = "'\\''";
    let Some(at) = script.find(EVAL) else {
        return cut(script).to_owned();
    };
    let mut command = String::new();
    let mut rest = &script[at + EVAL.len()..];
    while command.len() <= COMMAND_BYTES {
        let Some(quote) = rest.find('\'') else {
            command.push_str(rest);
            break;
        };
        command.push_str(&rest[..quote]);
        match rest[quote..].strip_prefix(QUOTE) {
            Some(after) => {
                command.push('\'');
                rest = after;
            }
            None => break,
        }
    }
    cut(&command).to_owned()
}

/// `text` cut to [`COMMAND_BYTES`] at a character's edge.
fn cut(text: &str) -> &str {
    let mut end = text.len().min(COMMAND_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The file the wrapper's standard output is, where it is a regular file:
/// the CLI writes a Bash tool command's output to one as it runs. `None` for
/// a pipe or a terminal — a hook's, an MCP server's — or where the system
/// does not say which file it is.
#[cfg(unix)]
fn stdout_file() -> Option<PathBuf> {
    use std::os::fd::AsFd;
    let stdout = std::io::stdout();
    let stat = rustix::fs::fstat(stdout.as_fd()).ok()?;
    if !rustix::fs::FileType::from_raw_mode(stat.st_mode).is_file() {
        return None;
    }
    path_of_stdout(stdout.as_fd())
}

#[cfg(target_os = "macos")]
fn path_of_stdout(fd: std::os::fd::BorrowedFd<'_>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let path = rustix::fs::getpath(fd).ok()?;
    Some(PathBuf::from(OsString::from_vec(path.into_bytes())))
}

#[cfg(target_os = "linux")]
fn path_of_stdout(_fd: std::os::fd::BorrowedFd<'_>) -> Option<PathBuf> {
    std::fs::read_link("/proc/self/fd/1").ok()
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn path_of_stdout(_fd: std::os::fd::BorrowedFd<'_>) -> Option<PathBuf> {
    None
}

/// The [`Started`] record for `script`, where it is a build or a test run
/// and its output goes to a regular file; `None` for any other command,
/// whose output nothing follows.
#[cfg(unix)]
fn started(script: &str, output: impl FnOnce() -> Option<PathBuf>) -> Option<Started> {
    let command = evaluated(script);
    if niobe_core::work::of_command(&command).work != niobe_core::work::Work::Building {
        return None;
    }
    Some(Started {
        pid: std::process::id(),
        output: output()?,
        command,
    })
}

/// The line `script` run as the CLI would have run it, waited for, and its
/// record appended to `records`; exits as the line did.
#[cfg(unix)]
pub fn run(records: &OsStr, script: OsString) -> ExitCode {
    // Registered before the line starts, so no signal falls between and its
    // end cannot pass unseen; a handler rather than an ignored signal, since
    // an ignored one would be ignored by the shell too.
    let signals = Signals::new(OUTLIVED.into_iter().chain([SIGCHLD])).ok();
    if let Some(line) = started(&script.to_string_lossy(), stdout_file).and_then(|s| s.line()) {
        append(Path::new(records), &line);
    }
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
        append(Path::new(records), &measured.line());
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
    let cpu = cpu_of(&usage)?;
    // A size below nothing is no reading, as a time is.
    let peak = u64::try_from(usage.max_rss()).ok()?;
    Some(Measured {
        cpu,
        peak: peak.saturating_mul(RSS_UNIT),
        wall,
        pid: Some(std::process::id()),
    })
}

/// The CPU time in `usage`, the program's own and the kernel's for it. A time
/// below nothing is no reading, and none is better than one that counts it as
/// nothing.
#[cfg(unix)]
fn cpu_of(usage: &nix::sys::resource::Usage) -> Option<Duration> {
    let micros = |time: nix::sys::time::TimeVal| -> Option<u64> {
        let seconds = u64::try_from(time.tv_sec()).ok()?;
        let micros = u64::try_from(time.tv_usec()).ok()?;
        Some(seconds.saturating_mul(1_000_000).saturating_add(micros))
    };
    let cpu = micros(usage.user_time())?.saturating_add(micros(usage.system_time())?);
    Some(Duration::from_micros(cpu))
}

/// The CPU time this process and every child it has waited for have used
/// since it started, or `None` where that cannot be read.
#[cfg(unix)]
pub(crate) fn cpu_used() -> Option<Duration> {
    use nix::sys::resource::{UsageWho, getrusage};
    let own = cpu_of(&getrusage(UsageWho::RUSAGE_SELF).ok()?)?;
    let children = cpu_of(&getrusage(UsageWho::RUSAGE_CHILDREN).ok()?)?;
    Some(own.saturating_add(children))
}

/// The CPU time this process has used: read nowhere but on Unix.
#[cfg(not(unix))]
pub(crate) fn cpu_used() -> Option<Duration> {
    None
}

/// What `ru_maxrss` counts in: bytes on macOS, kibibytes elsewhere.
#[cfg(all(unix, target_os = "macos"))]
const RSS_UNIT: u64 = 1;
#[cfg(all(unix, not(target_os = "macos")))]
const RSS_UNIT: u64 = 1024;

/// Appends the record `line` to `records`, only where it is a regular file already:
/// the session made it, and a link, a FIFO — which would hold every command
/// up waiting for a reader — or a file gone since is not written.
#[cfg(unix)]
fn append(records: &Path, line: &str) {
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
    let _ = std::fs::File::from(fd).write_all(line.as_bytes());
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

    #[test]
    fn a_bash_tool_command_is_read_out_of_the_eval_the_cli_wraps_it_in() {
        let line = "source /home/u/.claude/shell-snapshots/snapshot-zsh-1.sh 2>/dev/null || true \
                    && { \\builtin unalias -- 'which'; } >/dev/null 2>&1 || true \
                    && eval 'cargo test -p a 2>&1 | grep '\\''test result'\\''' < /dev/null \
                    && pwd -P >| /tmp/claude-1-cwd";
        assert_eq!(evaluated(line), "cargo test -p a 2>&1 | grep 'test result'");
        assert_eq!(
            evaluated("/home/u/hooks/check.sh"),
            "/home/u/hooks/check.sh"
        );
        assert_eq!(evaluated("eval 'never closed"), "never closed");
    }

    #[test]
    fn a_command_longer_than_a_record_carries_is_cut_at_a_characters_edge() {
        let long = format!(
            "eval 'cargo test {}é{}'",
            "a".repeat(COMMAND_BYTES - 12),
            "b".repeat(9000)
        );
        let command = evaluated(&long);
        assert!(command.len() <= COMMAND_BYTES, "{}", command.len());
        assert!(command.starts_with("cargo test aaa"));
        assert!(
            !command.contains('é'),
            "the accent straddles the edge and is left out"
        );
        let quotes = format!("eval '{}'", "'\\''".repeat(10_000));
        assert_eq!(evaluated(&quotes).len(), COMMAND_BYTES);
    }

    #[test]
    fn a_start_record_reads_back_as_it_was_written_and_beside_the_end_records() {
        let started = Started {
            pid: 4242,
            output: PathBuf::from("/tmp/claude-1/p/s/tasks/b1 x.output"),
            command: "cargo test\n# and \"more\"".to_owned(),
        };
        let line = started.line().expect("a UTF-8 path is carried");
        assert!(line.starts_with("o {") && line.ends_with("}\n"), "{line:?}");
        assert_eq!(
            line.matches('\n').count(),
            1,
            "the command's own break is escaped"
        );
        let record = Record::parse(line.trim_end_matches('\n'));
        assert_eq!(record, Some(Record::Started(started)));
        assert!(matches!(
            Record::parse("2 1 2 3 4"),
            Some(Record::Ended(Measured { pid: Some(4), .. }))
        ));
        for other in ["o ", "o {}", "o {\"pid\":1}", "x {}", "o [1,2]"] {
            assert_eq!(Record::parse(other), None, "{other:?}");
        }
        let overlong = format!(
            "o {{\"pid\":1,\"output\":\"/o\",\"command\":\"{}\"}}",
            "a".repeat(COMMAND_BYTES + 1)
        );
        assert_eq!(Record::parse(&overlong), None);
    }

    #[cfg(unix)]
    #[test]
    fn only_a_build_or_a_test_run_written_to_a_file_is_followed() {
        let line =
            |command: &str| format!("source /s/snapshot-zsh-1.sh && eval '{command}' < /dev/null");
        let to_file = || Some(PathBuf::from("/tmp/o.output"));
        let followed = started(&line("cargo test 2>&1 | tail -5"), to_file).expect("a test run");
        assert_eq!(followed.command, "cargo test 2>&1 | tail -5");
        assert_eq!(followed.output, PathBuf::from("/tmp/o.output"));
        assert_eq!(followed.pid, std::process::id());
        assert_eq!(
            started(&line("pytest -q"), to_file).map(|s| s.command),
            Some("pytest -q".to_owned())
        );
        assert_eq!(started(&line("ls -la"), to_file), None);
        assert_eq!(
            started(&line("cargo test"), || None),
            None,
            "a pipe is not followed"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_file_standard_output_goes_to_is_named_by_its_path() {
        let dir = std::env::temp_dir().join(format!("niobe-stdout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the temporary directory is writable");
        let file = std::fs::File::create(dir.join("out")).expect("a file can be made there");
        let named = path_of_stdout(std::os::fd::AsFd::as_fd(&file)).expect("macOS names it");
        assert!(named.ends_with("out"), "{named:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
