// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The Logos view: what the repository is made of, one level at a time as
//! Logos laid it out — its components, each box holding what its component
//! is for, then the modules of one, and inside a module the parts of the code
//! graph. Each box is coloured by one of its totals, and beside the drawing is
//! a panel of what is chosen: a component's by [`crate::logos_structure`], a
//! part's facets by [`crate::logos_facets`]. `f` draws the code graph from the
//! repository's root instead, folder by folder. Each is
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

use crate::logos::{Answer, Asked, Drawing, Facets, Level, Structure, Totals};
use crate::logos_facets::{dim, facet_lines, part_title, rule};
use crate::logos_paint::Canvas;
use crate::logos_structure::component_lines;
use crate::logos_withdraw::{self, Did, Question, Withdrawing};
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
    /// The next one the boxes of a level can be coloured by: a component's
    /// commits and decisions would be counted once for each part of it they
    /// are on, so Logos gives it neither.
    const fn next(self, structure: bool) -> Self {
        match self {
            Self::Tokens => Self::Changes,
            Self::Changes if structure => Self::Tokens,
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

    /// A part's figure, none where Logos had nothing to read it from.
    const fn of(self, totals: &Totals) -> Option<u64> {
        match self {
            Self::Tokens => Some(totals.tokens),
            Self::Changes => totals.lines,
            Self::Fixes => totals.fixes,
            Self::Decisions => Some(totals.decisions),
        }
    }
}

/// What Logos has answered for one thing asked.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reading<T> {
    Read(T),
    Failed(String),
}

/// A level the view can be on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Place {
    /// What the component these name is made of; the repository where empty.
    Structure(Vec<String>),
    /// The parts of the code graph under a part; the root's where `None`.
    Folder(Option<String>),
}

impl Default for Place {
    fn default() -> Self {
        Self::Structure(Vec::new())
    }
}

impl Place {
    fn asked(&self) -> Asked {
        match self {
            Self::Structure(at) => Asked::Structure(at.clone()),
            Self::Folder(at) => Asked::Level(at.clone()),
        }
    }
}

/// One box of a level: a component of the structure or a part of the graph.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Node {
    /// What the drawing names it by.
    key: String,
    /// The rows of text in its box, its name first.
    label: Vec<String>,
    /// What is said beside its name where the level is listed.
    beside: String,
    /// The level Enter goes to, where there is one.
    inside: Option<Place>,
    /// The part of the code graph whose facets the panel shows.
    part: Option<String>,
    kind: String,
    totals: Totals,
}

/// A level read, with its canvas painted once.
#[derive(Debug, Clone)]
struct Shown {
    nodes: Vec<Node>,
    drawing: Drawing,
    /// The boxes painted, where the level is drawn in boxes and small enough.
    canvas: Option<Canvas>,
    /// The structure it is a level of, for the panel; `None` for the graph's.
    structure: Option<Structure>,
}

impl Shown {
    fn new(nodes: Vec<Node>, drawing: Drawing, structure: Option<Structure>) -> Self {
        Self {
            nodes,
            canvas: match &drawing {
                Drawing::Boxes(boxes) => Canvas::painted(boxes),
                Drawing::Matrix(_) => None,
            },
            drawing,
            structure,
        }
    }

    fn of_level(level: Level) -> Self {
        let nodes = level
            .parts
            .into_iter()
            .map(|part| Node {
                label: vec![part.name],
                beside: match part.children {
                    0 => String::new(),
                    children => format!(" ({children} under it)"),
                },
                inside: (part.children > 0).then(|| Place::Folder(Some(part.part.clone()))),
                part: Some(part.part.clone()),
                key: part.part,
                kind: part.kind,
                totals: part.totals,
            })
            .collect();
        Self::new(nodes, level.drawing, None)
    }

    fn of_structure(structure: Structure) -> Self {
        let nodes = structure
            .components
            .iter()
            .map(|one| Node {
                key: one.name.clone(),
                label: match one.label.is_empty() {
                    true => vec![one.name.clone()],
                    false => one.label.clone(),
                },
                beside: one
                    .purpose
                    .as_ref()
                    .map_or_else(String::new, |purpose| format!(" · {purpose}")),
                inside: match one.opens {
                    true => {
                        let mut at = structure.at.clone();
                        at.push(one.name.clone());
                        Some(Place::Structure(at))
                    }
                    false => one.part.clone().map(|part| Place::Folder(Some(part))),
                },
                part: one.part.clone(),
                kind: one.kind.clone(),
                totals: Totals {
                    tokens: one.tokens,
                    cache_read: one.cache_read,
                    lines: one.lines,
                    ..Totals::default()
                },
            })
            .collect();
        Self::new(nodes, structure.drawing.clone(), Some(structure))
    }
}

/// The Logos view's state.
#[derive(Debug, Default)]
pub(crate) struct LogosView {
    /// The level the view starts from: what the repository is made of, or,
    /// once `f` turned to them, its folders and files.
    top: Place,
    /// The levels gone into from there, the last the one on screen.
    trail: Vec<Place>,
    /// The levels read.
    levels: HashMap<Place, Reading<Shown>>,
    /// The facets read, by part.
    facets: HashMap<String, Reading<Facets>>,
    /// The box chosen on each level.
    chosen: HashMap<Place, String>,
    colour: Colour,
    /// Whether the panel lists every decision and each model's tokens by kind.
    detail: bool,
    /// How far the panel is scrolled.
    panel_scroll: usize,
    /// The top-left cell of the canvas on screen.
    offset: (u32, u32),
    /// What was asked and not answered yet: at most a level and a part.
    level_asked: Option<Place>,
    part_asked: Option<String>,
    /// The decision being taken back, where one is.
    withdrawing: Withdrawing,
    /// What the loop is to hand Logos next.
    wanted: Vec<Asked>,
}

impl LogosView {
    /// The level on screen.
    fn at(&self) -> Place {
        self.trail.last().unwrap_or(&self.top).clone()
    }

    /// What the boxes on screen are coloured by: a structure's never by what
    /// Logos does not give it.
    fn colour(&self) -> Colour {
        match (self.at(), self.colour) {
            (Place::Structure(_), Colour::Fixes | Colour::Decisions) => Colour::Tokens,
            (_, colour) => colour,
        }
    }

    fn shown(&self) -> Option<&Shown> {
        match self.levels.get(&self.at()) {
            Some(Reading::Read(shown)) => Some(shown),
            Some(Reading::Failed(_)) | None => None,
        }
    }

    /// The box chosen on the level on screen: the one chosen last, or the
    /// level's first.
    fn chosen_node(&self) -> Option<&Node> {
        let shown = self.shown()?;
        let named = self.chosen.get(&self.at());
        named
            .and_then(|named| shown.nodes.iter().find(|node| &node.key == named))
            .or_else(|| shown.nodes.first())
    }

    /// Asks for whatever on screen is neither read nor being read.
    fn want_what_is_shown(&mut self) {
        let at = self.at();
        if self.level_asked.is_none() && !self.levels.contains_key(&at) {
            self.wanted.push(at.asked());
            self.level_asked = Some(at);
        }
        if let Some(part) = self.chosen_part()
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

    /// The level at `at` read, or why it was not.
    fn level_read(&mut self, at: Place, read: Result<Shown, String>) {
        if self.level_asked.as_ref() == Some(&at) {
            self.level_asked = None;
        }
        if self.levels.len() >= LEVELS_KEPT {
            self.levels.clear();
        }
        self.levels.insert(
            at,
            match read {
                Ok(shown) => Reading::Read(shown),
                Err(why) => Reading::Failed(why),
            },
        );
    }

    /// `answer` taken in, and what is on screen and not read asked for.
    pub(crate) fn answered(&mut self, answer: Answer) {
        match answer {
            Answer::Structure { at, read } => {
                self.level_read(Place::Structure(at), read.map(Shown::of_structure));
            }
            Answer::Level { at, read } => {
                self.level_read(Place::Folder(at), read.map(Shown::of_level));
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
            Answer::Withdrawn { done, .. } => {
                self.withdrawing.answered(done);
                self.decisions_moved();
            }
        }
        self.want_what_is_shown();
    }

    /// Handles `key`; whether the view took it.
    pub(crate) fn on_key(&mut self, key: KeyEvent) -> bool {
        if !matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) {
            return false;
        }
        if let Some(did) = self.on_withdrawing_key(key.code) {
            return did;
        }
        match key.code {
            KeyCode::Up => self.step(Way::Up),
            KeyCode::Down => self.step(Way::Down),
            KeyCode::Left => self.step(Way::Left),
            KeyCode::Right => self.step(Way::Right),
            KeyCode::Enter => self.go_in(),
            KeyCode::Backspace => self.go_out(),
            KeyCode::Char('c') => {
                let structure = matches!(self.at(), Place::Structure(_));
                self.colour = self.colour().next(structure);
            }
            KeyCode::Char('f') => self.turn_over(),
            KeyCode::Char('d') => {
                self.detail = !self.detail;
                self.panel_scroll = 0;
            }
            KeyCode::Char('r') => self.read_again(),
            KeyCode::Char('w') => {
                let facets = chosen_facets(&self.facets, self.chosen_part().as_deref());
                self.withdrawing.ask(facets);
                self.panel_scroll = 0;
            }
            KeyCode::PageDown => self.panel_scroll = self.panel_scroll.saturating_add(5),
            KeyCode::PageUp => self.panel_scroll = self.panel_scroll.saturating_sub(5),
            _ => return false,
        }
        self.want_what_is_shown();
        true
    }

    /// Handles `code` where the operator is asked which decision to withdraw;
    /// `None` where they are not, and the key is the view's own.
    fn on_withdrawing_key(&mut self, code: KeyCode) -> Option<bool> {
        let facets = chosen_facets(&self.facets, self.chosen_part().as_deref());
        match self.withdrawing.on_key(code, facets)? {
            Did::Taken => {}
            Did::Scrolled(by) => {
                self.panel_scroll = self.panel_scroll.saturating_add_signed(by);
            }
            Did::Withdraw(record) => {
                self.panel_scroll = 0;
                self.wanted.push(Asked::Withdraw(record));
            }
        }
        Some(true)
    }

    /// The part of the graph the panel shows, where the box chosen is one.
    fn chosen_part(&self) -> Option<String> {
        self.chosen_node().and_then(|node| node.part.clone())
    }

    /// Has everything read that counts or lists decisions read again, now
    /// that one was taken back: a decision is counted on its part and on each
    /// part above it. The level on screen stays there until it is.
    fn decisions_moved(&mut self) {
        let at = self.at();
        self.facets.clear();
        self.levels.retain(|place, _| *place == at);
        self.wanted.push(at.asked());
        self.level_asked = Some(at);
    }

    /// Goes into the chosen box, where there is a level inside it.
    fn go_in(&mut self) {
        let Some((key, inside)) = self
            .chosen_node()
            .and_then(|node| Some((node.key.clone(), node.inside.clone()?)))
        else {
            return;
        };
        // Said here, not left to the level's first, so that coming out finds
        // it again whatever order the level is read in next.
        self.chosen.insert(self.at(), key);
        self.trail.push(inside);
        self.at_another_level();
    }

    /// Comes out to the level holding this one, the box come out of chosen.
    fn go_out(&mut self) {
        if self.trail.pop().is_some() {
            self.at_another_level();
        }
    }

    /// From what the repository is made of to its folders and files, or back,
    /// each from its top.
    fn turn_over(&mut self) {
        self.top = match self.top {
            Place::Structure(_) => Place::Folder(None),
            Place::Folder(_) => Place::default(),
        };
        self.trail.clear();
        self.at_another_level();
    }

    fn at_another_level(&mut self) {
        self.offset = (0, 0);
        self.panel_scroll = 0;
    }

    /// Forgets what was read of the level on screen and its chosen part, so
    /// both are asked again.
    fn read_again(&mut self) {
        if let Some(part) = self.chosen_part() {
            self.facets.remove(&part);
        }
        self.levels.remove(&self.at());
    }

    /// Chooses the part nearest the chosen one the way `way` points: on the
    /// drawing, the box whose middle is that way, nearest along it first;
    /// in a matrix, the part before or after.
    fn step(&mut self, way: Way) {
        let Some(shown) = self.shown() else {
            return;
        };
        let nodes = &shown.nodes;
        let Some(from) = self.chosen_node().map(|node| node.key.clone()) else {
            return;
        };
        let next = match &shown.drawing {
            Drawing::Boxes(boxes) => {
                let middle = |key: &str| {
                    boxes
                        .boxes
                        .iter()
                        .find(|placed| placed.part == key)
                        .map(|placed| {
                            (
                                i64::from(placed.column) * 2 + i64::from(placed.width),
                                i64::from(placed.row) * 2 + i64::from(placed.height),
                            )
                        })
                };
                middle(&from).and_then(|(x, y)| {
                    nodes
                        .iter()
                        .filter(|node| node.key != from)
                        .filter_map(|node| middle(&node.key).map(|at| (&node.key, at)))
                        .filter_map(|(key, (px, py))| {
                            let (along, across) = match way {
                                Way::Up => (y - py, px - x),
                                Way::Down => (py - y, px - x),
                                Way::Left => (x - px, py - y),
                                Way::Right => (px - x, py - y),
                            };
                            (along > 0).then(|| (along + across.abs() * 2, key))
                        })
                        .min()
                        .map(|(_, key)| key.clone())
                })
            }
            Drawing::Matrix(_) => {
                let at = nodes.iter().position(|node| node.key == from);
                let to = match way {
                    Way::Up | Way::Left => at.and_then(|at| at.checked_sub(1)),
                    Way::Down | Way::Right => at.map(|at| at.saturating_add(1)),
                };
                to.and_then(|to| nodes.get(to)).map(|node| node.key.clone())
            }
        };
        if let Some(next) = next {
            self.chosen.insert(self.at(), next);
            self.panel_scroll = 0;
        }
    }
}

/// The facets of `part`, where they were read.
fn chosen_facets<'a>(
    facets: &'a HashMap<String, Reading<Facets>>,
    part: Option<&str>,
) -> Option<&'a Facets> {
    match facets.get(part?)? {
        Reading::Read(facets) => Some(facets),
        Reading::Failed(_) => None,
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

const KEYS: &str = " ↑↓←→ choose · Enter in · Backspace out · f files · c colour · d detail · w withdraw · r read again ";

/// The view's keys, as the shortcuts sheet lists them.
pub(crate) const SHORTCUTS: [(&str, &str); 9] = [
    ("↑↓←→", "choose the box that way"),
    ("Enter", "go into the component, module or part chosen"),
    ("Backspace", "come out to the level holding this one"),
    (
        "f",
        "the folders and files instead of what they make up, and back",
    ),
    (
        "c",
        "colour the boxes by tokens, lines changed, and a part's by bug fixes or decisions",
    ),
    (
        "d",
        "list every decision with why, and each model's tokens by kind",
    ),
    (
        "w",
        "withdraw one of the part's decisions, once you say which",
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
    let asks = chosen_facets(&view.facets, view.chosen_part().as_deref())
        .is_some_and(|facets| view.withdrawing.asks_of(facets));
    let own = if asks { logos_withdraw::KEYS } else { KEYS };
    let keys = around
        .hint
        .map_or_else(|| own.to_owned(), |hint| format!(" {hint} "));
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
    let place = match view.at() {
        Place::Structure(at) if at.is_empty() => "what it is made of".to_owned(),
        Place::Structure(at) => text::controls_shown(&at.join(" › ")).into_owned(),
        Place::Folder(Some(part)) => text::controls_shown(&part).into_owned(),
        Place::Folder(None) => "the repository's root".to_owned(),
    };
    let unread = view.shown().is_some_and(|shown| {
        let mut figures = shown
            .nodes
            .iter()
            .map(|node| view.colour().of(&node.totals));
        !shown.nodes.is_empty() && figures.all(|figure| figure.is_none())
    });
    let coloured = match unread {
        true => format!("{} not read, no git repository · c", view.colour().name()),
        false => format!("coloured by {} · c", view.colour().name()),
    };
    let mut block = pane(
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
    // Said only where both fit the edge, and in full in the panel's detail.
    let unfit = view
        .shown()
        .and_then(|shown| shown.structure.as_ref())
        .map_or(0, |structure| structure.unfit.len());
    if unfit > 0 {
        let said = match unfit {
            1 => " 1 claim no longer fits the code · d ".to_owned(),
            _ => format!(" {unfit} claims no longer fit the code · d "),
        };
        if text::width(&said) + text::width(&coloured) + 6 <= usize::from(area.width) {
            block = block.title_bottom(Line::styled(said, Style::default().fg(theme.warn)));
        }
    }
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
    if shown.nodes.is_empty() {
        return note(frame, area, "Nothing is under this part.", theme);
    }
    let chosen = view.chosen_node().map(|node| node.key.clone());
    let colour = view.colour();
    let most = shown
        .nodes
        .iter()
        .filter_map(|node| colour.of(&node.totals))
        .max()
        .unwrap_or(0);
    let colour_of = |node: &Node| {
        let heat = colour
            .of(&node.totals)
            .map_or(Heat::None, |figure| heat(figure, most));
        heat_colour(heat, theme)
    };
    let offset = match (&shown.drawing, &shown.canvas) {
        (Drawing::Boxes(boxes), Some(canvas)) => {
            let area = centred(area, canvas);
            let offset = followed(view.offset, boxes, chosen.as_deref(), area);
            paint(
                frame,
                area,
                offset,
                (boxes, canvas),
                (&shown.nodes, chosen.as_deref()),
                &colour_of,
                theme,
            );
            Some(offset)
        }
        (Drawing::Boxes(_), None) => {
            listed(
                frame,
                area,
                &shown.nodes,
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
                &shown.nodes,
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
/// colour, its rows of text from the one under its top edge, its name first
/// and the chosen box's reversed.
fn paint(
    frame: &mut Frame,
    area: Rect,
    offset: (u32, u32),
    (boxes, canvas): (&crate::logos::Boxes, &Canvas),
    (nodes, chosen): (&[Node], Option<&str>),
    colour_of: &dyn Fn(&Node) -> ratatui::style::Color,
    theme: &Theme,
) {
    let drawn: Vec<Option<&Node>> = boxes
        .boxes
        .iter()
        .map(|placed| nodes.iter().find(|node| node.key == placed.part))
        .collect();
    let colours: Vec<ratatui::style::Color> = drawn
        .iter()
        .map(|node| node.map_or(theme.dim, colour_of))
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
    for ((placed, node), colour) in boxes.boxes.iter().zip(&drawn).zip(&colours) {
        let Some(node) = node else {
            continue;
        };
        let mut name = Style::default().fg(*colour);
        if chosen == Some(node.key.as_str()) {
            name = name
                .bg(theme.cursor_bg)
                .fg(theme.cursor_fg)
                .add_modifier(Modifier::BOLD);
        }
        let purpose = Style::default().fg(theme.dim);
        let styles = std::iter::once(name).chain(std::iter::repeat(purpose));
        // The box's edges are its first and last row, whatever the label says.
        let rows = 1..placed.height.saturating_sub(1);
        for ((down, words), style) in rows.zip(&node.label).zip(styles) {
            let at = (
                placed.column.saturating_add(2),
                placed.row.saturating_add(down),
            );
            // Drawn only where its box's left edge is on screen, so a wide
            // character is never cut at the view's edge.
            let (Some(x), Some(y)) = (at.0.checked_sub(offset.0), at.1.checked_sub(offset.1))
            else {
                continue;
            };
            if x >= u32::from(area.width) || y >= u32::from(area.height) {
                continue;
            }
            let room = placed
                .width
                .saturating_sub(4)
                .min(u32::from(area.width) - x);
            let room = usize::try_from(room).unwrap_or(0);
            let words = text::truncate(&text::controls_shown(words), room);
            let (x, y) = (
                area.x + u16::try_from(x).unwrap_or(0),
                area.y + u16::try_from(y).unwrap_or(0),
            );
            buffer.set_stringn(x, y, &words, room, style);
        }
    }
}

/// A level that is not drawn in boxes, as a list of what it holds, and why it
/// is not drawn.
fn listed(
    frame: &mut Frame,
    area: Rect,
    nodes: &[Node],
    chosen: Option<&str>,
    why: &str,
    colour_of: &dyn Fn(&Node) -> ratatui::style::Color,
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
        .and_then(|chosen| nodes.iter().position(|node| node.key == chosen))
        .unwrap_or(0);
    let first = at.saturating_sub(rows.saturating_sub(1));
    for node in nodes.iter().skip(first).take(rows) {
        let mut style = Style::default().fg(colour_of(node));
        if chosen == Some(node.key.as_str()) {
            style = style.bg(theme.cursor_bg).fg(theme.cursor_fg);
        }
        let name = node.label.first().map_or("", String::as_str);
        let said = format!("   {name}{}", node.beside);
        lines.push(Line::styled(
            text::truncate(&text::controls_shown(&said), width),
            style,
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// The panel of what is chosen, titled by it: of a component, what it is for
/// and what it uses, and of a part of the graph its facets.
fn draw_panel(frame: &mut Frame, area: Rect, view: &mut LogosView, theme: &Theme) {
    let node = view.chosen_node();
    let title = node.map_or_else(
        || "Nothing chosen".to_owned(),
        |node| part_title(&node.key, &node.kind),
    );
    let border = Border::of(false, theme);
    let block = pane(on_edge(&title, area.width), border, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = usize::from(inner.width);
    let question = chosen_facets(&view.facets, view.chosen_part().as_deref())
        .and_then(|facets| view.withdrawing.question(facets, width, theme));
    if let Some(question) = question {
        draw_question(frame, (area, inner), question, view, theme);
        return;
    }
    let mut lines = view.withdrawing.said(width, theme);
    if !lines.is_empty() {
        lines.push(rule(width, theme));
    }
    let Some(node) = view.chosen_node() else {
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    };
    let of_component = view
        .shown()
        .and_then(|shown| shown.structure.as_ref())
        .map_or_else(Vec::new, |structure| {
            component_lines(structure, &node.key, view.detail, width, theme)
        });
    let is_component = !of_component.is_empty();
    lines.extend(of_component);
    if let Some(part) = &node.part {
        if is_component {
            lines.push(rule(width, theme));
        }
        match view.facets.get(part) {
            None => lines.push(dim("Reading this part from Logos…", width, theme)),
            Some(Reading::Failed(why)) => {
                let said = format!("Logos could not read this part: {why}");
                let rows = text::wrap(&text::controls_shown(&said), width.max(1));
                lines.extend(rows.iter().map(|row| dim(row, width, theme)));
            }
            Some(Reading::Read(facets)) => {
                lines.extend(facet_lines(facets, view.detail, width, theme));
            }
        }
    }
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

/// The question which decision to withdraw in the panel framed by `area`: the
/// decisions over it, scrolled so that the one chosen shows, and what is asked
/// of it at the foot, which the list never pushes off the screen.
fn draw_question(
    frame: &mut Frame,
    (area, inner): (Rect, Rect),
    question: Question,
    view: &mut LogosView,
    theme: &Theme,
) {
    let mut foot = vec![rule(usize::from(inner.width), theme)];
    foot.extend(question.asked);
    let foot_rows = u16::try_from(foot.len())
        .unwrap_or(u16::MAX)
        .min(inner.height);
    let list = Rect {
        height: inner.height - foot_rows,
        ..inner
    };
    let asked = Rect {
        y: inner.y + list.height,
        height: foot_rows,
        ..inner
    };
    frame.render_widget(Paragraph::new(foot), asked);
    let (held, rows) = (question.list.len(), usize::from(list.height));
    if let Some(chosen) = &question.chosen {
        view.panel_scroll = logos_withdraw::showing(view.panel_scroll, chosen, rows);
    }
    view.panel_scroll = view.panel_scroll.min(held.saturating_sub(rows));
    let shown: Vec<Line> = question
        .list
        .into_iter()
        .skip(view.panel_scroll)
        .take(rows)
        .collect();
    frame.render_widget(Paragraph::new(shown), list);
    draw_scrollbar(
        frame,
        list,
        (area.right().saturating_sub(1), Border::of(false, theme)),
        (view.panel_scroll, held, rows),
        theme,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logos::{Boxes, Component, LevelPart, Placed, Uses};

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

    /// The view turned to the folders before anything was asked.
    fn on_folders() -> LogosView {
        LogosView {
            top: Place::Folder(None),
            ..LogosView::default()
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn opening_asks_for_the_root_and_its_answer_asks_for_the_first_part() {
        let mut view = on_folders();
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
        let mut view = on_folders();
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
        assert_eq!(
            view.chosen_node().map(|node| node.label[0].as_str()),
            Some("c")
        );
        view.answered(Answer::Part {
            part: "src/a".to_owned(),
            read: Err("stopped".to_owned()),
        });
        assert_eq!(view.take_asks(), [Asked::Part("src/c".to_owned())]);
    }

    #[test]
    fn enter_goes_into_a_part_that_holds_parts_and_backspace_comes_out_to_it() {
        let mut view = on_folders();
        view.opened();
        view.answered(Answer::Level {
            at: None,
            read: Ok(level(".", vec![part("a", 0, 0), part("b", 3, 0)])),
        });
        let _ = view.take_asks();
        view.on_key(key(KeyCode::Enter));
        assert_eq!(view.at(), Place::Folder(None), "a holds nothing to go into");
        view.on_key(key(KeyCode::Right));
        view.on_key(key(KeyCode::Enter));
        assert_eq!(view.at(), Place::Folder(Some("src/b".to_owned())));
        assert!(
            view.take_asks()
                .contains(&Asked::Level(Some("src/b".to_owned())))
        );
        view.on_key(key(KeyCode::Backspace));
        assert_eq!(view.at(), Place::Folder(None));
        assert_eq!(
            view.chosen_node().map(|node| node.label[0].as_str()),
            Some("b")
        );
    }

    /// The facets of `part` with one decision, held by `record`.
    fn with_decision(part: &str, record: &str) -> Facets {
        Facets {
            part: part.to_owned(),
            kind: "file".to_owned(),
            decisions: vec![crate::logos::Decided {
                record: record.to_owned(),
                what: "Keep it.".to_owned(),
                why: None,
                by: "a person".to_owned(),
                at: "2026-12-27T07:24:38.196Z".to_owned(),
                whose: crate::logos::Whose::Yours,
                committed: true,
                superseded_by_others: 0,
            }],
            decisions_total: 1,
            work: Vec::new(),
            commits_read: 0,
            commits_in_all: 0,
            work_unread: None,
            tokens: Vec::new(),
            tokens_unread: None,
            agents: crate::logos::Edits::default(),
        }
    }

    #[test]
    fn a_decision_withdrawn_has_the_level_and_the_part_read_again() {
        let mut view = on_folders();
        view.opened();
        let read = || Answer::Level {
            at: None,
            read: Ok(level(".", vec![part("a", 0, 0)])),
        };
        let facets = |part: &str| Answer::Part {
            part: part.to_owned(),
            read: Ok(with_decision(part, "aa.md")),
        };
        view.answered(read());
        view.answered(facets("src/a"));
        view.answered(facets("src/kept"));
        let _ = view.take_asks();

        view.on_key(key(KeyCode::Char('w')));
        assert_eq!(view.take_asks(), [], "asked of the operator first");
        view.on_key(key(KeyCode::Enter));
        assert_eq!(view.take_asks(), [Asked::Withdraw("aa.md".to_owned())]);

        view.answered(Answer::Withdrawn {
            record: "aa.md".to_owned(),
            done: Ok(crate::logos::Withdrawn {
                said: vec!["committed".to_owned()],
                stands_again: false,
            }),
        });
        assert_eq!(
            view.take_asks(),
            [Asked::Level(None), Asked::Part("src/a".to_owned())]
        );
        assert!(
            view.facets.is_empty(),
            "a part above it counts it too, so none is kept"
        );
        assert!(view.shown().is_some(), "the level stays until it is read");
        let shown = drawn(&mut view, (100, 20)).join("\n");
        assert!(shown.contains("Withdrawn: committed."), "{shown}");
    }

    #[test]
    fn a_long_list_shows_the_decision_chosen_and_what_is_asked_of_it() {
        let mut view = on_folders();
        view.opened();
        view.answered(Answer::Level {
            at: None,
            read: Ok(level(".", vec![part("a", 0, 0)])),
        });
        let mut long = with_decision("src/a", "0.md");
        let one = long.decisions[0].clone();
        long.decisions = (0..40)
            .map(|n| crate::logos::Decided {
                record: format!("{n}.md"),
                what: format!("Decision number {n}."),
                ..one.clone()
            })
            .collect();
        long.decisions_total = 40;
        view.answered(Answer::Part {
            part: "src/a".to_owned(),
            read: Ok(long),
        });
        view.on_key(key(KeyCode::Char('w')));
        for _ in 0..30 {
            view.on_key(key(KeyCode::Down));
        }
        let shown = drawn(&mut view, (100, 20)).join("\n");
        assert!(shown.contains("Decision number 30."), "{shown}");
        assert!(shown.contains("Withdraw it?"), "{shown}");
        assert!(shown.contains("Enter withdraws it"), "{shown}");

        for _ in 0..12 {
            view.on_key(key(KeyCode::PageUp));
        }
        let shown = drawn(&mut view, (100, 20)).join("\n");
        assert!(shown.contains("Decision number 0."), "scrolled: {shown}");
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
        let mut view = on_folders();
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
        let mut view = on_folders();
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

    /// A structure of `a` using `b`, `a` one folder that opens and `b` a
    /// module of one file, each box with a row of what it is for.
    fn structure(at: &[&str], unfit: &[&str]) -> Structure {
        let component = |name: &str, opens, part: Option<&str>| Component {
            name: name.to_owned(),
            kind: "component".to_owned(),
            purpose: Some(format!("What {name} is for.")),
            label: vec![name.to_owned(), format!("What {name} is for")],
            holds: vec![format!("src/{name}")],
            more_held: 0,
            part: part.map(str::to_owned),
            files: 1,
            opens,
            tokens: 10,
            cache_read: 0,
            lines: Some(5),
        };
        let placed = |name: &str, row| Placed {
            part: name.to_owned(),
            column: 0,
            row,
            width: 21,
            height: 4,
        };
        Structure {
            at: at.iter().map(|&name| name.to_owned()).collect(),
            said: "as written".to_owned(),
            components: vec![
                component("a", true, None),
                component("b", false, Some("src/b.rs")),
            ],
            links: vec![Uses {
                from: "a".to_owned(),
                to: "b".to_owned(),
                uses: 7,
            }],
            tests: 0,
            unfit: unfit.iter().map(|&said| said.to_owned()).collect(),
            left_out: 0,
            drawing: Drawing::Boxes(Boxes {
                columns: 21,
                rows: 10,
                boxes: vec![placed("a", 0), placed("b", 6)],
                lines: Vec::new(),
            }),
        }
    }

    #[test]
    fn the_view_opens_on_the_structure_and_goes_from_a_component_to_a_module_to_its_parts() {
        let mut view = LogosView::default();
        view.opened();
        assert_eq!(view.take_asks(), [Asked::Structure(Vec::new())]);
        view.answered(Answer::Structure {
            at: Vec::new(),
            read: Ok(structure(&[], &[])),
        });
        assert_eq!(view.take_asks(), [], "a is no one part of the graph");

        view.on_key(key(KeyCode::Enter));
        assert_eq!(view.take_asks(), [Asked::Structure(vec!["a".to_owned()])]);
        view.answered(Answer::Structure {
            at: vec!["a".to_owned()],
            read: Ok(structure(&["a"], &[])),
        });
        view.on_key(key(KeyCode::Down));
        assert_eq!(view.take_asks(), [Asked::Part("src/b.rs".to_owned())]);

        view.on_key(key(KeyCode::Enter));
        assert_eq!(view.at(), Place::Folder(Some("src/b.rs".to_owned())));
        view.on_key(key(KeyCode::Backspace));
        assert_eq!(
            view.chosen_node().map(|node| node.key.as_str()),
            Some("b"),
            "the module come out of is chosen"
        );
        view.on_key(key(KeyCode::Backspace));
        assert_eq!(view.at(), Place::default());
    }

    #[test]
    fn f_turns_to_the_folders_from_their_root_and_back_to_the_top_of_the_structure() {
        let mut view = LogosView::default();
        view.opened();
        view.answered(Answer::Structure {
            at: Vec::new(),
            read: Err("no such method".to_owned()),
        });
        let _ = view.take_asks();
        view.on_key(key(KeyCode::Char('f')));
        assert_eq!(view.take_asks(), [Asked::Level(None)]);
        view.on_key(key(KeyCode::Char('f')));
        assert_eq!(view.at(), Place::default());
    }

    #[test]
    fn a_structure_is_never_coloured_by_what_logos_does_not_give_it() {
        let mut view = on_folders();
        for _ in 0..3 {
            view.on_key(key(KeyCode::Char('c')));
        }
        assert_eq!(view.colour(), Colour::Decisions);
        view.on_key(key(KeyCode::Char('f')));
        assert_eq!(view.colour(), Colour::Tokens);
        view.on_key(key(KeyCode::Char('c')));
        assert_eq!(view.colour(), Colour::Changes);
        view.on_key(key(KeyCode::Char('c')));
        assert_eq!(view.colour(), Colour::Tokens);
    }

    #[test]
    fn a_figure_only_git_could_give_is_said_not_read_where_there_is_no_repository() {
        let mut view = LogosView::default();
        view.opened();
        let mut read = structure(&[], &[]);
        for one in &mut read.components {
            one.lines = None;
        }
        view.answered(Answer::Structure {
            at: Vec::new(),
            read: Ok(read),
        });
        let tokens = drawn(&mut view, (120, 20)).join("\n");
        assert!(tokens.contains("coloured by tokens"), "{tokens}");
        let panel = tokens
            .lines()
            .find(|row| row.contains("Lines changed"))
            .unwrap_or_else(|| panic!("the panel names the figure: {tokens}"));
        assert!(panel.contains('—') && !panel.contains('0'), "{panel}");

        view.on_key(key(KeyCode::Char('c')));

        let lines = drawn(&mut view, (120, 20)).join("\n");
        assert!(
            lines.contains("lines changed not read, no git repository"),
            "{lines}"
        );
        assert!(!lines.contains("coloured by"), "{lines}");
    }

    #[test]
    fn a_box_holds_what_its_component_is_for_and_the_foot_how_much_no_longer_fits() {
        let mut view = LogosView::default();
        view.opened();
        view.answered(Answer::Structure {
            at: Vec::new(),
            read: Ok(structure(
                &[],
                &["`b` holds `src/c.rs`, and no code is there now"],
            )),
        });
        let rows = drawn(&mut view, (120, 30));
        assert!(
            rows.iter().any(|row| row.contains("│ What b is for     │")),
            "{rows:#?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("1 claim no longer fits the code · d")),
            "{rows:#?}"
        );
    }
}
