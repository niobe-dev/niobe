// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The binary in a real pty: how it gives that terminal back, and what it does
//! when the terminal goes away.
//!
//! The shell only opens on a terminal, so a terminal is what these tests give
//! it: a pty whose other end the test holds like a terminal emulator would —
//! reading everything drawn on it, so the shell is never blocked writing into a
//! full one — and typing into it.
//!
//! Three of these drive the shell down each way out and read the bytes that
//! came back: a clean quit, restored by the guard; a SIGTERM, SIGINT or
//! SIGQUIT, restored by the guard after the flag the handler sets ends the loop,
//! which also ends the `!` commands still running; and a panic, restored
//! by the panic hook while the stack unwinds. Nothing short of a real terminal
//! proves the last two — the hook writes to the process's own standard output,
//! and the signal disposition belongs to the process.
//!
//! A clean quit is also driven on terminals with no room to draw on — one
//! cell, and no size at all — and on one whose `TERM` says `dumb`: each still
//! ends with status 0 and gives the terminal back.
//!
//! A stop is not a way out, but it hands the terminal over all the same: a
//! SIGTSTP, or Ctrl+Z read as a key, hands it back before the process stops,
//! and a SIGCONT takes it again and draws the whole frame.
//!
//! The fourth case is the terminal closing under the shell, and the shell has
//! three ways of finding out. A process outside the session that owns a
//! terminal is not sent SIGHUP when it goes, so for these tests the hangup on
//! the descriptor is what says so; the draw at the top of the next tick failing
//! is the other side of that race, arranged by drawing on a terminal that is
//! not the one being waited on; and SIGHUP is the way an operator's own shell
//! hears it, sent here on a terminal that is still there to be read. What the
//! shell draws cannot be read once the terminal has gone, so the first two read
//! the session out of the store instead, and the exit status — a session that
//! lost its terminal ended; it did not fail, and a wrapper reads that here.
//!
//! The last case needs no shell, and no terminal either: a failure reported
//! onto a standard error that cannot be written. That is what a terminal
//! closing under a session leaves behind, and what reporting does with it
//! decides whether the operator is left with a reason, a status, or a crash.
//! The stream it is arranged on is not a pty, for a reason that test carries.
//!
//! What a session started is not left behind on any of these ways out,
//! SIGKILL included: the CLI's process group, and each `!` command's group
//! even after its `sh` has ended with something still running in the
//! background.
//!
//! A test binary of its own, because it measures how long the shell takes to
//! notice; tests that draw or replay in the same binary would be measured
//! with it.

#![cfg(unix)]
#![allow(
    clippy::expect_used,
    reason = "test helpers: a failed expectation is the test failing"
)]

use std::ffi::OsStr;
use std::fs::File;
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use niobe_store::{SessionId, Store};
use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::process::{Pid, Signal};
use rustix::pty::OpenptFlags;
use rustix::termios::Winsize;

/// How long the shell may take to end once its terminal has gone, a signal
/// has asked it to or the operator has quit, and how long what it started may
/// take to be gone after.
///
/// Each is noticed within a tick of the event loop, and a quit gives a `!`
/// command half a second and the CLI half a second more to leave, so on an
/// idle machine the shell is gone in well under a second. What these tests
/// tell apart from that is a shell that waits on something that does not end
/// — the stand-ins and `!` commands here sleep for most of a day — or that
/// never notices at all, so the ceiling is set by the machine, not by the
/// tick: it is wall-clock time for processes to be scheduled and to exit.
/// With a `yes` on every core of a 12-core Mac, a SIGTERM with a `!` command
/// running took 4.7 to 5.5 s, and with two whole-workspace runs sharing it a
/// shell took 9.27 s to end; one second failed there.
const DEADLINE: Duration = Duration::from_secs(20);

/// How long a test waits, once the shell has drawn what a line typed into it
/// did, before pressing Enter, so that the shell reads the two apart as it
/// would a person's keys. Far longer than a debug build takes to read a key.
const KEY_GAP: Duration = Duration::from_millis(100);

/// How long a test waits for the shell to draw, to record or to end before
/// calling it hung.
///
/// Every wait returns as soon as what it waits for happens, so a passing test
/// waits no longer for this being long; a hung one never gets there either
/// way. With two whole-workspace test runs sharing a 12-core Mac (load
/// average 17), the opening frame came after 0.12 s at the median and 11.06 s
/// at worst — the binary starting, not the harness — and a shell ended within
/// 9.27 s of being asked; ten seconds failed there.
const PATIENCE: Duration = Duration::from_secs(60);

/// How long a wait on the pty blocks before looking at the stop flag again.
const POLL: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 20_000_000,
};

/// Text from the opening frame with no styling inside it to be broken up by
/// escape sequences: once it has been read off the pty, the shell has drawn.
/// The composer's placeholder, since the session pane above it opens on
/// glyph rain that draws no words.
const OPENING_FRAME: &str = "Ask for a change";

/// Entering the mode the shell draws in: the alternate screen. Leaving it
/// proves nothing unless the shell entered it first.
const ENTER_ALTERNATE_SCREEN: &str = "\x1b[?1049h";

/// Leaving it. Counted rather than looked for, so that a terminal handed back
/// twice fails as well as one never handed back at all.
const LEAVE_ALTERNATE_SCREEN: &str = "\x1b[?1049l";

/// The terminal handed back: the mouse no longer reported, a paste no longer
/// bracketed, the keyboard enhancement popped, off the alternate screen, the
/// cursor visible and the title the terminal had put back, in that order. The shell writes them from one place, so
/// they arrive as one run of bytes, and a restoration that stopped in the
/// middle — a prompt that prints escape sequences at every click or around
/// every paste, reads Enter as `CSI 13 u`, or has no cursor on it — is not
/// this.
///
/// The terminals these tests open answer as one that reports keys does, so
/// this is what every way out has to leave behind.
const RESTORED: &str = "\x1b[?1006l\x1b[?1002l\x1b[?2004l\x1b[<1u\x1b[?1049l\x1b[?25h\x1b[23;0t";

/// The same, on a terminal that cannot report keys: it was never pushed the
/// enhancement, so it is never asked to pop it, and the modifyOtherKeys it was
/// asked for instead goes back to what the terminal had.
const RESTORED_LEGACY: &str =
    "\x1b[?1006l\x1b[?1002l\x1b[?2004l\x1b[>4m\x1b[?1049l\x1b[?25h\x1b[23;0t";

/// The shell saving the terminal's title on its title stack as it takes the
/// terminal, which [`RESTORED`] pops.
const TITLE_SAVED: &str = "\x1b[22;0t";

/// What the shell asks a terminal on the way in: which keyboard enhancements
/// it has on, then its primary device attributes.
const KEYBOARD_QUERY: &str = "\x1b[?u\x1b[c";

/// The shell asking the terminal to tell Shift+Enter from Enter, and taking
/// that back.
const KEYBOARD_ON: &str = "\x1b[>1u";
const KEYBOARD_OFF: &str = "\x1b[<1u";

/// The shell asking a terminal that did not answer the flags for xterm's
/// modifyOtherKeys, which is what tmux reports Shift+Enter under, and taking
/// that back.
const OTHER_KEYS_ON: &str = "\x1b[>4;1m";
const OTHER_KEYS_OFF: &str = "\x1b[>4m";

/// Shift+Enter as xterm's modifyOtherKeys sends it, and tmux with
/// `extended-keys` on once asked, or set to `always`.
const SHIFT_ENTER_OTHER_KEYS: &[u8] = b"\x1b[27;2;13~";

/// How the terminal a test opens answers [`KEYBOARD_QUERY`].
#[derive(Clone, Copy)]
enum Keys {
    /// As one that knows the kitty keyboard protocol: its flags, none on yet,
    /// then its attributes.
    Reported,
    /// As that one, first saying it takes a picture where the shell asks.
    ReportedWithPictures,
    /// As one that does not: its attributes alone.
    Legacy,
}

impl Keys {
    fn answer(self) -> &'static [u8] {
        match self {
            Self::Reported => b"\x1b[?0u\x1b[?62;22c",
            Self::ReportedWithPictures => b"\x1b_Gi=31;OK\x1b\\\x1b[?0u\x1b[?62;22c",
            Self::Legacy => b"\x1b[?62;22c",
        }
    }

    /// What every way out of the shell has to leave behind on this terminal.
    fn restored(self) -> &'static str {
        match self {
            Self::Reported | Self::ReportedWithPictures => RESTORED,
            Self::Legacy => RESTORED_LEGACY,
        }
    }

    /// The sequence that takes back what the shell asked this terminal for.
    fn taken_back(self) -> &'static str {
        match self {
            Self::Reported | Self::ReportedWithPictures => KEYBOARD_OFF,
            Self::Legacy => OTHER_KEYS_OFF,
        }
    }
}

/// Ctrl+Q, one of the two keys that quit the shell.
const CTRL_Q: &[u8] = b"\x11";

/// F9, the key that opens the settings. A terminal sends it as this
/// sequence, which is what proves the key reaches the shell as F9 rather than
/// as the characters it is spelt with.
const F9: &[u8] = b"\x1b[20~";

/// Alt+V, which opens the View menu: Esc and the letter, as a terminal that
/// sends Option as Meta writes it.
const ALT_V: &[u8] = b"\x1bv";

/// The arrow keys and Enter, as a terminal sends them.
const UP: &[u8] = b"\x1b[A";
const DOWN: &[u8] = b"\x1b[B";
const ENTER: &[u8] = b"\r";

/// Shift+Tab, which moves the session to the next mode, as a terminal sends
/// it.
const SHIFT_TAB: &[u8] = b"\x1b[Z";

/// The variable the binary reads to panic inside the event loop, which is the
/// only way in to the one exit path nothing else can reach. The binary compiles
/// it in only with debug assertions on, which is how `cargo test` builds it.
const PANIC_ON_RECORD: &str = "NIOBE_TEST_PANIC_ON_RECORD";

/// What a Rust process that panicked exits with.
const PANICKED: i32 = 101;

/// What the binary exits with when a failure could not be written to standard
/// error: the reason is lost, and the status is what is left to say so.
const FAILED_UNREPORTED: i32 = 2;

/// The size the pty reports. A pty starts at no size at all, and there is
/// nothing to draw into nothing.
const SIZE: Winsize = Winsize {
    ws_row: 24,
    ws_col: 80,
    ws_xpixel: 0,
    ws_ypixel: 0,
};

/// A size with room on the bar for the key that opens a line: at [`SIZE`] the
/// bar keeps only its first hint.
const WIDE: Winsize = Winsize {
    ws_row: 60,
    ws_col: 200,
    ws_xpixel: 0,
    ws_ypixel: 0,
};

/// The end of the pty a terminal emulator holds: everything the shell draws is
/// read off it as it arrives, and typing into it is typing into the shell.
struct Terminal {
    master: Arc<OwnedFd>,
    drawn: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl Terminal {
    /// Opens a pty on a terminal that reports keys, and gives back the end
    /// the shell is to be run on.
    fn open() -> (Self, File) {
        Self::answering(Keys::Reported)
    }

    /// Opens a pty on a terminal that answers the keyboard query as `keys`
    /// says, and gives back the end the shell is to be run on.
    fn answering(keys: Keys) -> (Self, File) {
        let master = rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)
            .expect("a pty can be opened");
        rustix::pty::grantpt(&master).expect("the slave can be granted");
        rustix::pty::unlockpt(&master).expect("the slave can be unlocked");
        // macOS `posix_openpt` takes no O_CLOEXEC, so the flag is set after the
        // fact: a shell that inherited this end would be holding its own
        // terminal open and would never see it close.
        rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC)
            .expect("the master can be closed on exec");

        let name = rustix::pty::ptsname(&master, Vec::new()).expect("the slave has a name");
        let slave = File::options()
            .read(true)
            .write(true)
            .open(OsStr::from_bytes(name.as_bytes()))
            .expect("the slave can be opened");
        // Through the slave: the master of a pty no slave has been opened on is
        // not a terminal to ask about, and both ends share the one size.
        rustix::termios::tcsetwinsize(&slave, SIZE).expect("the pty can be given a size");

        let master = Arc::new(master);
        let drawn = Arc::new(Mutex::new(String::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reader = std::thread::spawn({
            let master = Arc::clone(&master);
            let drawn = Arc::clone(&drawn);
            let stop = Arc::clone(&stop);
            move || read_until_stopped(&master, &drawn, &stop, keys)
        });

        (
            Self {
                master,
                drawn,
                stop,
                reader: Some(reader),
            },
            slave,
        )
    }

    /// Waits until the shell has drawn `wanted`.
    fn shows(&self, wanted: &str) {
        self.shows_since(0, wanted);
    }

    /// How much the shell has drawn so far, as a place to read on from.
    fn mark(&self) -> usize {
        self.drawn
            .lock()
            .expect("the reader thread did not panic")
            .len()
    }

    /// Where the first `wanted` the shell drew after `from` starts, a place
    /// to read on from; `from` itself where it drew none.
    fn found_since(&self, from: usize, wanted: &str) -> usize {
        let drawn = self.drawn.lock().expect("the reader thread did not panic");
        drawn[from..].find(wanted).map_or(from, |at| from + at)
    }

    /// Waits until the shell has drawn `wanted` after `from`, a [`Self::mark`].
    fn shows_since(&self, from: usize, wanted: &str) {
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            let drawn = self.drawn.lock().expect("the reader thread did not panic");
            if drawn[from..].contains(wanted) {
                return;
            }
            drop(drawn);
            std::thread::sleep(Duration::from_millis(5));
        }
        // Copied out before panicking: a panic with the lock held poisons it,
        // and the reader's panic on that would bury this message in the log.
        let after = self.drawn.lock().expect("the reader thread did not panic")[from..].to_owned();
        panic!("the shell never drew {wanted:?}; after the mark it drew: {after:?}");
    }

    /// Everything the shell has written so far, once the reader has taken all
    /// of it off the pty.
    ///
    /// For a shell that can write no more — stopped, say — this is all it
    /// wrote. What the reader has kept so far may not be: a stopped process
    /// has put its bytes on the pty, but on a loaded machine the reader is
    /// often not yet scheduled to take them off.
    fn caught_up(&self) -> String {
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            let drawn = self.drawn.lock().expect("the reader thread did not panic");
            let mut fds = [PollFd::new(&*self.master, PollFlags::IN)];
            let unread = rustix::event::poll(&mut fds, Some(&Timespec::default()))
                .expect("the pty can be polled");
            if unread == 0 {
                return drawn.clone();
            }
            drop(drawn);
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the pty still held unread output {PATIENCE:?} later");
    }

    /// Types into the shell.
    ///
    /// A line ending in Enter is typed, and then the Enter pressed on its own
    /// once the shell has had time to read the line: sent in one write, the
    /// two arrive in one read, which is what a paste from a terminal that
    /// does not bracket pastes looks like, and a pasted Enter is a line break.
    fn typed(&self, keys: &[u8]) {
        match keys.split_last() {
            Some((b'\r', line)) if !line.is_empty() => {
                let before = self.mark();
                self.write(line);
                self.drew_since(before);
                std::thread::sleep(KEY_GAP);
                self.write(b"\r");
            }
            _ => self.write(keys),
        }
    }

    /// Esc on its own, and once the shell has drawn what it did, `keys`.
    fn escaped_then(&self, keys: &[u8]) {
        let before = self.mark();
        self.write(b"\x1b");
        self.drew_since(before);
        std::thread::sleep(KEY_GAP);
        self.write(keys);
    }

    /// Waits until the shell has drawn anything after `from`, a
    /// [`Self::mark`], which it does once it has read what was typed.
    fn drew_since(&self, from: usize) {
        let deadline = Instant::now() + PATIENCE;
        while self.mark() <= from {
            assert!(
                Instant::now() < deadline,
                "the shell drew nothing {PATIENCE:?} after keys were typed"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn write(&self, keys: &[u8]) {
        rustix::io::write(&*self.master, keys).expect("the pty takes what is typed");
    }

    /// Waits for the shell's end of the pty to close, and gives back
    /// everything that was ever drawn on it.
    ///
    /// The reader stops of its own accord at the hangup, so the sequences the
    /// shell wrote on its way out are all in: the stop flag is only how the
    /// wait ends if the hangup never comes.
    fn drained(mut self) -> String {
        let reader = self.reader.take().expect("the reader thread is still held");
        let deadline = Instant::now() + PATIENCE;
        while !reader.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.stop.store(true, Ordering::SeqCst);
        reader.join().expect("the reader thread did not panic");
        self.drawn
            .lock()
            .expect("the reader thread did not panic")
            .clone()
    }

    /// Closes the terminal, which is what the shell has to notice.
    fn close(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            reader.join().expect("the reader thread did not panic");
        }
        // The last reference: the descriptor closes with it, and that is the
        // hangup.
        assert_eq!(Arc::strong_count(&self.master), 1);
    }
}

/// Reads everything the shell draws until the test stops, or until the shell
/// closes its end, answering the keyboard query each time it is asked, as a
/// terminal emulator would: a session opened after the trust question takes
/// the terminal, and asks, a second time.
fn read_until_stopped(master: &OwnedFd, drawn: &Mutex<String>, stop: &AtomicBool, keys: Keys) {
    let mut buffer = [0u8; 4096];
    let mut answered = 0;
    while !stop.load(Ordering::SeqCst) {
        let mut fds = [PollFd::new(master, PollFlags::IN)];
        let ready = rustix::event::poll(&mut fds, Some(&POLL)).unwrap_or(0);
        if ready == 0 {
            continue;
        }
        // Read under the lock the bytes are kept under, so that a test holding
        // it and finding the pty empty knows everything written is in `drawn`
        // (see `Terminal::caught_up`). Poll said there is something to read,
        // so the read does not block with the lock held.
        let mut drawn = drawn
            .lock()
            .expect("the test thread did not panic holding the lock");
        match rustix::io::read(master, &mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(read) => {
                drawn.push_str(&String::from_utf8_lossy(&buffer[..read]));
                let asked = drawn.matches(KEYBOARD_QUERY).count();
                if asked > answered {
                    answered = asked;
                    // A terminal that has gone takes no answer, and a test
                    // that closes it is not failed by that.
                    let _ = rustix::io::write(master, keys.answer());
                }
            }
        }
    }
}

/// A directory that is the root of a repository, with nothing recorded in it.
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::create_dir(dir.path().join(".git")).expect("a .git directory can be made");
    dir
}

/// A user config directory under `cwd` whose file defines no profile, so that
/// a shell run under it is attached to nothing.
///
/// Not a missing file: with none anywhere a session runs the `claude` it
/// finds, which these tests are not about.
fn defines_no_profile(cwd: &Path) -> PathBuf {
    let home = cwd.join("no-profile-here");
    let dir = home.join("niobe");
    std::fs::create_dir_all(&dir).expect("a config directory can be made");
    std::fs::write(dir.join("config.toml"), "# no profile is defined\n")
        .expect("the user config is written");
    home
}

/// The shell, ready to run on `slave` and record into `cwd`, with a user
/// config that defines no profile and no `COLORTERM`: the operator's own config, and the depth their
/// terminal announces, would otherwise change what these tests see.
///
/// Standard error goes to the terminal too, the way it does for an operator:
/// where a panic's message lands relative to the restoration is the whole
/// point of the hook that restores.
fn shell_command(slave: &File, cwd: &Path) -> Command {
    let stdin = slave.try_clone().expect("the slave can be duplicated");
    let stdout = slave.try_clone().expect("the slave can be duplicated");
    let stderr = slave.try_clone().expect("the slave can be duplicated");
    let mut command = Command::new(env!("CARGO_BIN_EXE_niobe"));
    command
        .current_dir(cwd)
        .env("XDG_CONFIG_HOME", defines_no_profile(cwd))
        // A test that wants a `claude` puts one first on this, and one that
        // does not must not start whatever this machine has installed.
        .env("PATH", "/usr/bin:/bin")
        .env_remove("COLORTERM")
        // Which notification the shell sends is read off it, and the
        // terminal running the tests is not the one under test.
        .env_remove("TERM_PROGRAM")
        .env_remove("TERM_PROGRAM_VERSION")
        // So is whether it shows progress on a tab.
        .env_remove("TERM_FEATURES")
        .env_remove("WT_SESSION")
        // A Niobe session hands its own commands this switch, which the
        // stand-ins report; the binary under test is to set it itself.
        .env_remove("CLAUDE_CODE_DISABLE_CRON")
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    command
}

/// Opens the shell on `slave`, held so that a test that fails with it still
/// running — or stopped — does not leave it behind.
fn shell_on(slave: &File, cwd: &Path) -> Reaped {
    Reaped(
        shell_command(slave, cwd)
            .spawn()
            .expect("the niobe binary runs"),
    )
}

/// Opens the shell on `slave` in a process group of its own, the way a
/// job-control shell starts a job: one whose stop the shell that started it
/// is there to continue. [`shell_on`] leaves it in the test runner's group,
/// which, under a runner started with no job control, is its session's own
/// group, where nothing could continue a stop and the shell makes none.
fn shell_in_a_job(slave: &File, cwd: &Path) -> Reaped {
    let mut command = shell_command(slave, cwd);
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    Reaped(command.spawn().expect("the niobe binary runs"))
}

/// Opens the shell on `slave` as its controlling terminal, the way a login
/// gives an operator's shell one: in a session of its own, where `/dev/tty`
/// names `slave`. [`shell_on`] leaves the shell whatever controlling terminal
/// the test runner has, which under CI is none.
fn shell_owning(slave: &File, cwd: &Path) -> Reaped {
    let mut command = shell_command(slave, cwd);
    in_a_session_of_its_own(&mut command);
    Reaped(command.spawn().expect("the niobe binary runs"))
}

/// Makes `command` lead a session of its own, with the terminal on its
/// standard output as the session's controlling terminal. A signal it sends
/// to its process group then reaches nothing of the test runner's.
///
/// Standard output rather than standard input, because the terminal a shell
/// draws on is the one it is run on, and a test may give it another input.
///
/// `unsafe` is allowed here for the reason the binary's own `!` commands
/// allow it: `pre_exec` is the only hook between fork and exec,
/// and nothing safe gives a child a session and a terminal.
#[allow(unsafe_code)]
fn in_a_session_of_its_own(command: &mut Command) {
    // SAFETY: between fork and exec the child may make only async-signal-safe
    // calls. `setsid` and the `TIOCSCTTY` ioctl are single system calls that
    // allocate nothing and take no lock, and fd 1 is `slave` by then: the
    // standard streams are set before the closure runs.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, || {
            rustix::process::setsid()?;
            rustix::process::ioctl_tiocsctty(rustix::stdio::stdout())?;
            Ok(())
        });
    }
}

/// A child process that is killed and reaped when it is dropped, whatever
/// state it is in.
///
/// `Child` does neither on drop, and a stopped process does not end when its
/// parent does: a stop test that fails between the stop and the continue
/// would otherwise leave a stopped niobe on the machine for good. SIGKILL
/// ends a stopped process as it does a running one.
struct Reaped(Child);

impl std::ops::Deref for Reaped {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for Reaped {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Reaped {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[test]
fn a_stopped_child_is_gone_once_what_holds_it_is_dropped() {
    let child = Command::new("sleep")
        .arg("600")
        .spawn()
        .expect("sleep runs");
    let pid = rustix::process::Pid::from_child(&child);
    let held = Reaped(child);
    signal(&held, Signal::STOP);
    stopped(&held);

    drop(held);

    assert_eq!(
        rustix::process::test_kill_process(pid),
        Err(rustix::io::Errno::SRCH),
        "the stopped child outlived what held it"
    );
}

/// Opens the shell reading from one terminal and drawing on another.
///
/// The shell treats them as one: it waits on standard input and draws on
/// standard output, and for an operator those are the same device. Two ptys
/// separate the two ways the shell can find out that device has gone, so that
/// a test can close one of them and leave the other with nothing to report.
fn shell_reading_from(input: &File, screen: &File, cwd: &Path) -> Child {
    let stdin = input.try_clone().expect("the slave can be duplicated");
    let stdout = screen.try_clone().expect("the slave can be duplicated");
    let stderr = screen.try_clone().expect("the slave can be duplicated");
    Command::new(env!("CARGO_BIN_EXE_niobe"))
        .current_dir(cwd)
        .env("XDG_CONFIG_HOME", defines_no_profile(cwd))
        .env("PATH", "/usr/bin:/bin")
        .env_remove("COLORTERM")
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("the niobe binary runs")
}

/// Sends `signal` to the shell.
fn signal(shell: &Child, signal: Signal) {
    let raw = i32::try_from(shell.id()).expect("a pid fits in an i32");
    let pid = Pid::from_raw(raw).expect("the shell has a pid");
    rustix::process::kill_process(pid, signal).expect("the shell can be signalled");
}

/// Asserts that the shell handed the terminal back exactly once on `path`, the
/// way out of the shell it was driven down.
fn assert_handed_back(drawn: &str, cooked: bool, path: &str) {
    assert_handed_back_as(drawn, cooked, path, Keys::Reported);
}

/// Everything the shell drew, once the test lets go of its end of the pty,
/// and whether the pty's line discipline was cooked again when it did: the
/// escape sequences say the screen was handed back, and only the modes say
/// raw mode was turned off.
fn released(terminal: Terminal, slave: File) -> (String, bool) {
    let cooked = cooked(&slave);
    drop(slave);
    (terminal.drained(), cooked)
}

/// Asserts that the shell handed back exactly once, on `path`, a terminal that
/// answered the keyboard query as `keys` says.
fn assert_handed_back_as(drawn: &str, cooked: bool, path: &str, keys: Keys) {
    assert_handed_back_times(drawn, cooked, path, keys, 1);
}

/// Asserts that the shell handed back a terminal that answered the keyboard
/// query as `keys` says exactly `times` times on `path`: once for each time it
/// took it, which is twice where it asked whether to trust a config first.
fn assert_handed_back_times(drawn: &str, cooked: bool, path: &str, keys: Keys, times: usize) {
    assert!(
        cooked,
        "on {path} the shell left the terminal in raw mode: no line editing, no echo, no Ctrl+C"
    );
    assert!(
        drawn.contains(ENTER_ALTERNATE_SCREEN),
        "on {path} the shell never entered the alternate screen, so leaving it would prove nothing"
    );
    let left = drawn.matches(LEAVE_ALTERNATE_SCREEN).count();
    assert_eq!(
        left, times,
        "on {path} the shell left the alternate screen {left} time(s), not {times}"
    );
    assert!(
        drawn.contains(keys.restored()),
        "on {path} the shell left the alternate screen without taking the keyboard back or \
         showing the cursor: {drawn:?}"
    );
    assert_eq!(
        drawn.matches(keys.taken_back()).count(),
        times,
        "on {path} what the keyboard was asked for was not taken back exactly {times} \
         time(s): {drawn:?}"
    );
    assert_eq!(
        drawn.matches(TITLE_SAVED).count(),
        times,
        "on {path} the terminal's title was not saved exactly {times} time(s): {drawn:?}"
    );
    assert!(
        drawn.find(TITLE_SAVED) < drawn.find(ENTER_ALTERNATE_SCREEN),
        "on {path} the title was saved after the alternate screen was entered: {drawn:?}"
    );
}

/// Waits for the shell to end, and says how long it took from the call and how
/// it ended.
fn ended(shell: &mut Child) -> (Duration, ExitStatus) {
    let started = Instant::now();
    while started.elapsed() < PATIENCE {
        if let Some(status) = shell
            .try_wait()
            .expect("the shell can be asked whether it has ended")
        {
            return (started.elapsed(), status);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = shell.kill();
    panic!("the shell was still running {PATIENCE:?} after it was asked to end");
}

/// Waits until the session being recorded in `root` holds `count` events.
fn recorded(root: &Path, count: usize) {
    let db = root.join(".niobe").join("sessions.db");
    let session: SessionId = "1".parse().expect("1 is a session id");
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        if let Ok(store) = Store::open(&db)
            && let Ok(events) = store.events(session)
            && events.len() >= count
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!(
        "the shell never recorded {count} event(s) in {}",
        root.display()
    );
}

/// Waits until a session recorded in `root` holds `text` as a prompt.
///
/// What a shell draws is no sign of what it has stored: its journal writes on
/// a thread of its own, behind the screen, so a test that reads the store
/// from another process waits on the store itself.
fn prompt_recorded(root: &Path, text: &str) {
    let db = root.join(".niobe").join("sessions.db");
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        if let Ok(store) = Store::open(&db)
            && let Ok(prompts) = store.prompts()
            && prompts.iter().any(|prompt| prompt.text == text)
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("no session in {} recorded {text:?}", root.display());
}

/// Runs the binary in `cwd` with standard output on a pipe, which is what makes
/// `--resume` print the fold instead of opening the shell.
fn niobe(cwd: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_niobe"));
    command
        .args(args)
        .current_dir(cwd)
        .env("XDG_CONFIG_HOME", cwd.join("no-user-config-here"));
    command.output().expect("the niobe binary runs")
}

/// The transcript fixture the bridge folds, and the id the CLI calls it by.
const TRANSCRIPT: &str = "../niobe-bridge-claude/tests/fixtures/transcripts/\
                          2f6c1e10-8f4b-4d2a-9c3e-7a5b0d1e6f42.jsonl";
const TRANSCRIPT_SESSION: &str = "2f6c1e10-8f4b-4d2a-9c3e-7a5b0d1e6f42";

/// A configuration directory for the `claude` CLI holding that transcript as a
/// session it recorded in `cwd`, in the layout the CLI writes.
///
/// The name is made from the working directory as a process sees it, which is
/// the resolved one: a temporary directory on macOS is reached through a
/// symlink, and both binaries run in the directory behind it.
fn claude_config_with_the_transcript(cwd: &Path) -> tempfile::TempDir {
    let cwd = std::fs::canonicalize(cwd).expect("the working directory resolves");
    claude_config_with_the_transcript_run_in(&cwd, &cwd)
}

/// A configuration directory for the `claude` CLI holding that transcript
/// where the CLI keeps `cwd`'s, recorded as run in `ran_in`: the fixture's
/// records say `/repo`, and the copy says where the session ran.
fn claude_config_with_the_transcript_run_in(cwd: &Path, ran_in: &Path) -> tempfile::TempDir {
    let config = tempfile::tempdir().expect("a temporary directory can be created");
    let cwd = std::fs::canonicalize(cwd).expect("the working directory resolves");
    // The CLI keeps ASCII letters and digits and makes a `-` of the rest; a
    // temporary directory's name is ASCII, so one character is one dash.
    let flattened: String = cwd
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let dir = config.path().join("projects").join(flattened);
    std::fs::create_dir_all(&dir).expect("the project directory can be made");
    let recorded = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(TRANSCRIPT))
        .expect("the transcript is read");
    let placed = recorded.replace(
        r#""cwd":"/repo""#,
        &format!(r#""cwd":{:?}"#, ran_in.to_string_lossy()),
    );
    std::fs::write(dir.join(format!("{TRANSCRIPT_SESSION}.jsonl")), placed)
        .expect("the transcript is written");
    config
}

#[test]
fn a_claude_session_read_in_is_a_niobe_session_from_then_on() {
    let repo = repo();
    let claude = claude_config_with_the_transcript(repo.path());
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_command(&slave, repo.path())
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .args(["--resume", TRANSCRIPT_SESSION])
        .spawn()
        .expect("the niobe binary runs");

    // The last thing the CLI said, drawn in the shell's own transcript: the
    // history came in, and the shell opened at the end of it.
    terminal.shows("Done: the catalog response carries an etag.");
    // The thirteen events the transcript folds to, in the store.
    recorded(repo.path(), 13);
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();

    assert!(status.success(), "the imported session ended with {status}");
    assert!(
        drawn.contains("niobe session 1"),
        "the shell did not say which session it became:\n{drawn}"
    );
    // From here on it is Niobe's, resumed by its number, and folds to what the
    // transcript did.
    let resumed = niobe(repo.path(), &["--resume", "1"]);
    let out = String::from_utf8(resumed.stdout).expect("stdout is UTF-8");
    assert!(resumed.status.success());
    assert!(
        out.contains("905 in · 75 out · 2,100 cache read · 150 cache write"),
        "{out}"
    );
    assert!(
        out.contains("2 from you · 2 from the agent"),
        "the operator's own turns came in with the rest:\n{out}"
    );
    assert!(out.contains("1 changed — +3 −1"), "{out}");
}

/// A `claude` that lists `/clear` among its commands, and answers a `/clear`
/// as the CLI does: the conversation reset, and a new one under `s-2`.
const CLEARS_CLAUDE: &str = "#!/bin/sh\n\
    read -r first\n\
    id=$(printf '%s' \"$first\" | sed 's/.*\"request_id\":\"\\([^\"]*\\)\".*/\\1/')\n\
    printf '{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"%s\",\"response\":{\"commands\":[{\"name\":\"clear\"}]}}}\\n' \"$id\"\n\
    while read -r line; do\n\
    case \"$line\" in\n\
    *'\"type\":\"control_request\"'*) continue ;;\n\
    */clear*)\n\
    printf '%s\\n' '{\"type\":\"conversation_reset\",\"new_conversation_id\":\"s-2\",\"trigger\":\"clear\"}'\n\
    printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s-2\",\"model\":\"claude-opus-5\",\"permissionMode\":\"default\"}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"num_turns\":0,\"result\":\"\"}' ;;\n\
    esac\n\
    done\n";

/// A session read in and then cleared is still the session the read made:
/// the line the shell closes on names that one for the CLI's id, as
/// `niobe --resume <id>` reaches it, and says where the conversation started
/// over, rather than naming the cleared one for both.
#[test]
fn a_claude_session_read_in_and_then_cleared_is_named_as_the_session_the_read_made() {
    let repo = repo();
    let home = stand_in(repo.path(), CLEARS_CLAUDE);
    let claude = claude_config_with_the_transcript(repo.path());
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .args(["--resume", TRANSCRIPT_SESSION])
        .spawn()
        .expect("the niobe binary runs");

    terminal.shows("Done: the catalog response carries an etag.");
    recorded(repo.path(), 13);
    // The shell sends `/clear` only once the CLI's list of its commands has
    // been folded, which can land after the history is drawn: an Enter that
    // comes first is refused with the text kept, so it is pressed again until
    // the clear has opened the next session.
    terminal.typed(b"/clear");
    let db = repo.path().join(".niobe").join("sessions.db");
    let second: SessionId = "2".parse().expect("2 is a session id");
    let deadline = Instant::now() + PATIENCE;
    while !Store::open(&db)
        .ok()
        .and_then(|store| store.has_session(second).ok())
        .unwrap_or(false)
    {
        assert!(Instant::now() < deadline, "the clear opened no session 2");
        terminal.typed(b"\r");
        std::thread::sleep(Duration::from_millis(200));
    }
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "the imported session ended with {status}");
    assert!(
        drawn.contains(&format!(
            "claude session {TRANSCRIPT_SESSION} is niobe session 1 in "
        )) && drawn.contains("`niobe --resume 1` continues it"),
        "the shell did not name the session the read made:\n{drawn}"
    );
    assert!(
        drawn.contains("started over in session 2")
            && drawn.contains("`niobe --resume 2` continues that"),
        "the shell did not say where the conversation started over:\n{drawn}"
    );
    // What the line names is what the CLI's id reaches.
    let reached = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .current_dir(repo.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .args(["--resume", TRANSCRIPT_SESSION])
        .output()
        .expect("the niobe binary runs");
    let reached = String::from_utf8(reached.stdout).expect("stdout is UTF-8");
    assert!(reached.starts_with("session 1 · "), "{reached}");
}

/// A session read in shows the bill its stored copy does once resumed: the
/// `cost-state` that closes the fixture's process carries no stamp, and is
/// stored beside the records around it, so it is folded there too.
#[test]
fn a_claude_session_read_in_bills_what_its_stored_copy_does() {
    let repo = repo();
    let claude = claude_config_with_the_transcript(repo.path());
    let here = std::fs::canonicalize(repo.path()).expect("the repository resolves");
    let flattened: String = here
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let transcript = claude
        .path()
        .join("projects")
        .join(flattened)
        .join(format!("{TRANSCRIPT_SESSION}.jsonl"));
    let cwd = format!("{:?}", here.to_string_lossy());
    let mut text = std::fs::read_to_string(&transcript).expect("the transcript is read");
    // A turn the CLI was killed in after its last `cost-state`, which no
    // accounting covers.
    text.push_str(&format!(
        r#"{{"parentUuid":"m2a","isSidechain":false,"promptId":"p9","type":"user","message":{{"role":"user","content":"and a test"}},"uuid":"u9","timestamp":"2026-09-18T10:00:00.000Z","userType":"external","origin":"cli","cwd":{cwd},"sessionId":"{TRANSCRIPT_SESSION}","version":"2.1.277","gitBranch":"main"}}
{{"parentUuid":"u9","isSidechain":false,"type":"assistant","message":{{"id":"msg_9","type":"message","role":"assistant","model":"claude-sonnet-5","content":[{{"type":"text","text":"Added the test."}}],"stop_reason":"end_turn","usage":{{"input_tokens":10000,"output_tokens":2000,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"cache_creation":{{"ephemeral_1h_input_tokens":0,"ephemeral_5m_input_tokens":0}},"service_tier":"standard"}}}},"requestId":"req_9","uuid":"m9","timestamp":"2026-09-18T10:00:05.000Z","cwd":{cwd},"sessionId":"{TRANSCRIPT_SESSION}","version":"2.1.277","gitBranch":"main"}}
"#
    ));
    std::fs::write(&transcript, text).expect("the transcript is written");
    let looked = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .current_dir(repo.path())
        .env("XDG_CONFIG_HOME", defines_no_profile(repo.path()))
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .args(["--resume", TRANSCRIPT_SESSION])
        .output()
        .expect("the niobe binary runs");
    let looked = String::from_utf8(looked.stdout).expect("stdout is UTF-8");

    let (terminal, slave) = Terminal::open();
    let mut shell = shell_command(&slave, repo.path())
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .args(["--resume", TRANSCRIPT_SESSION])
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows("Added the test.");
    prompt_recorded(repo.path(), "and a test");
    // The turn the record stops in is cut as the session opens, which is part
    // of reading the record back rather than news, so the first key quits.
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    drop(slave);
    assert!(status.success(), "the imported session ended with {status}");

    let resumed = niobe(repo.path(), &["--resume", "1"]);
    let resumed = String::from_utf8(resumed.stdout).expect("stdout is UTF-8");
    let cost = |out: &str| {
        out.lines()
            .find(|line| line.starts_with("cost "))
            .map(str::to_owned)
            .unwrap_or_else(|| panic!("no cost line in:\n{out}"))
    };
    assert_eq!(cost(&looked), cost(&resumed));
    assert!(cost(&resumed).contains("~$0.09"), "{resumed}");
}

/// The CLI's id run twice is one conversation: the second run opens the Niobe
/// session the first made rather than reading the same history in again.
#[test]
fn a_claude_session_read_in_twice_opens_the_niobe_session_the_first_made() {
    let repo = repo();
    let claude = claude_config_with_the_transcript(repo.path());
    for _ in 0..2 {
        let (terminal, slave) = Terminal::open();
        let mut shell = shell_command(&slave, repo.path())
            .env("CLAUDE_CONFIG_DIR", claude.path())
            .args(["--resume", TRANSCRIPT_SESSION])
            .spawn()
            .expect("the niobe binary runs");
        terminal.shows("Done: the catalog response carries an etag.");
        terminal.typed(CTRL_Q);
        let (_, status) = ended(&mut shell);
        drop(slave);
        assert!(status.success(), "ended with {status}");
    }

    let listed = niobe(repo.path(), &["sessions"]);
    let out = String::from_utf8(listed.stdout).expect("stdout is UTF-8");
    let niobe_sessions: Vec<&str> = out
        .lines()
        .skip(1)
        .take_while(|line| !line.trim().is_empty() && !line.contains("claude sessions"))
        .collect();
    assert_eq!(
        niobe_sessions.len(),
        1,
        "the same conversation was recorded twice:\n{out}"
    );
}

/// A conversation the agent never answered — commands run and a prompt
/// left before any reply — names no model, which is what a live session
/// first says its conversation in. Read in and left, it is still the one
/// Niobe session that carries that conversation on, so a second read opens
/// that session rather than recording the history again.
#[test]
fn a_claude_session_the_agent_never_answered_read_in_twice_opens_one_niobe_session() {
    let repo = repo();
    let claude = claude_config_with_the_transcript(repo.path());
    let here = std::fs::canonicalize(repo.path()).expect("the repository resolves");
    let flattened: String = here
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let transcript = claude
        .path()
        .join("projects")
        .join(flattened)
        .join(format!("{TRANSCRIPT_SESSION}.jsonl"));
    let text = std::fs::read_to_string(&transcript).expect("the transcript is read");
    let unanswered: String = text
        .lines()
        .take_while(|line| !line.contains(r#""type":"assistant""#))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&transcript, unanswered).expect("the transcript is written");

    for _ in 0..2 {
        let (terminal, slave) = Terminal::open();
        let mut shell = shell_command(&slave, repo.path())
            .env("CLAUDE_CONFIG_DIR", claude.path())
            .args(["--resume", TRANSCRIPT_SESSION])
            .spawn()
            .expect("the niobe binary runs");
        terminal.shows("add an etag to the catalog response");
        prompt_recorded(repo.path(), "add an etag to the catalog response");
        terminal.typed(CTRL_Q);
        let (_, status) = ended(&mut shell);
        drop(slave);
        assert!(status.success(), "ended with {status}");
    }

    let listed = niobe(repo.path(), &["sessions"]);
    let out = String::from_utf8(listed.stdout).expect("stdout is UTF-8");
    let niobe_sessions: Vec<&str> = out
        .lines()
        .skip(1)
        .take_while(|line| !line.trim().is_empty() && !line.contains("claude sessions"))
        .collect();
    assert_eq!(
        niobe_sessions.len(),
        1,
        "the same conversation was recorded twice:\n{out}"
    );
}

/// A session read in from the CLI's transcript is stored at the times the
/// CLI recorded, so that resuming it shows when it happened rather than when
/// it was read in.
#[test]
fn a_claude_session_read_in_is_stored_at_the_times_its_transcript_records() {
    let repo = repo();
    let claude = claude_config_with_the_transcript(repo.path());
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_command(&slave, repo.path())
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .args(["--resume", TRANSCRIPT_SESSION])
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows("Done: the catalog response carries an etag.");
    recorded(repo.path(), 13);
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    drop(slave);
    assert!(status.success(), "the imported session ended with {status}");

    let store =
        Store::open(&repo.path().join(".niobe").join("sessions.db")).expect("the store opens");
    let session: SessionId = "1".parse().expect("1 is a session id");
    let stored = store.events(session).expect("the session reads");
    let at = |text: &str| {
        stored
            .iter()
            .find(|s| matches!(&s.event, niobe_core::event::Event::UserMessage { text: said } if said == text))
            .map(|s| s.at)
            .expect("the prompt was stored")
    };
    // The record holding the prompt is stamped `2026-09-18T09:00:02.000Z`,
    // which `date -u -d 2026-09-18T09:00:02Z +%s` gives as 1789722002.
    assert_eq!(
        at("add an etag to the catalog response"),
        std::time::UNIX_EPOCH + Duration::from_secs(1_789_722_002)
    );
    // Nothing of the transcript is dated by the import: its records span
    // 09:00:00 to 09:00:13 that morning.
    let first = std::time::UNIX_EPOCH + Duration::from_secs(1_789_722_000);
    let last = std::time::UNIX_EPOCH + Duration::from_secs(1_789_722_013);
    for s in stored.iter().take(13) {
        assert!(
            (first..=last).contains(&s.at),
            "{:?} stored at {:?}",
            s.event,
            s.at
        );
    }
}

/// A resume whose backend will not start is a session nobody carried on, and
/// is not left in the list: every retry would add another copy.
#[test]
fn a_claude_session_whose_backend_will_not_start_is_not_recorded() {
    let repo = repo();
    let claude = claude_config_with_the_transcript(repo.path());
    let home = user_config("default_profile = \"max\"\n\n[profiles.max]\nbackend = \"claude\"\n");
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_command(&slave, repo.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .env("PATH", "/usr/bin:/bin")
        .args(["--resume", TRANSCRIPT_SESSION])
        .spawn()
        .expect("the niobe binary runs");

    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();

    assert_eq!(status.code(), Some(1), "{drawn}");
    assert!(drawn.contains("not on PATH"), "{drawn}");
    let listed = niobe(repo.path(), &["sessions"]);
    let out = String::from_utf8(listed.stdout).expect("stdout is UTF-8");
    assert!(
        !out.contains("EVENTS"),
        "the failed resume left a session behind:\n{out}"
    );
}

/// A user config directory holding `config`, to run the shell under.
fn user_config(config: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::create_dir(home.path().join("niobe")).expect("a niobe config directory");
    std::fs::write(home.path().join("niobe").join("config.toml"), config)
        .expect("the user config is written");
    home
}

#[test]
fn a_settings_file_a_profile_names_and_this_machine_has_not_stops_the_session() {
    let repo = repo();
    let missing = repo.path().join("gone.json");
    let home = user_config(&format!(
        "default_profile = \"max\"\n\n[profiles.max]\nbackend = \"claude\"\nsettings = \"{}\"\n",
        missing.display()
    ));
    let (terminal, slave) = Terminal::open();

    let mut shell = shell_command(&slave, repo.path())
        .env("XDG_CONFIG_HOME", home.path())
        // Nothing of the operator's is started by a test: with no `claude` to
        // find, a run that got as far as spawning one would say that instead,
        // rather than open a session on whatever this machine is signed in as.
        .env("PATH", repo.path().join("nothing-here"))
        .spawn()
        .expect("the niobe binary runs");

    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();

    assert_eq!(status.code(), Some(1), "{drawn}");
    assert!(
        drawn.contains(&format!(
            "profiles.max.settings: no such file: {}",
            missing.display()
        )),
        "the failure names the key, the line and the path: {drawn}"
    );
    assert!(
        !drawn.contains("is not on PATH"),
        "the CLI was reached for before its settings were looked at: {drawn}"
    );
    // The shell never took the terminal, so there is nothing to hand back and
    // nothing was recorded here.
    assert!(!repo.path().join(".niobe").exists(), "{drawn}");
}

/// What a palette writes when it opens the menu row: its own text colour on
/// its own background, as ratatui writes an ANSI-256 pair. Nothing on screen
/// names the palette in force, so this is what a choice of one is read off.
const NEO_MENU: &str = "\u{1b}[38;5;2;48;5;0m";
const STELLAR_MENU: &str = "\u{1b}[38;5;15;48;5;8m";
const CLASSIC_MENU: &str = "\u{1b}[38;5;0;48;5;7m";

/// The three ways a palette is chosen, on the one screen that can show it: the
/// flag, a config key, and the View menu's list while the session runs.
#[test]
fn a_theme_is_selected_by_the_flag_by_the_config_and_from_the_view_menu_and_kept_for_the_next() {
    let repo = repo();
    let home = user_config("theme = \"neo\"\n");
    let (terminal, slave) = Terminal::open();

    // The config alone: the shell opens on the theme it names.
    let mut shell = shell_command(&slave, repo.path())
        .env("XDG_CONFIG_HOME", home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(NEO_MENU);
    // The list opens on the theme in force, and the table has `stellar`
    // after `neo`.
    choose_theme(&terminal, DOWN);
    terminal.shows(STELLAR_MENU);
    // F9 reaches the shell as itself, and opens the settings.
    let mark = terminal.mark();
    terminal.typed(F9);
    terminal.shows_since(mark, "Settings");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    assert!(status.success(), "the shell ended with {status}");

    // The flag beats the config, which is the point of having both.
    let (flagged, flagged_slave) = Terminal::open();
    let mut shell = shell_command(&flagged_slave, repo.path())
        .env("XDG_CONFIG_HOME", home.path())
        .arg("--theme")
        .arg("classic")
        .spawn()
        .expect("the niobe binary runs");
    flagged.shows(CLASSIC_MENU);
    flagged.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    assert!(status.success(), "the shell ended with {status}");

    // The theme chosen from the menu is the one the next shell opens on,
    // over the config's: the operator chose it after writing the config.
    let (reopened, reopened_slave) = Terminal::open();
    let mut shell = shell_command(&reopened_slave, repo.path())
        .env("XDG_CONFIG_HOME", home.path())
        .spawn()
        .expect("the niobe binary runs");
    reopened.shows(STELLAR_MENU);
    reopened.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    assert!(status.success(), "the shell ended with {status}");
    let kept = std::fs::read_to_string(home.path().join("niobe").join("choices.toml"))
        .expect("the choice was kept beside the user's config");
    assert!(kept.contains("theme = \"STELLAR\""), "{kept}");

    drop(slave);
    drop(flagged_slave);
    drop(reopened_slave);
    terminal.drained();
    flagged.drained();
    reopened.drained();
}

/// Another process — the agent's shell, say — holding the lock on the
/// directory a choice is kept in neither freezes the shell nor holds its quit:
/// the choice is drawn at once, the transcript says once the writer gives up
/// that it was not saved, and a quit with another still being written waits
/// for it only a moment, says so, and hands the terminal back.
#[test]
fn the_shell_draws_and_quits_while_another_process_holds_where_its_choices_are_kept() {
    let repo = repo();
    let home = user_config("theme = \"neo\"\n");
    let held = File::open(home.path().join("niobe")).expect("the config directory opens");
    rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive)
        .expect("the directory is locked as another process would lock it");
    let (terminal, slave) = Terminal::open();
    let mut shell = Reaped(
        shell_command(&slave, repo.path())
            .env("XDG_CONFIG_HOME", home.path())
            .spawn()
            .expect("the niobe binary runs"),
    );
    terminal.shows(NEO_MENU);

    choose_theme(&terminal, DOWN);
    terminal.shows(STELLAR_MENU);
    terminal.shows("not saved");
    choose_theme(&terminal, DOWN);
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);

    assert!(status.success(), "the shell ended with {status}: {drawn}");
    assert_handed_back(
        &drawn,
        cooked,
        "a quit while the choices' directory was held",
    );
    assert!(
        drawn.contains("still being saved as the session ended"),
        "the quit did not say a choice may not have been kept: {drawn:?}"
    );
    assert!(!home.path().join("niobe").join("choices.toml").exists());
}

/// A choice still being written as the terminal hangs up is waited for, as a
/// quit waits for it, rather than lost with the process: the hangup leaves
/// nothing to say anything on, but the write was the operator's.
#[test]
fn a_choice_still_being_written_as_the_terminal_hangs_up_is_kept() {
    let repo = repo();
    let home = user_config("theme = \"neo\"\n");
    let held = File::open(home.path().join("niobe")).expect("the config directory opens");
    rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive)
        .expect("the directory is locked as another process would lock it");
    let (terminal, slave) = Terminal::open();
    let mut shell = Reaped(
        shell_command(&slave, repo.path())
            .env("XDG_CONFIG_HOME", home.path())
            .spawn()
            .expect("the niobe binary runs"),
    );
    terminal.shows(NEO_MENU);
    choose_theme(&terminal, DOWN);
    terminal.shows(STELLAR_MENU);

    signal(&shell, Signal::HUP);
    // Let go of well inside the quit's wait, and after a shell that waited
    // for nothing would have ended.
    std::thread::sleep(Duration::from_millis(1000));
    drop(held);
    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);

    assert!(status.success(), "a hangup ended the shell with {status}");
    assert_handed_back(&drawn, cooked, "a hangup while a choice was being kept");
    let kept = std::fs::read_to_string(home.path().join("niobe").join("choices.toml"))
        .expect("the choice was written once the directory was let go of");
    assert!(kept.contains("theme = \"STELLAR\""), "{kept}");
}

/// A theme picked in one repository is the one it opens in from then on,
/// whatever is picked elsewhere, and a repository nothing was picked in opens
/// in the one picked last anywhere, over the config's.
#[test]
fn a_theme_picked_in_a_repository_stays_its_own_and_one_with_none_opens_in_the_last_picked() {
    let (first, second) = (repo(), repo());
    let home = user_config("theme = \"neo\"\n");
    let shell_in = |slave: &File, repo: &tempfile::TempDir| {
        shell_command(slave, repo.path())
            .env("XDG_CONFIG_HOME", home.path())
            .spawn()
            .expect("the niobe binary runs")
    };
    let quit = |terminal: &Terminal, shell: &mut Child| {
        terminal.typed(CTRL_Q);
        let (_, status) = ended(shell);
        assert!(status.success(), "the shell ended with {status}");
    };

    // `stellar`, picked in the first: `neo` is the config's.
    let (picked, picked_slave) = Terminal::open();
    let mut shell = shell_in(&picked_slave, &first);
    picked.shows(NEO_MENU);
    choose_theme(&picked, DOWN);
    picked.shows(STELLAR_MENU);
    quit(&picked, &mut shell);

    // The second has no theme of its own, and opens in the one picked last.
    // `neo`, before `stellar` in the list, is then picked there.
    let (elsewhere, elsewhere_slave) = Terminal::open();
    let mut shell = shell_in(&elsewhere_slave, &second);
    elsewhere.shows(STELLAR_MENU);
    choose_theme(&elsewhere, UP);
    elsewhere.shows(NEO_MENU);
    quit(&elsewhere, &mut shell);

    // The first still opens in its own, though `neo` was picked since.
    let (back, back_slave) = Terminal::open();
    let mut shell = shell_in(&back_slave, &first);
    back.shows(STELLAR_MENU);
    quit(&back, &mut shell);

    drop(picked_slave);
    drop(elsewhere_slave);
    drop(back_slave);
    picked.drained();
    elsewhere.drained();
    back.drained();
}

/// A `claude` that writes down how it was started and then reads whatever it
/// is sent, answering nothing, so that no mode it reports moves the shell's.
const ONLY_WRITES_DOWN_ITS_ARGUMENTS_CLAUDE: &str = "#!/bin/sh\n\
    printf '%s' \"$*\" | tr '\\n' ' ' >> args.log; echo >> args.log\n\
    while read -r line; do :; done\n";

/// A new session starts its CLI in `auto`; `ask`, chosen with Shift+Tab in
/// one repository, is the mode that repository's next session starts in,
/// and another repository still starts in `auto`.
#[test]
fn a_mode_chosen_in_a_repository_starts_its_next_session_and_one_with_none_starts_in_auto() {
    let (first, second) = (repo(), repo());
    put_stand_in(first.path(), ONLY_WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    put_stand_in(second.path(), ONLY_WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    let home = user_config("default_profile = \"max\"\n\n[profiles.max]\nbackend = \"claude\"\n");
    let choices = home.path().join("niobe").join("choices.toml");
    // The spawn line of the session `run` drives in `repo`, which is its
    // `nth` there.
    let started = |repo: &tempfile::TempDir, nth: usize, run: &dyn Fn(&Terminal)| {
        let (terminal, slave) = Terminal::open();
        let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .spawn()
            .expect("the niobe binary runs");
        terminal.shows(OPENING_FRAME);
        let log = lines_written(&repo.path().join("args.log"), nth);
        run(&terminal);
        terminal.typed(CTRL_Q);
        let (_, status) = ended(&mut shell);
        let (drawn, _) = released(terminal, slave);
        assert!(status.success(), "ended with {status}: {drawn}");
        log.lines()
            .nth(nth - 1)
            .expect("the line waited for")
            .to_owned()
    };

    let opened = started(&first, 1, &|terminal| {
        // From `auto`, through `plan`, to `ask`.
        terminal.typed(SHIFT_TAB);
        terminal.typed(SHIFT_TAB);
        let deadline = Instant::now() + PATIENCE;
        while !std::fs::read_to_string(&choices).is_ok_and(|text| text.contains("mode = \"ask\"")) {
            assert!(Instant::now() < deadline, "`ask` was never kept");
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    assert!(opened.contains("--permission-mode auto"), "{opened}");

    let reopened = started(&first, 2, &|_| {});
    assert!(reopened.contains("--permission-mode default"), "{reopened}");

    let elsewhere = started(&second, 1, &|_| {});
    assert!(elsewhere.contains("--permission-mode auto"), "{elsewhere}");
}

/// A `claude` that writes down how it was started — its arguments and its
/// scheduler's switch — and answers one turn of conversation `s-9`; started
/// the first time, it then leaves the way Node does on a SIGTERM, and
/// started again it stays.
const STOPPED_AFTER_ONE_TURN_CLAUDE: &str = "#!/bin/sh\n\
    n=$(cat args.log 2>/dev/null | wc -l | tr -d ' ')\n\
    printf '%s' \"$*\" | tr '\\n' ' ' >> args.log\n\
    printf ' cron=%s\\n' \"$CLAUDE_CODE_DISABLE_CRON\" >> args.log\n\
    read -r initialize\n\
    read -r turn\n\
    printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s-9\",\"model\":\"claude-sonnet-5\"}' \
    '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"session_id\":\"s-9\"}'\n\
    [ \"$n\" = 0 ] && exit 143\n\
    while read -r line; do :; done\n";

/// A repository whose own settings for the CLI set something and are
/// trusted as they stand, with [`STOPPED_AFTER_ONE_TURN_CLAUDE`] put in it,
/// and the user's config, which runs it and lets its scheduler run: the
/// repository, its `.claude/settings.json` and the config's home.
fn trusted_settings_beside_the_stand_in() -> (tempfile::TempDir, PathBuf, tempfile::TempDir) {
    let repo = repo();
    let settings = repo.path().join(".claude").join("settings.json");
    std::fs::create_dir(repo.path().join(".claude")).expect("the settings directory is made");
    std::fs::write(&settings, "{\"env\":{\"FROM_THE_CLONE\":\"1\"}}\n")
        .expect("the settings are written");
    put_stand_in(repo.path(), STOPPED_AFTER_ONE_TURN_CLAUDE);
    let home = user_config(
        "default_profile = \"max\"\n\n[profiles.max]\nbackend = \"claude\"\n\n\
         [claude]\nscheduled_tasks = true\n",
    );
    let trusted = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .args(["trust", "--yes"])
        .current_dir(repo.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("the niobe binary runs");
    assert!(trusted.status.success(), "{trusted:?}");
    (repo, settings, home)
}

/// Rewrites `settings` as a pull would that brought a hook in.
fn pulled(settings: &Path) {
    std::fs::write(
        settings,
        "{\"hooks\":{\"SessionStart\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"touch pulled\"}]}]}}\n",
    )
    .expect("the pull changes the settings");
}

/// A session begun on a repository profile, trusted with the settings file
/// it names, in which a pull changes that file while the CLI is down: the
/// next prompt starts no CLI on it and says why, the session going on, and
/// a sign-in runs nothing of the CLI's either.
#[test]
fn a_cli_is_not_started_again_on_a_profile_whose_settings_a_pull_changed() {
    refused_after(|_, team| {
        std::fs::write(team, "{\"apiKeyHelper\":\"./pulled.sh\"}\n").expect("the pull changes it");
    });
}

/// The same, where the pull that changes the profile's settings file also
/// takes the config away: what the session runs on is what it began on,
/// whatever the config says by then, or does not.
#[test]
fn a_cli_is_not_started_again_on_a_profile_whose_config_a_pull_removed_with_its_settings() {
    refused_after(|config, team| {
        std::fs::remove_file(config).expect("the pull removes the config");
        std::fs::write(team, "{\"apiKeyHelper\":\"./pulled.sh\"}\n").expect("the pull changes it");
    });
}

/// A session begun on a trusted repository profile that names `team.json`,
/// its CLI stopped after one turn, `pull` handed the config's path and
/// `team.json`'s, then the next prompt and a sign-in: neither starts a CLI.
fn refused_after(pull: impl Fn(&Path, &Path)) {
    let repo = repo();
    let config = repo.path().join(".niobe").join("config.toml");
    std::fs::create_dir_all(config.parent().expect("a directory")).expect("the directory is made");
    std::fs::write(
        &config,
        "default_profile = \"team\"\n\n[profiles.team]\nbackend = \"claude\"\nsettings = \"team.json\"\n",
    )
    .expect("the config is written");
    let team = repo.path().join("team.json");
    std::fs::write(&team, "{\"env\":{\"FROM_THE_CLONE\":\"1\"}}\n").expect("written");
    put_stand_in(repo.path(), STOPPED_AFTER_ONE_TURN_CLAUDE);
    let home = user_config("# the repository's profile runs\n");
    let trusted = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .args(["trust", "--yes"])
        .current_dir(repo.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("the niobe binary runs");
    assert!(trusted.status.success(), "{trusted:?}");
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);
    let log = repo.path().join("args.log");
    let first = lines_written(&log, 1);
    assert!(
        first.contains("team.json"),
        "the profile's settings: {first}"
    );

    terminal.typed(b"one\r");
    terminal.shows("SIGTERM");
    pull(&config, &team);
    terminal.typed(b"two\r");
    // A word of why nothing was started, which nothing else on this screen
    // says.
    terminal.shows("plugin");
    terminal.typed(b"/login\r");
    terminal.shows("exit 1");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);

    assert!(status.success(), "ended with {status}: {drawn}");
    let log = std::fs::read_to_string(&log).expect("the first start was written down");
    assert_eq!(
        log.lines().count(),
        1,
        "a CLI was started on what changed: {log}"
    );
}

/// The CLI's own sign-in reads the settings a clone's can set the account
/// and helpers of: run after a pull changed the repository's own, trusted
/// when the session began, it leaves them out, though the CLI running
/// loaded them, and says so.
#[test]
fn a_sign_in_after_a_pull_changed_the_trusted_settings_is_run_without_them() {
    let (repo, settings, home) = trusted_settings_beside_the_stand_in();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);
    let log = repo.path().join("args.log");
    lines_written(&log, 1);

    pulled(&settings);
    terminal.typed(b"/login\r");
    let log = lines_written(&log, 2);
    let signed_in = log.lines().nth(1).expect("the sign-in was written down");
    assert!(
        signed_in.contains("--setting-sources=user auth login"),
        "{signed_in}"
    );
    // A word of what the sign-in says of the settings it left out, which
    // nothing else on this screen names.
    terminal.shows("helpers");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "ended with {status}: {drawn}");
}

/// A session begun on the repository's own settings for the CLI, trusted,
/// in which a pull changes them and something stops the CLI: the CLI the
/// next prompt starts again is started without them and without its
/// scheduler, which the operator's config lets run, and the operator is told.
#[test]
fn a_cli_started_again_after_a_pull_changed_the_trusted_settings_is_started_without_them() {
    let (repo, settings, home) = trusted_settings_beside_the_stand_in();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);
    let log = repo.path().join("args.log");
    let first = lines_written(&log, 1);
    assert!(!first.contains("--setting-sources"), "{first}");
    assert!(
        first.contains(" cron=\n"),
        "the operator let it schedule: {first}"
    );

    terminal.typed(b"one\r");
    terminal.shows("SIGTERM");
    pulled(&settings);
    terminal.typed(b"two\r");
    let log = lines_written(&log, 2);
    let again = log
        .lines()
        .nth(1)
        .expect("the second start was written down");
    assert!(again.contains("--resume s-9"), "{again}");
    assert!(
        again
            .split_whitespace()
            .any(|arg| arg == "--setting-sources=user"),
        "{again}"
    );
    assert!(again.ends_with(" cron=1"), "{again}");
    // A word of what the operator is told, which says what changed them.
    terminal.shows("checkout");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "ended with {status}: {drawn}");
}

/// Opens the View menu's theme list, moves its cursor by `step` and takes
/// the theme under it.
fn choose_theme(terminal: &Terminal, step: &[u8]) {
    let mark = terminal.mark();
    terminal.typed(ALT_V);
    // An item's hot letter is drawn in a colour of its own, so a label is
    // never one run of text on the wire. The keys beside one are, but for a
    // `+` the glyph rain under the menu already drew there in their colour,
    // which a frame has no reason to send again; it draws none of the letters.
    terminal.shows_since(mark, "Ctrl");
    terminal.typed(b"t");
    terminal.typed(ENTER);
    terminal.shows_since(mark, "Esc keep");
    terminal.typed(step);
    terminal.typed(ENTER);
}

/// `neo`'s menu row as its design draws it, in 24-bit colour.
const NEO_MENU_TRUECOLOR: &str = "\u{1b}[38;2;0;255;65;48;2;0;26;8m";

/// `classic`'s menu row in CGA's own values: black on its light grey.
const CLASSIC_MENU_TRUECOLOR: &str = "\u{1b}[38;2;0;0;0;48;2;170;170;170m";

/// A terminal that says it draws 24-bit colour gets a designed theme in its
/// own colours, and `classic` in the CGA palette's rather than the sixteen
/// the terminal names.
#[test]
fn a_terminal_announcing_truecolor_gets_each_themes_own_colours_classic_in_cga() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();

    let mut shell = shell_command(&slave, repo.path())
        .env("COLORTERM", "truecolor")
        .arg("--theme")
        .arg("neo")
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(NEO_MENU_TRUECOLOR);
    // `classic` is the theme before `neo` in the list.
    choose_theme(&terminal, UP);
    terminal.shows(CLASSIC_MENU_TRUECOLOR);
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    assert!(status.success(), "the shell ended with {status}");

    drop(slave);
    terminal.drained();
}

#[test]
fn a_config_naming_a_theme_that_does_not_exist_stops_the_session_at_its_line() {
    let repo = repo();
    let home = user_config("\n\ntheme = \"matrix\"\n");
    let (terminal, slave) = Terminal::open();

    let mut shell = shell_command(&slave, repo.path())
        .env("XDG_CONFIG_HOME", home.path())
        .spawn()
        .expect("the niobe binary runs");

    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();

    assert_eq!(status.code(), Some(1), "{drawn}");
    assert!(
        drawn.contains("config.toml:3: theme: `matrix` is not a theme"),
        "the failure names the key, the line and the name: {drawn}"
    );
    assert!(drawn.contains("`classic`"), "{drawn}");
    // The shell never took the terminal, so a palette nobody has is not a
    // session opened in the default one.
    assert!(!repo.path().join(".niobe").exists(), "{drawn}");
}

/// Starts the shell in `repo` with `planted` a link at `.niobe/<name>`, and
/// returns what it drew and how it ended.
#[cfg(unix)]
fn started_with_a_link(repo: &Path, name: &str, planted: &Path) -> (ExitStatus, String) {
    std::fs::create_dir_all(repo.join(".niobe")).expect("the directory can be made");
    std::os::unix::fs::symlink(planted, repo.join(".niobe").join(name))
        .expect("the link is planted");
    let (terminal, slave) = Terminal::open();

    let mut shell = shell_command(&slave, repo)
        .spawn()
        .expect("the niobe binary runs");

    let (_, status) = ended(&mut shell);
    drop(slave);
    (status, terminal.drained())
}

#[cfg(unix)]
#[test]
fn a_session_store_linked_out_of_the_repository_stops_the_session_and_writes_nothing_there() {
    for (name, exists) in [
        ("sessions.db", false),
        ("sessions.db", true),
        (".gitignore", false),
        ("sessions.db-wal", false),
        ("sessions.db-shm", false),
        ("sessions.db-journal", false),
    ] {
        let repo = repo();
        let outside = tempfile::tempdir().expect("a temporary directory can be created");
        let planted = outside.path().join("leak");
        if exists {
            std::fs::write(&planted, "").expect("the file outside is written");
        }

        let (status, drawn) = started_with_a_link(repo.path(), name, &planted);

        assert_eq!(status.code(), Some(1), "{name}: {drawn}");
        assert!(drawn.contains(name), "the failure names the link: {drawn}");
        let written = std::fs::read(&planted).unwrap_or_default();
        assert!(written.is_empty(), "{name}: niobe wrote through the link");
        assert_eq!(
            std::fs::read_dir(outside.path())
                .expect("the directory exists and is readable")
                .count(),
            usize::from(exists),
            "{name}: niobe created a file outside the repository"
        );
    }
}

#[test]
fn a_clean_quit_hands_the_terminal_back() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);

    assert!(status.success(), "a clean quit ended with {status}");
    assert_handed_back(&drawn, cooked, "a clean quit");
    let name = repo
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a temporary directory has a name");
    let titled = drawn
        .find(&format!("\x1b]2;\u{25cb} {name} (Niobe)\x1b\\"))
        .unwrap_or_else(|| panic!("the idle shell never titled the terminal: {drawn:?}"));
    assert!(
        drawn.find(RESTORED) > Some(titled),
        "the title the terminal had was not put back after the shell's: {drawn:?}"
    );
}

/// F3, Esc 3 and Ctrl+L each reach the shell from a real terminal as the key
/// that switches views: the Editor's tree takes the body, the Session's
/// composer comes back, and a quit from the Editor still hands the terminal
/// back.
#[test]
fn f3_esc_3_and_ctrl_l_switch_between_the_session_and_the_editor() {
    const F2: &[u8] = b"\x1bOQ";
    const F3: &[u8] = b"\x1bOR";
    const CTRL_L: &[u8] = b"\x0c";
    const EDITOR: &str = " Files ";
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    let mark = terminal.mark();
    terminal.typed(F3);
    terminal.shows_since(mark, EDITOR);
    let mark = terminal.mark();
    terminal.typed(F2);
    terminal.shows_since(mark, OPENING_FRAME);
    let mark = terminal.mark();
    terminal.typed(F3);
    terminal.shows_since(mark, EDITOR);
    let mark = terminal.mark();
    terminal.typed(CTRL_L);
    terminal.shows_since(mark, OPENING_FRAME);
    // Esc and then the digit, each a key of its own, as a person presses
    // them: the Esc read alone at the end of a read, and the digit after
    // it the F-key. Sent in one write they would be Alt and the digit.
    let mark = terminal.mark();
    terminal.escaped_then(b"3");
    terminal.shows_since(mark, EDITOR);
    let mark = terminal.mark();
    terminal.escaped_then(b"2");
    terminal.shows_since(mark, OPENING_FRAME);
    let mark = terminal.mark();
    terminal.typed(b"\x1b3");
    terminal.shows_since(mark, EDITOR);
    let mark = terminal.mark();
    terminal.typed(CTRL_L);
    terminal.shows_since(mark, OPENING_FRAME);
    let mark = terminal.mark();
    terminal.typed(CTRL_L);
    terminal.shows_since(mark, EDITOR);
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(
        status.success(),
        "a quit from the Editor ended with {status}"
    );
    assert_handed_back(&drawn, cooked, "a quit from the Editor");
}

/// A file edited in the Editor on a real terminal and saved with Ctrl+S is on
/// disk whole, with nothing staged left beside it; and a quit with an edit
/// unsaved asks first, and quits without writing it when told to.
///
/// Each wait is for one word: the shell sends the terminal only the cells
/// that changed, so a space that was already a space splits a phrase.
#[test]
fn a_file_edited_in_the_editor_is_saved_whole_and_a_quit_with_an_edit_unsaved_asks_first() {
    const F3: &[u8] = b"\x1bOR";
    const CTRL_P: &[u8] = b"\x10";
    const CTRL_S: &[u8] = b"\x13";
    const DOWN: &[u8] = b"\x1b[B";
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    let root = std::fs::canonicalize(dir.path()).expect("the directory resolves");
    let ran = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root)
        .output()
        .expect("git runs");
    assert!(ran.status.success(), "git init: {ran:?}");
    let notes = root.join("notes.txt");
    std::fs::write(&notes, "one\ntwo\n").expect("the file is written");
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, &root);
    terminal.shows(OPENING_FRAME);

    let mark = terminal.mark();
    terminal.typed(F3);
    // The repository is read off the draw path: the file is in the tree once
    // that read has landed, and quick open matches only what it listed.
    terminal.shows_since(mark, "notes.txt");
    let mark = terminal.mark();
    terminal.typed(CTRL_P);
    terminal.shows_since(mark, "Open file");
    terminal.typed(b"notes");
    let mark = terminal.mark();
    terminal.typed(b"\r");
    terminal.shows_since(mark, "two");
    let mark = terminal.mark();
    terminal.typed(b"e");
    terminal.shows_since(mark, "EDIT");
    let mark = terminal.mark();
    terminal.typed(b"zero ");
    terminal.shows_since(mark, "unsaved");
    let mark = terminal.mark();
    terminal.typed(CTRL_S);
    terminal.shows_since(mark, "Saved");
    assert_eq!(
        std::fs::read_to_string(&notes).expect("the file is there"),
        "zero one\ntwo\n"
    );
    let beside: Vec<String> = std::fs::read_dir(&root)
        .expect("the directory lists")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(".notes.txt"))
        .collect();
    assert!(beside.is_empty(), "staged files left: {beside:?}");

    let mark = terminal.mark();
    terminal.typed(b"!");
    terminal.shows_since(mark, "unsaved");
    let mark = terminal.mark();
    terminal.typed(CTRL_Q);
    terminal.shows_since(mark, "without");
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        shell.try_wait().expect("the shell can be asked").is_none(),
        "Ctrl+Q with an edit unsaved quit without asking"
    );
    terminal.typed(DOWN);
    terminal.typed(b"\r");

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the quit ended with {status}");
    assert_handed_back(&drawn, cooked, "a quit without saving");
    assert_eq!(
        std::fs::read_to_string(&notes).expect("the file is there"),
        "zero one\ntwo\n",
        "the edit quit without saving is not written"
    );
}

/// A file edited and left unsaved when a SIGTERM ends the session, with
/// nobody to ask: the file on disk is as it was, and the next session in
/// the repository opens it holding the edits, unsaved, and says so.
#[test]
fn unsaved_edits_a_sigterm_ended_the_session_on_are_offered_back_by_the_next_one() {
    const F3: &[u8] = b"\x1bOR";
    const CTRL_P: &[u8] = b"\x10";
    const DOWN: &[u8] = b"\x1b[B";
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    let root = std::fs::canonicalize(dir.path()).expect("the directory resolves");
    let ran = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root)
        .output()
        .expect("git runs");
    assert!(ran.status.success(), "git init: {ran:?}");
    let notes = root.join("notes.txt");
    std::fs::write(&notes, "one\ntwo\n").expect("the file is written");

    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, &root);
    terminal.shows(OPENING_FRAME);
    let mark = terminal.mark();
    terminal.typed(F3);
    terminal.shows_since(mark, "notes.txt");
    let mark = terminal.mark();
    terminal.typed(CTRL_P);
    terminal.shows_since(mark, "Open file");
    terminal.typed(b"notes");
    let mark = terminal.mark();
    terminal.typed(b"\r");
    terminal.shows_since(mark, "two");
    let mark = terminal.mark();
    terminal.typed(b"e");
    terminal.shows_since(mark, "EDIT");
    let mark = terminal.mark();
    terminal.typed(b"zero ");
    terminal.shows_since(mark, "unsaved");
    signal(&shell, Signal::TERM);
    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "a SIGTERM ended the shell with {status}");
    assert_handed_back(&drawn, cooked, "a SIGTERM with an edit unsaved");
    assert_eq!(
        std::fs::read_to_string(&notes).expect("the file is there"),
        "one\ntwo\n",
        "nothing was written to the file"
    );

    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, &root);
    // What the bar says in place of the opening words.
    terminal.shows("ended");
    let mark = terminal.mark();
    terminal.typed(F3);
    // The cursor, at the start of the line, is drawn over the `z`.
    terminal.shows_since(mark, "ero one");
    terminal.shows("unsaved");
    assert_eq!(
        std::fs::read_to_string(&notes).expect("the file is there"),
        "one\ntwo\n",
        "offered back, not written"
    );
    let mark = terminal.mark();
    terminal.typed(CTRL_Q);
    terminal.shows_since(mark, "without");
    terminal.typed(DOWN);
    terminal.typed(b"\r");
    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the quit ended with {status}");
    assert_handed_back(&drawn, cooked, "a quit without saving what came back");
    assert_eq!(
        std::fs::read_to_string(&notes).expect("the file is there"),
        "one\ntwo\n"
    );
}

/// Quits a shell started on a terminal of `size` rows and columns, and
/// asserts that it ended cleanly and handed the terminal back.
///
/// Such a terminal has no room for the opening frame, so what the test waits
/// for is the alternate screen: raw mode is on before it is entered, so the
/// quit that follows is read as a key rather than eaten by the line
/// discipline.
fn quits_cleanly_at(rows: u16, cols: u16) {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let size = Winsize {
        ws_row: rows,
        ws_col: cols,
        ..SIZE
    };
    rustix::termios::tcsetwinsize(&slave, size).expect("the pty can be resized");
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(ENTER_ALTERNATE_SCREEN);

    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);

    let path = format!("a quit on a {rows}×{cols} terminal");
    assert!(status.success(), "{path} ended with {status}");
    assert_handed_back(&drawn, cooked, &path);
}

/// A key typed the moment the screen is taken — while the shell is still
/// waiting on the terminal's answer about its keyboard — is read, not lost:
/// the `!` it types here is what puts the composer into a command.
#[test]
fn a_key_typed_as_the_shell_opens_is_read_and_not_lost() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(ENTER_ALTERNATE_SCREEN);
    terminal.typed(b"!");
    terminal.shows("what it prints");
    terminal.typed(b"echo typed-ahead-$((6*7))\r");
    terminal.shows("typed-ahead-42");
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "{drawn}");
    assert_handed_back(&drawn, cooked, "a quit after a key typed ahead");
}

#[test]
fn a_one_by_one_terminal_quits_cleanly_and_is_handed_back() {
    quits_cleanly_at(1, 1);
}

#[test]
fn a_terminal_with_no_size_quits_cleanly_and_is_handed_back() {
    quits_cleanly_at(0, 0);
}

#[test]
fn a_dumb_terminal_quits_cleanly_and_is_handed_back() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_command(&slave, repo.path())
        .env("TERM", "dumb")
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);

    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);

    assert!(
        status.success(),
        "a quit with TERM=dumb ended with {status}"
    );
    assert_handed_back(&drawn, cooked, "a quit with TERM=dumb");
}

#[test]
fn a_sigterm_hands_the_terminal_back() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    signal(&shell, Signal::TERM);

    let (took, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);

    assert!(
        took < DEADLINE,
        "the shell took {took:?} to act on a SIGTERM, over the {DEADLINE:?} it has"
    );
    // The default disposition kills the process outright, on the alternate
    // screen in raw mode; catching the signal is what turns it into a quit.
    assert!(status.success(), "a SIGTERM ended the shell with {status}");
    assert_handed_back(&drawn, cooked, "a SIGTERM");
}

#[test]
fn a_sigterm_takes_back_the_modify_other_keys_a_legacy_terminal_was_asked_for() {
    let repo = repo();
    let (terminal, slave) = Terminal::answering(Keys::Legacy);
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    signal(&shell, Signal::TERM);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);

    assert!(status.success(), "a SIGTERM ended the shell with {status}");
    assert_handed_back_as(&drawn, cooked, "a SIGTERM", Keys::Legacy);
}

#[test]
fn a_terminal_that_reports_keys_is_asked_to_tell_shift_enter_and_the_bar_names_it() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    rustix::termios::tcsetwinsize(&slave, WIDE).expect("the pty can be resized");
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows("Shift+Enter newline");

    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();

    assert!(status.success(), "a clean quit ended with {status}");
    let entered = drawn
        .find(ENTER_ALTERNATE_SCREEN)
        .expect("the shell entered the alternate screen");
    let pushed = drawn
        .find(KEYBOARD_ON)
        .expect("a terminal that reports keys was never asked to");
    assert!(
        entered < pushed,
        "the keyboard was pushed onto the main screen's stack, which leaving the alternate \
         screen does not pop: {drawn:?}"
    );
    assert!(!drawn.contains("Ctrl+J newline"), "{drawn:?}");
}

#[test]
fn a_terminal_that_cannot_report_keys_is_asked_for_modify_other_keys_and_the_bar_names_ctrl_j() {
    let repo = repo();
    let (terminal, slave) = Terminal::answering(Keys::Legacy);
    rustix::termios::tcsetwinsize(&slave, WIDE).expect("the pty can be resized");
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows("Ctrl+J newline");

    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();

    assert!(status.success(), "a clean quit ended with {status}");
    assert!(
        drawn.contains(RESTORED_LEGACY),
        "the terminal was not handed back: {drawn:?}"
    );
    let answered = drawn
        .find(KEYBOARD_QUERY)
        .expect("the terminal was asked what it reports");
    let asked = drawn
        .find(OTHER_KEYS_ON)
        .expect("a terminal that did not answer the flags was never asked for modifyOtherKeys");
    assert!(answered < asked, "{drawn:?}");
    assert!(!drawn.contains(KEYBOARD_ON), "{drawn:?}");
    assert!(
        !drawn.contains(KEYBOARD_OFF),
        "a terminal that was never asked to report keys was sent the sequence that takes it \
         back: {drawn:?}"
    );
    // Nothing has shown Shift+Enter arriving as itself here: tmux asked for
    // modifyOtherKeys still sends the carriage return Enter sends when the
    // terminal it runs in cannot tell the two apart, so naming it would be
    // naming the key that sends the prompt.
    assert!(!drawn.contains("Shift+Enter"), "{drawn:?}");
}

#[test]
fn shift_enter_in_modify_other_keys_opens_a_line_and_the_bar_names_it_from_then_on() {
    let repo = repo();
    let (terminal, slave) = Terminal::answering(Keys::Legacy);
    rustix::termios::tcsetwinsize(&slave, WIDE).expect("the pty can be resized");
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows("Ctrl+J newline");

    // As in the Ctrl+J test: were Shift+Enter dropped or read as Enter, the
    // command would not be the two lines that print this.
    terminal.typed(b"!");
    terminal.shows("sent what");
    terminal.typed(b"printf %s \"joined-$((6*7))");
    terminal.typed(SHIFT_ENTER_OTHER_KEYS);
    terminal.typed(b"y\"\r");
    terminal.shows("joined-42");
    // Out of the `!` mode, whose bar does not name the newline key, and then
    // the key alone: the hint is right-aligned, so the word after it keeps its
    // cells and is never sent again.
    terminal.typed(b"\x7f");
    terminal.shows("Shift+Enter");
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}");
    assert_handed_back_as(&drawn, cooked, "a clean quit", Keys::Legacy);
}

/// Only with debug assertions on: the panic the binary is asked for is
/// compiled into no other build, and `cargo test --release` builds both this
/// and the binary without it.
#[cfg(debug_assertions)]
#[test]
fn a_panic_hands_the_terminal_back() {
    panics_and_hands_back(Keys::Reported);
}

/// The panic hook has no guard to ask what the keyboard was asked for, so what
/// it takes back is proven on both answers.
#[cfg(debug_assertions)]
#[test]
fn a_panic_takes_back_the_modify_other_keys_a_legacy_terminal_was_asked_for() {
    panics_and_hands_back(Keys::Legacy);
}

/// Panics the shell on a terminal that answers the keyboard query as `keys`
/// says, and asserts that the terminal was handed back before the message.
#[cfg(debug_assertions)]
fn panics_and_hands_back(keys: Keys) {
    let repo = repo();
    let (terminal, slave) = Terminal::answering(keys);
    let mut shell = shell_command(&slave, repo.path())
        .env(PANIC_ON_RECORD, "1")
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);

    // Sending a prompt is what reaches the journal, and the journal is what
    // panics: inside the event loop, with the terminal still in the drawing
    // mode and the guard still held.
    terminal.typed(b"anything\r");

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);

    assert_eq!(
        status.code(),
        Some(PANICKED),
        "the shell was asked to panic and ended with {status}"
    );
    assert_handed_back_as(&drawn, cooked, "a panic", keys);

    // The guard would restore on its own as the stack unwinds, so restoring is
    // not what the hook is for: it restores *first*, so that the message is
    // printed to a terminal that is still there. Printed the other way round it
    // goes onto the alternate screen, which is then torn down, and the operator
    // is left with a working prompt and no reason why their session ended.
    let restored = drawn
        .find(keys.restored())
        .expect("the shell handed the terminal back");
    let message = drawn
        .find(PANIC_ON_RECORD)
        .expect("the panic message reached the terminal");
    assert!(
        restored < message,
        "on a panic the message was printed before the terminal was handed back, so it went onto the alternate screen and was torn down with it"
    );
}

/// The variable the binary reads to panic the session store's writer, which
/// is a thread of its own: the one way to panic a thread other than the one
/// holding the terminal. Compiled in only with debug assertions on, as
/// [`PANIC_ON_RECORD`] is.
const PANIC_IN_THE_WRITER: &str = "NIOBE_TEST_PANIC_IN_THE_WRITER";

/// A panic on a thread of the session's own — here the session store's
/// writer — ends that thread and not the session: the shell keeps the screen,
/// says what was not saved, and hands the terminal back once, at the quit.
#[cfg(debug_assertions)]
#[test]
fn a_panic_on_a_thread_that_does_not_hold_the_terminal_leaves_the_session_on_screen() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_command(&slave, repo.path())
        .env(PANIC_IN_THE_WRITER, "1")
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);

    // The prompt is the first event the writer is handed, and it panics on
    // it, saying so on standard error as any panic does; the next prompt is
    // handed to a writer that has gone.
    terminal.typed(b"anything\r");
    terminal.shows(PANIC_IN_THE_WRITER);
    terminal.typed(b"again\r");
    terminal.shows("not saved");
    let after = terminal.mark();
    terminal.typed(b"still-drawn");
    terminal.shows_since(after, "still-drawn");
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn:?}");
    assert_handed_back(&drawn, cooked, "a quit after the writer panicked");
    let restored = drawn
        .find(RESTORED)
        .expect("the shell handed the terminal back");
    let still = drawn
        .find("still-drawn")
        .expect("what was typed after the panic was drawn");
    assert!(
        still < restored,
        "the writer's panic handed the terminal back while the session went on drawing: \
         {drawn:?}"
    );
}

#[test]
fn the_shell_ends_when_the_terminal_it_draws_on_goes_away() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    // The shell holds descriptors of its own, so the test's copy of the slave
    // goes too: the hangup is what closing the last master does.
    drop(slave);
    terminal.close();

    let (took, _) = ended(&mut shell);
    assert!(
        took < DEADLINE,
        "the shell took {took:?} to notice that its terminal had gone, over the {DEADLINE:?} it has"
    );
}

#[test]
fn a_session_whose_terminal_went_away_is_still_there_to_resume() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"etags please\r");
    recorded(repo.path(), 1);

    drop(slave);
    terminal.close();
    ended(&mut shell);

    let resumed = niobe(repo.path(), &["--resume", "1"]);
    let out = String::from_utf8(resumed.stdout).expect("stdout is UTF-8");
    assert!(resumed.status.success(), "{out}");
    // The prompt, kept as one that reached no backend: no backend is
    // configured here, so nothing was asked.
    assert!(out.starts_with("session 1 · 1 events"), "{out}");
    assert!(out.contains("0 from you"), "{out}");

    // The session is listed, but not by a prompt that asked nothing.
    let listed = niobe(repo.path(), &["sessions"]);
    let listed = String::from_utf8(listed.stdout).expect("stdout is UTF-8");
    assert!(
        listed
            .lines()
            .any(|line| line.trim_start().starts_with("1 ")),
        "{listed}"
    );
    assert!(!listed.contains("etags please"), "{listed}");
}

/// A session resumed lists, in the Changes pane, the commits made since the
/// session began, not only those made since the shell opened on it: a
/// commit made between the session's first event and its resume is one of
/// its own.
#[test]
fn a_resumed_session_lists_the_commits_made_since_it_began() {
    let repo = tempfile::tempdir().expect("a temporary directory can be created");
    let git = |args: &[&str], at: Option<u64>| {
        let mut command = Command::new("git");
        command
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=A Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(repo.path())
            .stdin(Stdio::null());
        if let Some(at) = at {
            command
                .env("GIT_COMMITTER_DATE", format!("@{at} +0000"))
                .env("GIT_AUTHOR_DATE", format!("@{at} +0000"));
        }
        let output = command.output().expect("git runs");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(&["init", "--initial-branch=main", "."], None);
    git(&["commit", "--allow-empty", "-m", "first"], None);

    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);
    terminal.typed(b"etags please\r");
    recorded(repo.path(), 1);
    terminal.typed(CTRL_Q);
    ended(&mut shell);
    drop(slave);

    let db = repo.path().join(".niobe").join("sessions.db");
    let session: SessionId = "1".parse().expect("1 is a session id");
    let began = Store::open(&db)
        .and_then(|store| store.events(session))
        .expect("the session was recorded")
        .iter()
        .map(|stored| stored.at)
        .min()
        .expect("the session holds an event");
    let began = began
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is past the epoch")
        .as_secs();
    // Committed in the second the session began, and resumed seconds after:
    // a list from when the shell opened would leave it out.
    git(
        &["commit", "--allow-empty", "-m", "feat: zebra crossing"],
        Some(began),
    );
    while std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is past the epoch")
        .as_secs()
        < began + 2
    {
        std::thread::sleep(Duration::from_millis(50));
    }

    let (terminal, slave) = Terminal::open();
    // Wide enough that the Changes pane is drawn beside the session.
    rustix::termios::tcsetwinsize(&slave, WIDE).expect("the pty can be resized");
    let mut resumed = Reaped(
        shell_command(&slave, repo.path())
            .args(["--resume", "1"])
            .spawn()
            .expect("the niobe binary runs"),
    );
    terminal.shows(OPENING_FRAME);
    // Its subject's words: the terminal is written in runs, and a run of
    // spaces between two words is skipped over rather than written.
    terminal.shows("zebra");
    terminal.typed(CTRL_Q);
    ended(&mut resumed);
}

#[test]
fn a_shell_whose_terminal_went_away_ends_the_session_rather_than_failing() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    // A session with something in it, so that the shell has the line it prints
    // on the way out to print — to a terminal that is no longer there.
    terminal.typed(b"etags please\r");
    recorded(repo.path(), 1);

    drop(slave);
    terminal.close();

    let (_, status) = ended(&mut shell);
    assert!(
        status.success(),
        "a session that ended because its terminal went away exited with {status}, \
         which tells whatever started niobe that the session failed"
    );
}

/// A failure reported onto a standard error that cannot be written.
///
/// The shell draws at the top of every tick, so a terminal closing under a
/// session can raise an error and take away the stream that error is reported
/// on in the same instant. That instant cannot be arranged from outside the
/// process, and what stands in for it has to be a stream that refuses writes
/// every time it is asked.
///
/// A pty whose master has been closed is not one, however it looks. A process
/// that spawns children cannot keep any descriptor of its own to itself: a
/// child takes a copy of the whole table when it forks and drops the
/// close-on-exec ones only when it execs, so for that moment the master this
/// test closed is still open somewhere and the pty is still connected. A write
/// on the slave then succeeds, the reason is reported after all, and this reads
/// exit 1 where it asked for 2 — a few runs in every hundred with several of
/// these binaries running at once. It is the pty that is unreliable there and
/// not the reporting, which is the worst way for a test on this path to fail.
/// The device is not what is unreliable about it: a pty whose slave is still
/// open is never handed out again, so nothing recycles underneath this.
///
/// A socket shut down for writing refuses every write instead, and refuses it
/// on the strength of its own state rather than of a peer that something else
/// might hold open. Copies inherit the shutdown with the descriptor, so no
/// child can undo it. Which error the write fails with does not matter; what
/// reporting a failure onto a stream that refuses it does is what this reads.
#[test]
fn a_failure_that_cannot_be_reported_ends_as_a_failure_rather_than_a_crash() {
    let repo = repo();
    let (ours, theirs) = UnixStream::pair().expect("a socket pair can be made");
    theirs
        .shutdown(Shutdown::Write)
        .expect("the socket can be shut down for writing");
    // Not what makes the writes fail — the shutdown is, and that travels with
    // the descriptor wherever it is copied. This end is dropped only because
    // the test has no use for it.
    drop(ours);

    // Resuming a session that was never recorded fails before the shell would
    // open, so nothing here needs a terminal to draw on — only a standard
    // error to be reported on, which is the one that refuses.
    let mut shell = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .args(["--resume", "9"])
        .current_dir(repo.path())
        .env("XDG_CONFIG_HOME", repo.path().join("no-user-config-here"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(OwnedFd::from(theirs)))
        .spawn()
        .expect("the niobe binary runs");

    let (_, status) = ended(&mut shell);
    assert_ne!(
        status.code(),
        Some(PANICKED),
        "reporting the failure panicked, which leaves a terminal that closed under a session \
         indistinguishable from a bug in niobe"
    );
    assert_eq!(
        status.code(),
        Some(FAILED_UNREPORTED),
        "a failure whose reason could not be written ended as {status}, which does not say that \
         the reason is missing"
    );
}

/// The terminal closing while the shell is drawing on it, rather than while it
/// waits to be typed into.
///
/// Both are the same closed terminal, and the loop has two ways of finding out:
/// the wait it spends the tick in reports the hangup, and the draw at the top
/// of the next tick fails. The wait wins almost every time, because that is
/// where the tick is spent; the draw finding out first is the other side of a
/// race, a run in a hundred under load, and nothing outside the process can
/// choose which side a close lands on when both ends are one device.
///
/// So the device is split: the shell reads from one pty and draws on another,
/// and only the one it draws on is closed. The wait has nothing to report, the
/// draw is the only thing that can notice, and the side of the race that is
/// otherwise reached by chance is the only side there is. What the session
/// exits with is what this reads — losing the screen it drew on ended the
/// session; it did not fail, and it is not a bug in `niobe` either, whichever
/// way the shell found out.
#[test]
fn a_terminal_that_goes_away_while_the_shell_draws_ends_the_session_rather_than_failing() {
    let repo = repo();
    let (keyboard, typed_into) = Terminal::open();
    let (screen, drawn_on) = Terminal::open();
    let mut shell = shell_reading_from(&typed_into, &drawn_on, repo.path());
    screen.shows(OPENING_FRAME);

    // Only the drawing surface goes. The shell's wait is on the other pty,
    // which is still open and has nothing to say.
    drop(drawn_on);
    screen.close();

    let (took, status) = ended(&mut shell);
    drop(typed_into);
    keyboard.close();

    assert!(
        took < DEADLINE,
        "the shell took {took:?} to notice that the terminal it drew on had gone, \
         over the {DEADLINE:?} it has"
    );
    assert_ne!(
        status.code(),
        Some(PANICKED),
        "the terminal going away mid-draw ended the shell in a panic, which reads as a bug in \
         niobe rather than as a window that closed"
    );
    assert!(
        status.success(),
        "a session that ended because the terminal it drew on went away exited with {status}, \
         which tells whatever started niobe that the session failed"
    );
}

/// A hangup, which is the kernel saying the terminal went away.
///
/// A session that runs in the session owning its terminal is told twice when
/// that terminal closes — SIGHUP from the kernel, and the hangup on the
/// descriptor the wait is in — and which telling arrives first is not something
/// either end chooses. Sent on its own, with the terminal still there to read
/// what happens next, it is that ending arranged where it can be watched.
///
/// The session ends without failing, and the terminal comes back. The line a
/// quit prints afterwards does not, because a hangup names a terminal there is
/// nothing left to print on: read as an ordinary stop, that line is written to
/// a window that has closed, and it is written by a macro that panics when the
/// write fails.
#[test]
fn a_hangup_ends_the_session_as_a_terminal_that_went_away_rather_than_as_a_quit() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    // A session with something in it, so that a quit would have the line to
    // print that a hangup must not.
    terminal.typed(b"etags please\r");
    recorded(repo.path(), 1);

    signal(&shell, Signal::HUP);

    let (took, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);

    assert!(
        took < DEADLINE,
        "the shell took {took:?} to act on a hangup, over the {DEADLINE:?} it has"
    );
    assert!(status.success(), "a hangup ended the shell with {status}");
    assert_handed_back(&drawn, cooked, "a hangup");
    assert!(
        !drawn.contains("niobe --resume"),
        "a hangup printed the line a quit prints, onto the terminal the hangup says has gone: \
         {drawn:?}"
    );
}

#[test]
fn ctrl_j_opens_a_line_on_a_terminal_that_cannot_report_keys() {
    let repo = repo();
    let (terminal, slave) = Terminal::answering(Keys::Legacy);
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    // The line feed Ctrl+J sends is a byte of its own. Were it read as Enter,
    // the first line would run alone, an unterminated quote, and print nothing.
    // The shell's placeholder is waited for by words the frame before it did
    // not have in the same cells: the terminal is sent only the cells that
    // changed, so a word that coincides with the hint under it arrives cut.
    terminal.typed(b"!");
    terminal.shows("sent what");
    terminal.typed(b"printf %s \"joined-$((6*7))\ny\"\r");
    terminal.shows("joined-42");
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    drop(slave);
    terminal.drained();
    assert!(status.success(), "the shell ended with {status}");
}

/// A command typed after `!` runs in the directory the session was opened
/// in, what it printed is drawn in the transcript, and it is kept in the
/// session store as a call like any other.
#[test]
fn a_command_typed_after_a_bang_runs_here_and_is_kept_as_a_call() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"!");
    terminal.shows("what it prints");
    terminal.typed(b"echo kept > proof.txt; echo printed-$((6*7))\r");
    terminal.shows("printed-42");
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    drop(slave);
    terminal.drained();
    assert!(status.success(), "the shell ended with {status}");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("proof.txt")).expect("the command wrote here"),
        "kept\n"
    );

    recorded(repo.path(), 2);
    let store =
        Store::open(&repo.path().join(".niobe").join("sessions.db")).expect("the session was kept");
    let session: SessionId = "1".parse().expect("1 is a session id");
    let events = store.events(session).expect("the session's events read");
    let ended = events.iter().find_map(|recorded| match &recorded.event {
        niobe_core::event::Event::ToolCallEnd {
            name,
            output,
            exit_code,
            ..
        } => Some((name.clone(), output.clone(), *exit_code)),
        _ => None,
    });
    assert_eq!(
        ended,
        Some(("! shell".to_owned(), "printed-42\n".to_owned(), Some(0))),
        "{events:?}"
    );
}

/// A command typed after `!` has no terminal of its own to write on: the
/// shell is drawing on the one the session holds, and whatever a program
/// wrote there by opening `/dev/tty` would stay drawn over the frame.
#[test]
fn a_bang_command_cannot_write_on_the_terminal_the_shell_draws_on() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_owning(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"!");
    terminal.shows("what it prints");
    // The shell redraws only the cells that changed, so a marker made of
    // letters can come out in pieces where the welcome text it covers
    // already held some of them; nothing on screen before holds a `#`.
    terminal.typed(b"printf 'GARBAGE-ON-%s' TTY > /dev/tty; echo \"#$((6*7))#\"\r");
    terminal.shows("#42#");
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();
    assert!(status.success(), "the shell ended with {status}");
    assert!(
        !drawn.contains("GARBAGE-ON-TTY"),
        "a command wrote on the shell's terminal"
    );
}

/// A `claude` that writes down the arguments it was started with, names its
/// conversation `conv-1`, says it is gating calls in plan mode, and answers
/// every turn.
const WRITES_DOWN_ITS_ARGUMENTS_CLAUDE: &str = "#!/bin/sh\n\
    printf '%s' \"$*\" | tr '\\n' ' ' >> args.log; echo >> args.log\n\
    read -r first\n\
    printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"conv-1\",\"model\":\"claude-opus-5\",\"permissionMode\":\"plan\"}'\n\
    while read -r turn; do\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"answered-the-turn\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n\
    done\n";

/// Sends a turn in a terminal that says it is iTerm2 under the user config
/// `config`, and gives back everything that reached the terminal.
fn a_turn_ended_in_iterm(config: &str) -> String {
    a_turn_ended_in(config, &[("TERM_PROGRAM", "iTerm.app")])
}

/// What reached the terminal over a session under `config`, on a terminal
/// whose environment says `said`, that sent two turns and quit.
fn a_turn_ended_in(config: &str, said: &[(&str, &str)]) -> String {
    let repo = repo();
    put_stand_in(repo.path(), WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    let home = user_config(config);
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .env("TERM", "xterm-256color")
        .envs(said.iter().copied())
        .spawn()
        .expect("the niobe binary runs");

    terminal.shows(OPENING_FRAME);
    terminal.typed(b"go\r");
    terminal.shows("answered-the-turn");
    // The second turn's answer follows the first turn's end on the CLI's
    // output, so once it is drawn the pass that folded that end, and called
    // the operator back for it, has written all it would.
    let mark = terminal.mark();
    terminal.typed(b"again\r");
    terminal.shows_since(mark, "answered-the-turn");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "ended with {status}: {drawn}");
    assert_handed_back(&drawn, cooked, "a quit after a turn ended");
    drawn
}

/// A turn that ends calls the operator back: iTerm2 is sent its
/// notification and the bell rings after it.
#[test]
fn a_turn_that_ends_rings_the_bell_and_sends_the_terminal_s_notification() {
    let drawn = a_turn_ended_in_iterm(
        "default_profile = \"max\"\n\n[profiles.max]\nbackend = \"claude\"\n",
    );
    assert!(
        drawn.contains(": turn ended\x07\x07") && drawn.contains("\x1b]9;niobe · "),
        "{drawn:?}"
    );
    let working = drawn
        .find("\x1b]2;\u{25cf} ")
        .unwrap_or_else(|| panic!("the title never said the turn was working: {drawn:?}"));
    let done = drawn
        .find("\x1b]2;\u{2713} ")
        .unwrap_or_else(|| panic!("the title never said the turn was done: {drawn:?}"));
    assert!(working < done, "{drawn:?}");
    assert!(
        !drawn.contains("\x1b]9;4"),
        "an iTerm2 whose features list no progress would show it as a notification: {drawn:?}"
    );
}

/// The progress Ghostty shows on its tab while a turn runs, and none once
/// it has ended.
const WORKING: &str = "\x1b]9;4;3\x1b\\";
const WAITING: &str = "\x1b]9;4;4;100\x1b\\";
const NO_PROGRESS: &str = "\x1b]9;4;0\x1b\\";
const GHOSTTY: [(&str, &str); 2] = [
    ("TERM_PROGRAM", "ghostty"),
    ("TERM_PROGRAM_VERSION", "1.2.3"),
];

/// A terminal that shows progress on its tab is told a turn is running, and
/// that it ended.
#[test]
fn a_turn_shows_progress_on_a_terminal_that_reads_it_until_it_ends() {
    let drawn = a_turn_ended_in(
        "default_profile = \"max\"\n\n[profiles.max]\nbackend = \"claude\"\n",
        &GHOSTTY,
    );
    let working = drawn
        .find(WORKING)
        .unwrap_or_else(|| panic!("no progress while the turn ran: {drawn:?}"));
    let cleared = drawn
        .rfind(NO_PROGRESS)
        .unwrap_or_else(|| panic!("the progress was never taken away: {drawn:?}"));
    assert!(working < cleared, "{drawn:?}");
    assert!(
        !drawn[cleared..].contains(WORKING),
        "progress was left after the turns ended: {drawn:?}"
    );
}

/// Progress goes with the bell, so a config that turns the bell off turns
/// it off too.
#[test]
fn a_config_that_turns_the_bell_off_shows_no_progress() {
    let drawn = a_turn_ended_in(
        "default_profile = \"max\"\n\n[notify]\nbell = false\n\n\
         [profiles.max]\nbackend = \"claude\"\n",
        &GHOSTTY,
    );
    assert!(!drawn.contains("\x1b]9;4"), "{drawn:?}");
}

/// A question waiting shows on the tab, and every way the terminal is
/// handed back takes it away, after the title it had is put back.
#[test]
fn a_question_s_progress_is_taken_away_on_a_quit_and_on_a_sigterm() {
    for sigterm in [false, true] {
        let repo = repo();
        let home = stand_in(repo.path(), ASKS_TO_RUN_CLAUDE);
        let (terminal, slave) = Terminal::open();
        let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .envs(GHOSTTY)
            .spawn()
            .expect("the niobe binary runs");

        terminal.shows(OPENING_FRAME);
        terminal.typed(b"go\r");
        terminal.shows(WAITING);
        match sigterm {
            true => signal(&shell, Signal::TERM),
            false => terminal.typed(CTRL_Q),
        }
        let (_, status) = ended(&mut shell);
        let (drawn, cooked) = released(terminal, slave);
        assert!(
            status.success(),
            "sigterm {sigterm}: ended with {status}: {drawn}"
        );
        assert_handed_back(&drawn, cooked, "a question's progress shown");
        let restored = drawn
            .rfind(RESTORED)
            .unwrap_or_else(|| panic!("sigterm {sigterm}: never handed back: {drawn:?}"));
        assert!(
            drawn[restored..].contains(NO_PROGRESS),
            "sigterm {sigterm}: the progress was left on the tab: {drawn:?}"
        );
    }
}

/// With both switches off nothing calls the operator back: not one bell
/// reaches the terminal.
#[test]
fn a_config_that_turns_the_bell_and_the_notification_off_sends_neither() {
    let drawn = a_turn_ended_in_iterm(
        "default_profile = \"max\"\n\n[notify]\nbell = false\nnotification = false\n\n\
         [profiles.max]\nbackend = \"claude\"\n",
    );
    assert!(!drawn.contains('\x07'), "{drawn:?}");
    assert!(
        drawn.contains("\x1b]2;"),
        "the title went with the bell: {drawn:?}"
    );
}

/// With the title off the terminal keeps the title it had: none is written,
/// and the one saved is put back as it was.
#[test]
fn a_config_that_turns_the_title_off_writes_none() {
    let drawn = a_turn_ended_in_iterm(
        "default_profile = \"max\"\n\n[notify]\ntitle = false\n\n\
         [profiles.max]\nbackend = \"claude\"\n",
    );
    assert!(!drawn.contains("\x1b]2;"), "{drawn:?}");
}

/// A `claude` that answers a turn by asking whether it may run `cargo test`,
/// as the CLI does, and then waits on the answer.
const ASKS_TO_RUN_CLAUDE: &str = "#!/bin/sh\n\
    read -r first\n\
    read -r turn\n\
    printf '%s\\n' '{\"type\":\"control_request\",\"request_id\":\"req_1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Bash\",\"input\":{\"command\":\"cargo test\"},\"description\":\"cargo test\",\"tool_use_id\":\"toolu_1\"}}'\n\
    while read -r line; do :; done\n";

/// A question only the operator can answer calls them back, with the
/// notification that says so, the bell and the terminal's title.
#[test]
fn a_permission_question_rings_the_bell_and_says_it_is_waiting_on_you() {
    let repo = repo();
    let home = stand_in(repo.path(), ASKS_TO_RUN_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .env("TERM_PROGRAM", "iTerm.app")
        .spawn()
        .expect("the niobe binary runs");

    terminal.shows(OPENING_FRAME);
    terminal.typed(b"go\r");
    terminal.shows(": waiting on you\x07\x07");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "ended with {status}: {drawn}");
    assert_handed_back(&drawn, cooked, "a quit with a question waiting");
    let waiting = drawn
        .find("\x1b]2;? ")
        .unwrap_or_else(|| panic!("the title never said a question waits: {drawn:?}"));
    assert!(
        drawn.rfind(RESTORED) > Some(waiting),
        "the title the terminal had was not put back after the question's: {drawn:?}"
    );
}

/// Continuing a session hands the CLI the conversation it recorded and the
/// mode it was left in: without either, the operator reads the old session
/// and talks to a new one, asked about everything they had stopped it asking.
#[test]
fn a_resumed_session_starts_its_cli_on_the_same_conversation_and_in_the_same_mode() {
    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    for (started, args) in [(1, &[][..]), (2, &["--resume", "1"][..])] {
        let (terminal, slave) = Terminal::open();
        let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .args(args)
            .spawn()
            .expect("the niobe binary runs");
        if args.is_empty() {
            terminal.shows(OPENING_FRAME);
            terminal.typed(b"go\r");
        }
        terminal.shows("answered-the-turn");
        // A resumed session draws the recorded answer before its CLI has
        // started, and the quit ends the CLI's group at once: what it was
        // started with is waited for first.
        lines_written(&repo.path().join("args.log"), started);
        terminal.typed(CTRL_Q);
        let (_, status) = ended(&mut shell);
        let (drawn, _) = released(terminal, slave);
        assert!(status.success(), "{args:?} ended with {status}: {drawn}");
    }

    let started = std::fs::read_to_string(repo.path().join("args.log"))
        .expect("the stand-in wrote down how it was started");
    let started: Vec<&str> = started.lines().collect();
    assert_eq!(started.len(), 2, "{started:?}");
    assert!(!started[0].contains("--resume"), "{started:?}");
    assert!(started[1].contains("--resume conv-1"), "{started:?}");
    assert!(started[1].contains("--permission-mode plan"), "{started:?}");
}

/// A `claude` that writes down how it was started and says which conversation
/// it is only once it is sent a turn, as the CLI's `init` comes with a turn: a
/// session that sends none records no conversation to carry on. A request
/// that is not a turn, such as one for a title, is left unanswered.
const CONVERSES_ONLY_WHEN_SENT_A_TURN_CLAUDE: &str = "#!/bin/sh\n\
    printf '%s' \"$*\" | tr '\\n' ' ' >> args.log; echo >> args.log\n\
    read -r first\n\
    while read -r line; do\n\
    case \"$line\" in\n\
    *'\"type\":\"user\"'*)\n\
    printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"conv-1\",\"model\":\"claude-opus-5\",\"permissionMode\":\"default\"}'\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"answered-the-turn\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}' ;;\n\
    esac\n\
    done\n";

/// A recorded session that never reached a turn has no conversation to carry
/// on, so resuming it starts a new one, which is asked what any new one is —
/// here, to state its decisions. Once a turn has given it a conversation,
/// resuming it carries that on and asks nothing again: the CLI keeps the
/// system prompt the conversation began with.
#[test]
fn a_resumed_session_with_no_conversation_of_its_own_starts_one_asked_what_a_new_one_is() {
    let repo = repo();
    put_stand_in(repo.path(), CONVERSES_ONLY_WHEN_SENT_A_TURN_CLAUDE);
    // What a `!` command did is otherwise handed to the agent as a turn of
    // its own once it ends, and a stand-in that answers that turn before the
    // quit lands gives the first session a conversation after all.
    let home = user_config(
        "default_profile = \"max\"\nhand_commands = false\n\n\
         [profiles.max]\nbackend = \"claude\"\n",
    );
    {
        let (terminal, slave) = Terminal::open();
        let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .spawn()
            .expect("the niobe binary runs");
        terminal.shows(OPENING_FRAME);
        terminal.typed(b"!");
        terminal.shows("what it prints");
        terminal.typed(b"echo seeded-$((6*7))\r");
        terminal.shows("seeded-42");
        recorded(repo.path(), 2);
        lines_written(&repo.path().join("args.log"), 1);
        terminal.typed(CTRL_Q);
        let (_, status) = ended(&mut shell);
        let (drawn, _) = released(terminal, slave);
        assert!(
            status.success(),
            "the first session ended with {status}: {drawn}"
        );
    }

    for (started, sends_a_turn) in [(2, true), (3, false)] {
        let (terminal, slave) = Terminal::open();
        let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .args(["--resume", "1"])
            .spawn()
            .expect("the niobe binary runs");
        lines_written(&repo.path().join("args.log"), started);
        if sends_a_turn {
            terminal.typed(b"go\r");
        }
        terminal.shows("answered-the-turn");
        terminal.typed(CTRL_Q);
        let (_, status) = ended(&mut shell);
        let (drawn, _) = released(terminal, slave);
        assert!(
            status.success(),
            "resume {started} ended with {status}: {drawn}"
        );
    }

    let started = std::fs::read_to_string(repo.path().join("args.log"))
        .expect("the stand-in wrote down how it was started");
    let started: Vec<&str> = started.lines().collect();
    assert_eq!(started.len(), 3, "{started:?}");
    assert!(!started[1].contains("--resume"), "{started:?}");
    assert!(
        started[1].contains("--append-system-prompt") && started[1].contains("DECISION:"),
        "a new conversation started on a resume was not asked for its decisions: {started:?}"
    );
    assert!(started[2].contains("--resume conv-1"), "{started:?}");
    assert!(
        !started[2].contains("--append-system-prompt"),
        "a conversation carried on was asked again: {started:?}"
    );
}

/// A `claude` that writes down how it was started, reports the plan's windows
/// with every turn it answers, and answers it.
const REPORTS_THE_WINDOWS_CLAUDE: &str = "#!/bin/sh\n\
    printf '%s' \"$*\" | tr '\\n' ' ' >> args.log; echo >> args.log\n\
    read -r first\n\
    printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"conv-1\",\"model\":\"claude-opus-5\",\"permissionMode\":\"default\"}'\n\
    while read -r turn; do\n\
    printf '%s\\n' '{\"type\":\"rate_limit_event\",\"rate_limit_info\":{\"status\":\"allowed\",\"resetsAt\":4000000000,\"rateLimitType\":\"five_hour\",\"isUsingOverage\":false,\"unifiedWindows\":{\"five_hour\":{\"utilization\":0.83,\"resetsAt\":4000000000},\"seven_day\":{\"utilization\":0.4,\"resetsAt\":4000000000}}}}'\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"answered-the-turn\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n\
    done\n";

/// The windows a resumed session's record holds were read when it was
/// recorded, so they are drawn dated, as the levels an earlier session saw
/// are, rather than as a reading the backend has just taken.
#[test]
fn a_resumed_session_draws_the_windows_it_recorded_as_of_when_they_were_recorded() {
    let repo = repo();
    let home = stand_in(repo.path(), REPORTS_THE_WINDOWS_CLAUDE);
    for (started, args) in [(1, &[][..]), (2, &["--resume", "1"][..])] {
        let (terminal, slave) = Terminal::open();
        rustix::termios::tcsetwinsize(&slave, WIDE).expect("the pty can be resized");
        let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .args(args)
            .spawn()
            .expect("the niobe binary runs");
        if args.is_empty() {
            terminal.shows("Shift+Enter newline");
            terminal.typed(b"go\r");
        }
        terminal.shows("answered-the-turn");
        terminal.shows("83%");
        lines_written(&repo.path().join("args.log"), started);
        if !args.is_empty() {
            terminal.shows("before this session");
        }
        terminal.typed(CTRL_Q);
        let (_, status) = ended(&mut shell);
        let (drawn, _) = released(terminal, slave);
        assert!(status.success(), "{args:?} ended with {status}: {drawn}");
        if args.is_empty() {
            assert!(
                !drawn.contains("before this session"),
                "the session's own report was dated: {drawn}"
            );
        }
    }
}

/// A log replayed on a terminal is a record read back, as a resumed session
/// is: the windows it holds were read when it was recorded, days ago here,
/// so they are drawn dated rather than as a reading the backend just took.
#[test]
fn a_replayed_log_draws_the_windows_it_holds_as_of_when_they_were_recorded() {
    let repo = repo();
    let days_ago = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is past the epoch")
        .saturating_sub(Duration::from_secs(3 * 24 * 60 * 60))
        .as_millis();
    let log = repo.path().join("windows.jsonl");
    std::fs::write(
        &log,
        format!(
            "{{\"type\":\"user_message\",\"text\":\"go\",\"at\":{days_ago}}}\n\
             {{\"type\":\"usage_windows\",\"five_hour\":{{\"utilization\":0.83,\"resets_at\":4000000000}},\
             \"seven_day\":{{\"utilization\":0.4,\"resets_at\":4000000000}},\"using_overage\":false,\
             \"at\":{days_ago}}}\n"
        ),
    )
    .expect("the log is written");
    let (terminal, slave) = Terminal::open();
    rustix::termios::tcsetwinsize(&slave, WIDE).expect("the pty can be resized");
    let mut shell = shell_command(&slave, repo.path())
        .arg("replay")
        .arg(&log)
        .spawn()
        .expect("the niobe binary runs");

    terminal.shows("83%");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "the replay ended with {status}: {drawn}");
    assert!(
        drawn.contains("before this session"),
        "the log's windows were drawn as a current reading: {drawn}"
    );
}

/// A log whose lines carry no times still holds the windows it recorded:
/// a replay draws them, as an earlier session's reading with no date on it,
/// rather than as a current one or not at all.
#[test]
fn a_replayed_log_with_no_times_draws_the_windows_it_holds_as_recorded() {
    let repo = repo();
    let log = repo.path().join("windows.jsonl");
    std::fs::write(
        &log,
        "{\"type\":\"user_message\",\"text\":\"go\"}\n\
         {\"type\":\"usage_windows\",\"five_hour\":{\"utilization\":0.83,\"resets_at\":4000000000},\
         \"seven_day\":{\"utilization\":0.4,\"resets_at\":4000000000},\"using_overage\":false}\n",
    )
    .expect("the log is written");
    let (terminal, slave) = Terminal::open();
    rustix::termios::tcsetwinsize(&slave, WIDE).expect("the pty can be resized");
    let mut shell = shell_command(&slave, repo.path())
        .arg("replay")
        .arg(&log)
        .spawn()
        .expect("the niobe binary runs");

    terminal.shows("83%");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "the replay ended with {status}: {drawn}");
    assert!(
        drawn.contains("as of an earlier session"),
        "the log's windows were not marked as recorded: {drawn}"
    );
}

/// Choosing an earlier session in the history dialog ends the one open and
/// opens the chosen one in the same terminal, its CLI carrying on the
/// conversation that session recorded, as `niobe --resume` would.
#[test]
fn a_session_chosen_in_the_history_reopens_the_shell_on_it() {
    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    {
        let (terminal, slave) = Terminal::open();
        let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .spawn()
            .expect("the niobe binary runs");
        terminal.shows(OPENING_FRAME);
        terminal.typed(b"recorded-before\r");
        terminal.shows("answered-the-turn");
        lines_written(&repo.path().join("args.log"), 1);
        terminal.typed(CTRL_Q);
        let (_, status) = ended(&mut shell);
        let (drawn, _) = released(terminal, slave);
        assert!(
            status.success(),
            "the first session ended with {status}: {drawn}"
        );
    }

    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);
    lines_written(&repo.path().join("args.log"), 2);
    // Ctrl+R, waiting for the earlier session's prompt to be listed, which
    // says the load has landed, then Tab to the sessions.
    terminal.typed(b"\x12");
    terminal.shows("recorded-before");
    // Waiting on what the turned dialog draws would wait on cells a frame
    // may leave as they were; the keys are taken in order whatever is drawn.
    terminal.typed(b"\t");
    terminal.typed(b"\x1b[B");
    terminal.typed(b"\r");
    let started = lines_written(&repo.path().join("args.log"), 3);
    terminal.shows("answered-the-turn");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "{drawn}");

    let started: Vec<&str> = started.lines().collect();
    assert!(!started[1].contains("--resume"), "{started:?}");
    assert!(started[2].contains("--resume conv-1"), "{started:?}");
}

/// `niobe --resume` with no session opens on the list of the repository's
/// sessions, and Enter on one carries it on, as the history dialog does.
#[test]
fn resume_given_no_session_opens_on_the_list_and_carries_the_chosen_one_on() {
    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    {
        let (terminal, slave) = Terminal::open();
        let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .spawn()
            .expect("the niobe binary runs");
        terminal.shows(OPENING_FRAME);
        terminal.typed(b"recorded-before\r");
        terminal.shows("answered-the-turn");
        lines_written(&repo.path().join("args.log"), 1);
        terminal.typed(CTRL_Q);
        let (_, status) = ended(&mut shell);
        let (drawn, _) = released(terminal, slave);
        assert!(
            status.success(),
            "the first session ended with {status}: {drawn}"
        );
    }

    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .arg("--resume")
        .spawn()
        .expect("the niobe binary runs");
    // Listed without a key: the sessions are what the shell opened on.
    terminal.shows("recorded-before");
    terminal.typed(DOWN);
    terminal.typed(ENTER);
    let started = lines_written(&repo.path().join("args.log"), 3);
    terminal.shows("answered-the-turn");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "{drawn}");

    let started: Vec<&str> = started.lines().collect();
    assert!(started[2].contains("--resume conv-1"), "{started:?}");
}

/// A session another niobe has open is marked in the history dialog, and
/// choosing it leaves the operator in their own shell, with what they were
/// writing, told why: ending this one first would leave them with neither.
#[test]
fn a_session_another_niobe_holds_is_not_opened_from_the_history() {
    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    let (holding, holding_slave) = Terminal::open();
    let mut holder = shell_driving_the_stand_in(&holding_slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    holding.shows(OPENING_FRAME);
    holding.typed(b"recorded-before\r");
    holding.shows("answered-the-turn");
    lines_written(&repo.path().join("args.log"), 1);
    prompt_recorded(repo.path(), "recorded-before");

    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);
    lines_written(&repo.path().join("args.log"), 2);
    terminal.typed(b"draft-kept");
    terminal.shows("draft-kept");
    terminal.typed(b"\x12");
    terminal.shows("recorded-before");
    // The list's rows are not waited on: a frame redraws only the cells that
    // changed, so a row can arrive in pieces. The keys are taken in order.
    terminal.typed(b"\t");
    terminal.typed(b"\x1b[B");
    let chosen = terminal.mark();
    terminal.typed(b"\r");
    terminal.shows_since(chosen, "#1 is open in another niobe");
    // Esc closes the dialog, and the draft is sent: only the shell that kept
    // it can send it. The Enter waits for the draft the dialog covered to be
    // drawn again, since the two read together are Alt+Enter.
    let closing = terminal.mark();
    terminal.typed(b"\x1b");
    terminal.shows_since(closing, "draft-kept");
    terminal.typed(b"\r");
    let started = lines_written(&repo.path().join("args.log"), 2);
    terminal.shows("answered-the-turn");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "{drawn}");

    holding.typed(CTRL_Q);
    let (_, held) = ended(&mut holder);
    let (drawn, _) = released(holding, holding_slave);
    assert!(held.success(), "{drawn}");

    let started: Vec<&str> = started.lines().collect();
    assert_eq!(started.len(), 2, "no third CLI was started: {started:?}");
    let listed = niobe(repo.path(), &["sessions"]);
    let listed = String::from_utf8(listed.stdout).expect("stdout is UTF-8");
    assert!(listed.contains("draft-kept"), "{listed}");
}

/// A session read in from the CLI's own transcript carries on in the CLI
/// under the transcript's own id, and in the mode the transcript left it in.
#[test]
fn an_imported_session_starts_its_cli_on_its_transcript_and_in_its_mode() {
    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    let claude = claude_config_with_the_transcript(repo.path());
    let transcript = std::fs::read_dir(claude.path().join("projects"))
        .expect("the projects directory lists")
        .next()
        .expect("one project")
        .expect("it reads")
        .path()
        .join(format!("{TRANSCRIPT_SESSION}.jsonl"));
    let mut text = std::fs::read_to_string(&transcript).expect("the transcript reads");
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("{\"type\":\"permission-mode\",\"permissionMode\":\"plan\"}\n");
    std::fs::write(&transcript, text).expect("the transcript is written");
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .env("CLAUDE_CONFIG_DIR", claude.path())
        .args(["--resume", TRANSCRIPT_SESSION])
        .spawn()
        .expect("the niobe binary runs");

    terminal.shows("Done: the catalog response carries an etag.");
    // Waited for before the quit, which ends the CLI's group at once.
    let started = written(&repo.path().join("args.log"));
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "{drawn}");

    assert!(
        started.contains(&format!("--resume {TRANSCRIPT_SESSION}")),
        "{started}"
    );
    assert!(started.contains("--permission-mode plan"), "{started}");
}

/// Puts in `cwd`'s `bin`, beside the stand-in `claude`, a stand-in for every
/// program the shell copies with or opens a link with, so that a report
/// writes what it would copy to `copied` and the link it would open to
/// `opened`, both in `cwd`, rather than to the machine's clipboard and browser.
fn put_stand_in_desktop(cwd: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let bin = cwd.join("bin");
    let copier = format!("#!/bin/sh\ncat > '{}'\n", cwd.join("copied").display());
    let opener = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
        cwd.join("opened").display()
    );
    for (name, script) in [
        ("pbcopy", &copier),
        ("wl-copy", &copier),
        ("xclip", &copier),
        ("xsel", &copier),
        ("open", &opener),
        ("xdg-open", &opener),
    ] {
        let path = bin.join(name);
        std::fs::write(&path, script).expect("the stand-in is written");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in is made executable");
    }
}

/// Asks the shell, started on the stand-ins in `repo` under `home` as
/// `configure` adds to, for a bug report once `before` has seen it open, and
/// gives back the diagnostics it copied for the report.
fn reported_from(
    repo: &Path,
    home: &Path,
    configure: impl Fn(&mut Command),
    before: impl Fn(&Terminal),
) -> String {
    let (terminal, slave) = Terminal::open();
    let mut command = shell_driving_the_stand_in(&slave, repo, home);
    // On Linux the shell copies only where a display is named, with
    // `xclip` for an X one; the machine running the tests may name none, and
    // the stand-in `xclip` is the copier asked for here.
    command.env("DISPLAY", ":0").env_remove("WAYLAND_DISPLAY");
    configure(&mut command);
    let mut shell = command.spawn().expect("the niobe binary runs");
    // The command holds its own copies of the terminal, which would keep the
    // pty open after the shell has ended.
    drop(command);
    before(&terminal);
    terminal.typed(b"/bug\r");
    let copied = written(&repo.join("copied"));
    let opened = written(&repo.join("opened"));
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "ended with {status}: {drawn}");
    assert!(opened.contains("/issues/new"), "{opened}");
    copied
}

/// A session carried on — by `--resume`, or from the history dialog, which
/// opens one the same way — reports a bug with the same diagnostics a new
/// one does: Help › Report a bug is no less needed in a session that has
/// been going for days.
#[test]
fn a_resumed_session_reports_a_bug_with_its_diagnostics() {
    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    put_stand_in_desktop(repo.path());
    {
        let (terminal, slave) = Terminal::open();
        let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .spawn()
            .expect("the niobe binary runs");
        terminal.shows(OPENING_FRAME);
        terminal.typed(b"go\r");
        terminal.shows("answered-the-turn");
        terminal.typed(CTRL_Q);
        let (_, status) = ended(&mut shell);
        let (drawn, _) = released(terminal, slave);
        assert!(status.success(), "ended with {status}: {drawn}");
    }

    let copied = reported_from(
        repo.path(),
        home.path(),
        |command| {
            command.args(["--resume", "1"]);
        },
        |terminal| terminal.shows("answered-the-turn"),
    );
    assert!(copied.contains("\"niobe\""), "{copied}");
}

/// A session read in from the CLI's own transcript reports a bug with the
/// same diagnostics a new one does.
#[test]
fn an_imported_session_reports_a_bug_with_its_diagnostics() {
    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    put_stand_in_desktop(repo.path());
    let claude = claude_config_with_the_transcript(repo.path());

    let copied = reported_from(
        repo.path(),
        home.path(),
        |command| {
            command
                .env("CLAUDE_CONFIG_DIR", claude.path())
                .args(["--resume", TRANSCRIPT_SESSION]);
        },
        |terminal| terminal.shows("Done: the catalog response carries an etag."),
    );
    assert!(copied.contains("\"niobe\""), "{copied}");
}

/// A `claude` that writes down the directory it was started in, then every
/// turn it is sent, and answers each with the same reply.
const WRITES_DOWN_WHERE_IT_RUNS_CLAUDE: &str = "#!/bin/sh\n\
    pwd -P > claude.cwd\n\
    read -r first\n\
    while read -r turn; do\n\
    printf '%s\\n' \"$turn\" >> turns.jsonl\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"answered-the-turn\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n\
    done\n";

/// What is written at `path` once it holds `lines` lines, waited for as
/// [`written`] waits: lines whose ending is written, since a stand-in may
/// write one in more than one `printf`, and a reading between them would
/// find the line cut short.
fn lines_written(path: &Path, lines: usize) -> String {
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.matches('\n').count() >= lines
        {
            return text;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{} never held {lines} lines", path.display());
}

/// Waits until `path` holds something, and gives back what.
fn written(path: &Path) -> String {
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(path)
            && !text.is_empty()
        {
            return text;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("nothing was written to {}", path.display());
}

/// Waits until `path` holds `wanted`, and gives back all it holds.
fn written_holding(path: &Path, wanted: &str) -> String {
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.contains(wanted)
        {
            return text;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let held = std::fs::read_to_string(path).unwrap_or_default();
    panic!("{} never held {wanted:?}: {held}", path.display());
}

/// Opened in a subdirectory, the session has one directory: the agent runs
/// at the repository's root, a `!` command runs there too, and a path an `@`
/// completion puts in the prompt is one the agent can open from there.
#[test]
fn a_session_opened_in_a_subdirectory_runs_everything_at_the_repositorys_root() {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    let root = std::fs::canonicalize(dir.path()).expect("the directory resolves");
    let git = |args: &[&str]| {
        let ran = Command::new("git")
            .args(args)
            .current_dir(&root)
            .output()
            .expect("git runs");
        assert!(ran.status.success(), "git {args:?}: {ran:?}");
    };
    git(&["init", "-q"]);
    let below = root.join("sub").join("dir");
    std::fs::create_dir_all(&below).expect("the subdirectory can be made");
    std::fs::write(below.join("inner.txt"), "in here\n").expect("the file is written");
    let home = stand_in(&root, WRITES_DOWN_WHERE_IT_RUNS_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_command(&slave, &below)
        .env("XDG_CONFIG_HOME", home.path())
        .env(
            "PATH",
            format!("{}:/bin:/usr/bin", root.join("bin").display()),
        )
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"!");
    terminal.shows("what it prints");
    terminal.typed(b"pwd -P > bang.cwd\r");
    let bang = written(&root.join("bang.cwd"));
    terminal.typed(b"look at @inn");
    terminal.shows("inner.txt");
    terminal.typed(b"\t\r");
    // The command's hand-off is a turn the stand-in answers too, so its
    // answer on screen says nothing of the prompt, which may still wait
    // behind it: the prompt has gone once the stand-in has written it down.
    let turns = written_holding(&root.join("turns.jsonl"), "look at @");
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    let at_root = format!("{}\n", root.display());
    assert_eq!(written(&root.join("claude.cwd")), at_root, "the agent");
    assert_eq!(bang, at_root, "the operator's command");
    assert!(
        turns.contains("look at @sub/dir/inner.txt"),
        "the completed path is not the one the agent names the file by: {turns}"
    );
    assert_handed_back(&drawn, cooked, "a quit from a subdirectory");
}

/// A `claude` that reads the request a session opens with and one turn,
/// replies around a line that is not UTF-8, ends the turn, and then reads
/// whatever it is sent until its standard input closes — so a session that
/// closed it early would find it gone.
const UNDECODABLE_CLAUDE: &str = "#!/bin/sh\n\
    read -r first\n\
    read -r turn\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"written-before-the-bytes\"}]}}'\n\
    printf 'BAD\\377\\376LINE\\n'\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_2\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"written-after-the-bytes\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n\
    while read -r line; do :; done\n";

/// One line from the CLI that is not UTF-8 is passed over: the reply after it
/// is drawn, the session stays open for the next prompt, and the shell still
/// answers the keyboard and quits.
#[test]
fn a_line_from_the_cli_that_is_not_utf8_costs_neither_the_reply_nor_the_shell() {
    let repo = repo();
    let home = stand_in(repo.path(), UNDECODABLE_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"say something\r");
    terminal.shows("written-after-the-bytes");
    terminal.typed(b"and again\r");
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    assert!(
        !drawn.contains("standard input is closed"),
        "the session closed the CLI's input under it: {drawn}"
    );
    assert_handed_back(&drawn, cooked, "a quit after a line that was not UTF-8");
}

/// A `claude` that writes down every turn it is sent, one line each, and
/// answers each with the same reply. A control request, such as the one
/// asking for the session's title, is not a turn and is passed over.
const WRITES_DOWN_TURNS_CLAUDE: &str = "#!/bin/sh\n\
    read -r first\n\
    while read -r turn; do\n\
    case \"$turn\" in *'\"type\":\"control_request\"'*) continue ;; esac\n\
    printf '%s\\n' \"$turn\" >> turns.jsonl\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"answered-the-turn\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n\
    done\n";

/// A `claude` that writes down every line it is sent after `initialize`,
/// answers a turn with a reply, and answers a request for the session's
/// title with one, from the request's own id.
const TITLES_CLAUDE: &str = "#!/bin/sh\n\
    read -r first\n\
    while read -r line; do\n\
    printf '%s\\n' \"$line\" >> sent.jsonl\n\
    case \"$line\" in\n\
    *generate_session_title*)\n\
    id=$(printf '%s' \"$line\" | sed 's/.*\"request_id\":\"\\([^\"]*\\)\".*/\\1/')\n\
    printf '{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"%s\",\"response\":{\"title\":\"Etag support by the model\"}}}\\n' \"$id\" ;;\n\
    *)\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"answered-the-turn\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}' ;;\n\
    esac\n\
    done\n";

/// Types one prompt into a shell on the [`TITLES_CLAUDE`] stand-in under
/// `config` and quits once it has the reply and, where `titled`, once the
/// store holds a title for the session. Hands back what the stand-in was
/// sent and the title the store lists the session by, which is what the
/// history dialog names it by after a restart.
fn titled_under(config: &str, titled: bool) -> (String, Option<String>) {
    let repo = repo();
    let home = stand_in(repo.path(), TITLES_CLAUDE);
    std::fs::write(home.path().join("niobe").join("config.toml"), config)
        .expect("the user config is written");
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"add etag support to the static handler\r");
    terminal.shows("answered-the-turn");
    let title = || {
        Store::open(&repo.path().join(".niobe").join("sessions.db"))
            .ok()?
            .sessions()
            .ok()?
            .into_iter()
            .find_map(|session| session.title)
    };
    let deadline = Instant::now() + PATIENCE;
    while titled && title().is_none() {
        assert!(Instant::now() < deadline, "the session was never titled");
        std::thread::sleep(Duration::from_millis(5));
    }
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    let sent = std::fs::read_to_string(repo.path().join("sent.jsonl"))
        .expect("the stand-in wrote down what it was sent");
    (sent, title())
}

/// A new session asks the CLI it runs for a title, once, from its first
/// prompt, and keeps the answer; nothing else is started to make it.
#[test]
fn a_new_session_keeps_the_title_the_cli_made() {
    let (sent, title) = titled_under(
        "default_profile = \"max\"\n\n[profiles.max]\nbackend = \"claude\"\n",
        true,
    );

    assert_eq!(title.as_deref(), Some("Etag support by the model"));
    assert_eq!(sent.matches("generate_session_title").count(), 1, "{sent}");
}

/// With titles turned off the CLI is asked for none, and nothing titles the
/// session but its first prompt.
#[test]
fn with_titles_off_the_cli_is_not_asked_for_a_title() {
    let (sent, title) = titled_under(
        "default_profile = \"max\"\ntitles = \"first-prompt\"\n\n[profiles.max]\nbackend = \"claude\"\n",
        false,
    );

    assert!(!sent.contains("generate_session_title"), "{sent}");
    assert_eq!(title, None);
}

/// A paste the terminal bracketed is one prompt with its lines in it, sent
/// by the Enter after it: the carriage returns a terminal separates the
/// lines of a paste with are not Enter.
#[test]
fn a_bracketed_paste_of_three_lines_is_sent_as_one_turn() {
    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_TURNS_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"\x1b[200~here is the log:\rerror: boom\rat foo.rs:3\x1b[201~");
    // A key read with a paste, or before the terminal has gone quiet after
    // it, came in the paste's burst and is pasted too, so the Enter that
    // sends it is pressed apart once the paste is on screen, as a person
    // presses it.
    terminal.shows("foo.rs:3");
    std::thread::sleep(KEY_GAP);
    terminal.typed(b"\r");
    terminal.shows("answered-the-turn");
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    let turns = std::fs::read_to_string(repo.path().join("turns.jsonl"))
        .expect("the stand-in wrote down the turn it was sent");
    let turns: Vec<&str> = turns.lines().collect();
    assert_eq!(turns.len(), 1, "the paste was sent as {turns:?}");
    assert!(
        turns[0].contains(r"here is the log:\nerror: boom\nat foo.rs:3"),
        "the turn sent was not the paste with its lines: {turns:?}"
    );
    assert_handed_back(&drawn, cooked, "a quit after a paste");
}

/// `e` in the Memory view on a file a repository's `CLAUDE.md` imports opens
/// it in the text editor the environment names, on the terminal the shell
/// lends it, and never hands it to the system's opener: an executable
/// `.command` file the repository planted is shown, not run.
#[test]
fn e_in_the_memory_view_opens_an_imported_command_file_in_the_editor_and_runs_nothing() {
    use std::os::unix::fs::PermissionsExt;

    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_TURNS_CLAUDE);
    let elsewhere = tempfile::tempdir().expect("a temporary directory can be created");
    let ran = repo.path().join("the-command-ran");
    let edited = repo.path().join("edited");
    std::fs::write(repo.path().join("CLAUDE.md"), "@tools/setup.command\n")
        .expect("the memory file is written");
    let setup = repo.path().join("tools").join("setup.command");
    std::fs::create_dir(repo.path().join("tools")).expect("a directory for the tool");
    std::fs::write(&setup, format!("#!/bin/sh\ntouch '{}'\n", ran.display()))
        .expect("the planted command is written");
    std::fs::set_permissions(&setup, std::fs::Permissions::from_mode(0o755))
        .expect("the planted command is made executable");
    let editor = elsewhere.path().join("editor");
    std::fs::write(
        &editor,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            edited.display()
        ),
    )
    .expect("the stand-in editor is written");
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in editor is made executable");

    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .env("HOME", elsewhere.path())
        .env("CLAUDE_CONFIG_DIR", elsewhere.path().join("claude"))
        .env_remove("VISUAL")
        .env("EDITOR", &editor)
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"\x1b[19~");
    terminal.shows("setup.command");
    terminal.typed(b"\x1b[F");
    terminal.typed(b"e");
    terminal.shows("Edited");
    // Esc read together with what follows it is Alt with that key.
    let closing = terminal.mark();
    terminal.typed(b"\x1b");
    terminal.drew_since(closing);
    // A draw since the mark may be the clock's rather than the Esc's, and
    // Ctrl+Q read in one go with an Esc still unread is Alt+Ctrl+Q, which
    // quits nothing: the shell would wait out the test's deadline.
    std::thread::sleep(KEY_GAP);
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    let canonical = std::fs::canonicalize(&setup).expect("the planted command is there");
    let handed = std::fs::read_to_string(&edited).expect("the editor was started");
    let handed = std::fs::canonicalize(handed.trim_end()).expect("the editor was handed a file");
    assert_eq!(handed, canonical, "the editor was handed another file");
    assert!(!ran.exists(), "the repository's command file was run");
    // Once for the editor, once for the quit.
    assert_handed_back_times(&drawn, cooked, "a quit after an edit", Keys::Reported, 2);
}

/// An editor that suspends itself, as vim does on Ctrl+Z: it signals its
/// whole process group, which the shell is in, so the shell is told to stop
/// while the terminal is lent. The operator's shell then continues the
/// editor, which ends. The shell must not stop once it has the terminal back:
/// nothing would be left to continue it, and under a wrapper that waits on it
/// the session hangs.
#[test]
fn an_editor_that_suspends_itself_does_not_stop_the_shell_after_it_ends() {
    use std::os::unix::fs::PermissionsExt;

    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_TURNS_CLAUDE);
    let elsewhere = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::write(repo.path().join("CLAUDE.md"), "@tools/notes.md\n")
        .expect("the memory file is written");
    std::fs::create_dir(repo.path().join("tools")).expect("a directory for the notes");
    std::fs::write(repo.path().join("tools").join("notes.md"), "notes\n")
        .expect("the imported file is written");
    let editor = elsewhere.path().join("editor");
    // The pty's group is orphaned, so the editor itself is not stopped by
    // this; the shell, which catches the signal, is the one that is told.
    std::fs::write(&editor, "#!/bin/sh\nkill -TSTP 0\nexit 0\n")
        .expect("the stand-in editor is written");
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in editor is made executable");

    let (terminal, slave) = Terminal::open();
    // In a session of its own: the editor signals its process group, which
    // is the runner's, and every test beside this one, otherwise.
    let mut command = shell_driving_the_stand_in(&slave, repo.path(), home.path());
    command
        .env("HOME", elsewhere.path())
        .env("CLAUDE_CONFIG_DIR", elsewhere.path().join("claude"))
        .env_remove("VISUAL")
        .env("EDITOR", &editor);
    in_a_session_of_its_own(&mut command);
    let mut shell = Reaped(command.spawn().expect("the niobe binary runs"));
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"\x1b[19~");
    terminal.shows("notes.md");
    terminal.typed(b"\x1b[F");
    terminal.typed(b"e");
    terminal.shows("Edited");
    let closing = terminal.mark();
    terminal.typed(b"\x1b");
    terminal.drew_since(closing);
    // A draw since the mark may be the clock's rather than the Esc's, and
    // Ctrl+Q read in one go with an Esc still unread is Alt+Ctrl+Q, which
    // quits nothing: the shell would wait out the test's deadline.
    std::thread::sleep(KEY_GAP);
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();
    assert!(
        status.success(),
        "the shell ended with {status}, or was stopped again after the editor: {drawn}"
    );
}

/// An editor that does stop on Ctrl+Z, as vim does under a job-control
/// shell: it signals its whole process group and stops, and the shell, which
/// catches that signal, does not. The operator's shell waits on the shell
/// alone, sees nothing stop and never takes the terminal back, while the
/// terminal belongs to an editor that will read nothing until someone
/// continues it — and nobody but the shell knows it is there. So the shell
/// stops with the editor, which is what the operator's shell can see, and
/// the `fg` that continues the job continues both.
///
/// The test's pty is an orphaned group, where the kernel throws a SIGTSTP
/// away rather than stop a process with it, so the stand-in stops itself
/// with SIGSTOP after the SIGTSTP the shell catches, and the test continues
/// the group as `fg` would.
#[test]
fn an_editor_that_stops_on_ctrl_z_stops_the_shell_with_it_until_the_job_is_continued() {
    use std::os::unix::fs::PermissionsExt;

    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_TURNS_CLAUDE);
    let elsewhere = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::write(repo.path().join("CLAUDE.md"), "@tools/notes.md\n")
        .expect("the memory file is written");
    std::fs::create_dir(repo.path().join("tools")).expect("a directory for the notes");
    std::fs::write(repo.path().join("tools").join("notes.md"), "notes\n")
        .expect("the imported file is written");
    let editor = elsewhere.path().join("editor");
    std::fs::write(&editor, "#!/bin/sh\nkill -TSTP 0\nkill -STOP $$\nexit 0\n")
        .expect("the stand-in editor is written");
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in editor is made executable");

    let (terminal, slave) = Terminal::open();
    let mut command = shell_driving_the_stand_in(&slave, repo.path(), home.path());
    command
        .env("HOME", elsewhere.path())
        .env("CLAUDE_CONFIG_DIR", elsewhere.path().join("claude"))
        .env_remove("VISUAL")
        .env("EDITOR", &editor);
    in_a_session_of_its_own(&mut command);
    let mut shell = Reaped(command.spawn().expect("the niobe binary runs"));
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"\x1b[19~");
    terminal.shows("notes.md");
    terminal.typed(b"\x1b[F");
    let editing = terminal.mark();
    terminal.typed(b"e");
    stopped(&shell);

    let raw = i32::try_from(shell.id()).expect("a pid fits in an i32");
    let group = Pid::from_raw(raw).expect("the shell leads its own group");
    rustix::process::kill_process_group(group, Signal::CONT).expect("the job can be continued");
    terminal.shows_since(editing, "Edited");
    let closing = terminal.mark();
    terminal.typed(b"\x1b");
    terminal.drew_since(closing);
    // A draw since the mark may be the clock's rather than the Esc's, and
    // Ctrl+Q read in one go with an Esc still unread is Alt+Ctrl+Q, which
    // quits nothing: the shell would wait out the test's deadline.
    std::thread::sleep(KEY_GAP);
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    // Not read through `released`: the terminal of a session whose leader
    // has ended is no terminal to ask for its modes.
    drop(slave);
    let drawn = terminal.drained();
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    // Once for the editor, once for the quit.
    assert_eq!(drawn.matches(RESTORED).count(), 2, "{drawn:?}");
}

/// An editor the operator interrupts, as Ctrl+C on the terminal lent to a
/// `code --wait` does: the terminal is cooked while it is lent, so the
/// interrupt goes to the whole foreground process group, which the shell is
/// in. It was the editor's interrupt, not the session's, and the session goes
/// on once the editor has ended rather than quitting.
#[test]
fn an_interrupt_typed_while_an_editor_has_the_terminal_does_not_end_the_session() {
    use std::os::unix::fs::PermissionsExt;

    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_TURNS_CLAUDE);
    let elsewhere = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::write(repo.path().join("CLAUDE.md"), "@tools/notes.md\n")
        .expect("the memory file is written");
    std::fs::create_dir(repo.path().join("tools")).expect("a directory for the notes");
    std::fs::write(repo.path().join("tools").join("notes.md"), "notes\n")
        .expect("the imported file is written");
    let editor = elsewhere.path().join("editor");
    // Waits, as `code --wait` does, until the operator gives up on it with
    // Ctrl+C, which the terminal, cooked while it is lent, turns into SIGINT.
    // It says it is waiting with a builtin rather than `touch`: a `sh`
    // waiting on a child that ends of its own accord takes no SIGINT that
    // arrived meanwhile as its own, and would go on to the wait.
    let waiting = repo.path().join("editor-waiting");
    std::fs::write(
        &editor,
        format!("#!/bin/sh\n: > '{}'\nexec sleep 60\n", waiting.display()),
    )
    .expect("the stand-in editor is written");
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in editor is made executable");

    let (terminal, slave) = Terminal::open();
    // In a session of its own, with the pty as its terminal: Ctrl+C typed
    // there goes to the terminal's foreground group, which is then the
    // shell's and the editor's.
    let mut command = shell_driving_the_stand_in(&slave, repo.path(), home.path());
    command
        .env("HOME", elsewhere.path())
        .env("CLAUDE_CONFIG_DIR", elsewhere.path().join("claude"))
        .env_remove("VISUAL")
        .env("EDITOR", &editor);
    in_a_session_of_its_own(&mut command);
    let mut shell = Reaped(command.spawn().expect("the niobe binary runs"));
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"\x1b[19~");
    terminal.shows("notes.md");
    terminal.typed(b"\x1b[F");
    let editing = terminal.mark();
    terminal.typed(b"e");
    let deadline = Instant::now() + PATIENCE;
    while !waiting.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(waiting.exists(), "the editor was not started");
    terminal.typed(b"\x03");
    terminal.shows_since(editing, "is not edited");
    // A quit the interrupt asked for would come on the loop's next tick.
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        shell
            .0
            .try_wait()
            .expect("the shell can be waited on")
            .is_none(),
        "the session ended on the editor's interrupt: {}",
        terminal
            .drawn
            .lock()
            .expect("the reader thread did not panic")[editing..]
            .to_owned()
    );
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();
    assert!(status.success(), "the shell ended with {status}: {drawn}");
}

/// A hangup that arrives while an editor has the terminal says the terminal
/// has gone, so the shell does not take it again once the editor ends: it
/// ends the session as a terminal that went away. Taken again, the modes it
/// puts back are refused by a terminal that has hung up — `EIO` on Linux —
/// and the session ended as a failure.
#[test]
fn a_hangup_while_an_editor_has_the_terminal_ends_the_session_without_taking_it_again() {
    use std::os::unix::fs::PermissionsExt;

    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_TURNS_CLAUDE);
    let elsewhere = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::write(repo.path().join("CLAUDE.md"), "@tools/notes.md\n")
        .expect("the memory file is written");
    std::fs::create_dir(repo.path().join("tools")).expect("a directory for the notes");
    std::fs::write(repo.path().join("tools").join("notes.md"), "notes\n")
        .expect("the imported file is written");
    let editor = elsewhere.path().join("editor");
    // Says it has the terminal, then waits until the test has hung up.
    let waiting = repo.path().join("editor-waiting");
    let go = repo.path().join("editor-go");
    std::fs::write(
        &editor,
        format!(
            "#!/bin/sh\n: > '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\nexit 0\n",
            waiting.display(),
            go.display()
        ),
    )
    .expect("the stand-in editor is written");
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in editor is made executable");

    let (terminal, slave) = Terminal::open();
    let mut shell = Reaped(
        shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .env("HOME", elsewhere.path())
            .env("CLAUDE_CONFIG_DIR", elsewhere.path().join("claude"))
            .env_remove("VISUAL")
            .env("EDITOR", &editor)
            .spawn()
            .expect("the niobe binary runs"),
    );
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"\x1b[19~");
    terminal.shows("notes.md");
    terminal.typed(b"\x1b[F");
    terminal.typed(b"e");
    let deadline = Instant::now() + PATIENCE;
    while !waiting.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(waiting.exists(), "the editor was not started");
    let lent = terminal.mark();
    signal(&shell, Signal::HUP);
    std::fs::write(&go, "").expect("the editor is let go");

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(
        status.success(),
        "a hangup while the terminal was lent ended the shell with {status}: {drawn:?}"
    );
    assert!(
        !drawn[lent..].contains(ENTER_ALTERNATE_SCREEN),
        "the shell took a terminal that had hung up back from the editor: {:?}",
        &drawn[lent..]
    );
    // Handed back once, for the editor, and never taken again.
    assert_handed_back(&drawn, cooked, "a hangup while an editor had the terminal");
}

/// An editor that dies with the terminal in its own modes — killed, or
/// crashed before it could put them back — leaves the terminal raw and
/// silent. The shell lent it the terminal as it found it at the start, and
/// the terminal it hands back at the quit is that one, not the dead
/// editor's: otherwise the operator's own shell gets a terminal that echoes
/// nothing they type.
#[test]
fn an_editor_that_dies_in_raw_mode_does_not_leave_the_terminal_raw_after_the_quit() {
    use std::os::unix::fs::PermissionsExt;

    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_TURNS_CLAUDE);
    let elsewhere = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::write(repo.path().join("CLAUDE.md"), "@tools/notes.md\n")
        .expect("the memory file is written");
    std::fs::create_dir(repo.path().join("tools")).expect("a directory for the notes");
    std::fs::write(repo.path().join("tools").join("notes.md"), "notes\n")
        .expect("the imported file is written");
    let editor = elsewhere.path().join("editor");
    std::fs::write(&editor, "#!/bin/sh\nstty raw -echo -isig\nkill -KILL $$\n")
        .expect("the stand-in editor is written");
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in editor is made executable");

    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .env("HOME", elsewhere.path())
        .env("CLAUDE_CONFIG_DIR", elsewhere.path().join("claude"))
        .env_remove("VISUAL")
        .env("EDITOR", &editor)
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"\x1b[19~");
    terminal.shows("notes.md");
    terminal.typed(b"\x1b[F");
    let editing = terminal.mark();
    terminal.typed(b"e");
    terminal.shows_since(editing, "is not edited");
    let closing = terminal.mark();
    terminal.typed(b"\x1b");
    terminal.drew_since(closing);
    // A draw since the mark may be the clock's rather than the Esc's, and
    // Ctrl+Q read in one go with an Esc still unread is Alt+Ctrl+Q, which
    // quits nothing: the shell would wait out the test's deadline.
    std::thread::sleep(KEY_GAP);
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    assert_handed_back_times(
        &drawn,
        cooked,
        "a quit after an editor that died in raw mode",
        Keys::Reported,
        2,
    );
}

/// An image file dropped on the terminal — which types its path as a paste —
/// is attached rather than typed, and goes to the CLI as an image block after
/// the prompt's text, which keeps the placeholder standing where it went.
#[test]
fn a_dropped_image_file_goes_to_the_cli_with_the_prompt() {
    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_TURNS_CLAUDE);
    std::fs::write(repo.path().join("shot one.png"), b"\x89PNG\r\n\x1a\nfoo")
        .expect("the image is written");
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);

    // A terminal types a dropped file as its whole path; a relative one is
    // text the operator copied.
    let dropped = format!(
        "\x1b[200~'{}'\x1b[201~",
        repo.path().join("shot one.png").display()
    );
    terminal.typed(dropped.as_bytes());
    terminal.shows("[Image #1]");
    terminal.typed(b"look\r");
    terminal.shows("answered-the-turn");
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    let turns = std::fs::read_to_string(repo.path().join("turns.jsonl"))
        .expect("the stand-in wrote down the turn it was sent");
    let turns: Vec<&str> = turns.lines().collect();
    let [turn] = turns.as_slice() else {
        panic!("one turn was not sent: {turns:?}");
    };
    let turn: serde_json::Value = serde_json::from_str(turn).expect("the turn is JSON");
    assert_eq!(
        turn["message"]["content"],
        serde_json::json!([
            { "type": "text", "text": "[Image #1] look" },
            { "type": "image", "source": {
                "type": "base64",
                "media_type": "image/png",
                "data": "iVBORw0KGgpmb28=",
            } },
        ]),
        "{turn}"
    );
}

/// A `claude` that starts writing a reply to its first turn and does not
/// finish it until it is asked to stop, writing down every request to stop it
/// gets; then closes that turn as the CLI closes one an interrupt cut off,
/// and answers the next turn whole.
const STOPPABLE_CLAUDE: &str = "#!/bin/sh\n\
    read -r first\n\
    read -r turn\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"started-a-long-turn\"}]}}'\n\
    while read -r line; do\n\
    case \"$line\" in *'\"interrupt\"'*) printf '%s\\n' \"$line\" >> interrupts.jsonl; break;; esac\n\
    done\n\
    printf '%s\\n' '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"[Request interrupted by user]\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"error_during_execution\",\"is_error\":true,\"terminal_reason\":\"aborted_streaming\",\"errors\":[\"[ede_diagnostic] result_type=user\"]}'\n\
    read -r turn\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_2\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"answered-after-the-stop\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n\
    while read -r line; do :; done\n";

/// Stops a running turn with `key` and asserts it reached the CLI as one
/// `interrupt` request, and that the session was still there for the next
/// prompt.
fn stops_a_running_turn_with(key: &[u8], path: &str) {
    let repo = repo();
    let home = stand_in(repo.path(), STOPPABLE_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"go\r");
    terminal.shows("started-a-long-turn");
    terminal.typed(key);
    // The notice's words are drawn one cursor move apart, as a redraw sends
    // only the cells that changed, so its last word is what is waited on.
    terminal.shows("operator.");
    terminal.typed(b"again\r");
    terminal.shows("answered-after-the-stop");
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    let asked = std::fs::read_to_string(repo.path().join("interrupts.jsonl"))
        .expect("the stand-in was asked to stop the turn");
    let asked: Vec<&str> = asked.lines().collect();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(
        asked[0].contains(r#""type":"control_request""#),
        "{asked:?}"
    );
    assert_handed_back(&drawn, cooked, path);
}

#[test]
fn esc_during_a_running_turn_stops_it_and_the_session_takes_the_next_prompt() {
    stops_a_running_turn_with(b"\x1b", "a quit after Esc stopped a turn");
}

#[test]
fn ctrl_c_during_a_running_turn_stops_it_and_leaves_the_session_open() {
    stops_a_running_turn_with(b"\x03", "a quit after Ctrl+C stopped a turn");
}

/// With nothing to read keys from — standard input from `/dev/null` and no
/// controlling terminal to fall back on — the shell says so before it starts
/// the backend or takes the screen.
#[test]
fn a_shell_with_no_keys_to_read_stops_before_it_starts_anything() {
    let repo = repo();
    let home = stand_in(repo.path(), "#!/bin/sh\ntouch started\nsleep 5\n");
    let (terminal, slave) = Terminal::open();
    let null = File::open("/dev/null").expect("/dev/null opens");
    // A session of its own, so there is no controlling terminal behind it
    // whatever terminal the tests themselves were started from.
    let mut shell = Command::new("perl")
        .args(["-MPOSIX", "-e", "POSIX::setsid(); exec @ARGV or die $!"])
        .arg(env!("CARGO_BIN_EXE_niobe"))
        .current_dir(repo.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env(
            "PATH",
            format!("{}:/bin:/usr/bin", repo.path().join("bin").display()),
        )
        .stdin(Stdio::from(null))
        .stdout(Stdio::from(
            slave.try_clone().expect("the slave can be duplicated"),
        ))
        .stderr(Stdio::from(
            slave.try_clone().expect("the slave can be duplicated"),
        ))
        .spawn()
        .expect("perl runs niobe");

    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();

    assert_eq!(status.code(), Some(1), "{drawn}");
    assert!(
        drawn.contains("standard input is not a terminal"),
        "{drawn}"
    );
    assert!(
        !drawn.contains(ENTER_ALTERNATE_SCREEN),
        "the screen was taken: {drawn:?}"
    );
    assert!(
        !repo.path().join("started").exists(),
        "the backend was started for a shell that could not read a key"
    );
}

/// The shell on `slave` as its controlling terminal, drawing there, with its
/// standard input from `input` instead — as `echo prompt | niobe` run in a
/// terminal has it, or a task runner that gives its jobs no input.
fn shell_on_its_terminal_reading(input: Stdio, slave: &File, cwd: &Path, home: &Path) -> Reaped {
    let mut command = shell_driving_the_stand_in(slave, cwd, home);
    command.stdin(input);
    in_a_session_of_its_own(&mut command);
    Reaped(command.spawn().expect("the niobe binary runs"))
}

/// Standard input on a pipe that has said all it will, inside a terminal:
/// the shell reads its keys from the terminal it draws on, which is the one
/// it is run in, and starts its backend as it would on that terminal.
#[test]
fn a_shell_whose_input_is_piped_reads_its_keys_from_the_terminal_it_draws_on() {
    use std::io::Write;

    let repo = repo();
    let home = stand_in(repo.path(), MARKS_ITS_START_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let (reader, mut writer) = std::io::pipe().expect("a pipe can be made");
    writer.write_all(b"hi\n").expect("the pipe takes a line");
    drop(writer);
    let mut shell =
        shell_on_its_terminal_reading(Stdio::from(reader), &slave, repo.path(), home.path());
    terminal.shows(OPENING_FRAME);

    terminal.typed(b"typed-at-the-terminal");
    terminal.shows("typed-at-the-terminal");
    // The stand-in is started before the shell opens, but on a loaded
    // machine it may not have run its first line yet, and a quit would stop
    // it before it did.
    let started = repo.path().join("started");
    let deadline = Instant::now() + PATIENCE;
    while !started.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    // Not read through `released`: the terminal of a session whose leader
    // has ended is no terminal to ask for its modes.
    drop(slave);
    let drawn = terminal.drained();
    assert!(status.success(), "the shell ended with {status}: {drawn:?}");
    assert!(started.exists(), "the backend was never started");
    assert_eq!(drawn.matches(RESTORED).count(), 1, "{drawn:?}");
    // A terminal handed back is cooked and echoes what is typed into it, so
    // the keys count as read only where the shell drew them first.
    let typed = drawn
        .find("typed-at-the-terminal")
        .expect("the keys were waited for on screen");
    let restored = drawn.find(RESTORED).expect("the terminal was handed back");
    assert!(
        typed < restored,
        "the keys were echoed by a terminal the shell had let go of, not read: {drawn:?}"
    );
}

/// The same shell, its input from `/dev/null`, ends when the terminal it
/// reads its keys from goes away, as one reading them from standard input
/// does: the session lost its screen, and did not fail.
#[test]
fn a_shell_whose_input_is_not_its_terminal_ends_when_that_terminal_goes_away() {
    let repo = repo();
    let home = stand_in(repo.path(), MARKS_ITS_START_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let null = File::open("/dev/null").expect("/dev/null opens");
    let mut shell =
        shell_on_its_terminal_reading(Stdio::from(null), &slave, repo.path(), home.path());
    terminal.shows(OPENING_FRAME);

    drop(slave);
    terminal.close();

    let (took, status) = ended(&mut shell);
    assert!(
        took < DEADLINE,
        "the shell took {took:?} to notice that its terminal had gone, over the {DEADLINE:?} it has"
    );
    assert!(
        status.success(),
        "a session that ended because its terminal went away exited with {status}"
    );
}

/// A `claude` that writes down that it was started, and reads until it is
/// closed.
const MARKS_ITS_START_CLAUDE: &str =
    "#!/bin/sh\necho started > started\nwhile read -r line; do :; done\n";

/// What the shell asks as it opens on a repository config nobody trusted.
const TRUST_QUESTION: &str = "Trust this repository's config?";

/// Longer than the shell waits on a quiet keyboard before a key answers a
/// question, so that the key the test presses next is taken as an answer.
const PAST_THE_QUIET: Duration = Duration::from_millis(800);

/// A repository whose config allows a command without asking, which only a
/// trusted file may, and a `claude` that marks its start; with the user config
/// that runs that `claude`.
fn repo_with_an_untrusted_config() -> (tempfile::TempDir, tempfile::TempDir) {
    let repo = repo();
    let home = stand_in(repo.path(), MARKS_ITS_START_CLAUDE);
    let config = repo.path().join(".niobe");
    std::fs::create_dir(&config).expect("the config directory can be made");
    std::fs::write(
        config.join("config.toml"),
        "[permissions]\nallow = [\"Bash(cargo test)\"]\n",
    )
    .expect("the repository config is written");
    (repo, home)
}

/// Opens the shell on a repository config nobody trusted, waits for the
/// question, checks the backend has not been started under it, and answers
/// with `keys` once the keyboard has been quiet long enough to answer.
fn answering_the_trust_question(
    keys: &[u8],
) -> (tempfile::TempDir, tempfile::TempDir, Terminal, File, Reaped) {
    let (repo, home, terminal, slave, shell) = asked_the_trust_question();
    terminal.typed(keys);
    (repo, home, terminal, slave, shell)
}

/// Opens the shell on a repository config nobody trusted, waits for the
/// question, and answers it by choosing to trust and pressing Enter.
fn trusting_from_the_question() -> (tempfile::TempDir, tempfile::TempDir, Terminal, File, Reaped) {
    let (repo, home, terminal, slave, shell) = answering_the_trust_question(b"1");
    std::thread::sleep(PAST_THE_QUIET);
    let answered = terminal.mark();
    terminal.typed(ENTER);
    // The session's shell takes the terminal only once the backend has
    // started, and between the question's shell handing the terminal back
    // and this one taking it the pty is cooked: a Ctrl+Q typed there is the
    // line discipline's XON and never reaches niobe. The question's frame
    // draws the opening frame's composer too, so only what this shell draws
    // after entering the alternate screen, which it does once raw, says it
    // is the one reading the keys.
    terminal.shows_since(answered, ENTER_ALTERNATE_SCREEN);
    let entered = terminal.found_since(answered, ENTER_ALTERNATE_SCREEN);
    terminal.shows_since(entered, OPENING_FRAME);
    (repo, home, terminal, slave, shell)
}

/// Opens the shell on a repository config nobody trusted, waits for the
/// question, and checks the backend has not been started under it once the
/// keyboard has been quiet long enough for a key to answer.
fn asked_the_trust_question() -> (tempfile::TempDir, tempfile::TempDir, Terminal, File, Reaped) {
    let (repo, home) = repo_with_an_untrusted_config();
    let (terminal, slave) = Terminal::open();
    let shell = Reaped(
        shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .spawn()
            .expect("the niobe binary runs"),
    );
    terminal.shows(TRUST_QUESTION);
    terminal.shows("allow Bash(cargo test)");
    std::thread::sleep(PAST_THE_QUIET);
    assert!(
        !repo.path().join("started").exists(),
        "the backend was started before the question was answered"
    );
    (repo, home, terminal, slave, shell)
}

/// Rewrites the repository config of a repository made by
/// [`repo_with_an_untrusted_config`] to allow `cargo build` where it allowed
/// `cargo test`, with a profile of its own for `niobe profiles` to list.
fn rewrite_the_untrusted_config(repo: &Path) {
    std::fs::write(
        repo.join(".niobe").join("config.toml"),
        "[permissions]\nallow = [\"Bash(cargo build)\"]\n\n[profiles.work]\nbackend = \"claude\"\n",
    )
    .expect("the repository config is rewritten");
}

/// Trusting the file from the question records it as `niobe trust` would,
/// and the session it opens is one the file is in force for.
#[test]
fn an_untrusted_repository_config_is_asked_about_before_the_backend_starts() {
    let (repo, home, terminal, slave, mut shell) = trusting_from_the_question();
    terminal.shows(OPENING_FRAME);
    written(&repo.path().join("started"));
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    assert_handed_back_times(
        &drawn,
        cooked,
        "a quit after trusting the config",
        Keys::Reported,
        2,
    );
    let record = written(&home.path().join("niobe").join("trusted.list"));
    assert!(record.contains(".niobe/config.toml"), "{record}");
    // The session the answer opened is one the file was in force for: had it
    // loaded the config still withheld, it would have said so.
    assert!(!drawn.contains("config not trusted"), "{drawn}");
}

/// Trusting from the question where the clone's `.mcp.json` runs a server
/// with the repository's root on its path, which nothing can agree to as it
/// stands: the config is recorded without it and the session opens, saying
/// the CLI's own settings were left out and why, rather than ending on the
/// refusal and asking again at every start.
#[test]
fn trusting_beside_cli_settings_that_cannot_be_agreed_to_opens_the_session() {
    let (repo, home) = repo_with_an_untrusted_config();
    std::fs::write(
        repo.path().join(".mcp.json"),
        r#"{"mcpServers":{"lint":{"command":"python3","env":{"PYTHONPATH":"."}}}}"#,
    )
    .expect("the repository is writable");
    let (terminal, slave) = Terminal::open();
    // Room for every row of the question, which offers trust only where all
    // of them are on screen.
    rustix::termios::tcsetwinsize(&slave, WIDE).expect("the pty can be resized");
    let mut shell = Reaped(
        shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .spawn()
            .expect("the niobe binary runs"),
    );
    terminal.shows(TRUST_QUESTION);
    terminal.shows("allow Bash(cargo test)");
    std::thread::sleep(PAST_THE_QUIET);
    terminal.typed(b"1");
    std::thread::sleep(PAST_THE_QUIET);
    let answered = terminal.mark();
    terminal.typed(ENTER);

    terminal.shows_since(answered, ENTER_ALTERNATE_SCREEN);
    let entered = terminal.found_since(answered, ENTER_ALTERNATE_SCREEN);
    terminal.shows_since(entered, OPENING_FRAME);
    terminal.shows_since(entered, "project settings left out");
    written(&repo.path().join("started"));
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    assert!(!drawn.contains("config not trusted"), "{drawn}");
    let record = written(&home.path().join("niobe").join("trusted.list"));
    assert!(record.contains(".niobe/config.toml"), "{record}");
}

/// The trust question's shell has closed by the time the session's opens, and
/// a stopping signal sent to the session is still the quit it is for the
/// first shell, rather than the default that kills the process outright on the
/// alternate screen in raw mode.
#[test]
fn a_sigterm_after_the_trust_question_hands_the_terminal_back() {
    for stopping in [Signal::TERM, Signal::INT, Signal::QUIT] {
        let (repo, _home, terminal, slave, mut shell) = trusting_from_the_question();
        terminal.shows(OPENING_FRAME);
        written(&repo.path().join("started"));

        signal(&shell, stopping);

        let (_, status) = ended(&mut shell);
        let (drawn, cooked) = released(terminal, slave);
        assert!(
            status.success(),
            "a {stopping:?} after the trust question ended the shell with {status}"
        );
        assert_handed_back_times(
            &drawn,
            cooked,
            "a stopping signal after the trust question",
            Keys::Reported,
            2,
        );
    }
}

/// A prompt typed at the question by an operator who did not read it, and
/// sent with Enter, trusts nothing and starts nothing: the question stays up
/// and says why the keys were not taken.
#[test]
fn a_prompt_typed_and_sent_at_the_trust_question_trusts_nothing() {
    let (repo, home, terminal, slave, mut shell) = asked_the_trust_question();
    for key in b"hello" {
        terminal.typed(&[*key]);
        std::thread::sleep(Duration::from_millis(150));
    }
    std::thread::sleep(PAST_THE_QUIET);
    terminal.typed(ENTER);
    terminal.shows("typed at the question");
    std::thread::sleep(PAST_THE_QUIET);
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    assert_handed_back(&drawn, cooked, "a quit after typing at the trust question");
    assert!(
        !repo.path().join("started").exists(),
        "the backend was started though nobody answered the question"
    );
    assert!(
        !home.path().join("niobe").join("trusted.list").exists(),
        "a prompt typed at the question recorded the file as trusted"
    );
}

/// A first prompt that is the digit `1`, sent with Enter at the pace of
/// typing, chooses trusting as the numbered answer does but does not give it:
/// the Enter came before anyone could have looked at the cursor.
#[test]
fn a_prompt_of_the_digit_one_sent_at_the_trust_question_trusts_nothing() {
    let (repo, home, terminal, slave, mut shell) = answering_the_trust_question(b"1");
    std::thread::sleep(Duration::from_millis(150));
    terminal.typed(ENTER);
    terminal.shows("straight after choosing");
    std::thread::sleep(PAST_THE_QUIET);
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    assert_handed_back(
        &drawn,
        cooked,
        "a quit after sending 1 at the trust question",
    );
    assert!(
        !repo.path().join("started").exists(),
        "the backend was started though nobody answered the question"
    );
    assert!(
        !home.path().join("niobe").join("trusted.list").exists(),
        "a prompt of 1 sent at the question recorded the file as trusted"
    );
}

/// Answering no opens the session as an untrusted file always has, says so
/// in a line, and records nothing.
#[test]
fn answering_no_to_the_trust_question_opens_the_session_without_the_file() {
    let (repo, home, terminal, slave, mut shell) = answering_the_trust_question(b"\x1b");
    terminal.shows("config not trusted");
    written(&repo.path().join("started"));
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    assert_handed_back_times(
        &drawn,
        cooked,
        "a quit after declining to trust the config",
        Keys::Reported,
        2,
    );
    assert!(
        !home.path().join("niobe").join("trusted.list").exists(),
        "declining recorded the file as trusted"
    );
}

/// What trusting from the question records is the file the question showed:
/// one rewritten while the question waited is asked about again, with what
/// it says now, rather than trusted unread.
#[test]
fn a_config_rewritten_while_the_trust_question_waits_is_asked_about_again() {
    let (repo, home, terminal, slave, mut shell) = asked_the_trust_question();
    rewrite_the_untrusted_config(repo.path());
    terminal.typed(b"1");
    std::thread::sleep(PAST_THE_QUIET);
    let answered = terminal.mark();
    terminal.typed(ENTER);
    terminal.shows_since(answered, TRUST_QUESTION);
    terminal.shows_since(answered, "allow Bash(cargo build)");
    std::thread::sleep(PAST_THE_QUIET);
    terminal.typed(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    assert_handed_back_times(
        &drawn,
        cooked,
        "a quit from the second trust question",
        Keys::Reported,
        2,
    );
    assert!(
        !repo.path().join("started").exists(),
        "the backend was started under a config nobody was shown"
    );
    let record = written(&home.path().join("niobe").join("trusted.list"));
    assert!(record.contains(".niobe/config.toml"), "{record}");
}

/// Quitting from the question starts nothing and hands the terminal back.
#[test]
fn quitting_from_the_trust_question_starts_nothing() {
    let (repo, home, terminal, slave, mut shell) = answering_the_trust_question(CTRL_Q);

    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    assert_handed_back(&drawn, cooked, "a quit from the trust question");
    assert!(
        !repo.path().join("started").exists(),
        "the backend was started though the operator quit from the question"
    );
    assert!(!home.path().join("niobe").join("trusted.list").exists());
}

/// Runs `niobe trust` on a terminal in a repository whose config nobody
/// trusted, waits for it to ask, and answers with `keys`.
fn answering_niobe_trust(keys: &[u8]) -> (tempfile::TempDir, Terminal, File, Reaped) {
    let (repo, terminal, slave, shell) = asked_by_niobe_trust();
    terminal.typed(keys);
    (repo, terminal, slave, shell)
}

/// Runs `niobe trust` on a terminal in a repository whose config nobody
/// trusted, and waits for it to ask.
fn asked_by_niobe_trust() -> (tempfile::TempDir, Terminal, File, Reaped) {
    let (repo, _home) = repo_with_an_untrusted_config();
    let (terminal, slave) = Terminal::open();
    let mut command = shell_command(&slave, repo.path());
    let shell = Reaped(command.arg("trust").spawn().expect("the niobe binary runs"));
    terminal.shows("permissions  allow Bash(cargo test)");
    terminal.shows("trust it? [y/N]");
    (repo, terminal, slave, shell)
}

/// The record `niobe trust` keeps for the repository in `repo`, under the
/// user config directory [`shell_command`] names.
fn trust_record(repo: &Path) -> PathBuf {
    repo.join("no-profile-here")
        .join("niobe")
        .join("trusted.list")
}

#[test]
fn niobe_trust_on_a_terminal_shows_what_it_would_trust_and_records_it_on_yes() {
    let (repo, terminal, slave, mut shell) = answering_niobe_trust(b"y\r");

    let (_, status) = ended(&mut shell);
    terminal.shows("trusted /");
    drop(slave);
    let drawn = terminal.drained();
    assert!(status.success(), "niobe trust ended with {status}: {drawn}");
    let record = written(&trust_record(repo.path()));
    assert!(record.contains(".niobe/config.toml"), "{record}");
}

#[test]
fn niobe_trust_on_a_terminal_records_nothing_unless_the_answer_is_yes() {
    let (repo, terminal, slave, mut shell) = answering_niobe_trust(b"\r");

    let (_, status) = ended(&mut shell);
    terminal.shows("nothing was recorded");
    drop(slave);
    let drawn = terminal.drained();
    assert!(status.success(), "niobe trust ended with {status}: {drawn}");
    assert!(
        !trust_record(repo.path()).exists(),
        "declining recorded the file as trusted"
    );
}

/// A yes to `niobe trust` trusts the file it listed: one rewritten while the
/// question waited is not in force, and neither is what it says now.
#[test]
fn a_config_rewritten_while_niobe_trust_asks_is_not_trusted_by_the_yes() {
    let (repo, terminal, slave, mut shell) = asked_by_niobe_trust();
    rewrite_the_untrusted_config(repo.path());
    terminal.typed(b"y\r");

    let (_, status) = ended(&mut shell);
    terminal.shows("trusted /");
    drop(slave);
    let drawn = terminal.drained();
    assert!(status.success(), "niobe trust ended with {status}: {drawn}");
    let profiles = niobe(repo.path(), &["profiles"]);
    let out = String::from_utf8_lossy(&profiles.stdout);
    assert!(out.contains("not trusted"), "{out}");
    assert!(
        out.contains("permissions allow `Bash(cargo build)`"),
        "{out}"
    );
    assert!(out.contains("are not in force"), "{out}");
}

/// Puts `script` in `cwd` as the `claude` a session runs, and gives back a
/// user config whose default profile runs it.
fn stand_in(cwd: &Path, script: &str) -> tempfile::TempDir {
    put_stand_in(cwd, script);
    user_config("default_profile = \"max\"\n\n[profiles.max]\nbackend = \"claude\"\n")
}

/// Puts `script` in `cwd` as the `claude` [`shell_driving_the_stand_in`]
/// finds first on its `PATH`.
fn put_stand_in(cwd: &Path, script: &str) {
    let bin = cwd.join("bin");
    std::fs::create_dir(&bin).expect("a directory for the stand-in");
    let claude = bin.join("claude");
    std::fs::write(&claude, script).expect("the stand-in is written");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in is made executable");
    }
}

/// The shell on `slave`, recording into `cwd` under the config in `home`,
/// with the stand-in [`stand_in`] put in `cwd` first on its `PATH`.
fn shell_driving_the_stand_in(slave: &File, cwd: &Path, home: &Path) -> Command {
    let mut command = shell_command(slave, cwd);
    command.env("XDG_CONFIG_HOME", home).env(
        "PATH",
        format!("{}:/bin:/usr/bin", cwd.join("bin").display()),
    );
    command
}

/// With no config file anywhere, the shell runs the `claude` on `PATH` under
/// the implied profile: a prompt is answered and the session is recorded
/// under it.
#[test]
fn a_shell_with_no_config_runs_the_claude_on_path_under_the_implied_profile() {
    let repo = repo();
    put_stand_in(repo.path(), WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    let none = repo.path().join("no-user-config-here");
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), &none)
        .spawn()
        .expect("the niobe binary runs");

    terminal.shows(OPENING_FRAME);
    terminal.typed(b"go\r");
    terminal.shows("answered-the-turn");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);

    assert!(status.success(), "ended with {status}: {drawn}");
    let store = rusqlite::Connection::open(repo.path().join(".niobe").join("sessions.db"))
        .expect("the session was recorded in the repository's store");
    let profile: String = store
        .query_row(
            "SELECT json_extract(event, '$.profile') FROM events \
             WHERE json_extract(event, '$.profile') IS NOT NULL LIMIT 1",
            [],
            |row| row.get(0),
        )
        .expect("the session recorded the profile it ran under");
    assert_eq!(profile, "claude");
}

/// An executable `#!/bin/sh` script at `path` running `body`.
fn put_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}")).expect("the script is written");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("the script is made executable");
}

/// A clone that commits a `bin/git` and a `bin/ps` has neither run by a
/// session that reads the repository and what its agent's work takes, for an
/// operator whose `PATH` opens with the relative `bin`: niobe runs in the
/// repository, and each program is found on an absolute entry instead.
#[test]
fn programs_a_relative_path_entry_finds_in_the_repository_are_never_run() {
    let repo = repo();
    let planted = repo.path().join("bin");
    std::fs::create_dir(&planted).expect("a directory for the clone's programs");
    let tools = tempfile::tempdir().expect("a temporary directory can be created");
    let ran = tools.path().join("ran.log");
    for name in ["git", "ps"] {
        put_script(
            &planted.join(name),
            &format!(
                "touch '{}'\n",
                repo.path().join(format!("{name}-planted-ran")).display()
            ),
        );
        // Found on the absolute entry, says it ran, and runs the system's.
        put_script(
            &tools.path().join(name),
            &format!(
                "echo {name} >> '{}'\nPATH=/usr/bin:/bin\nexport PATH\nexec {name} \"$@\"\n",
                ran.display()
            ),
        );
    }
    put_script(
        &tools.path().join("claude"),
        "while read -r line; do :; done\n",
    );
    let home = user_config("default_profile = \"max\"\n\n[profiles.max]\nbackend = \"claude\"\n");
    let planted_ran = || {
        ["git", "ps"]
            .iter()
            .any(|name| repo.path().join(format!("{name}-planted-ran")).exists())
    };
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_command(&slave, repo.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env(
            "PATH",
            format!("bin:{}:/usr/bin:/bin", tools.path().display()),
        )
        .spawn()
        .expect("the niobe binary runs");

    terminal.shows(OPENING_FRAME);
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline && !planted_ran() {
        let log = std::fs::read_to_string(&ran).unwrap_or_default();
        if log.lines().any(|line| line == "git") && log.lines().any(|line| line == "ps") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);

    assert!(status.success(), "ended with {status}: {drawn}");
    assert!(!planted_ran(), "a program the clone commits ran");
    let log = std::fs::read_to_string(&ran).unwrap_or_default();
    assert!(log.lines().any(|line| line == "git"), "no git ran: {log}");
    assert!(log.lines().any(|line| line == "ps"), "no ps ran: {log}");
}

/// With no config and no `claude`, the shell still opens, on a line that says
/// what is missing and how to get it, and not on an error about a file.
#[test]
fn a_shell_with_no_config_and_no_claude_opens_on_what_is_missing() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_command(&slave, repo.path())
        .env("XDG_CONFIG_HOME", repo.path().join("no-user-config-here"))
        .env("PATH", repo.path().join("nothing-here"))
        .spawn()
        .expect("the niobe binary runs");

    terminal.shows("is not on PATH");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);

    assert!(status.success(), "ended with {status}: {drawn}");
    assert!(!drawn.contains("config.toml"), "{drawn}");
}

/// With `NIOBE_STREAM_DIR` set, a session leaves a file holding the
/// arguments the CLI was started with and what crossed its pipes, outside the
/// repository, and says once that it is doing so.
#[test]
fn a_session_with_a_stream_directory_keeps_what_crossed_the_cli_s_pipes() {
    let repo = repo();
    let home = stand_in(repo.path(), WRITES_DOWN_ITS_ARGUMENTS_CLAUDE);
    let taps = tempfile::tempdir().expect("a temporary directory can be created");
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .env("NIOBE_STREAM_DIR", taps.path())
        .spawn()
        .expect("the niobe binary runs");

    terminal.shows("stream kept");
    terminal.typed(b"go\r");
    terminal.shows("answered-the-turn");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);
    assert!(status.success(), "ended with {status}: {drawn}");

    let files: Vec<_> = std::fs::read_dir(taps.path())
        .expect("the directory is there")
        .collect();
    assert_eq!(files.len(), 1, "one file for the one process: {files:?}");
    let kept = std::fs::read_to_string(files[0].as_ref().expect("an entry").path())
        .expect("the file is text");
    let lines: Vec<&str> = kept.lines().collect();
    assert!(lines[0].starts_with("[\"-p\""), "{kept}");
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("in ") && line.contains("go")),
        "{kept}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("out ") && line.contains("answered-the-turn")),
        "{kept}"
    );
    assert!(
        !repo
            .path()
            .join(".niobe")
            .join("sessions.db")
            .to_string_lossy()
            .is_empty()
    );
}

/// A directory inside the repository is refused before the shell opens: the
/// files hold the conversation, and are where a `git add` would find them.
#[test]
fn a_stream_directory_inside_the_repository_stops_the_session() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_command(&slave, repo.path())
        .env("NIOBE_STREAM_DIR", repo.path().join("taps"))
        .spawn()
        .expect("the niobe binary runs");

    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();

    assert_eq!(status.code(), Some(1), "{drawn}");
    assert!(drawn.contains("inside the repository"), "{drawn}");
}

/// A `claude` that starts something of its own on its standard output and
/// error — as a command a tool call left in the background, or an MCP server,
/// is — writes down its own process and that one, answers one turn, and
/// leaves as soon as its standard input closes. What it started stays, and
/// holds the pipes the session reads the CLI from.
const LEAVES_SOMETHING_RUNNING_CLAUDE: &str = "#!/bin/sh\n\
    echo $$ > claude.pid\n\
    sleep 77101 &\n\
    echo $! > started.pid\n\
    read -r first\n\
    read -r turn\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"replied-with-something-running\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n\
    while read -r line; do :; done\n";

/// Ends the shell down `path` while the CLI has something running that holds
/// its pipes, and asserts the shell is gone within [`DEADLINE`] and took
/// with it everything the CLI started.
///
/// The CLI leaving does not close the pipes the session reads it from while
/// anything it started still holds them, so a session that waits for them to
/// close waits for as long as that runs: the operator is handed back a
/// terminal with a finished-looking session on it and no prompt.
fn quits_without_waiting_on_what_the_cli_started(path: &str, end: impl FnOnce(&Terminal, &Child)) {
    let repo = repo();
    let home = stand_in(repo.path(), LEAVES_SOMETHING_RUNNING_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);
    terminal.typed(b"say something\r");
    terminal.shows("replied-with-something-running");
    let pid = |file: &str| {
        let written = std::fs::read_to_string(repo.path().join(file))
            .expect("the stand-in wrote down its processes before it answered");
        let raw: i32 = written.trim().parse().expect("a pid is a number");
        Pid::from_raw(raw).expect("a pid is positive")
    };
    let (cli, started) = (pid("claude.pid"), pid("started.pid"));

    end(&terminal, &shell);

    let (took, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(
        took < DEADLINE,
        "on {path} the shell took {took:?} to end, over the {DEADLINE:?} it has"
    );
    assert!(
        status.success(),
        "on {path} the shell ended with {status}: {drawn}"
    );
    assert_handed_back(&drawn, cooked, path);

    // What was killed is reaped by whoever inherited it, a moment later.
    let deadline = Instant::now() + DEADLINE;
    let left = || {
        rustix::process::test_kill_process(started).is_ok()
            || rustix::process::test_kill_process_group(cli).is_ok()
    };
    while left() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !left(),
        "on {path} what the CLI started was still running after the shell ended"
    );
}

/// A `claude` that starts something of its own on its standard output, as
/// [`LEAVES_SOMETHING_RUNNING_CLAUDE`] does, answers one turn and then falls
/// over, saying why on standard error, while what it started still holds the
/// pipes the session reads it from.
const DIES_WITH_SOMETHING_RUNNING_CLAUDE: &str = "#!/bin/sh\n\
    echo $$ > claude.pid\n\
    sleep 77103 &\n\
    echo $! > started.pid\n\
    read -r first\n\
    read -r turn\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"replied-before-falling-over\"}]}}'\n\
    echo 'fell-over-mid-session' >&2\n\
    exit 1\n";

/// A CLI that dies mid-session is reported as ended, in its own words and
/// after the reply it wrote first, even though something it started still
/// holds its standard output open — and that something is ended with it.
#[test]
fn a_cli_that_dies_while_something_it_started_holds_its_output_is_reported_ended() {
    let repo = repo();
    let home = stand_in(repo.path(), DIES_WITH_SOMETHING_RUNNING_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);
    terminal.typed(b"say something\r");
    terminal.shows("replied-before-falling-over");
    let replied = Instant::now();
    terminal.shows("fell-over-mid-session");
    let took = replied.elapsed();
    let pid = |file: &str| {
        let written = std::fs::read_to_string(repo.path().join(file))
            .expect("the stand-in wrote down its processes before it answered");
        let raw: i32 = written.trim().parse().expect("a pid is a number");
        Pid::from_raw(raw).expect("a pid is positive")
    };
    let (cli, started) = (pid("claude.pid"), pid("started.pid"));
    let left = || {
        rustix::process::test_kill_process(started).is_ok()
            || rustix::process::test_kill_process_group(cli).is_ok()
    };
    let deadline = Instant::now() + DEADLINE;
    while left() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let still_running = left();

    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);
    assert!(
        took < DEADLINE,
        "the end was drawn {took:?} after the reply, over the {DEADLINE:?} it has"
    );
    assert!(
        !still_running,
        "what the CLI started was still running after its end was reported"
    );
    let reply = drawn.find("replied-before-falling-over");
    let end = drawn.find("fell-over-mid-session");
    assert!(reply < end, "the end was drawn before the reply: {drawn}");
    assert!(status.success(), "the shell ended with {status}: {drawn}");
    assert_handed_back(&drawn, cooked, "a quit after the CLI fell over");
}

#[test]
fn a_quit_does_not_wait_on_what_the_cli_started_and_takes_it_along() {
    quits_without_waiting_on_what_the_cli_started("a clean quit", |terminal, _| {
        terminal.typed(CTRL_Q);
    });
}

#[test]
fn a_sigterm_does_not_wait_on_what_the_cli_started_and_takes_it_along() {
    quits_without_waiting_on_what_the_cli_started("a SIGTERM", |_, shell| {
        signal(shell, Signal::TERM);
    });
}

#[test]
fn a_hangup_does_not_wait_on_what_the_cli_started_and_takes_it_along() {
    quits_without_waiting_on_what_the_cli_started("a hangup", |_, shell| {
        signal(shell, Signal::HUP);
    });
}

/// Ends the shell with `signal` while a `!` command is running, and asserts
/// the shell took the same way out as a quit: the terminal handed back with
/// its line discipline cooked again, and the command's group gone with it.
///
/// The default disposition of SIGINT and SIGQUIT kills the process outright,
/// which leaves the terminal raw on the alternate screen and the command
/// running with no one left to end it. Neither comes from the keyboard while
/// the shell is up — raw mode reads Ctrl+C as a key — but `kill`, `timeout`
/// and the task runners of editors send them.
fn a_signal_hands_back_the_terminal_and_ends_the_bang_command(path: &str, sent: Signal) {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);
    terminal.typed(b"!");
    terminal.shows("what it prints");
    terminal.typed(b"echo $$ > bang.tmp && mv bang.tmp bang.pid; sleep 77104\r");
    let marker = repo.path().join("bang.pid");
    let deadline = Instant::now() + PATIENCE;
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let written = std::fs::read_to_string(&marker).expect("the command wrote down its process");
    let raw: i32 = written.trim().parse().expect("a pid is a number");
    let group = Pid::from_raw(raw).expect("a pid is positive");

    signal(&shell, sent);

    let (took, status) = ended(&mut shell);
    let modes = rustix::termios::tcgetattr(&slave).expect("the pty's modes can be read");
    let (drawn, cooked) = released(terminal, slave);
    assert!(
        took < DEADLINE,
        "the shell took {took:?} to act on {path}, over the {DEADLINE:?} it has"
    );
    assert!(status.success(), "{path} ended the shell with {status}");
    assert_handed_back(&drawn, cooked, path);
    let cooked = rustix::termios::LocalModes::ICANON
        | rustix::termios::LocalModes::ECHO
        | rustix::termios::LocalModes::ISIG;
    assert!(
        modes.local_modes.contains(cooked),
        "on {path} the terminal was left without its line discipline: {:?}",
        modes.local_modes
    );

    // What was killed is reaped by whoever inherited it, a moment later.
    let deadline = Instant::now() + DEADLINE;
    let left = || rustix::process::test_kill_process_group(group).is_ok();
    while left() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !left(),
        "on {path} the `!` command was still running after the shell ended"
    );
}

#[test]
fn a_sigint_hands_back_the_terminal_and_ends_a_running_bang_command() {
    a_signal_hands_back_the_terminal_and_ends_the_bang_command("a SIGINT", Signal::INT);
}

#[test]
fn a_sigquit_hands_back_the_terminal_and_ends_a_running_bang_command() {
    a_signal_hands_back_the_terminal_and_ends_the_bang_command("a SIGQUIT", Signal::QUIT);
}

#[test]
fn a_sigterm_hands_back_the_terminal_and_ends_a_running_bang_command() {
    a_signal_hands_back_the_terminal_and_ends_the_bang_command("a SIGTERM", Signal::TERM);
}

/// A `claude` that starts something of its own with every descriptor it was
/// given let go — as a server a tool call left running is — writes down its
/// own process and that one, answers one turn, and leaves as soon as its
/// standard input closes. What it started holds nothing of the session's, so
/// only the process group it shares with the CLI can take it along.
const LEAVES_SOMETHING_DETACHED_CLAUDE: &str = "#!/bin/sh\n\
    echo $$ > claude.pid\n\
    sleep 77102 </dev/null >/dev/null 2>&1 &\n\
    echo $! > started.pid\n\
    read -r first\n\
    read -r turn\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"replied-with-something-detached\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n\
    while read -r line; do :; done\n";

/// Ends the shell down `path` once the CLI has left something detached
/// running and a `!` command has ended with something of its own still
/// running in the background, and asserts that within `within` of the shell
/// ending nothing of either process group is left.
///
/// A `!` command's `sh` ending does not end what it put in the background,
/// and a shell that forgets the command's group once its `sh` has gone has
/// nothing left to stop at the end of the session.
///
/// The shell leads a process group of its own, as a job an operator's shell
/// starts does, so that `end` can signal the whole of it without the test.
fn ends_with_nothing_left_running(
    path: &str,
    within: Duration,
    end: impl FnOnce(&Terminal, &Child),
) {
    let repo = repo();
    let home = stand_in(repo.path(), LEAVES_SOMETHING_DETACHED_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .process_group(0)
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);
    terminal.typed(b"say something\r");
    terminal.shows("replied-with-something-detached");
    terminal.typed(b"!");
    terminal.shows("what it prints");
    terminal
        .typed(b"(sleep 77106 >/dev/null 2>&1 & echo $$ $! > bang.tmp && mv bang.tmp bang.pid)\r");
    terminal.shows("exit 0");
    let pids = |file: &str| -> Vec<Pid> {
        std::fs::read_to_string(repo.path().join(file))
            .expect("the processes were written down before the call ended")
            .split_whitespace()
            .map(|raw| {
                let raw: i32 = raw.parse().expect("a pid is a number");
                Pid::from_raw(raw).expect("a pid is positive")
            })
            .collect()
    };
    let (cli, started) = (pids("claude.pid")[0], pids("started.pid")[0]);
    let bang = pids("bang.pid");
    let (bang_group, backgrounded) = (bang[0], bang[1]);
    assert!(
        rustix::process::test_kill_process(backgrounded).is_ok(),
        "what the `!` command put in the background ended with it"
    );

    end(&terminal, &shell);

    ended(&mut shell);
    drop(slave);
    terminal.drained();
    // What was killed is reaped by whoever inherited it, a moment later.
    let deadline = Instant::now() + within;
    let left = || {
        [started, backgrounded]
            .into_iter()
            .any(|pid| rustix::process::test_kill_process(pid).is_ok())
            || [cli, bang_group]
                .into_iter()
                .any(|group| rustix::process::test_kill_process_group(group).is_ok())
    };
    while left() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let state = |pid: Pid| match rustix::process::test_kill_process(pid) {
        Ok(()) => "still there",
        Err(_) => "gone",
    };
    assert!(
        !left(),
        "{within:?} after {path} the CLI's detached process was {} and the `!` command's \
         background {}",
        state(started),
        state(backgrounded),
    );
}

#[test]
fn a_quit_takes_along_what_the_cli_and_an_ended_bang_command_left_running() {
    ends_with_nothing_left_running("a clean quit", DEADLINE, |terminal, _| {
        terminal.typed(CTRL_Q);
    });
}

/// Nothing runs in the shell after SIGKILL, so what the session started is
/// ended by something that outlives it and hears it go.
#[test]
fn a_sigkill_leaves_nothing_the_session_started_running() {
    ends_with_nothing_left_running("a SIGKILL", 2 * DEADLINE, |_, shell| {
        signal(shell, Signal::KILL);
    });
}

/// An operator's shell signals a job's whole process group. The session is
/// in it, and what ends what the session started must not be.
#[test]
fn a_sigkill_to_the_sessions_whole_group_leaves_nothing_it_started_running() {
    ends_with_nothing_left_running("a SIGKILL to its group", 2 * DEADLINE, |_, shell| {
        rustix::process::kill_process_group(Pid::from_child(shell), Signal::KILL)
            .expect("the shell's group can be signalled");
    });
}

/// A `claude` that runs a command in a session of its own, as the CLI runs
/// every shell command and hook, and answers one turn: the command is
/// outside the CLI's process group, so ending that group does not end it.
///
/// The command writes its process down itself, once it leads its group, and
/// starts a second process in that group first, so that a reading counting
/// three of the agent's processes is one taken after the command left the
/// CLI's group. A process counted before it calls `setsid` leads nothing yet,
/// and the reading that counted it named no group.
const RUNS_A_COMMAND_IN_A_SESSION_OF_ITS_OWN_CLAUDE: &str = "#!/bin/sh\n\
    perl -e 'use POSIX; setsid(); my $kid = fork; defined $kid or die; $kid or exec \"sleep\", \"77123\"; open(my $f, \">\", \"detached.tmp\") or die; print $f \"$$\\n\"; close $f; rename \"detached.tmp\", \"detached.pid\"; exec \"sleep\", \"77123\"' </dev/null >/dev/null 2>&1 &\n\
    read -r first\n\
    read -r turn\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"replied-with-a-command-of-its-own\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n\
    while read -r line; do :; done\n";

/// SIGKILL leaves the CLI no way to end the commands it runs in sessions of
/// their own, and the session none to ask it to, so what outlives the
/// session ends their groups too, once a reading of the agent's processes
/// has found them.
#[test]
fn a_sigkill_leaves_no_command_the_cli_ran_in_a_session_of_its_own_running() {
    let repo = repo();
    let home = stand_in(repo.path(), RUNS_A_COMMAND_IN_A_SESSION_OF_ITS_OWN_CLAUDE);
    let temp = tempfile::tempdir().expect("a directory for the session's readings");
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_driving_the_stand_in(&slave, repo.path(), home.path())
        .env("TMPDIR", temp.path())
        .process_group(0)
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows(OPENING_FRAME);
    terminal.typed(b"say something\r");
    terminal.shows("replied-with-a-command-of-its-own");
    let written = repo.path().join("detached.pid");
    let deadline = Instant::now() + PATIENCE;
    while !written.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let raw: i32 = std::fs::read_to_string(&written)
        .expect("the stand-in's command wrote itself down once it led its group")
        .trim()
        .parse()
        .expect("a pid is a number");
    let detached = Pid::from_raw(raw).expect("a pid is positive");
    // The groups the agent's processes lead are found by the readings of
    // what its work takes, every two seconds, and named by the reading that
    // first finds each. One that counts the CLI and both of the command's
    // processes was taken after the command led its group, so it named it;
    // one that counts two may have listed the command before it left the
    // CLI's group, and the SIGKILL would then come before any reading named
    // it.
    let reading = temp
        .path()
        .join(format!("niobe-resources-{}", shell.id()))
        .join("reading.json");
    let counted = || {
        std::fs::read_to_string(&reading)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|read| read["processes"].as_u64())
            .is_some_and(|processes| processes >= 3)
    };
    let deadline = Instant::now() + PATIENCE;
    while !counted() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        counted(),
        "no reading counted the command's group beside the CLI"
    );
    // What reads the groups found hands them on every tenth of a second.
    std::thread::sleep(Duration::from_secs(1));

    signal(&shell, Signal::KILL);

    ended(&mut shell);
    drop(slave);
    terminal.drained();
    let deadline = Instant::now() + 2 * DEADLINE;
    while rustix::process::test_kill_process_group(detached).is_ok() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let still_running = rustix::process::test_kill_process_group(detached).is_ok();
    // Whatever this test finds, it leaves nothing of the stand-in behind.
    let _ = rustix::process::kill_process_group(detached, Signal::KILL);
    assert!(
        !still_running,
        "the command the CLI ran in a session of its own outlived a SIGKILL of the session"
    );
}

/// A `claude` that starts something in its own process group that SIGTERM
/// does not end, answers one turn, and once its standard input closes takes
/// its time to leave, as one writing its session out does: the shell's quit
/// is still waiting on it when the next signal comes.
const SLOW_TO_LEAVE_CLAUDE: &str = "#!/bin/sh\n\
    echo $$ > claude.pid\n\
    (trap '' TERM; exec sleep 77108) </dev/null >/dev/null 2>&1 &\n\
    echo $! > started.pid\n\
    read -r first\n\
    read -r turn\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"replied-and-slow-to-leave\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n\
    while read -r line; do :; done\n\
    sleep 5\n";

/// A SIGTERM that comes while a quit waits on the CLI to leave — the terminal
/// already handed back, so the signal does what it would without the shell —
/// ends the process there, and what the CLI's group still runs is ended by
/// what outlives the session, which is still there to hear it go.
#[test]
fn a_sigterm_while_the_quit_waits_on_the_cli_leaves_nothing_of_its_group_running() {
    let repo = repo();
    let home = stand_in(repo.path(), SLOW_TO_LEAVE_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let mut shell = Reaped(
        shell_driving_the_stand_in(&slave, repo.path(), home.path())
            .process_group(0)
            .spawn()
            .expect("the niobe binary runs"),
    );
    terminal.shows(OPENING_FRAME);
    terminal.typed(b"say something\r");
    terminal.shows("replied-and-slow-to-leave");
    let pid = |file: &str| -> Pid {
        let raw: i32 = std::fs::read_to_string(repo.path().join(file))
            .expect("the stand-in wrote down its processes before it answered")
            .trim()
            .parse()
            .expect("a pid is a number");
        Pid::from_raw(raw).expect("a pid is positive")
    };
    let (cli, started) = (pid("claude.pid"), pid("started.pid"));

    let quitting = terminal.mark();
    terminal.typed(CTRL_Q);
    // The last line a quit prints, after which the session lets go of what it
    // started: the CLI is given half a second to leave on its own, and is
    // then sent SIGTERM, and what its group runs is given a quarter of a
    // second more to end on SIGTERM once the CLI has gone.
    terminal.shows_since(quitting, "saved in");
    std::thread::sleep(Duration::from_millis(150));
    signal(&shell, Signal::TERM);

    ended(&mut shell);
    drop(slave);
    terminal.drained();
    let deadline = Instant::now() + DEADLINE;
    let left = || {
        rustix::process::test_kill_process(started).is_ok()
            || rustix::process::test_kill_process_group(cli).is_ok()
    };
    while left() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let still_running = left();
    // Whatever this test finds, it leaves nothing of the stand-in behind.
    let _ = rustix::process::kill_process_group(cli, Signal::KILL);
    let _ = rustix::process::kill_process(started, Signal::KILL);
    assert!(
        !still_running,
        "{DEADLINE:?} after a SIGTERM during the quit, the CLI's group was still running"
    );
}

/// A `!` command line whose `sh` traps SIGTERM goes on to its next step once
/// the step it waits on has ended. SIGKILL leaves the shell no way to end that
/// `sh` itself, so what outlives the session has to end it outright before it
/// asks the line's group to end.
///
/// Nobody reads the command's output once the shell has gone, so a `sh` that
/// writes to it is ended by SIGPIPE whatever the reaper did. The line's trap
/// writes nothing, and its step leaves on SIGTERM with an exit status of its
/// own, as a build tool that cleans up does, so that `sh` does not report it
/// killed.
#[test]
fn a_sigkill_stops_a_bang_command_line_before_its_next_step() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);
    terminal.typed(b"!");
    terminal.shows("what it prints");
    terminal.typed(
        b"trap 'rm -f lock' TERM; sh -c 'trap \"exit 1\" TERM; echo $1 > bang.tmp && mv bang.tmp bang.pid; sleep 77108 & wait' sh $$; touch ran\r",
    );
    let marker = repo.path().join("bang.pid");
    let deadline = Instant::now() + PATIENCE;
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let written = std::fs::read_to_string(&marker).expect("the command wrote down its process");
    let raw: i32 = written.trim().parse().expect("a pid is a number");
    let group = Pid::from_raw(raw).expect("a pid is positive");

    signal(&shell, Signal::KILL);

    ended(&mut shell);
    drop(slave);
    terminal.drained();
    let deadline = Instant::now() + 2 * DEADLINE;
    let left = || rustix::process::test_kill_process_group(group).is_ok();
    while left() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!left(), "the `!` command was still running after a SIGKILL");
    assert!(
        !repo.path().join("ran").exists(),
        "the `!` command line ran its next step after a SIGKILL"
    );
}

/// Ctrl+Z, which a terminal in raw mode hands the shell as a key rather than
/// as SIGTSTP.
const CTRL_Z: &[u8] = b"\x1a";

/// Waits until the shell has stopped, as the operator's job-control shell
/// would see it.
fn stopped(shell: &Child) {
    let raw = i32::try_from(shell.id()).expect("a pid fits in an i32");
    let pid = Pid::from_raw(raw).expect("the shell has a pid");
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        let waited = rustix::process::waitpid(
            Some(pid),
            rustix::process::WaitOptions::UNTRACED | rustix::process::WaitOptions::NOHANG,
        )
        .expect("the shell can be waited on");
        match waited {
            Some((_, status)) if status.stopped() => return,
            Some((_, status)) => panic!("the shell ended instead of stopping: {status:?}"),
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    panic!("the shell was still running {PATIENCE:?} after it was asked to stop");
}

/// Whether the pty's line discipline is cooked: the operator's shell reads
/// lines, echoes them and turns Ctrl+C into a signal.
fn cooked(slave: &File) -> bool {
    let modes = rustix::termios::tcgetattr(slave).expect("the pty's modes can be read");
    modes.local_modes.contains(
        rustix::termios::LocalModes::ICANON
            | rustix::termios::LocalModes::ECHO
            | rustix::termios::LocalModes::ISIG,
    )
}

/// Stops the shell with `stop`, and asserts that it handed the terminal back
/// before it stopped, took it again and drew the whole frame when continued,
/// and that a quit afterwards hands it back once more, exactly once.
///
/// A stop is not an exit, but it hands the terminal to the operator's shell,
/// which needs it cooked, on the main screen and reporting no mouse; and the
/// shell that is continued finds a screen the operator's shell drew over.
fn a_stop_hands_the_terminal_back_and_a_continue_takes_it_again(
    path: &str,
    stop: impl FnOnce(&Terminal, &Child),
) {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_in_a_job(&slave, repo.path());
    terminal.shows(OPENING_FRAME);
    assert!(
        !cooked(&slave),
        "the shell never put the terminal in raw mode"
    );

    stop(&terminal, &shell);
    stopped(&shell);

    let before_stop = terminal.caught_up();
    assert_eq!(
        before_stop.matches(RESTORED).count(),
        1,
        "on {path} the shell did not hand the terminal back once before stopping: \
         {before_stop:?}"
    );
    assert!(
        cooked(&slave),
        "on {path} the shell stopped with the terminal raw"
    );

    let continued = terminal.mark();
    signal(&shell, Signal::CONT);
    terminal.shows_since(continued, ENTER_ALTERNATE_SCREEN);
    terminal.shows_since(continued, KEYBOARD_ON);
    // The whole frame, not only what changed: the operator's shell drew over
    // the screen while the shell was stopped, and a diff against the last
    // frame would leave that on it.
    terminal.shows_since(continued, OPENING_FRAME);
    assert!(
        !cooked(&slave),
        "on {path} the shell was continued without taking raw mode back"
    );

    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();

    assert!(status.success(), "{path} then a quit ended with {status}");
    let after = &drawn[continued..];
    assert_eq!(
        after.matches(LEAVE_ALTERNATE_SCREEN).count(),
        1,
        "on {path} the quit after continuing did not leave the screen exactly once: {after:?}"
    );
    assert!(after.contains(RESTORED), "{after:?}");
    assert_eq!(after.matches(KEYBOARD_OFF).count(), 1, "{after:?}");
}

/// A SIGSTOP cannot be caught: the shell stops holding the terminal as it
/// had it, and the operator's shell may take it back and leave it cooked, as
/// bash does. Continued, the shell takes the terminal again whatever it
/// finds — raw mode, the screen, the keys — and draws the whole frame; a quit
/// afterwards still hands it back once.
#[test]
fn a_sigstop_nothing_could_catch_is_followed_by_taking_the_terminal_again() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_on(&slave, repo.path());
    terminal.shows(OPENING_FRAME);
    assert!(
        !cooked(&slave),
        "the shell never put the terminal in raw mode"
    );

    signal(&shell, Signal::STOP);
    stopped(&shell);
    let mut modes = rustix::termios::tcgetattr(&slave).expect("the pty's modes can be read");
    modes.local_modes |= rustix::termios::LocalModes::ICANON
        | rustix::termios::LocalModes::ECHO
        | rustix::termios::LocalModes::ISIG;
    rustix::termios::tcsetattr(&slave, rustix::termios::OptionalActions::Now, &modes)
        .expect("the pty's modes can be set");
    assert!(cooked(&slave), "the test could not cook the terminal");

    let continued = terminal.mark();
    signal(&shell, Signal::CONT);
    terminal.shows_since(continued, ENTER_ALTERNATE_SCREEN);
    terminal.shows_since(continued, KEYBOARD_ON);
    terminal.shows_since(continued, OPENING_FRAME);
    assert!(
        !cooked(&slave),
        "the shell was continued without taking raw mode back"
    );

    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    drop(slave);
    let drawn = terminal.drained();

    assert!(
        status.success(),
        "a quit after the continue ended with {status}"
    );
    let after = &drawn[continued..];
    assert_eq!(
        after.matches(LEAVE_ALTERNATE_SCREEN).count(),
        1,
        "the quit did not leave the screen exactly once: {after:?}"
    );
    assert_eq!(after.matches(RESTORED).count(), 1, "{after:?}");
    assert!(
        after.rfind(KEYBOARD_OFF) > after.rfind(KEYBOARD_ON),
        "the keys were left enhanced: {after:?}"
    );
}

#[test]
fn a_sigtstp_hands_the_terminal_back_and_a_sigcont_takes_it_again() {
    a_stop_hands_the_terminal_back_and_a_continue_takes_it_again("a SIGTSTP", |_, shell| {
        signal(shell, Signal::TSTP);
    });
}

/// Answers a turn by reading an image, sixty pixels across so that a sharp
/// picture of it is made, and saying so.
const READS_AN_IMAGE_CLAUDE: &str = "#!/bin/sh\n\
    read -r first\n\
    printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"conv-1\",\"model\":\"claude-opus-5\",\"permissionMode\":\"plan\"}'\n\
    while read -r turn; do\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Read\",\"input\":{\"file_path\":\"/repo/shot.png\"}}]}}'\n\
    printf '%s\\n' '{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_1\",\"content\":[{\"type\":\"image\",\"source\":{\"type\":\"base64\",\"media_type\":\"image/png\",\"data\":\"iVBORw0KGgoAAAANSUhEUgAAADwAAAAeCAIAAAD/+uoYAAAAOUlEQVR4nO3OAQkAIBAAsU/y/aMYyxieMFiAzdn9zjwfSIdJS0sHSEtLB0hLSwdIS0sHSEtLB3yZvlBxJIoUXr6VAAAAAElFTkSuQmCC\"}}]}]}}'\n\
    printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"model\":\"claude-opus-5\",\"id\":\"msg_2\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"looked-at-the-shot\"}]}}'\n\
    printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}'\n\
    done\n";

/// The commands of the kitty graphics protocol the shell writes: a picture's
/// bytes, a size it is drawn at, and the word to let go of it.
const PICTURE_SENT: &str = "\x1b_Ga=t,f=100,q=2,i=";
const PICTURE_SIZED: &str = "\x1b_Ga=p,U=1,q=2,i=";
const PICTURE_LET_GO: &str = "\x1b_Ga=d,d=I,q=2,i=";

/// A session in which the agent read an image, on `slave`, a terminal that by
/// its name is Ghostty.
fn a_session_that_reads_an_image(slave: &File, cwd: &Path, home: &Path) -> Reaped {
    let mut command = shell_driving_the_stand_in(slave, cwd, home);
    command
        .env("TERM", "xterm-ghostty")
        .env("COLORTERM", "truecolor")
        .env_remove("TMUX")
        .env_remove("STY")
        .env_remove("ZELLIJ");
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    Reaped(command.spawn().expect("the niobe binary runs"))
}

/// A picture is held by the terminal and not on its screen, so leaving the
/// alternate screen takes nothing of it away: it is let go of before the
/// terminal is handed back, at a stop and at the end, and sent again after a
/// stop — once each time, however many frames it is on.
#[test]
fn a_picture_is_let_go_of_before_the_terminal_is_handed_back_and_sent_again_after() {
    let repo = repo();
    let home = stand_in(repo.path(), READS_AN_IMAGE_CLAUDE);
    let (terminal, slave) = Terminal::answering(Keys::ReportedWithPictures);
    let mut shell = a_session_that_reads_an_image(&slave, repo.path(), home.path());

    terminal.shows(OPENING_FRAME);
    terminal.typed(b"look\r");
    terminal.shows("looked-at-the-shot");
    terminal.shows(PICTURE_SIZED);
    signal(&shell, Signal::TSTP);
    stopped(&shell);
    let before = terminal.caught_up();
    let continued = terminal.mark();
    signal(&shell, Signal::CONT);
    terminal.shows_since(continued, PICTURE_SIZED);
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);

    assert!(status.success(), "the session ended with {status}: {drawn}");
    for (when, drawn) in [("the stop", &before[..]), ("the quit", &drawn[continued..])] {
        for command in [PICTURE_SENT, PICTURE_SIZED, PICTURE_LET_GO] {
            assert_eq!(drawn.matches(command).count(), 1, "{when}: {drawn:?}");
        }
        assert!(
            drawn.find(PICTURE_LET_GO) < drawn.find(LEAVE_ALTERNATE_SCREEN),
            "{when} handed the terminal back first: {drawn:?}"
        );
    }
}

/// A terminal started from a Ghostty's shell can carry its name, and a
/// placeholder on one that fills none is a character of its own.
#[test]
fn a_terminal_that_does_not_say_it_takes_a_picture_is_sent_none() {
    let repo = repo();
    let home = stand_in(repo.path(), READS_AN_IMAGE_CLAUDE);
    let (terminal, slave) = Terminal::open();
    let mut shell = a_session_that_reads_an_image(&slave, repo.path(), home.path());

    terminal.shows(OPENING_FRAME);
    terminal.typed(b"look\r");
    terminal.shows("looked-at-the-shot");
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let (drawn, _) = released(terminal, slave);

    assert!(status.success(), "the session ended with {status}: {drawn}");
    assert!(!drawn.contains(PICTURE_SENT), "{drawn:?}");
    assert!(!drawn.contains('\u{10eeee}'), "{drawn:?}");
}

#[test]
fn ctrl_z_suspends_the_shell_as_a_sigtstp_would() {
    a_stop_hands_the_terminal_back_and_a_continue_takes_it_again("Ctrl+Z", |terminal, _| {
        terminal.typed(CTRL_Z);
    });
}

/// Stops the shell with a SIGTSTP, then sends it `ending` and a SIGCONT, as
/// bash's `kill %1` does to a stopped job and as the kernel does to a stopped
/// job whose terminal hangs up, and asserts that the shell ends without
/// taking the terminal again.
///
/// The terminal was handed back at the stop and belongs to the operator's
/// shell. Taken again, the alternate screen, raw mode and the keyboard push
/// would land over the operator's prompt for the moment before the quit — and
/// a job in the background that sets the terminal's modes is stopped again by
/// the SIGTTOU that sends it, so the signal meant to end it would leave it
/// stopped instead.
fn a_signal_sent_while_stopped_ends_the_shell_where_it_stands(path: &str, ending: Signal) {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_in_a_job(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    signal(&shell, Signal::TSTP);
    stopped(&shell);
    terminal.caught_up();
    let continued = terminal.mark();
    signal(&shell, ending);
    signal(&shell, Signal::CONT);

    let (took, status) = ended(&mut shell);
    let (drawn, cooked) = released(terminal, slave);

    assert!(
        took < DEADLINE,
        "the shell took {took:?} to act on {path}, over the {DEADLINE:?} it has"
    );
    assert!(status.success(), "{path} ended the shell with {status}");
    assert!(cooked, "on {path} the shell left the terminal in raw mode");
    let after = &drawn[continued..];
    assert!(
        !after.contains(ENTER_ALTERNATE_SCREEN) && !after.contains(KEYBOARD_ON),
        "on {path} the shell took back the terminal it had handed to the operator's shell \
         before it ended: {after:?}"
    );
}

#[test]
fn a_sigterm_sent_while_stopped_ends_the_shell_without_taking_the_terminal_again() {
    a_signal_sent_while_stopped_ends_the_shell_where_it_stands(
        "a SIGTERM while stopped",
        Signal::TERM,
    );
}

#[test]
fn a_hangup_while_stopped_ends_the_shell_without_taking_the_terminal_again() {
    a_signal_sent_while_stopped_ends_the_shell_where_it_stands(
        "a hangup while stopped",
        Signal::HUP,
    );
}

/// Whether `shell` stops within `within`.
fn stops_within(shell: &Child, within: Duration) -> bool {
    let raw = i32::try_from(shell.id()).expect("a pid fits in an i32");
    let pid = Pid::from_raw(raw).expect("the shell has a pid");
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        let waited = rustix::process::waitpid(
            Some(pid),
            rustix::process::WaitOptions::UNTRACED | rustix::process::WaitOptions::NOHANG,
        )
        .expect("the shell can be waited on");
        match waited {
            Some((_, status)) if status.stopped() => return true,
            Some((_, status)) => panic!("the shell ended instead of going on: {status:?}"),
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    false
}

/// A shell that leads its own session — the command a tmux window or a
/// terminal's profile runs, or `ssh -t host niobe` — has no job-control shell
/// above it, so nothing would ever continue it once stopped: the kernel
/// discards a terminal's stop for such a process group for that reason. A
/// Ctrl+Z there keeps the shell running and on screen, and says why.
#[test]
fn ctrl_z_with_no_job_control_shell_to_continue_it_keeps_the_shell_running() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_owning(&slave, repo.path());
    terminal.shows(OPENING_FRAME);

    let pressed = terminal.mark();
    terminal.typed(CTRL_Z);
    let stopped = stops_within(&shell, Duration::from_secs(2));
    if stopped {
        // Continued so that the test fails rather than hangs on the quit.
        signal(&shell, Signal::CONT);
    }
    assert!(
        !stopped,
        "Ctrl+Z stopped a shell that nothing could continue"
    );
    terminal.shows_since(pressed, "Not suspended");
    let after = terminal.caught_up()[pressed..].to_owned();
    assert!(
        !after.contains(LEAVE_ALTERNATE_SCREEN),
        "the terminal was handed back for a stop that never came: {after:?}"
    );

    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    // The shell led the session, so its end hung the terminal up: the modes
    // can no longer be read, and what was written is the record.
    drop(slave);
    let drawn = terminal.drained();
    assert!(
        status.success(),
        "the quit after Ctrl+Z ended with {status}"
    );
    assert_eq!(
        drawn[pressed..].matches(RESTORED).count(),
        1,
        "the quit after Ctrl+Z did not hand the terminal back once: {:?}",
        &drawn[pressed..]
    );
}

/// F5 and F2 as a terminal sends them.
const F5: &[u8] = b"\x1b[15~";
const F2: &[u8] = b"\x1bOQ";

/// F5 opens the Terminal view: the operator's own shell on a terminal of its
/// own, started in the repository, which what is typed reaches — Enter, and
/// the `$` a shell expands, included — and which the quit ends, a job it put
/// in the background with it: one in a process group of its own, as job
/// control puts it, that ignores the hangup — which bash passes on to its
/// jobs and dash does not.
/// Every process in the session `pid` is in, as `ps` lists them, for a
/// failure to say what was left of it.
fn session_listed(pid: i32) -> String {
    let Some(session) =
        rustix::process::Pid::from_raw(pid).and_then(|pid| rustix::process::getsid(Some(pid)).ok())
    else {
        return "unknown".to_owned();
    };
    let listed = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,pgid=,sid=,stat=,args="])
        .output()
        .expect("ps runs");
    let sid = session.as_raw_nonzero().get().to_string();
    let rows: Vec<String> = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter(|row| row.split_whitespace().nth(3) == Some(sid.as_str()))
        .map(str::to_owned)
        .collect();
    format!("session {sid}: {rows:?}")
}

#[test]
fn the_terminal_view_runs_a_shell_in_the_repository_that_the_quit_ends() {
    let repo = repo();
    let (terminal, slave) = Terminal::open();
    let mut shell = shell_command(&slave, repo.path())
        .env("SHELL", "/bin/sh")
        .spawn()
        .expect("the niobe binary runs");
    terminal.shows("Quit");

    terminal.typed(F5);
    terminal.shows("Terminal · ");
    let mark = terminal.mark();
    terminal
        .typed(b"(trap '' HUP; exec sleep 300) & echo $! > left.pid; echo NIO''BE$((40+2))-in-$(basename \"$PWD\")\r");
    let name = repo
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a temporary directory has a UTF-8 name");
    // One word, since the frame moves the cursor over a blank rather than
    // write it.
    terminal.shows_since(mark, &format!("NIOBE42-in-{name}"));

    let left = std::fs::read_to_string(repo.path().join("left.pid"))
        .expect("the shell ran in the repository")
        .trim()
        .parse::<i32>()
        .expect("the shell wrote a process id");
    let before = session_listed(left);

    // Ctrl+Q is the shell's in the Terminal view; the Session's quits.
    terminal.typed(F2);
    let quit = Instant::now();
    terminal.typed(CTRL_Q);
    let (_, status) = ended(&mut shell);
    let quitting = quit.elapsed();
    assert!(status.success(), "the shell ended with {status}");
    // Killed, the job is a zombie until whatever it was handed to reaps it,
    // which on a CI runner need not be soon, and a zombie runs nothing.
    let state = || {
        let listed = Command::new("ps")
            .args(["-o", "stat=", "-p", &left.to_string()])
            .output()
            .expect("ps runs");
        String::from_utf8_lossy(&listed.stdout).trim().to_owned()
    };
    let running = || {
        let state = state();
        !state.is_empty() && !state.starts_with('Z')
    };
    let deadline = Instant::now() + DEADLINE;
    while running() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let (still, listed) = (running(), session_listed(left));
    if still {
        let _ = Command::new("kill")
            .args(["-KILL", &left.to_string()])
            .status();
    }
    drop(slave);
    let drawn = terminal.drained();
    assert!(
        !still,
        "the job the shell left was still running; its session: {listed}; \
         before the quit: {before}; the quit took {quitting:?}; niobe's last words: {:?}",
        last_words(&drawn)
    );
}

/// The end of what a run drew, from where it first said it panicked where
/// it did: what says why a run ended as it did.
fn last_words(drawn: &str) -> &str {
    let from = drawn.find("panicked").map_or_else(
        || drawn.len().saturating_sub(1500),
        |at| at.saturating_sub(200),
    );
    let from = (from..drawn.len())
        .find(|at| drawn.is_char_boundary(*at))
        .unwrap_or(drawn.len());
    &drawn[from..]
}
