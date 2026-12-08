// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Where a standing answer to a permission prompt is kept.
//!
//! The shell decides and matches; it cannot write a config file, because it
//! touches no filesystem. So it says what it needs — somewhere to put a rule
//! the operator has just made — and the binary hands it something that does
//! it, the same way [`crate::journal`] is handed a session store.
//!
//! A rule that is not kept is not a failure of the session: the answer still
//! stands for as long as the shell is open, and the transcript says that it
//! will not outlive it.
//!
//! Keeping one is never waited on. A config is written under a lock any
//! process in the repository can hold, and flushed to the disk, and the loop
//! that hands a rule over is the one that draws: so a rule is handed over, and
//! how it was kept is asked for on a later tick, as [`crate::files`] answers.

use niobe_core::permission::Rule;

/// Why a rule could not be kept. Shown to the operator as it reads.
pub type RulesError = Box<dyn std::error::Error + Send + Sync>;

/// How one rule handed over was kept: how far it reaches, or why it was not.
pub type Kept = Result<Reach, RulesError>;

/// How far a rule that was kept reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// It answers the same prompt in the next session too.
    NextSession,
    /// It is kept where the next session reads it, but that session will not
    /// use it until the operator has trusted the file it is kept in.
    UntilTrusted,
    /// It is kept in a file the operator trusted, but the record of that
    /// trust could not be brought up to date with the new text, for the
    /// reason given: the next session asks about the file again, and uses
    /// the rule once the operator trusts it.
    TrustNotRecorded(String),
}

/// Keeps the standing answers the operator gives, so that the same prompt does
/// not come back in the next session.
pub trait Rules {
    /// Hands one rule over to be kept. Called once, when the operator makes
    /// it, and returns at once: how it was kept is said by [`Rules::kept`].
    fn remember(&mut self, rule: &Rule);

    /// How each rule handed over since the loop last asked was kept, oldest
    /// first. One still being written is answered for on a later call.
    fn kept(&mut self) -> Vec<(Rule, Kept)>;
}

/// Rules that are kept nowhere: a recorded log being looked at rather than
/// continued, and a session with no config file to write to.
#[derive(Debug, Clone, Copy, Default)]
pub struct Forgotten;

impl Rules for Forgotten {
    fn remember(&mut self, _rule: &Rule) {}

    /// Says nothing about any rule: a session with nowhere to keep one has
    /// no next session to tell the operator about.
    fn kept(&mut self) -> Vec<(Rule, Kept)> {
        Vec::new()
    }
}
