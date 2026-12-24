// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Logos, driven by the binary and heard in the shell.
//!
//! Logos keeps what is known about a repository's code — the decisions made
//! on each part of it among it — and runs as a process of its own, which the
//! shell never names. What it is told comes from the events the session
//! keeps, which the binary sees as they are kept, so the shell asks nothing
//! of it here: it only hears what the operator should know — that Logos is
//! not installed, that it stopped, that it refused what it was told — and
//! says it in the transcript as a notice, kept with the session.

/// What the binary says of Logos to the operator.
pub trait Logos: std::fmt::Debug {
    /// One thing Logos has to tell the operator since the last call, once, as
    /// the words of a notice; `None` once there is nothing. Never blocks.
    fn said(&mut self) -> Option<String>;
}

/// No Logos: a recorded log being looked at, or a run with nobody to tell.
/// It says nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoLogos;

impl Logos for NoLogos {
    fn said(&mut self) -> Option<String> {
        None
    }
}
