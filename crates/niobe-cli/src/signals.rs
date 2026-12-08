// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The signals that ask `niobe -p`, and `niobe doctor` while it probes a CLI,
//! to stop: SIGTERM, which a CI job's timeout sends before it kills, and
//! SIGINT, which Ctrl+C sends — and, for the doctor, SIGHUP, which a terminal
//! closed under it sends, unless the doctor was started ignoring it, as
//! `nohup` starts it, and SIGQUIT, which Ctrl+\ sends. The doctor ends the
//! probe's process group, which none of them reaches, and starts no more
//! probes.
//!
//! Left to their default, either ends the run where it stands: the turn's
//! last events never reach the store, no `--json` is printed and the session
//! reads as one cut off. Caught, the first one stops the turn and lets the run
//! finish as it would have, and the run then ends by that same signal, so the
//! shell or job runner that sent it sees what it expects — a `for` loop in
//! `sh` stops at a child Ctrl+C ended, and a runner reads 143 or 130. A second
//! signal of any kind caught does what it would have without any of this, so
//! a run whose teardown stalls can still be ended at once.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A signal that asked the run to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopping {
    /// SIGTERM.
    Terminated,
    /// SIGINT.
    Interrupted,
    /// SIGHUP.
    HungUp,
    /// SIGQUIT.
    Quit,
}

impl Stopping {
    /// The signal's name, as `kill -l` and a job runner's log write it.
    pub fn name(self) -> &'static str {
        match self {
            Stopping::Terminated => "SIGTERM",
            Stopping::Interrupted => "SIGINT",
            Stopping::HungUp => "SIGHUP",
            Stopping::Quit => "SIGQUIT",
        }
    }

    /// The signal's number.
    fn number(self) -> i32 {
        match self {
            Stopping::Terminated => signal_hook::consts::SIGTERM,
            Stopping::Interrupted => signal_hook::consts::SIGINT,
            Stopping::HungUp => signal_hook::consts::SIGHUP,
            Stopping::Quit => signal_hook::consts::SIGQUIT,
        }
    }

    /// What a shell reports a process this signal ended as: 128 and the
    /// signal's number.
    pub fn status(self) -> u8 {
        u8::try_from(self.number()).map_or(u8::MAX, |number| number.saturating_add(128))
    }
}

/// The flags the stopping signals caught set, once registered, in the order
/// [`Signals::received`] reads them.
#[derive(Debug)]
pub struct Signals {
    caught: Vec<(Stopping, Arc<AtomicBool>)>,
}

impl Signals {
    /// Catches SIGTERM and SIGINT, the signals that stop a run.
    pub fn watch() -> std::io::Result<Self> {
        Self::watch_for(&[Stopping::Terminated, Stopping::Interrupted])
    }

    /// Catches SIGHUP and SIGQUIT as well, which end a process by default
    /// and which a terminal sends its foreground group alone — as it closes,
    /// and for Ctrl+\ — so that what runs in a group of its own is ended by
    /// whoever caught them. SIGHUP is left alone where this process was
    /// started ignoring it, as `nohup` starts a command to outlive its
    /// terminal: caught, it would no longer be ignored.
    pub fn watch_with_the_terminal() -> std::io::Result<Self> {
        let mut signals = vec![Stopping::Terminated];
        if !ignored_since_start(Stopping::HungUp) {
            signals.push(Stopping::HungUp);
        }
        signals.extend([Stopping::Interrupted, Stopping::Quit]);
        Self::watch_for(&signals)
    }

    /// Registers the handlers for `signals`. The default action is
    /// registered first and runs only once a flag is set, so the first
    /// signal sets its flag and a later one ends the process as it would
    /// have.
    fn watch_for(signals: &[Stopping]) -> std::io::Result<Self> {
        let caught: Vec<(Stopping, Arc<AtomicBool>)> = signals
            .iter()
            .map(|&signal| (signal, Arc::new(AtomicBool::new(false))))
            .collect();
        for (signal, flag) in &caught {
            for (_, either) in &caught {
                signal_hook::flag::register_conditional_default(
                    signal.number(),
                    Arc::clone(either),
                )?;
            }
            signal_hook::flag::register(signal.number(), Arc::clone(flag))?;
        }
        Ok(Self { caught })
    }

    /// The signal that asked the run to stop, if one has; of several, the
    /// first caught in the order they were watched for, SIGTERM first, since
    /// it is the one a runner sends before it kills.
    pub fn received(&self) -> Option<Stopping> {
        self.caught
            .iter()
            .find(|(_, flag)| flag.load(Ordering::SeqCst))
            .map(|(signal, _)| *signal)
    }
}

/// Whether `signal` is ignored by this process, as it is from the start where
/// `nohup` started it. Asked of a `sh` started from it, which inherits what is
/// ignored and keeps it ignored, sending the signal to itself: no safe call
/// reads a disposition without setting one. One that cannot be asked is
/// taken as not ignored, and caught.
fn ignored_since_start(signal: Stopping) -> bool {
    let name = signal.name().trim_start_matches("SIG");
    std::process::Command::new("/bin/sh")
        .args(["-c", "kill -s \"$1\" $$", "sh", name])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Ends the process by `signal`, as it would have ended had nothing caught
/// it. Returns only where that could not be done, and the caller then exits
/// with [`Stopping::status`], which is what a shell reads either way.
pub fn end_by(signal: Stopping) {
    let _ = signal_hook::low_level::emulate_default_handler(signal.number());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signalled_run_reports_the_status_a_shell_reads_for_it() {
        assert_eq!(Stopping::Terminated.status(), 143);
        assert_eq!(Stopping::Interrupted.status(), 130);
        assert_eq!(Stopping::HungUp.status(), 129);
        assert_eq!(Stopping::Quit.status(), 131);
    }
}
