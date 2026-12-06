// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Waiting for the operator to type.
//!
//! The loop waits on the terminal's descriptor itself rather than in
//! `crossterm::event::poll`, because that call never comes back once the
//! terminal it reads from is gone. crossterm reads the descriptor until it gets
//! a byte or an error it knows, and a terminal whose other end has closed
//! answers end-of-file for ever: the process spins at a whole core, and, being
//! inside crossterm, never reads the shutdown flag again, so a SIGTERM cannot
//! end it either.
//!
//! `poll(2)` reports that hangup as POLLHUP, which is the one thing a read
//! cannot say. So the wait happens here. Where it does, the read does too, and
//! [`crate::keys`] makes events of what it read: crossterm drops the form tmux
//! sends Shift+Enter in. Where `poll(2)` cannot see the terminal, crossterm
//! both waits and reads.

use std::io;
#[cfg(unix)]
use std::io::IsTerminal;
use std::time::Duration;

use ratatui::crossterm::event::{self, Event};

#[cfg(unix)]
use crate::keys::Decoder;

#[cfg(unix)]
use std::os::fd::{AsFd, BorrowedFd};

#[cfg(unix)]
use rustix::event::{PollFd, PollFlags, Timespec};

/// What a wait on the terminal found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Input {
    /// There is something to read.
    Ready,
    /// Nothing was typed before the wait timed out.
    Idle,
    /// The terminal the shell reads from is gone; nothing will come from it
    /// again.
    // Only `poll(2)` reports a hangup, and the shell polls only on Unix.
    #[cfg_attr(not(unix), allow(dead_code))]
    HungUp,
}

/// How this session waits for input.
///
/// Carries the one decision made when the shell opens: whether `poll(2)` can
/// see the descriptor crossterm reads, and so whether the shell reads the
/// terminal itself.
#[derive(Debug)]
pub(crate) struct Wait {
    #[cfg(unix)]
    polls_the_terminal: bool,
    /// What the shell's own reads have made of the terminal so far, including
    /// a sequence one read cut short.
    #[cfg(unix)]
    decoder: Decoder,
}

/// How much one read of the terminal takes. A paste longer than this is read
/// in turns within the same tick.
#[cfg(unix)]
const READ_SIZE: usize = 1024;

impl Wait {
    /// Decides how this session waits.
    ///
    /// The shell reads standard input, and the binary makes the terminal its
    /// standard input before the shell opens where it was not: crossterm,
    /// which reads `/dev/tty` instead, cannot wait on that safely — macOS's
    /// kqueue refuses it, and a closed one is read for ever. crossterm waits
    /// and reads only where standard input is a terminal `poll(2)` cannot
    /// see, or still no terminal at all.
    pub(crate) fn on_the_terminal() -> Self {
        Self {
            #[cfg(unix)]
            polls_the_terminal: io::stdin().is_terminal() && poll_sees_stdin(),
            #[cfg(unix)]
            decoder: Decoder::default(),
        }
    }

    /// Waits up to `timeout` for the operator to type, and no longer than an
    /// open paste waits for the terminal to go quiet.
    pub(crate) fn input(&self, timeout: Duration) -> io::Result<Input> {
        #[cfg(unix)]
        if self.polls_the_terminal {
            let timeout = self.waits_for(timeout, std::time::Instant::now());
            return poll_input(io::stdin().as_fd(), timeout);
        }
        crossterm_input(timeout)
    }

    /// How long a wait asked for at `now` to last `timeout` lasts: no longer
    /// than the decoder's open paste waits for the terminal to go quiet, since
    /// a wait that outlasted it would land the paste a tick late.
    #[cfg(unix)]
    fn waits_for(&self, timeout: Duration, now: std::time::Instant) -> Duration {
        self.decoder
            .settles_in(now)
            .map_or(timeout, |due| due.min(timeout))
    }

    /// Reads everything the terminal has for the shell into `events`.
    ///
    /// Called once a wait has found something to read, and reads until
    /// nothing is left — a paste is many keys in one read, and the rest of it
    /// would otherwise sit there until the next keystroke woke the wait.
    pub(crate) fn read(&mut self, events: &mut Vec<Event>) -> io::Result<()> {
        #[cfg(unix)]
        if self.polls_the_terminal {
            return self.read_the_terminal(events);
        }
        crossterm_read(events)
    }

    /// Reads `typed` as the first keys of the session: what the operator
    /// typed while the terminal was being asked about its keyboard.
    pub(crate) fn prime(&mut self, typed: &[u8], events: &mut Vec<Event>) {
        #[cfg(unix)]
        if self.polls_the_terminal && !typed.is_empty() {
            self.decoder.feed(typed, false, events);
        }
        #[cfg(not(unix))]
        let _ = (typed, events);
    }

    /// Hands over what the terminal has left the shell waiting on, where
    /// nothing has come to finish it: an Esc that began no sequence, and a
    /// paste the terminal has been quiet in for as long as it waits. Called
    /// when a wait found nothing to read.
    pub(crate) fn settle(&mut self, events: &mut Vec<Event>) {
        #[cfg(unix)]
        if self.polls_the_terminal {
            self.decoder.settle(events);
        }
        #[cfg(not(unix))]
        let _ = events;
    }

    /// The shell's own read of standard input.
    ///
    /// A read that ends the terminal — end-of-file, a hangup — reads as
    /// nothing here: the next wait sees the hangup and says so.
    #[cfg(unix)]
    fn read_the_terminal(&mut self, events: &mut Vec<Event>) -> io::Result<()> {
        let stdin = io::stdin();
        let mut buffer = [0u8; READ_SIZE];
        loop {
            let read = match rustix::io::read(stdin.as_fd(), &mut buffer) {
                Ok(read) => read,
                Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => return Ok(()),
                Err(errno) => return Err(errno.into()),
            };
            if read == 0 {
                self.decoder.settle(events);
                return Ok(());
            }
            self.decoder
                .feed(&buffer[..read], read == buffer.len(), events);
            if poll_input(stdin.as_fd(), Duration::ZERO)? != Input::Ready {
                // A read that filled the buffer said more was coming; nothing
                // did, so an Esc it ended on was the key.
                self.decoder.settle(events);
                return Ok(());
            }
        }
    }
}

/// crossterm's own read, which empties the queue it parses a read into.
///
/// The zero-timeout check is the one place a hangup can still catch the loop,
/// in the instant between the wait and this call; crossterm offers no way to
/// ask what it has already parsed without also reading the terminal.
fn crossterm_read(events: &mut Vec<Event>) -> io::Result<()> {
    loop {
        events.push(event::read()?);
        if !event::poll(Duration::ZERO)? {
            return Ok(());
        }
    }
}

/// crossterm's own wait: for a terminal `poll(2)` cannot see, and for the
/// platforms that have no `poll(2)` at all.
fn crossterm_input(timeout: Duration) -> io::Result<Input> {
    if event::poll(timeout)? {
        Ok(Input::Ready)
    } else {
        Ok(Input::Idle)
    }
}

/// Waits on `tty` for up to `timeout`.
#[cfg(unix)]
pub(crate) fn poll_input(tty: BorrowedFd<'_>, timeout: Duration) -> io::Result<Input> {
    let mut fds = [PollFd::from_borrowed_fd(tty, PollFlags::IN)];
    match rustix::event::poll(&mut fds, Some(&timespec(timeout))) {
        Ok(0) => Ok(Input::Idle),
        Ok(_) => {
            let [tty] = &fds;
            Ok(found(tty.revents()))
        }
        // A signal interrupted the wait: the tick ends here, so that the loop
        // reads the shutdown flag now rather than waiting the rest of it out.
        Err(rustix::io::Errno::INTR) => Ok(Input::Idle),
        Err(errno) => Err(errno.into()),
    }
}

/// What the kernel reported about the terminal.
#[cfg(unix)]
fn found(revents: PollFlags) -> Input {
    // POLLHUP comes with POLLIN, for the end-of-file a read would return, so
    // the hangup is looked for first. POLLERR and POLLNVAL are the descriptor
    // itself gone, which is the same answer for the loop: there is nothing
    // left to read from.
    if revents.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) {
        Input::HungUp
    } else if revents.contains(PollFlags::IN) {
        Input::Ready
    } else {
        Input::Idle
    }
}

/// Whether `poll(2)` can see the terminal on standard input.
///
/// macOS answers POLLNVAL for `/dev/tty` and `/dev/null` instead of polling
/// them, and POLLNVAL is otherwise how a descriptor that is gone reads: a
/// terminal `poll(2)` cannot see would look like one that had hung up, on the
/// first tick. Asking once, before anything depends on the answer, separates
/// the two — a terminal that has really gone away reports POLLHUP.
#[cfg(unix)]
fn poll_sees_stdin() -> bool {
    let stdin = io::stdin();
    let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
    match rustix::event::poll(&mut fds, Some(&timespec(Duration::ZERO))) {
        Ok(_) => {
            let [tty] = &fds;
            !tty.revents().contains(PollFlags::NVAL)
        }
        Err(_) => false,
    }
}

/// A duration as `poll(2)` takes it.
#[cfg(unix)]
fn timespec(timeout: Duration) -> Timespec {
    Timespec {
        tv_sec: timeout.as_secs() as _,
        tv_nsec: timeout.subsec_nanos() as _,
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    use std::ffi::OsStr;
    use std::fs::File;
    use std::os::fd::OwnedFd;
    use std::os::unix::ffi::OsStrExt;

    use rustix::pty::OpenptFlags;

    /// How long a test waits on a terminal that should already have an answer.
    const PATIENCE: Duration = Duration::from_millis(500);

    /// A pty, as both ends: the master a terminal emulator would hold, and the
    /// slave a shell would be given.
    fn pty() -> (OwnedFd, File) {
        let master = rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)
            .expect("a pty can be opened");
        rustix::pty::grantpt(&master).expect("the slave can be granted");
        rustix::pty::unlockpt(&master).expect("the slave can be unlocked");
        let name = rustix::pty::ptsname(&master, Vec::new()).expect("the slave has a name");
        let slave = File::options()
            .read(true)
            .write(true)
            .open(OsStr::from_bytes(name.as_bytes()))
            .expect("the slave can be opened");
        (master, slave)
    }

    #[test]
    fn a_terminal_with_nothing_typed_into_it_is_idle() {
        let (_master, slave) = pty();

        let input = poll_input(slave.as_fd(), Duration::ZERO).expect("polling a pty cannot fail");

        assert_eq!(input, Input::Idle);
    }

    #[test]
    fn a_terminal_with_a_line_waiting_is_ready() {
        let (master, slave) = pty();
        rustix::io::write(&master, b"send it\n").expect("the master accepts a line");

        let input = poll_input(slave.as_fd(), PATIENCE).expect("polling a pty cannot fail");

        assert_eq!(input, Input::Ready);
    }

    #[test]
    fn a_terminal_whose_other_end_has_gone_reads_as_a_hangup() {
        let (master, slave) = pty();
        drop(master);

        let input = poll_input(slave.as_fd(), PATIENCE).expect("polling a pty cannot fail");

        assert_eq!(
            input,
            Input::HungUp,
            "a terminal that has gone away read as something the loop would go on waiting for"
        );
    }

    /// A wait ends when the paste the decoder holds is due to be handed over,
    /// not a tick later, and is cut short by nothing else.
    #[test]
    fn a_wait_lasts_no_longer_than_an_open_paste_waits() {
        let mut wait = Wait {
            polls_the_terminal: true,
            decoder: Decoder::default(),
        };
        let tick = Duration::from_secs(1);
        let now = std::time::Instant::now();
        assert_eq!(wait.waits_for(tick, now), tick);

        let mut events = Vec::new();
        wait.prime(b"\x1b[200~text\x1b[201~", &mut events);
        assert_eq!(events, []);
        let now = std::time::Instant::now();
        let due = wait
            .decoder
            .settles_in(now)
            .expect("the paste is open until the terminal goes quiet");

        assert!(due < tick, "the paste is due in {due:?}");
        assert_eq!(wait.waits_for(tick, now), due);
        let short = Duration::from_nanos(1);
        assert_eq!(wait.waits_for(short, now), short);
    }

    #[test]
    fn a_hangup_is_a_hangup_even_with_the_end_of_file_to_read() {
        assert_eq!(found(PollFlags::HUP | PollFlags::IN), Input::HungUp);
    }

    #[test]
    fn a_descriptor_that_is_gone_is_a_hangup() {
        assert_eq!(found(PollFlags::ERR), Input::HungUp);
        assert_eq!(found(PollFlags::NVAL), Input::HungUp);
    }

    #[test]
    fn nothing_reported_is_idle() {
        assert_eq!(found(PollFlags::empty()), Input::Idle);
    }
}
