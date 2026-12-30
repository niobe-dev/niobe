// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Shared vocabulary for every part of Niobe.
//!
//! The event model and session state live here so that a bridge, the ledger
//! and the TUI can agree on them without depending on one another. [`Event`]
//! is the one type every backend produces into and [`SessionState`] is the
//! fold every consumer derives from.

pub mod attention;
pub mod base64;
pub mod decision;
pub mod diff;
pub mod event;
pub mod goal;
pub mod image;
pub mod keys;
pub mod literal;
pub mod model;
pub mod path;
pub mod permission;
pub mod progress;
pub mod proposal;
pub mod question;
pub mod resources;
pub mod session;
pub mod test_run;
pub mod thumbnail;
pub mod trim;
pub mod work;

pub use attention::Attention;
pub use event::{
    AgentId, AgentOutcome, Backend, Billing, ChangeScope, CompactTrigger, Event, Mode,
    OPERATOR_SHELL, PermissionDecision, SessionMeta, TokenCounts, ToolCallId, ToolOutcome, Touch,
    TouchKind, Usage,
};
pub use goal::{Goal, GoalReport, Standing};
pub use image::{Image, ImageError, MediaType};
pub use keys::{Bindable, Chord, Keymap, KeymapError};
pub use permission::{Allowlist, Rule, RuleError};
pub use proposal::{
    Action, Answered, Choice, Proposal, Question, asks_again, asks_it_again, clarified, clarifying,
    talks_over, wants_to_talk,
};
pub use session::{
    FileChanges, InFlightTools, OpenTouch, OperatorSave, Owed, SessionState, TestRunRecord,
    ToolTotals, Totals, TurnRecord, WorkTotals,
};
pub use test_run::{FailedTests, TestCounts};

/// The name the binary is installed as, and the directory name used under
/// `~/.config` and in a repo.
pub const APP_NAME: &str = "niobe";

/// Version of the workspace, as compiled.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
