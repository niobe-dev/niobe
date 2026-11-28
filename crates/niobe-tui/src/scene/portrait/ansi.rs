// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A cell of the portrait in the sixteen names, shaded as ANSI art shaded:
//! two pixels, one above the other, drawn as the cell of [`SHADES`] that
//! comes nearest them — a blank, a shade `░▒▓` or a half block — in an ink
//! and a paper of the sixteen.
//!
//! A shade mixes only two colours next to each other on one of the
//! [`RAMPS`] — black to brown to light yellow to white, black to green to
//! gray, and the rest — since a shade of two far hues, a red dotted over a
//! green, reads as noise rather than as the colour between them. A half
//! block mixes nothing, so it may set any two of the sixteen one above the
//! other, which is what draws an edge, the frame's among them, sharp.
//!
//! Nearness is measured in Oklab, where a distance reads as about as far
//! apart to the eye wherever it is, and a shade's colour is its ink and
//! paper mixed in linear light by how much of the cell each covers, as the
//! eye mixes the dots.

use std::sync::OnceLock;

use ratatui::style::Color;

use super::super::rgb;
use crate::theme::cga;

/// The sixteen names the portrait is shaded in: its browns, greens and
/// grays, and never the pane's blue.
const INKS: [Color; 10] = [
    Color::Black,
    Color::DarkGray,
    Color::Gray,
    Color::White,
    Color::Red,
    Color::Yellow,
    Color::LightYellow,
    Color::Green,
    Color::Cyan,
    Color::LightRed,
];

/// The runs of the sixteen a shade may mix two neighbours of. `Yellow` is
/// CGA's brown.
const RAMPS: [&[Color]; 6] = [
    &[Color::Black, Color::DarkGray, Color::Gray, Color::White],
    &[
        Color::Black,
        Color::Yellow,
        Color::LightYellow,
        Color::White,
    ],
    &[Color::DarkGray, Color::Yellow, Color::Gray],
    &[Color::Black, Color::Red, Color::Yellow],
    &[Color::Black, Color::Green, Color::Gray],
    &[Color::DarkGray, Color::Green, Color::LightYellow],
];

/// The glyphs a mix of two is drawn with, and how much of the cell's top
/// and bottom half the ink covers in each.
const MIXES: [(char, f32, f32); 5] = [
    ('░', 0.25, 0.25),
    ('▒', 0.5, 0.5),
    ('▓', 0.75, 0.75),
    ('▀', 1.0, 0.0),
    ('▄', 0.0, 1.0),
];

/// A colour in Oklab.
type Lab = [f32; 3];

/// One cell the sixteen can draw: its glyph, ink and paper, and the colour
/// it reads as in its top half and its bottom half.
struct Shade {
    glyph: char,
    ink: Color,
    paper: Color,
    top: Lab,
    bottom: Lab,
}

/// The cell that draws `top` over `bottom` nearest: its glyph, its ink and
/// its paper.
pub(super) fn cell(top: (u8, u8, u8), bottom: (u8, u8, u8)) -> (char, Color, Color) {
    let (top, bottom) = (lab(linear(top)), lab(linear(bottom)));
    let nearest = shades()
        .iter()
        .map(|shade| (apart(shade.top, top) + apart(shade.bottom, bottom), shade))
        .fold(
            None,
            |best: Option<(f32, &Shade)>, (distance, shade)| match best {
                Some((least, _)) if least <= distance => best,
                _ => Some((distance, shade)),
            },
        );
    match nearest {
        Some((_, shade)) => (shade.glyph, shade.ink, shade.paper),
        None => (' ', Color::Black, Color::Black),
    }
}

/// Every cell the sixteen can draw the portrait with, worked out once.
fn shades() -> &'static [Shade] {
    static SHADES: OnceLock<Vec<Shade>> = OnceLock::new();
    SHADES.get_or_init(every_shade)
}

fn every_shade() -> Vec<Shade> {
    let mut shades: Vec<Shade> = INKS
        .iter()
        .map(|&colour| {
            let at = lab(linear(value(colour)));
            Shade {
                glyph: ' ',
                ink: colour,
                paper: colour,
                top: at,
                bottom: at,
            }
        })
        .collect();
    let neighbours: Vec<(Color, Color)> = RAMPS
        .iter()
        .flat_map(|ramp| ramp.windows(2))
        .filter_map(|pair| match pair {
            [one, other] => Some([(*one, *other), (*other, *one)]),
            _ => None,
        })
        .flatten()
        .collect();
    for &(ink, paper) in &neighbours {
        for (glyph, over_top, over_bottom) in MIXES {
            shades.push(Shade {
                glyph,
                ink,
                paper,
                top: mixed(ink, paper, over_top),
                bottom: mixed(ink, paper, over_bottom),
            });
        }
    }
    for &ink in &INKS {
        for &paper in &INKS {
            if ink != paper && !neighbours.contains(&(ink, paper)) {
                shades.push(Shade {
                    glyph: '▀',
                    ink,
                    paper,
                    top: mixed(ink, paper, 1.0),
                    bottom: mixed(ink, paper, 0.0),
                });
            }
        }
    }
    shades
}

/// `ink` covering `share` of a stretch of `paper`, as the eye mixes them.
fn mixed(ink: Color, paper: Color, share: f32) -> Lab {
    let (ink, paper) = (linear(value(ink)), linear(value(paper)));
    lab([0, 1, 2].map(|at| ink[at] * share + paper[at] * (1.0 - share)))
}

/// The value CGA draws one of the sixteen in.
fn value(colour: Color) -> (u8, u8, u8) {
    rgb(cga(colour)).unwrap_or_default()
}

/// The square of how far apart two colours are.
fn apart(one: Lab, other: Lab) -> f32 {
    (0..3).map(|at| (one[at] - other[at]).powi(2)).sum()
}

/// A colour's red, green and blue as light, undoing sRGB's curve.
fn linear((r, g, b): (u8, u8, u8)) -> [f32; 3] {
    [r, g, b].map(|channel| {
        let c = f32::from(channel) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
}

/// A colour given as light in Oklab, by Björn Ottosson's matrices.
fn lab([r, g, b]: [f32; 3]) -> Lab {
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One of the sixteen asked for is drawn as itself, whole: a blank on
    /// that paper.
    #[test]
    fn a_colour_of_the_sixteen_is_drawn_as_itself() {
        for colour in INKS {
            let (glyph, _, paper) = cell(value(colour), value(colour));
            assert_eq!((glyph, paper), (' ', colour), "{colour:?}");
        }
    }

    /// Two of the sixteen one above the other are drawn as a half block,
    /// sharp, even where they are on no ramp together.
    #[test]
    fn two_of_the_sixteen_one_above_the_other_are_a_sharp_edge() {
        let (top, bottom) = (Color::LightYellow, Color::Black);
        let drawn = cell(value(top), value(bottom));
        assert!(
            drawn == ('▀', top, bottom) || drawn == ('▄', bottom, top),
            "{drawn:?}"
        );
    }

    /// A colour between two neighbours on a ramp is shaded with the two of
    /// them: halfway from black to dark gray is a half shade of the two.
    #[test]
    fn a_colour_between_two_neighbours_is_shaded_with_them() {
        let between = (60, 60, 60);
        let (glyph, ink, paper) = cell(between, between);
        assert!(['░', '▒', '▓'].contains(&glyph), "{glyph:?}");
        let pair = [ink, paper];
        assert!(
            pair.contains(&Color::Black) && pair.contains(&Color::DarkGray),
            "{pair:?}"
        );
    }

    /// No shade mixes two colours that are on no ramp side by side.
    #[test]
    fn no_shade_mixes_two_far_hues() {
        for shade in shades() {
            if ['░', '▒', '▓'].contains(&shade.glyph) {
                let side_by_side = RAMPS.iter().any(|ramp| {
                    ramp.windows(2).any(|pair| {
                        pair == [shade.ink, shade.paper] || pair == [shade.paper, shade.ink]
                    })
                });
                assert!(side_by_side, "{:?} on {:?}", shade.ink, shade.paper);
            }
        }
    }
}
