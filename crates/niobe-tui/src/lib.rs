// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The terminal UI.
//!
//! Depends on [`niobe_core`] and nothing else from the workspace: no bridge
//! type may reach this crate, which is what keeps a second backend cheap.
//! `cargo xtask layering` fails the build if that stops being true.
//!
//! The shell is three regions — a menu bar, the panes and an F-key bar —
//! drawn from [`app::App`], which is a fold over
//! [`niobe_core::event::Event`] and nothing else. Two properties are worth
//! stating because the rest of the crate is arranged around them:
//!
//! * **Nothing on screen is invented.** Where the fold has no number the pane
//!   draws an em dash, and says what is not wired up where that is not obvious.
//! * **The terminal is always handed back.** A guard, a panic hook and a signal
//!   handler cover the three ways out; see [`terminal`]. A fourth — a terminal
//!   that goes away — ends the session rather than failing it: there is nothing
//!   left to hand the terminal back to, and losing a terminal is not a session
//!   that went wrong. The event loop can find that out three ways, and they all
//!   end the session the same: a hangup on the descriptor it waits on, SIGHUP
//!   from the kernel, and the draw at the top of a tick failing on a terminal
//!   that went in the moment before it.

pub mod alert;
pub mod app;
mod arguments;
mod aside;
mod base;
pub mod bridge;
mod browse;
mod bubble;
mod calls;
mod change;
pub mod clock;
mod commit;
mod compaction;
pub mod console;
mod counts;
pub mod desktop;
pub mod detail;
mod doing;
mod editor;
pub mod files;
mod find;
mod goal;
pub mod history;
mod hunks;
pub mod images;
mod input;
pub mod journal;
// The shell reads the terminal itself only where `poll(2)` can see it, which
// is on Unix; elsewhere crossterm reads it and the decoder goes unused. It is
// still built there, so that its tests and the shell's that type through it
// run on every platform.
mod console_view;
#[cfg_attr(not(unix), allow(dead_code))]
mod keys;
pub mod logos;
mod logos_facets;
mod logos_paint;
mod logos_structure;
mod logos_view;
mod logos_withdraw;
mod markdown;
pub mod mcp;
pub mod memory;
mod mention;
pub mod menu;
mod meter;
pub mod overview;
mod pace;
mod picture;
pub mod preferences;
pub mod prices;
pub mod proposed;
mod quiet;
pub mod resources;
pub mod rules;
pub mod run;
mod scene;
pub mod screen;
mod select;
mod separate;
mod shelf;
pub mod shell;
mod slash;
pub mod snapshots;
mod summary;
pub mod syntax;
mod tags;
pub mod terminal;
mod text;
pub mod theme;
mod tree;
pub mod trust;
pub mod ui;
mod uncounted;
pub mod updates;
pub mod usage;
pub mod watch;
mod written;

pub use alert::{Alert, Alerts, Notification};
pub use app::{
    Answer, App, Arrival, Ask, Call, ConfigFile, Entry, EntryKind, Picker, Places, Purpose, Repo,
    RunningShell, Section, SelectedProfile, Sheet, WorkingFile,
};
pub use bridge::{Bridge, BridgeError, Detached, Sent};
pub use console::{Console, NoConsole};
pub use desktop::{Desktop, Handoff, NoDesktop};
pub use files::{
    Changed, Content, Files, Headed, Match, Opened, Outcome, Pictured, Replace, Replaced, Save,
    Saved, Search, Searched, Unfiled, Unsaved, Version,
};
pub use history::{History, NoHistory, Past, PastPrompt, PastSession, Target};
pub use images::{Fetched, Images, NoImages, Source};
pub use journal::{Journal, JournalError, Unrecorded};
pub use logos::{Logos, NoLogos};
pub use memory::{Memory, MemoryFile, NoMemory};
pub use overview::{NoOverview, Overview};
pub use picture::Drawing;
pub use prices::Prices;
pub use resources::{Resources, Unmeasured};
pub use rules::{Forgotten, Rules, RulesError};
pub use run::{Around, Ended, ask_trust, run};
pub use shell::{NoShell, OPERATOR_SHELL, Printing, Ran, Shell, ShellError};
pub use terminal::{Shutdown, Stop, TerminalGuard, install_panic_hook};
pub use text::{controls_shown, width};
pub use theme::{Theme, classic, cyber, neo, nexus, stellar};
pub use ui::{Billed, MIN_SIZE, OLDER_RECORDING, WIDE_COLUMNS, cost_of, draw, session_cost};
pub use updates::{NoUpdates, Updates};
pub use watch::{Unwatched, Watch};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_size_is_the_classic_terminal() {
        assert_eq!(MIN_SIZE, (80, 24));
    }

    #[test]
    fn the_right_stack_needs_a_hundred_columns() {
        assert!(WIDE_COLUMNS > MIN_SIZE.0);
    }
}
