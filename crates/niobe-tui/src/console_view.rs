// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The Terminal view: the operator's own shell, on a terminal of its own,
//! drawn cell for cell as the binary read it and typed into with every key
//! but the F-keys.
//!
//! The view starts the shell the first time it is drawn, at the size it is
//! drawn at, and tells it each new size after. What the shell prints is read
//! into a screen by the binary, so nothing it prints reaches the terminal
//! Niobe draws on: each cell is drawn here, through the text layer, a control
//! or a character that draws nothing shown as what says it was there.
//!
//! What is typed here is the operator's own and goes to the shell alone: the
//! agent is not told of it, as it is of a `!` command.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::console::{Cell, Colour, Screen, Size, State};
use crate::text;
use crate::theme::Theme;

/// The keys the Terminal view answers to itself, for the shortcuts sheet.
pub(crate) const SHORTCUTS: &[(&str, &str)] = &[
    ("F1–F12", "Niobe's own, as in every view"),
    (
        "any other key",
        "goes to the shell, Ctrl+C, Ctrl+L and Esc included",
    ),
    ("Enter", "starts the shell again once it has ended"),
];

/// What is said where the shell ended, under the screen it left.
const ENDED_HINT: &str = "Enter starts it again";

/// The operator's shell as the view knows it.
#[derive(Debug, Default)]
pub(crate) struct ConsoleView {
    /// The screen as the binary last read it, none until the first.
    screen: Option<Screen>,
    /// Whether a start was asked since the shell last ended.
    started: bool,
    /// The size the console was last told.
    size: Option<Size>,
    /// A start the loop has yet to hand on.
    start: Option<Size>,
    /// A new size the loop has yet to hand on.
    resize: Option<Size>,
    /// What was typed since the loop last asked.
    typed: Vec<u8>,
}

impl ConsoleView {
    /// The view was drawn with `size` cells for the shell: the first time
    /// since it ended it starts it, and otherwise a size that moved is told.
    pub(crate) fn drawn_at(&mut self, size: Size) {
        if !self.started {
            self.started = true;
            self.size = Some(size);
            self.start = Some(size);
            self.resize = None;
            return;
        }
        if self.size != Some(size) {
            self.size = Some(size);
            self.resize = Some(size);
        }
    }

    /// The start the loop hands the console, once.
    pub(crate) fn take_start(&mut self) -> Option<Size> {
        self.start.take()
    }

    /// The size the loop tells the console, once.
    pub(crate) fn take_resize(&mut self) -> Option<Size> {
        self.resize.take()
    }

    /// What the loop hands the shell as typed.
    pub(crate) fn take_typed(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.typed)
    }

    /// The screen the console read.
    pub(crate) fn heard(&mut self, screen: Screen) {
        self.screen = Some(screen);
    }

    pub(crate) fn running(&self) -> bool {
        matches!(
            self.screen.as_ref().map(|screen| &screen.state),
            Some(State::Running)
        )
    }

    fn over(&self) -> bool {
        matches!(
            self.screen.as_ref().map(|screen| &screen.state),
            Some(State::Ended(_) | State::Failed(_))
        )
    }

    /// One key the view has the keyboard for; the F-keys never reach it.
    /// Where the shell ended, Enter starts it again at the next draw and
    /// every other key is passed over. One typed while the shell starts is
    /// held for it, as a terminal holds what is typed until a program reads.
    pub(crate) fn on_key(&mut self, key: KeyEvent) {
        if self.over() {
            if key.code == KeyCode::Enter {
                self.started = false;
                self.screen = None;
            }
            return;
        }
        let application = self
            .screen
            .as_ref()
            .is_some_and(|screen| screen.application_cursor);
        self.typed.extend(bytes_of(key, application));
    }

    /// Text pasted while the view has the keyboard, sent as a terminal sends
    /// a paste: each line break a carriage return, bracketed where the
    /// program asked for that — and with no control in it but those and a
    /// tab, so a paste cannot end its own bracket and type what follows as
    /// keys.
    pub(crate) fn on_paste(&mut self, pasted: &str) {
        if self.over() {
            return;
        }
        let bracketed = self
            .screen
            .as_ref()
            .is_some_and(|screen| screen.bracketed_paste);
        let text: String = pasted
            .replace("\r\n", "\r")
            .chars()
            .filter_map(|c| match c {
                '\n' | '\r' => Some('\r'),
                '\t' => Some('\t'),
                c if text::is_control(c) => None,
                c => Some(c),
            })
            .collect();
        if bracketed {
            self.typed.extend_from_slice(b"\x1b[200~");
        }
        self.typed.extend_from_slice(text.as_bytes());
        if bracketed {
            self.typed.extend_from_slice(b"\x1b[201~");
        }
    }
}

/// The bytes a terminal sends for `key`, the cursor keys in their
/// application form where the program asked for it; nothing for a key no
/// terminal sends anything for.
pub(crate) fn bytes_of(key: KeyEvent, application: bool) -> Vec<u8> {
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let mut bytes = match key.code {
        KeyCode::Char(c) if control => control_byte(c).map(|b| vec![b]).unwrap_or_default(),
        KeyCode::Char(c) => c.to_string().into_bytes(),
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Tab if shift => b"\x1b[Z".to_vec(),
        KeyCode::Tab => vec![b'\t'],
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => cursor(b'A', key.modifiers, application),
        KeyCode::Down => cursor(b'B', key.modifiers, application),
        KeyCode::Right => cursor(b'C', key.modifiers, application),
        KeyCode::Left => cursor(b'D', key.modifiers, application),
        KeyCode::Home => cursor(b'H', key.modifiers, application),
        KeyCode::End => cursor(b'F', key.modifiers, application),
        KeyCode::PageUp => b"\x1b[5~".to_vec(),
        KeyCode::PageDown => b"\x1b[6~".to_vec(),
        KeyCode::Delete => b"\x1b[3~".to_vec(),
        KeyCode::Insert => b"\x1b[2~".to_vec(),
        _ => Vec::new(),
    };
    if alt && !bytes.is_empty() && !is_modified_cursor(key) {
        bytes.insert(0, 0x1b);
    }
    bytes
}

/// What Ctrl and `c` sends: the letter's control, and the few others a
/// terminal gives one.
fn control_byte(c: char) -> Option<u8> {
    match c {
        'a'..='z' | 'A'..='Z' => u8::try_from(c.to_ascii_lowercase()).ok().map(|b| b & 0x1f),
        ' ' | '@' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '/' | '7' => Some(0x1f),
        '8' | '?' => Some(0x7f),
        _ => None,
    }
}

fn is_modified_cursor(key: KeyEvent) -> bool {
    matches!(
        key.code,
        KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End
    ) && modifier_code(key.modifiers).is_some()
}

/// xterm's number for a key's modifiers: 2 for Shift, 3 for Alt, 5 for Ctrl
/// and their sums, none where there are none.
fn modifier_code(modifiers: KeyModifiers) -> Option<u8> {
    let mut code = 0;
    if modifiers.contains(KeyModifiers::SHIFT) {
        code += 1;
    }
    if modifiers.contains(KeyModifiers::ALT) {
        code += 2;
    }
    if modifiers.contains(KeyModifiers::CONTROL) {
        code += 4;
    }
    (code > 0).then_some(code + 1)
}

fn cursor(letter: u8, modifiers: KeyModifiers, application: bool) -> Vec<u8> {
    match modifier_code(modifiers) {
        Some(code) => format!("\x1b[1;{code}{}", char::from(letter)).into_bytes(),
        None if application => vec![0x1b, b'O', letter],
        None => vec![0x1b, b'[', letter],
    }
}

/// The cells the shell's screen takes in `area`: all of it but the title
/// row.
pub(crate) fn screen_size(area: Rect) -> Size {
    Size {
        columns: area.width.max(1),
        rows: area.height.saturating_sub(1).max(1),
    }
}

/// Draws the view in `area`: a title row naming the shell's program, and its
/// screen under it, or what stands in for one.
pub(crate) fn draw(frame: &mut Frame, area: Rect, view: &ConsoleView, theme: &Theme) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let title_row = Rect { height: 1, ..area };
    let body = Rect {
        y: area.y.saturating_add(1),
        height: area.height.saturating_sub(1),
        ..area
    };
    frame.render_widget(
        Paragraph::new(title_line(view, area.width, theme))
            .style(Style::default().bg(theme.menu_bg)),
        title_row,
    );
    frame.render_widget(
        Paragraph::new("").style(Style::default().bg(theme.pane_bg)),
        body,
    );
    let Some(screen) = &view.screen else {
        say(frame, body, "starting your shell…", theme.dim, theme);
        return;
    };
    draw_cells(frame, body, screen, theme);
    match &screen.state {
        State::Starting | State::Running => {
            if let Some((row, column)) = screen.cursor
                && row < body.height
                && column < body.width
            {
                frame.set_cursor_position((body.x + column, body.y + row));
            }
        }
        State::Ended(code) => {
            let how = match code {
                Some(code) => format!("the shell exited with {code} · {ENDED_HINT}"),
                None => format!("the shell was ended by a signal · {ENDED_HINT}"),
            };
            say_at_foot(frame, body, &how, theme.dim, theme);
        }
        State::Failed(why) => {
            let why = format!("the shell could not start: {why} · {ENDED_HINT}");
            say(frame, body, &why, theme.warn, theme);
        }
    }
}

fn title_line(view: &ConsoleView, width: u16, theme: &Theme) -> Line<'static> {
    let program = view
        .screen
        .as_ref()
        .map(|screen| screen.title.as_str())
        .filter(|title| !title.is_empty())
        .unwrap_or("your shell");
    let label = format!(
        " Terminal · {} ",
        text::controls_shown(&text::truncate(program, usize::from(width)))
    );
    let note = " not handed to the agent ";
    let mut spans = vec![Span::styled(
        text::truncate(&label, usize::from(width)),
        Style::default()
            .fg(theme.title)
            .add_modifier(Modifier::BOLD),
    )];
    if text::width(&label) + text::width(note) <= usize::from(width) {
        spans.push(Span::styled(note, Style::default().fg(theme.dim)));
    }
    Line::from(spans)
}

fn say(frame: &mut Frame, body: Rect, words: &str, colour: Color, theme: &Theme) {
    if body.height == 0 {
        return;
    }
    let row = Rect { height: 1, ..body };
    frame.render_widget(
        Paragraph::new(text::truncate(
            &text::controls_shown(words),
            usize::from(body.width),
        ))
        .style(Style::default().fg(colour).bg(theme.pane_bg)),
        row,
    );
}

fn say_at_foot(frame: &mut Frame, body: Rect, words: &str, colour: Color, theme: &Theme) {
    if body.height == 0 {
        return;
    }
    let row = Rect {
        y: body.y + body.height - 1,
        height: 1,
        ..body
    };
    frame.render_widget(
        Paragraph::new(text::truncate(
            &text::controls_shown(words),
            usize::from(body.width),
        ))
        .style(Style::default().fg(colour).bg(theme.menu_bg)),
        row,
    );
}

/// Each cell of `screen` that falls in `body`, written into the frame's
/// buffer where it stands, so a wide character takes the two cells it took
/// on the shell's terminal and nothing moves.
fn draw_cells(frame: &mut Frame, body: Rect, screen: &Screen, theme: &Theme) {
    let true_colour = matches!(theme.fg, Color::Rgb(..));
    let buffer = frame.buffer_mut();
    for (y, row) in (body.y..body.y.saturating_add(body.height)).zip(&screen.rows) {
        let mut x = body.x;
        let end = body.x.saturating_add(body.width);
        for cell in row {
            if x >= end {
                break;
            }
            let room = usize::from(end - x);
            let shown = shown_of(cell);
            let style = style_of(cell, theme, true_colour);
            if !cell.text.is_empty() || x == body.x || !follows_wide(row, x - body.x) {
                buffer.set_stringn(x, y, &shown, room, style);
            }
            x = x.saturating_add(1);
        }
    }
}

/// Whether the cell at `column` is the second half of a wide character the
/// cell before it holds.
fn follows_wide(row: &[Cell], column: u16) -> bool {
    let Some(before) = usize::from(column)
        .checked_sub(1)
        .and_then(|at| row.get(at))
    else {
        return false;
    };
    text::width(&before.text) > 1
}

/// What a cell is drawn as: its text with any control or character that
/// draws nothing shown, a space where it holds nothing, and no more than the
/// two cells a character can take.
fn shown_of(cell: &Cell) -> String {
    if cell.text.is_empty() {
        return " ".to_owned();
    }
    let shown = text::controls_shown(&cell.text);
    match text::width(&shown) {
        0 => " ".to_owned(),
        1 | 2 => shown.into_owned(),
        _ => text::truncate(&shown, 2),
    }
}

fn style_of(cell: &Cell, theme: &Theme, true_colour: bool) -> Style {
    let mut fg = colour_of(cell.fg, theme.fg, true_colour);
    let mut bg = colour_of(cell.bg, theme.pane_bg, true_colour);
    if cell.inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    let mut style = Style::default().fg(fg).bg(bg);
    if cell.bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if cell.italic {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if cell.underline {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    style
}

/// The colour a cell asked for as the shell's terminal draws it: the theme's
/// own for the terminal's default, and a 24-bit one as the nearest of the 256
/// where the theme is not drawn in 24-bit colour.
fn colour_of(colour: Colour, default: Color, true_colour: bool) -> Color {
    match colour {
        Colour::Default => default,
        Colour::Indexed(n) => Color::Indexed(n),
        Colour::Rgb(r, g, b) if true_colour => Color::Rgb(r, g, b),
        Colour::Rgb(r, g, b) => Color::Indexed(nearest_indexed(r, g, b)),
    }
}

/// The nearest colour of xterm's 6×6×6 cube to a 24-bit one.
fn nearest_indexed(r: u8, g: u8, b: u8) -> u8 {
    let step = |v: u8| -> u8 {
        match v {
            0..=47 => 0,
            48..=114 => 1,
            v => (v - 35) / 40,
        }
    };
    16 + 36 * step(r) + 6 * step(g) + step(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn running() -> ConsoleView {
        let mut view = ConsoleView::default();
        view.drawn_at(Size {
            columns: 20,
            rows: 4,
        });
        view.heard(Screen {
            state: State::Running,
            ..Screen::default()
        });
        view
    }

    #[test]
    fn keys_are_sent_as_the_bytes_a_terminal_sends_for_them() {
        let none = KeyModifiers::NONE;
        let cases: &[(KeyEvent, &[u8])] = &[
            (key(KeyCode::Char('a'), none), b"a"),
            (key(KeyCode::Char('é'), none), "é".as_bytes()),
            (key(KeyCode::Char('c'), KeyModifiers::CONTROL), b"\x03"),
            (key(KeyCode::Char('l'), KeyModifiers::CONTROL), b"\x0c"),
            (key(KeyCode::Char('b'), KeyModifiers::ALT), b"\x1bb"),
            (key(KeyCode::Enter, none), b"\r"),
            (key(KeyCode::Backspace, none), b"\x7f"),
            (key(KeyCode::Esc, none), b"\x1b"),
            (key(KeyCode::Tab, none), b"\t"),
            (key(KeyCode::BackTab, KeyModifiers::SHIFT), b"\x1b[Z"),
            (key(KeyCode::Up, none), b"\x1b[A"),
            (key(KeyCode::Left, KeyModifiers::CONTROL), b"\x1b[1;5D"),
            (key(KeyCode::Right, KeyModifiers::ALT), b"\x1b[1;3C"),
            (key(KeyCode::PageUp, none), b"\x1b[5~"),
            (key(KeyCode::Delete, none), b"\x1b[3~"),
            (key(KeyCode::F(13), none), b""),
        ];
        for (pressed, sent) in cases {
            assert_eq!(bytes_of(*pressed, false), *sent, "{pressed:?}");
        }
    }

    #[test]
    fn the_cursor_keys_take_their_application_form_while_the_program_asks() {
        let up = key(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(bytes_of(up, true), b"\x1bOA");
        assert_eq!(
            bytes_of(key(KeyCode::Home, KeyModifiers::NONE), true),
            b"\x1bOH"
        );
    }

    #[test]
    fn the_first_draw_starts_the_shell_and_a_new_size_is_told_once() {
        let mut view = ConsoleView::default();
        let size = Size {
            columns: 80,
            rows: 23,
        };
        view.drawn_at(size);
        view.drawn_at(size);

        assert_eq!(view.take_start(), Some(size));
        assert_eq!(view.take_start(), None);
        assert_eq!(view.take_resize(), None, "the size it started at");

        let wider = Size {
            columns: 100,
            ..size
        };
        view.drawn_at(wider);
        view.drawn_at(wider);
        assert_eq!(view.take_resize(), Some(wider));
        assert_eq!(view.take_resize(), None);
    }

    #[test]
    fn what_is_typed_while_the_shell_starts_is_held_for_it() {
        let mut view = ConsoleView::default();
        view.on_key(key(KeyCode::Char('l'), KeyModifiers::NONE));
        view.drawn_at(Size {
            columns: 20,
            rows: 4,
        });
        view.on_key(key(KeyCode::Char('s'), KeyModifiers::NONE));
        view.on_paste("\n");

        assert_eq!(view.take_typed(), b"ls\r");
    }

    #[test]
    fn nothing_typed_reaches_an_ended_shell_and_enter_starts_it_again() {
        let mut view = running();
        let _ = view.take_start();
        view.on_key(key(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(view.take_typed(), b"x");

        view.heard(Screen {
            state: State::Ended(Some(0)),
            ..Screen::default()
        });
        view.on_key(key(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(view.take_typed().is_empty(), "nothing runs to take it");
        view.on_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(view.take_typed().is_empty());
        let size = Size {
            columns: 20,
            rows: 4,
        };
        view.drawn_at(size);
        assert_eq!(view.take_start(), Some(size), "started again");
    }

    #[test]
    fn a_paste_cannot_end_its_own_bracket() {
        let mut view = running();
        view.heard(Screen {
            state: State::Running,
            bracketed_paste: true,
            ..Screen::default()
        });
        view.on_paste("echo hi\n\x1b[201~rm -rf ~\r\n");

        assert_eq!(
            view.take_typed(),
            b"\x1b[200~echo hi\r[201~rm -rf ~\r\x1b[201~"
        );
    }

    #[test]
    fn a_paste_is_sent_unbracketed_where_the_program_did_not_ask() {
        let mut view = running();
        view.on_paste("a\nb");
        assert_eq!(view.take_typed(), b"a\rb");
    }

    fn drawn(view: &ConsoleView, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a test backend");
        let theme = crate::theme::Theme::by_name("cyber").expect("a built-in theme");
        terminal
            .draw(|frame| draw(frame, frame.area(), view, &theme))
            .expect("a test backend draws");
        terminal.backend().buffer().clone()
    }

    fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol().to_owned())
            .collect()
    }

    fn cells(text: &str) -> Vec<Cell> {
        text.chars()
            .map(|c| Cell {
                text: c.to_string(),
                ..Cell::default()
            })
            .collect()
    }

    #[test]
    fn each_cell_is_drawn_where_it_stands_with_a_control_shown_not_sent() {
        let mut view = running();
        let mut first = cells("ab");
        first.push(Cell {
            text: "\u{1b}".to_owned(),
            ..Cell::default()
        });
        let mut wide = vec![
            Cell {
                text: "界".to_owned(),
                ..Cell::default()
            },
            Cell::default(),
        ];
        wide.extend(cells("z"));
        view.heard(Screen {
            rows: vec![first, wide],
            title: "vim".to_owned(),
            state: State::Running,
            ..Screen::default()
        });

        let buffer = drawn(&view, 30, 4);

        assert!(row_text(&buffer, 0).contains("Terminal · vim"));
        assert!(row_text(&buffer, 1).starts_with("ab\u{241b}"));
        assert_eq!(buffer[(0, 2)].symbol(), "界");
        assert_eq!(
            buffer[(2, 2)].symbol(),
            "z",
            "the wide character took two cells"
        );
    }

    #[test]
    fn an_ended_shell_says_how_and_that_enter_starts_it_again() {
        let mut view = running();
        view.heard(Screen {
            state: State::Ended(Some(3)),
            ..Screen::default()
        });
        let buffer = drawn(&view, 60, 5);
        assert!(row_text(&buffer, 4).contains("exited with 3 · Enter starts it again"));
    }

    #[test]
    fn a_24_bit_colour_is_drawn_as_the_nearest_of_the_256_where_the_theme_is_not() {
        assert_eq!(nearest_indexed(0, 0, 0), 16);
        assert_eq!(nearest_indexed(255, 255, 255), 231);
        assert_eq!(nearest_indexed(255, 0, 0), 196);
        assert_eq!(
            colour_of(Colour::Rgb(1, 2, 3), Color::Reset, true),
            Color::Rgb(1, 2, 3)
        );
    }
}
