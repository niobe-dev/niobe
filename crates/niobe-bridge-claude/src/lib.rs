// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Bridge to the official `claude` CLI.
//!
//! Niobe drives the vendor binary as a subprocess and translates its output
//! into the shared event model. It never reads the CLI's credential files and
//! never sets its user agent: the official binary is the only thing that
//! touches subscription credentials, and everything this bridge knows it
//! learned from documented flags and the messages the CLI prints.
//!
//! Three parts, and they are separable on purpose:
//!
//! * [`Translator`] turns one line of stream-json into [`Event`]s. It owns no
//!   process and does no I/O, so a recorded log exercises exactly the code a
//!   live session runs. The one file it needs — the whole of a shell result
//!   the CLI saved for being too large — is read by a function the session
//!   and the transcript reader hand it.
//! * [`Session`] spawns the CLI, keeps its standard input open for the life of
//!   the session, and reads its output through a [`Translator`] on a thread.
//! * [`transcript`] reads the session files the CLI keeps for itself, so that
//!   a session started in plain Claude Code can be shown and continued here.
//!   It writes nothing back.
//!
//! [`memory`] finds the files the CLI gives the agent as its memory, by the
//! CLI's own lookup rules, since the CLI does not say which it loaded.
//!
//! [`conformance`] names the CLI releases those shapes were recorded from. It
//! is what a session says when it is driving a release nobody recorded, and
//! what the tests over `tests/fixtures/` are checked against.
//!
//! The CLI's own types stay in this crate — they are not public anywhere — so
//! nothing vendor-shaped can reach the TUI or the ledger.
//!
//! ```no_run
//! use niobe_bridge_claude::{Options, Session};
//!
//! let mut session = Session::spawn(&Options::new(".", "max"))?;
//! session.send("what changed in the last commit?", &[])?;
//! for event in session.drain() {
//!     println!("{event:?}");
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! [`Event`]: niobe_core::event::Event

mod agents;
mod backward;
mod base64;
mod driver;
mod goal;
mod group;
mod sources;
mod spilled;
mod stamp;
mod tail;
mod tap;
mod translate;
mod wire;
mod woken;

pub mod conformance;
pub mod memory;
pub mod transcript;

pub use driver::{
    BINARY, CLOSING, Effort, NO_SCHEDULER, Options, Session, SpawnError, UnlessConnected,
    found_on_path, hand_path,
};
pub use sources::SettingSources;
pub use translate::{Asked, Spent, Translator, ended_on_budget};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drives_the_official_binary() {
        let options = Options::new("/repo", "max");
        assert_eq!(options.binary, std::path::PathBuf::from(BINARY));
        assert_eq!(BINARY, "claude");
    }
}
