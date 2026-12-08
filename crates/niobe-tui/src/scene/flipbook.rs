// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A scene a theme file draws as text: frames of characters shown in turn,
//! one every so often, in one of the theme's colours, centred on the pane.
//!
//! It is data and nothing else. A theme file arrives as text the shell did
//! not write, so it can name what is shown but never run anything to work
//! it out: a frame is the characters it holds, and the clock picks which
//! frame is up. One frame is a still picture.
//!
//! Every frame is held to bounds, and every character to one that is drawn
//! in one or two cells, so a file cannot reach the terminal with a control
//! character, an escape or a mark that draws nothing yet changes what is
//! read, and cannot hold more than a few screens of text.

use std::time::Duration;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_width::UnicodeWidthChar;

use crate::text;
use crate::theme::Theme;

/// The most frames a flipbook holds.
pub const MAX_FRAMES: usize = 64;
/// The most rows a frame holds.
pub const MAX_ROWS: usize = 100;
/// The most cells a row of a frame is wide.
pub const MAX_COLUMNS: usize = 300;
/// The most bytes every frame of a flipbook holds between them.
pub const MAX_BYTES: usize = 64 * 1024;
/// The shortest time a frame is shown, in milliseconds: twenty frames a
/// second, past which a terminal spends more on repainting than it shows.
pub const MIN_INTERVAL_MS: u64 = 50;
/// The longest time a frame is shown, in milliseconds.
pub const MAX_INTERVAL_MS: u64 = 60_000;

/// Frames of text a theme shows in turn, each for the same time.
///
/// Made only by [`Flipbook::new`], which holds it to the bounds above, so a
/// flipbook that exists is one that can be drawn safely.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Flipbook {
    frames: Vec<Vec<String>>,
    width: usize,
    height: usize,
    interval: Duration,
    colour: &'static str,
}

impl Flipbook {
    /// The flipbook of `frames`, each a picture whose rows are its lines,
    /// shown `interval_ms` each, drawn in the theme colour called `colour`
    /// (one of [`Theme::COLOUR_KEYS`]); or what is wrong with them.
    ///
    /// A line ending of `\r\n` counts as `\n`, and the line break that ends a
    /// frame's last row is not a row of its own, as a TOML string written
    /// over several lines ends with one.
    pub(crate) fn new(
        frames: &[&str],
        interval_ms: u64,
        colour: &'static str,
    ) -> Result<Self, String> {
        if frames.is_empty() {
            return Err("a flipbook needs at least one frame".to_owned());
        }
        if frames.len() > MAX_FRAMES {
            return Err(format!(
                "{} frames; a flipbook holds at most {MAX_FRAMES}",
                frames.len()
            ));
        }
        let bytes: usize = frames.iter().map(|frame| frame.len()).sum();
        if bytes > MAX_BYTES {
            return Err(format!(
                "the frames hold {bytes} bytes; at most {MAX_BYTES} between them"
            ));
        }
        if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&interval_ms) {
            return Err(format!(
                "an interval of {interval_ms} ms; it has to be from {MIN_INTERVAL_MS} to \
                 {MAX_INTERVAL_MS}"
            ));
        }
        let mut pictures = Vec::with_capacity(frames.len());
        let (mut width, mut height) = (0, 0);
        for (at, frame) in frames.iter().enumerate() {
            let rows = rows_of(frame, at + 1)?;
            width = rows
                .iter()
                .map(|row| text::width(row))
                .fold(width, usize::max);
            height = height.max(rows.len());
            pictures.push(rows);
        }
        Ok(Self {
            frames: pictures,
            width,
            height,
            interval: Duration::from_millis(interval_ms),
            colour,
        })
    }

    /// How long each frame is shown.
    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// The frame up at `millis`.
    fn frame_at(&self, millis: u64) -> &[String] {
        let interval = u64::try_from(self.interval.as_millis()).unwrap_or(u64::MAX);
        let count = u64::try_from(self.frames.len()).unwrap_or(1).max(1);
        let at = usize::try_from(millis / interval.max(1) % count).unwrap_or(0);
        self.frames.get(at).map_or(&[], Vec::as_slice)
    }
}

/// The rows of `frame`, the `number`th, or what is wrong with it.
fn rows_of(frame: &str, number: usize) -> Result<Vec<String>, String> {
    let frame = frame.strip_suffix('\n').unwrap_or(frame);
    let frame = frame.strip_suffix('\r').unwrap_or(frame);
    let rows: Vec<&str> = frame
        .split('\n')
        .map(|row| row.strip_suffix('\r').unwrap_or(row))
        .collect();
    if rows.len() > MAX_ROWS {
        return Err(format!(
            "frame {number} has {} rows; at most {MAX_ROWS}",
            rows.len()
        ));
    }
    for (at, row) in rows.iter().enumerate() {
        if let Some(c) = row.chars().find(|c| !drawn_in_cells(*c)) {
            return Err(format!(
                "frame {number}, row {}: U+{:04X} is not drawn in a cell; a frame holds \
                 characters one or two cells wide, and no tab, control, joiner or combining \
                 mark",
                at + 1,
                u32::from(c)
            ));
        }
        let width = text::width(row);
        if width > MAX_COLUMNS {
            return Err(format!(
                "frame {number}, row {} is {width} cells wide; at most {MAX_COLUMNS}",
                at + 1
            ));
        }
    }
    Ok(rows.into_iter().map(str::to_owned).collect())
}

/// Whether `c` is drawn in a cell or two of its own: never a control, which
/// acts on the terminal, nor a character of no width, which draws nothing
/// yet changes how what is around it reads.
fn drawn_in_cells(c: char) -> bool {
    c.width().is_some_and(|width| width > 0) && !text::is_control(c) && !text::draws_nothing(c)
}

/// Draws the frame of `book` up at `millis` into `area`, centred, in the
/// theme colour the book names; a picture larger than the area is cut evenly
/// on both sides. The area is already cleared to the pane's colour.
pub(super) fn draw(buffer: &mut Buffer, area: Rect, millis: u64, theme: &Theme, book: &Flipbook) {
    let style = Style::new()
        .fg(theme.colour(book.colour).unwrap_or(theme.hot))
        .bg(theme.pane_bg);
    let (columns, rows) = (usize::from(area.width), usize::from(area.height));
    let top = rows.saturating_sub(book.height) / 2;
    let skip_rows = book.height.saturating_sub(rows) / 2;
    let left = columns.saturating_sub(book.width) / 2;
    let skip_columns = book.width.saturating_sub(columns) / 2;
    let frame = book.frame_at(millis);
    let room = columns.saturating_sub(left);
    for (at, row) in frame
        .iter()
        .skip(skip_rows)
        .take(rows.saturating_sub(top))
        .enumerate()
    {
        let shown = from_column(row, skip_columns);
        let (Ok(x), Ok(y)) = (u16::try_from(left), u16::try_from(top + at)) else {
            continue;
        };
        buffer.set_stringn(area.x + x, area.y + y, shown.as_ref(), room, style);
    }
}

/// `row` from the cell `skip` cells in, a character cut in two by that cell
/// drawn as the space it leaves.
fn from_column(row: &str, skip: usize) -> std::borrow::Cow<'_, str> {
    if skip == 0 {
        return std::borrow::Cow::Borrowed(row);
    }
    let mut passed = 0;
    for (at, c) in row.char_indices() {
        if passed >= skip {
            let rest = row.get(at..).unwrap_or_default();
            return match passed > skip {
                true => std::borrow::Cow::Owned(format!(" {rest}")),
                false => std::borrow::Cow::Borrowed(rest),
            };
        }
        passed += c.width().unwrap_or(0);
    }
    std::borrow::Cow::Borrowed("")
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::theme::Scene;

    fn book(frames: &[&str], interval_ms: u64) -> Flipbook {
        Flipbook::new(frames, interval_ms, "hot").expect("a flipbook within its bounds")
    }

    fn rows(buffer: &Buffer) -> Vec<String> {
        let area = buffer.area;
        (area.top()..area.bottom())
            .map(|y| {
                (area.left()..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    fn drawn(book: &Flipbook, area: Rect, millis: u64) -> Buffer {
        let theme = crate::theme::cyber();
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, millis, &theme, book);
        buffer
    }

    #[test]
    fn a_frame_is_drawn_centred_on_the_pane_in_the_colour_the_book_names() {
        let book = book(&["ab\ncd\n"], 500);
        let buffer = drawn(&book, Rect::new(0, 0, 6, 4), 0);

        assert_eq!(rows(&buffer), ["      ", "  ab  ", "  cd  ", "      "]);
        assert_eq!(buffer[(2, 1)].fg, crate::theme::cyber().hot);
    }

    #[test]
    fn the_clock_picks_the_frame_and_the_frames_go_round() {
        let book = book(&["1", "2", "3"], 200);
        let area = Rect::new(0, 0, 1, 1);

        let at = |millis| rows(&drawn(&book, area, millis)).concat();
        assert_eq!(
            [at(0), at(199), at(200), at(400), at(600)],
            ["1", "1", "2", "3", "1"]
        );
        assert_eq!(at(u64::MAX), at(u64::MAX), "the latest moment draws too");
    }

    #[test]
    fn frames_of_different_sizes_are_placed_by_the_largest_so_nothing_jumps() {
        let book = book(&["abcd\nefgh", "x"], 100);
        let area = Rect::new(0, 0, 8, 4);

        let second = rows(&drawn(&book, area, 100));
        assert_eq!(
            second[1], "  x     ",
            "the small frame starts where the large one does"
        );
    }

    #[test]
    fn a_picture_larger_than_the_pane_is_cut_evenly_and_a_wide_character_cut_in_two_leaves_a_space()
    {
        let wide = book(&["abcdef\na日本語b\n123456\n"], 100);
        let buffer = drawn(&wide, Rect::new(0, 0, 4, 1), 0);

        // Eight cells wide and three rows tall in a pane of four by one: two
        // cells cut off either side, the middle row shown, and `日` cut in two
        // by the second of them.
        assert_eq!(buffer[(0, 0)].symbol(), " ");
        assert_eq!(buffer[(1, 0)].symbol(), "本");
        let tall = book(&["1\n2\n3\n4\n5"], 100);
        assert_eq!(
            rows(&drawn(&tall, Rect::new(0, 0, 1, 3), 0)),
            ["2", "3", "4"]
        );
    }

    #[test]
    fn a_frame_may_be_wide_characters_and_rows_ending_in_crlf() {
        let book = book(&["日本\r\nab\r\n"], 100);

        assert_eq!(book.width, 4);
        assert_eq!(book.height, 2);
    }

    #[test]
    fn what_a_flipbook_may_hold_is_bounded() {
        let refused = |frames: &[&str], interval| {
            Flipbook::new(frames, interval, "hot").expect_err("past a bound")
        };

        assert!(refused(&[], 100).contains("at least one frame"));
        let many = vec!["x"; MAX_FRAMES + 1];
        assert!(refused(&many, 100).contains("at most 64"));
        assert!(refused(&["x"], MIN_INTERVAL_MS - 1).contains("interval"));
        assert!(refused(&["x"], MAX_INTERVAL_MS + 1).contains("interval"));
        let tall = "x\n".repeat(MAX_ROWS + 1);
        assert!(refused(&[&tall], 100).contains("rows"));
        let wide = "x".repeat(MAX_COLUMNS + 1);
        assert!(refused(&[&wide], 100).contains("cells wide"));
        let heavy = "x".repeat(MAX_BYTES / 2 + 1);
        assert!(refused(&[&heavy, &heavy], 100).contains("bytes"));

        let edge = vec!["x"; MAX_FRAMES];
        assert!(Flipbook::new(&edge, MAX_INTERVAL_MS, "hot").is_ok());
    }

    /// The payloads the shell's escape tests send every site that draws
    /// content, and the marks that draw nothing yet carry text: a frame
    /// holding any of them is refused before it could reach a terminal.
    #[test]
    fn a_frame_holding_a_control_an_escape_or_a_mark_that_draws_nothing_is_refused() {
        for payload in [
            "\x1b]52;c;ZXZpbA==\x07",
            "\x1b]0;PWNED\x07",
            "\x1b[2J",
            "A\rB",
            "A\x08B",
            "A\x7fB",
            "A\u{202e}B",
            "A\u{61c}B",
            "A\u{9b}31mB",
            "A\x0bB",
            "A\x0cB",
            "A\tB",
            "A\0B",
            "A\u{200b}B",
            "A\u{200d}B",
            "e\u{301}",
            "A\u{e0041}B",
            "A\u{ad}B",
            "A\u{2028}B",
            "A\u{2029}B",
            // Fillers that take a cell or two and draw nothing in it: text
            // spelled in them reads as blank space.
            "A\u{3164}B",
            "A\u{115f}B",
            "A\u{ffa0}B",
        ] {
            let said = Flipbook::new(&[payload], 100, "hot")
                .expect_err("a character drawn in no cell of its own");
            assert!(
                said.contains("is not drawn in a cell"),
                "{payload:?}: {said}"
            );
        }
    }

    #[test]
    fn a_flipbook_is_a_scene_a_theme_can_carry() {
        let leaked: &'static Flipbook = Box::leak(Box::new(book(&["*"], 1_000)));
        let scene = Scene::Flipbook(leaked);

        assert_eq!(super::super::frame(scene), Duration::from_millis(1_000));
    }
}
