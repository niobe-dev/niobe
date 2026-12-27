// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The Logos view: the code graph one level at a time, as Logos laid it
//! out, each part's box coloured by one of its totals, and beside it a panel
//! of the four facets of the part chosen — its decisions, its type of work,
//! the tokens shared out to it by model, and its code changes from git and
//! from the agents.
//!
//! Every figure is Logos' answer as it came: a box's colour is its total
//! against the level's largest, and nothing is summed, shared out or worked
//! out here. What Logos was not asked yet, or has not answered, reads as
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
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::logos::{Answer, Asked, Drawing, Facets, Level, LevelPart, Totals, Whose};
use crate::logos_paint::Canvas;
use crate::text;
use crate::theme::Theme;

/// How many parts' facets are kept while the view is open, so going back to
/// a part shows it at once.
const FACETS_KEPT: usize = 64;

/// How many levels are kept, for the same reason.
const LEVELS_KEPT: usize = 16;

/// How many decisions the panel lists before `d` lists them all.
const DECISIONS_SHOWN: usize = 3;

/// The panel's width beside the graph, where the body has room for both.
const PANEL_COLUMNS: u16 = 50;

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
    /// Whether the panel lists every decision.
    all_decisions: bool,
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
                self.all_decisions = !self.all_decisions;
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

const KEYS: &str =
    " ↑↓←→ choose · Enter in · Backspace out · c colour · d decisions · r read again ";

/// The view's keys, as the shortcuts sheet lists them.
pub(crate) const SHORTCUTS: [(&str, &str); 7] = [
    ("↑↓←→", "choose the part that way"),
    ("Enter", "go into the part chosen"),
    ("Backspace", "come out to the level holding this one"),
    (
        "c",
        "colour the boxes by tokens, lines changed, bug fixes or decisions",
    ),
    ("d", "list every decision on the part, or the newest few"),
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
    if area.height < 4 || area.width < 10 {
        return;
    }
    let header = Rect { height: 1, ..area };
    let footer = Rect {
        y: area.y + area.height - 1,
        height: 1,
        ..area
    };
    let body = Rect {
        y: area.y + 1,
        height: area.height - 2,
        ..area
    };
    let panel_width = match body.width {
        width if width >= PANEL_COLUMNS * 2 => PANEL_COLUMNS,
        width => width / 2,
    };
    let graph = Rect {
        width: body.width - panel_width,
        ..body
    };
    let panel = Rect {
        x: graph.x + graph.width,
        width: panel_width,
        ..body
    };
    draw_header(frame, header, view, theme);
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
    draw_level(frame, graph, view, theme);
    draw_panel(frame, panel, view, theme);
}

fn draw_header(frame: &mut Frame, area: Rect, view: &LogosView, theme: &Theme) {
    let place = match view.trail.last() {
        Some(part) => text::controls_shown(part).into_owned(),
        None => "the repository's root".to_owned(),
    };
    let left = format!(" Logos · {place}");
    let right = format!("coloured by {} (c) ", view.colour.name());
    let width = usize::from(area.width);
    let room = width.saturating_sub(text::width(&right) + 1);
    let left = text::truncate(&left, room);
    let gap = width.saturating_sub(text::width(&left) + text::width(&right));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                left,
                Style::default()
                    .fg(theme.title)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" ".repeat(gap)),
            Span::styled(right, Style::default().fg(theme.dim)),
        ])),
        area,
    );
}

fn note(frame: &mut Frame, area: Rect, words: &str, theme: &Theme) {
    let rows: Vec<Line> = text::wrap(
        &text::controls_shown(words),
        usize::from(area.width.saturating_sub(2)).max(1),
    )
    .into_iter()
    .map(|row| Line::styled(format!(" {row}"), Style::default().fg(theme.dim)))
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

/// The canvas's top-left cell on screen: `offset`, moved as little as keeps
/// the chosen box whole in `area` where it fits.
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
    (
        fit(offset.0, u32::from(area.width), placed.column, placed.width),
        fit(offset.1, u32::from(area.height), placed.row, placed.height),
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

/// The panel of the chosen part's facets.
fn draw_panel(frame: &mut Frame, area: Rect, view: &mut LogosView, theme: &Theme) {
    let width = usize::from(area.width).saturating_sub(2);
    let Some(part) = view.chosen_part().cloned() else {
        return;
    };
    let lines = match view.facets.get(&part.part) {
        None => vec![
            head(&part, width, theme),
            dim("Reading this part from Logos…", width, theme),
        ],
        Some(Reading::Failed(why)) => {
            vec![
                head(&part, width, theme),
                dim(
                    &format!("Logos could not read this part: {why}"),
                    width,
                    theme,
                ),
            ]
        }
        Some(Reading::Read(facets)) => facet_lines(
            head(&part, width, theme),
            facets,
            view.all_decisions,
            width,
            theme,
        ),
    };
    let rows = usize::from(area.height);
    view.panel_scroll = view.panel_scroll.min(lines.len().saturating_sub(rows));
    let shown: Vec<Line> = lines
        .into_iter()
        .skip(view.panel_scroll)
        .take(rows)
        .collect();
    let inner = Rect {
        x: area.x + 1,
        width: area.width.saturating_sub(1),
        ..area
    };
    frame.render_widget(Paragraph::new(shown), inner);
}

fn head(part: &LevelPart, width: usize, theme: &Theme) -> Line<'static> {
    named(&part.part, &part.kind, width, theme)
}

/// A part's name and kind, as the panel opens with them.
fn named(part: &str, kind: &str, width: usize, theme: &Theme) -> Line<'static> {
    Line::styled(
        text::truncate(&format!("{} · {}", text::controls_shown(part), kind), width),
        Style::default()
            .fg(theme.title)
            .add_modifier(Modifier::BOLD),
    )
}

/// The Editor's card as the lines it draws, `width` cells wide: the four
/// facets of the part `asked` names, as the view's panel draws a part's,
/// under the part Logos found holding the line, or that it is being read,
/// or why it could not be.
pub(crate) fn card_lines(
    asked: &str,
    read: Option<&Result<Facets, String>>,
    all_decisions: bool,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let asked_line = |kind: &str| named(asked, kind, width, theme);
    match read {
        None => vec![
            asked_line("card"),
            dim("Reading the part from Logos…", width, theme),
        ],
        Some(Err(why)) => vec![
            asked_line("card"),
            dim(
                &format!("Logos could not read the part: {why}"),
                width,
                theme,
            ),
        ],
        Some(Ok(facets)) => {
            let mut lines = facet_lines(
                named(&facets.part, &facets.kind, width, theme),
                facets,
                all_decisions,
                width,
                theme,
            );
            lines.push(Line::default());
            lines.push(dim(
                "d every decision · PgUp PgDn scroll · l or Esc closes",
                width,
                theme,
            ));
            lines
        }
    }
}

fn dim(words: &str, width: usize, theme: &Theme) -> Line<'static> {
    Line::styled(text::truncate(words, width), Style::default().fg(theme.dim))
}

fn title(words: &str, width: usize, theme: &Theme) -> Line<'static> {
    Line::styled(
        text::truncate(words, width),
        Style::default().fg(theme.hot).add_modifier(Modifier::BOLD),
    )
}

fn plain(words: &str, width: usize, theme: &Theme) -> Line<'static> {
    Line::styled(text::truncate(words, width), Style::default().fg(theme.fg))
}

/// A figure as the panel writes it: grouped in thousands.
fn figure(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The four facets of a part as the panel's lines, under `head`.
fn facet_lines(
    head: Line<'static>,
    facets: &Facets,
    all_decisions: bool,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = vec![head, Line::default()];
    decision_lines(&mut lines, facets, all_decisions, width, theme);
    lines.push(Line::default());
    work_lines(&mut lines, facets, width, theme);
    lines.push(Line::default());
    token_lines(&mut lines, facets, width, theme);
    lines.push(Line::default());
    change_lines(&mut lines, facets, width, theme);
    lines
}

fn decision_lines(
    lines: &mut Vec<Line<'static>>,
    facets: &Facets,
    all: bool,
    width: usize,
    theme: &Theme,
) {
    let more = match all {
        true => " (d: fewer)",
        false if facets.decisions_total > DECISIONS_SHOWN => " (d: all)",
        false => "",
    };
    lines.push(title(
        &format!("Decisions {}{more}", figure(facets.decisions_total as u64)),
        width,
        theme,
    ));
    if facets.decisions.is_empty() {
        lines.push(dim("—", width, theme));
        return;
    }
    let shown = if all {
        facets.decisions.len()
    } else {
        DECISIONS_SHOWN
    };
    for decided in facets.decisions.iter().take(shown) {
        let rows = text::wrap(
            &text::controls_shown(&decided.what),
            width.saturating_sub(2).max(1),
        );
        let kept = if all { rows.len() } else { 2 };
        for (at, row) in rows.iter().take(kept).enumerate() {
            let mark = if at == 0 { "• " } else { "  " };
            lines.push(plain(&format!("{mark}{row}"), width, theme));
        }
        if all && let Some(why) = &decided.why {
            for row in text::wrap(&text::controls_shown(why), width.saturating_sub(4).max(1)) {
                lines.push(dim(&format!("    {row}"), width, theme));
            }
        }
        let whose = whose_said(decided.whose).map_or_else(String::new, |said| format!("{said} · "));
        lines.push(dim(
            &format!(
                "  {whose}{}, {}",
                text::controls_shown(&decided.by),
                text::controls_shown(&decided.at)
            ),
            width,
            theme,
        ));
        if decided.superseded_by_others > 0 {
            let records = match decided.superseded_by_others {
                1 => "1 record not yours claims".to_owned(),
                n => format!("{} records not yours claim", figure(n as u64)),
            };
            lines.push(dim(&format!("  {records} to supersede it"), width, theme));
        }
    }
    let listed = facets.decisions.len();
    if all && listed < facets.decisions_total {
        lines.push(dim(
            &format!(
                "  {} more Logos did not list",
                figure((facets.decisions_total - listed) as u64)
            ),
            width,
            theme,
        ));
    }
}

/// Whose a decision is, in the words its byline opens with — first, so a
/// narrow panel cuts the time rather than them — or nothing where it is the
/// operator's: a decision is drawn as theirs only where Logos said it is.
fn whose_said(whose: Whose) -> Option<&'static str> {
    match whose {
        Whose::Yours => None,
        Whose::SomeoneElse => Some("someone else's"),
        Whose::NotKnown => Some("whose not known"),
        Whose::NotCommitted => Some("not committed"),
        Whose::ThisMachine => Some("this machine only"),
    }
}

fn work_lines(lines: &mut Vec<Line<'static>>, facets: &Facets, width: usize, theme: &Theme) {
    if let Some(why) = &facets.work_unread {
        lines.push(title("Type of work · — commits read", width, theme));
        unread(lines, why, width, theme);
        return;
    }
    lines.push(title(
        &format!(
            "Type of work · {} of {} commits read",
            figure(facets.commits_read),
            figure(facets.commits_in_all)
        ),
        width,
        theme,
    ));
    if facets.work.is_empty() {
        lines.push(dim("—", width, theme));
        return;
    }
    let most = facets
        .work
        .iter()
        .map(|row| row.commits)
        .max()
        .unwrap_or(0)
        .max(1);
    let label = 12;
    let room = width.saturating_sub(label + 8).max(1) as u64;
    for row in &facets.work {
        let bar = usize::try_from(
            (u128::from(row.commits) * u128::from(room)).div_ceil(u128::from(most)),
        )
        .unwrap_or(0);
        let name = text::pad(
            &text::truncate(&text::controls_shown(&row.work), label - 1),
            label,
        );
        lines.push(Line::from(vec![
            Span::styled(name, Style::default().fg(theme.fg)),
            Span::styled("█".repeat(bar), Style::default().fg(theme.tool)),
            Span::styled(
                format!(" {}", figure(row.commits)),
                Style::default().fg(theme.dim),
            ),
        ]));
    }
}

fn token_lines(lines: &mut Vec<Line<'static>>, facets: &Facets, width: usize, theme: &Theme) {
    lines.push(title("Tokens, shared out · an estimate", width, theme));
    if let Some(why) = &facets.tokens_unread {
        unread(lines, why, width, theme);
        return;
    }
    if facets.tokens.is_empty() {
        lines.push(dim("—", width, theme));
        return;
    }
    for row in &facets.tokens {
        lines.push(plain(&text::controls_shown(&row.model), width, theme));
        lines.push(dim(
            &format!(
                "  in {} · out {} · cache write {}",
                figure(row.input),
                figure(row.output),
                figure(row.cache_write)
            ),
            width,
            theme,
        ));
        lines.push(dim(
            &format!("  cache read {}", figure(row.cache_read)),
            width,
            theme,
        ));
    }
}

/// An em dash, and why Logos did not read what the facet is drawn from.
fn unread(lines: &mut Vec<Line<'static>>, why: &str, width: usize, theme: &Theme) {
    lines.push(dim("—", width, theme));
    for row in text::wrap(&text::controls_shown(why), width.saturating_sub(2).max(1)) {
        lines.push(dim(&format!("  {row}"), width, theme));
    }
}

fn change_lines(lines: &mut Vec<Line<'static>>, facets: &Facets, width: usize, theme: &Theme) {
    lines.push(title("Code changes", width, theme));
    if facets.work_unread.is_some() {
        lines.push(dim("git     —", width, theme));
    } else if facets.work.is_empty() {
        lines.push(dim("git     no commits", width, theme));
    }
    for row in facets.work.iter().filter(|_| facets.work_unread.is_none()) {
        lines.push(Line::from(vec![
            Span::styled(
                text::pad(
                    &format!(
                        "git     {}",
                        text::truncate(&text::controls_shown(&row.work), 14)
                    ),
                    24,
                ),
                Style::default().fg(theme.fg),
            ),
            Span::styled(
                format!("+{}", figure(row.added)),
                Style::default().fg(theme.add),
            ),
            Span::raw(" "),
            Span::styled(
                format!("−{}", figure(row.removed)),
                Style::default().fg(theme.del),
            ),
        ]));
    }
    let agents = facets.agents;
    match agents.edits {
        _ if facets.tokens_unread.is_some() => lines.push(dim("agents  —", width, theme)),
        0 => lines.push(dim("agents  no edits", width, theme)),
        edits => {
            let counted = match agents.counted == edits {
                true => String::new(),
                false => format!(", {} counted", figure(agents.counted)),
            };
            lines.push(Line::from(vec![
                Span::styled(
                    text::pad(
                        &format!(
                            "agents  {} edit{}{counted}",
                            figure(edits),
                            if edits == 1 { "" } else { "s" }
                        ),
                        24,
                    ),
                    Style::default().fg(theme.fg),
                ),
                Span::styled(
                    format!("+{}", figure(agents.added)),
                    Style::default().fg(theme.add),
                ),
                Span::raw(" "),
                Span::styled(
                    format!("−{}", figure(agents.removed)),
                    Style::default().fg(theme.del),
                ),
            ]));
        }
    }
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

    fn decided(whose: Whose, superseded_by_others: usize) -> crate::logos::Decided {
        crate::logos::Decided {
            what: "Keep it.".to_owned(),
            why: None,
            by: "a person".to_owned(),
            at: "2026-12-27T07:24:38.196Z".to_owned(),
            whose,
            superseded_by_others,
        }
    }

    fn decisions_drawn(decisions: Vec<crate::logos::Decided>, width: usize) -> Vec<String> {
        let facets = Facets {
            part: "src/a.rs".to_owned(),
            kind: "file".to_owned(),
            decisions_total: decisions.len(),
            decisions,
            work: Vec::new(),
            commits_read: 0,
            commits_in_all: 0,
            work_unread: None,
            tokens: Vec::new(),
            tokens_unread: None,
            agents: crate::logos::Edits::default(),
        };
        let mut lines = Vec::new();
        decision_lines(&mut lines, &facets, true, width, &Theme::default());
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_decision_not_the_operators_opens_its_byline_with_whose_however_narrow_the_panel() {
        let drawn = decisions_drawn(
            vec![
                decided(Whose::SomeoneElse, 0),
                decided(Whose::NotKnown, 0),
                decided(Whose::Yours, 0),
            ],
            24,
        );
        let bylines: Vec<_> = drawn
            .iter()
            .filter(|line| line.starts_with("  ") && !line.starts_with("  Keep"))
            .map(|line| line.trim_end())
            .collect();
        assert_eq!(
            bylines,
            [
                "  someone else's · a pe…",
                "  whose not known · a p…",
                "  a person, 2026-12-27T…",
            ],
            "{drawn:#?}"
        );
    }

    #[test]
    fn records_not_the_operators_that_claim_to_supersede_a_decision_are_counted() {
        let drawn = decisions_drawn(vec![decided(Whose::Yours, 1), decided(Whose::Yours, 2)], 60);
        let claims: Vec<_> = drawn
            .iter()
            .filter(|line| line.contains("supersede"))
            .map(|line| line.trim_end())
            .collect();
        assert_eq!(
            claims,
            [
                "  1 record not yours claims to supersede it",
                "  2 records not yours claim to supersede it",
            ]
        );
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

    #[test]
    fn figures_are_grouped_in_thousands() {
        assert_eq!(figure(0), "0");
        assert_eq!(figure(999), "999");
        assert_eq!(figure(1_000), "1,000");
        assert_eq!(figure(1_234_567), "1,234,567");
    }
}
