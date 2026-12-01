// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The portrait `classic` shows in the session pane before anything has
//! happened in it: Leonardo's Lisa Gherardini, her head and shoulders, in
//! a gilt frame hung on the pane's own blue.
//!
//! Every cell of it is two pixels, one above the other, since a cell is
//! about twice as tall as it is wide and two pixels to a cell are square.
//! On a terminal that draws 24-bit colour each cell is an upper half block,
//! its ink the top pixel and its paper the bottom one. In the sixteen names
//! each is the blank, shade or half block of two of them that comes nearest
//! the pair ([`ansi`]), as ANSI art shaded.
//!
//! The painting is held at one size ([`painting`]) and drawn at whatever
//! size the pane gives it: each pixel the average of the stretch of the
//! painting under it, then sharpened a little, since an average softens
//! her eyes and mouth to nothing at the size a pane draws them. It hangs as
//! large as the pane allows, a cell of the pane clear round its frame,
//! centred; where something is laid over the pane's corner — the greeting,
//! and the row under it saying no backend is attached — it hangs beside
//! that or under it, whichever leaves it larger. The frame is three pixels
//! deep, gilt, lit from the top left: a light outer edge along the top and
//! the left, a shadowed one along the bottom and the right, and a lip
//! inside it lit the other way, as a moulding is.
//!
//! A glint of light crosses it from the top-left corner to the bottom-right
//! and comes round again, as on a varnished panel behind glass: in 24-bit
//! colour it lays white over the pixels it passes, most at its middle; in
//! the sixteen names, only its middle draws a cell's ink and paper in
//! their bright counterparts. The glyphs stay where they are.

mod ansi;
mod painting;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use super::{blend, key, lighter, rgb};
use crate::theme::Theme;

/// How long a glint takes to come round the portrait, in milliseconds.
const GLINT_ROUND: u64 = 12_000;

/// How far either side of its middle the glint reaches, as a share of the
/// way across the portrait from corner to corner.
const GLINT_REACH: f64 = 0.12;

/// How much white the glint lays over a pixel at its middle, in hundredths.
const GLINT_PEAK: f64 = 40.0;

/// The share of its peak past which the glint lights a cell in the sixteen
/// names: its middle, a few cells wide.
const GLINT_CORE: f64 = 0.8;

/// How many pixels deep the frame is on every side.
const FRAME: usize = 3;

/// The fewest rows of pixels the painting is hung at: fewer show nothing
/// of her.
const FEWEST_DOWN: usize = 6;

/// How much of what a pixel differs from its neighbours' average is added
/// to it again, in hundredths, to sharpen what averaging softened.
const SHARPEN: f32 = 70.0;

/// The least a pixel must differ from its neighbours' average, on any of
/// red, green and blue, to be sharpened: less is the painting's own grain.
const SHARPEN_FROM: f32 = 2.0;

/// The gilt's light, body and shadow.
type Gilt = [(u8, u8, u8); 3];

/// The gilt on a terminal that draws 24-bit colour.
const GILT: Gilt = [(255, 224, 120), (201, 160, 52), (140, 100, 24)];

/// The gilt in the sixteen names, as CGA draws them — light yellow, brown
/// and black — so each of its pixels is drawn as one of them exactly.
const GILT_NAMED: Gilt = [(255, 255, 85), (170, 85, 0), (0, 0, 0)];

/// Draws the portrait into `area` of `buffer`, as it stands `millis` after
/// the origin, from `seed`, kept out of `over`.
pub(super) fn draw(
    buffer: &mut Buffer,
    area: Rect,
    millis: u64,
    seed: u64,
    theme: &Theme,
    over: Rect,
) {
    let Some(hung) = hang(area, over) else {
        return;
    };
    let deep = rgb(theme.pane_bg).is_some();
    let canvas = Canvas::framed(&hung, if deep { GILT } else { GILT_NAMED });
    let glint = Glint::at(&canvas, millis, seed);
    let frame = hung.frame;
    for (row, y) in (frame.top()..frame.bottom()).enumerate() {
        for (column, x) in (frame.left()..frame.right()).enumerate() {
            let (glyph, ink, paper) = if deep {
                deep_cell(&canvas, &glint, column, row)
            } else {
                named_cell(&canvas, &glint, column, row)
            };
            buffer[(x, y)].set_char(glyph).set_fg(ink).set_bg(paper);
        }
    }
}

/// Cell `(column, row)` of the canvas in 24-bit colour: an upper half block,
/// its top pixel the ink and its bottom one the paper, as the glint leaves
/// them; a blank on the paper where the two are one colour, since a glyph
/// in its own paper's colour is one nobody can see. The glyph is chosen
/// before the glint, which whitens the two pixels by different amounts and
/// so could round two apart into one, or one into two: where it rounds two
/// into one, the cell is drawn without it.
fn deep_cell(canvas: &Canvas, glint: &Glint, column: usize, row: usize) -> (char, Color, Color) {
    let (top, bottom) = (canvas.at(column, 2 * row), canvas.at(column, 2 * row + 1));
    let paper = glint.whiten(bottom, column, 2 * row + 1);
    if top == bottom {
        return (' ', paper, paper);
    }
    let ink = glint.whiten(top, column, 2 * row);
    if ink == paper {
        let unlit = |(r, g, b): (u8, u8, u8)| Color::Rgb(r, g, b);
        return ('▀', unlit(top), unlit(bottom));
    }
    ('▀', ink, paper)
}

/// Cell `(column, row)` of the canvas in the sixteen names, as [`ansi`]
/// shades it, its ink and paper in their bright counterparts in the glint's
/// core — but where the two would brighten into one, as brown and light
/// yellow do, which would leave the glyph drawn in its paper's colour.
fn named_cell(canvas: &Canvas, glint: &Glint, column: usize, row: usize) -> (char, Color, Color) {
    let (top, bottom) = (canvas.at(column, 2 * row), canvas.at(column, 2 * row + 1));
    let (glyph, ink, paper) = ansi::cell(top, bottom);
    let (lit_ink, lit_paper) = (lighter(ink), lighter(paper));
    if glint.lights(column, 2 * row) && (ink == paper || lit_ink != lit_paper) {
        (glyph, lit_ink, lit_paper)
    } else {
        (glyph, ink, paper)
    }
}

/// Where the portrait hangs, and the painting's size inside its frame.
struct Hung {
    /// The cells the frame and the painting take.
    frame: Rect,
    /// How many pixels across the painting is drawn, inside the frame.
    across: usize,
    /// How many pixels down it is drawn: always even, so its rows and the
    /// frame's fill whole cells.
    down: usize,
}

/// Where the framed portrait hangs in `area` with `over` left clear: in the
/// whole of it where nothing is laid over it, and otherwise beside or under
/// what is, whichever leaves it larger. `None` where it fits nowhere.
fn hang(area: Rect, over: Rect) -> Option<Hung> {
    let over = over.intersection(area);
    if over.is_empty() {
        return framed(area);
    }
    let beside = Rect {
        x: over.right(),
        y: area.y,
        width: area.right() - over.right(),
        height: area.height,
    };
    let under = Rect {
        x: area.x,
        y: over.bottom(),
        width: area.width,
        height: area.bottom() - over.bottom(),
    };
    match (framed(beside), framed(under)) {
        (Some(one), Some(other)) if other.frame.height > one.frame.height => Some(other),
        (Some(one), _) => Some(one),
        (None, other) => other,
    }
}

/// The framed portrait as large as `room` holds it with a cell of the room
/// clear all round, centred in it; `None` where the painting would be fewer
/// than [`FEWEST_DOWN`] pixels down.
fn framed(room: Rect) -> Option<Hung> {
    // A pixel is a column across and half a row down, and the frame is
    // FRAME of them on every side.
    let most_across = usize::from(room.width).checked_sub(2 + 2 * FRAME)?;
    let most_down = (usize::from(room.height).checked_sub(2)? * 2).checked_sub(2 * FRAME)?;
    let across_for =
        |down: usize| (down * painting::WIDTH + painting::HEIGHT / 2) / painting::HEIGHT;
    let down = if across_for(most_down) > most_across {
        most_across * painting::HEIGHT / painting::WIDTH
    } else {
        most_down
    };
    let down = down - down % 2;
    if down < FEWEST_DOWN {
        return None;
    }
    let across = across_for(down).min(most_across);
    // Both are no more than the room's sides, which fit a `u16`.
    let width = u16::try_from(across + 2 * FRAME).ok()?;
    let height = u16::try_from((down + 2 * FRAME) / 2).ok()?;
    Some(Hung {
        frame: Rect {
            x: room.x + (room.width - width) / 2,
            y: room.y + (room.height - height) / 2,
            width,
            height,
        },
        across,
        down,
    })
}

/// The pixels of the frame and the painting inside it, a row at a time
/// from the top.
struct Canvas {
    across: usize,
    down: usize,
    pixels: Vec<(u8, u8, u8)>,
}

impl Canvas {
    /// The painting drawn at `hung`'s size inside a frame of `gilt`.
    fn framed(hung: &Hung, gilt: Gilt) -> Self {
        let painted = sharpened(resampled(hung.across, hung.down), hung.across, hung.down);
        let (across, down) = (hung.across + 2 * FRAME, hung.down + 2 * FRAME);
        let pixels = (0..down)
            .flat_map(|y| (0..across).map(move |x| (x, y)))
            .map(|(x, y)| match moulding(x, y, across, down) {
                Some(tone) => gilt[tone],
                None => painted
                    .get((y - FRAME) * hung.across + x - FRAME)
                    .copied()
                    .unwrap_or_default(),
            })
            .collect();
        Self {
            across,
            down,
            pixels,
        }
    }

    /// The pixel at column `x` of row `y`; black past the canvas's edge,
    /// which nothing reads.
    fn at(&self, x: usize, y: usize) -> (u8, u8, u8) {
        self.pixels
            .get(y * self.across + x)
            .copied()
            .unwrap_or_default()
    }
}

/// Which of the gilt's light (0), body (1) and shadow (2) the frame is at
/// pixel `(x, y)` of a canvas `across` by `down`, or `None` inside it. The
/// outer edge is lit along the top and the left and shadowed along the
/// bottom and the right; the lip two pixels in is lit the other way.
fn moulding(x: usize, y: usize, across: usize, down: usize) -> Option<usize> {
    let (right, bottom) = (across - 1 - x, down - 1 - y);
    let inside = x.min(y).min(right).min(bottom);
    if inside >= FRAME {
        return None;
    }
    let tone = match inside {
        0 if right == 0 || bottom == 0 => 2,
        0 => 0,
        2 if right == 2 || bottom == 2 => 0,
        2 => 2,
        _ => 1,
    };
    Some(tone)
}

/// The painting `across` by `down` pixels: each the average of the stretch
/// of [`painting::ROWS`] under it, every part of a stored pixel it covers
/// counted by how much of it it covers.
fn resampled(across: usize, down: usize) -> Vec<[f32; 3]> {
    let source: Vec<[f32; 3]> = painting::ROWS
        .iter()
        .flat_map(|row| row.bytes())
        .map(|letter| {
            let (r, g, b) = painting::colour(letter).unwrap_or_default();
            [f32::from(r), f32::from(g), f32::from(b)]
        })
        .collect();
    let columns = spans(across, painting::WIDTH);
    let narrowed: Vec<[f32; 3]> = (0..painting::HEIGHT)
        .flat_map(|y| {
            let source = &source;
            columns
                .iter()
                .map(move |span| averaged(span, |x| source.get(y * painting::WIDTH + x)))
        })
        .collect();
    let rows = spans(down, painting::HEIGHT);
    rows.iter()
        .flat_map(|span| {
            let narrowed = &narrowed;
            (0..across).map(move |x| averaged(span, |y| narrowed.get(y * across + x)))
        })
        .collect()
}

/// For each of `cells` laid over `stored` pixels, the stored pixels it
/// covers and how much of it each covers.
fn spans(cells: usize, stored: usize) -> Vec<Vec<(usize, f32)>> {
    let step = stored as f32 / cells.max(1) as f32;
    (0..cells)
        .map(|cell| {
            let (start, end) = (cell as f32 * step, (cell + 1) as f32 * step);
            let first = start.floor() as usize;
            let last = (end.ceil() as usize).min(stored);
            (first..last)
                .map(|at| {
                    let covered = end.min(at as f32 + 1.0) - start.max(at as f32);
                    (at, covered / step)
                })
                .filter(|(_, share)| *share > 0.0)
                .collect()
        })
        .collect()
}

/// The pixels `span` names, read with `pixel`, averaged by their shares.
fn averaged<'a>(span: &[(usize, f32)], pixel: impl Fn(usize) -> Option<&'a [f32; 3]>) -> [f32; 3] {
    span.iter().fold([0.0; 3], |sum, (at, share)| {
        let value = pixel(*at).copied().unwrap_or_default();
        [0, 1, 2].map(|c| sum[c] + value[c] * share)
    })
}

/// `pixels`, `across` by `down`, with what each differs from its
/// neighbours' weighted average by added again at [`SHARPEN`] hundredths,
/// and rounded to whole values.
fn sharpened(pixels: Vec<[f32; 3]>, across: usize, down: usize) -> Vec<(u8, u8, u8)> {
    let at = |x: usize, y: usize| pixels.get(y * across + x).copied().unwrap_or_default();
    let near = |at: usize, by: isize, most: usize| at.saturating_add_signed(by).min(most - 1);
    (0..down)
        .flat_map(|y| (0..across).map(move |x| (x, y)))
        .map(|(x, y)| {
            let mut blur = [0.0; 3];
            for (dy, wy) in [(-1, 1.0), (0, 2.0), (1, 1.0)] {
                for (dx, wx) in [(-1, 1.0), (0, 2.0), (1, 1.0)] {
                    let value = at(near(x, dx, across), near(y, dy, down));
                    blur = [0, 1, 2].map(|c| blur[c] + value[c] * wx * wy / 16.0);
                }
            }
            let value = at(x, y);
            let [r, g, b] = [0, 1, 2].map(|c| {
                let edge = value[c] - blur[c];
                let lifted = if edge.abs() > SHARPEN_FROM {
                    value[c] + edge * SHARPEN / 100.0
                } else {
                    value[c]
                };
                lifted.round().clamp(0.0, 255.0) as u8
            });
            (r, g, b)
        })
        .collect()
}

/// The glint as it stands at one moment: where its middle is on the way
/// from the canvas's top-left corner to its bottom-right.
struct Glint {
    way: f64,
    middle: f64,
}

impl Glint {
    fn at(canvas: &Canvas, millis: u64, seed: u64) -> Self {
        let phase = key(seed, 0x617A, 0) % GLINT_ROUND;
        let into = (millis % GLINT_ROUND + phase) % GLINT_ROUND;
        Self {
            way: (canvas.across + canvas.down) as f64,
            middle: into as f64 / GLINT_ROUND as f64,
        }
    }

    /// How much white the glint lays over pixel `(x, y)`, in hundredths:
    /// none beyond its reach, most at its middle. Pixels are square, so it
    /// crosses at the diagonal as it is seen.
    fn strength(&self, x: usize, y: usize) -> f64 {
        let along = (x + y) as f64 / self.way;
        // Round the way, so that as it leaves one corner it comes in at the
        // other.
        let apart = (along - self.middle).abs();
        let apart = apart.min(1.0 - apart);
        if apart >= GLINT_REACH {
            return 0.0;
        }
        let near = 1.0 - (apart / GLINT_REACH).powi(2);
        near * near * GLINT_PEAK
    }

    /// `pixel` as the glint leaves it at `(x, y)`, as a value.
    fn whiten(&self, pixel: (u8, u8, u8), x: usize, y: usize) -> Color {
        let strength = self.strength(x, y);
        if strength <= 0.0 {
            return Color::Rgb(pixel.0, pixel.1, pixel.2);
        }
        blend((255, 255, 255), pixel, strength.round() as u32)
    }

    /// Whether the cell whose top pixel is `(x, y)` is in the glint's core,
    /// where the sixteen draw it in their bright ones. Only the core: the
    /// sixteen have no shade between a colour and its bright one, so a
    /// band as wide as the glint whitens, lifting her hair from black to
    /// gray, reads as a stripe painted over her rather than as light.
    fn lights(&self, x: usize, y: usize) -> bool {
        self.strength(x, y).max(self.strength(x, y + 1)) > GLINT_PEAK * GLINT_CORE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::theme::{CLASSIC, Depth, cga};

    /// The pane as the scene draws it: cleared to the pane's colour, then
    /// the portrait.
    fn drawn(theme: &Theme, area: Rect, millis: u64, over: Rect) -> Buffer {
        let mut buffer = Buffer::empty(area);
        let clock = std::time::Duration::from_millis(millis);
        super::super::draw(&mut buffer, area, clock, 7, theme, over, None);
        buffer
    }

    /// The cells the frame and the painting inside it take: the smallest
    /// rectangle holding every cell drawn other than as the blank pane.
    fn hung(buffer: &Buffer, theme: &Theme) -> Option<Rect> {
        let area = buffer.area;
        let drawn: Vec<(u16, u16)> = (area.top()..area.bottom())
            .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
            .filter(|at| buffer[*at].symbol() != " " || buffer[*at].bg != theme.pane_bg)
            .collect();
        let left = drawn.iter().map(|at| at.0).min()?;
        let right = drawn.iter().map(|at| at.0).max()?;
        let top = drawn.iter().map(|at| at.1).min()?;
        let bottom = drawn.iter().map(|at| at.1).max()?;
        Some(Rect::new(left, top, right - left + 1, bottom - top + 1))
    }

    /// How light a colour is drawn, a value or one of the sixteen read as
    /// CGA draws it.
    fn lightness(colour: Color) -> u32 {
        let Color::Rgb(r, g, b) = cga(colour) else {
            panic!("{colour:?} has no value");
        };
        299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)
    }

    /// How light a cell is drawn: its ink and paper by the share of the
    /// cell each covers.
    fn cell_lightness(cell: &ratatui::buffer::Cell) -> u32 {
        let ink = match cell.symbol() {
            " " => 0,
            "░" => 25,
            "▒" | "▀" | "▄" => 50,
            "▓" => 75,
            other => panic!("{other:?} is no glyph of the portrait"),
        };
        (lightness(cell.fg) * ink + lightness(cell.bg) * (100 - ink)) / 100
    }

    fn both_depths() -> [Theme; 2] {
        [CLASSIC, CLASSIC.at(Depth::TrueColour)]
    }

    /// Round the frame the pane stays the theme's blue and blank: nothing is
    /// drawn outside the frame.
    #[test]
    fn the_pane_stays_blank_and_blue_round_the_frame() {
        for theme in both_depths() {
            let area = Rect::new(0, 0, 120, 40);
            let buffer = drawn(&theme, area, 4_000, Rect::default());
            let frame = hung(&buffer, &theme).expect("a portrait is hung");
            for y in area.top()..area.bottom() {
                for x in area.left()..area.right() {
                    if frame.contains((x, y).into()) {
                        continue;
                    }
                    let cell = &buffer[(x, y)];
                    assert_eq!(cell.symbol(), " ", "({x}, {y}) {}", theme.name);
                    assert_eq!(cell.bg, theme.pane_bg, "({x}, {y}) {}", theme.name);
                }
            }
        }
    }

    /// On a terminal that draws 24-bit colour every cell of the frame and
    /// the painting is two pixels: an upper half block, the top one its ink
    /// and the bottom one its paper, or a blank on the paper where the two
    /// are one colour; each a value of its own.
    #[test]
    fn in_24_bit_every_cell_is_two_pixels_of_their_own_colour() {
        let theme = CLASSIC.at(Depth::TrueColour);
        let buffer = drawn(&theme, Rect::new(0, 0, 120, 40), 0, Rect::default());
        let frame = hung(&buffer, &theme).expect("a portrait is hung");
        let mut values = std::collections::BTreeSet::new();
        for y in frame.top()..frame.bottom() {
            for x in frame.left()..frame.right() {
                let cell = &buffer[(x, y)];
                match cell.symbol() {
                    "▀" => assert_ne!(cell.fg, cell.bg, "({x}, {y})"),
                    " " => {}
                    other => panic!("({x}, {y}) {other:?}"),
                }
                for colour in [cell.fg, cell.bg] {
                    assert!(matches!(colour, Color::Rgb(..)), "({x}, {y}) {colour:?}");
                    assert_ne!(colour, theme.pane_bg, "({x}, {y})");
                    values.insert(format!("{colour:?}"));
                }
            }
        }
        assert!(values.len() > 200, "{} values", values.len());
    }

    /// In the sixteen names every cell is shaded as ANSI art shades: a
    /// blank, a shade or a half block, in two of the sixteen and never the
    /// pane's blue, and the shades are used.
    #[test]
    fn in_the_sixteen_every_cell_is_shaded_between_two_of_them() {
        let buffer = drawn(&CLASSIC, Rect::new(0, 0, 120, 40), 0, Rect::default());
        let frame = hung(&buffer, &CLASSIC).expect("a portrait is hung");
        let mut glyphs = std::collections::BTreeSet::new();
        for y in frame.top()..frame.bottom() {
            for x in frame.left()..frame.right() {
                let cell = &buffer[(x, y)];
                assert!(
                    [" ", "░", "▒", "▓", "▀", "▄"].contains(&cell.symbol()),
                    "({x}, {y}) {:?}",
                    cell.symbol()
                );
                for colour in [cell.fg, cell.bg] {
                    assert!(!matches!(colour, Color::Rgb(..)), "({x}, {y}) {colour:?}");
                    assert_ne!(colour, Color::Blue, "({x}, {y})");
                }
                glyphs.insert(cell.symbol().to_owned());
            }
        }
        assert!(glyphs.len() >= 4, "{glyphs:?}");
    }

    /// The painting keeps the crop's proportions inside a frame three
    /// pixels deep — three cells across, a cell and a half down — and the
    /// frame is centred with a cell of the pane round it at least.
    #[test]
    fn the_portrait_keeps_its_proportions_inside_a_frame() {
        for (width, height) in [(80, 24), (150, 54), (44, 19), (200, 30)] {
            let area = Rect::new(0, 0, width, height);
            let buffer = drawn(&CLASSIC, area, 0, Rect::default());
            let frame = hung(&buffer, &CLASSIC).expect("a portrait is hung");
            let across = usize::from(frame.width) - 6;
            let down = 2 * usize::from(frame.height) - 6;
            let expected = (down * painting::WIDTH + painting::HEIGHT / 2) / painting::HEIGHT;
            assert!(
                across.abs_diff(expected) <= 1,
                "{across}x{down} at {width}x{height}"
            );
            assert!(frame.left() >= 1 && frame.top() >= 1, "{frame:?}");
            assert!(
                frame.right() < width && frame.bottom() < height,
                "{frame:?}"
            );
            let (left, right) = (frame.left(), width - frame.right());
            assert!(left.abs_diff(right) <= 1, "{frame:?} in {width}");
            let (above, below) = (frame.top(), height - frame.bottom());
            assert!(above.abs_diff(below) <= 1, "{frame:?} in {height}");
        }
    }

    /// The gilt is lit from the top left: its outer edge is lighter along
    /// the top than along the bottom, and down the left than down the right.
    #[test]
    fn the_gilt_is_lit_from_the_top_left() {
        let theme = CLASSIC.at(Depth::TrueColour);
        let buffer = drawn(&theme, Rect::new(0, 0, 80, 24), 0, Rect::default());
        let frame = hung(&buffer, &theme).expect("a portrait is hung");
        let middle = frame.x + frame.width / 2;
        let top = buffer[(middle, frame.top())].fg;
        let bottom = buffer[(middle, frame.bottom() - 1)].bg;
        assert!(lightness(top) > lightness(bottom), "{top:?} {bottom:?}");
        let row = frame.y + frame.height / 2;
        let left = buffer[(frame.left(), row)].fg;
        let right = buffer[(frame.right() - 1, row)].fg;
        assert!(lightness(left) > lightness(right), "{left:?} {right:?}");
    }

    /// It is her: her face, high in the middle of the painting, is drawn
    /// far lighter than her hair beside it, in either depth.
    #[test]
    fn her_face_is_lit_and_her_hair_is_in_shadow() {
        for theme in both_depths() {
            let buffer = drawn(&theme, Rect::new(0, 0, 150, 54), 0, Rect::default());
            let frame = hung(&buffer, &theme).expect("a portrait is hung");
            let inner = frame.inner(ratatui::layout::Margin::new(3, 2));
            let around = |across: f64, down: f64| {
                let x = inner.x + (f64::from(inner.width) * across) as u16;
                let y = inner.y + (f64::from(inner.height) * down) as u16;
                let cells = [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)];
                cells
                    .iter()
                    .map(|at| cell_lightness(&buffer[*at]))
                    .sum::<u32>()
                    / 4
            };
            let (face, hair) = (around(0.4, 0.4), around(0.68, 0.42));
            assert!(
                face > hair + 60_000,
                "{}: face {face}, hair {hair}",
                theme.name
            );
        }
    }

    /// The greeting is laid over the pane's top-left corner, so the portrait
    /// hangs where nothing will cover it: beside the greeting where the pane
    /// is wide, under it where it is narrow.
    #[test]
    fn the_portrait_hangs_clear_of_what_is_laid_over_it() {
        let over = Rect::new(0, 0, 46, 7);
        for (width, height) in [(80, 24), (150, 54), (46, 30), (120, 12)] {
            let area = Rect::new(0, 0, width, height);
            let buffer = drawn(&CLASSIC, area, 0, over);
            let frame = hung(&buffer, &CLASSIC).expect("a portrait is hung");
            assert!(
                frame.intersection(over).is_empty(),
                "{frame:?} at {width}x{height}"
            );
            let alone = hung(&drawn(&CLASSIC, area, 0, Rect::default()), &CLASSIC).expect("hung");
            assert!(frame.height * 2 >= alone.height, "{frame:?} for {alone:?}");
        }
    }

    /// Nothing is covered where nothing is laid over the pane: the portrait
    /// is centred in the whole of it, as tall as a cell clear above and
    /// below leaves it.
    #[test]
    fn with_nothing_laid_over_it_the_portrait_is_as_large_as_the_pane_allows() {
        let area = Rect::new(0, 0, 150, 54);
        let frame = hung(&drawn(&CLASSIC, area, 0, Rect::default()), &CLASSIC).expect("hung");
        assert_eq!(frame.height, 52, "{frame:?}");
    }

    /// A glint of light crosses the portrait and the frame, and comes round
    /// again: it changes the colours and never a glyph, and one round of it
    /// later the portrait is as it was.
    #[test]
    fn a_glint_crosses_the_portrait_and_comes_round_again() {
        for theme in both_depths() {
            let area = Rect::new(0, 0, 80, 24);
            let first = drawn(&theme, area, 1_000, Rect::default());
            let later = drawn(&theme, area, 1_000 + GLINT_ROUND / 3, Rect::default());
            let round = drawn(&theme, area, 1_000 + GLINT_ROUND, Rect::default());
            assert_eq!(first, round, "{}", theme.name);
            assert_ne!(first, later, "{}", theme.name);
            for (one, other) in first.content().iter().zip(later.content()) {
                assert_eq!(one.symbol(), other.symbol());
            }
        }
    }

    /// A pane too small to hang a frame and a painting in, or a pane all of
    /// which is covered, is left blank.
    #[test]
    fn a_pane_with_no_room_for_the_portrait_is_left_blank() {
        for (area, over) in [
            (Rect::new(0, 0, 6, 5), Rect::default()),
            (Rect::new(0, 0, 40, 3), Rect::default()),
            (Rect::new(0, 0, 40, 7), Rect::default()),
            (Rect::new(0, 0, 40, 20), Rect::new(0, 0, 40, 20)),
        ] {
            for theme in both_depths() {
                let buffer = drawn(&theme, area, 0, over);
                assert_eq!(hung(&buffer, &theme), None, "{area:?}");
            }
        }
    }

    /// Every row of the painting is as wide as the painting, and every
    /// letter in it names a colour of its palette.
    #[test]
    fn every_pixel_of_the_painting_names_a_colour_of_its_palette() {
        assert_eq!(painting::ROWS.len(), painting::HEIGHT);
        for (y, row) in painting::ROWS.iter().enumerate() {
            assert_eq!(row.len(), painting::WIDTH, "row {y}");
            for letter in row.bytes() {
                assert!(painting::colour(letter).is_some(), "{letter} in row {y}");
            }
        }
        assert_eq!(painting::colour(b'-'), None);
    }

    /// No cell is a glyph drawn in its own paper's colour, which nobody
    /// could see: not where the two pixels of a cell are one colour, and
    /// not at any moment of the glint's round, in either depth.
    #[test]
    fn no_glyph_is_drawn_in_its_own_papers_colour_as_the_glint_crosses() {
        for theme in both_depths() {
            let area = Rect::new(0, 0, 80, 24);
            for step in 0..24 {
                let millis = GLINT_ROUND * step / 24;
                let buffer = drawn(&theme, area, millis, Rect::default());
                for cell in buffer.content() {
                    if cell.symbol() != " " {
                        assert_ne!(cell.fg, cell.bg, "{} at {millis}", theme.name);
                    }
                }
            }
        }
    }
}
