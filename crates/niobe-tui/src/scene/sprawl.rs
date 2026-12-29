// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The night `nexus` shows in the session pane before anything has happened
//! in it: a city seen from high above, running to the horizon.
//!
//! The ground is a plane seen in perspective. Its streets are a grid laid on
//! that plane, so they run toward the vanishing point one way and cross it
//! the other, lamps along them, roofs between them lot by lot, and they close
//! up toward the horizon until a pixel holds several and the city is a glow.
//! Wide avenues every few blocks carry traffic, headlights coming toward the
//! viewer on one side and tail lights going away on the other, bunching as
//! they near the horizon; a river winds through it all, bridged at the
//! avenues, the city's lights shimmering on it. Lit windows crowd toward the
//! horizon, where the far edge of the city stands as low towers against the
//! smog.
//!
//! Over it stand slab towers, each lit on one face and in shadow on the
//! other, some stepped back near the top or carrying a spire, with lit
//! windows, strips of light along their floors, neon signs hung down their
//! edges and blinking masts. Flare stacks burst into fire, light the smoke
//! round them and leave a plume drifting off; searchlights sweep up from the
//! ground into clouds the city lights from below; an advertising airship
//! drifts across, its ribs and fins lit from beneath, its screen cycling
//! between colour and a ticker, its own searchlights sweeping the haze;
//! flying cars cross between the towers, their tail lights streaking behind
//! them, patrol cars strobing red and blue under a searchlight of their own;
//! and rain falls over all of it, near and far.
//!
//! A pixel is half a terminal cell, the upper or lower half block. Each is
//! worked out from where it is, the seed and the moment: what it shows, and
//! how much smog, cloud, smoke, firelight, searchlight and rain falls on it.
//! What is finer than a pixel — a street far off, a car on it — is drawn by
//! how much of the pixel it covers, so the city does not shimmer as it
//! recedes. In 24-bit colour those are mixed into a value; in the sixteen
//! names each pixel takes the one name that says what dominates it, since
//! the sixteen have no shades between.
//!
//! Everything is drawn in the theme's own colours: the city's lights and the
//! smog from its accent, the searchlights from its agent's colour, the fire
//! from its warning, accent and error colours, the screen and signs from its
//! title and command colours, the towers from its frames.

use std::f32::consts::TAU;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::{as_f32, as_i64, channels, darker, key, lerp, lit, rgb, share, unit, value};
use crate::theme::Theme;

/// Where the horizon lies, as a share of the pane's height from its top:
/// above the middle, since the city is seen from high above.
const HORIZON: f32 = 0.42;

/// How far from the eye the picture is, in pixels: what a pixel under the
/// horizon is worth on the ground. Longer looks down more steeply, so the
/// nearest blocks fill more of the pane.
const FOCAL: f32 = 60.0;

/// How far apart the streets are that run toward the horizon, and those
/// that cross them, on the ground, in the eye's height above it.
const BLOCK: f32 = 0.28;
const BLOCK_DEEP: f32 = 0.5;

/// How many blocks there are from one avenue to the next.
const AVENUE_EVERY: f32 = 4.0;

/// How many avenues there are either side of the middle one.
const AVENUES_ASIDE: f32 = 3.0;

/// How wide a street is, and an avenue, on the ground.
const STREET: f32 = 0.035;
const AVENUE: f32 = 0.08;

/// How far apart the lamps along a street are, on the ground.
const LAMP_GAP: f32 = 0.095;

/// How far apart the cars on an avenue's lane are, how long each is, and how
/// long one takes to go that far, in milliseconds.
const CAR_GAP: f32 = 0.34;
const CAR_LENGTH: f32 = 0.07;
const CAR_PERIOD: u64 = 1_400;

/// How wide the river is on the ground, and how far it winds either side.
const RIVER: f32 = 0.24;
const RIVER_SWING: f32 = 0.8;

/// How long the airship takes to cross the pane and come round again, in
/// milliseconds.
const AIRSHIP_CROSSING: u64 = 75_000;

/// How long a flare stack's burst lasts, in milliseconds.
const BURST: u64 = 1_900;

/// How far a burst's light reaches into the smog, in pixels, for a stack at
/// the nearest.
const GLOW_REACH: f32 = 12.0;

/// How fast a patrol car's strobe changes between red and blue, in
/// milliseconds.
const STROBE: u64 = 180;

/// How long the clouds take to drift a pixel, in milliseconds.
const CLOUD_DRIFT: u64 = 900;

/// What a pixel shows, before the light falling on it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// The sky over the city, smoggier toward the horizon, with as much
    /// cloud in it as the share says.
    Sky(f32),
    /// The far edge of the city: low towers standing against the glow.
    Far,
    /// A roof between the streets, as light as the share says.
    Roof(f32),
    /// A street, lit by its lamps as much as the share says: a line where it
    /// is near, a glow where many fall in one pixel.
    Street(f32),
    /// One of the city's lights, as bright as the share says.
    Light(f32),
    /// An avenue's light, with the traffic on it as bright as the share says.
    Avenue(f32),
    /// The river, the city's lights shimmering on it as much as the share
    /// says.
    Water(f32),
    /// A tower's wall, as lit as the share says: its rim, the face toward
    /// the light or the face away.
    Wall(f32),
    /// A tower's lit window.
    Window(Tint),
    /// A light blinking on a tower's mast.
    Mast,
    /// A flare stack's chimney.
    Stack,
    /// A stack's fire, as hot as the share says.
    Fire(f32),
    /// The airship's hull, lit from below as the share says.
    Hull(f32),
    /// The airship's tail fins.
    Fin,
    /// The airship's screen, showing the colour its pattern is at.
    Screen(Tint),
    /// A light on the airship or a car: white ahead, red behind.
    Lamp(Lamp),
    /// A car's body.
    Car,
    /// The streak a car's tail light leaves behind it, fading as the share
    /// says.
    Trail(f32),
}

/// What a window, a sign or the airship's screen is lit by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tint {
    /// A lamp, in the theme's accent.
    Lamp,
    /// A screen, in the theme's title colour.
    Screen,
    /// A sign, in the theme's command colour.
    Sign,
    /// Dark: a screen's frame, or a letter of its ticker between strokes.
    Off,
}

/// A small light on something that moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lamp {
    Head,
    Tail,
    Red,
    Blue,
}

/// One pixel: what it shows, and each thing falling on it, from nothing to
/// one.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Sample {
    kind: Kind,
    /// How deep in the smog it is, which grows toward the horizon.
    haze: f32,
    /// The firelight of the stacks' bursts.
    glow: f32,
    /// A searchlight's beam.
    beam: f32,
    /// A streak of rain.
    rain: f32,
    /// A stack's smoke.
    smoke: f32,
}

/// How a tower's top ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Crown {
    /// Flat, a light blinking at its middle.
    Flat,
    /// Stepped back: its top `rows` narrower by `inset` either side.
    Setback { rows: i64, inset: i64 },
    /// A spire `tall` pixels over its middle, a light blinking at its tip.
    Spire { tall: i64 },
}

/// A tower: where it stands, in pixels, the column its lit face ends at, how
/// its top ends, whether its windows run in strips along its floors, the
/// column a sign hangs down, if one does, and its key.
#[derive(Debug, Clone, Copy)]
struct Tower {
    left: i64,
    right: i64,
    top: i64,
    base: i64,
    edge: i64,
    crown: Crown,
    strips: bool,
    sign: Option<i64>,
    key: u64,
}

impl Tower {
    /// The columns it covers at row `y`, where it stands there.
    fn span(&self, y: i64) -> Option<(i64, i64)> {
        if !(self.top..self.base).contains(&y) {
            return None;
        }
        match self.crown {
            Crown::Setback { rows, inset } if y < self.top + rows => {
                Some((self.left + inset, self.right - inset))
            }
            Crown::Flat | Crown::Setback { .. } | Crown::Spire { .. } => {
                Some((self.left, self.right))
            }
        }
    }

    /// The column its spire or mast stands at.
    fn middle(&self) -> i64 {
        (self.left + self.right - 1) / 2
    }
}

/// A flare stack: the column it stands at, the row its chimney ends at and
/// starts from, how large it is for how near it stands, and how much of a
/// burst it is in now, with the share of the burst gone by.
#[derive(Debug, Clone, Copy)]
struct Stack {
    x: i64,
    top: i64,
    base: i64,
    size: f32,
    burst: Option<(f32, f32)>,
    pilot: bool,
}

/// A searchlight: where its beam starts, the way it points now, how far it
/// reaches and how fast it widens.
#[derive(Debug, Clone, Copy)]
struct Beam {
    from: (f32, f32),
    way: (f32, f32),
    reach: f32,
    spread: f32,
}

/// The airship as it stands now: the middle of its hull and its half length
/// and half height, in pixels.
#[derive(Debug, Clone, Copy)]
struct Airship {
    centre: (f32, f32),
    half: (f32, f32),
}

/// A car crossing the sky: where its nose is, which way it flies, whether
/// it is a patrol car, and whether it is far off, a speck by the horizon.
#[derive(Debug, Clone, Copy)]
struct Car {
    x: i64,
    y: i64,
    rightward: bool,
    patrol: bool,
    far: bool,
}

/// Everything about the frame that does not depend on the pixel.
struct Frame {
    width: i64,
    height: i64,
    horizon: i64,
    towers: Vec<Tower>,
    stacks: Vec<Stack>,
    beams: Vec<Beam>,
    airship: Airship,
    cars: Vec<Car>,
    /// Where on the ground the street grid starts across.
    grid: f32,
    /// Where the river winds from, and its phase.
    river: (f32, f32),
    /// How tall the far edge of the city stands, at most, in pixels.
    far_tall: i64,
    millis: u64,
    seed: u64,
}

/// A count from a key, below `below`, which must be more than nothing.
fn below(seed: u64, stream: u64, n: u64, below: i64) -> i64 {
    let below = u64::try_from(below.max(1)).unwrap_or(1);
    i64::try_from(key(seed, stream, n) % below).unwrap_or(0)
}

/// `n` as an index for a key.
fn index(n: i64) -> u64 {
    u64::try_from(n.max(0)).unwrap_or(0)
}

/// A float rounded down as an index for a key, two of them packed into one.
fn cell(a: f32, b: f32) -> u64 {
    let (a, b) = (as_i64(a), as_i64(b));
    // Each is a block or a lot of the ground, well within 32 bits.
    (index(a.rem_euclid(1 << 30)) << 32) | index(b.rem_euclid(1 << 30))
}

/// How much of a pixel `footprint` wide at `at` is covered by lines `width`
/// wide every `spacing` from `offset`: from nothing to one. Where the pixel
/// is wider than the lines are apart, it is the share of the ground they
/// cover.
fn coverage(at: f32, spacing: f32, offset: f32, width: f32, footprint: f32) -> f32 {
    if footprint >= spacing {
        return (width / spacing).min(1.0);
    }
    let phase = ((at - offset) / spacing).rem_euclid(1.0);
    let apart = phase.min(1.0 - phase) * spacing;
    let low = (apart - footprint / 2.0).max(-width / 2.0);
    let high = (apart + footprint / 2.0).min(width / 2.0);
    ((high - low).max(0.0) / footprint.max(f32::EPSILON)).min(1.0)
}

/// Smooth noise from nothing to one at `(x, y)`.
fn noise(seed: u64, stream: u64, x: f32, y: f32) -> f32 {
    let (i, j) = (x.floor(), y.floor());
    let (fx, fy) = (x - i, y - j);
    let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let corner = |di: f32, dj: f32| unit(seed, stream, cell(i + di, j + dj));
    let low = corner(0.0, 0.0) + (corner(1.0, 0.0) - corner(0.0, 0.0)) * sx;
    let high = corner(0.0, 1.0) + (corner(1.0, 1.0) - corner(0.0, 1.0)) * sx;
    low + (high - low) * sy
}

/// `x` eased from nothing at `from` to one at `to`.
fn smooth(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The share of `every` milliseconds gone at `millis`, from `phase` on.
fn cycle(millis: u64, phase: u64, every: u64) -> f32 {
    share(millis.wrapping_add(phase) % every.max(1), every)
}

impl Frame {
    fn new(width: i64, height: i64, millis: u64, seed: u64) -> Self {
        let horizon = as_i64(as_f32(height) * HORIZON);
        let towers = towers(seed, width, height, horizon);
        let stacks = stacks(seed, width, height, horizon, millis);
        let airship = airship(seed, width, height, millis);
        let cars = cars(seed, width, horizon, millis);
        let mut beams = airship_beams(seed, airship, height, millis);
        beams.extend(
            cars.iter()
                .filter(|car| car.patrol)
                .map(|car| patrol_beam(*car, height)),
        );
        beams.extend(ground_beams(seed, width, height, horizon, millis));
        Self {
            width,
            height,
            horizon,
            towers,
            stacks,
            beams,
            airship,
            cars,
            grid: unit(seed, 0xA7E, 0) * BLOCK,
            river: (
                (unit(seed, 0x21FE, 0) - 0.5) * 1.2,
                unit(seed, 0x21FF, 0) * TAU,
            ),
            far_tall: (horizon / 9).max(2),
            millis,
            seed,
        }
    }

    /// What the pixel at column `x`, pixel row `y` shows and what falls on it.
    fn sample(&self, x: i64, y: i64) -> Sample {
        let kind = self.kind(x, y);
        let haze = 1.0 - (as_f32((self.horizon - y).abs()) / as_f32(self.horizon.max(1))).min(1.0);
        let beam = match kind {
            Kind::Sky(cloud) => self.beam_at(x, y) * (0.7 + 0.6 * cloud),
            Kind::Far | Kind::Roof(_) | Kind::Street(_) | Kind::Wall(_) | Kind::Water(_) => {
                self.beam_at(x, y)
            }
            _ => 0.0,
        };
        let smoke = match kind {
            Kind::Sky(_) | Kind::Far => self.smoke_at(x, y),
            _ => 0.0,
        };
        Sample {
            kind,
            haze: haze * haze,
            glow: self.glow_at(x, y),
            beam: beam.min(1.0),
            rain: rain(self.seed, x, y, self.millis),
            smoke,
        }
    }

    /// What is at a pixel, the nearest thing first: a car, the airship, a
    /// stack's fire, a tower, a stack, then the sky or the city.
    fn kind(&self, x: i64, y: i64) -> Kind {
        if let Some(kind) = self
            .cars
            .iter()
            .find_map(|car| car_at(*car, x, y, self.millis))
        {
            return kind;
        }
        if let Some(kind) = self.airship_at(x, y) {
            return kind;
        }
        if let Some(fire) = self.fire_at(x, y) {
            return Kind::Fire(fire);
        }
        if let Some(kind) = self
            .towers
            .iter()
            .rev()
            .find_map(|tower| tower_at(tower, x, y, self.seed, self.millis))
        {
            return kind;
        }
        if self
            .stacks
            .iter()
            .any(|stack| stack.x == x && (stack.top..stack.base).contains(&y))
        {
            return Kind::Stack;
        }
        if y < self.horizon {
            return self.sky(x, y);
        }
        self.ground(x, y)
    }

    /// The sky at a pixel above the horizon: the far edge of the city where
    /// it stands against the glow, a speck of a window in it, or the sky and
    /// its clouds.
    fn sky(&self, x: i64, y: i64) -> Kind {
        let lot = x.div_euclid(3);
        let n = index(lot.rem_euclid(1 << 30));
        let tall = 1 + below(self.seed, 0xFA2, n, self.far_tall);
        let tall = match key(self.seed, 0xFA3, n) % 7 {
            0 => tall * 2,
            _ => tall,
        };
        if y >= self.horizon - tall {
            let window = key(self.seed, 0xFA4, index(x) << 20 | index(y));
            return match window % 11 {
                0 => Kind::Light(0.5),
                _ => Kind::Far,
            };
        }
        Kind::Sky(self.cloud(x, y))
    }

    /// How much cloud is at a pixel of the sky: banks of smog stretched
    /// along the horizon, drifting slowly across.
    fn cloud(&self, x: i64, y: i64) -> f32 {
        let drift = as_f32(i64::try_from(self.millis / CLOUD_DRIFT % (1 << 20)).unwrap_or(0));
        let (across, up) = ((as_f32(x) + drift) * 0.045, as_f32(y) * 0.16);
        let lumps = 0.65 * noise(self.seed, 0xC10D, across, up)
            + 0.35 * noise(self.seed, 0xC10E, across * 2.3, up * 2.3);
        smooth(0.45, 0.78, lumps)
    }

    /// The city's ground at a pixel below the horizon: an avenue and its
    /// traffic, the river, a street and its lamps, a light of the city, or a
    /// roof between them.
    fn ground(&self, x: i64, y: i64) -> Kind {
        let below = as_f32(y - self.horizon) + 0.5;
        let middle = as_f32(self.width) / 2.0;
        // Where the pixel is on the ground, across and away, in the eye's
        // height over it, and how much of the ground it spans each way.
        let across = (as_f32(x) + 0.5 - middle) / below;
        let away = FOCAL / below;
        let (wide, deep) = (1.0 / below, FOCAL / (below * below));
        if let Some(avenue) = self.avenue(across, away, wide, deep) {
            return avenue;
        }
        let bridge = coverage(away, BLOCK_DEEP * 2.0, 0.0, STREET * 2.0, deep);
        if self.in_river(across, away, wide) && bridge < 0.5 {
            return Kind::Water(self.shimmer(across, away));
        }
        let street = coverage(across, BLOCK, self.grid, STREET, wide)
            .max(coverage(away, BLOCK_DEEP, 0.0, STREET, deep));
        let depth = below / as_f32(self.height - self.horizon).max(1.0);
        let block = key(self.seed, 0xB10C, cell(across / BLOCK, away / BLOCK_DEEP));
        let park = block.is_multiple_of(9);
        // Far off, the lights crowd into a glow: one in two pixels at the
        // horizon, one in twenty near the viewer, where the dark between
        // the streets is what says how near it is.
        let crowd = 0.05 + 0.5 * (1.0 - depth).powi(4);
        let crowd = if park { crowd * 0.2 } else { crowd };
        let n = index(x).wrapping_mul(0x1_0001).wrapping_add(index(y));
        if street < 0.5 && unit(self.seed, 0x6123, n) < crowd {
            let pace = 15_000 + key(self.seed, 0x6EA5, n) % 30_000;
            let epoch = self.millis.wrapping_add(key(self.seed, 0x6E0F, n) % pace) / pace;
            if !key(self.seed, 0x6E11, n ^ epoch).is_multiple_of(9) {
                let near = 1.0 - 0.45 * depth;
                return Kind::Light((0.35 + 0.65 * unit(self.seed, 0x6B21, n)) * near);
            }
        }
        if street > 0.0 {
            // A lamp, where the street is near enough to tell one from the
            // next.
            let along = match coverage(across, BLOCK, self.grid, STREET, wide) > street * 0.9 {
                true => coverage(away, LAMP_GAP, 0.0, STREET, deep),
                false => coverage(across, LAMP_GAP, self.grid, STREET, wide),
            };
            if street > 0.6 && along > 0.6 && wide < BLOCK * 0.2 {
                return Kind::Light(0.9);
            }
            return Kind::Street(street);
        }
        if park {
            return Kind::Roof(0.0);
        }
        // Each block is several buildings, each its own shade of roof.
        let lot = key(
            self.seed,
            0x1075,
            cell(across * 2.0 / BLOCK, away * 2.0 / BLOCK_DEEP),
        );
        Kind::Roof(match deep > BLOCK_DEEP * 0.5 {
            true => 0.4,
            false => 0.15 + 0.6 * share(lot % 100, 100),
        })
    }

    /// An avenue at the ground's point `across` and `away`, a pixel `wide`
    /// and `deep` there: its two lanes and the cars on them where they can
    /// be told apart, the light of both where they cannot. `None` off every
    /// avenue.
    fn avenue(&self, across: f32, away: f32, wide: f32, deep: f32) -> Option<Kind> {
        let every = BLOCK * AVENUE_EVERY;
        let nearest = ((across - self.grid) / every).round();
        if nearest.abs() > AVENUES_ASIDE {
            return None;
        }
        let covered = coverage(across, every, self.grid, AVENUE, wide);
        if covered < 0.35 {
            return None;
        }
        let middle = self.grid + nearest * every;
        let coming = across < middle;
        let gone = cycle(self.millis, key(self.seed, 0xCA75, 0), CAR_PERIOD) * CAR_GAP;
        let along = match coming {
            true => away + gone,
            false => away - gone + CAR_GAP / 2.0,
        };
        let cars = coverage(along, CAR_GAP, 0.0, CAR_LENGTH, deep);
        // Two lanes need two pixels to be told apart.
        if AVENUE / wide >= 2.0 && cars > 0.5 {
            return Some(Kind::Lamp(if coming { Lamp::Head } else { Lamp::Tail }));
        }
        Some(Kind::Avenue((0.45 + 0.55 * cars) * covered.max(0.6)))
    }

    /// Whether the ground's point `across` and `away`, a pixel `wide` there,
    /// is on the river.
    fn in_river(&self, across: f32, away: f32, wide: f32) -> bool {
        let (from, phase) = self.river;
        let middle = from + RIVER_SWING * (away * 0.33 + phase).sin();
        (across - middle).abs() < (RIVER + wide) / 2.0
    }

    /// How much of the city's light shimmers on the river at a point: more
    /// toward the horizon, where the glow it mirrors is, broken by the
    /// ripples drifting down it.
    fn shimmer(&self, across: f32, away: f32) -> f32 {
        let flow = as_f32(i64::try_from(self.millis / 120 % (1 << 20)).unwrap_or(0)) * 0.05;
        let ripple = noise(self.seed, 0x21F1, across * 30.0, away * 5.0 + flow);
        let far = smooth(4.0, 40.0, away);
        let glint = smooth(0.55, 0.72, ripple);
        (0.1 + 0.35 * far + 0.75 * glint).min(1.0)
    }

    /// The airship at a pixel: its lamps, its screen, its hull or its fins.
    fn airship_at(&self, x: i64, y: i64) -> Option<Kind> {
        let ship = self.airship;
        let (dx, dy) = (
            as_f32(x) + 0.5 - ship.centre.0,
            as_f32(y) + 0.5 - ship.centre.1,
        );
        let (nx, ny) = (dx / ship.half.0, dy / ship.half.1);
        let inside = nx * nx + ny * ny;
        if inside > 1.0 {
            // The gondola under the middle of the hull, and the fins at its
            // tail, which is behind it as it flies to the right.
            let under = dy > 0.0 && dy < ship.half.1 + 1.5 && dx.abs() < ship.half.0 * 0.12;
            let fin = (-1.08..-0.72).contains(&nx) && ny.abs() < 0.6 + (-0.72 - nx) * 2.2;
            return match (under, fin) {
                (true, _) => Some(Kind::Hull(0.2)),
                (false, true) => Some(Kind::Fin),
                (false, false) => None,
            };
        }
        // Running lights at either end, blinking.
        let blink = (self.millis / 600).is_multiple_of(2);
        if blink && ny.abs() < 0.35 && nx.abs() > 0.9 {
            return Some(Kind::Lamp(if nx < 0.0 { Lamp::Red } else { Lamp::Head }));
        }
        if nx.abs() < 0.5 && ny.abs() < 0.6 {
            let framed = nx.abs() > 0.45 || ny.abs() > 0.45;
            return Some(Kind::Screen(match framed {
                true => Tint::Off,
                false => screen(
                    dx + ship.half.0 * 0.45,
                    dy + ship.half.1 * 0.45,
                    nx,
                    ny,
                    self.millis,
                ),
            }));
        }
        // Lit from below by the city's glow, with the ribs of its frame
        // darker across it.
        let rib = (dx / (ship.half.0 * 0.16)).rem_euclid(1.0) < 0.14;
        let lit = (ny.max(0.0) * 0.7 + 0.12) * if rib { 0.5 } else { 1.0 };
        Some(Kind::Hull(lit))
    }

    /// How hot the fire is at a pixel, where a stack's flame or burst is.
    fn fire_at(&self, x: i64, y: i64) -> Option<f32> {
        self.stacks
            .iter()
            .filter_map(|stack| {
                let (dx, dy) = (as_f32(x - stack.x), as_f32(y - stack.top));
                match stack.burst {
                    Some((strength, gone)) => {
                        let rise = (1.0 + gone * 3.0) * stack.size;
                        let wide = (0.6 + strength * 2.4) * stack.size;
                        let tall = (1.2 + strength * 5.0) * stack.size;
                        let (nx, ny) = (dx / wide, (dy + rise) / tall);
                        let heat = 1.0 - (nx * nx + ny * ny).sqrt();
                        (heat > 0.0).then_some(heat.mul_add(0.7, 0.3) * strength.max(0.4))
                    }
                    None => (stack.pilot && dx == 0.0 && dy == -1.0).then_some(0.35),
                }
            })
            .reduce(f32::max)
    }

    /// The firelight on the smog at a pixel, from every stack bursting.
    fn glow_at(&self, x: i64, y: i64) -> f32 {
        self.stacks
            .iter()
            .filter_map(|stack| {
                let (strength, _) = stack.burst?;
                let reach = GLOW_REACH * stack.size;
                let (dx, dy) = (
                    as_f32(x - stack.x),
                    as_f32(y - stack.top) + 3.0 * stack.size,
                );
                let far = (dx * dx + dy * dy) / (reach * reach);
                Some(strength * (-far).exp())
            })
            .sum::<f32>()
            .min(1.0)
    }

    /// How thick the smoke is at a pixel: a plume from each stack, rising
    /// and drifting to the right as it thins, lumpy where it rolls.
    fn smoke_at(&self, x: i64, y: i64) -> f32 {
        let roll = as_f32(i64::try_from(self.millis / 140 % (1 << 20)).unwrap_or(0));
        self.stacks
            .iter()
            .map(|stack| {
                let length = 18.0 * stack.size;
                let dx = as_f32(x - stack.x);
                if !(-1.0..length).contains(&dx) {
                    return 0.0;
                }
                let rise = as_f32(stack.top - y) - (2.0 * stack.size + dx.max(0.0) * 0.45);
                let width = 0.8 + dx.max(0.0) * 0.32;
                let thick = (-(rise / width).powi(2)).exp() * (1.0 - dx / length);
                let lumps = noise(
                    self.seed,
                    0x5307,
                    (as_f32(x) - roll) * 0.35,
                    as_f32(y) * 0.5,
                );
                thick * (0.35 + 0.65 * lumps)
            })
            .fold(0.0, f32::max)
    }

    /// How much of a searchlight's beam is in the haze at a pixel.
    fn beam_at(&self, x: i64, y: i64) -> f32 {
        self.beams
            .iter()
            .map(|beam| {
                let (vx, vy) = (as_f32(x) + 0.5 - beam.from.0, as_f32(y) + 0.5 - beam.from.1);
                let along = vx * beam.way.0 + vy * beam.way.1;
                if along <= 0.0 || along > beam.reach {
                    return 0.0;
                }
                let across = (vx * beam.way.1 - vy * beam.way.0).abs();
                let wide = 0.6 + along * beam.spread;
                let core = (1.0 - across / wide).max(0.0);
                core * (1.0 - along / beam.reach)
            })
            .fold(0.0, f32::max)
    }
}

/// The slab towers standing over the city, far ones first so a nearer one
/// is drawn over them: each smaller the further it stands, some rising well
/// clear of the rest, some stepped back near the top or carrying a spire,
/// some with a sign hung down their edge.
fn towers(seed: u64, width: i64, height: i64, horizon: i64) -> Vec<Tower> {
    let count = (width / 14).clamp(3, 16);
    let mut towers: Vec<(f32, Tower)> = (0..count)
        .map(|n| {
            let n = index(n);
            // How near it stands, from the horizon (0) to the viewer (1).
            let near = unit(seed, 0x7EA2, n).powf(1.6);
            let base = horizon + as_i64(near * as_f32(height - horizon) * 0.75) + 1;
            let scale = 0.35 + near * 1.3;
            let wide = as_i64((as_f32(3 + below(seed, 0x71DE, n, 4)) * scale).max(3.0));
            let tall_share = 0.18 + 0.32 * unit(seed, 0x7A11, n);
            let tall = as_i64((as_f32(height) * tall_share * scale).max(4.0));
            let left = below(seed, 0x7C0A, n, width);
            let top = (base - tall).max(1);
            let crown = match key(seed, 0x7C20, n) % 4 {
                0 if wide >= 5 => Crown::Setback {
                    rows: (tall / 5).max(2),
                    inset: (wide / 4).max(1),
                },
                1 => Crown::Spire { tall: 2 + tall / 8 },
                _ => Crown::Flat,
            };
            let sign =
                (wide >= 4 && key(seed, 0x7516, n).is_multiple_of(3)).then_some(left + wide - 1);
            let tower = Tower {
                left,
                right: left + wide,
                top,
                base,
                edge: left + (wide * 3 / 5).max(1),
                crown,
                strips: key(seed, 0x7577, n).is_multiple_of(3),
                sign,
                key: key(seed, 0x70E5, n),
            };
            (near, tower)
        })
        .collect();
    towers.sort_by(|a, b| a.0.total_cmp(&b.0));
    towers.into_iter().map(|(_, tower)| tower).collect()
}

/// What a tower shows at a pixel, where it stands there: its spire, a mast
/// light blinking on its roof, its sign, a lit window, or its wall, lit on
/// one face and in shadow on the other.
fn tower_at(tower: &Tower, x: i64, y: i64, seed: u64, millis: u64) -> Option<Kind> {
    let blink = (millis / 900 + tower.key % 7).is_multiple_of(3);
    if let Crown::Spire { tall } = tower.crown
        && x == tower.middle()
        && (tower.top - tall..tower.top).contains(&y)
    {
        let tip = y == tower.top - tall;
        return Some(if tip && blink {
            Kind::Mast
        } else {
            Kind::Wall(0.35)
        });
    }
    let (left, right) = tower.span(y)?;
    if !(left..right).contains(&x) {
        return None;
    }
    if y == tower.top && x == tower.middle() && blink && tower.crown == Crown::Flat {
        return Some(Kind::Mast);
    }
    let down = y - tower.top;
    if let Some(column) = tower.sign
        && x == column
    {
        return Some(sign(tower, down, millis));
    }
    let wall = match x {
        _ if x == left => 0.9,
        _ if x < tower.edge => 0.55,
        _ => 0.2,
    };
    let inner = x > left && x < right - 1 && x != tower.edge && down >= 2;
    if !inner {
        return Some(Kind::Wall(wall));
    }
    let across = x - left;
    let n = index(across * 997 + down);
    let pace = 20_000 + key(seed, tower.key, n) % 40_000;
    let epoch = millis.wrapping_add(key(seed, tower.key ^ 0xE90C, n) % pace) / pace;
    let roll = key(seed, tower.key ^ 0x11A7, n ^ epoch.wrapping_mul(0x9E37)) % 100;
    let window = match tower.strips {
        // A strip of light along every third floor, broken where a room is
        // dark.
        true => down % 3 == 0 && roll >= 20,
        false => across % 2 == 1 && down % 2 == 0 && roll <= 42,
    };
    if !window {
        return Some(Kind::Wall(wall));
    }
    Some(Kind::Window(match roll % 43 {
        34..=41 => Tint::Screen,
        42 => Tint::Sign,
        _ => Tint::Lamp,
    }))
}

/// A tower's sign at `down` rows from its top: a run of lit blocks, each its
/// own colour, flickering now and then, from a little under the roof to a
/// third of the way down.
fn sign(tower: &Tower, down: i64, millis: u64) -> Kind {
    let tall = (tower.base - tower.top) / 3;
    if !(2..2 + tall.max(3)).contains(&down) {
        return Kind::Wall(0.2);
    }
    let flicker = key(tower.key, 0x51C4, millis / 130).is_multiple_of(23);
    if flicker || down % 3 == 1 {
        return Kind::Window(Tint::Off);
    }
    Kind::Window(match (tower.key >> 8).wrapping_add(index(down / 3)) % 3 {
        0 => Tint::Sign,
        1 => Tint::Screen,
        _ => Tint::Lamp,
    })
}

/// The flare stacks across the city, one to every twenty-five columns or
/// so, each smaller the further it stands and bursting on a beat of its own.
fn stacks(seed: u64, width: i64, height: i64, horizon: i64, millis: u64) -> Vec<Stack> {
    let count = (width / 25).max(2);
    (0..count)
        .map(|n| {
            let n = index(n);
            let near = unit(seed, 0x57AE, n).powf(1.4);
            let base = horizon + as_i64(near * as_f32(height - horizon) * 0.8);
            let size = 0.6 + near * 1.1;
            let slot = width / count.max(1);
            let x = i64::try_from(n).unwrap_or(0) * slot
                + slot / 4
                + below(seed, 0x57AC, n, slot / 2 + 1);
            let top = (base - as_i64(3.0 * size) - 2).max(2);
            let every = 5_200 + key(seed, 0xEBE7, n) % 6_500;
            let at = millis.wrapping_add(key(seed, 0x0FF5, n)) % every;
            let burst = (at < BURST).then(|| {
                let gone = share(at, BURST);
                let strength = (1.0 - gone) * (gone * 7.0).min(1.0);
                let flicker = 0.85 + 0.15 * unit(seed, 0xF11C, millis / 90 + n);
                (strength * flicker, gone)
            });
            let pilot = !key(seed, 0x9170, millis / 250 + n * 31).is_multiple_of(3);
            Stack {
                x,
                top,
                base,
                size,
                burst,
                pilot,
            }
        })
        .collect()
}

/// The airship where it stands now: drifting left to right across the sky,
/// off the pane at either end before it comes round again.
fn airship(seed: u64, width: i64, height: i64, millis: u64) -> Airship {
    let half_length = (as_f32(width) * 0.13).clamp(5.0, 26.0);
    let half_height = (half_length * 0.26).max(2.0);
    let at = millis.wrapping_add(key(seed, 0xA125, 0)) % AIRSHIP_CROSSING;
    let travel = as_f32(width) + half_length * 4.0;
    let x = share(at, AIRSHIP_CROSSING) * travel - half_length * 2.0;
    // Low enough in the sky to pass under the greeting the pane opens
    // with, which covers its top rows, and still above the horizon.
    let y = as_f32(height) * 0.27 + half_height * 0.5;
    Airship {
        centre: (x, y),
        half: (half_length, half_height),
    }
}

/// The airship's two searchlights, from under its hull, swinging either side
/// of straight down.
fn airship_beams(seed: u64, ship: Airship, height: i64, millis: u64) -> Vec<Beam> {
    [-0.45_f32, 0.45]
        .iter()
        .enumerate()
        .map(|(n, along)| {
            let n = index(i64::try_from(n).unwrap_or(0));
            let phase = cycle(millis, key(seed, 0xBE11, n), 7_000 + n * 2_300);
            let angle = 0.55 * (phase * TAU).sin();
            Beam {
                from: (
                    ship.centre.0 + along * ship.half.0,
                    ship.centre.1 + ship.half.1 * 0.8,
                ),
                way: (angle.sin(), angle.cos()),
                reach: as_f32(height) * 0.7,
                spread: 0.16,
            }
        })
        .collect()
}

/// A patrol car's searchlight, pointing down and ahead of it.
fn patrol_beam(car: Car, height: i64) -> Beam {
    let lean = if car.rightward { 0.35_f32 } else { -0.35 };
    Beam {
        from: (as_f32(car.x) + 0.5, as_f32(car.y) + 1.0),
        way: (lean.sin(), lean.cos()),
        reach: as_f32(height) * 0.5,
        spread: 0.16,
    }
}

/// The searchlights sweeping up from the city into the clouds: three, a
/// slow swing either side of straight up each, on beats of their own.
fn ground_beams(seed: u64, width: i64, height: i64, horizon: i64, millis: u64) -> Vec<Beam> {
    [0.18_f32, 0.52, 0.86]
        .iter()
        .enumerate()
        .map(|(n, at)| {
            let n = index(i64::try_from(n).unwrap_or(0));
            let x = as_f32(width) * (at + (unit(seed, 0x6B0, n) - 0.5) * 0.1);
            let y = as_f32(horizon) + 2.0 + unit(seed, 0x6B1, n) * as_f32(height - horizon) * 0.2;
            let phase = cycle(millis, key(seed, 0x6B2, n), 9_000 + n * 3_100);
            let angle = 0.5 * (phase * TAU).sin();
            Beam {
                from: (x, y),
                way: (angle.sin(), -angle.cos()),
                reach: y * 1.15,
                spread: 0.05,
            }
        })
        .collect()
}

/// The cars crossing the sky, between the airship and the horizon: one to
/// every forty columns or so, one in three of them a patrol car, each at a
/// height and pace of its own — and as many again far off, specks low over
/// the horizon, slower.
fn cars(seed: u64, width: i64, horizon: i64, millis: u64) -> Vec<Car> {
    let count = (width / 40).clamp(2, 6);
    let near = (0..count).map(|n| {
        let n = index(n);
        let rightward = key(seed, 0xCA2D, n).is_multiple_of(2);
        let y = horizon * 45 / 100 + below(seed, 0xCA21, n, horizon * 50 / 100 + 1);
        // Twelve to thirty columns a second, round a track a little wider
        // than the pane so each spends a while off it.
        let per_column = 33 + key(seed, 0xCA5E, n) % 50;
        let x = crossing(seed, n, width, rightward, per_column, millis);
        Car {
            x,
            y,
            rightward,
            patrol: n % 3 == 1,
            far: false,
        }
    });
    let far = (0..count).map(|n| {
        let n = index(n) + 100;
        let rightward = key(seed, 0xCA2D, n).is_multiple_of(2);
        let y = horizon * 80 / 100 + below(seed, 0xCA21, n, horizon * 12 / 100 + 1);
        let per_column = 120 + key(seed, 0xCA5E, n) % 120;
        let x = crossing(seed, n, width, rightward, per_column, millis);
        Car {
            x,
            y,
            rightward,
            patrol: false,
            far: true,
        }
    });
    near.chain(far).collect()
}

/// The column the `n`th car's nose is at, a column every `per_column`
/// milliseconds round a track twenty columns wider than the pane either
/// side.
fn crossing(seed: u64, n: u64, width: i64, rightward: bool, per_column: u64, millis: u64) -> i64 {
    let track = index(width) + 40;
    let at = millis.wrapping_add(key(seed, 0xCA0F, n)) / per_column % track;
    let along = i64::try_from(at).unwrap_or(0) - 20;
    if rightward { along } else { width - 1 - along }
}

/// A car at a pixel: its lamp ahead, its body, a tail light behind and the
/// streak it leaves, or on a patrol car a strobe on its roof, red and blue in
/// turn. A car far off is a lamp and a tail light.
fn car_at(car: Car, x: i64, y: i64, millis: u64) -> Option<Kind> {
    let back = if car.rightward { -1 } else { 1 };
    let behind = (x - car.x) * back;
    if car.far {
        return match (y - car.y, behind) {
            (0, 0) => Some(Kind::Lamp(Lamp::Head)),
            (0, 1) => Some(Kind::Lamp(Lamp::Tail)),
            _ => None,
        };
    }
    match (y - car.y, behind) {
        (0, 0) => Some(Kind::Lamp(Lamp::Head)),
        (0, 1 | 2) => Some(Kind::Car),
        (0, 3) => Some(Kind::Lamp(Lamp::Tail)),
        (0, 4..=8) => Some(Kind::Trail(1.0 - as_f32(behind - 4) / 5.0)),
        (-1, 1 | 2) if car.patrol => {
            let red = (millis / STROBE).is_multiple_of(2) == (behind == 1);
            Some(Kind::Lamp(if red { Lamp::Red } else { Lamp::Blue }))
        }
        _ => None,
    }
}

/// The airship's screen at a pixel `x` and `y` in from its top-left, and
/// `across` and `down` from its middle as a share of the hull: for a while
/// bands of colour sliding across it, every so often the whole screen in
/// one colour, and between them a ticker of letters running along it, as an
/// advertisement cycles.
fn screen(x: f32, y: f32, across: f32, down: f32, millis: u64) -> Tint {
    let slide = share(millis % 2_000, 2_000);
    let band = ((across + down * 0.6) * 3.0 + slide * 3.0).rem_euclid(3.0);
    match (millis / 4_000) % 4 {
        0 => Tint::Sign,
        1 if band < 1.0 => Tint::Screen,
        1 => Tint::Sign,
        2 => ticker(x, y, millis),
        _ if band < 1.5 => Tint::Lamp,
        _ => Tint::Screen,
    }
}

/// A ticker's letters at a pixel `x` and `y` in from the screen's top-left:
/// rows of letters three pixels wide and three tall, a pixel apart, running
/// to the left a pixel every tenth of a second.
fn ticker(x: f32, y: f32, millis: u64) -> Tint {
    let (column, row) = (
        as_i64(x) + i64::try_from(millis / 100 % (1 << 20)).unwrap_or(0),
        as_i64(y),
    );
    let (letter, within) = (column.div_euclid(4), column.rem_euclid(4));
    let (line, stroke) = (row.div_euclid(4), row.rem_euclid(4));
    if within == 3 || stroke == 3 {
        return Tint::Off;
    }
    let shape = key(
        0x71C4,
        index(line.rem_euclid(1 << 10)),
        index(letter.rem_euclid(1 << 30)),
    );
    let bit = within * 3 + stroke;
    match shape >> bit & 1 {
        1 => Tint::Screen,
        _ => Tint::Off,
    }
}

/// How much of a streak of rain is at a pixel: thin, faint streaks falling
/// far off, and sparser, longer ones slanting past near the eye.
fn rain(seed: u64, x: i64, y: i64, millis: u64) -> f32 {
    let far = streak(seed, 0x2A1B, (x, y), millis / 25, 3, 5, (3, 4));
    let near = streak(seed, 0x2A1C, (x, y), millis / 14, 2, 13, (6, 5));
    (far * 0.6).max(near)
}

/// A layer of rain at `at`, `fall` pixels fallen: one column in `sparse`
/// holds streaks, slanting a column every `slant` rows, each `length.0` to
/// `length.0 + length.1` pixels long.
fn streak(
    seed: u64,
    stream: u64,
    (x, y): (i64, i64),
    fall: u64,
    slant: i64,
    sparse: u64,
    length: (i64, u64),
) -> f32 {
    let fall = i64::try_from(fall % 1_000_000).unwrap_or(0);
    let column = x + (y + fall) / slant;
    let lane = key(seed, stream, index(column.rem_euclid(1 << 20)));
    if !lane.is_multiple_of(sparse) {
        return 0.0;
    }
    let length = length.0 + i64::try_from(lane % length.1).unwrap_or(0);
    let gap = 11 + i64::try_from(lane / 7 % 17).unwrap_or(0);
    let offset = i64::try_from(lane / 131 % 64).unwrap_or(0);
    let at = (y + fall + offset).rem_euclid(length + gap);
    match at < length {
        true => 1.0 - as_f32(at) / as_f32(length + 1),
        false => 0.0,
    }
}

/// The colours the scene mixes, worked out from the theme once a frame.
struct Ink {
    deep: bool,
    night: [f32; 3],
    smog: [f32; 3],
    cloud: [[f32; 3]; 2],
    ground: [f32; 3],
    ground_far: [f32; 3],
    lights: [f32; 3],
    sodium: [f32; 3],
    water: [f32; 3],
    tower: [f32; 3],
    wall: [[f32; 3]; 2],
    fire: [[f32; 3]; 3],
    firelight: [f32; 3],
    smoke: [f32; 3],
    searchlight: [f32; 3],
    rain: [f32; 3],
    windows: [[f32; 3]; 3],
    hull: [f32; 3],
    strobe: [[f32; 3]; 2],
    white: [f32; 3],
    theme: Theme,
}

impl Ink {
    fn of(theme: &Theme) -> Self {
        let used = [
            theme.pane_bg,
            theme.hot,
            theme.frame,
            theme.agent,
            theme.warn,
            theme.del,
            theme.fg,
            theme.title,
            theme.command,
        ];
        let deep = used.iter().all(|colour| rgb(*colour).is_some());
        let [night, hot, frame, agent, warn, del, fg, title, command] =
            used.map(|colour| channels(colour).unwrap_or([0.0; 3]));
        let shade = lerp([0.0; 3], night, 0.55);
        let tower = lerp(shade, frame, 0.35);
        Self {
            deep,
            night: lerp(night, frame, 0.12),
            smog: lerp(night, hot, 0.34),
            cloud: [lerp(night, hot, 0.1), lerp(night, hot, 0.5)],
            ground: shade,
            ground_far: lerp(night, hot, 0.22),
            lights: hot,
            sodium: lerp(hot, warn, 0.25),
            water: lerp([0.0; 3], night, 0.2),
            tower,
            wall: [lerp(shade, frame, 0.12), lerp(shade, frame, 0.7)],
            fire: [del, hot, lerp(warn, [255.0; 3], 0.35)],
            firelight: lerp(hot, del, 0.30),
            smoke: lerp(lerp(night, frame, 0.4), hot, 0.08),
            searchlight: lerp(agent, fg, 0.3),
            rain: lerp(agent, night, 0.25),
            windows: [hot, title, command],
            hull: lerp(shade, frame, 0.6),
            strobe: [del, lerp(title, [40.0, 80.0, 255.0], 0.6)],
            white: lerp(fg, [255.0; 3], 0.5),
            theme: *theme,
        }
    }

    /// A pixel's colour in 24-bit colour.
    fn deep_colour(&self, sample: Sample) -> [f32; 3] {
        let sky = lerp(self.night, self.smog, sample.haze);
        let roof = lerp(self.ground, self.ground_far, sample.haze);
        let base = match sample.kind {
            Kind::Sky(cloud) => {
                let underlit = lerp(self.cloud[0], self.cloud[1], sample.haze.sqrt());
                lerp(sky, underlit, cloud * 0.85)
            }
            Kind::Far => lerp(self.tower, self.smog, 0.5),
            Kind::Roof(shade) => lerp(roof, self.tower, shade * 0.6),
            Kind::Street(lit) => lerp(roof, self.sodium, lit * 0.32),
            Kind::Light(bright) => lerp(roof, self.lights, bright * 0.85),
            Kind::Avenue(bright) => lerp(self.ground_far, self.lights, bright),
            Kind::Water(shimmer) => lerp(self.water, self.sodium, shimmer * 0.5),
            Kind::Wall(light) => lerp(
                lerp(self.wall[0], self.wall[1], light),
                self.smog,
                sample.haze * 0.25,
            ),
            Kind::Stack => lerp(self.tower, self.smog, sample.haze * 0.25),
            Kind::Window(Tint::Off) => self.wall[0],
            Kind::Window(tint) => lerp(self.tower, self.window(tint), 0.75),
            Kind::Mast => self.fire[0],
            Kind::Fire(heat) => {
                let [cool, warm, hottest] = self.fire;
                return match heat < 0.5 {
                    true => lerp(cool, warm, heat * 2.0),
                    false => lerp(warm, hottest, (heat - 0.5) * 2.0),
                };
            }
            Kind::Hull(lit) => lerp(self.hull, self.sodium, lit * 0.55),
            Kind::Fin => lerp(self.hull, self.ground, 0.4),
            Kind::Screen(Tint::Off) => self.ground,
            Kind::Screen(tint) => lerp(self.window(tint), self.white, 0.15),
            Kind::Lamp(lamp) => {
                return match lamp {
                    Lamp::Head => self.white,
                    Lamp::Tail | Lamp::Red => self.strobe[0],
                    Lamp::Blue => self.strobe[1],
                };
            }
            Kind::Car => self.hull,
            Kind::Trail(fade) => lerp(sky, self.strobe[0], fade * 0.55),
        };
        let base = lerp(base, self.smoke, sample.smoke * 0.6);
        let base = lit(
            base,
            self.firelight,
            sample.glow * (0.55 + 0.4 * sample.smoke),
        );
        let base = lit(base, self.searchlight, sample.beam * 0.45);
        lit(base, self.rain, sample.rain * 0.18)
    }

    fn window(&self, tint: Tint) -> [f32; 3] {
        match tint {
            Tint::Lamp => self.windows[0],
            Tint::Screen => self.windows[1],
            Tint::Sign => self.windows[2],
            Tint::Off => self.tower,
        }
    }

    /// A pixel's colour in the sixteen names: the one that says what
    /// dominates it.
    fn named_colour(&self, sample: Sample, x: i64, y: i64) -> Color {
        let t = &self.theme;
        let checker = (x + y) % 2 == 0;
        match sample.kind {
            Kind::Sky(_) | Kind::Roof(_) | Kind::Street(_) | Kind::Wall(_) | Kind::Far
                if sample.beam > 0.5 && checker =>
            {
                Color::Gray
            }
            Kind::Sky(_) if sample.rain > 0.6 => Color::DarkGray,
            Kind::Sky(_) if sample.smoke > 0.5 && checker => Color::DarkGray,
            Kind::Sky(_) if sample.haze > 0.92 && checker => Color::DarkGray,
            Kind::Sky(_) | Kind::Roof(_) | Kind::Car | Kind::Window(Tint::Off) => Color::Black,
            Kind::Screen(Tint::Off) | Kind::Trail(_) => Color::Black,
            Kind::Street(lit) if lit > 0.85 => darker(t.hot),
            Kind::Street(_) => Color::Black,
            Kind::Water(shimmer) if shimmer > 0.6 && checker => darker(t.hot),
            Kind::Water(_) => Color::Black,
            Kind::Light(bright) if bright > 0.6 => t.hot,
            Kind::Light(_) => darker(t.hot),
            Kind::Avenue(bright) if bright > 0.9 => t.warn,
            Kind::Avenue(_) => t.hot,
            Kind::Wall(_) | Kind::Stack | Kind::Far | Kind::Fin => Color::DarkGray,
            Kind::Window(Tint::Lamp) => t.hot,
            Kind::Window(Tint::Screen) | Kind::Screen(Tint::Screen) => t.title,
            Kind::Window(Tint::Sign) | Kind::Screen(Tint::Sign) => t.command,
            Kind::Screen(Tint::Lamp) => t.hot,
            Kind::Mast | Kind::Lamp(Lamp::Tail | Lamp::Red) => darker(t.del),
            Kind::Lamp(Lamp::Blue) => Color::LightBlue,
            Kind::Lamp(Lamp::Head) => Color::White,
            Kind::Fire(heat) if heat > 0.75 => t.warn,
            Kind::Fire(heat) if heat > 0.45 => t.hot,
            Kind::Fire(_) => darker(t.del),
            Kind::Hull(lit) if lit > 0.4 => Color::Gray,
            Kind::Hull(_) => Color::DarkGray,
        }
    }

    fn colour(&self, sample: Sample, x: i64, y: i64) -> Color {
        match self.deep {
            true => value(self.deep_colour(sample)),
            false => self.named_colour(sample, x, y),
        }
    }
}

/// Draws the sprawl into `area` of `buffer` as it stands at `millis`, from
/// `seed`, two pixels to a cell.
pub(super) fn draw(buffer: &mut Buffer, area: Rect, millis: u64, seed: u64, theme: &Theme) {
    if area.is_empty() {
        return;
    }
    let (width, rows) = (i64::from(area.width), i64::from(area.height));
    let frame = Frame::new(width, rows * 2, millis, seed);
    let ink = Ink::of(theme);
    for row in 0..rows {
        for column in 0..width {
            let [upper, lower] =
                [row * 2, row * 2 + 1].map(|y| ink.colour(frame.sample(column, y), column, y));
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

    use crate::theme::{Depth, nexus};

    fn drawn(theme: &Theme, millis: u64) -> Buffer {
        let area = Rect::new(0, 0, 120, 30);
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, millis, 7, theme);
        buffer
    }

    /// Every tenth of a second over `span` milliseconds from `from`.
    fn moments(from: u64, span: u64) -> impl Iterator<Item = u64> {
        (from..from + span).step_by(100)
    }

    /// The lights crowd toward the horizon and thin toward the viewer, which
    /// is what makes the city read as running into the distance.
    #[test]
    fn the_citys_lights_crowd_toward_the_horizon() {
        let frame = Frame::new(120, 60, 1_000, 7);
        let lit = |rows: std::ops::Range<i64>| {
            rows.flat_map(|y| (0..120).map(move |x| (x, y)))
                .filter(|(x, y)| matches!(frame.ground(*x, *y), Kind::Light(_)))
                .count()
        };
        let horizon = frame.horizon;
        let far = lit(horizon..horizon + 5);
        let near = lit(55..60);
        assert!(
            far > near * 4,
            "{far} lights by the horizon, {near} near the viewer"
        );
    }

    /// Near the viewer the streets are lines with dark blocks between them,
    /// a few pixels apart; toward the horizon they close up until every
    /// pixel holds some of one, and the city is a glow.
    #[test]
    fn the_streets_close_up_toward_the_horizon() {
        let frame = Frame::new(120, 60, 1_000, 7);
        let streets = |y: i64| {
            (0..120)
                .filter(|x| matches!(frame.ground(*x, y), Kind::Street(_)))
                .count()
        };
        let roofs = |y: i64| {
            (0..120)
                .filter(|x| matches!(frame.ground(*x, y), Kind::Roof(_)))
                .count()
        };
        let near = (52..60).map(roofs).sum::<usize>();
        assert!(near > 400, "{near} pixels of roof near the viewer");
        assert!(
            (52..60).map(streets).sum::<usize>() > 20,
            "streets near the viewer"
        );
        let horizon = frame.horizon;
        assert_eq!(
            (horizon..horizon + 3).map(roofs).sum::<usize>(),
            0,
            "no dark roof by the horizon, where the streets fill every pixel"
        );
    }

    /// An avenue near the viewer is two lanes, headlights coming on one and
    /// tail lights going on the other, and the cars on it move.
    #[test]
    fn an_avenue_carries_headlights_one_way_and_tail_lights_the_other() {
        let lamps = |millis| {
            let frame = Frame::new(120, 60, millis, 7);
            (50..60)
                .flat_map(|y| (0..120).map(move |x| (x, y)))
                .filter_map(|(x, y)| match frame.ground(x, y) {
                    Kind::Lamp(lamp) => Some((x, y, lamp)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let now = lamps(1_000);
        assert!(now.iter().any(|(.., lamp)| *lamp == Lamp::Head), "{now:?}");
        assert!(now.iter().any(|(.., lamp)| *lamp == Lamp::Tail), "{now:?}");
        assert_ne!(now, lamps(1_300), "the traffic moves");
    }

    /// A river winds through the city, the lights shimmering on it, and it
    /// is crossed by bridges.
    #[test]
    fn a_river_winds_through_the_city_and_is_bridged() {
        let frame = Frame::new(120, 60, 1_000, 7);
        let water: Vec<(i64, i64)> = (frame.horizon..60)
            .flat_map(|y| (0..120).map(move |x| (x, y)))
            .filter(|(x, y)| matches!(frame.ground(*x, *y), Kind::Water(_)))
            .collect();
        assert!(water.len() > 60, "{} pixels of river", water.len());
        let mean = |rows: std::ops::Range<i64>| {
            let xs: Vec<f32> = water
                .iter()
                .filter(|(_, y)| rows.contains(y))
                .map(|(x, _)| as_f32(*x))
                .collect();
            xs.iter().sum::<f32>() / as_f32(i64::try_from(xs.len().max(1)).unwrap_or(1))
        };
        assert!(
            (mean(40..48) - mean(52..60)).abs() > 1.0,
            "the river winds rather than running straight at the eye"
        );
        let near: std::collections::HashSet<i64> = water
            .iter()
            .filter(|(_, y)| *y > 45)
            .map(|(_, y)| *y)
            .collect();
        assert!(
            (46..60).any(|y| !near.contains(&y)),
            "a bridge crosses it somewhere near the viewer"
        );
    }

    /// A tower is lit on one face and in shadow on the other.
    #[test]
    fn a_tower_is_lit_on_one_face_and_in_shadow_on_the_other() {
        let frame = Frame::new(120, 60, 1_000, 7);
        let tower = frame
            .towers
            .iter()
            .find(|tower| tower.right - tower.left >= 4 && tower.sign.is_none())
            .copied()
            .expect("a tower wide enough to show two faces");
        let y = tower.base - 1;
        let walls: Vec<f32> = (tower.left..tower.right)
            .filter_map(|x| match tower_at(&tower, x, y, 7, 1_000) {
                Some(Kind::Wall(light)) => Some(light),
                _ => None,
            })
            .collect();
        assert!(
            walls.first() > walls.last(),
            "lit on the left, in shadow on the right: {walls:?}"
        );
    }

    #[test]
    fn the_airship_crosses_the_sky_left_to_right_and_comes_round_again() {
        let at = |millis| airship(7, 120, 60, millis).centre.0;
        let start = moments(0, AIRSHIP_CROSSING)
            .min_by(|a, b| at(*a).total_cmp(&at(*b)))
            .expect("moments");
        assert!(at(start) < 0.0, "it starts off the pane: {}", at(start));
        assert!(at(start + AIRSHIP_CROSSING / 2) > at(start) + 50.0);
        assert!(
            at(start + AIRSHIP_CROSSING - 100) > 120.0,
            "it leaves off the right"
        );
        assert_eq!(at(start), at(start + AIRSHIP_CROSSING));
        let ship = airship(7, 120, 60, start + AIRSHIP_CROSSING / 2);
        assert!(
            ship.centre.1 < as_f32(Frame::new(120, 60, 0, 7).horizon),
            "it flies above the city"
        );
    }

    #[test]
    fn the_airship_carries_a_screen_whose_advertisement_cycles() {
        let tints: std::collections::HashSet<_> = moments(0, 16_000)
            .map(|millis| format!("{:?}", screen(3.0, 1.0, 0.1, 0.0, millis)))
            .collect();
        assert!(tints.len() >= 3, "{tints:?}");
        let frame = (0..AIRSHIP_CROSSING)
            .step_by(1_000)
            .map(|millis| Frame::new(120, 60, millis, 7))
            .find(|frame| (20.0..100.0).contains(&frame.airship.centre.0))
            .expect("the airship is over the pane some of the time");
        let (x, y) = frame.airship.centre;
        assert!(matches!(frame.kind(as_i64(x), as_i64(y)), Kind::Screen(_)));
        let (left, half) = (
            frame.airship.centre.0 - frame.airship.half.0,
            frame.airship.half,
        );
        assert!(
            matches!(
                frame.kind(as_i64(left + half.0 * 0.12), as_i64(y - half.1 * 0.75)),
                Kind::Fin
            ),
            "a fin over its tail"
        );
    }

    /// The ticker's letters run to the left: what a pixel shows is what the
    /// pixel to its right showed a tenth of a second before.
    #[test]
    fn the_airships_ticker_runs_to_the_left() {
        for (x, y) in [(0.0, 0.0), (5.0, 1.0), (9.0, 6.0)] {
            assert_eq!(ticker(x, y, 1_100), ticker(x + 1.0, y, 1_000));
        }
        let lit = (0..40)
            .flat_map(|x| (0..3).map(move |y| (x, y)))
            .filter(|&(x, y)| ticker(as_f32(x), as_f32(y), 0) == Tint::Screen)
            .count();
        assert!((20..100).contains(&lit), "{lit} pixels of letters");
    }

    #[test]
    fn every_flare_stack_bursts_within_a_dozen_seconds_and_lights_the_smog_round_it() {
        let count = Frame::new(120, 60, 0, 7).stacks.len();
        assert!(count >= 4, "{count} stacks across 120 columns");
        for n in 0..count {
            let millis = moments(50_000, 12_000)
                .find(|millis| {
                    Frame::new(120, 60, *millis, 7)
                        .stacks
                        .get(n)
                        .is_some_and(|stack| {
                            stack.burst.is_some_and(|(strength, _)| strength > 0.6)
                        })
                })
                .unwrap_or_else(|| panic!("stack {n} never burst"));
            let frame = Frame::new(120, 60, millis, 7);
            let stack = frame.stacks.get(n).copied().expect("the stack");
            assert!(frame.glow_at(stack.x, stack.top - 2) > 0.4, "stack {n}");
            assert!(
                frame.glow_at(stack.x + 60, stack.top + 40) < 0.05,
                "stack {n}"
            );
        }
    }

    /// Every stack trails a plume of smoke that drifts to the right of it
    /// and thins as it goes.
    #[test]
    fn a_stacks_smoke_drifts_off_to_the_right_and_thins() {
        let frame = Frame::new(120, 60, 1_000, 7);
        for stack in &frame.stacks {
            let thickest = |dx: i64| {
                (0..stack.top)
                    .map(|y| frame.smoke_at(stack.x + dx, y))
                    .fold(0.0, f32::max)
            };
            let length = as_i64(18.0 * stack.size);
            assert!(thickest(2) > 0.2, "{:?}", thickest(2));
            assert!(thickest(2) > thickest(length - 1));
            assert!(thickest(-4) == 0.0, "nothing to its left");
        }
    }

    /// A patrol car's strobe is red and blue at once, one on each of its two
    /// cells, and the two change places as it flashes.
    #[test]
    fn a_patrol_car_strobes_red_and_blue_and_lights_the_city_below_it() {
        let car = Car {
            x: 50,
            y: 10,
            rightward: true,
            patrol: true,
            far: false,
        };
        let strobe = |millis| [49, 48].map(|x| car_at(car, x, 9, millis));
        let now = strobe(0);
        assert!(now.contains(&Some(Kind::Lamp(Lamp::Red))), "{now:?}");
        assert!(now.contains(&Some(Kind::Lamp(Lamp::Blue))), "{now:?}");
        assert_ne!(now, strobe(STROBE), "the strobe flashes");
        assert_eq!(
            car_at(car, 50, 10, 0),
            Some(Kind::Lamp(Lamp::Head)),
            "its lamp leads"
        );
        let civilian = Car {
            patrol: false,
            ..car
        };
        assert_eq!(
            car_at(civilian, 49, 9, 0),
            None,
            "only a patrol car has a strobe"
        );

        let beam = patrol_beam(car, 60);
        assert!(beam.way.1 > 0.8, "its searchlight points down");
        let frames: Vec<_> = moments(0, 30_000)
            .map(|millis| Frame::new(120, 60, millis, 7))
            .collect();
        assert!(frames.iter().any(|frame| {
            frame
                .cars
                .iter()
                .any(|car| car.patrol && (0..120).contains(&car.x))
        }));
    }

    /// A car leaves a streak behind its tail light, fading away from it, on
    /// the side it came from.
    #[test]
    fn a_car_leaves_a_fading_streak_behind_it() {
        let car = Car {
            x: 50,
            y: 10,
            rightward: true,
            patrol: false,
            far: false,
        };
        let fade = |x| match car_at(car, x, 10, 0) {
            Some(Kind::Trail(fade)) => fade,
            other => panic!("{other:?} at {x}"),
        };
        assert!(fade(46) > fade(42));
        assert_eq!(car_at(car, 51, 10, 0), None, "nothing ahead of it");
    }

    /// The searchlights on the ground sweep up into the sky, not down onto
    /// the city.
    #[test]
    fn the_ground_searchlights_sweep_up_into_the_sky() {
        for millis in [0, 4_000, 9_000] {
            for beam in ground_beams(7, 120, 60, 25, millis) {
                assert!(beam.way.1 < -0.8, "{beam:?}");
                assert!(beam.from.1 > 25.0, "from the ground: {beam:?}");
            }
        }
    }

    #[test]
    fn the_towers_stand_still_while_the_traffic_and_the_airship_move() {
        let towers = |millis| {
            Frame::new(120, 60, millis, 7)
                .towers
                .iter()
                .map(|tower| (tower.left, tower.right, tower.top, tower.base))
                .collect::<Vec<_>>()
        };
        assert_eq!(towers(0), towers(40_000));
        assert_ne!(drawn(&nexus(), 10_000), drawn(&nexus(), 10_300));
    }

    /// The city is lit in the theme's own accent, so a theme laid over
    /// `nexus` relights it.
    #[test]
    fn the_city_is_lit_in_the_themes_own_colours() {
        let sixteen = nexus().at(Depth::Sixteen);
        let buffer = drawn(&sixteen, 3_000);
        let lit_in = |colour: Color| {
            buffer
                .content()
                .iter()
                .filter(|cell| cell.fg == colour || cell.bg == colour)
                .count()
        };
        assert!(lit_in(sixteen.hot) > 100, "{}", lit_in(sixteen.hot));
        assert!(lit_in(sixteen.title) > 0);

        let relit = nexus()
            .at(Depth::TrueColour)
            .with_colour("hot", Color::Rgb(0, 200, 0))
            .expect("a colour");
        let green = drawn(&relit, 3_000)
            .content()
            .iter()
            .filter(|cell| matches!(cell.fg, Color::Rgb(r, g, _) if g > 100 && r < 60))
            .count();
        assert!(green > 50, "{green} cells lit by the new accent");
    }

    #[test]
    fn coverage_is_the_share_of_a_pixel_a_line_covers() {
        assert_eq!(coverage(0.0, 1.0, 0.0, 0.1, 0.1), 1.0);
        assert_eq!(coverage(0.5, 1.0, 0.0, 0.1, 0.1), 0.0);
        assert!((coverage(0.0, 1.0, 0.0, 0.1, 0.4) - 0.25).abs() < 1e-5);
        assert!((coverage(0.37, 1.0, 0.0, 0.1, 3.0) - 0.1).abs() < 1e-5);
        assert_eq!(
            coverage(2.0, 1.0, 0.0, 0.1, 0.1),
            coverage(-3.0, 1.0, 0.0, 0.1, 0.1)
        );
    }

    /// The clock is the epoch's milliseconds, or as many as a `u64` holds
    /// where it is further off than that: no moment overflows a phase.
    #[test]
    fn any_moment_the_clock_can_say_is_drawn() {
        for millis in [u64::MAX, u64::MAX - 1, 1 << 63, 1_764_500_000_000] {
            let _ = drawn(&nexus(), millis);
            let _ = drawn(&nexus().at(Depth::TrueColour), millis);
        }
    }
}
