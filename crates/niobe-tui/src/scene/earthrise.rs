// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The view `hal` shows in the session pane before anything has happened in
//! it: the Earth rising over the Moon's horizon into black space. The Sun is
//! off to the left, so half of the Earth is in daylight — blue ocean, land,
//! white cloud and ice, a thin bright rim of air — and half is night, where
//! the lights of its cities show. The Earth turns slowly and its clouds drift
//! faster than its land. Below, the Moon's grey ground runs to a gently
//! curved horizon, pitted with craters that grow as they come nearer, lit
//! from the same side. The stars stand still, a few of them twinkling. The
//! Earth takes three minutes to rise to its height and as long to set again
//! behind the horizon.
//!
//! A pixel is half a terminal cell, the upper or lower half block. Each is
//! worked out from where it is, the seed and the moment: on the Earth, from
//! the point of a turning sphere it shows and how the Sun falls on it; on the
//! Moon, from noise scaled by how near the ground is. In 24-bit colour the
//! colours are mixed; in the sixteen names each pixel takes the one name
//! that says what it shows.
//!
//! Everything is drawn in the theme's own colours: the ocean and the air
//! from the colour code is drawn in, the land from the added lines' and the
//! warning's, the clouds and the stars from the titles' and the body text's,
//! the Moon from the secondary text's.

use std::f32::consts::TAU;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::{as_f32, channels, key, lerp, lit, rgb, share, unit, value};
use crate::theme::Theme;

/// How long the Earth takes to rise to its height, and as long again to set,
/// in milliseconds.
const RISE: u64 = 180_000;

/// How long the Earth takes to turn once, in milliseconds: far faster than a
/// day, so that a pane left open sees its land go round.
const TURN: u64 = 240_000;

/// How long the clouds take to go round once, faster than the land under
/// them.
const CLOUDS: u64 = 150_000;

/// Where the Moon's horizon stands at the middle of the pane, as a share of
/// its height from the top.
const HORIZON: f32 = 0.7;

/// The way the Sun's light comes from: the left, a little above and in
/// front, as a unit vector across, down and toward the viewer.
const SUN: [f32; 3] = [-0.83, -0.22, 0.51];

/// What a pixel shows, before it is coloured.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// Black space, or a star in it as bright as the share says.
    Space(f32),
    /// The faint glow of the air just beyond the Earth's lit edge.
    Halo(f32),
    /// The Earth: what its surface is there and how much daylight falls on
    /// it, from nothing on the night side to one facing the Sun.
    Earth(Surface, f32),
    /// The Moon's ground, as bright as the share says.
    Ground(f32),
}

/// What the Earth's surface is at a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Surface {
    Ocean,
    Land,
    Cloud,
    Ice,
    /// The air at the Earth's edge, seen edge on.
    Rim,
    /// A city's light on the night side.
    City,
}

/// Everything about the frame that does not depend on the pixel.
struct Frame {
    width: i64,
    height: i64,
    seed: u64,
    /// The Earth's middle, in pixels, and its radius.
    earth: (f32, f32, f32),
    /// How far the land and the clouds have turned, as angles.
    turn: (f32, f32),
    millis: u64,
}

/// `x` eased in and out between nothing and one.
fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

impl Frame {
    fn new(width: i64, height: i64, millis: u64, seed: u64) -> Self {
        let (w, h) = (as_f32(width), as_f32(height));
        let radius = (w.min(h) * 0.28).clamp(3.0, 48.0);
        // Right of the middle, clear of the greeting in the pane's top left.
        let x = w * 0.66;
        let horizon = horizon_at(w, h, x);
        let below = horizon + radius * 1.1;
        let high = (h * 0.3).min(horizon - radius * 1.2);
        // Up for half the cycle and down for the other, eased at either end.
        let cycle = RISE * 2;
        let at = share(
            millis.wrapping_add(key(seed, 0xEA27, 0) % cycle) % cycle,
            cycle,
        );
        let up = smooth(1.0 - (at * 2.0 - 1.0).abs());
        let y = below + (high - below) * up;
        let turn = |every: u64, salt: u64| {
            share(
                millis.wrapping_add(key(seed, salt, 0) % every) % every,
                every,
            ) * TAU
        };
        Self {
            width,
            height,
            seed,
            earth: (x, y, radius),
            turn: (turn(TURN, 0x7E2A), turn(CLOUDS, 0xC10D)),
            millis,
        }
    }

    /// What the pixel at column `x`, pixel row `y` shows: the Moon in front,
    /// then the Earth, its halo, and space.
    fn kind(&self, x: i64, y: i64) -> Kind {
        let (w, h) = (as_f32(self.width), as_f32(self.height));
        let (px, py) = (as_f32(x) + 0.5, as_f32(y) + 0.5);
        let horizon = horizon_at(w, h, px);
        if py >= horizon {
            return Kind::Ground(self.ground(px, py, horizon));
        }
        let (cx, cy, radius) = self.earth;
        let (nx, ny) = ((px - cx) / radius, (py - cy) / radius);
        let far = nx * nx + ny * ny;
        if far <= 1.0 {
            return self.earth_at(nx, ny, far);
        }
        let edge = far.sqrt() - 1.0;
        let facing = -(nx * SUN[0] + ny * SUN[1]) / far.sqrt();
        if edge < 0.12 && facing < -0.1 {
            return Kind::Halo((1.0 - edge / 0.12) * (-facing).min(1.0));
        }
        Kind::Space(self.star(x, y))
    }

    /// The Earth at a point of its disc, `nx` and `ny` across and down from
    /// its middle in radii, `far` the square of how far out.
    fn earth_at(&self, nx: f32, ny: f32, far: f32) -> Kind {
        let nz = (1.0 - far).max(0.0).sqrt();
        let light = nx * SUN[0] + ny * SUN[1] + nz * SUN[2];
        let day = smooth((light + 0.08) / 0.3);
        // The air is seen edge on near the rim, and glows there in daylight.
        if far > 0.86 && day > 0.2 {
            return Kind::Earth(Surface::Rim, day);
        }
        let (land_turn, cloud_turn) = self.turn;
        let ground = turned([nx, ny, nz], land_turn);
        let sky = turned([nx, ny, nz], cloud_turn);
        if ground[1].abs() > 0.88 {
            return Kind::Earth(Surface::Ice, day);
        }
        let cloud = fbm(
            self.seed ^ 0xC10D,
            [sky[0] * 3.2, sky[1] * 6.0, sky[2] * 3.2],
        );
        if cloud > 0.58 && day > 0.0 {
            return Kind::Earth(Surface::Cloud, day);
        }
        let land = fbm(
            self.seed ^ 0x1A4D,
            [ground[0] * 2.1, ground[1] * 2.1, ground[2] * 2.1],
        ) > 0.53;
        if land && day < 0.05 {
            let n = index_of(ground);
            if key(self.seed, 0xC17E, n).is_multiple_of(13) {
                return Kind::Earth(Surface::City, 0.0);
            }
        }
        let surface = if land { Surface::Land } else { Surface::Ocean };
        Kind::Earth(surface, day)
    }

    /// How bright the Moon's ground is at a point below the horizon:
    /// darker where a crater's floor is, lighter on the rim it raises,
    /// the craters larger the nearer the ground, and the whole brighter
    /// toward the Sun's side and toward the horizon, where the light grazes.
    fn ground(&self, px: f32, py: f32, horizon: f32) -> f32 {
        let depth = ((py - horizon) / (as_f32(self.height) - horizon).max(1.0)).clamp(0.0, 1.0);
        // Seen at a low angle, a round crater is a flattened ellipse, the
        // flatter the further off.
        let scale = 0.16 / (0.2 + depth * 0.8);
        let squash = 0.75 + depth * 0.25;
        let n = noise2(self.seed ^ 0x300, px * scale * squash, py * scale * 1.6)
            + 0.4 * noise2(self.seed ^ 0x301, px * scale * 2.5, py * scale * 4.0);
        let crater = match n / 1.4 {
            n if n < 0.3 => -0.26,
            n if n < 0.35 => 0.2,
            _ => 0.0,
        };
        let side = 1.0 - px / as_f32(self.width) * 0.35;
        let graze = 1.0 - depth * 0.45;
        ((0.55 + crater) * side * graze).clamp(0.05, 1.0)
    }

    /// How bright a star is at a pixel of space, or nothing: one in eighty
    /// pixels or so, a few of them bright. A star stays where it is; one in
    /// four of them twinkles, dimming for a moment now and then, so the sky
    /// is alive while the Earth is below the horizon.
    fn star(&self, x: i64, y: i64) -> f32 {
        let n = index(x).wrapping_mul(0x1_0003).wrapping_add(index(y));
        let bright = match key(self.seed, 0x57A2, n) % 1_000 {
            0..=2 => 1.0,
            3..=6 => 0.6,
            7..=12 => 0.3,
            _ => return 0.0,
        };
        let twinkles = key(self.seed, 0x7171, n).is_multiple_of(4);
        let dim = key(self.seed, 0x7172, n ^ (self.millis / 450)).is_multiple_of(3);
        match twinkles && dim {
            true => bright * 0.45,
            false => bright,
        }
    }
}

/// Where the Moon's horizon stands at pixel column `x`, on a pane `w` wide
/// and `h` tall: highest in the middle and falling gently toward either
/// edge, as the limb of a body far larger than the view.
fn horizon_at(w: f32, h: f32, x: f32) -> f32 {
    let off = x - w / 2.0;
    h * HORIZON + off * off / (w * 4.4).max(1.0)
}

/// A point on the unit sphere turned about its upright axis by `angle`.
fn turned([x, y, z]: [f32; 3], angle: f32) -> [f32; 3] {
    let (sin, cos) = angle.sin_cos();
    [x * cos + z * sin, y, z * cos - x * sin]
}

/// A key for a point of the Earth's turned surface, so a city's light stays
/// on the land it stands on as the Earth turns.
fn index_of([x, y, z]: [f32; 3]) -> u64 {
    let cell = |v: f32| index(super::as_i64(v * 40.0) + 64);
    cell(x).wrapping_mul(0x1_0001) ^ cell(y).wrapping_mul(0x101) ^ cell(z)
}

/// `n` as an index for a key.
fn index(n: i64) -> u64 {
    u64::try_from(n.max(0)).unwrap_or(0)
}

/// The noise at a corner of the lattice, from nothing to one.
fn corner(seed: u64, x: i64, y: i64, z: i64) -> f32 {
    let n = index(x + 4_096)
        .wrapping_mul(0x9E37_79B9)
        .wrapping_add(index(y + 4_096).wrapping_mul(0x85EB_CA6B))
        .wrapping_add(index(z + 4_096));
    unit(seed, 0xA015, n)
}

/// Smooth value noise in three dimensions, from nothing to one.
fn noise3(seed: u64, [x, y, z]: [f32; 3]) -> f32 {
    let (fx, fy, fz) = (x.floor(), y.floor(), z.floor());
    let (ix, iy, iz) = (super::as_i64(fx), super::as_i64(fy), super::as_i64(fz));
    let (tx, ty, tz) = (smooth(x - fx), smooth(y - fy), smooth(z - fz));
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let plane = |dz: i64| {
        let row = |dy: i64| {
            mix(
                corner(seed, ix, iy + dy, iz + dz),
                corner(seed, ix + 1, iy + dy, iz + dz),
                tx,
            )
        };
        mix(row(0), row(1), ty)
    };
    mix(plane(0), plane(1), tz)
}

/// Smooth value noise in two dimensions, from nothing to one.
fn noise2(seed: u64, x: f32, y: f32) -> f32 {
    noise3(seed, [x, y, 0.5])
}

/// Three octaves of [`noise3`], from nothing to one: the shapes of land and
/// cloud, large features with smaller ones on them.
fn fbm(seed: u64, at: [f32; 3]) -> f32 {
    let octave = |n: u64, scale: f32| noise3(seed ^ n, at.map(|v| v * scale));
    (octave(1, 1.0) + octave(2, 2.0) * 0.5 + octave(3, 4.0) * 0.25) / 1.75
}

/// The colours the scene mixes, worked out from the theme once a frame.
struct Ink {
    deep: bool,
    space: [f32; 3],
    star: [f32; 3],
    ocean: [f32; 3],
    land: [f32; 3],
    cloud: [f32; 3],
    air: [f32; 3],
    city: [f32; 3],
    moon: [f32; 3],
    night: [f32; 3],
    theme: Theme,
}

impl Ink {
    fn of(theme: &Theme) -> Self {
        let used = [
            theme.pane_bg,
            theme.code,
            theme.add,
            theme.warn,
            theme.title,
            theme.fg,
            theme.dim,
        ];
        let deep = used.iter().all(|colour| rgb(*colour).is_some());
        let [pane, code, add, warn, title, fg, dim] =
            used.map(|colour| channels(colour).unwrap_or([0.0; 3]));
        Self {
            deep,
            space: pane,
            star: fg,
            ocean: lerp(lerp(pane, code, 0.55), [10.0, 40.0, 120.0], 0.35),
            land: lerp(lerp(add, warn, 0.55), pane, 0.45),
            cloud: title,
            air: lerp(code, title, 0.25),
            city: lerp(warn, title, 0.2),
            moon: dim,
            night: lerp(pane, code, 0.13),
            theme: *theme,
        }
    }

    /// A pixel's colour in 24-bit colour.
    fn deep_colour(&self, kind: Kind) -> [f32; 3] {
        match kind {
            Kind::Space(bright) => lerp(self.space, self.star, bright),
            Kind::Halo(glow) => lit(self.space, self.air, glow * 0.35),
            Kind::Earth(surface, day) => {
                let lit_colour = match surface {
                    Surface::Ocean => self.ocean,
                    Surface::Land => self.land,
                    Surface::Cloud | Surface::Ice => self.cloud,
                    Surface::Rim => self.air,
                    Surface::City => return self.city,
                };
                lerp(self.night, lit_colour, day)
            }
            Kind::Ground(bright) => lerp(self.space, self.moon, bright * 1.2),
        }
    }

    /// A pixel's colour in the sixteen names: the one that says what it
    /// shows.
    fn named_colour(&self, kind: Kind) -> Color {
        let t = &self.theme;
        match kind {
            Kind::Space(bright) if bright > 0.9 => Color::White,
            Kind::Space(bright) if bright > 0.5 => Color::Gray,
            Kind::Space(bright) if bright > 0.0 => Color::DarkGray,
            Kind::Space(_) | Kind::Halo(_) => Color::Black,
            // The night side is black in the sixteen, as space is, so a
            // city's light there would float in space: it is left dark.
            Kind::Earth(Surface::City, _) => Color::Black,
            Kind::Earth(_, day) if day < 0.3 => Color::Black,
            Kind::Earth(Surface::Ocean, _) => Color::Blue,
            Kind::Earth(Surface::Land, day) if day > 0.6 => t.add,
            Kind::Earth(Surface::Land, _) => Color::Green,
            Kind::Earth(Surface::Cloud | Surface::Ice, _) => Color::White,
            Kind::Earth(Surface::Rim, _) => Color::LightBlue,
            Kind::Ground(bright) if bright > 0.66 => Color::Gray,
            Kind::Ground(bright) if bright > 0.2 => Color::DarkGray,
            Kind::Ground(_) => Color::Black,
        }
    }

    fn colour(&self, kind: Kind) -> Color {
        match self.deep {
            true => value(self.deep_colour(kind)),
            false => self.named_colour(kind),
        }
    }
}

/// Draws the Earth rising into `area` of `buffer` as it stands at `millis`,
/// from `seed`, two pixels to a cell.
pub(super) fn draw(buffer: &mut Buffer, area: Rect, millis: u64, seed: u64, theme: &Theme) {
    if area.is_empty() {
        return;
    }
    let (width, rows) = (i64::from(area.width), i64::from(area.height));
    let frame = Frame::new(width, rows * 2, millis, seed);
    let ink = Ink::of(theme);
    for row in 0..rows {
        for column in 0..width {
            let [upper, lower] = [row * 2, row * 2 + 1].map(|y| ink.colour(frame.kind(column, y)));
            let (glyph, style) = match upper == lower {
                true => (' ', Style::new().bg(lower)),
                false => ('▀', Style::new().fg(upper).bg(lower)),
            };
            let (Ok(x), Ok(y)) = (u16::try_from(column), u16::try_from(row)) else {
                continue;
            };
            buffer[(area.x + x, area.y + y)]
                .set_char(glyph)
                .set_style(style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::theme::{Depth, hal};

    fn drawn(theme: &Theme, millis: u64) -> Buffer {
        let area = Rect::new(0, 0, 120, 30);
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, millis, 7, theme);
        buffer
    }

    /// Every pixel of the Earth's disc that shows, by what it shows.
    fn earth(frame: &Frame) -> Vec<Kind> {
        (0..frame.height)
            .flat_map(|y| (0..frame.width).map(move |x| (x, y)))
            .map(|(x, y)| frame.kind(x, y))
            .filter(|kind| matches!(kind, Kind::Earth(..)))
            .collect()
    }

    /// The moment in a cycle the Earth stands highest, from the start of it.
    fn peak(seed: u64) -> u64 {
        (0..RISE * 2)
            .step_by(1_000)
            .min_by(|a, b| {
                let y = |millis| Frame::new(120, 60, millis, seed).earth.1;
                y(*a).total_cmp(&y(*b))
            })
            .expect("moments")
    }

    #[test]
    fn the_earth_rises_clear_of_the_horizon_and_sets_behind_it_again() {
        let top = peak(7);
        let high = Frame::new(120, 60, top, 7);
        let low = Frame::new(120, 60, top + RISE, 7);
        let (x, y, radius) = high.earth;
        assert!(
            y + radius < horizon_at(120.0, 60.0, x),
            "it stands clear at its height"
        );
        assert!(earth(&low).is_empty(), "half a cycle later it has set");
        assert!(earth(&high).len() > earth(&Frame::new(120, 60, top + RISE * 3 / 4, 7)).len());
        assert_eq!(
            high.earth,
            Frame::new(120, 60, top + RISE * 2, 7).earth,
            "and comes round"
        );
    }

    #[test]
    fn the_moon_hides_what_of_the_earth_is_below_its_horizon() {
        let rising = (0..RISE * 2)
            .step_by(1_000)
            .map(|millis| Frame::new(120, 60, millis, 7))
            .find(|frame| {
                let (x, y, _) = frame.earth;
                (y - horizon_at(120.0, 60.0, x)).abs() < 1.0
            })
            .expect("the Earth crosses the horizon");
        let (x, y, _) = rising.earth;
        let below = super::super::as_i64(y) + 2;
        assert!(matches!(
            rising.kind(super::super::as_i64(x), below),
            Kind::Ground(_)
        ));
        assert!(!earth(&rising).is_empty(), "the half above shows");
    }

    /// The Sun is to the left: the Earth's left edge is in daylight and its
    /// right edge in night.
    #[test]
    fn the_half_of_the_earth_toward_the_sun_is_in_daylight() {
        let frame = Frame::new(120, 60, peak(7), 7);
        let day = |nx: f32| match frame.earth_at(nx, 0.0, nx * nx) {
            Kind::Earth(_, day) => day,
            other => panic!("{other:?}"),
        };
        assert!(day(-0.7) > 0.9, "{}", day(-0.7));
        assert!(day(0.8) < 0.05, "{}", day(0.8));
    }

    #[test]
    fn the_earth_turns_and_its_clouds_drift_while_the_stars_stand_still() {
        let top = peak(7);
        let now = Frame::new(120, 60, top, 7);
        let later = Frame::new(120, 60, top + 20_000, 7);
        let (x, y, _) = now.earth;
        let (cx, cy) = (super::super::as_i64(x), super::super::as_i64(y));
        let surface = |frame: &Frame| {
            (-6..=0)
                .flat_map(|dx| (-6..=6).map(move |dy| (cx + dx, cy + dy)))
                .map(|(x, y)| frame.kind(x, y))
                .collect::<Vec<_>>()
        };
        assert_ne!(surface(&now), surface(&later));
        let stars = |frame: &Frame| {
            (0..frame.height)
                .flat_map(|y| (0..frame.width).map(move |x| (x, y)))
                .filter(|(x, y)| frame.star(*x, *y) > 0.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(stars(&now), stars(&later), "the stars keep their places");
    }

    /// The ocean and the air are the theme's code colour, so a theme laid
    /// over `hal` recolours its Earth.
    #[test]
    fn the_earth_is_drawn_in_the_themes_own_colours() {
        let top = peak(7);
        let sixteen = drawn(&hal(), top);
        assert!(
            sixteen
                .content()
                .iter()
                .any(|cell| cell.fg == Color::Blue || cell.bg == Color::Blue)
        );

        let deep = hal().at(Depth::TrueColour);
        let green_seas = deep
            .with_colour("code", Color::Rgb(0, 255, 0))
            .expect("code is a colour a theme file may set");
        let greener = |buffer: &Buffer| {
            buffer
                .content()
                .iter()
                .filter(|cell| match cell.fg {
                    Color::Rgb(r, g, b) => {
                        let (r, g, b) = (u16::from(r), u16::from(g), u16::from(b));
                        g > r + 40 && g > b + 40
                    }
                    _ => false,
                })
                .count()
        };
        assert!(greener(&drawn(&green_seas, top)) > greener(&drawn(&deep, top)) + 20);
    }

    /// The clock is the epoch's milliseconds, or as many as a `u64` holds
    /// where it is further off than that: no moment overflows a phase.
    #[test]
    fn any_moment_the_clock_can_say_is_drawn() {
        for millis in [u64::MAX, u64::MAX - 1, 1 << 63, 1_764_500_000_000] {
            let _ = drawn(&hal(), millis);
            let _ = drawn(&hal().at(Depth::TrueColour), millis);
        }
    }
}
