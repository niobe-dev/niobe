// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What the binary has to tell the operator of niobe updating itself: a
//! newer release installed for the next start, or one that could not be.
//! Asked once a tick and never waited on; each said as a notice kept with
//! the session.

/// What the binary says of niobe updating itself.
pub trait Updates: std::fmt::Debug {
    /// One thing to tell the operator of an update since the last call,
    /// once, as the words of a notice; `None` once there is nothing. Never
    /// blocks.
    fn said(&mut self) -> Option<String>;
}

/// Nothing updating: a recorded log being looked at, or a run where updates
/// are off.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoUpdates;

impl Updates for NoUpdates {
    fn said(&mut self) -> Option<String> {
        None
    }
}
