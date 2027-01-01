// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The pictures of the images attached to the prompt being written, in a row
//! above it, and the tile that stands where one still being read will land.
//!
//! What is on the shelf is what sending the prompt now would send: an image
//! whose placeholder was deleted is gone from it. Each picture is numbered as
//! its placeholder is, so that two screenshots are told apart. An image with
//! no picture — a GIF or a WebP, or one that could not be decoded — is the
//! tile, still, since it is sent all the same.
//!
//! An image being read is a tile with a picture's outline in it and a band of
//! light crossing it, by the clock the shell last read, so a slow read still
//! moves. Once it is read the tile gives way to the picture from one corner to
//! the other, over [`REVEAL`]. Without a clock nothing moves and a picture is
//! whole at once.
//!
//! Where the theme is drawn in the sixteen names no picture is drawn
//! ([`crate::picture`]), and there is no shelf.

use std::time::Duration;

use niobe_core::thumbnail::Thumbnail;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use crate::picture::{self, Drawing};
use crate::text;
use crate::theme::Theme;

/// How long a picture takes to come up in place of the tile it was read
/// behind: long enough to be seen, short enough to be over before the next
/// word is typed.
pub(crate) const REVEAL: Duration = Duration::from_millis(450);

/// The most rows the shelf takes: a screenshot is told from another at this
/// size, and the transcript keeps the pane.
const MOST_ROWS: u16 = 6;

/// The most columns one picture takes, so that a banner leaves room beside it.
const MOST_COLUMNS: usize = 28;

/// The columns of a tile for each of its rows, which makes it three wide to
/// two tall, as most pictures pasted nearly are.
const COLUMNS_A_ROW: usize = 3;

/// The columns between one picture and the next.
const GAP: usize = 2;

/// How long the light takes to cross a tile.
const SWEEP_MS: u64 = 1_300;

/// Positions across a tile, and how far along anything is, are counted in
/// thousandths.
const WHOLE: u64 = 1_000;

/// An image the prompt would be sent with.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Preview<'a> {
    /// The number its placeholder gives it.
    pub number: u32,
    /// What it is drawn as, where it was decoded to be.
    pub picture: Option<&'a Thumbnail>,
    /// How long ago it was read; `None` where the shell has no clock, or had
    /// none then.
    pub age: Option<Duration>,
}

/// The images asked for and not read yet.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Reading {
    pub count: usize,
    /// The number the next one read is given.
    pub next: u32,
}

/// The shelf as one frame draws it.
#[derive(Debug)]
pub(crate) struct Shelf {
    tiles: Vec<Tile>,
    /// How many older pictures there was no room for.
    left_out: usize,
    rows: u16,
}

/// What an image's place on the shelf shows.
#[derive(Debug)]
enum Shown {
    /// The tile, the light crossing it: the image is being read.
    Reading,
    /// The tile, still: the image was read and has no picture.
    Unpictured,
    /// Its picture's rows, and how long it has been coming up, until it is
    /// whole.
    Picture(Vec<Line<'static>>, Option<Duration>),
}

/// One image's place on the shelf.
#[derive(Debug)]
struct Tile {
    /// `#2 `, or as many blanks where there is no number yet, so that the
    /// picture comes up where the tile stood.
    label: String,
    columns: usize,
    rows: usize,
    shown: Shown,
}

impl Tile {
    fn of(preview: &Preview<'_>, rows: u16, drawing: Drawing, theme: &Theme) -> Self {
        let label = numbered(preview.number);
        let most = (MOST_COLUMNS, usize::from(rows));
        let picture = preview
            .picture
            .map(|picture| picture::lines_within(picture.into(), most, drawing, theme))
            .unwrap_or_default();
        match picture.first().map(Line::width) {
            Some(columns) => Self {
                label,
                columns,
                rows: picture.len(),
                shown: Shown::Picture(picture, preview.age.filter(|age| *age < REVEAL)),
            },
            None => Self::glass(label, rows, Shown::Unpictured),
        }
    }

    /// The tile for an image being read, which is to be given `number`.
    fn reading(number: u32, rows: u16) -> Self {
        let label = " ".repeat(text::width(&numbered(number)));
        Self::glass(label, rows, Shown::Reading)
    }

    fn glass(label: String, rows: u16, shown: Shown) -> Self {
        let rows = usize::from(rows);
        Self {
            label,
            columns: rows * COLUMNS_A_ROW,
            rows,
            shown,
        }
    }

    fn width(&self) -> usize {
        text::width(&self.label) + self.columns
    }
}

/// The rows a shelf may take in a session pane `height` rows tall: a quarter
/// of it, so the transcript keeps the most of it with the prompt grown too.
pub(crate) fn room_in(height: u16) -> u16 {
    (height / 4).min(MOST_ROWS)
}

impl Shelf {
    /// The shelf holding `previews` and a tile for each image still being
    /// read, in `columns` by `rows`; `None` where it holds
    /// nothing, or the theme draws no picture. Where not all fit, the newest
    /// do: it is what was just attached that the operator looks for.
    pub(crate) fn of(
        previews: &[Preview<'_>],
        reading: Reading,
        (columns, rows): (usize, u16),
        drawing: Drawing,
        theme: &Theme,
    ) -> Option<Self> {
        if !picture::draws(theme) {
            return None;
        }
        let all = previews.len().saturating_add(reading.count);
        // One more than fit in the narrowest columns an image takes is
        // enough to know that not all do, however many there are.
        let most = columns / (GAP + 1) + 1;
        let mut tiles: Vec<Tile> = std::iter::repeat_with(|| Tile::reading(reading.next, rows))
            .take(reading.count)
            .chain(
                previews
                    .iter()
                    .rev()
                    .map(|preview| Tile::of(preview, rows, drawing, theme)),
            )
            .take(most)
            .collect();
        let mut fit = fitting(&tiles, columns);
        if fit < all {
            // The count of the rest is drawn before them, and takes room.
            fit = fitting(&tiles, columns.saturating_sub(text::width(&rest(all))));
        }
        tiles.truncate(fit);
        tiles.reverse();
        let rows = tiles.iter().map(|tile| tile.rows).max()?;
        Some(Self {
            left_out: all.saturating_sub(tiles.len()),
            tiles,
            rows: u16::try_from(rows).unwrap_or(u16::MAX),
        })
    }

    /// The rows it takes.
    pub(crate) fn rows(&self) -> u16 {
        self.rows
    }

    /// Draws it in `area` as it stands at `clock`, the time since the epoch.
    pub(crate) fn draw(&self, buffer: &mut Buffer, area: Rect, clock: Duration, theme: &Theme) {
        let dim = Style::new().fg(theme.dim).bg(theme.pane_bg);
        buffer.set_style(area, dim);
        let mut x = area.x;
        let say = |buffer: &mut Buffer, x: u16, said: &str| {
            let (x, _) = buffer.set_stringn(x, area.y, said, columns_from(area, x), dim);
            x
        };
        if self.left_out > 0 {
            x = say(buffer, x, &rest(self.left_out));
        }
        for tile in &self.tiles {
            x = say(buffer, x, &tile.label);
            let at = Rect {
                x,
                width: u16::try_from(tile.columns).unwrap_or(u16::MAX),
                ..area
            }
            .intersection(area);
            tile.draw(buffer, at, clock, theme);
            x = at
                .right()
                .saturating_add(u16::try_from(GAP).unwrap_or(u16::MAX));
        }
    }
}

/// How many of `tiles`, from the first, fit in `columns` with a gap between
/// each and the next.
fn fitting(tiles: &[Tile], columns: usize) -> usize {
    tiles
        .iter()
        .scan(0, |used, tile| {
            let end = *used + tile.width();
            *used = end + GAP;
            Some(end)
        })
        .take_while(|end| *end <= columns)
        .count()
}

/// What names the image `number` beside its picture.
fn numbered(number: u32) -> String {
    format!("#{number} ")
}

/// What says `count` pictures are not drawn.
fn rest(count: usize) -> String {
    format!("+{count} ")
}

/// The columns of `area` from `x` to its right-hand end.
fn columns_from(area: Rect, x: u16) -> usize {
    usize::from(area.right().saturating_sub(x))
}

impl Tile {
    fn draw(&self, buffer: &mut Buffer, area: Rect, clock: Duration, theme: &Theme) {
        let (coming, light) = match &self.shown {
            Shown::Reading => (None, Some(clock)),
            Shown::Unpictured => (None, None),
            Shown::Picture(rows, age) => {
                for (line, row) in rows.iter().zip(area.rows()) {
                    line.render(row, buffer);
                }
                let Some(age) = age else {
                    return;
                };
                (Some(reached(*age)), None)
            }
        };
        let Some(glass) = Glass::of(theme, light) else {
            return;
        };
        let (columns, rows) = (self.columns, self.rows);
        for (row, cells) in area.rows().take(rows).enumerate() {
            for (column, cell) in cells.columns().enumerate() {
                let upper = Spot::of((column, row * 2), (columns, rows * 2));
                let lower = Spot::of((column, row * 2 + 1), (columns, rows * 2));
                let glow = match coming {
                    None => 0,
                    Some(reached) => match upper.opens_at((column, row)).checked_sub(reached) {
                        // The picture has come up here.
                        None | Some(0) => continue,
                        Some(left) => EDGE.saturating_sub(left) * WHOLE / EDGE,
                    },
                };
                let style = Style::new()
                    .fg(glass.colour(upper, glow))
                    .bg(glass.colour(lower, glow));
                let drawn = Span::styled(picture::UPPER_HALF, style);
                // Reset first: a style laid over a cell keeps what it does
                // not name, and a part of a picture has an underline colour.
                buffer[cell.as_position()].reset();
                drawn.render(cell, buffer);
            }
        }
    }
}

/// How far ahead of the picture coming up the glass lights, in thousandths.
const EDGE: u64 = 220;

/// How much of a picture's coming up is a cell's own and not its place's, in
/// thousandths: what makes its edge a scatter of cells and not a line.
const SCATTER: u64 = 350;

/// How far a picture read `age` ago has come up, in thousandths.
fn reached(age: Duration) -> u64 {
    let whole = u64::try_from(REVEAL.as_millis()).unwrap_or(u64::MAX).max(1);
    u64::try_from(age.as_millis())
        .unwrap_or(u64::MAX)
        .saturating_mul(WHOLE)
        / whole
}

/// Where in a tile a pixel is, in thousandths of its sides.
#[derive(Debug, Clone, Copy)]
struct Spot {
    x: u64,
    y: u64,
}

impl Spot {
    /// The middle of the pixel at `at` in a tile of `of`.
    fn of(at: (usize, usize), of: (usize, usize)) -> Self {
        let along = |at: usize, of: usize| {
            let (at, of) = (
                u64::try_from(at).unwrap_or(u64::MAX),
                u64::try_from(of.max(1)).unwrap_or(u64::MAX),
            );
            at.saturating_mul(2).saturating_add(1).saturating_mul(WHOLE) / of.saturating_mul(2)
        };
        Self {
            x: along(at.0, of.0),
            y: along(at.1, of.1),
        }
    }

    /// How far it is from the upper left corner to the lower right.
    fn along(self) -> u64 {
        u64::midpoint(self.x, self.y)
    }

    /// How far a picture has to have come up for `cell`, which is here, to
    /// show it: no more than [`WHOLE`], so that none is left behind.
    fn opens_at(self, cell: (usize, usize)) -> u64 {
        let (column, row) = (
            u64::try_from(cell.0).unwrap_or(u64::MAX),
            u64::try_from(cell.1).unwrap_or(u64::MAX),
        );
        self.along() * (WHOLE - SCATTER) / WHOLE + crate::scene::key(0, column, row) % SCATTER
    }

    /// Whether it is in the outline of a picture: two hills and a sun.
    fn in_outline(self) -> bool {
        let hill = |peak: u64, top: u64| self.y >= top + self.x.abs_diff(peak) * 6 / 5;
        // The tile is three wide to two tall, which the sun is round in.
        let (across, down) = (self.x.abs_diff(267) * 3 / 2, self.y.abs_diff(300));
        let sun = across * across + down * down <= 160 * 160;
        sun || hill(340, 560) || hill(690, 380)
    }
}

/// What a tile is drawn in while there is no picture to draw.
struct Glass {
    under: (u8, u8, u8),
    ink: (u8, u8, u8),
    light: (u8, u8, u8),
    /// How far the middle of the light has crossed, from before the tile's
    /// first corner to past its last; `None` where none does.
    light_at: Option<u64>,
}

/// Half the width of the light, and how far outside the tile it starts and
/// ends, so that it comes in and leaves rather than appears.
const BAND: u64 = 220;

impl Glass {
    /// The glass in `theme`, with the light where it is at the clock `light`
    /// where one crosses it.
    fn of(theme: &Theme, light: Option<Duration>) -> Option<Self> {
        let under = picture::ground(theme)?;
        let value = |colour: Color| picture::rgb_of(colour).unwrap_or((128, 128, 128));
        let light_at = light.map(|clock| {
            let millis = u64::try_from(clock.as_millis()).unwrap_or(0);
            millis % SWEEP_MS * (WHOLE + 2 * BAND) / SWEEP_MS
        });
        Some(Self {
            under,
            ink: value(theme.dim),
            light: value(theme.hot),
            light_at,
        })
    }

    /// Its colour at `spot`, lit by `glow` thousandths or by the light
    /// crossing it, whichever is more.
    fn colour(&self, spot: Spot, glow: u64) -> Color {
        let opacity = |thousandths: u64| u8::try_from(thousandths * 255 / WHOLE).unwrap_or(255);
        let ink = match spot.in_outline() {
            true => 480,
            false => 200,
        };
        let drawn = picture::over(self.ink, opacity(ink), self.under);
        let sheen = self.light_at.map_or(0, |at| {
            let away = (spot.along() + BAND).abs_diff(at);
            BAND.saturating_sub(away) * 600 / BAND
        });
        let (r, g, b) = picture::over(self.light, opacity(sheen.max(glow * 4 / 5)), drawn);
        Color::Rgb(r, g, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Depth;

    fn deep() -> Theme {
        Theme::default().at(Depth::TrueColour)
    }

    /// A picture of 360 × 180 pixels, all red, as one is made of a PNG.
    fn red() -> Thumbnail {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 360, 180);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("sides above zero");
        writer
            .write_image_data(&[200, 30, 30].repeat(360 * 180))
            .expect("as many pixels as the sides say");
        writer.finish().expect("an image written whole");
        Thumbnail::of(&bytes).expect("a PNG decodes")
    }

    fn preview(number: u32, picture: &Thumbnail, age: Option<u64>) -> Preview<'_> {
        Preview {
            number,
            picture: Some(picture),
            age: age.map(Duration::from_millis),
        }
    }

    /// The shelf drawn 60 by 6 at `millis`.
    fn drawn(previews: &[Preview<'_>], count: usize, drawing: Drawing, millis: u64) -> Buffer {
        let reading = Reading { count, next: 1 };
        let shelf = Shelf::of(previews, reading, (60, 6), drawing, &deep()).expect("a shelf");
        let mut buffer = Buffer::empty(Rect::new(0, 0, 60, shelf.rows()));
        shelf.draw(
            &mut buffer,
            Rect::new(0, 0, 60, shelf.rows()),
            Duration::from_millis(millis),
            &deep(),
        );
        buffer
    }

    /// How many cells of `buffer` show the red picture.
    fn shown(buffer: &Buffer, drawing: Drawing) -> usize {
        let red = Color::Rgb(200, 30, 30);
        let shows = |cell: &&ratatui::buffer::Cell| match drawing {
            Drawing::Halves => cell.fg == red && cell.bg == red,
            Drawing::Pixels => picture::is_placeholder(cell),
        };
        buffer.content.iter().filter(shows).count()
    }

    fn row(buffer: &Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn an_image_being_read_is_a_tile_the_light_crosses_by_the_clock() {
        let at = |millis| drawn(&[], 1, Drawing::Halves, millis);

        assert_eq!(at(300), at(300));
        assert_ne!(at(300), at(333), "the next busy tick draws it moved");
        assert_eq!(at(300), at(300 + SWEEP_MS));
        assert_eq!(row(&at(0), 0).trim(), "▀".repeat(18));
        assert_eq!(at(0).area.height, 6);
    }

    /// Two hills and a sun, lighter than the glass they are seen through.
    #[test]
    fn the_tile_holds_a_pictures_outline() {
        let outline: Vec<String> = (0..12)
            .map(|y| {
                (0..18)
                    .map(|x| match Spot::of((x, y), (18, 12)).in_outline() {
                        true => '#',
                        false => '.',
                    })
                    .collect()
            })
            .collect();

        assert_eq!(
            outline.last().map(String::as_str),
            Some("#".repeat(18).as_str())
        );
        assert!(!outline[0].contains('#'), "{outline:#?}");
        assert!(outline[3].starts_with("...###"), "the sun: {outline:#?}");
        assert!(outline[5].contains("#"), "the far hill: {outline:#?}");
    }

    #[test]
    fn a_picture_comes_up_cell_by_cell_until_it_is_whole() {
        let picture = red();
        for drawing in [Drawing::Halves, Drawing::Pixels] {
            let up: Vec<usize> = [0, 100, 200, 300, 400, 450]
                .map(|age| {
                    shown(
                        &drawn(&[preview(1, &picture, Some(age))], 0, drawing, 0),
                        drawing,
                    )
                })
                .to_vec();

            assert_eq!(up[0], 0, "{drawing:?}");
            assert!(up.is_sorted(), "{drawing:?}: none goes back: {up:?}");
            assert!(up[2] > 0 && up[2] < 24 * 6, "{drawing:?}: {up:?}");
            // 2 to 1, in six rows of two: 24 columns.
            assert_eq!(up[5], 24 * 6, "{drawing:?}");
        }
    }

    /// A part of a picture says which by its underline's colour, which a tile
    /// drawn over it would leave for the terminal to underline with.
    #[test]
    fn the_tile_over_a_picture_coming_up_leaves_nothing_of_it() {
        let picture = red();
        let half_way = drawn(&[preview(1, &picture, Some(200))], 0, Drawing::Pixels, 0);

        let glass = half_way
            .content
            .iter()
            .filter(|cell| cell.symbol() == picture::UPPER_HALF);
        assert!(glass.clone().count() > 0);
        assert!(
            glass
                .clone()
                .all(|cell| cell.underline_color == Color::Reset)
        );
    }

    #[test]
    fn a_picture_read_with_no_clock_is_whole_at_once() {
        let picture = red();
        let drawn = drawn(&[preview(1, &picture, None)], 0, Drawing::Halves, 0);

        assert_eq!(shown(&drawn, Drawing::Halves), 24 * 6);
    }

    /// 60 columns take two pictures of 24 with their numbers, and no third.
    #[test]
    fn where_not_every_picture_fits_the_newest_are_drawn_and_the_rest_counted() {
        let picture = red();
        let previews = [1, 2, 3].map(|number| preview(number, &picture, None));

        let all = drawn(&previews[..2], 0, Drawing::Halves, 0);
        let some = drawn(&previews, 0, Drawing::Halves, 0);
        let reading = drawn(&previews, 1, Drawing::Halves, 0);

        assert!(row(&all, 0).starts_with("#1 ▀"), "{}", row(&all, 0));
        assert!(row(&all, 0).contains("  #2 ▀"), "{}", row(&all, 0));
        assert!(row(&some, 0).starts_with("+1 #2 ▀"), "{}", row(&some, 0));
        assert!(row(&some, 0).contains("  #3 ▀"), "{}", row(&some, 0));
        assert!(
            row(&reading, 0).starts_with("+2 #3 ▀"),
            "{}",
            row(&reading, 0)
        );
    }

    /// Two pictures of 24 columns, three more each for their number and two
    /// between them: 56, and not a column less.
    #[test]
    fn pictures_that_fill_the_shelf_to_its_last_column_are_all_drawn() {
        let picture = red();
        let two = [1, 2].map(|number| preview(number, &picture, None));
        let left_out = |columns| {
            let none = Reading { count: 0, next: 3 };
            Shelf::of(&two, none, (columns, 6), Drawing::Halves, &deep())
                .expect("a shelf")
                .left_out
        };

        assert_eq!(left_out(56), 0);
        assert_eq!(left_out(55), 1);
    }

    /// It is sent with the prompt, so it is not missing from what stands for
    /// that, and nothing about it moves once it is read.
    #[test]
    fn an_image_with_no_picture_is_a_numbered_tile_that_stands_still() {
        let gif = [Preview {
            number: 2,
            picture: None,
            age: Some(Duration::ZERO),
        }];
        let at = |millis| drawn(&gif, 0, Drawing::Halves, millis);

        assert_eq!(row(&at(0), 0).trim(), format!("#2 {}", "▀".repeat(18)));
        assert_eq!(at(0), at(300));
    }

    #[test]
    fn a_tile_leaves_the_room_the_number_its_image_is_given_takes() {
        let starts = |next| {
            let reading = Reading { count: 1, next };
            let shelf =
                Shelf::of(&[], reading, (60, 6), Drawing::Halves, &deep()).expect("a shelf");
            shelf.tiles[0].label.len()
        };

        assert_eq!(starts(9), "#9 ".len());
        assert_eq!(starts(10), "#10 ".len());
    }

    #[test]
    fn there_is_no_shelf_with_nothing_on_it_or_in_the_sixteen_names() {
        let picture = red();
        let one = [preview(1, &picture, None)];
        let of = |previews: &[Preview<'_>], count, depth| {
            let theme = Theme::default().at(depth);
            let reading = Reading { count, next: 1 };
            Shelf::of(previews, reading, (60, 6), Drawing::Halves, &theme).is_some()
        };

        assert!(of(&one, 0, Depth::TrueColour));
        assert!(!of(&[], 0, Depth::TrueColour));
        assert!(!of(&one, 1, Depth::Sixteen));
    }

    #[test]
    fn the_shelf_takes_a_quarter_of_the_pane_and_never_more_than_six_rows() {
        assert_eq!(room_in(12), 3);
        assert_eq!(room_in(20), 5, "the smallest window the shell draws in");
        assert_eq!(room_in(60), 6);
    }
}
