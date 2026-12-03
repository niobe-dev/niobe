// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A page read whole in a dialog: the project overview, or a commit or a
//! working-tree file's change opened from the Changes pane.
//!
//! Nothing is cut on the way in — the view holds the text it was handed —
//! and nothing is laid out that is not on screen: a page can be megabytes,
//! and wrapping all of it for every frame would be the frame. So the text is
//! held as rows of at most [`CHUNK`] bytes, and a frame wraps the rows it
//! draws and no others. A line longer than a row is cut into several where
//! it crosses a multiple of [`CHUNK`], each wrapped on its own, so such a
//! line can show a short row there; that is the price of drawing a megabyte
//! on one line at the speed of a screenful.

use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::App;
use crate::text;
use crate::theme::Theme;

/// The most bytes one row of the text holds before a line is cut into
/// another: a screenful of rows wraps in well under a frame however long the
/// lines under them are.
const CHUNK: usize = 4096;

/// How many rows Page Up and Page Down move, where the view has not been
/// drawn yet to say how many it shows.
const PAGE: usize = 10;

/// Widest the view is drawn, in columns.
const COLUMNS: u16 = 120;

/// Narrowest it is drawn.
const MIN_COLUMNS: u16 = 30;

/// One page, as the view shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    /// What the page is, on the view's top edge.
    title: String,
    /// The page's text: what the rows point into.
    text: String,
    /// What the view shows, top to bottom.
    rows: Vec<Row>,
    /// The first row drawn, and how many of its wrapped lines are above the
    /// view.
    top: (usize, usize),
    /// How wide the text was last drawn, and how many lines of it: what a
    /// key scrolls by.
    drawn: Option<(usize, usize)>,
    /// Whether a line too long for the view breaks between words, as prose
    /// does, rather than at the last cell that fits, as output read byte for
    /// byte must.
    words: bool,
}

/// A row of the view.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Row {
    /// A piece of the text, at most [`CHUNK`] bytes and no line break.
    Text(Range<usize>),
    /// A piece of the text laid out in tones, at most [`CHUNK`] bytes and
    /// no line break: each tone with where in the piece it ends, the last at
    /// its end. The text is held as it is drawn — its controls shown and its
    /// tabs expanded — so wrapping it moves no byte and each tone ends where
    /// it says.
    Styled(Range<usize>, Vec<(usize, Tone)>),
    /// Said in place of text there is none of.
    Note(&'static str),
}

/// What a key in the view asks the shell to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing beyond what the view did to itself.
    Stay,
    /// Close the view.
    Close,
}

impl Detail {
    /// A page of `text` under `title`, its lines broken between words, with
    /// `none` standing where there is no text.
    pub fn page(title: &str, text: &str, none: &'static str) -> Self {
        let mut held = String::with_capacity(text.len());
        let mut rows = Vec::new();
        push_text(&mut held, &mut rows, text, none);
        Self {
            title: title.to_owned(),
            text: held,
            rows,
            top: (0, 0),
            drawn: None,
            words: true,
        }
    }

    /// A page of `text` under `title` read as written, with `none` standing
    /// where there is no text: a line too long for the view breaks at the
    /// last cell that fits and every space is kept, as markdown whose nested
    /// lists and code blocks say what they say by their indentation needs.
    pub fn verbatim(title: &str, text: &str, none: &'static str) -> Self {
        Self {
            words: false,
            ..Self::page(title, text, none)
        }
    }

    /// A page of `lines` under `title`, each a line laid out in pieces of
    /// the tones they are drawn in, read as written: a line too long for the
    /// view breaks at the last cell that fits.
    pub(crate) fn styled(title: &str, lines: Vec<Vec<(String, Tone)>>) -> Self {
        let mut text = String::new();
        let mut rows = Vec::new();
        for line in lines {
            push_styled(&mut text, &mut rows, line);
        }
        Self {
            title: title.to_owned(),
            text,
            rows,
            top: (0, 0),
            drawn: None,
            words: false,
        }
    }

    /// What the dialog is drawn under.
    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    /// The text the view holds, byte for byte as it was handed over.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// One key, which the view has whole while it is open.
    pub fn on_key(&mut self, key: ratatui::crossterm::event::KeyEvent) -> Outcome {
        use ratatui::crossterm::event::KeyCode;

        let (width, room) = self.drawn.unwrap_or((usize::from(COLUMNS), PAGE));
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => return Outcome::Close,
            KeyCode::Up => self.up(1, width),
            KeyCode::Down => self.down(1, width),
            KeyCode::PageUp => self.up(room.max(1), width),
            KeyCode::PageDown | KeyCode::Char(' ') => self.down(room.max(1), width),
            KeyCode::Home => self.top = (0, 0),
            KeyCode::End => self.top = self.end(width, room),
            _ => {}
        }
        self.top = self.top.min(self.end(width, room));
        Outcome::Stay
    }

    /// The lines of row `at` at `width`.
    fn lines_of(&self, at: usize, width: usize) -> Vec<String> {
        match self.rows.get(at) {
            Some(Row::Text(range) | Row::Styled(range, _)) => {
                let line = self.text.get(range.clone()).unwrap_or("");
                let lines = match self.words {
                    true => text::wrap(line, width),
                    false => text::wrap_exact(line, width),
                };
                match lines.is_empty() {
                    true => vec![String::new()],
                    false => lines,
                }
            }
            Some(Row::Note(said)) => vec![text::truncate(said, width)],
            None => vec![String::new()],
        }
    }

    /// How many lines row `at` takes at `width`.
    fn height_of(&self, at: usize, width: usize) -> usize {
        match self.rows.get(at) {
            Some(Row::Text(_) | Row::Styled(..)) => self.lines_of(at, width).len(),
            _ => 1,
        }
    }

    /// Moves the view `by` lines down, as far as the text goes. Each row is
    /// wrapped once on the way, however many of its lines are passed.
    fn down(&mut self, by: usize, width: usize) {
        let (mut row, mut line) = self.top;
        let mut height = self.height_of(row, width);
        for _ in 0..by {
            if line + 1 < height {
                line += 1;
            } else if row + 1 < self.rows.len() {
                row += 1;
                line = 0;
                height = self.height_of(row, width);
            } else {
                break;
            }
        }
        self.top = (row, line);
    }

    /// Moves the view `by` lines up, as far as the text's top. Each row is
    /// wrapped once on the way, as [`Detail::down`] does.
    fn up(&mut self, by: usize, width: usize) {
        let (mut row, mut line) = self.top;
        for _ in 0..by {
            if line > 0 {
                line -= 1;
            } else if row > 0 {
                row -= 1;
                line = self.height_of(row, width).saturating_sub(1);
            } else {
                break;
            }
        }
        self.top = (row, line);
    }

    /// Where the view's top is when its last line is at the bottom: found
    /// from the end, so only the rows a screen holds are wrapped.
    fn end(&self, width: usize, room: usize) -> (usize, usize) {
        let mut left = room.max(1);
        let mut row = self.rows.len();
        while row > 0 {
            row -= 1;
            let height = self.height_of(row, width);
            if height >= left {
                return (row, height - left);
            }
            left -= height;
        }
        (0, 0)
    }

    /// The lines on screen, `room` of them at `width` at most, each in the
    /// pieces of the tones it is drawn in.
    pub(crate) fn visible(&self, width: usize, room: usize) -> Vec<Vec<(String, Tone)>> {
        let (first, skip) = self.top;
        let mut shown = Vec::new();
        for at in first..self.rows.len() {
            let lines = self.toned_lines_of(at, width);
            let skipped = if at == first { skip } else { 0 };
            for line in lines.into_iter().skip(skipped) {
                if shown.len() == room {
                    return shown;
                }
                shown.push(line);
            }
        }
        shown
    }

    /// The lines of row `at` at `width`, each in the pieces of its tones.
    fn toned_lines_of(&self, at: usize, width: usize) -> Vec<Vec<(String, Tone)>> {
        let lines = self.lines_of(at, width);
        let whole = |tone: Tone| -> Vec<Vec<(String, Tone)>> {
            lines
                .iter()
                .map(|line| vec![(line.clone(), tone)])
                .collect()
        };
        match self.rows.get(at) {
            Some(Row::Note(_)) => whole(Tone::Dim),
            Some(Row::Text(_)) | None => whole(Tone::Plain),
            Some(Row::Styled(_, tones)) => toned(lines, tones),
        }
    }
}

/// What a piece of a line in the view is, which decides how it is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    /// The text itself.
    Plain,
    /// What says less than the text beside it: a label, an address, a note.
    Dim,
    /// What the rest is under: a commit's subject.
    Strong,
    /// What the eye is pointed to: a time, a commit's kind.
    Hint,
    /// A commit's name, as the Changes pane draws it.
    Hash,
    /// Lines added, in a diff's colours.
    Added,
    /// Lines removed, in a diff's colours.
    Removed,
    /// What went wrong.
    Failed,
}

/// `lines`, the lines one styled row wraps into, cut into the pieces its
/// `tones` say. Each line is a slice of the row as it is held, one after
/// the other, so where a line starts in the row is the lengths before it.
fn toned(lines: Vec<String>, tones: &[(usize, Tone)]) -> Vec<Vec<(String, Tone)>> {
    let mut start = 0;
    lines
        .into_iter()
        .map(|line| {
            let end = start + line.len();
            let mut pieces = Vec::new();
            let mut from = start;
            for &(until, tone) in tones {
                let until = until.min(end);
                if until > from {
                    let piece = line.get(from - start..until - start).unwrap_or_default();
                    pieces.push((piece.to_owned(), tone));
                    from = until;
                }
            }
            start = end;
            if pieces.is_empty() {
                pieces.push((line, Tone::Plain));
            }
            pieces
        })
        .collect()
}

/// Appends a line laid out in `pieces` to `text` as rows of at most
/// [`CHUNK`] bytes, each with the tones of the pieces it holds. Each piece
/// is held as it is drawn — its controls shown, a line break among them,
/// and its tabs expanded from where the line has reached — so that wrapping
/// it, which would do both, moves none of the tones' ends.
fn push_styled(text: &mut String, rows: &mut Vec<Row>, pieces: Vec<(String, Tone)>) {
    let mut line = String::new();
    let mut ends = Vec::with_capacity(pieces.len());
    for (said, tone) in pieces {
        let shown = text::controls_shown_in_rows(&said).replace('\n', "␤");
        let reached = line.len();
        line.push_str(&shown);
        if shown.contains('\t') {
            line = text::expand_tabs(&line);
        }
        if line.len() > reached {
            ends.push((line.len(), tone));
        }
    }
    let base = text.len();
    text.push_str(&line);
    let mut at = 0;
    loop {
        let mut cut = (at + CHUNK).min(line.len());
        while !line.is_char_boundary(cut) {
            cut -= 1;
        }
        let tones = ends
            .iter()
            .filter(|(end, _)| *end > at)
            .map(|&(end, tone)| (end.min(cut) - at, tone))
            .collect();
        rows.push(Row::Styled(base + at..base + cut, tones));
        at = cut;
        if at >= line.len() {
            break;
        }
    }
}

/// Appends `said` to `text` as rows, or a note saying there is none of it.
fn push_text(text: &mut String, rows: &mut Vec<Row>, said: &str, none: &'static str) {
    if said.is_empty() {
        rows.push(Row::Note(none));
        return;
    }
    let base = text.len();
    text.push_str(said);
    let mut start = 0;
    for line in said.split('\n') {
        let end = start + line.len();
        let mut at = start;
        loop {
            let mut cut = (at + CHUNK).min(end);
            while !said.is_char_boundary(cut) {
                cut -= 1;
            }
            rows.push(Row::Text(base + at..base + cut));
            at = cut;
            if at >= end {
                break;
            }
        }
        start = end + 1;
    }
}

/// Draws the view over `body`, if it is open.
pub(crate) fn draw(frame: &mut Frame, body: Rect, app: &mut App, theme: &Theme) {
    let Some(detail) = app.detail() else {
        return;
    };
    let width = COLUMNS.min(body.width.saturating_sub(crate::ui::DIALOG_MARGIN * 2));
    if width < MIN_COLUMNS {
        return;
    }
    // A row each for the border and the shadow, one of room, and one above
    // the text.
    let room = usize::from(body.height).saturating_sub(5).max(1);
    let text_width = usize::from(width).saturating_sub(crate::ui::DIALOG_INSET);
    let mut lines = vec![Line::from("")];
    lines.extend(detail.visible(text_width, room).into_iter().map(|pieces| {
        Line::from(
            pieces
                .into_iter()
                .map(|(said, tone)| Span::styled(said, drawn_as(tone, theme)))
                .collect::<Vec<_>>(),
        )
    }));
    let title = text::truncate(&text::controls_shown(&detail.title), text_width);
    let footer = " ↑↓ PgUp PgDn Home End scroll · Esc close ";
    let inner = crate::ui::dialog(frame, body, (width, lines.len()), (&title, footer), theme);
    frame.render_widget(Paragraph::new(lines), inner);
    app.measured_detail(text_width, room);
    app.drew_dialog(Some(crate::app::DialogDrawn::plain(
        crate::app::Overlay::Detail,
        inner,
    )));
}

/// How a piece in `tone` is drawn on a dialog in `theme`.
///
/// The text in the dialog's own colours. What is pointed out in a colour of
/// its own is drawn on the background that colour was chosen for, as a
/// badge: in the sixteen names a dialog is grey or green, and the accent or
/// a diff's green drawn straight on it vanishes. Lines added and removed are
/// on a diff's wash, as the transcript draws them; a time, a commit's kind,
/// its name and a failure on the panes' background, as the Changes pane
/// draws a commit's name.
fn drawn_as(tone: Tone, theme: &Theme) -> Style {
    let plain = Style::new().fg(theme.dialog_fg);
    let badge = |colour| Style::new().fg(colour).bg(theme.pane_bg);
    match tone {
        Tone::Plain => plain,
        Tone::Dim => Style::new().fg(theme.dialog_dim),
        Tone::Strong => plain.bold(),
        Tone::Hint => badge(theme.hot),
        Tone::Hash | Tone::Failed => badge(theme.warn),
        Tone::Added => Style::new().fg(theme.add).bg(theme.add_bg),
        Tone::Removed => Style::new().fg(theme.del).bg(theme.del_bg),
    }
}

impl Detail {
    /// Told by the draw how wide the text is and how many lines of it show,
    /// so a key scrolls by what is on screen and no further than the end.
    pub(crate) fn measured(&mut self, width: usize, room: usize) {
        self.drawn = Some((width, room));
        self.top = self.top.min(self.end(width, room));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn page(text: &str) -> Detail {
        Detail::verbatim("Commit abc", text, "nothing")
    }

    fn shown(detail: &Detail, width: usize, room: usize) -> Vec<String> {
        detail
            .visible(width, room)
            .into_iter()
            .map(|pieces| pieces.into_iter().map(|(said, _)| said).collect())
            .collect()
    }

    fn pieces(said: &[(&str, Tone)]) -> Vec<(String, Tone)> {
        said.iter()
            .map(|(said, tone)| ((*said).to_owned(), *tone))
            .collect()
    }

    /// A line laid out in pieces of several tones keeps each piece's tone
    /// wherever the view breaks it, a piece cut at the edge carrying its
    /// tone on into the next line.
    #[test]
    fn a_line_in_pieces_keeps_each_pieces_tone_where_it_wraps() {
        let detail = Detail::styled(
            "Commit abc",
            vec![pieces(&[
                ("+12", Tone::Added),
                (" ", Tone::Plain),
                ("−3", Tone::Removed),
                ("  src/long/path.rs", Tone::Plain),
            ])],
        );

        assert_eq!(
            detail.visible(8, 10),
            [
                pieces(&[
                    ("+12", Tone::Added),
                    (" ", Tone::Plain),
                    ("−3", Tone::Removed),
                    ("  ", Tone::Plain),
                ]),
                pieces(&[("src/long", Tone::Plain)]),
                pieces(&[("/path.rs", Tone::Plain)]),
            ]
        );
    }

    /// A piece holding a control character shows it by its glyph and a tab
    /// as the spaces to the next stop, as the rest of the view does, and the
    /// pieces after it keep their tones where they are drawn.
    #[test]
    fn a_control_in_a_piece_is_shown_and_moves_no_tone() {
        let detail = Detail::styled(
            "Commit abc",
            vec![pieces(&[
                ("a\tb\u{1b}[31m\n", Tone::Plain),
                ("+1", Tone::Added),
            ])],
        );

        assert_eq!(
            detail.visible(40, 10),
            [pieces(&[("a   b␛[31m␤", Tone::Plain), ("+1", Tone::Added)])]
        );
    }

    /// A line longer than one row of the view holds is cut into rows, every
    /// row after the first in the tone of the piece it was cut from, and a
    /// piece after the cut in its own tone where it is.
    #[test]
    fn a_piece_longer_than_a_row_holds_keeps_its_tone_in_every_row() {
        let long = "x".repeat(CHUNK * 2 + 5);
        let detail = Detail::styled(
            "Commit abc",
            vec![pieces(&[
                ("    ", Tone::Plain),
                (&long, Tone::Strong),
                ("+1", Tone::Added),
            ])],
        );

        let lines = detail.visible(usize::MAX / 2, 10);

        assert_eq!(lines.len(), 3, "a row a chunk");
        assert_eq!(lines[0][0], ("    ".to_owned(), Tone::Plain));
        let strong: String = lines
            .iter()
            .flatten()
            .filter(|(_, tone)| *tone == Tone::Strong)
            .map(|(said, _)| said.as_str())
            .collect();
        assert_eq!(strong, long);
        assert_eq!(
            lines.last().and_then(|line| line.last()),
            Some(&("+1".to_owned(), Tone::Added)),
            "the piece after the cut is where it is"
        );
        assert!(
            lines
                .iter()
                .skip(1)
                .flatten()
                .all(|(said, tone)| *tone == Tone::Strong || said == "+1"),
            "{lines:?}"
        );
    }

    #[test]
    fn the_view_holds_its_text_byte_for_byte() {
        let said = "line one\n\tindented  twice\n\nlast\n";

        assert_eq!(page(said).text(), said);
    }

    #[test]
    fn an_empty_page_says_so() {
        assert_eq!(shown(&page(""), 40, 20), ["nothing"]);
    }

    #[test]
    fn scrolling_stops_with_the_last_line_at_the_bottom() {
        let output: String = (1..=30).map(|n| format!("{n}\n")).collect();
        let mut detail = page(output.trim_end());
        detail.measured(40, 5);

        detail.on_key(key(KeyCode::End));
        assert_eq!(shown(&detail, 40, 5), ["26", "27", "28", "29", "30"]);
        detail.on_key(key(KeyCode::Down));
        assert_eq!(shown(&detail, 40, 5).last().map(String::as_str), Some("30"));

        detail.on_key(key(KeyCode::Up));
        assert_eq!(shown(&detail, 40, 5), ["25", "26", "27", "28", "29"]);
        detail.on_key(key(KeyCode::Home));
        assert_eq!(shown(&detail, 40, 5)[0], "1");
    }

    #[test]
    fn a_wrapped_line_scrolls_a_line_at_a_time_and_back() {
        let mut detail = page(&"x".repeat(25));
        detail.measured(10, 2);

        detail.on_key(key(KeyCode::End));
        assert_eq!(shown(&detail, 10, 2), ["xxxxxxxxxx", "xxxxx"]);
        detail.on_key(key(KeyCode::Up));
        assert_eq!(shown(&detail, 10, 2), ["xxxxxxxxxx", "xxxxxxxxxx"]);
    }

    #[test]
    fn a_line_longer_than_a_chunk_is_shown_whole_across_its_rows() {
        let line = "é".repeat(CHUNK);
        let detail = page(&line);

        let joined: String = shown(&detail, 80, usize::MAX / 2).into_iter().collect();

        assert_eq!(joined, line);
    }

    #[test]
    fn a_control_character_in_the_output_is_shown_and_not_sent() {
        let detail = page("red\u{1b}[31m");

        assert_eq!(shown(&detail, 40, 20)[0], "red\u{241b}[31m");
    }

    #[test]
    fn esc_enter_and_q_close_the_view() {
        for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char('q')] {
            let mut detail = page("out");
            assert_eq!(detail.on_key(key(code)), Outcome::Close, "{code:?}");
        }
    }
}
