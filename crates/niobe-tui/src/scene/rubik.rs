// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The cube `classic` shows in the session pane before anything has
//! happened in it: a Rubik's cube on the pane's own blue, turning slowly so
//! that three of its faces show, that solves itself a face turn at a time,
//! rests solved while its pieces drift apart and come back together, and
//! shuffles itself again.
//!
//! Each round of it is worked out from the clock: the round's scramble is
//! drawn from the seed and the round's number, and the cube starts the round
//! scrambled by it. It plays the scramble backwards, a quarter turn at a
//! time, until it is solved; rests; then plays the next round's scramble
//! forwards, quickly, which leaves it as the next round starts. Where the
//! cube stands at any moment is the solved cube with the turns before that
//! moment applied, and the turn under way turned part of the way — so two
//! draws at one moment draw one frame, and nothing is kept between them.
//!
//! The cube is twenty-seven pieces, each a black block with a sticker on
//! every face of it on the cube's outside, each a pair of triangles seen in
//! perspective and filled a pixel at a time, the nearest kept at each
//! pixel. A pixel is half a cell, the upper or lower half block, as tall
//! against its width as the terminal's cell says, so the cube is square on
//! any font. Lit from the upper left in front, the stickers are shaded in
//! 24-bit colour by how squarely they face the light, with a glint where
//! they mirror it; in the sixteen names each sticker is its colour whole, as
//! a cube's flat stickers are, and the black between them draws the grid.
//!
//! The six colours are the theme's: the operator's, the agent's, lines
//! added, the tools', lines removed and the warning's — on `classic` white,
//! yellow, green, cyan, red and brown, CGA's orange — so a theme laid over
//! `classic` recolours the cube. The cube hangs clear of whatever is laid
//! over the pane's corner — the greeting, and the row under it saying no
//! backend is attached — beside it or under it, whichever leaves it larger.

use std::f32::consts::TAU;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use super::{channels, key, value};
use crate::theme::Theme;

/// How far the eye is from the cube's middle, in pieces.
const DISTANCE: f32 = 14.0;

/// How much of the scene the room holds at the least, either side of the
/// cube's middle and above and below it, in pieces: the cube whole at any
/// angle, its pieces drifted apart.
const HALF: f32 = 3.0;

/// The fewest pixels to a piece the cube is drawn at: fewer draw stickers
/// nobody can tell apart.
const FEWEST: f32 = 2.5;

/// How many quarter turns a scramble is.
const MOVES: u64 = 16;

/// How long each turn takes while the cube solves itself, and while it
/// shuffles itself, in milliseconds: the first a turn you can follow, the
/// second a shuffle.
const SOLVING: u64 = 700;
const SHUFFLING: u64 = 200;

/// How long the cube rests solved, its pieces drifting apart and back, in
/// milliseconds.
const REST: u64 = 3_000;

/// How far apart the pieces drift at the most while the cube rests, in
/// pieces.
const DRIFT: f32 = 0.35;

/// How much of a turn's time the turning takes; the rest it holds still,
/// so one turn reads apart from the next.
const TURNING: f32 = 0.8;

/// How long the cube takes to turn once about its upright, in milliseconds.
const SPIN: u64 = 26_000;

/// How far the cube is tipped toward the eye, so its top shows, in radians.
const TIP: f32 = 0.5;

/// How big a piece's black block is, from its middle to a face, and how far
/// out its stickers stand and how big they are: a piece is one across, so
/// the black between two stickers is a little under a fifth of one.
const BLOCK: f32 = 0.48;
const STICKER_OUT: f32 = 0.49;
const STICKER: f32 = 0.4;

/// How sharp a glint is: the power the closeness of a surface to mirroring
/// the light at the eye is raised to.
const SHINE: i32 = 30;

/// The length of one round: solving, resting and shuffling.
const ROUND: u64 = MOVES * SOLVING + REST + MOVES * SHUFFLING;

type Vector = [f32; 3];

fn add(a: Vector, b: Vector) -> Vector {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(a: Vector, by: f32) -> Vector {
    [a[0] * by, a[1] * by, a[2] * by]
}

fn dot(a: Vector, b: Vector) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn unit(a: Vector) -> Vector {
    let length = dot(a, a).sqrt();
    match length > f32::EPSILON {
        true => scale(a, 1.0 / length),
        false => [0.0, 0.0, 1.0],
    }
}

/// `v` turned by `by` radians about axis `axis`, the right way round.
fn about(v: Vector, axis: usize, by: f32) -> Vector {
    let (sin, cos) = by.sin_cos();
    let (b, c) = ((axis + 1) % 3, (axis + 2) % 3);
    let mut turned = v;
    turned[b] = v[b] * cos - v[c] * sin;
    turned[c] = v[b] * sin + v[c] * cos;
    turned
}

/// A whole number from `n`, for a cube's coordinates and turns.
fn float(n: i8) -> f32 {
    f32::from(n)
}

/// A quarter turn of one layer: about `axis`, of the layer whose pieces
/// stand at `layer` along it, the right way round about the axis where
/// `way` is one and the other where it is minus one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Move {
    axis: usize,
    layer: i8,
    way: i8,
}

impl Move {
    /// The same turn the other way, which undoes it.
    fn undone(self) -> Self {
        Self {
            way: -self.way,
            ..self
        }
    }

    /// Whether a piece at `at` turns with this layer.
    fn holds(self, at: [i8; 3]) -> bool {
        at[self.axis] == self.layer
    }

    /// `v` after this quarter turn.
    fn turn(self, v: [i8; 3]) -> [i8; 3] {
        let (b, c) = ((self.axis + 1) % 3, (self.axis + 2) % 3);
        let mut turned = v;
        turned[b] = -self.way * v[c];
        turned[c] = self.way * v[b];
        turned
    }
}

/// One of the cube's pieces: where it stood on the solved cube, where it
/// stands now and how it has been turned, as the columns of the turn that
/// takes where it stood to where it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Piece {
    home: [i8; 3],
    at: [i8; 3],
    axes: [[i8; 3]; 3],
}

impl Piece {
    /// `v`, a point of the solved cube on this piece, where the piece's
    /// turns have taken it.
    fn carry(&self, v: Vector) -> Vector {
        let [x, y, z] = self.axes.map(|axis| axis.map(float));
        add(add(scale(x, v[0]), scale(y, v[1])), scale(z, v[2]))
    }
}

/// The solved cube: every piece at home, unturned.
fn solved() -> Vec<Piece> {
    let layers = [-1_i8, 0, 1];
    layers
        .iter()
        .flat_map(|&x| layers.iter().flat_map(move |&y| layers.map(|z| [x, y, z])))
        .map(|home| Piece {
            home,
            at: home,
            axes: [[1, 0, 0], [0, 1, 0], [0, 0, 1]],
        })
        .collect()
}

/// `cube` with `turn` made.
fn turned(mut cube: Vec<Piece>, turn: Move) -> Vec<Piece> {
    for piece in cube.iter_mut().filter(|piece| turn.holds(piece.at)) {
        piece.at = turn.turn(piece.at);
        piece.axes = piece.axes.map(|axis| turn.turn(axis));
    }
    cube
}

/// The scramble of round `round`: [`MOVES`] quarter turns of the outer
/// layers, never two about one axis in a row, so none undoes the last.
fn scramble(seed: u64, round: u64) -> Vec<Move> {
    let mut moves: Vec<Move> = Vec::new();
    let mut n = 0;
    while u64::try_from(moves.len()).unwrap_or(MOVES) < MOVES {
        let roll = key(seed, 0x2B1C ^ round, n);
        n += 1;
        let axis = usize::try_from(roll % 3).unwrap_or(0);
        if moves.last().is_some_and(|last| last.axis == axis) {
            continue;
        }
        moves.push(Move {
            axis,
            layer: if roll >> 8 & 1 == 0 { -1 } else { 1 },
            way: if roll >> 9 & 1 == 0 { -1 } else { 1 },
        });
    }
    moves
}

/// The cube as it stands at a moment: its pieces before the turn under way,
/// that turn and how far through it is, from nothing to a quarter turn, and
/// how far its pieces have drifted apart.
struct Moment {
    pieces: Vec<Piece>,
    turning: Option<(Move, f32)>,
    drift: f32,
}

/// `cube` with `moves` made one after another.
fn played(cube: Vec<Piece>, moves: impl IntoIterator<Item = Move>) -> Vec<Piece> {
    moves.into_iter().fold(cube, turned)
}

/// How far through a turn `into` of `every` milliseconds in is: eased in and
/// out over the first [`TURNING`] of it, still for the rest.
fn eased(into: u64, every: u64) -> f32 {
    let into = super::share(into, every) / TURNING;
    let t = into.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Where the cube stands `into` its round `round`, from `seed`.
fn moment(seed: u64, round: u64, into: u64) -> Moment {
    let this = scramble(seed, round);
    let solving: Vec<Move> = this.iter().rev().map(|turn| turn.undone()).collect();
    let solve_for = MOVES * SOLVING;
    if into < solve_for {
        let done = usize::try_from(into / SOLVING).unwrap_or(0);
        let pieces = played(
            played(solved(), this.iter().copied()),
            solving[..done].iter().copied(),
        );
        return Moment {
            pieces,
            turning: solving
                .get(done)
                .map(|turn| (*turn, eased(into % SOLVING, SOLVING))),
            drift: 0.0,
        };
    }
    let rested = into - solve_for;
    if rested < REST {
        let breath = (super::share(rested, REST) * TAU / 2.0).sin();
        return Moment {
            pieces: solved(),
            turning: None,
            drift: DRIFT * breath * breath,
        };
    }
    let shuffled = rested - REST;
    let next = scramble(seed, round.wrapping_add(1));
    let done = usize::try_from(shuffled / SHUFFLING)
        .unwrap_or(0)
        .min(next.len());
    Moment {
        pieces: played(solved(), next[..done].iter().copied()),
        turning: next
            .get(done)
            .map(|turn| (*turn, eased(shuffled % SHUFFLING, SHUFFLING))),
        drift: 0.0,
    }
}

/// Where the cube stands at `millis`, from `seed`.
fn at(seed: u64, millis: u64) -> Moment {
    moment(seed, millis / ROUND, millis % ROUND)
}

/// What a triangle is painted: the black of a piece, or one of the six
/// stickers' colours.
type Paint = usize;

/// The black a piece's block is painted.
const BODY: Paint = 6;

/// A corner of a triangle: where it is, and which way its face faces.
#[derive(Debug, Clone, Copy)]
struct Corner {
    at: Vector,
    facing: Vector,
}

/// A square of side twice `half` centred on `middle`, facing along `axis`
/// the way `side` says, as two triangles.
fn square(middle: Vector, axis: usize, side: f32, half: f32) -> [[Corner; 3]; 2] {
    let (b, c) = ((axis + 1) % 3, (axis + 2) % 3);
    let mut facing = [0.0; 3];
    facing[axis] = side;
    let corner = |u: f32, v: f32| {
        let mut at = middle;
        at[b] += u * half;
        at[c] += v * half;
        Corner { at, facing }
    };
    let [p, q, r, s] = [
        corner(-1.0, -1.0),
        corner(1.0, -1.0),
        corner(1.0, 1.0),
        corner(-1.0, 1.0),
    ];
    [[p, q, r], [p, r, s]]
}

/// The triangles of the piece that stood at `home` on the solved cube, where
/// it stood there: its black block, and a sticker on each face of it on the
/// cube's outside, painted the colour of the face of the cube it is on.
fn piece_mesh(home: [i8; 3]) -> Vec<([Corner; 3], Paint)> {
    let middle = home.map(float);
    let mut mesh = Vec::new();
    for axis in 0..3 {
        for side in [-1_i8, 1] {
            let mut out = middle;
            out[axis] += float(side) * BLOCK;
            for triangle in square(out, axis, float(side), BLOCK) {
                mesh.push((triangle, BODY));
            }
            if home[axis] == side {
                let mut out = middle;
                out[axis] += float(side) * STICKER_OUT;
                let paint = axis * 2 + usize::from(side > 0);
                for triangle in square(out, axis, float(side), STICKER) {
                    mesh.push((triangle, paint));
                }
            }
        }
    }
    mesh
}

/// How a surface is lit at a pixel: its paint, how squarely it faces the
/// light, with a light filling in from the other side, and its glint.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Lit {
    paint: Paint,
    diffuse: f32,
    glint: f32,
}

/// Where the light comes from: the upper left, in front.
fn light() -> Vector {
    unit([-0.55, 0.7, 0.6])
}

/// How a surface painted `paint` facing `facing` is lit.
fn shade(paint: Paint, facing: Vector) -> Lit {
    let facing = unit(facing);
    let halfway = unit(add(light(), [0.0, 0.0, 1.0]));
    let fill = dot(facing, unit([0.7, -0.3, 0.6])).max(0.0);
    Lit {
        paint,
        diffuse: (0.5 + 0.5 * dot(facing, light()).max(0.0) + 0.2 * fill).min(1.0),
        glint: dot(facing, halfway).max(0.0).powi(SHINE),
    }
}

/// The pixels the cube is drawn into, how near the surface kept at each is,
/// and how it is lit.
struct Canvas {
    width: usize,
    height: usize,
    /// How many pixels to a piece, across.
    per: f32,
    /// How many times taller than wide a pixel is.
    tall: f32,
    near: Vec<f32>,
    lit: Vec<Option<Lit>>,
}

/// A corner as it falls on the canvas: its pixel across and down, how near
/// the eye it is, and which way its face faces.
#[derive(Debug, Clone, Copy)]
struct Placed {
    x: f32,
    y: f32,
    near: f32,
    facing: Vector,
}

/// A count of pixels as a float.
fn pixels(n: usize) -> f32 {
    // A pane's pixels, well under the 2²⁴ an f32 counts exactly.
    #[allow(clippy::cast_precision_loss)]
    let n = n as f32;
    n
}

impl Canvas {
    fn new(width: usize, height: usize, per: f32, tall: f32) -> Self {
        Self {
            width,
            height,
            per,
            tall,
            near: vec![f32::NEG_INFINITY; width * height],
            lit: vec![None; width * height],
        }
    }

    /// Where the point `at` falls on the canvas, seen from in front of the
    /// cube's middle at [`DISTANCE`].
    fn place(&self, at: Vector, facing: Vector) -> Placed {
        let nearer = DISTANCE / (DISTANCE - at[2]).max(0.5);
        Placed {
            x: pixels(self.width) / 2.0 + at[0] * nearer * self.per,
            y: pixels(self.height) / 2.0 - at[1] * nearer * self.per / self.tall,
            near: at[2],
            facing,
        }
    }

    /// Fills the pixels whose middles `triangle` covers, where it is nearer
    /// than what is there, with its light.
    fn fill(&mut self, paint: Paint, [a, b, c]: [Placed; 3]) {
        let edge = |p: &Placed, q: &Placed, x: f32, y: f32| {
            (q.x - p.x) * (y - p.y) - (q.y - p.y) * (x - p.x)
        };
        let area = edge(&a, &b, c.x, c.y);
        if area.abs() < f32::EPSILON {
            return;
        }
        let lit = shade(paint, a.facing);
        let span = |values: [f32; 3], most: usize| {
            let low = values.into_iter().fold(f32::INFINITY, f32::min);
            let high = values.into_iter().fold(f32::NEG_INFINITY, f32::max);
            let (low, high) = (low.floor().max(0.0), high.ceil().min(pixels(most)));
            // Clamped to the canvas above, so each is a pixel's index.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let span = (low as usize, high.max(low) as usize);
            span
        };
        let (left, right) = span([a.x, b.x, c.x], self.width);
        let (top, bottom) = span([a.y, b.y, c.y], self.height);
        for y in top..bottom {
            for x in left..right {
                let (px, py) = (pixels(x) + 0.5, pixels(y) + 0.5);
                let weights = [
                    edge(&b, &c, px, py) / area,
                    edge(&c, &a, px, py) / area,
                    edge(&a, &b, px, py) / area,
                ];
                if weights.iter().any(|weight| *weight < 0.0) {
                    continue;
                }
                let near = weights[0] * a.near + weights[1] * b.near + weights[2] * c.near;
                let at = y * self.width + x;
                if near > self.near[at] {
                    self.near[at] = near;
                    self.lit[at] = Some(lit);
                }
            }
        }
    }

    /// The cube as it stands at `moment`, turned `spin` about its upright and
    /// tipped toward the eye, filled in.
    fn draw(&mut self, moment: &Moment, spin: f32) {
        let view = |v: Vector| about(about(v, 1, spin), 0, TIP);
        for piece in &moment.pieces {
            let turning = moment
                .turning
                .filter(|(turn, _)| turn.holds(piece.at))
                .map(|(turn, share)| (turn.axis, float(turn.way) * share * TAU / 4.0));
            let drift = scale(piece.at.map(float), moment.drift);
            let place = |v: Vector| {
                let v = add(piece.carry(v), drift);
                let v = turning.map_or(v, |(axis, by)| about(v, axis, by));
                view(v)
            };
            for (triangle, paint) in piece_mesh(piece.home) {
                let placed = triangle.map(|corner| {
                    let facing = place(corner.facing);
                    let facing = add(facing, scale(place([0.0; 3]), -1.0));
                    self.place(place(corner.at), facing)
                });
                self.fill(paint, placed);
            }
        }
    }

    fn at(&self, x: usize, y: usize) -> Option<Lit> {
        self.lit.get(y * self.width + x).copied().flatten()
    }
}

/// Where the cube is drawn in `area` with `over` left clear: the whole of it
/// where nothing is laid over it, and otherwise beside or under what is,
/// whichever draws it larger; with how many pixels to a piece it is drawn at
/// there, each pixel `tall` times taller than wide. `None` where it fits
/// nowhere.
fn room(area: Rect, over: Rect, tall: f32) -> Option<(Rect, f32)> {
    let per = |room: Rect| {
        let (wide, high) = (f32::from(room.width), 2.0 * f32::from(room.height));
        (wide / 2.0 / HALF).min(high * tall / 2.0 / HALF)
    };
    let over = over.intersection(area);
    let rooms = match over.is_empty() {
        true => vec![area],
        false => vec![
            Rect {
                x: over.right(),
                y: area.y,
                width: area.right() - over.right(),
                height: area.height,
            },
            Rect {
                x: area.x,
                y: over.bottom(),
                width: area.width,
                height: area.bottom() - over.bottom(),
            },
        ],
    };
    rooms
        .into_iter()
        .map(|room| (room, per(room)))
        .filter(|(_, per)| *per >= FEWEST)
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

/// The colours the cube is drawn in: values where the terminal draws them,
/// the sixteen names where it does not.
enum Ink {
    Deep {
        pane: [f32; 3],
        paints: [[f32; 3]; 7],
    },
    Sixteen {
        pane: Color,
        paints: [Color; 7],
    },
}

impl Ink {
    fn of(theme: &Theme) -> Self {
        // The faces along each axis, the low side first: left and right,
        // bottom and top, back and front; then the black of a piece.
        let paints = [
            theme.warn,
            theme.del,
            theme.agent,
            theme.user,
            theme.tool,
            theme.add,
            Color::Black,
        ];
        let values = paints.map(|paint| match paint {
            Color::Black => Some([0.0; 3]),
            other => channels(other),
        });
        match (channels(theme.pane_bg), values.iter().all(Option::is_some)) {
            (Some(pane), true) => Self::Deep {
                pane,
                paints: values.map(Option::unwrap_or_default),
            },
            _ => Self::Sixteen {
                pane: theme.pane_bg,
                paints,
            },
        }
    }

    /// The colour of a pixel that shows `lit`, or the pane where it shows
    /// nothing.
    fn colour(&self, lit: Option<Lit>) -> Color {
        match (self, lit) {
            (Self::Deep { pane, .. }, None) => value(*pane),
            (Self::Sixteen { pane, .. }, None) => *pane,
            (Self::Deep { paints, .. }, Some(lit)) => {
                let paint = paints.get(lit.paint).copied().unwrap_or_default();
                let glint = match lit.paint {
                    BODY => 0.25 * lit.glint,
                    _ => 0.7 * lit.glint,
                };
                value(add(scale(paint, lit.diffuse), scale([255.0; 3], glint)))
            }
            (Self::Sixteen { paints, pane }, Some(lit)) => {
                paints.get(lit.paint).copied().unwrap_or(*pane)
            }
        }
    }
}

/// Draws the cube into `area` of `buffer` as it stands at `millis`, from
/// `seed`, kept out of `over`, each pixel `tall` times taller than wide.
pub(super) fn draw(
    buffer: &mut Buffer,
    area: Rect,
    millis: u64,
    seed: u64,
    theme: &Theme,
    over: Rect,
    tall: f32,
) {
    let Some((room, per)) = room(area, over, tall) else {
        return;
    };
    let mut canvas = Canvas::new(
        usize::from(room.width),
        2 * usize::from(room.height),
        per,
        tall,
    );
    let spin = super::share(millis % SPIN, SPIN) * TAU;
    canvas.draw(&at(seed, millis), spin);
    let ink = Ink::of(theme);
    for (row, y) in (room.top()..room.bottom()).enumerate() {
        for (column, x) in (room.left()..room.right()).enumerate() {
            let (upper, lower) = (canvas.at(column, 2 * row), canvas.at(column, 2 * row + 1));
            if upper.is_none() && lower.is_none() {
                continue;
            }
            let (ink, paper) = (ink.colour(upper), ink.colour(lower));
            let (glyph, ink) = match ink == paper {
                true => (' ', paper),
                false => ('▀', ink),
            };
            buffer[(x, y)].set_char(glyph).set_fg(ink).set_bg(paper);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::theme::{Depth, classic};

    fn drawn(theme: &Theme, area: Rect, millis: u64, over: Rect) -> Buffer {
        let mut buffer = Buffer::empty(area);
        super::super::draw(
            &mut buffer,
            area,
            std::time::Duration::from_millis(millis),
            7,
            theme,
            over,
            None,
        );
        buffer
    }

    /// Every quarter turn made four times leaves the cube as it was.
    #[test]
    fn four_quarter_turns_of_a_layer_leave_the_cube_as_it_was() {
        for axis in 0..3 {
            for layer in [-1, 0, 1] {
                let turn = Move {
                    axis,
                    layer,
                    way: 1,
                };
                assert_eq!(played(solved(), [turn; 4]), solved());
                assert_ne!(played(solved(), [turn]), solved());
                assert_eq!(played(solved(), [turn, turn.undone()]), solved());
            }
        }
    }

    /// A turn takes the pieces of its layer and no others, and keeps every
    /// piece where a piece stands.
    #[test]
    fn a_turn_moves_the_pieces_of_its_layer_alone() {
        let turn = Move {
            axis: 1,
            layer: 1,
            way: 1,
        };
        let after = played(solved(), [turn]);
        for (before, after) in solved().iter().zip(&after) {
            assert_eq!(
                before.at == after.at,
                before.at[1] != 1 || before.at == [0, 1, 0]
            );
        }
        let mut places: Vec<[i8; 3]> = after.iter().map(|piece| piece.at).collect();
        places.sort_unstable();
        let mut home: Vec<[i8; 3]> = solved().iter().map(|piece| piece.at).collect();
        home.sort_unstable();
        assert_eq!(places, home);
    }

    /// The cube solves itself: scrambled as a round starts, solved once the
    /// scramble has been played back, and scrambled again by the end of the
    /// round as the next round starts.
    #[test]
    fn the_cube_solves_itself_and_shuffles_into_the_next_round() {
        for round in [0, 1, 7, u64::MAX / ROUND] {
            let start = moment(7, round, 0);
            assert_ne!(start.pieces, solved(), "round {round} starts scrambled");
            let rest = moment(7, round, MOVES * SOLVING + REST / 2);
            assert_eq!(rest.pieces, solved());
            assert!(rest.turning.is_none() && rest.drift > 0.0);
            let end = moment(7, round, ROUND - 1);
            let (turn, _) = end.turning.expect("the last shuffle turn is under way");
            let next = moment(7, round.wrapping_add(1), 0);
            assert_eq!(played(end.pieces, [turn]), next.pieces);
        }
    }

    /// No scramble turns about one axis twice in a row, so no turn undoes
    /// the one before it.
    #[test]
    fn a_scramble_never_turns_one_axis_twice_running() {
        for round in 0..50 {
            let moves = scramble(7, round);
            assert_eq!(moves.len(), usize::try_from(MOVES).expect("a few turns"));
            assert!(moves.windows(2).all(|pair| pair[0].axis != pair[1].axis));
        }
    }

    #[test]
    fn the_cube_hangs_clear_of_what_is_laid_over_the_pane() {
        let area = Rect::new(0, 0, 120, 30);
        let over = Rect::new(0, 0, 44, 6);
        for theme in [classic(), classic().at(Depth::TrueColour)] {
            for millis in [0, 5_000, MOVES * SOLVING + REST / 2] {
                let buffer = drawn(&theme, area, millis, over);
                let cube: Vec<(u16, u16)> = (0..30)
                    .flat_map(|y| (0..120).map(move |x| (x, y)))
                    .filter(|&(x, y)| {
                        let cell = &buffer[(x, y)];
                        cell.symbol() != " " || cell.bg != theme.pane_bg
                    })
                    .collect();
                assert!(cube.len() > 150, "{} cells of cube", cube.len());
                assert!(cube.iter().all(|&(x, y)| !over.contains((x, y).into())));
            }
        }
    }

    /// Solved and seen in the sixteen names, the cube shows three of its
    /// faces in their colours and the black between its stickers, and no
    /// colour that is not one of the sixteen.
    #[test]
    fn the_solved_cube_shows_three_faces_in_the_themes_colours() {
        let buffer = drawn(
            &classic(),
            Rect::new(0, 0, 120, 30),
            MOVES * SOLVING + 10,
            Rect::default(),
        );
        let seen: std::collections::HashSet<Color> = buffer
            .content()
            .iter()
            .flat_map(|cell| [cell.fg, cell.bg])
            .collect();
        let faces = [
            classic().warn,
            classic().del,
            classic().agent,
            classic().user,
            classic().tool,
            classic().add,
        ];
        let shown = faces.iter().filter(|face| seen.contains(face)).count();
        assert!((2..=4).contains(&shown), "{shown} faces in {seen:?}");
        assert!(seen.contains(&Color::Black));
        assert!(!seen.iter().any(|colour| matches!(colour, Color::Rgb(..))));
    }

    /// Seen face on, a face of the cube is as tall as it is wide on the
    /// screen, whatever shape the terminal's pixel is.
    #[test]
    fn a_face_of_the_cube_is_square_on_a_pixel_of_any_shape() {
        for tall in [1.0, 1.15, 1.4] {
            let mut canvas = Canvas::new(160, 160, 12.0, tall);
            let still = Moment {
                pieces: solved(),
                turning: None,
                drift: 0.0,
            };
            let mut flat = canvas_without_tip(&mut canvas, &still);
            flat.sort_unstable();
            let span = |pick: fn(&(usize, usize)) -> usize| {
                let low = flat.iter().map(pick).min().expect("a cube");
                let high = flat.iter().map(pick).max().expect("a cube");
                (high - low + 1) as f32
            };
            let (wide, high) = (span(|at| at.0), span(|at| at.1) * tall);
            assert!(
                (high / wide - 1.0).abs() < 0.08,
                "at {tall}: {wide} by {high}"
            );
        }
    }

    /// The pixels the front face of the solved cube, untipped and unturned,
    /// covers.
    fn canvas_without_tip(canvas: &mut Canvas, still: &Moment) -> Vec<(usize, usize)> {
        for piece in &still.pieces {
            for (triangle, paint) in piece_mesh(piece.home) {
                let placed = triangle.map(|corner| canvas.place(corner.at, corner.facing));
                canvas.fill(paint, placed);
            }
        }
        (0..canvas.height)
            .flat_map(|y| (0..canvas.width).map(move |x| (x, y)))
            .filter(|&(x, y)| canvas.at(x, y).is_some())
            .collect()
    }

    /// While a layer turns, the cube's look changes from one moment to the
    /// next; resting solved, its pieces drift apart and back.
    #[test]
    fn the_cube_moves_while_it_turns_and_breathes_while_it_rests() {
        let area = Rect::new(0, 0, 120, 30);
        let theme = classic().at(Depth::TrueColour);
        assert_ne!(
            drawn(&theme, area, 2_100, Rect::default()),
            drawn(&theme, area, 2_300, Rect::default())
        );
        let breath = |into: u64| at(7, MOVES * SOLVING + into).drift;
        assert!(breath(REST / 2) > breath(REST / 8));
        assert!(breath(REST / 2) <= DRIFT);
    }
}
