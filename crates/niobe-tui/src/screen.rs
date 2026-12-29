// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The shell's views: what the body between the menu row and the F-key bar
//! shows.
//!
//! The Session view is the transcript and the composer, and the shell opens
//! on it. The Editor view is the repository's files. The Logos view is the
//! code graph Logos keeps, a level at a time, and what it knows of the part
//! chosen. The Terminal view is the operator's own shell, which every key
//! but the F-keys goes to. Each keeps what it was showing while another is on
//! screen, and the session goes on running whichever is: a view is only what
//! the operator is looking at.
//!
//! Each view has an F-key of its own, in a fixed run from F2, so that the key
//! that opens a view never moves once the view is there; the bar draws the
//! one on screen as the strip of views. Ctrl+L goes back to the one before,
//! but from the Terminal view, whose shell it goes to.

/// A view of the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Screen {
    /// The transcript and the composer.
    #[default]
    Session,
    /// The repository's files: their tree, and the ones opened beside it.
    Editor,
    /// The code graph as Logos keeps it, a level at a time.
    Logos,
    /// The operator's own shell, on a terminal of its own.
    Terminal,
}

impl Screen {
    /// Every view, in the order of their F-keys.
    pub const ALL: [Self; 4] = [Self::Session, Self::Editor, Self::Logos, Self::Terminal];

    /// What the bar and the menus call it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Session => "Session",
            Self::Editor => "Editor",
            Self::Logos => "Logos",
            Self::Terminal => "Terminal",
        }
    }

    /// The view Ctrl+L goes to from this one when no other view has been on
    /// screen yet: from the Session the Editor, and from any other the
    /// Session the shell opened on.
    pub const fn other(self) -> Self {
        match self {
            Self::Session => Self::Editor,
            Self::Editor | Self::Logos | Self::Terminal => Self::Session,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_opens_on_the_session_and_each_view_has_another_to_go_back_to() {
        assert_eq!(Screen::default(), Screen::Session);
        for screen in Screen::ALL {
            assert_ne!(screen.other(), screen, "{}", screen.name());
        }
    }
}
