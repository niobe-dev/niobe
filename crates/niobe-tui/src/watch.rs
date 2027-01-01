// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What the repository looks like now.
//!
//! The shell touches no filesystem and cannot run `git`, so it says what it
//! needs — somewhere to ask what the repository has become — and the binary
//! hands it something that does it, the same way [`crate::journal`] is handed a
//! session store.
//!
//! Reading a repository is not free: counting the working tree's changed lines
//! costs tens of milliseconds on a small tree and grows with it, which is
//! several frames' worth of a 60 Hz budget. So [`Watch::look`] never reads
//! anything itself. It is asked once a tick and answers with a read that has
//! already finished elsewhere, or with nothing — and nothing leaves the last
//! read that worked on screen, which is also what a read that failed or is
//! still running looks like from here.

use crate::app::{Repo, ShownChange, ShownCommit, WorkingFile};

/// Where the shell gets the state of the repository it is running in.
pub trait Watch {
    /// A read that has finished since the last call, or `None` when there is
    /// none: nothing has changed, nothing has come back yet, or the last
    /// attempt failed. Never blocks — the loop has a terminal to draw on every
    /// tick and can never be inside a subprocess waiting for it.
    fn look(&mut self) -> Option<Repo>;

    /// Tells the watch a file may just have changed, or been made — the
    /// backend reported an edit, a command of its or of the operator's ended,
    /// or the Editor came on screen — so that the panes catch up sooner than
    /// the next scheduled read would.
    /// Advisory: a watch that reads on its own cadence may ignore it.
    fn changed(&mut self) {}

    /// Asks for the commit named `id` read whole — who made it and when, its
    /// whole message and the files it changed with the lines each gained and
    /// lost — for the dialog the operator opened it in. Returns at once; the
    /// commit arrives through [`Watch::shown`]. A watch that reads no
    /// repository answers nothing, and has listed no commit to be opened.
    fn show(&mut self, id: &str) {
        let _ = id;
    }

    /// A commit asked for with [`Watch::show`] that has been read since the
    /// last call. Never blocks.
    fn shown(&mut self) -> Option<ShownCommit> {
        None
    }

    /// Asks for what changed in `file`, a file the last read listed in the
    /// working tree, against the commit checked out — or, where the
    /// repository does not track it, every line it holds — for the dialog the
    /// operator opened it in. Returns at once; the change arrives through
    /// [`Watch::compared`]. A watch that reads no repository answers nothing,
    /// and has listed no file to be opened.
    fn compare(&mut self, file: &WorkingFile) {
        let _ = file;
    }

    /// A change asked for with [`Watch::compare`] that has been read since
    /// the last call. Never blocks.
    fn compared(&mut self) -> Option<ShownChange> {
        None
    }
}

/// A watch that never reports anything: a recorded log being looked at rather
/// than continued, and a session running nowhere in particular.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unwatched;

impl Watch for Unwatched {
    fn look(&mut self) -> Option<Repo> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_that_is_watching_nothing_is_never_handed_a_read() {
        assert_eq!(Unwatched.look(), None);
    }
}
