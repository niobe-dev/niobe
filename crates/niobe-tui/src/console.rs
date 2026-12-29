// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The operator's own shell on a terminal of its own, which the Terminal
//! view draws and types into.
//!
//! The shell touches no process and no pseudo-terminal: the binary starts
//! the shell, reads what it prints into a screen as a terminal would, and
//! hands that screen over as plain cells. So the loop asks for it the way
//! it asks [`crate::shell::Shell`] how the `!` commands went — once a tick,
//! never waited on — and hands the keys typed in the view on as the bytes a
//! terminal sends for them.

/// A size of the terminal the shell runs on, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    /// How many columns.
    pub columns: u16,
    /// How many rows.
    pub rows: u16,
}

/// Something that runs the operator's shell on a terminal of its own.
pub trait Console: std::fmt::Debug {
    /// Starts the shell on a terminal of `size`, in the repository's
    /// directory, where none is running and none has failed to start.
    /// Returns at once; the screen arrives through [`Console::screen`].
    fn start(&mut self, size: Size);

    /// Hands `bytes` to the shell as typed. Never blocks; nothing where no
    /// shell is running.
    fn write(&mut self, bytes: &[u8]);

    /// Makes the shell's terminal `size`, as a window resized does.
    fn resize(&mut self, size: Size);

    /// The screen as it stands, where it changed since this was last asked.
    /// Never blocks.
    fn screen(&mut self) -> Option<Screen>;
}

/// The shell's terminal as it stands: its cells, where its cursor is, and
/// whether the shell still runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Screen {
    /// Each row, the top first, each as wide as the terminal.
    pub rows: Vec<Vec<Cell>>,
    /// Where the cursor is, as a row and a column, where the program shows it.
    pub cursor: Option<(u16, u16)>,
    /// Whether the program asked for the cursor keys' application form,
    /// which they are sent in while it does.
    pub application_cursor: bool,
    /// Whether the program asked for pastes to arrive bracketed.
    pub bracketed_paste: bool,
    /// The title the program set, cut to one line of what draws.
    pub title: String,
    /// Whether the shell still runs.
    pub state: State,
}

/// Whether the shell runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum State {
    /// It is being started.
    #[default]
    Starting,
    /// It runs.
    Running,
    /// It ended, with the status it exited with where it exited rather than
    /// being ended by a signal.
    Ended(Option<i32>),
    /// It could not be started, and why.
    Failed(String),
}

/// One cell of the shell's terminal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cell {
    /// What it shows: a character and any that join it, empty for a blank
    /// cell and for the second cell of a wide character.
    pub text: String,
    /// The colour it is drawn in.
    pub fg: Colour,
    /// The colour behind it.
    pub bg: Colour,
    /// Whether it is bold.
    pub bold: bool,
    /// Whether it is slanted.
    pub italic: bool,
    /// Whether it is underlined.
    pub underline: bool,
    /// Whether its colours are swapped.
    pub inverse: bool,
}

/// A colour the program asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Colour {
    /// The terminal's own, which the view draws in the theme's.
    #[default]
    Default,
    /// One of the 256 a terminal numbers.
    Indexed(u8),
    /// A 24-bit colour.
    Rgb(u8, u8, u8),
}

/// No shell to run: a recorded log being looked at. A start fails at once,
/// saying so.
#[derive(Debug, Clone, Default)]
pub struct NoConsole {
    said: bool,
    asked: bool,
}

impl Console for NoConsole {
    fn start(&mut self, _size: Size) {
        self.asked = true;
    }

    fn write(&mut self, _bytes: &[u8]) {}

    fn resize(&mut self, _size: Size) {}

    fn screen(&mut self) -> Option<Screen> {
        if !self.asked || self.said {
            return None;
        }
        self.said = true;
        Some(Screen {
            state: State::Failed("no shell runs beside a recorded session".to_owned()),
            ..Screen::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_no_shell_to_run_a_start_says_why_once() {
        let mut console = NoConsole::default();
        assert_eq!(console.screen(), None, "nothing asked yet");

        console.start(Size {
            columns: 80,
            rows: 24,
        });

        assert!(matches!(
            console.screen().map(|screen| screen.state),
            Some(State::Failed(_))
        ));
        assert_eq!(console.screen(), None);
    }
}
