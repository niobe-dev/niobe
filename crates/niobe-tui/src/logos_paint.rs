// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A level Logos laid out, painted in box characters once, as Logos'
//! `logos graph` paints it: each line traced through the cells it crosses,
//! the glyph of a cell chosen by the ways lines leave it, an arrow at each
//! line's end, then the boxes over the lines, rounded, and a `┬` where a line
//! leaves a box's foot.
//!
//! The canvas is painted when the level is read, not for each frame: a frame
//! copies the cells on screen. Each cell says what it belongs to — a line, or
//! the frame of which box — so the view colours a box by its figures and the
//! chosen box apart. A box's name is not painted here: it is text a clone
//! brought, which the view draws through the text layer.

use crate::logos::Boxes;

/// The largest canvas painted, in cells: a level of 40 parts is a few
/// thousand. A layout past it is not drawn but listed.
pub(crate) const MOST_CELLS: usize = 1 << 21;

/// What one cell of the canvas holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cell {
    pub(crate) glyph: char,
    /// The box whose frame it is part of, by its place in [`Boxes::boxes`];
    /// `None` for a line, an arrow or nothing.
    pub(crate) frame: Option<usize>,
}

const EMPTY: Cell = Cell {
    glyph: ' ',
    frame: None,
};

/// A level painted: its size and its cells, row after row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Canvas {
    pub(crate) columns: usize,
    pub(crate) rows: usize,
    cells: Vec<Cell>,
}

const RIGHT: u8 = 1;
const LEFT: u8 = 2;
const DOWN: u8 = 4;
const UP: u8 = 8;

impl Canvas {
    /// `boxes` painted; `None` where its size is past [`MOST_CELLS`].
    pub(crate) fn painted(boxes: &Boxes) -> Option<Self> {
        let columns = usize::try_from(boxes.columns).ok()?;
        let rows = usize::try_from(boxes.rows).ok()?;
        if columns.checked_mul(rows)? > MOST_CELLS {
            return None;
        }
        let mut canvas = Self {
            columns,
            rows,
            cells: vec![EMPTY; columns * rows],
        };
        let mut ways = vec![0_u8; canvas.cells.len()];
        for line in &boxes.lines {
            for pair in line.cells.windows(2) {
                canvas.trace(&mut ways, pair[0], pair[1]);
            }
        }
        for (cell, way) in canvas.cells.iter_mut().zip(&ways) {
            if *way != 0 {
                cell.glyph = glyph(*way);
            }
        }
        for line in &boxes.lines {
            if let Some(&end) = line.cells.last() {
                canvas.put(end, if line.rises { '▲' } else { '▼' }, None);
            }
        }
        for (at, placed) in boxes.boxes.iter().enumerate() {
            canvas.frame(
                at,
                (placed.column, placed.row),
                (placed.width, placed.height),
            );
        }
        for line in &boxes.lines {
            if let Some(&(column, row)) = line.cells.first() {
                let beside = |row: Option<u32>| row.and_then(|row| canvas.get((column, row)));
                let above = beside(row.checked_sub(1));
                let below = beside(row.checked_add(1));
                if line.rises && below.is_some_and(|cell| cell.glyph == '─') {
                    canvas.glyph_at((column, row.saturating_add(1)), '┴');
                } else if !line.rises && above.is_some_and(|cell| cell.glyph == '─') {
                    canvas.glyph_at((column, row.saturating_sub(1)), '┬');
                }
            }
        }
        Some(canvas)
    }

    /// The cell at `column`, `row`; `None` off the canvas.
    pub(crate) fn get(&self, (column, row): (u32, u32)) -> Option<Cell> {
        self.index((column, row))
            .and_then(|at| self.cells.get(at).copied())
    }

    fn index(&self, (column, row): (u32, u32)) -> Option<usize> {
        let (column, row) = (usize::try_from(column).ok()?, usize::try_from(row).ok()?);
        (column < self.columns && row < self.rows).then(|| row * self.columns + column)
    }

    fn put(&mut self, at: (u32, u32), glyph: char, frame: Option<usize>) {
        if let Some(cell) = self.index(at).and_then(|at| self.cells.get_mut(at)) {
            *cell = Cell { glyph, frame };
        }
    }

    /// `glyph` in place of what is at `at`, keeping whose frame it is.
    fn glyph_at(&mut self, at: (u32, u32), glyph: char) {
        if let Some(cell) = self.index(at).and_then(|at| self.cells.get_mut(at)) {
            cell.glyph = glyph;
        }
    }

    /// Marks each cell from `start` to `end`, a straight run, with the ways
    /// the line leaves it; a run that is not straight marks nothing.
    fn trace(&self, ways: &mut [u8], start: (u32, u32), end: (u32, u32)) {
        let (out, into) = match (end.0.cmp(&start.0), end.1.cmp(&start.1)) {
            (std::cmp::Ordering::Greater, std::cmp::Ordering::Equal) => (RIGHT, LEFT),
            (std::cmp::Ordering::Less, std::cmp::Ordering::Equal) => (LEFT, RIGHT),
            (std::cmp::Ordering::Equal, std::cmp::Ordering::Greater) => (DOWN, UP),
            (std::cmp::Ordering::Equal, std::cmp::Ordering::Less) => (UP, DOWN),
            _ => return,
        };
        let step = |(column, row): (u32, u32)| -> Option<(u32, u32)> {
            match out {
                RIGHT => column.checked_add(1).map(|column| (column, row)),
                LEFT => column.checked_sub(1).map(|column| (column, row)),
                DOWN => row.checked_add(1).map(|row| (column, row)),
                _ => row.checked_sub(1).map(|row| (column, row)),
            }
        };
        let mut at = start;
        // A run longer than the canvas is cut where it leaves it.
        while at != end {
            let Some(index) = self.index(at) else {
                return;
            };
            ways[index] |= out;
            let Some(next) = step(at) else {
                return;
            };
            at = next;
            if let Some(index) = self.index(at) {
                ways[index] |= into;
            }
        }
    }

    /// The frame of box `at`, its inside cleared.
    fn frame(&mut self, at: usize, (left, top): (u32, u32), (width, height): (u32, u32)) {
        if width < 2 || height < 2 {
            return;
        }
        let right = left.saturating_add(width - 1);
        let bottom = top.saturating_add(height - 1);
        // Only the cells on the canvas are visited, whatever size the layout
        // claims for a box.
        let last = |size: usize| u32::try_from(size.saturating_sub(1)).unwrap_or(u32::MAX);
        let (last_column, last_row) = (last(self.columns), last(self.rows));
        for row in top..=bottom.min(last_row) {
            for column in left..=right.min(last_column) {
                let glyph = match (column == left, column == right, row == top, row == bottom) {
                    (true, _, true, _) => '╭',
                    (_, true, true, _) => '╮',
                    (true, _, _, true) => '╰',
                    (_, true, _, true) => '╯',
                    (_, _, true, _) | (_, _, _, true) => '─',
                    (true, _, _, _) | (_, true, _, _) => '│',
                    _ => ' ',
                };
                self.put((column, row), glyph, Some(at));
            }
        }
    }
}

/// The glyph of a cell lines leave by `ways`.
const fn glyph(ways: u8) -> char {
    match ways {
        RIGHT | LEFT | 3 => '─',
        DOWN | UP | 12 => '│',
        5 => '╭',
        6 => '╮',
        9 => '╰',
        10 => '╯',
        7 => '┬',
        11 => '┴',
        13 => '├',
        14 => '┤',
        _ => '┼',
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logos::{Placed, Route};

    fn rows(canvas: &Canvas) -> Vec<String> {
        (0..canvas.rows)
            .map(|row| {
                let line: String = (0..canvas.columns)
                    .map(|column| {
                        canvas
                            .get((column as u32, row as u32))
                            .map_or(' ', |cell| cell.glyph)
                    })
                    .collect();
                line.trim_end().to_owned()
            })
            .collect()
    }

    fn placed(part: &str, column: u32, row: u32, width: u32) -> Placed {
        Placed {
            part: part.to_owned(),
            column,
            row,
            width,
            height: 3,
        }
    }

    #[test]
    fn two_boxes_and_the_line_between_paint_as_logos_paints_them() {
        let boxes = Boxes {
            columns: 7,
            rows: 8,
            boxes: vec![placed("app", 0, 0, 7), placed("lib", 0, 5, 7)],
            lines: vec![Route {
                rises: false,
                cells: vec![(3, 3), (3, 4)],
            }],
        };
        let canvas = Canvas::painted(&boxes).expect("small enough");
        assert_eq!(
            rows(&canvas),
            [
                "╭─────╮",
                "│     │",
                "╰──┬──╯",
                "   │",
                "   ▼",
                "╭─────╮",
                "│     │",
                "╰─────╯"
            ]
        );
        assert_eq!(canvas.get((0, 0)).and_then(|cell| cell.frame), Some(0));
        assert_eq!(canvas.get((6, 7)).and_then(|cell| cell.frame), Some(1));
        assert_eq!(canvas.get((3, 3)).and_then(|cell| cell.frame), None);
    }

    #[test]
    fn a_line_that_turns_and_one_that_rises_take_the_glyphs_of_their_ways() {
        let boxes = Boxes {
            columns: 20,
            rows: 9,
            boxes: vec![placed("a", 0, 0, 5), placed("b", 10, 6, 5)],
            lines: vec![
                Route {
                    rises: false,
                    cells: vec![(2, 3), (2, 4), (12, 4), (12, 5)],
                },
                Route {
                    rises: true,
                    cells: vec![(13, 5), (13, 3)],
                },
            ],
        };
        let canvas = Canvas::painted(&boxes).expect("small enough");
        let painted = rows(&canvas);
        assert_eq!(
            painted[2..7],
            [
                "╰─┬─╯",
                "  │          ▲",
                "  ╰─────────╮│",
                "            ▼│",
                "          ╭──┴╮",
            ]
        );
    }

    #[test]
    fn a_layout_past_the_most_cells_is_not_painted_and_a_route_off_the_canvas_is_cut() {
        let huge = Boxes {
            columns: u32::MAX,
            rows: u32::MAX,
            boxes: Vec::new(),
            lines: Vec::new(),
        };
        assert_eq!(Canvas::painted(&huge), None);
        let off = Boxes {
            columns: 4,
            rows: 2,
            boxes: vec![placed("far", u32::MAX - 1, u32::MAX - 1, 9)],
            lines: vec![Route {
                rises: false,
                cells: vec![(1, 0), (u32::MAX, 0), (u32::MAX, u32::MAX)],
            }],
        };
        let canvas = Canvas::painted(&off).expect("small enough");
        assert_eq!(rows(&canvas), [" ───", ""]);
    }
}
