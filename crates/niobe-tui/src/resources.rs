// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What the agent's work has taken from the machine: the CPU, the memory and
//! the disk, as the Usage pane shows them.
//!
//! Reading it means listing processes and walking the repository, which the
//! shell cannot do and which takes longer than a frame, so the shell says
//! what it needs and the binary hands it something that reads elsewhere, as
//! [`crate::watch`] is handed something that reads the repository.

use niobe_core::resources::Reading;

/// Where the shell gets what the agent's work has taken from the machine.
pub trait Resources {
    /// A reading taken since the last call, or `None` where there is none
    /// new: nothing has changed, nothing has come back yet, or nothing reads.
    /// Never blocks — the loop has a terminal to draw on every tick.
    fn read(&mut self) -> Option<Reading>;
}

/// Resources nobody reads: a recorded log being looked at, a session with no
/// backend, and a question asked before one starts.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unmeasured;

impl Resources for Unmeasured {
    fn read(&mut self) -> Option<Reading> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resources_nobody_reads_never_hand_over_a_reading() {
        assert_eq!(Unmeasured.read(), None);
    }
}
