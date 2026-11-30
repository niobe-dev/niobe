// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The night `nexus` shows in the session pane before anything has happened
//! in it: a city seen from high above, running to the horizon. Avenues of
//! amber light run toward the vanishing point with traffic flowing along
//! them, and the lights crowd into a glow where the city meets the smog.
//! Slab towers stand among them with lit windows and blinking masts; flare
//! stacks burst into fire and light the smoke round them; an advertising
//! airship drifts across the sky, its screen cycling and its searchlights
//! sweeping the haze below; flying cars cross between the towers, and patrol
//! cars with them, strobing red and blue under a searchlight of their own;
//! and rain falls over all of it.
//!
//! A pixel is half a terminal cell, the upper or lower half block. Each is
//! worked out from where it is, the seed and the moment: what it shows — the
//! sky, the ground and its lights, a tower, a stack's fire, the airship, a car
//! — and how much smog, firelight, searchlight and rain falls on it. In
//! 24-bit colour those are mixed into a value; in the sixteen names each
//! pixel takes the one name that says what dominates it, since the sixteen
//! have no shades between.
//!
//! Everything is drawn in the theme's own colours: the city's lights and the
//! smog from its accent, the searchlights from its agent's colour, the fire
//! from its warning, accent and error colours, the screen from its title and
//! command colours, the towers from its frames.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::{darker, key, rgb};
use crate::theme::Theme;

/// Where the horizon lies, as a share of the pane's height from its top:
/// above the middle, since the city is seen from high above.
const HORIZON: f32 = 0.42;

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

/// What a pixel shows, before the light falling on it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// The sky over the city, smoggier toward the horizon.
    Sky,
    /// The city's ground, between its lights: a glow at the horizon, dark
    /// toward the viewer.
    Ground,
    /// One of the city's lights, as bright as the share says.
    Light(f32),
    /// An avenue's light, with the traffic on it as bright as the share says.
    Avenue(f32),
    /// A tower's wall.
    Tower,
    /// A tower's lit window.
    Window(Tint),
    /// A light blinking on a tower's mast.
    Mast,
    /// A flare stack's chimney.
    Stack,
    /// A stack's fire, as hot as the share says.
    Fire(f32),
    /// The airship's hull, lit along its edge as the share says.
    Hull(f32),
    /// The airship's screen, showing the colour its pattern is at.
    Screen(Tint),
    /// A light on the airship or a car: white ahead, red behind.
    Lamp(Lamp),
    /// A car's body.
    Car,
}

/// What a window or the airship's screen is lit by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tint {
    /// A lamp, in the theme's accent.
    Lamp,
    /// A screen, in the theme's title colour.
    Screen,
    /// A sign, in the theme's command colour.
    Sign,
}

/// A small light on something that flies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lamp {
    Head,
    Tail,
    Red,
    Blue,
}

/// One pixel: what it shows, and each light falling on it, from nothing to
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
}

/// A tower: where it stands, in pixels, and its key.
#[derive(Debug, Clone, Copy)]
struct Tower {
    left: i64,
    right: i64,
    top: i64,
    base: i64,
    key: u64,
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

/// A searchlight: where its beam starts and the way it points now, and how
/// far it reaches.
#[derive(Debug, Clone, Copy)]
struct Beam {
    from: (f32, f32),
    way: (f32, f32),
    reach: f32,
}

/// The airship as it stands now: the middle of its hull and its half length
/// and half height, in pixels.
#[derive(Debug, Clone, Copy)]
struct Airship {
    centre: (f32, f32),
    half: (f32, f32),
}

/// A car crossing the sky: where its nose is, which way it flies, and
/// whether it is a patrol car.
#[derive(Debug, Clone, Copy)]
struct Car {
    x: i64,
    y: i64,
    rightward: bool,
    patrol: bool,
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
    avenues: Vec<f32>,
    millis: u64,
    seed: u64,
}

/// A pane coordinate as a float.
fn as_f32(n: i64) -> f32 {
    // Pane coordinates, which are under 65,536.
    #[allow(clippy::cast_precision_loss)]
    let n = n as f32;
    n
}

/// A float back as a pane coordinate, rounded down.
fn as_i64(n: f32) -> i64 {
    // Pane coordinates, rounded down, which are far inside an i64.
    #[allow(clippy::cast_possible_truncation)]
    let n = n.floor() as i64;
    n
}

/// A share from nothing to one of `n` out of `of`.
fn share(n: u64, of: u64) -> f32 {
    // Both are under a few million here, which an f32 holds closely enough.
    #[allow(clippy::cast_precision_loss)]
    let share = n as f32 / of.max(1) as f32;
    share
}

/// A number from nothing to one for the `n`th thing of the kind `salt` names.
fn unit(seed: u64, salt: u64, n: u64) -> f32 {
    share(key(seed, salt, n) % 10_000, 10_000)
}

/// A count from a key, below `below`, which must be more than nothing.
fn below(seed: u64, salt: u64, n: u64, below: i64) -> i64 {
    let below = u64::try_from(below.max(1)).unwrap_or(1);
    i64::try_from(key(seed, salt, n) % below).unwrap_or(0)
}

/// `n` as an index for a key.
fn index(n: i64) -> u64 {
    u64::try_from(n.max(0)).unwrap_or(0)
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
        let avenues = (0..7)
            .map(|n| (as_f32(n) - 3.0) * 1.1 + (unit(seed, 0xA7E, index(n)) - 0.5) * 0.4)
            .collect();
        Self {
            width,
            height,
            horizon,
            towers,
            stacks,
            beams,
            airship,
            cars,
            avenues,
            millis,
            seed,
        }
    }

    /// What the pixel at column `x`, pixel row `y` shows and what falls on it.
    fn sample(&self, x: i64, y: i64) -> Sample {
        let kind = self.kind(x, y);
        let haze = 1.0 - (as_f32((self.horizon - y).abs()) / as_f32(self.horizon.max(1))).min(1.0);
        let beam = match kind {
            Kind::Sky | Kind::Ground | Kind::Tower => self.beam_at(x, y),
            _ => 0.0,
        };
        Sample {
            kind,
            haze: haze * haze,
            glow: self.glow_at(x, y),
            beam,
            rain: rain(self.seed, x, y, self.millis),
        }
    }

    /// What is at a pixel, the nearest thing first: a car, the airship, a
    /// stack's fire, a tower, a stack, then the city or the sky.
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
        if let Some(tower) = self.towers.iter().rev().find(|tower| {
            (tower.left..tower.right).contains(&x) && (tower.top..tower.base).contains(&y)
        }) {
            return tower_at(*tower, x, y, self.seed, self.millis);
        }
        if self
            .stacks
            .iter()
            .any(|stack| stack.x == x && (stack.top..stack.base).contains(&y))
        {
            return Kind::Stack;
        }
        if y < self.horizon {
            return Kind::Sky;
        }
        self.ground(x, y)
    }

    /// The city's ground at a pixel below the horizon: an avenue's light, a
    /// light of the city, or the dark between them.
    fn ground(&self, x: i64, y: i64) -> Kind {
        let below = as_f32(y - self.horizon) + 0.5;
        let middle = as_f32(self.width) / 2.0;
        // Each avenue runs from the vanishing point toward the viewer, as a
        // line whose slope is its own.
        let across = (as_f32(x) + 0.5 - middle) / below;
        if let Some(avenue) = self
            .avenues
            .iter()
            .position(|slope| (across - slope).abs() * below < 0.55)
        {
            // Traffic flows along it: bright where a car is, every few
            // pixels, moving toward the viewer on one side and away on the
            // other.
            let lane = index(i64::try_from(avenue).unwrap_or(0));
            let toward = lane.is_multiple_of(2);
            let pace = (self.millis / 70) % 9;
            let step = index(y).wrapping_add(if toward { 9 - pace } else { pace });
            let car = step % 9 < 2;
            return Kind::Avenue(if car { 1.0 } else { 0.55 });
        }
        let depth = below / as_f32(self.height - self.horizon).max(1.0);
        // Far off, the lights crowd into a glow: one in two pixels at the
        // horizon, one in forty near the viewer, where the dark between
        // the avenues is what says how near it is.
        let crowd = 0.025 + 0.5 * (1.0 - depth).powi(4);
        let n = index(x).wrapping_mul(0x1_0001).wrapping_add(index(y));
        let roll = unit(self.seed, 0x6123, n);
        if roll < crowd {
            let pace = 15_000 + key(self.seed, 0x6EA5, n) % 30_000;
            let epoch = self.millis.wrapping_add(key(self.seed, 0x6E0F, n) % pace) / pace;
            let on = !key(self.seed, 0x6E11, n ^ epoch).is_multiple_of(9);
            if on {
                let near = 1.0 - 0.45 * depth;
                return Kind::Light((0.35 + 0.65 * unit(self.seed, 0x6B21, n)) * near);
            }
        }
        Kind::Ground
    }

    /// The airship at a pixel: its screen, its lamps or its hull.
    fn airship_at(&self, x: i64, y: i64) -> Option<Kind> {
        let ship = self.airship;
        let (dx, dy) = (
            as_f32(x) + 0.5 - ship.centre.0,
            as_f32(y) + 0.5 - ship.centre.1,
        );
        let (nx, ny) = (dx / ship.half.0, dy / ship.half.1);
        let inside = nx * nx + ny * ny;
        if inside > 1.0 {
            // The gondola under the middle of the hull.
            let under = dy > 0.0 && dy < ship.half.1 + 1.5 && dx.abs() < ship.half.0 * 0.12;
            return under.then_some(Kind::Hull(0.2));
        }
        // Running lights at either end, blinking.
        let blink = (self.millis / 600).is_multiple_of(2);
        if blink && ny.abs() < 0.35 && nx.abs() > 0.9 {
            return Some(Kind::Lamp(if nx < 0.0 { Lamp::Red } else { Lamp::Head }));
        }
        if nx.abs() < 0.48 && ny.abs() < 0.55 {
            return Some(Kind::Screen(screen(nx, ny, self.millis)));
        }
        // The hull is lit along its top by the smog's glow beneath it.
        Some(Kind::Hull((-ny).max(0.0) * 0.6 + 0.1))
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
                let wide = 0.6 + along * 0.16;
                let core = (1.0 - across / wide).max(0.0);
                core * (1.0 - along / beam.reach)
            })
            .fold(0.0, f32::max)
    }
}

/// The slab towers standing over the city, far ones first so a nearer one
/// is drawn over them: each smaller the further it stands, some rising well
/// clear of the rest.
fn towers(seed: u64, width: i64, height: i64, horizon: i64) -> Vec<Tower> {
    let count = (width / 14).clamp(3, 16);
    let mut towers: Vec<(f32, Tower)> = (0..count)
        .map(|n| {
            let n = index(n);
            // How near it stands, from the horizon (0) to the viewer (1).
            let near = unit(seed, 0x7EA2, n).powf(1.6);
            let base = horizon + as_i64(near * as_f32(height - horizon) * 0.75) + 1;
            let scale = 0.35 + near * 1.3;
            let wide = (as_f32(2 + below(seed, 0x71DE, n, 4)) * scale).max(2.0);
            let tall_share = 0.18 + 0.32 * unit(seed, 0x7A11, n);
            let tall = (as_f32(height) * tall_share * scale).max(4.0);
            let x = below(seed, 0x7C0A, n, width);
            let tower = Tower {
                left: x,
                right: x + as_i64(wide),
                top: (base - as_i64(tall)).max(1),
                base,
                key: key(seed, 0x70E5, n),
            };
            (near, tower)
        })
        .collect();
    towers.sort_by(|a, b| a.0.total_cmp(&b.0));
    towers.into_iter().map(|(_, tower)| tower).collect()
}

/// What a tower shows at a pixel: a mast light blinking on its roof, a lit
/// window on a grid of every other column and row, or its wall.
fn tower_at(tower: Tower, x: i64, y: i64, seed: u64, millis: u64) -> Kind {
    let middle = (tower.left + tower.right - 1) / 2;
    if y == tower.top && x == middle && (millis / 900 + tower.key % 7).is_multiple_of(3) {
        return Kind::Mast;
    }
    let (across, down) = (x - tower.left, y - tower.top);
    let inner = across >= 1 && x < tower.right - 1 && down >= 2;
    if !inner || across % 2 == 0 || down % 2 == 1 {
        return Kind::Tower;
    }
    let n = index(across * 997 + down);
    let pace = 20_000 + key(seed, tower.key, n) % 40_000;
    let epoch = millis.wrapping_add(key(seed, tower.key ^ 0xE90C, n) % pace) / pace;
    match key(seed, tower.key ^ 0x11A7, n ^ epoch.wrapping_mul(0x9E37)) % 100 {
        0..=33 => Kind::Window(Tint::Lamp),
        34..=42 => Kind::Window(Tint::Screen),
        43 => Kind::Window(Tint::Sign),
        _ => Kind::Tower,
    }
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
            let every = 7_000 + n * 2_300;
            let phase = share(millis.wrapping_add(key(seed, 0xBE11, n)) % every, every);
            let angle = 0.55 * (phase * std::f32::consts::TAU).sin();
            Beam {
                from: (
                    ship.centre.0 + along * ship.half.0,
                    ship.centre.1 + ship.half.1 * 0.8,
                ),
                way: (angle.sin(), angle.cos()),
                reach: as_f32(height) * 0.7,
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
    }
}

/// The cars crossing the sky, between the airship and the horizon: one to
/// every forty columns or so, one in three of them a patrol car, each at a
/// height and pace of its own.
fn cars(seed: u64, width: i64, horizon: i64, millis: u64) -> Vec<Car> {
    let count = (width / 40).clamp(2, 6);
    (0..count)
        .map(|n| {
            let n = index(n);
            let rightward = key(seed, 0xCA2D, n).is_multiple_of(2);
            let y = horizon * 45 / 100 + below(seed, 0xCA21, n, horizon * 50 / 100 + 1);
            // Twelve to thirty columns a second, round a track a little
            // wider than the pane so each spends a while off it.
            let per_column = 33 + key(seed, 0xCA5E, n) % 50;
            let track = index(width) + 40;
            let at = millis.wrapping_add(key(seed, 0xCA0F, n)) / per_column % track;
            let along = i64::try_from(at).unwrap_or(0) - 20;
            let x = if rightward { along } else { width - 1 - along };
            Car {
                x,
                y,
                rightward,
                patrol: n % 3 == 1,
            }
        })
        .collect()
}

/// A car at a pixel: its lamp ahead, its body, and behind it a tail light,
/// or on a patrol car a strobe on its roof, red and blue in turn.
fn car_at(car: Car, x: i64, y: i64, millis: u64) -> Option<Kind> {
    let back = if car.rightward { -1 } else { 1 };
    let behind = (x - car.x) * back;
    match (y - car.y, behind) {
        (0, 0) => Some(Kind::Lamp(Lamp::Head)),
        (0, 1 | 2) => Some(Kind::Car),
        (0, 3) => Some(Kind::Lamp(Lamp::Tail)),
        (-1, 1 | 2) if car.patrol => {
            let red = (millis / STROBE).is_multiple_of(2) == (behind == 1);
            Some(Kind::Lamp(if red { Lamp::Red } else { Lamp::Blue }))
        }
        _ => None,
    }
}

/// The airship's screen at a point on it, across and down from its middle,
/// from minus a half to a half: bands of colour sliding across it, and every
/// so often the whole screen in one colour, as an advertisement cycles.
fn screen(across: f32, down: f32, millis: u64) -> Tint {
    let cycle = (millis / 4_000) % 3;
    let slide = share(millis % 2_000, 2_000);
    let band = ((across + down * 0.6) * 3.0 + slide * 3.0).rem_euclid(3.0);
    match cycle {
        0 => Tint::Sign,
        1 if band < 1.0 => Tint::Screen,
        1 => Tint::Sign,
        _ if band < 1.5 => Tint::Lamp,
        _ => Tint::Screen,
    }
}

/// How much of a streak of rain is at a pixel: thin streaks slanting a
/// little as they fall, quickly.
fn rain(seed: u64, x: i64, y: i64, millis: u64) -> f32 {
    let fall = i64::try_from(millis / 25 % 1_000_000).unwrap_or(0);
    let slant = (y + fall) / 3;
    let column = x + slant;
    let lane = key(seed, 0x2A1B, index(column.rem_euclid(1 << 20)));
    if !lane.is_multiple_of(5) {
        return 0.0;
    }
    let length = 3 + i64::try_from(lane % 4).unwrap_or(0);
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
    ground: [f32; 3],
    ground_far: [f32; 3],
    lights: [f32; 3],
    tower: [f32; 3],
    fire: [[f32; 3]; 3],
    firelight: [f32; 3],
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
        let channels = |colour: Color| rgb(colour).map(|(r, g, b)| [r, g, b].map(f32::from));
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
        Self {
            deep,
            night: lerp(night, frame, 0.12),
            smog: lerp(night, hot, 0.34),
            ground: shade,
            ground_far: lerp(night, hot, 0.22),
            lights: hot,
            tower: lerp(shade, frame, 0.35),
            fire: [del, hot, lerp(warn, [255.0; 3], 0.35)],
            firelight: lerp(hot, del, 0.30),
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
        let base = match sample.kind {
            Kind::Sky => lerp(self.night, self.smog, sample.haze),
            Kind::Ground => lerp(self.ground, self.ground_far, sample.haze),
            Kind::Light(bright) => lerp(
                lerp(self.ground, self.ground_far, sample.haze),
                self.lights,
                bright * 0.85,
            ),
            Kind::Avenue(bright) => lerp(self.ground_far, self.lights, bright),
            Kind::Tower | Kind::Stack => lerp(self.tower, self.smog, sample.haze * 0.25),
            Kind::Window(tint) => lerp(self.tower, self.window(tint), 0.75),
            Kind::Mast => self.fire[0],
            Kind::Fire(heat) => {
                let [cool, warm, hottest] = self.fire;
                return match heat < 0.5 {
                    true => lerp(cool, warm, heat * 2.0),
                    false => lerp(warm, hottest, (heat - 0.5) * 2.0),
                };
            }
            Kind::Hull(lit) => lerp(self.hull, self.smog, lit),
            Kind::Screen(tint) => lerp(self.window(tint), self.white, 0.15),
            Kind::Lamp(lamp) => {
                return match lamp {
                    Lamp::Head => self.white,
                    Lamp::Tail | Lamp::Red => self.strobe[0],
                    Lamp::Blue => self.strobe[1],
                };
            }
            Kind::Car => self.hull,
        };
        let base = lit(base, self.firelight, sample.glow * 0.55);
        let base = lit(base, self.searchlight, sample.beam * 0.45);
        lit(base, self.rain, sample.rain * 0.18)
    }

    fn window(&self, tint: Tint) -> [f32; 3] {
        match tint {
            Tint::Lamp => self.windows[0],
            Tint::Screen => self.windows[1],
            Tint::Sign => self.windows[2],
        }
    }

    /// A pixel's colour in the sixteen names: the one that says what
    /// dominates it.
    fn named_colour(&self, sample: Sample, x: i64, y: i64) -> Color {
        let t = &self.theme;
        let checker = (x + y) % 2 == 0;
        match sample.kind {
            Kind::Sky | Kind::Ground | Kind::Tower if sample.beam > 0.5 && checker => Color::Gray,
            Kind::Sky if sample.rain > 0.6 => Color::DarkGray,
            Kind::Sky if sample.haze > 0.92 && checker => Color::DarkGray,
            Kind::Sky | Kind::Ground | Kind::Car => Color::Black,
            Kind::Light(bright) if bright > 0.6 => t.hot,
            Kind::Light(_) => darker(t.hot),
            Kind::Avenue(bright) if bright > 0.9 => t.warn,
            Kind::Avenue(_) => t.hot,
            Kind::Tower | Kind::Stack => Color::DarkGray,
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

/// `a` moved toward `b` by `share`.
fn lerp(a: [f32; 3], b: [f32; 3], share: f32) -> [f32; 3] {
    let share = share.clamp(0.0, 1.0);
    [0, 1, 2].map(|at| a[at] + (b[at] - a[at]) * share)
}

/// `light` laid onto `base` at `amount`, as light adds: never past white.
fn lit(base: [f32; 3], light: [f32; 3], amount: f32) -> [f32; 3] {
    let amount = amount.max(0.0);
    [0, 1, 2].map(|at| (base[at] + light[at] * amount).min(255.0))
}

/// A mixed colour as the value a terminal draws.
fn value(colour: [f32; 3]) -> Color {
    let channel = |c: f32| {
        let c = c.round().clamp(0.0, 255.0);
        // Rounded and clamped to a byte above, so the cast loses nothing.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let c = c as u8;
        c
    };
    Color::Rgb(channel(colour[0]), channel(colour[1]), channel(colour[2]))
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

    use crate::theme::{Depth, NEXUS};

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
        let tints: std::collections::HashSet<_> = moments(0, 12_000)
            .map(|millis| format!("{:?}", screen(0.1, 0.0, millis)))
            .collect();
        assert!(tints.len() >= 2, "{tints:?}");
        let frame = (0..AIRSHIP_CROSSING)
            .step_by(1_000)
            .map(|millis| Frame::new(120, 60, millis, 7))
            .find(|frame| (20.0..100.0).contains(&frame.airship.centre.0))
            .expect("the airship is over the pane some of the time");
        let (x, y) = frame.airship.centre;
        assert!(matches!(frame.kind(as_i64(x), as_i64(y)), Kind::Screen(_)));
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

    /// A patrol car's strobe is red and blue at once, one on each of its two
    /// cells, and the two change places as it flashes.
    #[test]
    fn a_patrol_car_strobes_red_and_blue_and_lights_the_city_below_it() {
        let car = Car {
            x: 50,
            y: 10,
            rightward: true,
            patrol: true,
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
        assert_ne!(drawn(&NEXUS, 10_000), drawn(&NEXUS, 10_300));
    }

    /// The city is lit in the theme's own accent, so a theme laid over
    /// `nexus` relights it.
    #[test]
    fn the_city_is_lit_in_the_themes_own_colours() {
        let sixteen = NEXUS.at(Depth::Sixteen);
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

        let relit = NEXUS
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

    /// The clock is the epoch's milliseconds, or as many as a `u64` holds
    /// where it is further off than that: no moment overflows a phase.
    #[test]
    fn any_moment_the_clock_can_say_is_drawn() {
        for millis in [u64::MAX, u64::MAX - 1, 1 << 63, 1_764_500_000_000] {
            let _ = drawn(&NEXUS, millis);
            let _ = drawn(&NEXUS.at(Depth::TrueColour), millis);
        }
    }
}
