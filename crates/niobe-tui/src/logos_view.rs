// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The Logos view: the code graph one level at a time, as Logos laid it
//! out, each part's box coloured by one of its totals, and beside it a panel
//! of the facets of the part chosen, drawn by [`crate::logos_facets`]. Each is
//! a pane framed as the Session's are, the graph's with the keyboard, and a
//! drawing smaller than its pane stands in the middle of it.
//!
//! Every figure is Logos' answer as it came: a box's colour is its total
//! against the level's largest, and nothing is shared out or worked out
//! here. What Logos was not asked yet, or has not answered, reads as
//! being read; what it could not read says why.
//!
//! The view asks for a level when it is opened or entered, and for a part's
//! facets when it is chosen, at most one of each at a time: an answer that
//! comes for a level or a part no longer on screen is kept for when it is
//! again, and what is on screen then is asked for, so holding an arrow down
//! queues one request rather than one a box.

use std::collections::HashMap;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::logos::{Answer, Asked, Drawing, Facets, Level, LevelPart, Totals};
use crate::logos_facets::{dim, facet_lines, part_title};
use crate::logos_paint::Canvas;
use crate::text;
use crate::theme::Theme;
use crate::ui::{Border, draw_scrollbar, pane, stack_columns};

/// How many parts' facets are kept while the view is open, so going back to
/// a part shows it at once.
const FACETS_KEPT: usize = 64;

/// How many levels are kept, for the same reason.
const LEVELS_KEPT: usize = 16;

/// The rows a body needs before there is anything to frame: a pane's two
/// edges, a row in it, and the row of keys.
const LEAST_ROWS: u16 = 4;

/// What the boxes are coloured by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Colour {
    #[default]
    Tokens,
    Changes,
    Fixes,
    Decisions,
}

impl Colour {
    const fn next(self) -> Self {
        match self {
            Self::Tokens => Self::Changes,
            Self::Changes => Self::Fixes,
            Self::Fixes => Self::Decisions,
            Self::Decisions => Self::Tokens,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Tokens => "tokens, shared out",
            Self::Changes => "lines changed",
            Self::Fixes => "bug fixes",
            Self::Decisions => "decisions",
        }
    }

    const fn of(self, totals: &Totals) -> u64 {
        match self {
            Self::Tokens => totals.tokens,
            Self::Changes => totals.lines,
            Self::Fixes => totals.fixes,
            Self::Decisions => totals.decisions,
        }
    }
}

/// What Logos has answered for one thing asked.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reading<T> {
    Read(T),
    Failed(String),
}

/// A level read, with its canvas painted once.
#[derive(Debug, Clone)]
struct Shown {
    level: Level,
    /// The boxes painted, where the level is drawn in boxes and small enough.
    canvas: Option<Canvas>,
}

/// The Logos view's state.
#[derive(Debug, Default)]
pub(crate) struct LogosView {
    /// The parts gone into from the root, the last the level on screen.
    trail: Vec<String>,
    /// The levels read, by the part they are under (`None` the root's).
    levels: HashMap<Option<String>, Reading<Shown>>,
    /// The facets read, by part.
    facets: HashMap<String, Reading<Facets>>,
    /// The part chosen on each level, by the level.
    chosen: HashMap<Option<String>, String>,
    colour: Colour,
    /// Whether the panel lists every decision and each model's tokens by kind.
    detail: bool,
    /// How far the panel is scrolled.
    panel_scroll: usize,
    /// The top-left cell of the canvas on screen.
    offset: (u32, u32),
    /// What was asked and not answered yet: at most a level and a part.
    level_asked: Option<Option<String>>,
    part_asked: Option<String>,
    /// What the loop is to hand Logos next.
    wanted: Vec<Asked>,
}

impl LogosView {
    /// The level on screen, by the part it is under.
    fn at(&self) -> Option<String> {
        self.trail.last().cloned()
    }

    fn shown(&self) -> Option<&Shown> {
        match self.levels.get(&self.at()) {
            Some(Reading::Read(shown)) => Some(shown),
            Some(Reading::Failed(_)) | None => None,
        }
    }

    /// The part chosen on the level on screen: the one chosen last, or the
    /// level's first.
    fn chosen_part(&self) -> Option<&LevelPart> {
        let shown = self.shown()?;
        let named = self.chosen.get(&self.at());
        named
            .and_then(|named| shown.level.parts.iter().find(|part| &part.part == named))
            .or_else(|| shown.level.parts.first())
    }

    /// Asks for whatever on screen is neither read nor being read.
    fn want_what_is_shown(&mut self) {
        let at = self.at();
        if self.level_asked.is_none() && !self.levels.contains_key(&at) {
            self.level_asked = Some(at.clone());
            self.wanted.push(Asked::Level(at));
        }
        let part = self.chosen_part().map(|part| part.part.clone());
        if let Some(part) = part
            && self.part_asked.is_none()
            && !self.facets.contains_key(&part)
        {
            self.part_asked = Some(part.clone());
            self.wanted.push(Asked::Part(part));
        }
    }

    /// The view coming on screen.
    pub(crate) fn opened(&mut self) {
        self.want_what_is_shown();
    }

    /// What the loop is to ask Logos since it last asked.
    pub(crate) fn take_asks(&mut self) -> Vec<Asked> {
        std::mem::take(&mut self.wanted)
    }

    /// `answer` taken in, and what is on screen and not read asked for.
    pub(crate) fn answered(&mut self, answer: Answer) {
        match answer {
            Answer::Level { at, read } => {
                if self.level_asked.as_ref() == Some(&at) {
                    self.level_asked = None;
                }
                if self.levels.len() >= LEVELS_KEPT {
                    self.levels.clear();
                }
                let reading = match read {
                    Ok(level) => Reading::Read(Shown {
                        canvas: match &level.drawing {
                            Drawing::Boxes(boxes) => Canvas::painted(boxes),
                            Drawing::Matrix(_) => None,
                        },
                        level,
                    }),
                    Err(why) => Reading::Failed(why),
                };
                self.levels.insert(at, reading);
            }
            Answer::Part { part, read } => {
                if self.part_asked.as_ref() == Some(&part) {
                    self.part_asked = None;
                }
                if self.facets.len() >= FACETS_KEPT {
                    self.facets.clear();
                }
                let reading = match read {
                    Ok(facets) => Reading::Read(facets),
                    Err(why) => Reading::Failed(why),
                };
                self.facets.insert(part, reading);
            }
            // The Editor's, which the view never asks for.
            Answer::Marks { .. } => return,
        }
        self.want_what_is_shown();
    }

    /// Handles `key`; whether the view took it.
    pub(crate) fn on_key(&mut self, key: KeyEvent) -> bool {
        if !matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) {
            return false;
        }
        match key.code {
            KeyCode::Up => self.step(Way::Up),
            KeyCode::Down => self.step(Way::Down),
            KeyCode::Left => self.step(Way::Left),
            KeyCode::Right => self.step(Way::Right),
            KeyCode::Enter => self.go_in(),
            KeyCode::Backspace => self.go_out(),
            KeyCode::Char('c') => self.colour = self.colour.next(),
            KeyCode::Char('d') => {
                self.detail = !self.detail;
                self.panel_scroll = 0;
            }
            KeyCode::Char('r') => self.read_again(),
            KeyCode::PageDown => self.panel_scroll = self.panel_scroll.saturating_add(5),
            KeyCode::PageUp => self.panel_scroll = self.panel_scroll.saturating_sub(5),
            _ => return false,
        }
        self.want_what_is_shown();
        true
    }

    /// Goes into the chosen part, where it holds parts.
    fn go_in(&mut self) {
        let Some(part) = self.chosen_part().filter(|part| part.children > 0) else {
            return;
        };
        let part = part.part.clone();
        self.trail.push(part);
        self.offset = (0, 0);
        self.panel_scroll = 0;
    }

    /// Comes out to the level holding this one, the part come out of chosen.
    fn go_out(&mut self) {
        if let Some(left) = self.trail.pop() {
            self.chosen.insert(self.at(), left);
            self.offset = (0, 0);
            self.panel_scroll = 0;
        }
    }

    /// Forgets what was read of the level on screen and its chosen part, so
    /// both are asked again.
    fn read_again(&mut self) {
        self.levels.remove(&self.at());
        if let Some(part) = self.chosen_part().map(|part| part.part.clone()) {
            self.facets.remove(&part);
        }
        let part = self.chosen.get(&self.at()).cloned();
        if let Some(part) = part {
            self.facets.remove(&part);
        }
    }

    /// Chooses the part nearest the chosen one the way `way` points: on the
    /// drawing, the box whose middle is that way, nearest along it first;
    /// in a matrix, the part before or after.
    fn step(&mut self, way: Way) {
        let Some(shown) = self.shown() else {
            return;
        };
        let parts = &shown.level.parts;
        let Some(from) = self.chosen_part().map(|part| part.part.clone()) else {
            return;
        };
        let next = match &shown.level.drawing {
            Drawing::Boxes(boxes) => {
                let middle = |part: &str| {
                    boxes
                        .boxes
                        .iter()
                        .find(|placed| placed.part == part)
                        .map(|placed| {
                            (
                                i64::from(placed.column) * 2 + i64::from(placed.width),
                                i64::from(placed.row) * 2 + i64::from(placed.height),
                            )
                        })
                };
                middle(&from).and_then(|(x, y)| {
                    parts
                        .iter()
                        .filter(|part| part.part != from)
                        .filter_map(|part| middle(&part.part).map(|at| (part, at)))
                        .filter_map(|(part, (px, py))| {
                            let (along, across) = match way {
                                Way::Up => (y - py, px - x),
                                Way::Down => (py - y, px - x),
                                Way::Left => (x - px, py - y),
                                Way::Right => (px - x, py - y),
                            };
                            (along > 0).then(|| (along + across.abs() * 2, part))
                        })
                        .min_by_key(|(cost, part)| (*cost, part.part.clone()))
                        .map(|(_, part)| part.part.clone())
                })
            }
            Drawing::Matrix(_) => {
                let at = parts.iter().position(|part| part.part == from);
                let to = match way {
                    Way::Up | Way::Left => at.and_then(|at| at.checked_sub(1)),
                    Way::Down | Way::Right => at.map(|at| at.saturating_add(1)),
                };
                to.and_then(|to| parts.get(to))
                    .map(|part| part.part.clone())
            }
        };
        if let Some(next) = next {
            self.chosen.insert(self.at(), next);
            self.panel_scroll = 0;
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Way {
    Up,
    Down,
    Left,
    Right,
}

/// How warm a box is drawn: its figure against the level's largest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Heat {
    None,
    Low,
    Middle,
    High,
}

fn heat(value: u64, most: u64) -> Heat {
    match (value, most) {
        (0, _) | (_, 0) => Heat::None,
        // Thirds of the largest, by multiplying rather than dividing, so a
        // level whose largest is 2 still has two steps.
        _ if u128::from(value) * 3 <= u128::from(most) => Heat::Low,
        _ if u128::from(value) * 3 <= u128::from(most) * 2 => Heat::Middle,
        _ => Heat::High,
    }
}

const fn heat_colour(heat: Heat, theme: &Theme) -> ratatui::style::Color {
    match heat {
        Heat::None => theme.dim,
        Heat::Low => theme.fg,
        Heat::Middle => theme.warn,
        Heat::High => theme.del,
    }
}

/// What the view needs from the shell to draw itself.
pub(crate) struct Around<'a> {
    /// Why Logos cannot be asked, where it cannot.
    pub(crate) absent: Option<&'a str>,
    /// What the last key left to say, drawn where the keys are said.
    pub(crate) hint: Option<&'a str>,
}

const KEYS: &str = " ↑↓←→ choose · Enter in · Backspace out · c colour · d detail · r read again ";

/// The view's keys, as the shortcuts sheet lists them.
pub(crate) const SHORTCUTS: [(&str, &str); 7] = [
    ("↑↓←→", "choose the part that way"),
    ("Enter", "go into the part chosen"),
    ("Backspace", "come out to the level holding this one"),
    (
        "c",
        "colour the boxes by tokens, lines changed, bug fixes or decisions",
    ),
    (
        "d",
        "list every decision with why, and each model's tokens by kind",
    ),
    ("r", "read the level and the part from Logos again"),
    ("PgUp PgDn", "scroll the panel"),
];

/// Draws the view over `area`.
pub(crate) fn draw(
    frame: &mut Frame,
    area: Rect,
    view: &mut LogosView,
    around: &Around<'_>,
    theme: &Theme,
) {
    frame.render_widget(
        ratatui::widgets::Block::default().style(Style::default().bg(theme.pane_bg).fg(theme.fg)),
        area,
    );
    if let Some(absent) = around.absent {
        let lines: Vec<Line> = text::wrap(
            &text::controls_shown(absent),
            usize::from(area.width.saturating_sub(4)),
        )
        .into_iter()
        .map(|row| Line::styled(format!("  {row}"), Style::default().fg(theme.fg)))
        .collect();
        let mut drawn = vec![
            Line::styled(
                "  Logos",
                Style::default()
                    .fg(theme.title)
                    .add_modifier(Modifier::BOLD),
            ),
            Line::default(),
        ];
        drawn.extend(lines);
        frame.render_widget(Paragraph::new(drawn), area);
        return;
    }
    if area.height < LEAST_ROWS || area.width < 10 {
        return;
    }
    let footer = Rect {
        y: area.y + area.height - 1,
        height: 1,
        ..area
    };
    let body = Rect {
        height: area.height - 1,
        ..area
    };
    // The Session's stack, but never more than half of a narrow body.
    let panel_width = stack_columns(body.width).min(body.width / 2);
    let graph = Rect {
        width: body.width - panel_width,
        ..body
    };
    let panel = Rect {
        x: graph.x + graph.width,
        width: panel_width,
        ..body
    };
    let keys = around
        .hint
        .map_or_else(|| KEYS.to_owned(), |hint| format!(" {hint} "));
    frame.render_widget(
        Paragraph::new(Line::styled(
            text::truncate(&keys, usize::from(footer.width)),
            Style::default().fg(theme.dim),
        )),
        footer,
    );
    let inner = draw_graph_frame(frame, graph, view, theme);
    draw_level(frame, inner, view, theme);
    draw_panel(frame, panel, view, theme);
}

/// `words` cut to what the top or bottom edge of a pane `width` columns wide
/// holds, a corner and a space kept at each end.
fn on_edge(words: &str, width: u16) -> String {
    text::truncate(words, usize::from(width.saturating_sub(4)))
}

/// The graph's frame, titled by the level on screen, what the boxes are
/// coloured by on its foot; what is left inside it.
fn draw_graph_frame(frame: &mut Frame, area: Rect, view: &LogosView, theme: &Theme) -> Rect {
    let place = match view.trail.last() {
        Some(part) => text::controls_shown(part).into_owned(),
        None => "the repository's root".to_owned(),
    };
    let coloured = format!("coloured by {} · c", view.colour.name());
    let block = pane(
        on_edge(&format!("Logos · {place}"), area.width),
        Border::of(true, theme),
        theme,
    )
    .title_bottom(
        Line::styled(
            format!(" {} ", on_edge(&coloured, area.width)),
            Style::default().fg(theme.dim),
        )
        .right_aligned(),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

fn note(frame: &mut Frame, area: Rect, words: &str, theme: &Theme) {
    let rows: Vec<Line> = text::wrap(&text::controls_shown(words), usize::from(area.width).max(1))
        .into_iter()
        .map(|row| Line::styled(row, Style::default().fg(theme.dim)))
        .collect();
    frame.render_widget(Paragraph::new(rows), area);
}

fn draw_level(frame: &mut Frame, area: Rect, view: &mut LogosView, theme: &Theme) {
    let at = view.at();
    let shown = match view.levels.get(&at) {
        None => return note(frame, area, "Reading this level from Logos…", theme),
        Some(Reading::Failed(why)) => {
            return note(
                frame,
                area,
                &format!("Logos could not read this level: {why}"),
                theme,
            );
        }
        Some(Reading::Read(shown)) => shown,
    };
    if shown.level.parts.is_empty() {
        return note(frame, area, "Nothing is under this part.", theme);
    }
    let chosen = view.chosen_part().map(|part| part.part.clone());
    let most = shown
        .level
        .parts
        .iter()
        .map(|part| view.colour.of(&part.totals))
        .max()
        .unwrap_or(0);
    let colour_of = |part: &LevelPart| heat_colour(heat(view.colour.of(&part.totals), most), theme);
    let offset = match (&shown.level.drawing, &shown.canvas) {
        (Drawing::Boxes(boxes), Some(canvas)) => {
            let area = centred(area, canvas);
            let offset = followed(view.offset, boxes, chosen.as_deref(), area);
            paint(
                frame,
                area,
                offset,
                (boxes, canvas),
                (&shown.level, chosen.as_deref()),
                &colour_of,
                theme,
            );
            Some(offset)
        }
        (Drawing::Boxes(_), None) => {
            listed(
                frame,
                area,
                &shown.level,
                chosen.as_deref(),
                "too large to draw",
                &colour_of,
                theme,
            );
            None
        }
        (Drawing::Matrix(matrix), _) => {
            listed(
                frame,
                area,
                &shown.level,
                chosen.as_deref(),
                &matrix.why,
                &colour_of,
                theme,
            );
            None
        }
    };
    if let Some(offset) = offset {
        view.offset = offset;
    }
}

/// The middle of `area` that `canvas` fills, across and down: all of it where
/// the canvas is as large or larger, which is then scrolled.
fn centred(area: Rect, canvas: &Canvas) -> Rect {
    let across = u16::try_from(canvas.columns)
        .unwrap_or(u16::MAX)
        .min(area.width);
    let down = u16::try_from(canvas.rows)
        .unwrap_or(u16::MAX)
        .min(area.height);
    Rect {
        x: area.x + (area.width - across) / 2,
        y: area.y + (area.height - down) / 2,
        width: across,
        height: down,
    }
}

/// The canvas's top-left cell on screen: `offset`, moved as little as keeps
/// the chosen box whole in `area` where it fits, and never so far that `area`
/// runs past the end of the drawing, as an offset kept from a smaller window
/// would have it.
fn followed(
    offset: (u32, u32),
    boxes: &crate::logos::Boxes,
    chosen: Option<&str>,
    area: Rect,
) -> (u32, u32) {
    let Some(placed) =
        chosen.and_then(|chosen| boxes.boxes.iter().find(|placed| placed.part == chosen))
    else {
        return offset;
    };
    let fit = |start: u32, size: u32, at: u32, length: u32| -> u32 {
        if at < start {
            at
        } else if at.saturating_add(length) > start.saturating_add(size) {
            at.saturating_add(length).saturating_sub(size).min(at)
        } else {
            start
        }
    };
    let (width, height) = (u32::from(area.width), u32::from(area.height));
    let within = (
        offset.0.min(boxes.columns.saturating_sub(width)),
        offset.1.min(boxes.rows.saturating_sub(height)),
    );
    (
        fit(within.0, width, placed.column, placed.width),
        fit(within.1, height, placed.row, placed.height),
    )
}

/// The canvas from `offset` copied into `area`, each box's frame in its
/// colour, its name in its middle row, the chosen box's name reversed.
fn paint(
    frame: &mut Frame,
    area: Rect,
    offset: (u32, u32),
    (boxes, canvas): (&crate::logos::Boxes, &Canvas),
    (level, chosen): (&Level, Option<&str>),
    colour_of: &dyn Fn(&LevelPart) -> ratatui::style::Color,
    theme: &Theme,
) {
    let part_of = |at: usize| {
        boxes
            .boxes
            .get(at)
            .and_then(|placed| level.parts.iter().find(|part| part.part == placed.part))
    };
    let colours: Vec<ratatui::style::Color> = (0..boxes.boxes.len())
        .map(|at| part_of(at).map_or(theme.dim, colour_of))
        .collect();
    let buffer = frame.buffer_mut();
    for row in 0..area.height {
        for column in 0..area.width {
            let at = (
                offset.0.saturating_add(u32::from(column)),
                offset.1.saturating_add(u32::from(row)),
            );
            let Some(cell) = canvas.get(at) else {
                continue;
            };
            if cell.glyph == ' ' {
                continue;
            }
            let colour = cell
                .frame
                .and_then(|at| colours.get(at).copied())
                .unwrap_or(theme.frame);
            if let Some(slot) = buffer.cell_mut((area.x + column, area.y + row)) {
                slot.set_char(cell.glyph).set_fg(colour);
            }
        }
    }
    for (at, placed) in boxes.boxes.iter().enumerate() {
        let Some(part) = part_of(at) else {
            continue;
        };
        let middle = placed.row.saturating_add(placed.height / 2);
        let start = placed.column.saturating_add(2);
        // A name is drawn only where its box's left edge is on screen, so a
        // wide character is never cut at the view's edge.
        let (Some(x), Some(y)) = (start.checked_sub(offset.0), middle.checked_sub(offset.1)) else {
            continue;
        };
        if x >= u32::from(area.width) || y >= u32::from(area.height) {
            continue;
        }
        let room = placed
            .width
            .saturating_sub(4)
            .min(u32::from(area.width) - x);
        let name = text::truncate(
            &text::controls_shown(&part.name),
            usize::try_from(room).unwrap_or(0),
        );
        let mut style = Style::default().fg(colours.get(at).copied().unwrap_or(theme.fg));
        if chosen == Some(part.part.as_str()) {
            style = style
                .bg(theme.cursor_bg)
                .fg(theme.cursor_fg)
                .add_modifier(Modifier::BOLD);
        }
        let (x, y) = (
            area.x + u16::try_from(x).unwrap_or(0),
            area.y + u16::try_from(y).unwrap_or(0),
        );
        buffer.set_stringn(x, y, &name, usize::try_from(room).unwrap_or(0), style);
    }
}

/// A level that is not drawn in boxes, as a list of its parts with their
/// figure, and why it is not drawn.
fn listed(
    frame: &mut Frame,
    area: Rect,
    level: &Level,
    chosen: Option<&str>,
    why: &str,
    colour_of: &dyn Fn(&LevelPart) -> ratatui::style::Color,
    theme: &Theme,
) {
    let width = usize::from(area.width);
    let mut lines = vec![Line::styled(
        text::truncate(
            &format!(" not drawn, since {}", text::controls_shown(why)),
            width,
        ),
        Style::default().fg(theme.dim),
    )];
    let rows = usize::from(area.height).saturating_sub(1);
    let at = chosen
        .and_then(|chosen| level.parts.iter().position(|part| part.part == chosen))
        .unwrap_or(0);
    let first = at.saturating_sub(rows.saturating_sub(1));
    for part in level.parts.iter().skip(first).take(rows) {
        let mut style = Style::default().fg(colour_of(part));
        if chosen == Some(part.part.as_str()) {
            style = style.bg(theme.cursor_bg).fg(theme.cursor_fg);
        }
        let under = match part.children {
            0 => String::new(),
            children => format!(" ({children} under it)"),
        };
        lines.push(Line::styled(
            text::truncate(
                &format!("   {}{under}", text::controls_shown(&part.name)),
                width,
            ),
            style,
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// The panel of the chosen part's facets, titled by the part.
fn draw_panel(frame: &mut Frame, area: Rect, view: &mut LogosView, theme: &Theme) {
    let part = view.chosen_part().cloned();
    let title = part.as_ref().map_or_else(
        || "No part chosen".to_owned(),
        |part| part_title(&part.part, &part.kind),
    );
    let border = Border::of(false, theme);
    let block = pane(on_edge(&title, area.width), border, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some(part) = part else {
        return;
    };
    let width = usize::from(inner.width);
    let lines = match view.facets.get(&part.part) {
        None => vec![dim("Reading this part from Logos…", width, theme)],
        Some(Reading::Failed(why)) => {
            return note(
                frame,
                inner,
                &format!("Logos could not read this part: {why}"),
                theme,
            );
        }
        Some(Reading::Read(facets)) => facet_lines(facets, view.detail, width, theme),
    };
    let (held, rows) = (lines.len(), usize::from(inner.height));
    view.panel_scroll = view.panel_scroll.min(held.saturating_sub(rows));
    let shown: Vec<Line> = lines
        .into_iter()
        .skip(view.panel_scroll)
        .take(rows)
        .collect();
    frame.render_widget(Paragraph::new(shown), inner);
    draw_scrollbar(
        frame,
        inner,
        (area.right().saturating_sub(1), border),
        (view.panel_scroll, held, rows),
        theme,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logos::{Boxes, Placed};

    fn part(name: &str, children: usize, tokens: u64) -> LevelPart {
        LevelPart {
            part: format!("src/{name}"),
            name: name.to_owned(),
            kind: "folder".to_owned(),
            children,
            totals: Totals {
                tokens,
                ..Totals::default()
            },
        }
    }

    fn level(at: &str, parts: Vec<LevelPart>) -> Level {
        let boxes = parts
            .iter()
            .enumerate()
            .map(|(at, part)| Placed {
                part: part.part.clone(),
                column: u32::try_from(at).expect("few") * 10,
                row: 0,
                width: 8,
                height: 3,
            })
            .collect();
        Level {
            at: at.to_owned(),
            left_out: 0,
            drawing: Drawing::Boxes(Boxes {
                columns: u32::try_from(parts.len()).expect("few") * 10,
                rows: 3,
                boxes,
                lines: Vec::new(),
            }),
            parts,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn opening_asks_for_the_root_and_its_answer_asks_for_the_first_part() {
        let mut view = LogosView::default();
        view.opened();
        assert_eq!(view.take_asks(), [Asked::Level(None)]);
        view.opened();
        assert_eq!(view.take_asks(), [], "asked once while it is being read");
        view.answered(Answer::Level {
            at: None,
            read: Ok(level(".", vec![part("a", 2, 5), part("b", 0, 1)])),
        });
        assert_eq!(view.take_asks(), [Asked::Part("src/a".to_owned())]);
    }

    #[test]
    fn holding_an_arrow_asks_for_one_part_at_a_time_and_the_one_on_screen_after() {
        let mut view = LogosView::default();
        view.opened();
        assert_eq!(view.take_asks(), [Asked::Level(None)]);
        view.answered(Answer::Level {
            at: None,
            read: Ok(level(
                ".",
                vec![part("a", 0, 0), part("b", 0, 0), part("c", 0, 0)],
            )),
        });
        assert_eq!(view.take_asks(), [Asked::Part("src/a".to_owned())]);
        view.on_key(key(KeyCode::Right));
        view.on_key(key(KeyCode::Right));
        assert_eq!(view.take_asks(), [], "a is still being read");
        assert_eq!(view.chosen_part().map(|part| part.name.as_str()), Some("c"));
        view.answered(Answer::Part {
            part: "src/a".to_owned(),
            read: Err("stopped".to_owned()),
        });
        assert_eq!(view.take_asks(), [Asked::Part("src/c".to_owned())]);
    }

    #[test]
    fn enter_goes_into_a_part_that_holds_parts_and_backspace_comes_out_to_it() {
        let mut view = LogosView::default();
        view.opened();
        view.answered(Answer::Level {
            at: None,
            read: Ok(level(".", vec![part("a", 0, 0), part("b", 3, 0)])),
        });
        let _ = view.take_asks();
        view.on_key(key(KeyCode::Enter));
        assert_eq!(view.at(), None, "a holds nothing to go into");
        view.on_key(key(KeyCode::Right));
        view.on_key(key(KeyCode::Enter));
        assert_eq!(view.at().as_deref(), Some("src/b"));
        assert!(
            view.take_asks()
                .contains(&Asked::Level(Some("src/b".to_owned())))
        );
        view.on_key(key(KeyCode::Backspace));
        assert_eq!(view.at(), None);
        assert_eq!(view.chosen_part().map(|part| part.name.as_str()), Some("b"));
    }

    #[test]
    fn a_box_is_as_warm_as_its_figure_is_against_the_levels_largest() {
        assert_eq!(heat(0, 9), Heat::None);
        assert_eq!(heat(5, 0), Heat::None);
        assert_eq!(heat(3, 9), Heat::Low);
        assert_eq!(heat(6, 9), Heat::Middle);
        assert_eq!(heat(7, 9), Heat::High);
        assert_eq!(heat(1, 2), Heat::Middle);
        assert_eq!(heat(u64::MAX, u64::MAX), Heat::High);
    }

    /// The view with a level of one box, `columns` by `rows`, drawn over an
    /// area `width` by `height`, row by row.
    fn drawn(view: &mut LogosView, (width, height): (u16, u16)) -> Vec<String> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                .expect("a terminal in memory");
        let around = Around {
            absent: None,
            hint: None,
        };
        terminal
            .draw(|frame| draw(frame, frame.area(), view, &around, &Theme::default()))
            .expect("drawn in memory");
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn a_drawing_smaller_than_its_pane_stands_in_the_middle_of_it() {
        let mut view = LogosView::default();
        view.opened();
        view.answered(Answer::Level {
            at: None,
            read: Ok(level(".", vec![part("a", 0, 0)])),
        });
        // The stack takes 40 of 120 columns, the graph's pane 80: 76 inside
        // it, of which a drawing 10 wide and 3 high leaves 33 a side, and of
        // 27 rows 12 above it.
        let rows = drawn(&mut view, (120, 30));
        let top = rows
            .iter()
            .position(|row| row.contains('╭'))
            .expect("the box's top");
        assert_eq!(top, 1 + 12, "{rows:#?}");
        let column = rows[top]
            .chars()
            .position(|glyph| glyph == '╭')
            .expect("the box's corner");
        assert_eq!(column, 2 + 33, "{rows:#?}");
    }

    #[test]
    fn a_drawing_scrolled_in_a_small_pane_is_whole_again_in_a_large_one() {
        let mut view = LogosView::default();
        view.opened();
        view.answered(Answer::Level {
            at: None,
            read: Ok(level(
                ".",
                (0..9).map(|n| part(&format!("p{n}"), 0, 0)).collect(),
            )),
        });
        for _ in 0..8 {
            view.on_key(key(KeyCode::Right));
        }
        let small = drawn(&mut view, (80, 20));
        assert!(!small.iter().any(|row| row.contains("p0")), "{small:#?}");
        assert!(small.iter().any(|row| row.contains("p8")), "{small:#?}");
        let large = drawn(&mut view, (200, 40));
        assert!(large.iter().any(|row| row.contains("p0")), "{large:#?}");
        assert!(large.iter().any(|row| row.contains("p8")), "{large:#?}");
    }
}
