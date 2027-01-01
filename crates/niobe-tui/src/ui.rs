// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Drawing the three regions: menu bar, panes, F-key bar.
//!
//! The main view draws the session pane beside a stack of the Usage and
//! Changes panes, each of which the View menu hides. What is at work — the
//! turn, the shell commands running and the sub-agents running — is drawn at
//! the foot of the session pane, under the words that started it.
//!
//! There is no status line. What one carried is spread across the menu row —
//! the session's identity, what it is doing and the time of day — and the
//! panes that own each figure, so the body has the rows back.
//!
//! Every number on screen comes off [`App::session`], which is a fold over
//! events and nothing else. Where the fold has nothing to say the pane says so
//! — an em dash and, where it is not obvious, a note that the feature is not
//! implemented yet. Nothing here invents a figure, because a figure nobody
//! measured is indistinguishable from one that was, and that is the product
//! gone.
//!
//! Neither pane shows a cost per edit or per tool: that needs spend attributed
//! to individual calls, which the ledger does not do yet.

use std::collections::BTreeMap;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Clear, Padding, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
    Widget, Wrap,
};

use niobe_core::attention::Attention;
use niobe_core::event::{
    AgentId, Billing, Context, Overage, SlashCommand, UsageWindow, UsageWindows,
};
use niobe_core::goal::Goal;
use niobe_core::resources::{Disk, Memory};
use niobe_core::session::{SessionState, ToolTotals, Totals, WorkTotals};

use crate::app::{
    Activity, Answer, App, Ask, AskFocus, Change, DialogDrawn, EFFORTS, EffortDial, Entry,
    EntryKind, Focus, Overlay, Pane, Picker, PlanWindows, PullRequest, PullRequests, PullState,
    Purpose, Section, Standing, SubAgent, tool_label,
};
use crate::calls::Detail;
use crate::clock::{self, Stamp};
use crate::counts::count;
use crate::meter::{Reads, colour, meter};
use crate::pace::{self, Outlook};
use crate::prices::Prices;
use crate::shelf::Shelf;
use crate::text;
use crate::theme::{Theme, Track};
use crate::tree;
use crate::trust;
use crate::usage;

/// Smallest terminal the shell draws in, as (columns, rows).
pub const MIN_SIZE: (u16, u16) = (80, 24);

/// The width at which the right stack fits beside the session pane. Below it
/// the session pane takes the whole body with nothing beside it: more panes
/// squeezed into forty columns each beside a transcript of eighty are less
/// readable than the transcript they were taken from.
pub const WIDE_COLUMNS: u16 = 100;

/// Columns of desktop the wide layout leaves at each edge of the body and
/// between its panes.
pub(crate) const DESKTOP_MARGIN: u16 = 1;

/// Columns the transcript gives to an entry's glyph.
const GUTTER: usize = 2;

/// Columns a question's frame leaves on the transcript's right: the two its
/// shadow falls in. The frame takes every other column the transcript
/// has under the gutter, since an agent's questions run to paragraphs, lists
/// and previews that a narrow frame wrapped into a column of fragments.
const ASK_SHADOW: usize = 2;

/// The width below which a question's frame takes the shadow's columns too:
/// on a narrow pane a command's rule and a consequence need them more than
/// the frame needs to stand off.
const ASK_LEAST: usize = 72;

/// Columns a question's frame and padding take from its width: a border and a
/// column of room on each side.
const ASK_INSET: usize = 4;

/// Columns of margin a dialog leaves on each side of a narrow screen.
pub(crate) const DIALOG_MARGIN: u16 = 4;

/// Widest a list of bare words is drawn, in columns. An effort level or a
/// theme is a word, so the list is narrow enough to read as a list rather
/// than as a pane.
const PICK_COLUMNS: u16 = 44;

/// Widest a list the backend described is drawn: a model's name, its id and
/// what it is for, side by side, with room for the last to say something.
const DESCRIBED_PICK_COLUMNS: u16 = 84;

/// What stands between a described row's columns.
const PICK_GAP: &str = "  ";

/// What marks the model the session is on, and the one the cursor is over.
const PICK_CURSOR: &str = "› ";
const PICK_CURRENT: &str = "· ";

/// The share of a budget at which the Usage pane starts saying so in the
/// theme's warning colour. The same fraction the transcript warning uses, so
/// the pane and the warning agree.
const BUDGET_SHOWN_HOT: f64 = 0.8;

/// How a plan's usage window reads: a warning from half gone, when pacing
/// the rest of it starts to matter, and an error from nine tenths, when what
/// is left may not see a long turn through.
const WINDOW: Reads = Reads::HighIsBad {
    warn: 0.5,
    danger: 0.9,
};

/// How the context and the machine's processors and memory read: a warning
/// from seven tenths and an error from nine. The context has no level of its
/// own to keep — the one it was drawn hot at was the budget's — and a machine
/// kept nine tenths busy or full is one the operator feels.
const LOAD: Reads = Reads::HighIsBad {
    warn: 0.7,
    danger: 0.9,
};

/// How the session's spend against its budget reads: a warning from
/// [`BUDGET_SHOWN_HOT`], where the transcript warns too, and an error once
/// the budget is spent.
const BUDGET: Reads = Reads::HighIsBad {
    warn: BUDGET_SHOWN_HOT,
    danger: 1.0,
};

/// Columns between the menus and the session's identity, and between one
/// segment of that identity and the next.
const MENU_GAP: usize = 2;

/// Draws one frame.
pub fn draw(frame: &mut Frame, app: &mut App) {
    draw_frame(frame, app);
    strip_marks_and_separators(frame.buffer_mut());
}

/// The characters that reorder the text around them rather than show
/// anything: the embeddings and overrides U+202A–U+202E, the isolates
/// U+2066–U+2069 and the marks U+200E, U+200F and U+061C.
pub(crate) fn is_direction_mark(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{61c}')
}

/// Takes every direction mark out of what was drawn, and shows each line or
/// paragraph separator left in it as `�`, as the text layer shows a control.
///
/// ratatui drops control characters as it lays text out but keeps a
/// zero-width character with the cell before it, so a right-to-left override
/// in a title, a repository's name or anything a backend said reaches the
/// terminal and reverses what is drawn after it. It keeps U+2028 and U+2029
/// too, which are no controls to it, and which one terminal breaks a line at
/// ([`crate::text::is_control`]). Done once over the finished frame rather
/// than at every place text is drawn, so that no place can be missed.
fn strip_marks_and_separators(buffer: &mut ratatui::buffer::Buffer) {
    let acts = |c: char| is_direction_mark(c) || crate::text::is_control(c);
    for cell in &mut buffer.content {
        if cell.symbol().chars().any(acts) {
            let kept: String = cell
                .symbol()
                .chars()
                .filter(|c| !is_direction_mark(*c))
                .map(|c| match crate::text::is_control(c) {
                    true => '\u{fffd}',
                    false => c,
                })
                .collect();
            cell.set_symbol(if kept.is_empty() { " " } else { &kept });
        }
    }
}

fn draw_frame(frame: &mut Frame, app: &mut App) {
    let theme = *app.theme();
    let area = frame.area();
    app.drew_dialog(None);

    let too_small = area.width < MIN_SIZE.0 || area.height < MIN_SIZE.1;
    app.drew_too_small(too_small);
    if too_small {
        draw_too_small(frame, area, app.hint(), &theme);
        return;
    }

    frame.render_widget(
        Block::new().style(Style::new().bg(theme.pane_bg).fg(theme.fg)),
        area,
    );

    let [menu, body, fkeys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);

    draw_menu(frame, menu, app, &theme);
    draw_body(frame, body, app, &theme);
    draw_fkeys(frame, fkeys, app, &theme);
    app.drew_bars(menu, fkeys);

    // Last, and over the body: the list is something the operator opened, and
    // nothing drawn afterwards may cover it. A permission prompt is not drawn
    // here — it is in the transcript, under the work that led to it.
    // Each dialog says where it was drawn, so a click lands on what is
    // there; the one drawn last is on top.
    if let Some(picker) = app.picking() {
        let drawn = draw_pick(frame, body, picker, app.picked(), &theme);
        app.drew_dialog(drawn);
    }
    if app.sheet().is_some() {
        draw_sheet(frame, body, app, &theme);
    }
    crate::memory::draw(frame, body, app, &theme);
    crate::mcp::draw(frame, body, app, &theme);
    crate::detail::draw(frame, body, app, &theme);
    if let Some(drawn) = crate::browse::draw(frame, body, app, &theme) {
        app.drew_dialog(Some(drawn));
    }
    // The open menu hangs from the bar over everything, a list included: it
    // was opened last.
    let list = app
        .menu()
        .map(|open| draw_menu_list(frame, area, open, app, &theme));
    app.drew_menu_list(list);
    if let Some(asking) = app.trusting() {
        draw_trust(frame, body, asking, app.hint(), &theme);
    }
}

/// What a list says on its top edge, its bottom edge and under its rows:
/// what it is for, and the three keys that work.
///
/// The model list says when a choice takes effect. A switch applies from the
/// next turn, and a list that did not say so would read as though the reply
/// being written were already coming from the new model.
fn pick_words(purpose: Purpose) -> (&'static str, &'static str, &'static str) {
    match purpose {
        Purpose::Model => (
            "Model",
            " applied from the next turn ",
            "↑↓ choose · Enter switch · Esc keep this one",
        ),
        Purpose::Effort => (
            "Effort",
            " sent to the backend as /effort ",
            "↑↓ choose · Enter set · Esc leave it",
        ),
        Purpose::Theme => ("Theme", "", "↑↓ choose · Enter switch · Esc keep this one"),
        Purpose::Agent => (
            "Sub-agents",
            " oldest first ",
            "↑↓ choose · Enter show its entries alone · Esc close",
        ),
        Purpose::Rewind => (
            "Put the files back as they were before",
            " the conversation keeps what was said ",
            "↑↓ choose · Enter put back · Esc leave them",
        ),
        Purpose::Question => (
            "Questions the agent asked in its replies",
            " in its own words ",
            "↑↓ choose · Enter answer it in the prompt · Esc close",
        ),
        Purpose::Quit => ("Quit niobe?", "", "↑↓ choose · Enter · Esc stay"),
        Purpose::Unsaved => (
            "Unsaved edits",
            " in the Editor ",
            "↑↓ choose · Enter · Esc stay",
        ),
        Purpose::Conflict => (
            "Not saved: the file changed since it was read",
            "",
            "↑↓ choose · Enter · Esc keep editing",
        ),
    }
}

/// A list the operator opened: what it offers, which one is in force where
/// that is known, and the keys that work.
///
/// A row the backend described reads as its name, the exact id choosing it
/// sends, and what it is for, dimmed; each in a column as wide as the list's
/// widest. Where the profile left some of what the backend offers out, a line
/// under the rows says how many, so the list does not read as all there is.
/// A list taller than the screen shows the rows around the cursor, with the
/// keys always under them.
fn draw_pick(
    frame: &mut Frame,
    body: Rect,
    picker: &Picker,
    current: Option<usize>,
    theme: &Theme,
) -> Option<DialogDrawn> {
    let described = picker
        .options
        .iter()
        .any(|choice| choice.name.is_some() || choice.note.is_some());
    let widest = match described {
        true => DESCRIBED_PICK_COLUMNS,
        false => PICK_COLUMNS,
    };
    let width = widest.min(body.width.saturating_sub(DIALOG_MARGIN * 2));
    if width < 20 {
        return None;
    }

    let (title, footer, keys) = pick_words(picker.purpose);
    let keys = match picker.effort {
        Some(_) => MODEL_AND_EFFORT_KEYS,
        None => keys,
    };
    let text_width = usize::from(width).saturating_sub(DIALOG_INSET);
    let room = text_width.saturating_sub(2);
    let columns = PickColumns::of(picker, described);
    let plain = Style::new().fg(theme.dialog_fg);

    let mut tail: Vec<Line> = Vec::new();
    if picker.more > 0 {
        tail.push(Line::from(""));
        tail.push(
            Line::from(text::truncate(
                &format!(
                    "  {} more the backend offers; the profile's models leave them out",
                    picker.more
                ),
                text_width,
            ))
            .style(Style::new().fg(theme.dialog_dim)),
        );
    }
    if let Some(dial) = picker.effort {
        tail.push(Line::from(""));
        tail.push(effort_line(dial, text_width, theme));
    }
    tail.extend(whole_question(picker, text_width, plain));
    tail.push(Line::from(""));
    // Wrapped to the box, which is sized for what it offers: cut at its edge
    // the last key would read as a different one.
    tail.extend(
        text::wrap(keys, text_width)
            .into_iter()
            .map(|line| Line::from(line).style(plain)),
    );

    // The rows the box has once the blank row above the list and everything
    // under it are drawn. A list longer than that shows the part of it the
    // cursor is in, so the row Enter would pick and the keys are always on
    // screen.
    let rows = usize::from(body.height)
        .saturating_sub(DIALOG_CLEARANCE)
        .saturating_sub(1 + tail.len())
        .max(1);
    let first = picker.at.saturating_sub(rows - 1);
    let shown = first..picker.options.len().min(first.saturating_add(rows));
    let mut lines: Vec<Line> = vec![Line::from("")];
    for (i, choice) in picker.options.iter().enumerate().skip(first).take(rows) {
        let on_it = i == picker.at;
        let marker = match (on_it, current == Some(i)) {
            (true, _) => PICK_CURSOR,
            (false, true) => PICK_CURRENT,
            (false, false) => "  ",
        };
        let (said, note) = columns.row(choice, picker.purpose);
        let said = text::truncate(&said, room);
        let note = text::pad(
            &text::truncate(&note, room.saturating_sub(text::width(&said))),
            room.saturating_sub(text::width(&said)),
        );
        lines.push(match on_it {
            true => Line::from(format!("{marker}{said}{note}"))
                .style(Style::new().bg(theme.cursor_bg).fg(theme.cursor_fg).bold()),
            false => Line::from(vec![
                Span::styled(format!("{marker}{said}"), plain),
                Span::styled(note, Style::new().fg(theme.dialog_dim)),
            ]),
        });
    }
    lines.extend(tail);

    let inner = dialog(frame, body, (width, lines.len()), (title, footer), theme);
    frame.render_widget(Paragraph::new(lines), inner);
    Some(DialogDrawn::listing(Overlay::List, inner, 1, shown))
}

/// The question under the cursor of the list of those the agent asked, in
/// full under the rows, which cut it at the box's edge: what the operator is
/// about to answer is read whole before Enter. Nothing for any other list.
fn whole_question(picker: &Picker, width: usize, style: Style) -> Vec<Line<'static>> {
    let chosen = match picker.purpose {
        Purpose::Question => picker.options.get(picker.at),
        Purpose::Model
        | Purpose::Effort
        | Purpose::Theme
        | Purpose::Agent
        | Purpose::Rewind
        | Purpose::Quit
        | Purpose::Unsaved
        | Purpose::Conflict => None,
    };
    let Some(question) = chosen.and_then(|choice| choice.name.as_deref()) else {
        return Vec::new();
    };
    std::iter::once(Line::from(""))
        .chain(
            text::wrap(question, width.saturating_sub(2))
                .into_iter()
                .map(|line| Line::from(format!("  {line}")).style(style)),
        )
        .collect()
}

/// The model list's keys where it sets the effort too.
const MODEL_AND_EFFORT_KEYS: &str = "↑↓ choose · ←→ effort · Enter switch · Esc keep this one";

/// The effort a model list sets with the model: every level, the one shown
/// drawn as the cursor is, so where it stands on the scale is read at a
/// glance; where the scale does not fit, the level shown alone between the
/// arrows that move it. No level is marked where none is known to be in
/// force, and an em dash stands for it where the scale does not fit.
fn effort_line(dial: EffortDial, width: usize, theme: &Theme) -> Line<'static> {
    let label = Span::styled("Effort ", Style::new().fg(theme.dialog_fg));
    let chosen = Style::new().bg(theme.cursor_bg).fg(theme.cursor_fg).bold();
    let scale: usize = EFFORTS.iter().map(|level| text::width(level) + 2).sum();
    if text::width(&label.content) + scale > width {
        let shown = dial.level().unwrap_or("—");
        return Line::from(vec![
            label,
            Span::styled(format!("‹ {shown} ›"), Style::new().fg(theme.dialog_fg)),
        ]);
    }
    let mut spans = vec![label];
    spans.extend(EFFORTS.iter().map(|level| {
        let style = match dial.level() == Some(*level) {
            true => chosen,
            false => Style::new().fg(theme.dialog_dim),
        };
        Span::styled(format!(" {level} "), style)
    }));
    Line::from(spans)
}

/// How wide a described list's name and id columns are: as wide as the widest
/// of each, so every row's id starts in one column and its note in another.
struct PickColumns {
    described: bool,
    name: usize,
    value: usize,
}

impl PickColumns {
    fn of(picker: &Picker, described: bool) -> Self {
        let widest = |width: fn(&crate::app::Choice) -> usize| {
            picker.options.iter().map(width).max().unwrap_or(0)
        };
        Self {
            described,
            name: widest(|choice| text::width(choice.name.as_deref().unwrap_or(&choice.value))),
            value: widest(|choice| match choice.name {
                Some(_) => text::width(&choice.value),
                None => 0,
            }),
        }
    }

    /// A row's name and id, set in their columns, and its note.
    ///
    /// A row with no name of its own is its id, in the name column: the id
    /// again beside it would say nothing more.
    fn row(&self, choice: &crate::app::Choice, purpose: Purpose) -> (String, String) {
        let value = match purpose {
            Purpose::Theme => choice.value.to_lowercase(),
            Purpose::Model | Purpose::Effort => choice.value.clone(),
            // What choosing one of these sends — an agent's id, a prompt's
            // place among those sent, an answer's word — is the shell's to
            // read, and the row's name already says which it is.
            Purpose::Agent
            | Purpose::Rewind
            | Purpose::Question
            | Purpose::Quit
            | Purpose::Unsaved
            | Purpose::Conflict => String::new(),
        };
        if !self.described {
            return (value, String::new());
        }
        let (name, id) = match &choice.name {
            Some(name) => (name.clone(), value),
            None => (value, String::new()),
        };
        let said = format!(
            "{}{PICK_GAP}{}",
            text::pad(&name, self.name),
            text::pad(&id, self.value)
        );
        let note = choice
            .note
            .as_deref()
            .map(|note| format!("{PICK_GAP}{note}"))
            .unwrap_or_default();
        (said, note)
    }
}

/// Widest a sheet is drawn, in columns: a paragraph's measure, with room
/// for a config file's path on one line.
const SHEET_COLUMNS: u16 = 80;

/// The open sheet: its rows wrapped to its width, scrolled to where the
/// operator put it, and the keys that work on its bottom edge.
fn draw_sheet(frame: &mut Frame, body: Rect, app: &mut App, theme: &Theme) {
    let Some(sheet) = app.sheet() else {
        return;
    };
    let width = SHEET_COLUMNS.min(body.width.saturating_sub(DIALOG_MARGIN * 2));
    let text_width = usize::from(width).saturating_sub(DIALOG_INSET);
    let wrapped: Vec<String> = sheet
        .rows
        .iter()
        .flat_map(|row| sheet_rows(row, text_width))
        .collect();
    // A row of room above and below, and one each for the border and the
    // shadow, which the dialog keeps inside the body.
    let room = usize::from(body.height).saturating_sub(5);
    let max_scroll = wrapped.len().saturating_sub(room);
    let scroll = sheet.scroll.min(max_scroll);
    let footer = match (&sheet.link, max_scroll > 0) {
        (Some(_), true) => " ↑↓ scroll · o open · Esc close ",
        (Some(_), false) => " o open · Esc close ",
        (None, true) => " ↑↓ scroll · Esc close ",
        (None, false) => " Esc close ",
    };
    let title = sheet.title.clone();

    let mut lines = vec![Line::from("")];
    lines.extend(
        wrapped
            .into_iter()
            .skip(scroll)
            .take(room)
            .map(|line| Line::from(line).style(Style::new().fg(theme.dialog_fg))),
    );
    lines.push(Line::from(""));

    let inner = dialog(frame, body, (width, lines.len()), (&title, footer), theme);
    frame.render_widget(Paragraph::new(lines), inner);
    app.measured_sheet(max_scroll);
    app.drew_dialog(Some(DialogDrawn::plain(Overlay::Sheet, inner)));
}

/// `row` of a sheet in rows of `width` columns. A row that fits is drawn as
/// written, so the columns its spaces line up are kept; a longer one is
/// wrapped, each row after its first under the first's indent, so an
/// indented quote reads as one block under its head.
fn sheet_rows(row: &str, width: usize) -> Vec<String> {
    if text::width(row) <= width {
        return vec![row.to_owned()];
    }
    let body = row.trim_start_matches(' ');
    let indent = row.len() - body.len();
    if indent == 0 || indent * 2 >= width {
        return text::wrap(row, width);
    }
    let pad = " ".repeat(indent);
    text::wrap(body, width - indent)
        .into_iter()
        .map(|line| format!("{pad}{line}"))
        .collect()
}

/// The open menu's list, hung from its name on the bar and cast on what is
/// under it, and where it was drawn.
///
/// An item the session cannot do is dimmed rather than left out: the menu is
/// the catalogue of what the shell can be asked, and choosing one says why it
/// cannot. A pane the View menu shows and hides says which it is.
fn draw_menu_list(
    frame: &mut Frame,
    screen: Rect,
    open: crate::menu::Open,
    app: &App,
    theme: &Theme,
) -> Rect {
    let menu = open.menu();
    let rows: Vec<(String, String)> = menu
        .items
        .iter()
        .map(|item| {
            let keys = match item.action {
                crate::menu::Action::Pane(pane) => match app.shows(pane) {
                    true => "shown",
                    false => "hidden",
                },
                // Only a pane's row, and a rebound action's, say something that
                // changes; every other action's keys are fixed in its menu.
                _ => return (item.label.to_owned(), app.item_keys(item)),
            };
            (item.label.to_owned(), keys.to_owned())
        })
        .collect();
    let label_width = rows
        .iter()
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or(0);
    let keys_width = rows
        .iter()
        .map(|(_, keys)| keys.chars().count())
        .max()
        .unwrap_or(0);
    // A column of room either side of the text, and four between an item and
    // its keys, inside the border.
    let inner_width = label_width + keys_width + MENU_KEYS_GAP + 2;
    let width = u16::try_from(inner_width + 2)
        .unwrap_or(u16::MAX)
        .min(screen.width);
    let height = u16::try_from(rows.len() + 2)
        .unwrap_or(u16::MAX)
        .min(screen.height.saturating_sub(1));
    let (start, _) = crate::menu::title_columns()
        .get(open.menu)
        .copied()
        .unwrap_or((0, 0));
    let x = start.min(screen.right().saturating_sub(width));
    let area = Rect::new(x, screen.y.saturating_add(1), width, height);

    uncover_left_edge(frame.buffer_mut(), area);
    cast_shadow(frame, area, screen, theme);
    let bar = Style::new().bg(theme.menu_bg).fg(theme.pulldown_fg);
    let block = Block::bordered()
        .border_type(theme.menu_border)
        .border_style(bar.fg(theme.pulldown_frame))
        .style(bar);
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);

    let hot = Style::new().fg(theme.menu_hot).bold().underlined();
    let lines: Vec<Line> = menu
        .items
        .iter()
        .zip(rows)
        .enumerate()
        .map(|(at, (item, (label, keys)))| {
            let on_it = at == open.item;
            let able = app.can(item.action);
            let base = match (on_it, able) {
                (true, _) => Style::new()
                    .bg(theme.menu_cursor_bg)
                    .fg(theme.menu_cursor_fg),
                (false, true) => bar,
                (false, false) => bar.fg(theme.pulldown_dim),
            };
            let mut spans = vec![Span::styled(" ", base)];
            for (i, c) in label.chars().enumerate() {
                let style = match i == item.hot && able && !on_it {
                    true => base.patch(hot),
                    false if i == item.hot => base.underlined(),
                    false => base,
                };
                spans.push(Span::styled(c.to_string(), style));
            }
            let pad = inner_width.saturating_sub(label.chars().count() + keys.chars().count() + 2);
            spans.push(Span::styled(" ".repeat(pad), base));
            spans.push(Span::styled(keys, base.add_modifier(Modifier::DIM)));
            spans.push(Span::styled(" ", base));
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
    area
}

/// Columns between a menu item and the keys that do the same.
const MENU_KEYS_GAP: usize = 4;

/// Widest the trust question is drawn, in columns: room for a permission
/// rule or an environment variable and its value on one line.
const TRUST_COLUMNS: u16 = 84;

/// What the trust question says above the rows of what the file sets.
const TRUST_SAYS: &str = "It sets what only a config you trust may:";

/// What it says under them: what each answer leaves in force.
const TRUST_UNTIL: &str =
    "Trusted, it stays in force until the file changes. Without it, none of the above is.";

/// The keys the trust question answers to, on its bottom edge. The pause is
/// part of the answer: an Enter straight after trusting is chosen is taken as
/// the end of a typed prompt (see [`trust::Asking::on_key`]).
const TRUST_KEYS: &str = " ↑↓ choose, pause, Enter answer · Esc no · Ctrl+C twice quit ";

/// Columns between what a row of the trust question names and what it is set
/// to, and the most the name may take.
const TRUST_GAP: usize = 2;
const TRUST_NAME_COLUMNS: usize = 16;

/// The question whether to trust the repository's config: the file, what
/// trusting it puts in force, and the two answers.
///
/// The answers are always drawn, and offered alike however much fits. A file
/// that sets more than fits keeps the rows that do and says how many it left
/// out, and where to read them — cutting the answers instead would ask a
/// question nobody can answer. `hint` is what the shell has to say about a
/// key it held back, said where the operator is looking.
fn draw_trust(
    frame: &mut Frame,
    body: Rect,
    asking: &trust::Asking,
    hint: Option<&str>,
    theme: &Theme,
) {
    let width = TRUST_COLUMNS.min(body.width.saturating_sub(DIALOG_MARGIN * 2));
    let text_width = usize::from(width).saturating_sub(DIALOG_INSET);
    let plain = Style::new().fg(theme.dialog_fg);
    let wrapped = |text: &str, style: Style| -> Vec<Line<'static>> {
        text::wrap(text, text_width)
            .into_iter()
            .map(|line| Line::from(line).style(style))
            .collect()
    };

    let mut head = vec![Line::from("")];
    head.extend(wrapped(
        &text::controls_shown(&asking.question.path),
        plain.bold(),
    ));
    head.push(Line::from(""));
    head.extend(wrapped(TRUST_SAYS, plain));
    head.push(Line::from(""));

    let said = match hint {
        Some(hint) => wrapped(hint, Style::new().fg(theme.hot).bold()),
        None => wrapped(TRUST_UNTIL, plain),
    };
    let tail_rows = said.len() + trust::Answer::OFFERED.len() + 3;

    // A border above and below, and the row the shadow falls on.
    let room = usize::from(body.height)
        .saturating_sub(3)
        .saturating_sub(head.len() + tail_rows);
    let grants = trust_grants(&asking.question.grants, text_width, room, theme);

    let mut tail = vec![Line::from("")];
    tail.extend(said);
    tail.push(Line::from(""));
    for (i, answer) in trust::Answer::OFFERED.into_iter().enumerate() {
        let on_it = i == asking.at;
        let marker = if on_it { PICK_CURSOR } else { "  " };
        let row = format!(
            "{marker}{}",
            text::pad(
                &format!("{}. {}", i + 1, answer.label()),
                text_width.saturating_sub(2)
            )
        );
        tail.push(match on_it {
            true => {
                Line::from(row).style(Style::new().bg(theme.cursor_bg).fg(theme.cursor_fg).bold())
            }
            false => Line::from(row).style(plain),
        });
    }
    tail.push(Line::from(""));

    let mut lines = head;
    lines.extend(grants);
    lines.extend(tail);
    let inner = dialog(
        frame,
        body,
        (width, lines.len()),
        ("Trust this repository's config?", TRUST_KEYS),
        theme,
    );
    frame.render_widget(Paragraph::new(lines), inner);
}

/// The rows of what a config sets, in `columns`, the name of each in a column
/// of its own and its value wrapped beside it, in no more than `room` lines.
///
/// A value is drawn as it was written — every space kept and every control
/// character shown — since what is asked for is what the operator agrees to.
/// Rows are kept whole: half a permission rule reads as a different rule.
/// What is left out is counted on the last line, with where to read it.
fn trust_grants(
    grants: &[(String, String)],
    columns: usize,
    room: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let name_width = grants
        .iter()
        .map(|(name, _)| text::width(&text::controls_shown(name)))
        .max()
        .unwrap_or(0)
        .min(TRUST_NAME_COLUMNS);
    let value_width = columns.saturating_sub(name_width + TRUST_GAP).max(1);
    let name_style = Style::new().fg(theme.dialog_fg).bold();
    let value_style = Style::new().fg(theme.dialog_fg);

    let rows: Vec<Vec<Line<'static>>> = grants
        .iter()
        .map(|(name, value)| {
            text::wrap_exact(&text::controls_shown(value), value_width)
                .into_iter()
                .enumerate()
                .map(|(i, part)| {
                    // A profile's name is any key the file wrote, and is
                    // agreed to with the rest of the row.
                    let name = match i {
                        0 => text::truncate(&text::controls_shown(name), name_width),
                        _ => String::new(),
                    };
                    Line::from(vec![
                        Span::styled(text::pad(&name, name_width + TRUST_GAP), name_style),
                        Span::styled(part, value_style),
                    ])
                })
                .collect()
        })
        .collect();
    if rows.iter().map(Vec::len).sum::<usize>() <= room {
        return rows.into_iter().flatten().collect();
    }

    // The last line the room has goes to the count of what is left out.
    let mut lines = Vec::new();
    let mut kept = 0;
    for row in &rows {
        if lines.len() + row.len() >= room {
            break;
        }
        lines.extend(row.iter().cloned());
        kept += 1;
    }
    if room > 0 {
        lines.push(
            Line::from(format!(
                "… and {} more; `niobe trust` lists them all",
                rows.len() - kept
            ))
            .style(value_style.italic()),
        );
    }
    lines
}

/// Columns a dialog's frame and padding take from its width: a border and two
/// columns of padding on each side.
pub(crate) const DIALOG_INSET: usize = 6;

/// The rows of the body a dialog's contents cannot have: its top and bottom
/// borders, and the row [`dialog`] leaves under it.
const DIALOG_CLEARANCE: usize = 3;

/// Draws a dialog's frame, centred in `body` over whatever is there, with its
/// shadow, and returns the area inside it. `size` is the width and the number
/// of lines it will hold; `titles` are the text on its top and bottom edges.
pub(crate) fn dialog(
    frame: &mut Frame,
    body: Rect,
    size: (u16, usize),
    titles: (&str, &str),
    theme: &Theme,
) -> Rect {
    let (width, lines) = size;
    let (title, footer) = titles;
    let height = u16::try_from(lines + 2)
        .unwrap_or(u16::MAX)
        .min(body.height.saturating_sub(1));
    let [area] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(body);
    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(area);

    uncover_left_edge(frame.buffer_mut(), area);
    cast_shadow(frame, area, body, theme);

    let frame_style = Style::new().fg(theme.dialog_frame).bg(theme.dialog_bg);
    let block = Block::bordered()
        .border_type(theme.border_focus)
        .border_style(frame_style)
        .style(Style::new().bg(theme.dialog_bg).fg(theme.dialog_fg))
        .padding(Padding::horizontal(2))
        .title_top(
            Line::from(format!(" {title} "))
                .style(frame_style.fg(theme.dialog_title).bold())
                .centered(),
        )
        .title_bottom(Line::from(footer.to_owned()).style(frame_style).centered());
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    inner
}

/// Blanks each character two columns wide whose second half is under the
/// left edge of `area`. A terminal draws such a character over the column
/// after it whatever is drawn there, and ratatui sends nothing for that
/// column, so the border of whatever is drawn over `area` — a dialog, an open
/// menu, a completion list — would be missing on that row; the half left
/// outside reads as a blank instead.
pub(crate) fn uncover_left_edge(buffer: &mut ratatui::buffer::Buffer, area: Rect) {
    let Some(left) = area.x.checked_sub(1) else {
        return;
    };
    for y in area.top()..area.bottom() {
        if let Some(cell) = buffer.cell_mut((left, y))
            && text::width(cell.symbol()) > 1
        {
            cell.set_char(' ');
        }
    }
}

/// Darkens the two columns right of `area` and the row under it, offset by
/// one, the way a dialog in Far Manager or Turbo Vision stands off the
/// screen, within `bounds`.
///
/// Every cell under the shadow keeps its own character and is redrawn in the
/// theme's shadow colours with no attribute of its own, so the text under it
/// recedes and still reads. A picture's keeps its foreground, which says
/// which picture it is a part of. Nothing is drawn over a blank: a shading glyph
/// there would join the words around it into one, and where the shadow is
/// the panes' own colour the dialog's face is what marks its edge.
pub(crate) fn cast_shadow(frame: &mut Frame, area: Rect, bounds: Rect, theme: &Theme) {
    let right = Rect::new(area.right(), area.y.saturating_add(1), 2, area.height);
    let below = Rect::new(area.x.saturating_add(2), area.bottom(), area.width, 1);
    let buffer = frame.buffer_mut();
    for strip in [right, below] {
        for at in strip.intersection(bounds).positions() {
            if let Some(cell) = buffer.cell_mut(at) {
                if !crate::picture::is_placeholder(cell) {
                    cell.set_fg(theme.shadow_fg);
                }
                cell.set_bg(theme.shadow);
                cell.modifier = Modifier::empty();
            }
        }
    }
}

/// What the shell says when it has fewer than eighty by twenty-four to draw in.
///
/// Drawing the four regions anyway would produce panes one row high with their
/// borders overlapping their contents, which reads as a broken program rather
/// than a small window. `hint` is what the shell has to say about a key it
/// held back: a question waiting is not drawn here, and a key pressed at it
/// is answered with why it was not taken.
fn draw_too_small(frame: &mut Frame, area: Rect, hint: Option<&str>, theme: &Theme) {
    let (columns, rows) = MIN_SIZE;
    let mut lines = vec![
        Line::from("niobe").style(Style::new().fg(theme.hot).bold()),
        Line::from(format!("needs {columns}×{rows}")),
        Line::from(format!("this window is {}×{}", area.width, area.height))
            .style(Style::new().fg(theme.dim)),
    ];
    if let Some(hint) = hint {
        lines.push(Line::from(""));
        lines.push(Line::from(hint.to_owned()).style(Style::new().fg(theme.hot).bold()));
    }

    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: true })
            .alignment(Alignment::Center)
            .style(Style::new().bg(theme.pane_bg).fg(theme.fg)),
        area,
    );
}

/// The menu row: the menus on the left, on the right what the session is,
/// what it is doing and the time of day, and between them the project the
/// session runs in, centred and drawn as a block in the menus' hot colour so
/// that it is the first thing on the row the eye finds.
///
/// The theme is not named here. The View menu is where a palette is changed,
/// and a row that says which one is on says nothing the screen does not
/// already show.
fn draw_menu(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let bar = Style::new().bg(theme.menu_bg).fg(theme.menu_fg);
    let left = Line::from(menu_spans(app.menu().map(|open| open.menu), theme));

    let room = usize::from(area.width).saturating_sub(left.width() + MENU_GAP);
    let identity = fitted(identity_segments(app, theme), room);

    let menus = u16::try_from(left.width()).unwrap_or(u16::MAX);
    frame.render_widget(Paragraph::new(left).style(bar), area);
    let mut drawn = 0;
    if !identity.is_empty() {
        // Only the identity's own cells: a paragraph's style is laid over its
        // whole area, which over the row would repaint the menus' titles.
        let line = Line::from(segment_spans(identity));
        drawn = u16::try_from(line.width())
            .unwrap_or(u16::MAX)
            .min(area.width);
        let right = Rect {
            x: area.right().saturating_sub(drawn),
            width: drawn,
            ..area
        };
        frame.render_widget(Paragraph::new(line).style(bar), right);
    }
    if let Some((at, label)) = project_badge(&app.repo().name, area, menus, drawn) {
        let badge = Style::new().bg(theme.menu_hot).fg(theme.menu_bg).bold();
        frame.render_widget(Paragraph::new(label).style(badge), at);
    }
}

/// The menus, each with its hot key accented and underlined, and the one
/// that is open, if one is, drawn as a block.
///
/// A terminal with no underline drops the underline and keeps the colour, so
/// the hot key is still marked on one that has only the sixteen attributes.
/// Each name has a column either side, which is where
/// [`crate::menu::title_columns`] says it is.
fn menu_spans(open: Option<usize>, theme: &Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (at, menu) in crate::menu::MENUS.iter().enumerate() {
        let (plain, hot) = match open == Some(at) {
            true => (
                Style::new().fg(theme.menu_bg).bg(theme.menu_fg),
                theme.open_menu_hot(),
            ),
            false => (Style::new().fg(theme.menu_fg), theme.menu_hot),
        };
        let mut chars = menu.name.chars();
        let first = chars.next().unwrap_or(' ');
        spans.push(Span::styled(" ", plain));
        spans.push(Span::styled(
            first.to_string(),
            plain.fg(hot).bold().underlined(),
        ));
        spans.push(Span::styled(chars.as_str().to_owned(), plain));
        spans.push(Span::styled(" ", plain));
    }
    spans
}

/// One thing the menu row says about the session.
///
/// Kept as text rather than drawn where it is built, so the row can drop whole
/// segments when the terminal narrows and so a test can read what it says
/// without reading a frame.
#[derive(Debug, Clone, PartialEq)]
struct Segment {
    text: String,
    style: Style,
}

/// What the session is, what it is doing, and what time it is — in the order
/// the row gives them up, which is right to left.
///
/// Errors come first because they are the last thing to be dropped: a turn
/// that hit errors says so wherever the operator is looking, without opening
/// a pane. Only the errors since the operator last sent a prompt are counted:
/// each is in the transcript where it happened, and sending the next prompt
/// is what the operator does once they have read it, so the count says what
/// is still to be read and goes once it has been, rather than growing for the
/// whole session until nobody reads it.
fn identity_segments(app: &App, theme: &Theme) -> Vec<Segment> {
    let mut segments = Vec::new();

    let errors = app.session().errors_since_prompt();
    if errors > 0 {
        segments.push(Segment {
            text: match errors {
                1 => "\u{26a0} 1 error".to_owned(),
                n => format!("\u{26a0} {n} errors"),
            },
            style: Style::new().fg(theme.del).bold(),
        });
    }

    if let Some(model) = model_named(app.session()) {
        segments.push(Segment {
            text: model.to_owned(),
            style: Style::new().fg(theme.menu_fg).bold(),
        });
    }
    // Beside the model, since it is how hard that model works on a turn.
    if let Some(effort) = app.effort() {
        segments.push(Segment {
            text: format!("{effort} effort"),
            style: Style::new().fg(theme.menu_fg),
        });
    }
    // The plan as the backend named it: which subscription the session draws
    // on is what its usage windows are windows of. The backend and the
    // profile are not named beside it — the Settings sheet names them — since
    // a profile called after a plan read as a second, different plan.
    if let Some(plan) = app.session().plan() {
        segments.push(Segment {
            text: plan.to_owned(),
            style: Style::new().fg(theme.menu_fg),
        });
    }

    segments.push(Segment {
        text: state_label(app),
        style: Style::new().fg(theme.hot),
    });

    if let Some(clock) = app.clock() {
        segments.push(Segment {
            text: clock.to_string(),
            style: Style::new().fg(theme.menu_fg).dim(),
        });
    }

    segments
}

/// What the session is doing, which is not always a turn.
///
/// A shell with nothing listening, and one whose subprocess has started and
/// not yet said anything, are both states the operator has to be able to tell
/// from a session that is merely quiet: a prompt typed into either goes
/// nowhere it will be answered from.
fn state_label(app: &App) -> String {
    let pulse = app.pulse();
    // A turn that is running settles it: the session is working and nothing
    // else is truer — unless the backend has not said a word since it
    // started, which is a turn waiting on an answer that may never come.
    if pulse.working {
        return match (app.heard(), pulse.since) {
            (false, Some(since)) => {
                format!("\u{25cf} no answer yet {}", clock::spent(since))
            }
            (false, None) => "\u{25cf} no answer yet".to_owned(),
            (true, _) => pulse_label(pulse),
        };
    }
    if !app.is_attached() {
        return "\u{25cb} not attached".to_owned();
    }
    // A backend that ended is not starting, however little it said first.
    if app.session().fatal_error().is_some() {
        return "\u{25cb} ended".to_owned();
    }
    // The CLI says what it runs only when a turn starts, but it answers what
    // it offers — its commands, its models — as soon as it is up: anything it
    // has said means it is no longer starting.
    if app.session().meta().is_none() && !app.heard() {
        return "\u{25cb} starting".to_owned();
    }
    // Agents at work after the turn that started them ended are work the
    // session is doing; how long they have been at it is each one's own,
    // which its row at the foot says.
    // A wakeup pending is the session coming back by itself, which an idle
    // one would deny.
    // Processes a command left running are work too, going on now, so they
    // outrank a wakeup still to come.
    match (
        app.agents_at_work(),
        app.processes_left_running(),
        app.wakes_at(),
    ) {
        (0, 0, None) => pulse_label(pulse),
        (0, 0, Some(when)) => format!("{WAKEUP_GLYPH} wakes {when}"),
        (0, processes, _) => format!("\u{25cf} {}", left_running(processes)),
        (agents, _, _) => format!("\u{25cf} {}", at_work(agents)),
    }
}

/// `1 process running`, `3 processes running`.
fn left_running(processes: usize) -> String {
    match processes {
        1 => "1 process running".to_owned(),
        _ => format!("{processes} processes running"),
    }
}

/// What marks a wakeup the agent scheduled, on the menu row and at the foot.
const WAKEUP_GLYPH: &str = "\u{25f7}";

/// `1 agent at work`, `3 agents at work`.
fn at_work(agents: usize) -> String {
    match agents {
        1 => "1 agent at work".to_owned(),
        _ => format!("{agents} agents at work"),
    }
}

/// `● working 38s` while a turn is running, `○ idle 1m 12s` otherwise: a glyph
/// that fills when there is work, the word for it, and how long it has been
/// that way.
///
/// The duration is left off until the event loop has handed a clock in. How
/// long a session has been idle is a measurement, and a shell that has not
/// been told the time has not made it.
fn pulse_label(pulse: crate::app::Pulse) -> String {
    let (glyph, word) = match pulse.working {
        true => ("\u{25cf}", "working"),
        false => ("\u{25cb}", "idle"),
    };
    match pulse.since {
        Some(since) => format!("{glyph} {word} {}", clock::spent(since)),
        None => format!("{glyph} {word}"),
    }
}

/// The segments that fit in `room` columns, whole ones only.
///
/// Whole segments give way, rightmost first: half a model id, or a clock
/// missing a digit, reads as a different figure, and a figure that is not what
/// was measured is the one thing the shell never draws.
fn fitted(mut segments: Vec<Segment>, room: usize) -> Vec<Segment> {
    while !segments.is_empty() && segments_width(&segments) > room {
        segments.pop();
    }
    segments
}

/// The columns a group of segments takes, gaps included.
fn segments_width(segments: &[Segment]) -> usize {
    let text: usize = segments.iter().map(|s| text::width(&s.text)).sum();
    // A gap between each pair, and one column before the border.
    text + segments.len() * MENU_GAP
}

/// The fewest cells of a project's name a cut badge keeps, its ellipsis
/// among them: three letters and a `…` say less than no badge, since the
/// session pane's title names the project whole.
const PROJECT_CUT_MIN: usize = 5;

/// Where the menu row's project badge goes, and what it says: the name the
/// repository's directory goes by, a column of padding either side.
///
/// Centred on the row, as a window's title is, where that leaves it clear of
/// the `menus` on the left and the `identity` on the right by [`MENU_GAP`];
/// moved toward the middle of the gap between them where it would not be;
/// cut where the gap is narrower than the name, and left off where it is
/// too narrow for even a cut one. The identity is measured before the badge
/// is placed, so the model, the session's state and the clock never give
/// way to it.
fn project_badge(name: &str, row: Rect, menus: u16, identity: u16) -> Option<(Rect, String)> {
    let name = name.trim();
    let gap = u16::try_from(MENU_GAP).unwrap_or(u16::MAX);
    let start = row.x.saturating_add(menus).saturating_add(gap);
    let end = row.right().saturating_sub(identity.saturating_add(gap));
    let room = usize::from(end.saturating_sub(start)).saturating_sub(2);
    let whole = text::width(name);
    let shown = text::truncate(name, room);
    let kept = text::width(&shown);
    if whole == 0 || kept < whole.min(PROJECT_CUT_MIN) {
        return None;
    }
    let label = format!(" {shown} ");
    let width = u16::try_from(text::width(&label)).ok()?;
    let centred = row.x.saturating_add(row.width.saturating_sub(width) / 2);
    let x = centred.min(end.saturating_sub(width)).max(start);
    Some((Rect { x, width, ..row }, label))
}

fn segment_spans(segments: Vec<Segment>) -> Vec<Span<'static>> {
    let mut spans = Vec::with_capacity(segments.len() * 2 + 1);
    for segment in segments {
        spans.push(Span::styled(segment.text, segment.style));
        spans.push(Span::raw(" ".repeat(MENU_GAP)));
    }
    spans
}

fn draw_body(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    use crate::menu::SidePane;

    match app.screen() {
        crate::screen::Screen::Editor => {
            let around = crate::editor::Around {
                waiting: app.where_the_question_waits(),
                hint: app.hint().map(str::to_owned),
                pictures: app.pictures_drawn(),
            };
            let moment = app.editor_moment();
            crate::editor::draw(frame, area, app.editor_mut(), &around, moment, theme);
            return;
        }
        crate::screen::Screen::Logos => {
            let hint = app.hint().map(str::to_owned);
            let (view, absent) = app.logos_view();
            let absent = absent.map(str::to_owned);
            let around = crate::logos_view::Around {
                absent: absent.as_deref(),
                hint: hint.as_deref(),
            };
            crate::logos_view::draw(frame, area, view, &around, theme);
            return;
        }
        crate::screen::Screen::Terminal => {
            app.console_view()
                .drawn_at(crate::console_view::screen_size(area));
            crate::console_view::draw(frame, area, app.console_view(), theme);
            return;
        }
        crate::screen::Screen::Session => {}
    }

    // The Activity pane is not in the stack: what it listed running is drawn
    // at the foot of the transcript, and the keyboard passes it by.
    app.pane_not_drawn(Pane::Activity);
    let shown: Vec<SidePane> = SidePane::ALL
        .into_iter()
        .filter(|pane| app.shows(*pane))
        .collect();
    if area.width < WIDE_COLUMNS || shown.is_empty() {
        app.right_stack_hidden();
        draw_session(frame, area, false, app, theme);
        return;
    }

    // A column of desktop at each edge of the screen and one between the
    // session and the stack, so the panes stand off the screen's edges as
    // they stand off each other. The transcript is what a session is read
    // in; the panes beside it are figures, and a figure needs a fraction of
    // the width a paragraph does.
    let panes = area.inner(Margin::new(DESKTOP_MARGIN, 0));
    let [left, right] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(stack_columns(area.width)),
    ])
    .spacing(DESKTOP_MARGIN)
    .areas(panes);

    draw_session(frame, left, true, app, theme);

    // Usage takes the rows its figures need and no more — none where it has
    // nothing to say — and Changes takes what remains. A pane the operator
    // hid gives its rows to the other, and Usage alone leaves desktop under
    // it.
    let usage_rows = usage_height(app).min(right.height);
    let mut constraints: Vec<Constraint> = shown
        .iter()
        .map(|pane| match pane {
            SidePane::Usage => Constraint::Length(usage_rows),
            SidePane::Changes => Constraint::Fill(1),
        })
        .collect();
    if !shown.contains(&SidePane::Changes) {
        constraints.push(Constraint::Fill(1));
        app.pane_not_drawn(Pane::Changes);
    }
    let areas = Layout::vertical(constraints).split(right);

    for (pane, at) in shown.iter().zip(areas.iter()) {
        match pane {
            SidePane::Usage if at.height == 0 => {}
            SidePane::Usage => draw_usage(frame, *at, app, theme),
            SidePane::Changes => draw_changes(frame, *at, app, theme),
        }
    }
}

/// How wide the right-hand stack is on a body `width` columns wide: a third
/// of it, but never narrower than [`STACK_LEAST`] nor wider than
/// [`STACK_MOST`], past which the panes' rows only grow longer gaps and the
/// columns are worth more as transcript. From 120 columns that leaves the
/// plan's window rows a bar beside their share and their reset.
pub(crate) fn stack_columns(width: u16) -> u16 {
    (width / 3).clamp(STACK_LEAST, STACK_MOST)
}

/// The narrowest the right-hand stack is drawn.
const STACK_LEAST: u16 = 34;

/// The widest the right-hand stack is drawn.
const STACK_MOST: u16 = 52;

/// How a pane's border is drawn: the pane with the keyboard in the theme's
/// focus line and colour, every other pane in its plain line and the frame
/// colour.
///
/// Two marks say which pane has the keyboard — the line and the colour — and
/// the line is the one that survives a monochrome terminal, the way the
/// window with the keyboard in Turbo Vision was the one with the double
/// frame. The design's glow has no cell to be drawn in, and the two marks
/// carry what it said. The title is drawn alike on every pane: a bar on the
/// one with the keyboard read as a highlight on its name.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Border {
    kind: BorderType,
    /// The scrollbar's track, which is drawn over the border and has to read
    /// as the same line.
    track: &'static str,
    style: Style,
}

impl Border {
    pub(crate) fn of(focused: bool, theme: &Theme) -> Self {
        let (kind, colour) = match focused {
            true => (theme.border_focus, theme.frame_focus),
            false => (theme.border, theme.frame),
        };
        Border {
            kind,
            track: kind.to_border_set().vertical_right,
            style: Style::new().fg(colour),
        }
    }
}

/// The pane frame every pane shares: the border [`Border`] says, the title
/// centred on the top edge, and a column either side between the border and
/// what is written inside it.
///
/// What a pane holds starts on the row under its title, with no blank row
/// between: the title already stands apart on the border, and a row of the
/// changed files or of the agents at work is worth more than the room.
pub(crate) fn pane(title: impl Into<String>, border: Border, theme: &Theme) -> Block<'static> {
    frame_of(border, theme).title_top(
        Line::from(format!(" {} ", title.into()))
            .style(title_style(theme.title))
            .centered(),
    )
}

/// The frame of [`pane`] with nothing on its top edge yet.
pub(crate) fn frame_of(border: Border, theme: &Theme) -> Block<'static> {
    Block::bordered()
        .border_type(border.kind)
        .border_style(border.style)
        .style(Style::new().bg(theme.pane_bg).fg(theme.fg))
        .padding(Padding::horizontal(1))
}

/// A title in `colour`, the same whether or not the pane has the keyboard:
/// the frame says which one does, by its line and its colour, and a title
/// drawn as a solid bar read as a highlight on whatever it named.
fn title_style(colour: Color) -> Style {
    Style::new().fg(colour).bold()
}

/// The session pane's frame: what the session is about, or the repository's
/// name where nothing is known yet, centred on the top edge as every other
/// pane's title is.
///
/// The prompt that began the session is written the way the operator typed
/// it — a bold `> ` and the user's colour. A title the backend made is not
/// theirs, and is drawn as a title is: in the title colour, with no prompt
/// marker.
fn session_frame(
    caption: Option<String>,
    titled: bool,
    repo: &str,
    border: Border,
    width: u16,
    theme: &Theme,
) -> Block<'static> {
    let Some(caption) = caption else {
        return pane(session_caption(None, repo, width), border, theme);
    };
    let text = text::truncate_words(
        &caption,
        usize::from(width.saturating_sub(TITLE_MARGIN + 2)),
    );
    let line = match titled {
        true => vec![Span::styled(format!(" {text} "), title_style(theme.title))],
        false => {
            let style = title_style(theme.user);
            vec![
                Span::styled(" > ", style),
                Span::styled(format!("{text} "), style.remove_modifier(Modifier::BOLD)),
            ]
        }
    };
    frame_of(border, theme).title_top(Line::from(line).centered())
}

/// The session pane: the transcript, and the composer under it. `panes` is
/// whether the right-hand stack is on screen beside it, which decides whether
/// Tab has anywhere to go.
fn draw_session(frame: &mut Frame, area: Rect, panes: bool, app: &mut App, theme: &Theme) {
    app.measured_session(area);
    app.drew_jump(None);
    let border = Border::of(app.focus() == Focus::Session, theme);
    // Narrowed to one agent, the transcript says so where the eye reads
    // what the session is about: below it is not the whole session.
    let (caption, titled) = match app.only_agent_tag() {
        Some(tag) => (
            Some(format!("only {tag}'s entries · s in a side pane shows all")),
            true,
        ),
        None => (app.caption(), app.titled()),
    };
    let block = session_frame(caption, titled, &app.repo().name, border, area.width, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    app.lay_out_at(usize::from(inner.width));
    find_in_transcript(app, inner.width, theme);
    fit_placeholder(app, panes, inner.width, theme);

    // The composer grows with what is typed into it, up to a third of the pane,
    // so a long prompt is editable without hiding the transcript behind it.
    // The shell's own reply wraps in the bar rather than being cut, and takes
    // a row of its own only while it is too long for one.
    // The box is as tall as the rows the editor wraps what is typed into, not
    // its lines: a line too long for the box's width is drawn over several
    // rows, and a box a row short of them scrolls the prompt's first rows out
    // of sight.
    let said = bar_says(app, panes, theme, bar_room(app, inner.width));
    let typed = editor_rows(app, &said, inner.width);
    let cap = usize::from(inner.height / 3).max(1);
    let composer_rows = u16::try_from(typed.max(said.len()).min(cap)).unwrap_or(1);
    app.composer_fits(typed <= cap);
    let shelf = shelf_for(app, inner, theme);
    let reading = reading_label(app, shelf.is_some());

    let [transcript, divider, pictures, composer] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(shelf.as_ref().map_or(0, Shelf::rows)),
        Constraint::Length(composer_rows),
    ])
    .areas(inner);

    // The scrollbar is drawn on the pane's own border rather than inside the
    // room the padding keeps, so a transcript that overflows does not gain a
    // second vertical line beside the one the pane already has.
    draw_transcript(
        frame,
        transcript,
        (area.right().saturating_sub(1), border),
        app,
        theme,
    );

    frame.render_widget(
        Paragraph::new(divider_line(
            app.recall_label()
                .or(reading)
                .or_else(|| app.kept_label())
                .or_else(|| app.held_label()),
            app.session().goal(),
            app.session().open_questions(),
            divider.width,
            theme,
        ))
        .style(
            Style::new()
                .fg(divider_colour(app, theme))
                .bg(theme.pane_bg),
        ),
        divider,
    );

    if let Some(shelf) = shelf {
        let clock = app.wall_clock().unwrap_or_default();
        shelf.draw(
            frame.buffer_mut(),
            beside_the_lead(app, pictures),
            clock,
            theme,
        );
    }
    draw_ask_bar(frame, composer, said, app, theme);
    draw_mention(frame, transcript, composer, app, theme);
}

/// The pictures of the images attached to the prompt, and a tile for each
/// still being read, in the session pane's `inner` room; `None` where there
/// are none or no room for them. Not while the bar edits a search or a
/// command, which send no image, nor while a question waits, whose answers
/// the rows are left to.
fn shelf_for(app: &App, inner: Rect, theme: &Theme) -> Option<Shelf> {
    if app.finding().is_some() || app.shell_mode() || app.asking().is_some() {
        return None;
    }
    let columns = usize::from(beside_the_lead(app, inner).width);
    Shelf::of(
        &app.previews(),
        app.images_reading(),
        (columns, crate::shelf::room_in(inner.height)),
        app.pictures_drawn(),
        theme,
    )
}

/// The part of `area` under which the prompt's words are, past its badge.
fn beside_the_lead(app: &App, area: Rect) -> Rect {
    let lead = u16::try_from(lead_width(app))
        .unwrap_or(u16::MAX)
        .min(area.width);
    Rect {
        x: area.x + lead,
        width: area.width - lead,
        ..area
    }
}

/// What the rule above the composer says while an image is being read and no
/// tile stands for it, `shelved` saying whether one does.
fn reading_label(app: &App, shelved: bool) -> Option<String> {
    let said = match (shelved, app.images_reading().count) {
        (true, _) | (_, 0) => return None,
        (false, 1) => "reading the image".to_owned(),
        (false, reading) => format!("reading {reading} images"),
    };
    let tenths = app.wall_clock().unwrap_or_default().as_millis() / 100;
    let spinner = SPINNER[usize::try_from(tenths % 10).unwrap_or(0)];
    Some(format!("{spinner} {said}"))
}

/// The rule between the transcript and the composer, `width` columns wide,
/// with `label` set into it where the composer holds a recalled prompt, an image is
/// being read or prompts wait behind a clear, and after it where the session's goal
/// stands while one is set.
///
/// The label is on the divider rather than on the bar beside the prompt: a
/// recalled prompt can fill every column of the bar, and this is the one
/// thing the operator must not miss about it. The goal is on it because it
/// is about every turn to come, and the rule is drawn whatever the
/// transcript shows; it takes no more than [`GOAL_COLUMNS`] and three
/// quarters of the rule, so however long the reason a check gave, a stretch
/// of plain rule parts it from the prompt. After them, how many questions
/// the agent asked in its replies are still to be answered, and where they
/// are listed, since each is far up the transcript once the agent moves on.
fn divider_line(
    label: Option<String>,
    goal: Option<&Goal>,
    questions: usize,
    width: u16,
    theme: &Theme,
) -> Line<'static> {
    let width = usize::from(width);
    let labels = label
        .map(|label| {
            let said = Span::styled(label, Style::new().fg(theme.hot).bold());
            (said, Span::raw(""), width)
        })
        .into_iter()
        .chain(goal.map(|goal| {
            let (mark, rest) = crate::goal::status(goal, theme);
            (mark, rest, GOAL_COLUMNS.min(width * 3 / 4))
        }))
        .chain((questions > 0).then(|| {
            let (mark, rest) = questions_waiting(questions, theme);
            (mark, rest, width)
        }));
    let mut spans = Vec::new();
    let mut room = width;
    for (mark, rest, most) in labels {
        let columns = most.min(room.saturating_sub(1));
        if columns < 3 {
            break;
        }
        let label = rule_label(mark, rest, columns);
        let drawn: usize = label.iter().map(|span| text::width(&span.content)).sum();
        room = room.saturating_sub(1).saturating_sub(drawn);
        spans.push(Span::raw("─"));
        spans.extend(label);
    }
    spans.push(Span::raw("─".repeat(room)));
    Line::from(spans)
}

/// How many questions the agent asked in its replies are still to be
/// answered, as a label on the rule: the count in the warning colour, and
/// the command that lists them.
fn questions_waiting(open: usize, theme: &Theme) -> (Span<'static>, Span<'static>) {
    let counted = match open {
        1 => "? 1 question in a reply".to_owned(),
        _ => format!("? {open} questions in replies"),
    };
    (
        Span::styled(counted, Style::new().fg(theme.warn).bold()),
        Span::styled(" · /questions", Style::new().fg(theme.dim)),
    )
}

/// The most columns the goal takes on the rule: enough for the mark, the
/// verdict and the opening of the reason a check gave, which is where it
/// says what is missing.
const GOAL_COLUMNS: usize = 72;

/// `mark` and `rest` as one label on the rule, a space either side, cut to
/// `columns` cells as one run of text would be, each part in its own style.
fn rule_label(mark: Span<'static>, rest: Span<'static>, columns: usize) -> Vec<Span<'static>> {
    let said = text::truncate(
        &format!("{}{}", mark.content, rest.content),
        columns.saturating_sub(2),
    );
    let (marked, rested) = match said.strip_prefix(mark.content.as_ref()) {
        Some(rested) => (mark.content.into_owned(), rested.to_owned()),
        None => (said, String::new()),
    };
    vec![
        Span::styled(format!(" {marked}"), mark.style),
        Span::styled(format!("{rested} "), rest.style),
    ]
}

/// The files an `@` word could name, or the backend's commands the `/` that
/// opens the prompt could, as a list standing on the divider above the bar,
/// over the foot of the transcript, lined up with what is typed.
fn draw_mention(frame: &mut Frame, transcript: Rect, bar: Rect, app: &App, theme: &Theme) {
    let (files, selected) = app.mention_files();
    if !files.is_empty() {
        let rows = files
            .iter()
            .map(|file| ((*file).to_owned(), None))
            .collect();
        draw_offer(
            frame,
            (transcript, bar),
            app,
            theme,
            (" @ file ", rows, selected),
        );
        return;
    }
    let (commands, selected) = app.offered_commands();
    if !commands.is_empty() {
        let rows = commands
            .iter()
            .map(|command| {
                let named = match &command.argument_hint {
                    Some(hint) => format!("/{} {hint}", command.name),
                    None => format!("/{}", command.name),
                };
                (named, Some(command.description.as_str()))
            })
            .collect();
        draw_offer(
            frame,
            (transcript, bar),
            app,
            theme,
            (" / command ", rows, selected),
        );
    }
}

/// The widest a command's description is drawn beside its name, so that one
/// long description does not stretch the list across the whole transcript.
const OFFER_DETAIL: usize = 56;

/// One list of what the word being typed could become: its title, each row as
/// what goes into the prompt and what it is, and the row Enter would take.
type Offer<'a> = (&'static str, Vec<(String, Option<&'a str>)>, usize);

/// Draws `offer` over the foot of `transcript`, starting where the bar's
/// prompt starts.
fn draw_offer(
    frame: &mut Frame,
    (transcript, bar): (Rect, Rect),
    app: &App,
    theme: &Theme,
    (title, rows, selected): Offer<'_>,
) {
    let lead = u16::try_from(lead_width(app)).unwrap_or(u16::MAX);
    let x = bar.x.saturating_add(lead).min(transcript.right());
    let room = transcript.right().saturating_sub(x);
    let named = rows
        .iter()
        .map(|(row, _)| text::width(row))
        .max()
        .unwrap_or(0);
    let detail = rows
        .iter()
        .filter_map(|(_, detail)| detail.map(|detail| text::width(first_line(detail))))
        .max()
        .map_or(0, |widest| widest.min(OFFER_DETAIL) + 2);
    // A border either side, and a column of padding inside each.
    let width = u16::try_from(named + detail + 4)
        .unwrap_or(u16::MAX)
        .min(room);
    let shown = rows
        .len()
        .min(usize::from(transcript.height.saturating_sub(2)));
    if shown == 0 || width < 5 {
        return;
    }
    let height = u16::try_from(shown + 2).unwrap_or(u16::MAX);
    let area = Rect::new(x, transcript.bottom().saturating_sub(height), width, height);

    let inside = usize::from(width.saturating_sub(4));
    let lines: Vec<Line<'static>> = rows
        .iter()
        .take(shown)
        .enumerate()
        .map(|(at, (row, detail))| {
            let chosen = at == selected;
            let style = match chosen {
                true => Style::new().fg(theme.pane_bg).bg(theme.hot).bold(),
                false => Style::new().fg(theme.fg),
            };
            let Some(detail) = detail else {
                // A file's name is the end of its path, so a path too long
                // for the list keeps that and gives up its leading
                // directories.
                let shown = format!(
                    " {} ",
                    text::pad(&text::truncate_start(row, inside), inside)
                );
                return Line::from(shown).style(style);
            };
            // The names are a column, so the descriptions start together.
            let row = text::truncate(row, inside);
            let row = text::pad(&row, named.min(inside));
            let left = inside.saturating_sub(text::width(&row));
            let said = match left > 2 {
                true => format!("  {}", text::truncate(first_line(detail), left - 2)),
                false => String::new(),
            };
            let pad = inside.saturating_sub(text::width(&row) + text::width(&said));
            let detail_style = match chosen {
                true => style,
                false => Style::new().fg(theme.dim),
            };
            Line::from(vec![
                Span::styled(format!(" {row}"), style),
                Span::styled(format!("{said}{} ", " ".repeat(pad)), detail_style),
            ])
        })
        .collect();
    let block = Block::bordered()
        .border_type(theme.border)
        .border_style(Style::new().fg(theme.frame).bg(theme.pane_bg))
        .style(Style::new().bg(theme.pane_bg))
        .title_top(Line::from(title).style(Style::new().fg(theme.title).bold()));
    uncover_left_edge(frame.buffer_mut(), area);
    frame.render_widget(Clear, area);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(lines), inner);
}

/// The first line of `text`, which is all of a description a list row has
/// room for.
fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

/// Gives the placeholder the room the bar leaves once its held hints — the
/// key that sets a mode, where none is reported, and the key that opens a
/// line where Enter would be mistaken for it — have what they need.
fn fit_placeholder(app: &mut App, panes: bool, width: u16, theme: &Theme) {
    let held: Vec<Segment> = bar_key_hints(app, panes, theme)
        .into_iter()
        .filter(|hint| hint.held)
        .map(|hint| hint.segment)
        .collect();
    // The cursor, and the column between the editor and the hints.
    let columns = usize::from(width)
        .saturating_sub(lead_width(app))
        .saturating_sub(hints_width(held.iter()) + 2);
    app.fit_placeholder(columns);
}

/// Looks for what a search is looking for in the transcript as it will be
/// drawn `width` wide, before anything is drawn: the bar says how many places
/// it was found, and the bar is drawn before the transcript.
fn find_in_transcript(app: &mut App, width: u16, theme: &Theme) {
    let Some(query) = app.find_query() else {
        return;
    };
    let detail = transcript_detail(app);
    let headings = app.grouped_by_agent().then(|| app.agent_headings());
    let only = app.only_agent_tag();
    let (entries, commands, drawn) = app.entries_to_draw();
    drawn.update(
        entries,
        commands,
        usize::from(width),
        detail,
        Arrangement {
            headings: headings.as_deref(),
            only: only.as_deref(),
        },
        theme,
    );
    let changed = match crate::find::Query::new(&query) {
        Some(query) => drawn.find(&query),
        None => drawn.forget_search(),
    };
    app.found(changed);
}

/// The border cells a pane's title leaves on its top edge: a corner and a
/// cell of the edge either side, so the pane still reads as framed, and the
/// space either side of the title itself.
const TITLE_MARGIN: u16 = 6;

/// The session pane's title on a pane `width` wide: what the session is about
/// where it says ([`App::caption`]), and the repository it runs in where it
/// does not yet.
///
/// Cut between words where it is longer than the edge has room for, so that
/// the corners and a cell of the edge either side survive at every width.
fn session_caption(caption: Option<String>, repo: &str, width: u16) -> String {
    let title = match caption {
        Some(caption) => caption,
        None if repo.is_empty() => "Session".to_owned(),
        None => format!("Session ─ {repo}"),
    };
    text::truncate_words(&title, usize::from(width.saturating_sub(TITLE_MARGIN)))
}

/// The badge in front of the composer before anything has said which mode
/// the session gates tool calls in: it claims none, as a figure nobody
/// reported is a dash.
const UNREPORTED_MODE_BADGE: &str = " — ";

/// The badge the bar wears while it is searching the transcript.
const FIND_BADGE: &str = " find ";

/// The badge the bar wears while it holds a command for the operator's shell.
const SHELL_BADGE: &str = " shell ";

/// What the bar puts between its hints.
const HINT_SEPARATOR: &str = " · ";

/// The badge and the marker in front of what the bar is editing: a search
/// through the transcript, a command for the operator's shell, or the prompt.
///
/// The prompt's badge is the mode the session is in. It sits where the eye
/// goes to type, next to the key that changes it, and nothing else on the bar
/// takes its place: the mode decides what a prompt may do, so it is not a
/// hint to give way to a reply or a long prompt. A command and a search are
/// not gated by it, so their badges say what they are instead.
fn bar_lead(app: &App) -> (String, &'static str) {
    match (app.finding(), app.shell_mode()) {
        (Some(_), _) => (FIND_BADGE.to_owned(), " / "),
        (None, true) => (SHELL_BADGE.to_owned(), " $ "),
        (None, false) => {
            let badge = app.session().mode().map_or_else(
                || UNREPORTED_MODE_BADGE.to_owned(),
                |mode| format!(" {mode} "),
            );
            (badge, " > ")
        }
    }
}

/// Whether the bar is editing a command for the operator's shell: the
/// composer holds one, and no search is open over it.
fn holds_a_command(app: &App) -> bool {
    app.finding().is_none() && app.shell_mode()
}

/// The colour the bar's badge and marker are drawn in: the theme's accent,
/// and while the composer holds a command for the operator's shell, the
/// colour of what will run — so a command reads apart from a prompt before
/// a word of it is read, as the agent's own CLI recolours its box.
fn bar_accent(app: &App, theme: &Theme) -> Color {
    match holds_a_command(app) {
        true => theme.command,
        false => theme.hot,
    }
}

/// The colour of the rule above the composer: the panes' frame, and the
/// bar's own colour while it holds a command, so the composer reads as one
/// box of that colour.
fn divider_colour(app: &App, theme: &Theme) -> Color {
    match holds_a_command(app) {
        true => theme.command,
        false => theme.frame,
    }
}

/// The columns of the badge and the marker.
fn lead_width(app: &App) -> usize {
    let (badge, marker) = bar_lead(app);
    text::width(&badge) + text::width(marker)
}

/// What the bar is editing: the search while one is open, which the composer
/// behind it waits under, and the composer otherwise.
fn editing(app: &App) -> &ratatui_textarea::TextArea<'static> {
    app.finding().unwrap_or_else(|| app.composer())
}

/// The composer, with its badge in front and, at its right-hand end, what the
/// shell has to say: its own reply to the last key when it has one, otherwise
/// the keys that change what the bar does.
fn draw_ask_bar(
    frame: &mut Frame,
    area: Rect,
    said: Vec<Line<'static>>,
    app: &mut App,
    theme: &Theme,
) {
    let (badge_text, marker_text) = bar_lead(app);
    let [badge, marker, rest] = Layout::horizontal([
        Constraint::Length(u16::try_from(text::width(&badge_text)).unwrap_or(u16::MAX)),
        Constraint::Length(u16::try_from(text::width(marker_text)).unwrap_or(u16::MAX)),
        Constraint::Min(1),
    ])
    .areas(area);
    let pane = Style::new().bg(theme.pane_bg);
    let accent = bar_accent(app, theme);
    frame.render_widget(
        Paragraph::new(
            Line::from(badge_text).style(Style::new().fg(theme.pane_bg).bg(accent).bold()),
        )
        .style(pane),
        Rect { height: 1, ..badge },
    );
    frame.render_widget(
        Paragraph::new(Line::from(marker_text).style(Style::new().fg(accent).bold())).style(pane),
        marker,
    );

    let said_width = u16::try_from(said_width(app, &said, area.width)).unwrap_or(0);
    let [editor, _, right] = Layout::horizontal([
        Constraint::Min(1),
        Constraint::Length(u16::from(said_width > 0)),
        Constraint::Length(said_width),
    ])
    .areas(rest);
    let text = text_room(editor, editing(app).is_empty());
    editing(app).render(text, frame.buffer_mut());
    redraw_the_row_from_the_cursor(frame.buffer_mut(), text, app.editing_mut());
    if app.finding().is_none() {
        colour_commands(frame.buffer_mut(), text, app, theme);
        draw_cursor_past_a_full_row(frame.buffer_mut(), text, app);
    }
    frame.render_widget(Paragraph::new(said).style(pane), right);
}

/// The part of the bar's editor `editor` the text is drawn and wrapped in:
/// all of it but its last column, which is the cursor's.
///
/// The editor draws the cursor at the end of a line in the cell after the
/// line's last, and cuts what does not fit in its room, so a line as wide as
/// the room hid the cursor. The column kept is where
/// [`draw_cursor_past_a_full_row`] draws it. An empty editor keeps nothing:
/// its placeholder is fitted to the whole room, and the cursor is drawn in
/// front of it.
fn text_room(editor: Rect, empty: bool) -> Rect {
    match empty || editor.width <= 1 {
        true => editor,
        false => Rect {
            width: editor.width - 1,
            ..editor
        },
    }
}

/// The columns [`text_room`] leaves the text of an editor `columns` wide
/// that is not empty.
fn text_columns(columns: usize) -> usize {
    match columns {
        0 | 1 => columns,
        columns => columns - 1,
    }
}

/// Draws the composer's cursor in the column [`text_room`] keeps, where the
/// editor put it past the end of a row its line fills: the editor draws it
/// only inside the room it was given.
///
/// Where the row ends is measured as ratatui drew it, a glyph at a time,
/// since a family joined by zero-width joiners is drawn narrower than the
/// editor sums it and the editor then drew the cursor itself.
fn draw_cursor_past_a_full_row(buffer: &mut ratatui::buffer::Buffer, text: Rect, app: &mut App) {
    use unicode_segmentation::UnicodeSegmentation as _;

    let composer = app.composer();
    let ratatui_textarea::DataCursor(row, col) = composer.cursor();
    let Some(line) = composer.lines().get(row) else {
        return;
    };
    if col != line.chars().count() {
        return;
    }
    let Some(last) = line.graphemes(true).next_back() else {
        return;
    };
    let first_of_last = line.chars().count() - last.chars().count();
    let last_glyph = first_of_last..first_of_last + 1;
    let drawn_to = text::editor_spots(
        line,
        usize::from(text.width),
        composer.tab_length(),
        std::slice::from_ref(&last_glyph),
    )
    .first()
    .map_or(0, |(_, column, cells)| column + cells);
    if drawn_to < usize::from(text.width) {
        return;
    }
    let style = composer.cursor_style();
    let Some(down) = app.composer_cursor_row() else {
        return;
    };
    let Ok(down) = u16::try_from(down) else {
        return;
    };
    if down >= text.height {
        return;
    }
    if let Some(cell) = buffer.cell_mut((text.right(), text.y + down)) {
        cell.set_symbol(" ").set_style(style);
    }
}

/// Draws again the row of the bar's editor — the composer, or the search —
/// from the cursor to its end, where the cursor is on a character made of
/// several code points: a flag, a family joined by zero-width joiners, a
/// letter and its accent.
///
/// The editor draws the cursor as a span of the one code point it is on, so
/// such a character was drawn as its pieces, and what followed on the row was
/// read again from the piece after: every flag after it paired the wrong
/// letters, and 🇺🇦 read as 🇦🇺. The row is drawn here a whole character at a
/// time, where [`text::editor_spots`] says the editor's wrapping puts each,
/// in the style the editor gives it.
fn redraw_the_row_from_the_cursor(
    buffer: &mut ratatui::buffer::Buffer,
    text: Rect,
    editor: &mut ratatui_textarea::TextArea<'static>,
) {
    use unicode_segmentation::UnicodeSegmentation as _;

    let Some(down) = crate::app::cursor_row_in_view(editor)
        .and_then(|down| u16::try_from(down).ok())
        .filter(|down| *down < text.height)
    else {
        return;
    };
    let selected = editor.selection_style();
    let editor = &*editor;
    let ratatui_textarea::DataCursor(row, col) = editor.cursor();
    let Some(line) = editor.lines().get(row) else {
        return;
    };
    let Some((split, _)) = line.char_indices().nth(col) else {
        return;
    };
    let from_cursor = &line[split..];
    if from_cursor
        .graphemes(true)
        .next()
        .is_none_or(|glyph| glyph.chars().nth(1).is_none())
    {
        return;
    }
    let rest = col..col + from_cursor.chars().count();
    let spots = text::editor_spots(
        line,
        usize::from(text.width),
        editor.tab_length(),
        std::slice::from_ref(&rest),
    );
    let Some(&(cursor_row, from, _)) = spots.first() else {
        return;
    };
    let plain = editor.style().patch(editor.cursor_line_style());
    let y = text.y + down;
    blank_from(buffer, text, y, from, plain);
    let selection = editor.selection_range();
    let mut spot = spots.iter();
    let mut at = col;
    for glyph in from_cursor.graphemes(true) {
        let Some(&(on_row, column, cells)) = spot.next() else {
            break;
        };
        if on_row != cursor_row {
            break;
        }
        let style = match (at == col, selection) {
            (true, _) => editor.style().patch(editor.cursor_style()),
            (false, Some((start, end))) if start <= (row, at) && (row, at) < end => {
                editor.style().patch(selected)
            }
            (false, _) => plain,
        };
        let symbol = match glyph {
            "\t" => " ".repeat(cells),
            glyph => glyph.to_owned(),
        };
        if let Ok(x) = u16::try_from(column) {
            buffer.set_stringn(
                text.x + x,
                y,
                symbol,
                usize::from(text.width).saturating_sub(column),
                style,
            );
        }
        let chars = glyph.chars().count();
        for _ in 1..chars {
            spot.next();
        }
        at = at.saturating_add(chars);
    }
}

/// Blanks row `y` of `text` from column `from` to its end, in `style`.
fn blank_from(buffer: &mut ratatui::buffer::Buffer, text: Rect, y: u16, from: usize, style: Style) {
    for x in from..usize::from(text.width) {
        if let Some(cell) = u16::try_from(x)
            .ok()
            .and_then(|x| buffer.cell_mut((text.x + x, y)))
        {
            cell.reset();
            cell.set_symbol(" ").set_style(style);
        }
    }
}

/// `ranges` of bytes of `line`, in order and apart, as ranges of its
/// characters, counted in one walk of the line.
fn in_characters(line: &str, ranges: &[std::ops::Range<usize>]) -> Vec<std::ops::Range<usize>> {
    let mut counted = (0usize, 0usize);
    let mut at = |byte: usize| {
        let (from, chars) = counted;
        let chars = chars + line.get(from..byte).map_or(0, |part| part.chars().count());
        counted = (byte, chars);
        chars
    };
    ranges
        .iter()
        .map(|range| {
            let start = at(range.start);
            start..at(range.end)
        })
        .collect()
}

/// Draws each command the composer names where the backend reads it in the
/// theme's command colour, over what the editor drew.
///
/// The editor draws its text in one style, so the colour goes on after it,
/// cell by cell, where [`text::editor_spots`] says the name was drawn. Only
/// while the composer shows its first row: the editor keeps where it has
/// scrolled to to itself, so in a prompt taller than the box the cells of a
/// name cannot be known, and nothing is coloured rather than the wrong cells.
/// A cell the editor drew in anything but the plain text colour — the
/// cursor, a selection — keeps what it was drawn in.
fn colour_commands(buffer: &mut ratatui::buffer::Buffer, editor: Rect, app: &App, theme: &Theme) {
    let commands = app.session().commands();
    if commands.is_empty() || !app.composer_from_its_top() {
        return;
    }
    let composer = app.composer();
    let columns = usize::from(editor.width);
    let tab = composer.tab_length();
    let mut top = 0usize;
    for (row, line) in composer.lines().iter().enumerate() {
        if top >= usize::from(editor.height) {
            break;
        }
        let named = crate::slash::named(line, row == 0, commands);
        if !named.is_empty() {
            let chars = in_characters(line, &named);
            for (down, column, cells) in text::editor_spots(line, columns, tab, &chars) {
                for across in column..column + cells {
                    let (Ok(x), Ok(y)) = (u16::try_from(across), u16::try_from(top + down)) else {
                        continue;
                    };
                    if x >= editor.width || y >= editor.height {
                        continue;
                    }
                    if let Some(cell) = buffer.cell_mut((editor.x + x, editor.y + y))
                        && cell.fg == theme.fg
                    {
                        cell.set_fg(theme.command);
                    }
                }
            }
        }
        top += text::editor_rows(line, columns, tab);
    }
}

/// The columns the bar's right-hand end takes on a pane `width` wide when it
/// says `said`.
///
/// A reply takes every column the composer leaves it, so no part of the
/// placeholder is left showing beside it; the key hints take only their own.
fn said_width(app: &App, said: &[Line<'static>], width: u16) -> usize {
    match app.hint() {
        Some(_) if !said.is_empty() => bar_room(app, width),
        _ => said.iter().map(Line::width).max().unwrap_or(0),
    }
}

/// The rows the bar's editor draws what is in it in, on a pane `width` wide
/// whose right-hand end says `said`: the editor's own wrapping, at the columns
/// the badge, the marker and the right-hand end leave it.
fn editor_rows(app: &App, said: &[Line<'static>], width: u16) -> usize {
    let said = said_width(app, said, width);
    let columns = text_columns(
        usize::from(width)
            .saturating_sub(lead_width(app))
            .saturating_sub(match said {
                0 => 0,
                said => said + 1,
            })
            .max(1),
    );
    let editor = editing(app);
    editor
        .lines()
        .iter()
        .map(|line| text::editor_rows(line, columns, editor.tab_length()))
        .sum::<usize>()
        .max(1)
}

/// The columns the bar's right-hand end may take on a pane `width` wide.
///
/// What was typed keeps the room it needs, and the right-hand end gets what is
/// left: a hint drawn over a prompt would hide the prompt.
fn bar_room(app: &App, width: u16) -> usize {
    usize::from(width)
        .saturating_sub(lead_width(app))
        .saturating_sub(editor_needs(app) + 1)
}

/// The columns the composer needs to show what is in it, cursor included.
///
/// An empty composer needs its placeholder, unless the shell has something to
/// say: the placeholder teaches what the bar is for, and a reply to the key
/// just pressed is the more pressing of the two.
fn editor_needs(app: &App) -> usize {
    let editor = editing(app);
    let typed = editor.lines().join("\n");
    let widest = match (typed.is_empty(), app.hint()) {
        (true, Some(_)) => 0,
        (true, None) => text::width(editor.placeholder_text()),
        (false, _) => typed.lines().map(text::width).max().unwrap_or(0),
    };
    widest + 1
}

/// What the bar's right-hand end says in `room` columns, a line per row.
///
/// The shell's own reply is wrapped, since it is a sentence the operator asked
/// for. The key hints are one row and give way whole, the last first, because
/// half a key reads as a different key.
fn bar_says(app: &App, panes: bool, theme: &Theme, room: usize) -> Vec<Line<'static>> {
    if room == 0 {
        return Vec::new();
    }
    if let Some(said) = app.hint() {
        return text::wrap(said, room)
            .into_iter()
            .map(|line| Line::from(line).style(Style::new().fg(theme.hot)))
            .collect();
    }
    let hints = match app.find_marks() {
        Some((found, current)) => loose(find_hints(app, found.len(), current, theme)),
        None if app.shell_mode() => loose(
            ["Enter runs", "Esc back"]
                .into_iter()
                .map(|key| Segment {
                    text: key.to_owned(),
                    style: Style::new().fg(theme.dim),
                })
                .collect(),
        ),
        None => bar_key_hints(app, panes, theme),
    };
    let hints = fitted_hints(hints, room);
    let mut spans = Vec::with_capacity(hints.len() * 2);
    for (i, hint) in hints.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(HINT_SEPARATOR, Style::new().fg(theme.dim)));
        }
        spans.push(Span::styled(hint.text, hint.style));
    }
    vec![Line::from(spans)]
}

/// What the bar says while it searches: where in the matches the view is,
/// then the keys that step between them and leave.
fn find_hints(app: &App, count: usize, current: Option<usize>, theme: &Theme) -> Vec<Segment> {
    let key = |text: &str| Segment {
        text: text.to_owned(),
        style: Style::new().fg(theme.dim),
    };
    let typed = app.finding().is_some_and(|query| !query.is_empty());
    let mut hints = Vec::new();
    match current {
        Some(at) => hints.push(Segment {
            text: format!("{} of {count}", at + 1),
            style: Style::new().fg(theme.hot).bold(),
        }),
        None if typed => hints.push(Segment {
            text: "no match".to_owned(),
            style: Style::new().fg(theme.hot).bold(),
        }),
        None => {}
    }
    if count > 1 {
        hints.push(key("↑↓ step"));
    }
    hints.push(key("Esc back"));
    hints
}

/// A hint on the bar, and whether it is held: kept while the placeholder and
/// the hints that are not give way.
struct Hint {
    segment: Segment,
    held: bool,
}

/// Hints none of which is held, so the bar gives them up last first.
fn loose(segments: Vec<Segment>) -> Vec<Hint> {
    segments
        .into_iter()
        .map(|segment| Hint {
            segment,
            held: false,
        })
        .collect()
}

/// The key hints the bar shows with nothing else to say.
///
/// A question holding the keyboard takes Tab for writing its answer, and a
/// word being completed takes it too ([`App::tab_moves_panes`]), so while
/// either does, Tab is not offered as the way between the panes.
fn bar_key_hints(app: &App, panes: bool, theme: &Theme) -> Vec<Hint> {
    let question_holds = app.asking().is_some() && app.ask_focus() != AskFocus::Deferred;
    // The grouping key is offered only where there are agents to group.
    let grouping = (!app.agents().is_empty()).then(|| app.grouped_by_agent());
    let tab = if question_holds {
        TabDoes::Nothing
    } else if app.tab_takes_suggestion().is_some() {
        TabDoes::TakeSuggestion
    } else if panes && app.tab_moves_panes() {
        TabDoes::MovePanes
    } else {
        TabDoes::Nothing
    };
    key_hints(
        app.session().mode().is_some(),
        (
            app.focus(),
            grouping,
            app.tools_by_name(),
            app.notable_only(),
        ),
        tab,
        (app.newline_key(), app.sends_enter_for_shift_enter()),
        theme,
    )
}

/// What Tab does from the composer, which the bar names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabDoes {
    /// Nothing the bar need name: a list under the prompt takes it, or a
    /// question has the keyboard, or there is no pane to move to.
    Nothing,
    /// Moves the keyboard to the next pane beside the session.
    MovePanes,
    /// Puts the backend's guess at the next prompt into the empty composer.
    TakeSuggestion,
}

/// The keys the bar answers to, in the order the bar shows them.
///
/// With a right-hand pane focused, the keys that differ are that pane's: the
/// arrows and Enter are not the composer's while it has them. `tab` is what
/// Tab does from the composer, `reported`
/// whether a mode has been reported for the badge to name, and `newline` the
/// key that opens a line on this terminal and whether Enter is sent for
/// Shift+Enter on it.
///
/// Before a mode is reported, the key that sets one is held: the badge names
/// none, and this is where the bar says there are modes at all. So is the
/// newline key where Shift+Enter arrives as Enter: an operator not told
/// otherwise reaches for Shift+Enter and sends a prompt half-written. The
/// other keys are reminders, and give way first.
fn key_hints(
    reported: bool,
    (focus, grouping, by_name, notable_only): (Focus, Option<bool>, bool, bool),
    tab: TabDoes,
    newline: (&str, bool),
    theme: &Theme,
) -> Vec<Hint> {
    let key = |text: &str, held: bool| Hint {
        segment: Segment {
            text: text.to_owned(),
            style: Style::new().fg(theme.dim),
        },
        held,
    };
    let mut hints = match reported {
        true => vec![key("Shift+Tab cycles", false)],
        false => vec![key("Shift+Tab mode", true)],
    };
    match focus {
        Focus::Session => {
            let (newline, mistaken) = newline;
            hints.push(key(&format!("{newline} newline"), mistaken));
            match tab {
                TabDoes::MovePanes => hints.push(key("Tab panes", false)),
                TabDoes::TakeSuggestion => hints.push(key("Tab takes suggestion", false)),
                TabDoes::Nothing => {}
            }
        }
        Focus::Pane(pane) => {
            hints.push(key("↑↓ Enter folds", false));
            match grouping {
                Some(false) => hints.push(key("a groups by agent", false)),
                Some(true) => hints.push(key("a ungroups", false)),
                None => {}
            }
            match (pane, by_name) {
                (Pane::Activity, false) => hints.push(key("t tool names", false)),
                (Pane::Activity, true) => hints.push(key("t kinds of work", false)),
                (Pane::Changes, _) => {}
            }
            match notable_only {
                false => hints.push(key("n notable only", false)),
                true => hints.push(key("n shows all", false)),
            }
            hints.push(key("Esc back", false));
        }
    }
    hints
}

/// The columns `hints` take on the bar, separators included.
fn hints_width<'a>(hints: impl ExactSizeIterator<Item = &'a Segment>) -> usize {
    let count = hints.len();
    let text: usize = hints.map(|hint| text::width(&hint.text)).sum();
    text + count.saturating_sub(1) * text::width(HINT_SEPARATOR)
}

/// The hints that fit in `room` columns, whole ones only: the last hint that
/// is not held gives way first, and the held ones, last first, only once
/// every other has.
fn fitted_hints(mut hints: Vec<Hint>, room: usize) -> Vec<Segment> {
    while !hints.is_empty() && hints_width(hints.iter().map(|hint| &hint.segment)) > room {
        let gives_way = hints
            .iter()
            .rposition(|hint| !hint.held)
            .unwrap_or(hints.len() - 1);
        hints.remove(gives_way);
    }
    hints.into_iter().map(|hint| hint.segment).collect()
}

/// The transcript, in `area`, with its scrollbar drawn over the pane border at
/// column `border.0` and, while it is scrolled back, the way back down.
fn draw_transcript(
    frame: &mut Frame,
    area: Rect,
    border: (u16, Border),
    app: &mut App,
    theme: &Theme,
) {
    // What is at work keeps the foot of the transcript, whatever is scrolled
    // into view above it: whether the session is at work, and on what, is the
    // question the operator looks down to answer, and rows that scrolled away
    // would not answer it.
    // A question waiting on the operator is what the pane is for while it
    // waits, and what else is at work is not: the working line alone says
    // the turn waits on them, and without a turn nothing is drawn.
    let live = match app.asking() {
        Some(_) => app.activity().map(|activity| Live {
            head: working_line(&activity, usize::from(area.width), theme),
            items: Vec::new(),
        }),
        None => live_rows(app, usize::from(area.width), theme),
    };
    let area = match live {
        Some(live) if area.height > 1 => {
            let rows = live_height(live.rows(), area.height);
            let [area, at_work] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(rows)]).areas(area);
            frame.render_widget(
                Paragraph::new(fit_live(live, usize::from(rows), theme))
                    .style(Style::new().bg(theme.pane_bg)),
                at_work,
            );
            area
        }
        _ => area,
    };
    let width = usize::from(area.width);
    let height = usize::from(area.height);

    // The question is the transcript's last entry for as long as it waits,
    // drawn fresh every frame: it changes with every key the operator presses
    // at it, and it is never more than a screenful.
    let question = app
        .asking()
        .map(|ask| question_lines(app, ask, (width, height), theme))
        .unwrap_or_default();
    let framed = question.framed;
    let answers = question.answers.clone();
    let question = question.lines;

    if app.showing_scene() {
        app.drew_transcript(area, 0);
        app.measured(0, height);
        // Not under the question whether to trust the repository's config:
        // the greeting would show round its edges, and the session has not
        // been let start yet.
        let welcome = match app.trusting() {
            None => welcome_card(area, theme),
            Some(_) => None,
        };
        let card = welcome.as_ref().map(|(_, card)| *card);
        let below = card.map_or(0, |card| card.height);
        let notice = (!app.is_attached() && below < area.height).then(|| {
            let notice = unattached(theme);
            let width = u16::try_from(notice.width())
                .unwrap_or(u16::MAX)
                .min(area.width);
            (notice, Rect::new(area.x, area.y + below, width, 1))
        });
        // The scene is told of the notice as well as the greeting, so a
        // cube hangs clear of both rather than under the notice's row.
        let over = match (card, notice.as_ref().map(|(_, row)| *row)) {
            (Some(card), Some(row)) => card.union(row),
            (Some(one), None) | (None, Some(one)) => one,
            (None, None) => Rect::default(),
        };
        crate::scene::draw(
            frame.buffer_mut(),
            area,
            app.scene_clock(),
            app.scene_seed(),
            theme,
            over,
            app.cell_aspect(),
        );
        if let Some((lines, card)) = welcome {
            draw_card(frame, card, lines, theme);
        }
        if let Some((notice, row)) = notice {
            // Cleared first: a style laid over a cell keeps the modifiers it
            // had, and a scene's faint glyphs are dim.
            frame.render_widget(Clear, row);
            frame.render_widget(Paragraph::new(notice), row);
        }
        return;
    }

    let detail = transcript_detail(app);
    let headings = app.grouped_by_agent().then(|| app.agent_headings());
    let only = app.only_agent_tag();
    let (entries, commands, drawn) = app.entries_to_draw();
    let arranged = Arrangement {
        headings: headings.as_deref(),
        only: only.as_deref(),
    };
    drawn.update(entries, commands, width, detail, arranged, theme);
    let above = drawn.line_count();
    app.keep_view();
    let total = above + question.len();

    app.measured(total, height);
    app.reveal_found();
    let start = app.scroll().min(total);
    let (_, _, drawn) = app.entries_to_draw();
    let mut visible = drawn.lines(start, height);
    if let Some((found, current)) = app.find_marks() {
        mark_found(&mut visible, start, found, current, theme);
    }
    if let Some(selection) = app.selection() {
        mark_selected(&mut visible, start, selection, theme);
    }
    app.drew_transcript(area, above);
    let room = height.saturating_sub(visible.len());
    let shown = question_on_screen(
        (start, height),
        (above, question.len()),
        visible.len(),
        app.follows_tail(),
    );
    app.drew_question_answers(shown.start <= answers.start && answers.end <= shown.end);
    visible.extend(
        question
            .into_iter()
            .skip(start.saturating_sub(above))
            .take(room),
    );
    frame.render_widget(
        Paragraph::new(visible).style(Style::new().bg(theme.pane_bg)),
        area,
    );
    if let Some(framed) = framed {
        shadow_question(frame, area, framed, (above, start), theme);
    }
    draw_scrollbar(frame, area, border, (start, total, height), theme);
    if !app.follows_tail() {
        let at = draw_jump(frame, area, app.asking().is_some(), theme);
        app.drew_jump(at);
    }
}

/// The question's shadow, on the transcript `area` its frame of `columns` by
/// `rows` is drawn in: the question starts after the transcript's first
/// `above` lines, and the view after its first `start`.
fn shadow_question(
    frame: &mut Frame,
    area: Rect,
    (columns, rows): (u16, usize),
    (above, start): (usize, usize),
    theme: &Theme,
) {
    let clamp = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    let (top, rows) = match above.checked_sub(start) {
        Some(offset) => (area.y.saturating_add(clamp(offset)), rows),
        // Scrolled into the question, its top is above the pane. The shadow
        // starts a row under the frame's top, so the frame is taken to start
        // on the row above the pane, with the rows scrolled past taken off.
        None => (
            area.y.saturating_sub(1),
            (rows + 1).saturating_sub(start - above),
        ),
    };
    let x = area.x.saturating_add(clamp(GUTTER));
    cast_shadow(frame, Rect::new(x, top, columns, clamp(rows)), area, theme);
}

/// The way back down to the newest line, as a button at the bottom right of
/// the transcript, drawn only while the view is not there.
///
/// A question that arrives while the operator reads back does not move the
/// view, so the button says it is waiting: this is where the way to it is.
/// The words give way to the arrow on a pane too narrow for them. Returns
/// where it was drawn, so a click on it can be recognised.
fn draw_jump(frame: &mut Frame, area: Rect, waiting: bool, theme: &Theme) -> Option<Rect> {
    let said = [
        (waiting, " A question is waiting · Jump to bottom ↓ "),
        (true, " Jump to bottom ↓ "),
        (true, " ↓ "),
    ]
    .into_iter()
    .filter(|(offered, _)| *offered)
    .map(|(_, said)| said)
    .find(|said| text::width(said) <= usize::from(area.width))?;
    let width = u16::try_from(text::width(said)).ok()?;
    if area.height == 0 {
        return None;
    }
    let at = Rect::new(
        area.right().saturating_sub(width),
        area.bottom().saturating_sub(1),
        width,
        1,
    );
    frame.render_widget(
        Paragraph::new(Line::from(said).style(Style::new().fg(theme.pane_bg).bg(theme.hot).bold())),
        at,
    );
    Some(at)
}

/// Marks what the operator selected on the transcript lines drawn from line
/// `start`, in reverse, as a terminal marks a selection of its own. A
/// picture's rows are left as they are: none of it is copied, and the colour
/// a part of one is drawn in may be what says which picture it is.
fn mark_selected(
    lines: &mut [Line<'static>],
    start: usize,
    selection: crate::select::Selection,
    theme: &Theme,
) {
    let style = Style::new().fg(theme.pane_bg).bg(theme.fg);
    for (row, line) in lines.iter_mut().enumerate() {
        let Some((from, to)) = selection.columns_on(start + row) else {
            continue;
        };
        if crate::picture::is_row(line) {
            continue;
        }
        let (first, count) = crate::select::chars_in(&crate::select::plain(line), from, to);
        if count > 0 {
            *line = crate::find::highlight(std::mem::take(line), &[(first, count, style)]);
        }
    }
}

/// Marks every match of a search on the transcript lines drawn from line
/// `start`: the one the view was stepped to as a solid chip, the rest
/// underlined, so the current one can be told from them without its colour.
fn mark_found(
    lines: &mut [Line<'static>],
    start: usize,
    found: &[crate::find::Found],
    current: Option<usize>,
    theme: &Theme,
) {
    let here = Style::new().fg(theme.pane_bg).bg(theme.hot).bold();
    let other = Style::new().fg(theme.hot).underlined();
    for (row, line) in lines.iter_mut().enumerate() {
        let at = start + row;
        // Matches do not overlap, so those that reach this line are the last
        // ones to start on or above it, back to the first that ends above it.
        let upto = found.partition_point(|found| found.line <= at);
        let marks: Vec<(usize, usize, Style)> = found[..upto]
            .iter()
            .enumerate()
            .rev()
            .take_while(|(_, found)| found.last_line() >= at)
            .flat_map(|(index, found)| {
                let style = if Some(index) == current { here } else { other };
                found
                    .parts()
                    .filter(move |(line, _, _)| *line == at)
                    .map(move |(_, start, len)| (start, len, style))
            })
            .collect();
        if !marks.is_empty() {
            *line = crate::find::highlight(std::mem::take(line), &marks);
        }
    }
}

/// Every transcript entry's lines as they were last drawn, with what they were
/// drawn from, so that a redraw renders again only the entries that changed.
///
/// A finished reply never changes, and parsing and wrapping every one of them
/// on every frame is what a long session's redraw would otherwise spend its
/// time on. An entry is drawn again when its text, the pane's width or the
/// theme changes, runs of calls are folded or opened, or — for an entry with
/// a diff longer than it draws unopened, a change to the agent's own notes or
/// a shell command — the diffs are opened or cut, which is everything its
/// lines depend on.
#[derive(Debug, Default)]
pub struct DrawnEntries {
    drawn: Vec<Drawn>,
    /// The query each entry's [`Drawn::found`] holds the matches of.
    searched: Option<crate::find::Query>,
    /// Every place `searched` is in the transcript as drawn, top to bottom,
    /// as [`DrawnEntries::find`] last put them together.
    found: Vec<crate::find::Found>,
    /// Whether an entry has been drawn again, or the order changed, since
    /// `found` was put together.
    moved: bool,
    /// How many cells wide the lines were last laid out, `None` before the
    /// first time.
    width: Option<usize>,
    /// The switches the lines were last laid out under, the columns worked
    /// out among them: what says which call a row of a run belongs to.
    detail: Detail,
    /// What the lines were last laid out from, which a frame that finds the
    /// same leaves them as they are; `None` before the first time.
    laid: Option<Laid>,
    /// Whether a test run still going was among what was laid out last,
    /// whose line says how long it has run: such lines follow the clock,
    /// so a frame at another moment lays them out again.
    timed: bool,
}

/// Everything the transcript's lines are laid out from, as one value two
/// frames compare: the entries by their revision, the rest as they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Laid {
    revision: u64,
    width: usize,
    /// The switches the frame asked for, its moment among them.
    detail: Detail,
    /// The sub-agents' headings and the one agent narrowed to, as one number.
    arranged: u64,
    /// The theme's colours and lines, as one number: see [`colours_key`].
    colours: u64,
    /// The commands a prompt is drawn naming, as one number.
    named: u64,
}

impl Laid {
    /// Whether lines laid out from `self` stand for a frame laid out from
    /// `now`: the same in all, but the moment, which matters only where a
    /// test run still going was drawn.
    fn holds_for(self, now: Laid, timed: bool) -> bool {
        let moment = |laid: Laid| Laid {
            detail: Detail {
                now: None,
                ..laid.detail
            },
            ..laid
        };
        match timed {
            true => self == now,
            false => moment(self) == moment(now),
        }
    }
}

/// How a copy reads a drawn line.
#[derive(Debug, Clone, Copy)]
enum Copied {
    /// As the terminal shows it.
    AsShown,
    /// With the reply's glyph in its gutter read as a blank.
    Marked,
    /// As a line of a prompt's bubble: its top and bottom as nothing.
    InBubble,
}

/// One thing the transcript draws, in the order it is drawn: an entry, or
/// the heading a sub-agent's rows are grouped under.
#[derive(Debug)]
struct Drawn {
    /// What the lines were drawn from, as one number.
    key: u64,
    /// The entry drawn, or for a heading the first entry under it.
    entry: usize,
    heading: bool,
    /// What the lines stand for, which for a run of entries counted or
    /// summed up is every entry of the run and not only `entry`, its first.
    slot: Slot,
    /// Whether this is the row that counts a run of routine entries left
    /// out, or the line that sums up a run of calls, rather than an entry
    /// drawn.
    hidden: bool,
    /// Whether the first line carries the reply's glyph in its gutter,
    /// which is a mark rather than part of what the agent said: a copy
    /// reads it as the blank gutter it stands in.
    marked: bool,
    /// Whether the lines are a prompt's bubble, whose top and bottom are
    /// drawing rather than text: a copy reads them as blank lines.
    bubble: bool,
    lines: Vec<Line<'static>>,
    /// Where [`DrawnEntries::searched`] is in `lines`, counted from their
    /// first, once they have been searched. Kept with the lines, so a search
    /// held open reads again only the entries drawn again: every frame
    /// counts the matches, and reading every line of a long session for them
    /// is what the frame would otherwise spend its time on.
    found: Option<Vec<crate::find::Found>>,
    /// The lines read as a search compares them, once a search has read
    /// them, so a key typed into the search reads again only the entries
    /// drawn again since.
    read: Option<crate::find::Text>,
}

/// What the transcript draws at one place, before it is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    Entry(usize),
    /// The heading over a sub-agent's rows in a turn: the first of them, and
    /// how many calls they hold.
    Heading {
        first: usize,
        calls: usize,
    },
    /// A run of routine entries left out, where the transcript shows only
    /// what is notable: the first of them, the last, and how many.
    Hidden {
        first: usize,
        last: usize,
        count: usize,
    },
    /// A run of one agent's calls drawn as the one line that says what they
    /// did: the first and the last entry of the run. Every entry between
    /// them of the first one's agent [`crate::summary::summed`] or
    /// [`crate::summary::partly_summed`] is true of is in the run — the
    /// last, where partly, drawn after the line with the calls that ask to
    /// be read — and the others between them are other agents' entries,
    /// which the line leaves out.
    Summary {
        first: usize,
        last: usize,
    },
}

impl Slot {
    /// Whether the entry at `at` is one of the run of entries drawn as this
    /// slot's lines, as [`DrawnEntries::line_of`] needs to find a line gone
    /// into that run. Where the rows are `grouped`, a run of routine entries
    /// is one agent's or the session's, so another's entry between its first
    /// and its last is drawn in another place. Every entry between a summed
    /// run's first and its last is in it: those it does not sum are the
    /// sub-agents' entries, which are left out with it.
    fn stands_for(self, at: usize, entries: &[Entry], grouped: bool) -> bool {
        let agent = |at: usize| entries.get(at).and_then(|entry| entry.agent.as_deref());
        match self {
            Slot::Entry(entry) => entry == at,
            Slot::Heading { .. } => false,
            Slot::Hidden { first, last, .. } => {
                (first..=last).contains(&at) && (!grouped || agent(first) == agent(at))
            }
            Slot::Summary { first, last } => (first..=last).contains(&at),
        }
    }
}

impl DrawnEntries {
    /// Brings every entry's lines up to date, in the order they are drawn.
    ///
    /// The columns are worked out here, from every entry, because a row is
    /// drawn in the columns the widest row needs; and so is whether an entry
    /// keeps the blank line after it, which depends on what is drawn next.
    /// `arranged` says whether the rows are grouped by agent and narrowed to
    /// one agent's: see [`Arrangement`].
    fn update(
        &mut self,
        entries: &crate::app::Entries,
        commands: &[SlashCommand],
        width: usize,
        detail: Detail,
        arranged: Arrangement<'_>,
        theme: &Theme,
    ) {
        let colours = colours_key(theme);
        let laid = Laid {
            revision: entries.revision(),
            width,
            detail,
            arranged: arrangement_key(arranged),
            colours,
            named: commands_key(commands),
        };
        // Walking every entry to find each one's lines still current cost
        // more than drawing a screenful of them, every frame.
        if self
            .laid
            .is_some_and(|last| last.holds_for(laid, self.timed))
        {
            return;
        }
        self.laid = Some(laid);
        self.timed = entries.iter().any(|entry| {
            entry
                .calls
                .iter()
                .any(|call| call.testing && call.running())
        });
        let entries: &[Entry] = entries;
        let headings = arranged.headings.filter(|_| arranged.only.is_none());
        let order = order(
            entries,
            headings.is_some(),
            detail.notable_only,
            arranged.only,
            detail.compact,
        );
        let drawn = order.iter().filter_map(|slot| match *slot {
            Slot::Entry(at) => entries.get(at),
            Slot::Heading { .. } | Slot::Hidden { .. } | Slot::Summary { .. } => None,
        });
        let detail = Detail {
            columns: crate::calls::Columns::of(drawn),
            grouped: headings.is_some(),
            ..detail
        };
        self.width = Some(width);
        self.detail = detail;
        let named = commands_key(commands);
        self.moved |= self.drawn.len() > order.len();
        self.drawn.truncate(order.len());
        for (at, slot) in order.iter().enumerate() {
            let next_is_row = match order.get(at + 1) {
                Some(Slot::Entry(next)) => entries.get(*next).is_some_and(is_row),
                Some(Slot::Heading { .. } | Slot::Hidden { .. } | Slot::Summary { .. }) | None => {
                    false
                }
            };
            let (key, entry, heading) = match *slot {
                Slot::Entry(index) => {
                    let packed = entries.get(index).is_some_and(is_row) && next_is_row;
                    let key = entries
                        .get(index)
                        .map_or(0, |entry| drawn_from(entry, width, detail, colours, named))
                        ^ u64::from(packed);
                    (key, index, false)
                }
                Slot::Heading { first, calls } => {
                    let heading = heading_of(entries, first, headings);
                    (
                        heading_key(&heading, calls, width, detail, colours),
                        first,
                        true,
                    )
                }
                Slot::Hidden { first, count, .. } => {
                    (hidden_key(count, width, colours), first, false)
                }
                Slot::Summary { first, last } => (
                    summary_key(&summary_of(entries, first, last), width, colours),
                    first,
                    false,
                ),
            };
            let counted = matches!(slot, Slot::Hidden { .. } | Slot::Summary { .. });
            let marked = match *slot {
                Slot::Entry(index) => entries
                    .get(index)
                    .is_some_and(|entry| entry.kind == EntryKind::Agent && entry.calls.is_empty()),
                Slot::Heading { .. } | Slot::Hidden { .. } | Slot::Summary { .. } => false,
            };
            let bubble = match *slot {
                Slot::Entry(index) => entries
                    .get(index)
                    .is_some_and(|entry| entry.kind == EntryKind::User),
                Slot::Heading { .. } | Slot::Hidden { .. } | Slot::Summary { .. } => false,
            };
            let draw = || match *slot {
                Slot::Entry(index) => {
                    let Some(entry) = entries.get(index) else {
                        return Vec::new();
                    };
                    let mut lines = entry_lines(entry, width, detail, theme, commands);
                    if is_row(entry)
                        && next_is_row
                        && lines.last().is_some_and(|line| line.width() == 0)
                    {
                        lines.pop();
                    }
                    lines
                }
                Slot::Heading { first, calls } => {
                    let (tag, task) = heading_of(entries, first, headings);
                    vec![crate::calls::heading(
                        &tag, &task, calls, width, detail, theme,
                    )]
                }
                Slot::Hidden { count, .. } => hidden(count, width, theme),
                Slot::Summary { first, last } => {
                    crate::summary::lines(&summary_of(entries, first, last), width, theme)
                }
            };
            // The lines kept at a place are reused only for the entry they
            // were drawn from. The key holds a finished entry's text by its
            // length alone, which is what keeps a long session's frames
            // cheap, so it cannot tell that entry from another of the same
            // shape: narrowed, grouped or with the routine left out, a place
            // holds another entry than it did, and its own words are drawn.
            match self.drawn.get_mut(at) {
                Some(drawn)
                    if drawn.key == key && drawn.entry == entry && drawn.heading == heading =>
                {
                    drawn.slot = *slot;
                    drawn.hidden = counted;
                    drawn.marked = marked;
                    drawn.bubble = bubble;
                }
                Some(drawn) => {
                    self.moved = true;
                    *drawn = Drawn {
                        key,
                        entry,
                        heading,
                        slot: *slot,
                        hidden: counted,
                        marked,
                        bubble,
                        lines: draw(),
                        found: None,
                        read: None,
                    }
                }
                None => {
                    self.moved = true;
                    self.drawn.push(Drawn {
                        key,
                        entry,
                        heading,
                        slot: *slot,
                        hidden: counted,
                        marked,
                        bubble,
                        lines: draw(),
                        found: None,
                        read: None,
                    });
                }
            }
        }
    }

    /// Finds every place `query` is in the transcript as drawn, top to
    /// bottom, for [`DrawnEntries::found`]. Returns whether that changed.
    ///
    /// An entry is read for it only where its lines have changed since it
    /// was last read for the same query, and the places are put together
    /// again only where an entry has.
    fn find(&mut self, query: &crate::find::Query) -> bool {
        if self.searched.as_ref() != Some(query) {
            for drawn in &mut self.drawn {
                drawn.found = None;
            }
            self.searched = Some(query.clone());
            self.moved = true;
        }
        if !std::mem::take(&mut self.moved) {
            return false;
        }
        let mut first = 0;
        let found = &mut self.found;
        found.clear();
        for drawn in &mut self.drawn {
            let which = crate::find::Which {
                entry: drawn.entry,
                heading: drawn.heading,
                nth: 0,
            };
            let lines = &drawn.lines;
            let read = &mut drawn.read;
            let here = drawn
                .found
                .get_or_insert_with(|| query.in_lines(lines, 0, read));
            found.extend(here.iter().map(|at| at.placed(first, which)));
            first += lines.len();
        }
        true
    }

    /// Forgets the search, for a query with nothing in it, which finds
    /// nothing. Returns whether anything had been found.
    fn forget_search(&mut self) -> bool {
        self.searched = None;
        let had = !self.found.is_empty();
        self.found.clear();
        had
    }

    /// Every place the search is in the transcript as last drawn, top to
    /// bottom.
    pub(crate) fn found(&self) -> &[crate::find::Found] {
        &self.found
    }

    fn line_count(&self) -> usize {
        self.drawn.iter().map(|drawn| drawn.lines.len()).sum()
    }

    /// Line `line` of the whole transcript as last drawn, named by what it
    /// was drawn from rather than by how far down it is. `None` where nothing
    /// is drawn there.
    pub(crate) fn anchor(&self, line: usize) -> Option<Anchor> {
        let mut first = 0usize;
        for drawn in &self.drawn {
            let offset = line.checked_sub(first)?;
            if offset < drawn.lines.len() {
                return Some(Anchor {
                    entry: drawn.entry,
                    heading: drawn.heading,
                    offset,
                    lines: drawn.lines.clone(),
                    width: self.width,
                });
            }
            first = first.saturating_add(drawn.lines.len());
        }
        None
    }

    /// Line `line` of the whole transcript as last drawn, as the entry it
    /// belongs to and how far into that entry's lines it is. `None` where
    /// nothing is drawn there.
    ///
    /// Unlike an [`Anchor`] it keeps none of the lines, so it costs nothing
    /// to take on every frame.
    pub(crate) fn place(&self, line: usize) -> Option<Place> {
        let mut first = 0usize;
        for drawn in &self.drawn {
            let offset = line.checked_sub(first)?;
            if offset < drawn.lines.len() {
                return Some(Place {
                    entry: drawn.entry,
                    heading: drawn.heading,
                    hidden: drawn.hidden,
                    offset,
                });
            }
            first = first.saturating_add(drawn.lines.len());
        }
        None
    }

    /// Where `place` is in the transcript as drawn now: the same line of the
    /// same entry, however many lines the entries above it came to since.
    /// `None` where that entry is no longer drawn.
    pub(crate) fn line_at(&self, place: &Place) -> Option<usize> {
        let mut first = 0usize;
        for drawn in &self.drawn {
            if (drawn.entry, drawn.heading, drawn.hidden)
                == (place.entry, place.heading, place.hidden)
            {
                let last = drawn.lines.len().checked_sub(1)?;
                return Some(first.saturating_add(place.offset.min(last)));
            }
            first = first.saturating_add(drawn.lines.len());
        }
        None
    }

    /// How many cells wide the lines were last laid out, `None` before the
    /// first time.
    pub(crate) fn width(&self) -> Option<usize> {
        self.width
    }

    /// Where `anchor` is in the transcript as drawn now: the same line of the
    /// same entry, and where that line is gone — a diff cut again, a run of
    /// calls summed up — the nearest line above it that is still drawn, so the
    /// view stops on what led up to the line rather than past it. Where the
    /// pane's width changed, the line its first word is wrapped on to now. A
    /// heading no longer drawn — the rows were ungrouped — is found as the
    /// first row that was under it. An entry gone into a run summed up or
    /// counted as routine, other than the run's first, is found as the run's
    /// first line: the run is drawn under its first entry alone.
    pub(crate) fn line_of(&self, anchor: &Anchor, entries: &[Entry]) -> Option<usize> {
        let own = self
            .drawn
            .iter()
            .position(|drawn| drawn.entry == anchor.entry && drawn.heading == anchor.heading)
            .or_else(|| {
                self.drawn
                    .iter()
                    .position(|drawn| drawn.entry == anchor.entry)
            });
        let grouped = self.detail.grouped;
        let (at, in_run) = match own {
            Some(at) => (at, false),
            None => (
                self.drawn
                    .iter()
                    .position(|drawn| drawn.slot.stands_for(anchor.entry, entries, grouped))?,
                true,
            ),
        };
        let lines = &self.drawn.get(at)?.lines;
        let last = lines.len().checked_sub(1)?;
        let first: usize = self
            .drawn
            .iter()
            .take(at)
            .map(|drawn| drawn.lines.len())
            .sum();
        let offset = match (in_run, anchor.width == self.width) {
            (true, _) => Some(0),
            (false, true) => same_line(anchor, lines),
            (false, false) => rewrapped_line(anchor, lines),
        }
        .unwrap_or(anchor.offset.min(last));
        Some(first.saturating_add(offset))
    }

    /// Line `line` of the whole transcript as the terminal shows it: see
    /// [`crate::select::shown`]. It walks every entry above the line, so
    /// what reads many lines reads them with
    /// [`DrawnEntries::copied_lines_from`].
    #[cfg(test)]
    pub(crate) fn plain_line(&self, line: usize) -> Option<String> {
        self.lines(line, 1).first().map(crate::select::shown)
    }

    /// The lines of the whole transcript from line `start` on, top to
    /// bottom in one walk, as a copy of them reads — `None` for a line a copy
    /// leaves out: the glyph in a reply's gutter read as the blank it stands
    /// in, so that the gutter the reply's lines share is
    /// taken off them all; a bubble's top and bottom, and a picture's rows,
    /// as no line at all, being drawing and not words; and a bubble's rows as their words behind the
    /// gutter a reply's are drawn behind, rather than behind the cells that
    /// set the bubble against the right edge — but for those `cut` says a
    /// copy takes only some cells of, which keep their cells so that a
    /// selection's columns land on the ones drawn, and say which are the
    /// drawing to read as the gutter: see [`crate::select::CopiedLine`].
    pub(crate) fn copied_lines_from<'a>(
        &'a self,
        start: usize,
        cut: impl Fn(usize) -> bool + 'a,
        theme: &'a Theme,
    ) -> impl Iterator<Item = Option<crate::select::CopiedLine>> + 'a {
        use crate::select::CopiedLine;

        self.drawn
            .iter()
            .flat_map(|drawn| {
                drawn.lines.iter().enumerate().map(move |(at, line)| {
                    let read = match (drawn.marked && at == 0, drawn.bubble) {
                        (true, _) => Copied::Marked,
                        (false, true) => Copied::InBubble,
                        (false, false) => Copied::AsShown,
                    };
                    (read, line)
                })
            })
            .enumerate()
            .skip(start)
            .map(move |(number, (read, line))| match read {
                Copied::AsShown if crate::picture::is_row(line) => None,
                Copied::AsShown => Some(copied_row(line, false, theme)),
                Copied::Marked => Some(copied_row(line, true, theme)),
                Copied::InBubble if crate::bubble::is_end(line) => None,
                Copied::InBubble if cut(number) => Some(CopiedLine::behind(
                    crate::select::shown(line),
                    crate::bubble::words_at(line),
                    GUTTER,
                )),
                Copied::InBubble => {
                    let words = crate::select::shown_spans(crate::bubble::words(line));
                    Some(CopiedLine::from(match words.trim_end() {
                        "" => String::new(),
                        words => format!("{}{words}", " ".repeat(GUTTER)),
                    }))
                }
            })
    }

    /// The link at `point` of the transcript as drawn `width` cells wide, if
    /// there is one there. A link is looked for within the one entry it is
    /// in: two entries' lines are never one run of text. `entries` are what
    /// the transcript was drawn from, whose text says where a word the
    /// drawing cut at the end of a line goes on.
    pub(crate) fn link_at(
        &self,
        point: crate::select::Point,
        width: usize,
        entries: &[Entry],
    ) -> Option<String> {
        let mut first = 0usize;
        for drawn in &self.drawn {
            let offset = point.line.checked_sub(first)?;
            if offset < drawn.lines.len() {
                let lines: Vec<String> = drawn.lines.iter().map(crate::select::plain).collect();
                let said = match drawn.heading {
                    true => Vec::new(),
                    false => entries.get(drawn.entry).map_or_else(Vec::new, said_in),
                };
                let said: Vec<&str> = said.iter().map(String::as_str).collect();
                return crate::select::link_at(&lines, width, offset, point.column, &said);
            }
            first = first.saturating_add(drawn.lines.len());
        }
        None
    }

    /// `count` lines from line `start` of the whole transcript.
    fn lines(&self, start: usize, count: usize) -> Vec<Line<'static>> {
        self.drawn
            .iter()
            .flat_map(|drawn| &drawn.lines)
            .skip(start)
            .take(count)
            .cloned()
            .collect()
    }
}

/// Where the line `anchor` holds is among `lines`, the same entry laid out
/// again at the same width: the line itself, or where a switch took it away,
/// the nearest line above it that is still drawn, then the nearest below.
fn same_line(anchor: &Anchor, lines: &[Line<'static>]) -> Option<usize> {
    let above = (0..=anchor.offset).rev();
    let below = anchor.offset.saturating_add(1)..anchor.lines.len();
    above.chain(below).find_map(|at| {
        let held = anchor.lines.get(at)?;
        lines
            .iter()
            .enumerate()
            .filter(|(_, line)| *line == held)
            .map(|(now, _)| now)
            .min_by_key(|now| now.abs_diff(at))
    })
}

/// Where the line `anchor` holds is among `lines`, the same entry wrapped
/// again at another width: the line the first word of it is on now.
///
/// No line need read the same once the words are wrapped again, and the ones
/// that do — a blank between paragraphs, the entry's head — are the wrong
/// ones to look for, since every paragraph has a blank under it. What a
/// width does not change is how much text comes before the line, so the line
/// is found by that: counted in letters and digits, which leaves out the
/// spaces wrapping moves and the gutters and bars it draws again on every
/// row.
fn rewrapped_line(anchor: &Anchor, lines: &[Line<'static>]) -> Option<usize> {
    let before: usize = anchor
        .lines
        .iter()
        .take(anchor.offset)
        .map(letters)
        .fold(0, usize::saturating_add);
    let mut read = 0usize;
    lines.iter().position(|line| {
        read = read.saturating_add(letters(line));
        read > before
    })
}

/// How many letters and digits `line` reads.
fn letters(line: &Line<'_>) -> usize {
    line.spans
        .iter()
        .flat_map(|span| span.content.chars())
        .filter(|c| c.is_alphanumeric())
        .count()
}

/// The text `entry` is drawn from: its head, its detail, its body — a
/// reply's both as written and as its markdown draws it — and what each of
/// its calls did, failed with and printed.
fn said_in(entry: &Entry) -> Vec<String> {
    let mut said = vec![entry.head.clone(), entry.meta.clone(), entry.body.clone()];
    match entry.kind {
        EntryKind::Agent | EntryKind::SubAgent => {
            said.extend(crate::markdown::unbroken(entry.body.trim_end()));
        }
        EntryKind::User
        | EntryKind::Narration
        | EntryKind::Tool
        | EntryKind::Failure
        | EntryKind::Notice
        | EntryKind::Background
        | EntryKind::AgentEnded
        | EntryKind::Turn(_)
        | EntryKind::Compacted(_) => {}
    }
    for call in &entry.calls {
        said.push(call.what.clone());
        said.extend(call.error.clone());
        if let Some(printed) = &call.printed {
            said.push(printed.tail.join("\n"));
        }
    }
    said
}

/// How the transcript's entries are arranged, beside how each is drawn.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Arrangement<'a> {
    /// Each sub-agent's tag and task, where the rows are grouped by agent;
    /// `None` where they are drawn as they happened.
    pub(crate) headings: Option<&'a [(String, String)]>,
    /// The tag of the one sub-agent whose entries alone are drawn, where the
    /// operator narrowed the transcript to it; it is then drawn as it
    /// happened, since there is nothing to group.
    pub(crate) only: Option<&'a str>,
}

/// The order the transcript draws `entries` in.
///
/// Where `only` names a sub-agent, its entries alone, as they happened: its
/// words, its calls and its refused calls, and nothing of the session's.
///
/// As they happened, unless `grouped`: then within each turn — between one
/// prompt or turn's end and the next — every sub-agent's entries are drawn
/// together under a heading, at the place that agent first did something:
/// its words, its calls — an edit with its diff among them — and the calls
/// refused it. The session's own entries and the turn's boundaries stay
/// where they were. Where `notable_only`, the routine entries are left out,
/// see [`notable`].
///
/// Where `compact`, and the rows are neither grouped nor narrowed to one
/// agent — both of which the operator asks for to read the agents' work
/// row by row — the session's own calls are summed up a line a run, and
/// the sub-agents' entries are left to their own view: see [`compacted`].
pub(crate) fn order(
    entries: &[Entry],
    grouped: bool,
    notable_only: bool,
    only: Option<&str>,
    compact: bool,
) -> Vec<Slot> {
    let order = match only {
        Some(tag) => (0..entries.len())
            .filter(|&at| entries[at].agent.as_deref() == Some(tag))
            .map(Slot::Entry)
            .collect(),
        None => by_agent(entries, grouped),
    };
    let mut order = match compact && !grouped {
        true => compacted(entries, order, only),
        false => order,
    };
    // A turn's end draws nothing, and is not counted among what a view of the
    // notable entries leaves out: it still bounds a turn's group and a run
    // of summed calls, which is why it is dropped only here.
    order.retain(|slot| {
        !matches!(slot, Slot::Entry(at)
            if matches!(entries.get(*at).map(|entry| &entry.kind), Some(EntryKind::Turn(_))))
    });
    match notable_only {
        true => notable(entries, order, grouped && only.is_none()),
        false => order,
    }
}

/// `order` with each run of the calls of `only` — the session's own where
/// it is `None`, the one sub-agent's the transcript is narrowed to
/// otherwise — that [`crate::summary::summed`] is true of as one
/// [`Slot::Summary`], a run of calls some of which ask to be read counted on
/// that line and drawn after it with those alone, and without the
/// sub-agents' entries — their words, their calls — but for those
/// [`asks_to_be_read`] is true of, nor a background command's end that is
/// routine, as every end but a failure is.
///
/// What a sub-agent did is not the session's to say: its words are its
/// conversation with the session, which the session's own reply reads for
/// the operator, and its hand-off is counted with the session's calls, the
/// agent itself listed at the foot while it runs and its end one row once
/// it stops. A run goes on across the sub-agents' entries it leaves out, and
/// across their ends, which are drawn after its line and before whatever
/// ended it, since agents working side by side interleave with the session's
/// calls without interrupting them.
fn compacted(entries: &[Entry], order: Vec<Slot>, only: Option<&str>) -> Vec<Slot> {
    let mut shown: Vec<Slot> = Vec::with_capacity(order.len());
    // The ends of agents that came while a run was being summed, drawn once
    // the run is: only ever held while `shown` ends with that run's line.
    let mut held: Vec<Slot> = Vec::new();
    for slot in order {
        let Slot::Entry(at) = slot else {
            shown.append(&mut held);
            shown.push(slot);
            continue;
        };
        let Some(entry) = entries.get(at) else {
            continue;
        };
        if only.is_none() && entry.agent.is_some() && !asks_to_be_read(entry) {
            continue;
        }
        // A background command that ended as it should is news the foot gave
        // by no longer listing it, and breaks no run of calls.
        if entry.kind == EntryKind::Background && entry.attention < Attention::Notable {
            continue;
        }
        if entry.kind == EntryKind::AgentEnded && matches!(shown.last(), Some(Slot::Summary { .. }))
        {
            held.push(slot);
            continue;
        }
        let summed = crate::summary::summed(entry, only);
        let partly = !summed && crate::summary::partly_summed(entry, only);
        if summed || partly {
            match shown.last_mut() {
                Some(Slot::Summary { last, .. }) => *last = at,
                _ => shown.push(Slot::Summary {
                    first: at,
                    last: at,
                }),
            }
        }
        if partly {
            shown.push(slot);
            shown.append(&mut held);
        } else if !summed {
            shown.append(&mut held);
            shown.push(slot);
        }
    }
    shown.append(&mut held);
    shown
}

/// Whether a sub-agent's entry stays a row where the transcript sums the
/// calls up: one that needs the operator, a failure — a call refused or
/// one that failed, which the agent's hand-off does not say went wrong, but
/// not a command that only exited non-zero, as the session's own is none —
/// and the agent's end, the one place the turn names it once the foot no longer
/// lists it.
fn asks_to_be_read(entry: &Entry) -> bool {
    let went_wrong = match entry.calls.as_slice() {
        [] => entry.kind == EntryKind::Failure,
        calls => calls
            .iter()
            .any(|call| call.failed() && !crate::summary::exited(call)),
    };
    went_wrong || entry.kind == EntryKind::AgentEnded || entry.attention >= Attention::NeedsYou
}

/// What the run of calls from `first` to `last` did, as its summary line
/// says it.
///
/// A run is one agent's — the session's own, or the one sub-agent's the
/// transcript is narrowed to — and its first entry says whose.
fn summary_of(entries: &[Entry], first: usize, last: usize) -> String {
    let whose = entries.get(first).and_then(|entry| entry.agent.as_deref());
    let run = entries
        .get(first..=last)
        .unwrap_or_default()
        .iter()
        .filter(|entry| {
            crate::summary::summed(entry, whose) || crate::summary::partly_summed(entry, whose)
        });
    crate::summary::sentence(run)
}

/// What a summary line is drawn from, as one number.
fn summary_key(sentence: &str, width: usize, colours: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (sentence, width, colours).hash(&mut hasher);
    hasher.finish()
}

/// `order` without its routine entries, each run of them one
/// [`Slot::Hidden`] where they were.
///
/// A heading over a sub-agent's rows stays where every row under it is
/// left out: it says what the agent did, in a line, and the count under it
/// says how much of that is left out. Where `grouped`, a run is one agent's
/// rows or the session's, never both: the group ends where the session's
/// rows start again with no heading between, and a count running on past
/// it would add the session's rows to what the heading says its agent did.
fn notable(entries: &[Entry], order: Vec<Slot>, grouped: bool) -> Vec<Slot> {
    let agent = |at: usize| entries.get(at).and_then(|entry| entry.agent.as_deref());
    let mut shown: Vec<Slot> = Vec::with_capacity(order.len());
    for slot in order {
        let routine = match slot {
            Slot::Entry(at) => entries
                .get(at)
                .is_some_and(|entry| entry.attention < Attention::Notable),
            Slot::Heading { .. } | Slot::Hidden { .. } | Slot::Summary { .. } => false,
        };
        match (routine, slot, shown.last_mut()) {
            (true, Slot::Entry(at), Some(Slot::Hidden { first, last, count }))
                if !grouped || agent(*first) == agent(at) =>
            {
                *last = at;
                *count = count.saturating_add(1);
            }
            (true, Slot::Entry(first), _) => shown.push(Slot::Hidden {
                first,
                last: first,
                count: 1,
            }),
            _ => shown.push(slot),
        }
    }
    shown
}

/// The entries in the order they are drawn, each turn's sub-agent rows
/// together under a heading where `grouped`.
fn by_agent(entries: &[Entry], grouped: bool) -> Vec<Slot> {
    if !grouped {
        return (0..entries.len()).map(Slot::Entry).collect();
    }
    let mut order = Vec::with_capacity(entries.len());
    let mut start = 0;
    while start < entries.len() {
        let end = (start + 1..entries.len())
            .find(|&at| matches!(entries[at].kind, EntryKind::User | EntryKind::Turn(_)))
            .unwrap_or(entries.len());
        order.extend(grouped_turn(entries, start..end));
        start = end;
    }
    order
}

/// One turn's entries, each sub-agent's drawn together.
///
/// Every entry an agent's tag is on goes under its heading — a call with a
/// diff under it and a call refused before it ran as much as a read — since
/// grouped, no row draws its tag: one left among the session's rows would
/// read as the session's own.
fn grouped_turn(entries: &[Entry], turn: std::ops::Range<usize>) -> Vec<Slot> {
    enum Place {
        One(usize),
        Group(usize),
    }
    let mut places = Vec::new();
    let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
    for at in turn {
        let Some(entry) = entries.get(at) else {
            continue;
        };
        match entry.agent.as_deref() {
            Some(tag) => match groups.iter_mut().find(|(group, _)| *group == tag) {
                Some((_, rows)) => rows.push(at),
                None => {
                    groups.push((tag, vec![at]));
                    places.push(Place::Group(groups.len() - 1));
                }
            },
            None => places.push(Place::One(at)),
        }
    }
    let mut slots = Vec::new();
    for place in places {
        match place {
            Place::One(at) => slots.push(Slot::Entry(at)),
            Place::Group(group) => {
                let Some((_, rows)) = groups.get(group) else {
                    continue;
                };
                let calls = rows
                    .iter()
                    .filter_map(|&at| entries.get(at))
                    .map(|entry| entry.calls.len())
                    .sum();
                slots.push(Slot::Heading {
                    first: rows.first().copied().unwrap_or_default(),
                    calls,
                });
                slots.extend(rows.iter().copied().map(Slot::Entry));
            }
        }
    }
    slots
}

/// The tag and task a heading over entry `first`'s agent's rows names.
fn heading_of(
    entries: &[Entry],
    first: usize,
    headings: Option<&[(String, String)]>,
) -> (String, String) {
    let tag = entries
        .get(first)
        .and_then(|entry| entry.agent.clone())
        .unwrap_or_default();
    let task = headings
        .unwrap_or_default()
        .iter()
        .find(|(named, _)| *named == tag)
        .map(|(_, task)| task.clone())
        .unwrap_or_default();
    (tag, task)
}

/// What a heading's line is drawn from, as one number.
fn heading_key(
    heading: &(String, String),
    calls: usize,
    width: usize,
    detail: Detail,
    colours: u64,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "heading".hash(&mut hasher);
    heading.hash(&mut hasher);
    calls.hash(&mut hasher);
    width.hash(&mut hasher);
    detail.columns.hash(&mut hasher);
    colours.hash(&mut hasher);
    hasher.finish()
}

/// The row standing where `count` routine entries are left out, and the
/// blank line after it that every entry keeps.
fn hidden(count: usize, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let entries = match count {
        1 => "entry",
        _ => "entries",
    };
    let said = format!("… {count} routine {entries} hidden");
    vec![
        Line::from(Span::styled(
            text::truncate(&said, width),
            Style::new().fg(theme.dim),
        )),
        Line::default(),
    ]
}

/// What a [`hidden`] row is drawn from, as one number.
fn hidden_key(count: usize, width: usize, colours: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "hidden".hash(&mut hasher);
    count.hash(&mut hasher);
    width.hash(&mut hasher);
    colours.hash(&mut hasher);
    hasher.finish()
}

/// A transcript line as the entry it belongs to and how far into that
/// entry's lines it is: a line found again after the entries above it were
/// drawn on to more lines or fewer, which a call that ended, a diff that
/// arrived or a sub-agent's progress does without a key being pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Place {
    entry: usize,
    heading: bool,
    hidden: bool,
    offset: usize,
}

/// A transcript line as the entry it belongs to and its place among that
/// entry's lines, with every line the entry was drawn as, so it can be found
/// again after a switch lays the entries out again.
///
/// The lines are kept as well as the place because a switch moves lines
/// within their own entry — opening a cut diff puts rows above the ones kept
/// at its end — and takes some away, and what is still drawn of the entry is
/// found by what it reads. The entry is named by its place in the transcript
/// rather than where it is drawn, which grouping the rows by agent changes.
#[derive(Debug, Clone)]
pub(crate) struct Anchor {
    entry: usize,
    heading: bool,
    offset: usize,
    lines: Vec<Line<'static>>,
    /// How many cells wide `lines` were laid out.
    width: Option<usize>,
}

/// Whether `entry` is drawn as rows of the calls table — a call or a run of
/// calls — with nothing under it that needs room to be
/// read. Two such entries in a row are drawn on consecutive lines, so a
/// session's calls read as one table rather than a list with a gap after
/// every line; a diff or what a command printed keeps the blank line after
/// it, and so does everything else the transcript shows. A background
/// command's end and a sub-agent's are one line with nothing under it, and
/// are rows of the table too.
fn is_row(entry: &Entry) -> bool {
    match entry.kind {
        EntryKind::Background | EntryKind::AgentEnded => true,
        EntryKind::User
        | EntryKind::SubAgent
        | EntryKind::Agent
        | EntryKind::Narration
        | EntryKind::Tool
        | EntryKind::Failure
        | EntryKind::Notice
        | EntryKind::Turn(_)
        | EntryKind::Compacted(_) => {
            !entry.calls.is_empty()
                && entry
                    .calls
                    .iter()
                    .all(|call| call.change.is_none() && call.printed.is_none())
        }
    }
}

/// What an entry's lines are drawn from, as one number.
///
/// Whether the diffs are open goes in only for an entry that holds a diff it
/// would cut, a change to one of the agent's own notes, which it names
/// otherwise while they are shut, or a shell command whose whole text it
/// would draw, so opening them lays out again those entries and no other; the
/// clock goes in only for one holding a test run still going.
///
/// The body goes in whole only while the entry is streaming. A finished
/// entry's body is not written again unless something else about the entry
/// changes with it ([`Entry::body`]), so its length stands in for it: this is
/// asked on every frame, and reading a reply of twenty megabytes to answer it
/// is what an idle shell holding one would otherwise spend its time on.
fn drawn_from(entry: &Entry, width: usize, detail: Detail, colours: u64, named: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let Entry {
        kind,
        head,
        meta,
        body,
        streaming,
        at,
        calls,
        agent,
        attention: _,
        queued,
        pictures: _,
    } = entry;
    (kind, head, meta, streaming, at, calls, agent, queued).hash(&mut hasher);
    match streaming {
        true => body.hash(&mut hasher),
        false => body.len().hash(&mut hasher),
    }
    width.hash(&mut hasher);
    detail.columns.hash(&mut hasher);
    detail.grouped.hash(&mut hasher);
    if holds_a_cut_diff(entry) || changed_a_note(entry) || ran_a_command(entry) {
        detail.diffs_open.hash(&mut hasher);
    }
    // A run is drawn with the calls that ask to be read alone where calls are
    // summed up, and whole where they are not.
    if entry.calls.len() > 1 {
        detail.compact.hash(&mut hasher);
    }
    testing_for(entry, detail.now).hash(&mut hasher);
    colours.hash(&mut hasher);
    // Only a prompt is drawn naming commands, so a new list lays out only
    // the prompts again.
    if matches!(entry.kind, EntryKind::User) {
        named.hash(&mut hasher);
    }
    hasher.finish()
}

/// What of `theme` the transcript's lines are drawn in, as one number: every
/// colour and line, and not its scene, which the session pane shows only
/// before anything has happened in it.
///
/// Worked out once a frame and hashed into each entry's key as that number:
/// for a reply streaming at the end of a long session, hashing the theme
/// itself into the key of each of thousands of entries took most of a frame
/// in a built-in theme, and a second in a user's carrying a flipbook of
/// 64 KiB as its scene.
fn colours_key(theme: &Theme) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    Theme {
        scene: crate::theme::Scene::None,
        ..*theme
    }
    .hash(&mut hasher);
    hasher.finish()
}

/// How the rows are arranged, as one number: the sub-agents' headings they
/// are grouped under and the one agent they are narrowed to.
fn arrangement_key(arranged: Arrangement<'_>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (arranged.headings, arranged.only).hash(&mut hasher);
    hasher.finish()
}

/// The commands the backend lists, as one number: what a prompt is drawn
/// from besides itself.
fn commands_key(commands: &[SlashCommand]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for command in commands {
        (&command.name, command.mid_prompt).hash(&mut hasher);
    }
    hasher.finish()
}

/// How many whole seconds the entry's test runs still going have run at
/// `now`, which is what their lines say: only an entry holding one is laid
/// out again as the clock moves, and only once a second.
fn testing_for(entry: &Entry, now: Option<crate::clock::Stamp>) -> Vec<u64> {
    entry
        .calls
        .iter()
        .filter(|call| call.testing && call.running())
        .filter_map(|call| now.zip(call.began()))
        .filter_map(|(now, began)| now.since(began))
        .map(|ran| ran.as_secs())
        .collect()
}

/// Whether any call of `entry` ran a shell command, whose whole text is drawn
/// under its row only while the diffs are open.
fn ran_a_command(entry: &Entry) -> bool {
    entry.calls.iter().any(|call| call.programs.is_some())
}

/// Whether any call of `entry` changed one of the agent's own notes, whose
/// row says it updated the agent's memory, and hides the lines it changed,
/// only while the diffs are shut — whether or not the backend sent any lines.
fn changed_a_note(entry: &Entry) -> bool {
    entry.calls.iter().any(|call| call.memory)
}

/// Whether any call of `entry` changed more rows than a diff draws unopened.
fn holds_a_cut_diff(entry: &Entry) -> bool {
    entry
        .calls
        .iter()
        .any(|call| call.change.as_ref().is_some_and(Change::is_cut))
}

/// The switches the transcript is drawn under, as the operator last set them.
fn transcript_detail(app: &App) -> Detail {
    Detail {
        compact: !app.calls_full(),
        diffs_open: app.diffs_open(),
        // Worked out from the entries where they are drawn.
        columns: crate::calls::Columns::default(),
        grouped: false,
        notable_only: app.notable_only(),
        now: app.stamp(),
        pictures: app.pictures_drawn(),
    }
}

/// Where the view is in a transcript longer than the pane, drawn over the
/// pane's right border beside the lines it measures, along the theme's
/// [`Track`]. A transcript that fits has no scrollbar, so the border reads as
/// a border.
pub(crate) fn draw_scrollbar(
    frame: &mut Frame,
    area: Rect,
    border: (u16, Border),
    extent: (usize, usize, usize),
    theme: &Theme,
) {
    let (start, lines, height) = extent;
    if lines <= height || area.height == 0 {
        return;
    }
    let (column, border) = border;
    let track = Rect::new(column, area.y, 1, area.height);
    let mut state = ScrollbarState::new(lines.saturating_sub(height))
        .viewport_content_length(height)
        .position(start);
    frame.render_stateful_widget(scrollbar(border, theme), track, &mut state);
}

/// The scrollbar a pane framed by `border` is drawn with in `theme`.
fn scrollbar(border: Border, theme: &Theme) -> Scrollbar<'static> {
    let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
    match theme.scroll_track {
        Track::Border => bar
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some(border.track))
            .track_style(border.style)
            .thumb_symbol("█")
            .thumb_style(Style::new().fg(theme.scroll_thumb)),
        // Every cell of the band on the band's colour: a terminal that
        // spaces its lines draws a glyph short of the cell's height and fills
        // the rest with the background, so a band on the pane's colour shows
        // that colour between its rows. `▒` is the same checker whichever
        // colour is its ink, and the thumb is the band's colour whole.
        Track::Shaded(colour) => {
            let raised = Style::new().fg(theme.pane_bg).bg(theme.scroll_thumb);
            bar.begin_symbol(Some("▲"))
                .begin_style(raised)
                .end_symbol(Some("▼"))
                .end_style(raised)
                .track_symbol(Some("▒"))
                .track_style(Style::new().fg(theme.pane_bg).bg(colour))
                .thumb_symbol("█")
                .thumb_style(Style::new().fg(theme.scroll_thumb).bg(theme.scroll_thumb))
        }
    }
}

/// The frames of the working line's spinner, one per tenth of a second.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// The frames the spinner draws while the conversation is compacted instead:
/// a column filling and emptying, so a compaction does not read as a turn
/// thinking.
const SQUEEZING: [&str; 10] = ["⣀", "⣤", "⣶", "⣿", "⣿", "⣶", "⣤", "⣀", "⠀", "⠀"];

/// `⠹ running Bash  cargo test · 1m 15s`: a spinner that moves while nothing
/// else on screen does, what the turn is doing, and for how long.
///
/// The time is kept whatever the width, and what the turn is doing gives way
/// to it: a line that loses its clock no longer says the session is alive.
fn working_line(activity: &Activity, width: usize, theme: &Theme) -> Line<'static> {
    let tenths = activity.elapsed.as_millis() / 100;
    let frames = match activity.compacting {
        true => &SQUEEZING,
        false => &SPINNER,
    };
    let spinner = frames[usize::try_from(tenths % 10).unwrap_or(0)];
    let clock = format!(" · {}", clock::spent(activity.elapsed));
    let room = width.saturating_sub(text::width(spinner) + 1 + text::width(&clock));
    Line::from(vec![
        Span::styled(format!("{spinner} "), Style::new().fg(theme.hot).bold()),
        Span::styled(
            text::truncate(&activity.doing, room),
            Style::new().fg(theme.fg),
        ),
        Span::styled(clock, Style::new().fg(theme.dim)),
    ])
}

/// The head of the foot while agents are at work and no turn runs: the
/// working line's spinner, turned by the time since the session last changed
/// state, and how many are at work.
fn agents_line(
    agents: usize,
    since: Option<std::time::Duration>,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let tenths = since.map_or(0, |since| since.as_millis() / 100);
    let spinner = SPINNER[usize::try_from(tenths % 10).unwrap_or(0)];
    let room = width.saturating_sub(text::width(spinner) + 1);
    Line::from(vec![
        Span::styled(format!("{spinner} "), Style::new().fg(theme.hot).bold()),
        Span::styled(
            text::truncate(&at_work(agents), room),
            Style::new().fg(theme.fg),
        ),
    ])
}

/// What is at work, for the foot of the transcript, `width` columns wide:
/// a head — the working line while a turn runs, `still running` otherwise —
/// and under it each shell command running — the agent's, the backend's
/// background ones and the operator's own — and each sub-agent running, a
/// row apiece — and, last, when a wakeup the agent scheduled starts its next
/// turn, which heads the foot alone where nothing else is at work. `None`
/// where nothing is at work and nothing is to wake the agent.
///
/// A command a running sub-agent has open is left to that agent's row, which
/// says what it runs: listed as well, it would be drawn twice.
///
/// Drawn in the session pane rather than in a pane beside it, because the
/// transcript is where the operator reads what the session is doing: a
/// command that has run for ten minutes belongs with the words that started
/// it, not in a corner the eye has to go looking in.
fn live_rows(app: &App, width: usize, theme: &Theme) -> Option<Live> {
    let room = width.saturating_sub(text::width(LIVE_INDENT) + text::width(LIVE_BRANCH));
    let running: Vec<&AgentId> = app
        .agents()
        .iter()
        .filter(|agent| agent.is_running())
        .map(|agent| &agent.id)
        .collect();
    let mut items: Vec<Item> = app
        .running_shells()
        .iter()
        .filter(|shell| {
            shell.background
                || !shell
                    .agent
                    .as_ref()
                    .is_some_and(|agent| running.contains(&agent))
        })
        .map(|shell| {
            let ran = shell
                .since
                .zip(app.stamp())
                .and_then(|(since, now)| now.since(since));
            Item {
                row: live_shell_row(shell, ran, room, theme),
                under: printed_under(&shell.printed, room, theme),
            }
        })
        .collect();
    items.extend(
        running_agent_rows(app, room, theme)
            .into_iter()
            .map(Item::from),
    );
    let wakes_at = app.wakes_at();
    let head = match (app.activity(), app.agents_at_work()) {
        (Some(activity), _) => working_line(&activity, width, theme),
        (None, _) if items.is_empty() => {
            // Nothing else at work: the wakeup is the whole of what is to
            // come, and heads the foot itself.
            return wakes_at.map(|when| Live {
                head: wakeup_line(&when, width, theme),
                items: Vec::new(),
            });
        }
        (None, 0) => Line::from(Span::styled(STILL_RUNNING, Style::new().fg(theme.dim))),
        (None, agents) => agents_line(agents, app.pulse().since, width, theme),
    };
    items.extend(wakes_at.map(|when| Item::from(wakeup_line(&when, room, theme))));
    Some(Live { head, items })
}

/// The last lines a command the operator runs has printed so far, each cut
/// to `width` and drawn dim under its row, behind [`LIVE_UNDER`].
fn printed_under(printed: &[String], width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let room = width.saturating_sub(text::width(LIVE_UNDER));
    printed
        .iter()
        .map(|line| {
            Line::from(vec![
                Span::raw(LIVE_UNDER),
                Span::styled(text::truncate(line, room), Style::new().fg(theme.dim)),
            ])
        })
        .collect()
}

/// `◷ wakes at 14:06`: when a wakeup the agent scheduled starts its next
/// turn, cut to `width`.
fn wakeup_line(when: &str, width: usize, theme: &Theme) -> Line<'static> {
    let room = width.saturating_sub(text::width(WAKEUP_GLYPH) + 1);
    Line::from(vec![
        Span::styled(format!("{WAKEUP_GLYPH} "), Style::new().fg(theme.hot)),
        Span::styled(
            text::truncate(&format!("wakes at {when}"), room),
            Style::new().fg(theme.dim),
        ),
    ])
}

/// What is at work, as [`live_rows`] lists it.
struct Live {
    /// The row the rest hang from.
    head: Line<'static>,
    /// Each thing at work, a row apiece and what hangs under it.
    items: Vec<Item>,
}

impl Live {
    /// How many rows it holds.
    fn rows(&self) -> usize {
        self.items
            .iter()
            .fold(1, |rows, item| rows + 1 + item.under.len())
    }
}

/// One thing at work: its row, and the rows under it — the last lines a
/// command the operator runs has printed — which give way first where the
/// foot is short of rows.
struct Item {
    row: Line<'static>,
    under: Vec<Line<'static>>,
}

impl From<Line<'static>> for Item {
    fn from(row: Line<'static>) -> Self {
        Self {
            row,
            under: Vec::new(),
        }
    }
}

/// What stands before a line hung under a thing at work, past the branch
/// it hangs from, so that it reads as that thing's and not as one of its own.
const LIVE_UNDER: &str = "  ";

/// What heads the things at work where no turn is running: a background
/// command, or the operator's own, outlives the turn that started it.
const STILL_RUNNING: &str = "still running";

/// What stands before the branch each thing at work hangs from, so that it
/// hangs under the text of the head rather than its spinner.
const LIVE_INDENT: &str = "  ";

/// The branch a thing at work hangs from, and the one the last of them does.
const LIVE_BRANCH: &str = "├ ";
const LIVE_LAST: &str = "└ ";

/// The rows the foot of a transcript `height` rows tall gives to `held` rows
/// of what is at work: all of them, up to a third of it, so the words above
/// keep most of the pane.
fn live_height(held: usize, height: u16) -> u16 {
    let most = (height / 3).max(1);
    u16::try_from(held).unwrap_or(u16::MAX).min(most)
}

/// `live` in `rows`: its head, then the things at work that fit, in order,
/// each hung from a branch, and where some do not fit, a last branch counting
/// how many more are at work.
fn fit_live(live: Live, rows: usize, theme: &Theme) -> Vec<Line<'static>> {
    let total = live.items.len();
    // What hangs under a thing at work is drawn only where everything fits:
    // short of rows, a row for each thing at work says more than the end of
    // what one printed.
    let under = live.rows() <= rows;
    // A row is kept for the count of the rest wherever not all fit.
    let room = match under || total < rows {
        true => total,
        false => rows.saturating_sub(2),
    };
    let shown: Vec<Item> = live.items.into_iter().take(room).collect();
    let more = total - shown.len();
    let branch = Style::new().fg(theme.dim);
    let hung = |branch_text: &'static str, line: Line<'static>| {
        let mut spans = vec![Span::raw(LIVE_INDENT), Span::styled(branch_text, branch)];
        spans.extend(line.spans);
        Line::from(spans).style(line.style)
    };
    let count = shown.len();
    let mut lines = vec![live.head];
    for (at, item) in shown.into_iter().enumerate() {
        let last = at + 1 == count && more == 0;
        lines.push(hung(if last { LIVE_LAST } else { LIVE_BRANCH }, item.row));
        if under {
            let through = if last { "  " } else { "│ " };
            lines.extend(item.under.into_iter().map(|line| hung(through, line)));
        }
    }
    if more > 0 && rows > 1 {
        lines.push(hung(
            LIVE_LAST,
            Line::from(Span::styled(format!("+{more} more at work"), branch)),
        ));
    }
    lines.truncate(rows);
    lines
}

/// `$ cargo test --workspace   testing ▓▓▓▓░░░░ ~40% of last 2m 30s · 1m 12s`:
/// a shell command running, `width` columns wide — what it runs, cut to fit,
/// and on the right how long it has run and, where the same command ran to
/// the end earlier in the session, a bar of this run's time against that
/// one's. A test run says so before its bar.
///
/// The backend says nothing of a command's progress until it ends, so the
/// bar is the clock against the last run, said as `~` and named as such.
/// Where the row is narrow the bar's words give way first, then the bar, and
/// the time last: a row that loses its clock no longer says it is alive.
///
/// Its mark, bar and clock are in the theme's command colour, the one a `!`
/// command is written in, so a shell reads apart from a sub-agent, whose
/// row is in the agent's.
fn live_shell_row(
    shell: &crate::app::RunningShell,
    ran: Option<std::time::Duration>,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let mark = match shell.background {
        true => "& ",
        false => "$ ",
    };
    let time = ran.map_or_else(|| "running".to_owned(), clock::spent);
    let testing = niobe_core::test_run::is_test_run(&shell.command);
    let share = ran
        .zip(shell.last_run)
        .map(|(ran, last)| match last.as_millis() {
            0 => 1.0,
            last => ran.as_millis() as f64 / last as f64,
        });
    let said = share
        .zip(shell.last_run)
        .map(|(share, last)| match share >= 1.0 {
            true => format!(" past last {} ·", clock::took(last)),
            false => format!(
                " ~{}% of last {} ·",
                (share * 100.0).floor(),
                clock::took(last)
            ),
        });
    let word = match shell.tally.filter(|tally| !tally.is_empty()) {
        Some(tally) => counted(&tally, theme),
        None if testing => vec![Span::styled("testing ", Style::new().fg(theme.tool))],
        None => Vec::new(),
    };
    let word_width: usize = word.iter().map(|span| text::width(&span.content)).sum();
    let fixed = text::width(mark) + 1 + text::width(&time);
    let fits = |extra: usize| width.saturating_sub(fixed + extra) >= LIVE_COMMAND_LEAST;
    let bar = share.map_or(0, |_| SHELL_BAR + 1);
    let said_width = said.as_deref().map_or(0, text::width);
    let (bar, said, word, word_width) = match (fits(word_width + bar + said_width), fits(bar)) {
        (true, _) => (bar, said, word, word_width),
        (false, true) => (bar, None, Vec::new(), 0),
        (false, false) => (0, None, Vec::new(), 0),
    };
    let right = word_width + bar + said.as_deref().map_or(0, text::width);
    let room = width.saturating_sub(fixed + right);
    let command = text::truncate(&shell.command, room);
    let pad = room.saturating_sub(text::width(&command));
    let accent = Style::new().fg(theme.command);
    let mut spans = vec![
        Span::styled(mark, accent.bold()),
        Span::styled(command, Style::new().fg(theme.fg)),
        Span::raw(" ".repeat(pad + 1)),
    ];
    spans.extend(word);
    if let (Some(share), true) = (share, bar > 0) {
        let (filled, track) = crate::meter::meter(share.min(1.0), SHELL_BAR);
        spans.push(Span::styled(filled, accent));
        spans.push(Span::styled(track, Style::new().fg(theme.dim)));
        spans.push(Span::styled(
            said.unwrap_or_default(),
            Style::new().fg(theme.dim),
        ));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(time, accent));
    Line::from(spans)
}

/// What a followed run has printed as done, as its row says it before the
/// bar: tests done of the total where the runner said one, then passed,
/// failed in the removed colour and skipped, and the suites finished; or,
/// before any test, the crates compiled. Each is a count of lines the runner
/// printed, never an estimate.
fn counted(tally: &niobe_core::progress::Tally, theme: &Theme) -> Vec<Span<'static>> {
    let plain = Style::new().fg(theme.tool);
    let plural = |count: u64, one: &str, many: &str| match count {
        1 => format!("{count} {one}"),
        _ => format!("{count} {many}"),
    };
    let mut spans = Vec::new();
    if tally.tests() > 0 {
        if let Some(total) = tally.total {
            spans.push(Span::styled(
                format!("{} of {total} · ", tally.tests()),
                plain,
            ));
        }
        spans.push(Span::styled(format!("{} passed", tally.passed), plain));
        if tally.failed > 0 {
            spans.push(Span::styled(", ", plain));
            spans.push(Span::styled(
                format!("{} failed", tally.failed),
                Style::new().fg(theme.del),
            ));
        }
        if tally.skipped > 0 {
            spans.push(Span::styled(format!(", {} skipped", tally.skipped), plain));
        }
        if tally.suites > 0 && tally.total.is_none() {
            spans.push(Span::styled(
                format!(" · {}", plural(tally.suites, "suite", "suites")),
                plain,
            ));
        }
    } else if tally.compiled > 0 {
        spans.push(Span::styled(
            format!("compiled {}", plural(tally.compiled, "crate", "crates")),
            plain,
        ));
    } else {
        spans.push(Span::styled(plural(tally.suites, "suite", "suites"), plain));
    }
    spans.push(Span::styled(" · ", plain));
    spans
}

/// The least of a running command's text its row keeps before its bar gives
/// way: fewer cells than this and the row no longer says what is running.
const LIVE_COMMAND_LEAST: usize = 16;

/// What the session pane greets the operator with over its idle scene, in
/// every theme, until anything happens in the session: what Niobe is, then
/// where to begin.
const WELCOME: [&str; 2] = [
    "Welcome to Niobe, the coding agent that makes building things with agents \
     transparent and fun.",
    "Start by entering your prompt down below.",
];

/// How wide the greeting is let run before it wraps: a short measure reads as
/// a greeting rather than a paragraph, and leaves most of the scene in view
/// beside it.
const WELCOME_COLUMNS: usize = 44;

/// The greeting over the scene's top-left corner, wrapped to the pane, and
/// the cells its card takes there: on the pane's own colour with a cell of
/// it all round so the scene's glyphs do not run into the words, its name in
/// the title colour. Where the pane is too small to hold the card whole,
/// there is none: half a card reads as a fault.
fn welcome_card(area: Rect, theme: &Theme) -> Option<(Vec<Line<'static>>, Rect)> {
    let columns = usize::from(area.width)
        .saturating_sub(2)
        .min(WELCOME_COLUMNS);
    let lines = welcome_lines(columns, theme);
    let card = card_cells(area, &lines)?;
    Some((lines, card))
}

/// The cells `lines` take in `area`'s top-left corner with a cell all round
/// them; `None` where `lines` is empty or does not fit whole.
fn card_cells(area: Rect, lines: &[Line<'static>]) -> Option<Rect> {
    let widest = lines.iter().map(Line::width).max().unwrap_or(0);
    let (Ok(rows), Ok(columns)) = (u16::try_from(lines.len() + 2), u16::try_from(widest + 2))
    else {
        return None;
    };
    if lines.is_empty() || rows > area.height || columns > area.width {
        return None;
    }
    Some(Rect::new(area.x, area.y, columns, rows))
}

/// `lines` on the pane's own colour in `card`, a cell of it all round.
fn draw_card(frame: &mut Frame, card: Rect, lines: Vec<Line<'static>>, theme: &Theme) {
    // Cleared first: a style laid over a cell keeps the modifiers it had, and
    // a scene's faint glyphs are dim.
    frame.render_widget(Clear, card);
    frame.render_widget(
        Paragraph::new(lines).style(Style::new().bg(theme.pane_bg)),
        card.inner(Margin::new(1, 1)),
    );
    frame
        .buffer_mut()
        .set_style(card, Style::new().bg(theme.pane_bg));
}

/// The greeting wrapped to `columns`, at most [`WELCOME_COLUMNS`]; nothing
/// where a word of it would have to be cut to fit.
fn welcome_lines(columns: usize, theme: &Theme) -> Vec<Line<'static>> {
    const NAME: &str = "Welcome to Niobe,";
    let columns = columns.min(WELCOME_COLUMNS);
    if columns < NAME.len() {
        return Vec::new();
    }
    let [about, start] = WELCOME;
    let mut lines = Vec::new();
    for (at, row) in text::wrap(about, columns).into_iter().enumerate() {
        let plain = Style::new().fg(theme.fg);
        lines.push(match (at, row.strip_prefix(NAME)) {
            (0, Some(rest)) => Line::from(vec![
                Span::styled(NAME, Style::new().fg(theme.title).bold()),
                Span::styled(rest.to_owned(), plain),
            ]),
            _ => Line::from(Span::styled(row, plain)),
        });
    }
    lines.extend(
        text::wrap(start, columns)
            .into_iter()
            .map(|row| Line::from(Span::styled(row, Style::new().fg(theme.dim)))),
    );
    lines
}

/// What the session pane says, over its idle scene, where no backend is attached
/// to ask anything of.
fn unattached(theme: &Theme) -> Line<'static> {
    Line::from(Span::styled(
        " No backend attached. `niobe profiles` shows what is defined. ",
        Style::new().fg(theme.fg).bg(theme.pane_bg),
    ))
}

/// Which rows of a question of `rows` rows, starting `above` rows into the
/// transcript, a pane of `height` rows scrolled to `start` has clear on
/// screen, under the `transcript` rows of what came before it.
///
/// Scrolled back — the view not following the newest line — the way back
/// down is drawn over the pane's last row, so whatever of the question is
/// there is not counted as read.
fn question_on_screen(
    (start, height): (usize, usize),
    (above, rows): (usize, usize),
    transcript: usize,
    following: bool,
) -> std::ops::Range<usize> {
    let room = height.saturating_sub(transcript);
    let from = start.saturating_sub(above);
    let mut shown = from..from.saturating_add(room).min(rows);
    if !following && transcript + shown.len() >= height {
        shown.end = shown.end.saturating_sub(1).max(shown.start);
    }
    shown
}

/// A permission prompt as the transcript's last entry: framed, indented under
/// the gutter, with the question's labels on its top border, its numbered
/// answers, and the keys that work in whatever state it is in.
///
/// The call is shown briefly, as Claude Code shows one: the first rows of a
/// command or a target and an argument to a row, each saying where there is
/// more, which Ctrl+T shows. A question still taller than the `height` rows
/// the transcript has is cut further, from the end of the call, since the
/// transcript follows the question's end and what is asked, and every answer,
/// must stay on screen. Nothing left out keeps an answer from being chosen.
fn question_lines(
    app: &App,
    ask: &Ask,
    (width, height): (usize, usize),
    theme: &Theme,
) -> Question {
    let room = width.saturating_sub(GUTTER);
    let outer = room.saturating_sub(ASK_SHADOW).max(room.min(ASK_LEAST));
    let inner = outer.saturating_sub(ASK_INSET);
    // Put aside, the frame does not have the keys, and its border says so as
    // a pane's does.
    let border = match app.ask_focus() {
        AskFocus::Deferred => Style::new().fg(theme.dim),
        AskFocus::Choosing | AskFocus::Writing | AskFocus::Noting | AskFocus::Clarifying => {
            Style::new().fg(theme.hot)
        }
    };
    let indent = " ".repeat(GUTTER);

    let plan = plan_title(ask, outer);
    let titled = plan.as_ref().is_some_and(|(_, heading)| *heading);
    let body = question_body(app, ask, (inner, titled), theme);
    // The frame's top and bottom rows and the blank row under it.
    let framing = 3;
    let fits = app.diffs_open() || body.len() + framing <= height;
    let body = match fits {
        true => body,
        false => body.cut(height.saturating_sub(framing - 1), inner, theme),
    };
    // The answer rows, counted from the frame's top border, past the blank
    // row that sets them off.
    let first = 1 + body.head.len() + body.call.rows.len() + body.consequences.len() + 1;
    let answers = first..first + body.answers.len().saturating_sub(1);

    let mut lines = vec![question_top(
        app,
        ask,
        plan.map(|(title, _)| title),
        outer,
        theme,
    )];
    lines.extend(body.whole().into_iter().map(|line| {
        // Measured as ratatui draws it: `Line::width` counts a control
        // character as a cell, which ratatui does not draw, so a row holding
        // one would be padded short and pull its border in.
        let used: usize = line
            .spans
            .iter()
            .map(|span| text::width(&span.content))
            .sum();
        let mut spans = vec![Span::raw(indent.clone()), Span::styled("│ ", border)];
        spans.extend(
            line.spans
                .into_iter()
                .map(|span| span.patch_style(line.style)),
        );
        spans.push(Span::raw(" ".repeat(inner.saturating_sub(used))));
        spans.push(Span::styled(" │", border));
        Line::from(spans)
    }));
    lines.push(Line::from(vec![
        Span::raw(indent),
        Span::styled(format!("└{}┘", "─".repeat(outer.saturating_sub(2))), border),
    ]));
    let framed = Some((u16::try_from(outer).unwrap_or(u16::MAX), lines.len()));
    // The row under the frame is where its shadow falls.
    if fits {
        lines.push(Line::from(""));
    }
    Question {
        lines,
        framed,
        answers,
    }
}

/// A permission prompt drawn as the transcript's last lines.
#[derive(Default)]
struct Question {
    lines: Vec<Line<'static>>,
    /// The frame's width and its rows from the top border to the bottom one,
    /// which is what casts the shadow; `None` when nothing is asked.
    framed: Option<(u16, usize)>,
    /// Which of `lines` the numbered answers take.
    answers: std::ops::Range<usize>,
}

/// What is inside a question's frame, in the parts a question too tall for
/// its pane is cut by.
struct QuestionBody {
    /// `to run <tool>`, wrapped: a tool's name is what is being approved, so
    /// it is read whole rather than cut at the frame.
    head: Vec<Line<'static>>,
    /// What would run: what the call does where the backend read it, or its
    /// target, and the arguments under it.
    call: crate::proposed::Call,
    /// Any consequence too long for its column, said whole, above the
    /// answers: said under them, a rule naming a long command pushed them
    /// off the pane the view follows the end of.
    consequences: Vec<Line<'static>>,
    /// The numbered answers, after a blank row.
    answers: Vec<Line<'static>>,
    /// What the answer under the cursor would look like, where the agent
    /// drew it, after a blank row: the first part given up to a short pane.
    preview: Vec<Line<'static>>,
    /// The notes and the answer being written, and the keys.
    rest: Vec<Line<'static>>,
}

impl QuestionBody {
    fn len(&self) -> usize {
        self.head.len()
            + self.call.rows.len()
            + self.answers.len()
            + self.consequences.len()
            + self.preview.len()
            + self.rest.len()
    }

    fn whole(self) -> Vec<Line<'static>> {
        let mut lines = self.head;
        lines.extend(self.call.rows);
        lines.extend(self.consequences);
        lines.extend(self.answers);
        lines.extend(self.preview);
        lines.extend(self.rest);
        lines
    }

    /// The body in `rows` rows where it can be: the call's last lines go,
    /// down to its first, which is kept with what is asked and every answer.
    /// Only Ctrl+T says a consequence again whole, and Ctrl+T draws the
    /// question uncut.
    fn cut(mut self, rows: usize, inner: usize, theme: &Theme) -> Self {
        let fixed = self.head.len() + self.answers.len() + self.rest.len() + 1;
        // A preview is what an answer would look like, and gives way first:
        // the answers it is about must stay on screen. Fewer than its head
        // and a row of it is no preview, and is not drawn.
        let room = rows.saturating_sub(fixed + self.call.rows.len().min(1));
        if self.preview.len() > room {
            match room {
                0..=2 => self.preview.clear(),
                room => {
                    self.preview.truncate(room - 1);
                    self.preview.push(
                        Line::from(text::truncate(PREVIEW_CUT, inner))
                            .style(Style::new().fg(theme.hot)),
                    );
                }
            }
        }
        let fixed = fixed + self.preview.len();
        let room = rows.saturating_sub(fixed);
        let kept = room.clamp(1, self.call.rows.len().max(1));
        // The lines of the call that are not drawn, which the operator reads
        // as how much more there is to see: not the blank rows between its
        // parts, and not a marker row, which is a count and not a line.
        let hidden = self.call.hidden_after(kept);
        self.call.rows.truncate(kept);
        let said = match hidden {
            0 => None,
            n => Some(crate::proposed::more_lines(n)),
        };
        if let Some(said) = said {
            self.call.rows.extend(
                text::wrap(&said, inner)
                    .into_iter()
                    .map(|line| Line::from(line).style(Style::new().fg(theme.hot))),
            );
        }
        self
    }
}

/// What is inside a question's frame, `inner` columns wide: what would run,
/// the numbered answers, any consequence too long for its column said whole,
/// the answer being written, and the keys.
///
/// A plan's question says nothing of the tool it runs, being titled `Plan`,
/// and leaves out the heading the plan opens with where it is `titled` by it.
fn question_body(
    app: &App,
    ask: &Ask,
    (inner, titled): (usize, bool),
    theme: &Theme,
) -> QuestionBody {
    let plain = Style::new().fg(theme.fg);

    let focus = app.ask_focus();
    let selected = app.ask_selected();
    let on_screen = app.question_on_screen();
    let several = on_screen.is_some_and(|(question, _)| question.multiple);
    let lay = || {
        let (tool, more) = capped(&ask.tool, TOOL_NAME_CHARS);
        let label = match more {
            0 => tool_label(tool),
            more => format!("{}… ({more} more characters)", tool_label(tool)),
        };
        let skill = ask
            .proposed
            .as_ref()
            .and_then(crate::proposed::Proposed::skill);
        let plan = ask
            .proposed
            .as_ref()
            .is_some_and(crate::proposed::Proposed::is_plan);
        let mut head = match (app.question_on_screen(), skill, plan) {
            (Some((question, _)), _, _) => put_question(question, inner, theme),
            (None, Some(skill), _) => question_head(USE_SKILL, &skill_label(skill), inner, plain),
            (None, None, true) => Vec::new(),
            (None, None, false) => question_head(TO_RUN, &label, inner, plain),
        };
        head.extend(question_reason(ask, inner, theme));
        let words: Vec<(Answer, String, String)> = app
            .ask_options()
            .into_iter()
            .map(|answer| {
                let (label, hint) = match (answer, on_screen) {
                    (Answer::Choose(at), Some((question, _))) => question
                        .options
                        .get(at)
                        .map(|choice| {
                            (
                                choice.label.clone(),
                                choice.description.clone().unwrap_or_default(),
                            )
                        })
                        .unwrap_or_default(),
                    (Answer::No, Some(_)) => (
                        crate::app::TALKED_OVER.to_owned(),
                        "the agent asks what to clarify".to_owned(),
                    ),
                    (
                        Answer::Once
                        | Answer::AlwaysTool
                        | Answer::AlwaysTarget
                        | Answer::No
                        | Answer::Choose(_),
                        _,
                    ) => option_words(answer, ask, app.diffs_open()),
                };
                (answer, label, hint)
            })
            .collect();
        // A consequence cut off at the edge of its column is said again
        // whole under Ctrl+T, for the operator who wants the exact rule a
        // standing answer keeps; the row already says what kind of rule it
        // is, and said again by default it was the whole command a second
        // time.
        let mut consequences = Vec::new();
        let spelled = app.diffs_open();
        for (at, (answer, label, hint)) in words.iter().enumerate().filter(|_| spelled) {
            // What an answer to a question means is drawn whole under it.
            if matches!(answer, Answer::Choose(_)) {
                continue;
            }
            let (_, whole) = option_row(at + 1, (label, hint), false, inner, theme);
            if !whole {
                if consequences.is_empty() {
                    consequences.push(Line::from(""));
                }
                consequences.extend(consequence_rows(
                    &format!("{}. {hint}", at + 1),
                    inner,
                    theme,
                ));
            }
        }
        (
            head,
            question_call(app, ask, (inner, titled), theme),
            words,
            consequences,
        )
    };
    let (head, call, answers, consequences) =
        app.with_question_laid((inner, app.diffs_open(), theme.name), lay, |laid| {
            let mut answers = vec![Line::from("")];
            for (at, (answer, label, hint)) in laid.words.iter().enumerate() {
                let lit =
                    matches!(focus, AskFocus::Choosing | AskFocus::Noting) && *answer == selected;
                match answer {
                    Answer::Choose(choice) => answers.extend(choice_rows(
                        at + 1,
                        (label, hint),
                        several.then(|| app.ticked(*choice)),
                        lit,
                        inner,
                        theme,
                    )),
                    Answer::Once | Answer::AlwaysTool | Answer::AlwaysTarget | Answer::No => {
                        answers.push(option_row(at + 1, (label, hint), lit, inner, theme).0);
                    }
                }
            }
            (
                laid.head.clone(),
                laid.call.clone(),
                answers,
                laid.consequences.clone(),
            )
        });
    let preview = match (selected, on_screen) {
        (Answer::Choose(at), Some((question, _))) => question
            .options
            .get(at)
            .and_then(|choice| choice_preview(at + 1, choice, (inner, app.diffs_open()), theme))
            .unwrap_or_default(),
        (
            Answer::Once
            | Answer::AlwaysTool
            | Answer::AlwaysTarget
            | Answer::No
            | Answer::Choose(_),
            _,
        ) => Vec::new(),
    };
    let mut rest = clarified_rows(app.clarifications(), (inner, app.diffs_open()), theme);
    if focus == AskFocus::Clarifying {
        rest.push(Line::from(""));
        rest.extend(typed_rows(
            CLARIFY_MARK,
            app.ask_clarify_written(),
            true,
            inner,
            Style::new().fg(theme.hot),
        ));
    }
    let noting = focus == AskFocus::Noting;
    if noting || !app.ask_notes().is_empty() {
        rest.push(Line::from(""));
        rest.extend(typed_rows(
            NOTES_MARK,
            app.ask_notes_written(),
            noting,
            inner,
            Style::new().fg(theme.hot),
        ));
    }
    if focus == AskFocus::Writing {
        rest.push(Line::from(""));
        rest.extend(written_answer(
            app.ask_draft_written(),
            on_screen.is_some(),
            inner,
            theme,
        ));
    }
    rest.push(Line::from(""));
    let keys = match on_screen {
        Some(_) => question_keys(
            focus,
            app.ask_options().len(),
            several,
            told(app.clarifications()),
        ),
        None => ask_keys(focus, app.ask_options().len()),
    };
    rest.extend(key_rows(&keys, inner, theme));
    QuestionBody {
        head,
        call,
        answers,
        consequences,
        preview,
        rest,
    }
}

/// How many rows of an answer's preview a question shows until Ctrl+T: enough
/// for a snippet or a sketch of a layout, and few enough that the answers stay
/// on a short pane.
const PREVIEW_ROWS: usize = 12;

/// The row saying a preview goes on past what is shown.
const PREVIEW_CUT: &str = "… the rest of the preview · Ctrl+T shows it";

/// What the notes being written open with.
const NOTES_MARK: &str = "Notes: ";

/// What a question about the question being written opens with.
const CLARIFY_MARK: &str = "Ask: ";

/// What a question the operator asked about the question opens with.
const CLARIFIED_MARK: &str = "You asked: ";

/// How many rows of what the operator was told about the question it shows
/// until Ctrl+T: enough to read an answer by, and few enough that the
/// answers stay on a short pane.
const CLARIFIED_ROWS: usize = 8;

/// What the frame says while what was asked about the question is still to
/// be answered.
const CLARIFYING_NOW: &str = "Asking beside the conversation…";

/// The row saying what the operator was told goes on past what is shown.
const CLARIFIED_CUT: &str = "… the rest of the answer · Ctrl+T shows it";

/// What the operator asked about the question on screen and was told, each
/// after a blank row: what they asked dim behind [`CLARIFIED_MARK`], then
/// the answer in the body's colour — its first [`CLARIFIED_ROWS`] rows, or
/// all of it where `open` — or that it is still coming, or why it did not.
fn clarified_rows(
    asked: &[crate::app::Clarification],
    (inner, open): (usize, bool),
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    for clarification in asked {
        rows.push(Line::from(""));
        rows.extend(agent_words(
            &format!("{CLARIFIED_MARK}{}", clarification.words),
            inner,
            Style::new().fg(theme.dim),
        ));
        let mut told = match &clarification.answer {
            Some(niobe_core::event::SideAnswer::Said(said)) => {
                agent_words(said, inner, Style::new().fg(theme.fg))
            }
            Some(niobe_core::event::SideAnswer::Unanswered(why)) => {
                agent_words(why, inner, Style::new().fg(theme.del))
            }
            None => agent_words(CLARIFYING_NOW, inner, Style::new().fg(theme.dim)),
        };
        if !open && told.len() > CLARIFIED_ROWS {
            told.truncate(CLARIFIED_ROWS);
            told.push(
                Line::from(text::truncate(CLARIFIED_CUT, inner)).style(Style::new().fg(theme.hot)),
            );
        }
        rows.extend(told);
    }
    rows
}

/// Whether anything asked about the question was answered, which is what
/// asking it again has to hand the agent.
fn told(asked: &[crate::app::Clarification]) -> bool {
    asked.iter().any(|clarification| {
        matches!(
            clarification.answer,
            Some(niobe_core::event::SideAnswer::Said(_))
        )
    })
}

/// The preview the agent drew of the answer numbered `number`, `inner`
/// columns wide and line for line as written, after a blank row and a dim
/// head naming the answer: its first [`PREVIEW_ROWS`] rows and a row saying
/// there are more, or all of it where `open`. `None` where it drew none.
fn choice_preview(
    number: usize,
    choice: &niobe_core::Choice,
    (inner, open): (usize, bool),
    theme: &Theme,
) -> Option<Vec<Line<'static>>> {
    let drawn = choice.preview.as_deref()?;
    let mut rows = vec![Line::from("")];
    rows.extend(agent_words(
        &format!("Preview of {number}. {}", choice.label),
        inner,
        Style::new().fg(theme.dim),
    ));
    let mut preview = agent_markdown(
        drawn,
        (inner, crate::markdown::render_as_written),
        theme,
        Style::new(),
    );
    if !open && preview.len() > PREVIEW_ROWS {
        preview.truncate(PREVIEW_ROWS);
        preview
            .push(Line::from(text::truncate(PREVIEW_CUT, inner)).style(Style::new().fg(theme.hot)));
    }
    rows.extend(preview);
    Some(rows)
}

/// A consequence said again whole, `inner` columns wide — but for one that
/// wraps to more rows than a proposed change is laid out to, which is drawn
/// that far with a row saying the rest is not. A standing answer about
/// a command names the command, and a command can carry a whole file in a
/// heredoc: laid out whole, it was laid out again with every tick.
fn consequence_rows(said: &str, inner: usize, theme: &Theme) -> Vec<Line<'static>> {
    let dim = Style::new().fg(theme.dim);
    let mut rows: Vec<Line<'static>> =
        text::wrap_exact_first(said, inner, crate::hunks::OPEN_ROWS + 2)
            .into_iter()
            .map(|wrapped| Line::from(wrapped).style(dim))
            .collect();
    if rows.len() > crate::hunks::OPEN_ROWS + 1 {
        rows.truncate(crate::hunks::OPEN_ROWS);
        rows.extend(
            text::wrap(
                &format!(
                    "▴ the first {} rows are shown · the rest is not drawn",
                    crate::hunks::OPEN_ROWS
                ),
                inner,
            )
            .into_iter()
            .map(|wrapped| Line::from(wrapped).style(dim)),
        );
    }
    rows
}

/// What would run, `inner` columns wide: what the call does where the
/// backend read that out of its arguments, and otherwise its target and its
/// arguments, an argument to a row. Ctrl+T draws the arguments as they are
/// sent instead of by key, and under what the call does, since they are what
/// is approved — but under questions put to the operator, which are drawn
/// from them whole and approved by the answer chosen.
fn question_call(
    app: &App,
    ask: &Ask,
    (inner, titled): (usize, bool),
    theme: &Theme,
) -> crate::proposed::Call {
    let open = app.diffs_open();
    let proposed = ask
        .proposed
        .as_ref()
        .and_then(|proposed| proposed.call(&ask.input, (inner, open), titled, theme));
    if let Some(mut call) = proposed {
        // Questions are drawn whole from their arguments, and what is
        // approved is the operator's answer, not the JSON they came in.
        let asks = ask
            .proposed
            .as_ref()
            .is_some_and(|proposed| proposed.questions().is_some());
        if open && !asks {
            call.rows.push(Line::from(""));
            call.rows.extend(sent_rows(&ask.input, inner, theme));
        }
        return call;
    }
    let Some(target) = &ask.target else {
        return match open {
            false => by_key(&ask.input, inner, theme)
                .unwrap_or_else(|| bold_rows(&ask.input, inner, open, theme)),
            true => bold_rows(&ask.input, inner, open, theme),
        };
    };
    let mut call = bold_rows(target, inner, open, theme);
    let under = match open {
        true => sent_rows(&ask.input, inner, theme),
        false => {
            // The key that holds the target is the target, drawn above: said
            // again by key it would be the same text under another name.
            let fields = crate::arguments::fields_without(&ask.input, |_, value| {
                value.as_str() == Some(target.as_str())
            });
            match fields {
                Some(fields) => {
                    let (laid, hidden, marker_rows) = crate::arguments::rows(&fields, inner, theme);
                    if hidden > 0 {
                        // After the blank row that sets them off.
                        call.markers.push((
                            call.rows.len() + 1 + laid.len() - marker_rows,
                            marker_rows,
                            hidden,
                        ));
                    }
                    laid
                }
                None => Vec::new(),
            }
        }
    };
    if !under.is_empty() {
        call.rows.push(Line::from(""));
        call.rows.extend(under);
    }
    call
}

/// A call's arguments by key, `inner` columns wide, with the rows that say
/// how many were left out marked as such, or `None` where the input is not a
/// JSON object with a field to draw.
fn by_key(input: &str, inner: usize, theme: &Theme) -> Option<crate::proposed::Call> {
    let fields = crate::arguments::fields_without(input, |_, _| false)?;
    let (rows, hidden, marker_rows) = crate::arguments::rows(&fields, inner, theme);
    if rows.is_empty() {
        return None;
    }
    let markers = match hidden {
        0 => Vec::new(),
        _ => vec![(rows.len().saturating_sub(marker_rows), marker_rows, hidden)],
    };
    Some(crate::proposed::Call { rows, markers })
}

/// The most rows of the arguments as sent that are drawn behind Ctrl+T: they
/// can be the whole of a file, and a row of them is drawn with every tick.
const SENT_ROWS: usize = 2_000;

/// The arguments as the backend sent them, `inner` columns wide, character for
/// character, and — past [`SENT_ROWS`] rows of them — how many characters are
/// not drawn.
fn sent_rows(input: &str, inner: usize, theme: &Theme) -> Vec<Line<'static>> {
    let dim = Style::new().fg(theme.dim);
    let room = inner.max(1).saturating_mul(SENT_ROWS);
    let cut = input.char_indices().nth(room).map(|(at, _)| at);
    let shown = &input[..cut.unwrap_or(input.len())];
    let mut rows: Vec<Line<'static>> = text::wrap_exact(shown, inner)
        .into_iter()
        .map(|wrapped| Line::from(wrapped).style(dim))
        .collect();
    if let Some(cut) = cut {
        let rest = input[cut..].chars().count();
        rows.push(
            Line::from(format!("… {rest} more characters as sent are not drawn"))
                .style(Style::new().fg(theme.hot)),
        );
    }
    rows
}

/// `said` wrapped to `inner` columns exactly as written, in bold: its first
/// [`crate::proposed::BRIEF_ROWS`] rows and a row counting the rest until the
/// diffs are `open`, and then — past [`SENT_ROWS`] rows of it — how many
/// characters are not drawn.
///
/// No more of it is wrapped than [`SENT_ROWS`] rows could show, and the rest
/// is counted by its characters: a target can be megabytes, and wrapped whole
/// it was wrapped again with every question laid out.
fn bold_rows(said: &str, inner: usize, open: bool, theme: &Theme) -> crate::proposed::Call {
    use crate::proposed::{BRIEF_ROWS, Call, more_lines};

    let bold = Style::new().fg(theme.fg).bold();
    let room = inner.max(1).saturating_mul(SENT_ROWS);
    let cut = said.char_indices().nth(room).map(|(at, _)| at);
    let shown = &said[..cut.unwrap_or(said.len())];
    let rest = cut.map_or(0, |cut| said[cut..].chars().count());
    if !open {
        let rows = text::wrap_exact_rows(shown, inner).saturating_add(rest.div_ceil(inner.max(1)));
        if rows <= BRIEF_ROWS + 1 {
            return Call::of(
                text::wrap_exact(shown, inner)
                    .into_iter()
                    .map(|wrapped| Line::from(wrapped).style(bold))
                    .collect(),
            );
        }
        let mut laid: Vec<Line<'static>> = text::wrap_exact_first(shown, inner, BRIEF_ROWS)
            .into_iter()
            .map(|wrapped| Line::from(wrapped).style(bold))
            .collect();
        let hidden = rows - laid.len();
        let marker: Vec<Line<'static>> = text::wrap(&more_lines(hidden), inner)
            .into_iter()
            .map(|wrapped| Line::from(wrapped).style(Style::new().fg(theme.hot)))
            .collect();
        let markers = vec![(laid.len(), marker.len(), hidden)];
        laid.extend(marker);
        return Call {
            rows: laid,
            markers,
        };
    }
    let mut rows: Vec<Line<'static>> = text::wrap_exact(shown, inner)
        .into_iter()
        .map(|wrapped| Line::from(wrapped).style(bold))
        .collect();
    if rest > 0 {
        rows.push(
            Line::from(format!("… {rest} more characters are not drawn"))
                .style(Style::new().fg(theme.hot)),
        );
    }
    Call::of(rows)
}

/// Why the backend asked, where it said, wrapped to `inner` columns under
/// what is asked. A command it could not check reads as routine without it.
fn question_reason(ask: &Ask, inner: usize, theme: &Theme) -> Vec<Line<'static>> {
    const BECAUSE: &str = "asked because: ";
    let Some(reason) = ask.reason.as_deref().filter(|said| !said.trim().is_empty()) else {
        return Vec::new();
    };
    // Why the CLI asked says nothing of what would run, and is drawn whole
    // above the call: past a few screens of it the rest is counted instead.
    let (reason, more) = capped(reason, REASON_CHARS);
    let reason = match more {
        0 => reason.to_owned(),
        more => format!("{reason}… ({more} more characters)"),
    };
    text::wrap_words_exact(&format!("{BECAUSE}{reason}"), inner)
        .into_iter()
        .map(|row| Line::from(row).style(Style::new().fg(theme.fg).italic()))
        .collect()
}

/// The most characters of a question's reason drawn.
const REASON_CHARS: usize = 4_096;

/// The most characters of a tool's name drawn: no tool is named in more,
/// and one that is says how many characters more it has.
pub(crate) const TOOL_NAME_CHARS: usize = 256;

/// `said` up to its first `most` characters, and how many characters follow.
fn capped(said: &str, most: usize) -> (&str, usize) {
    match said.char_indices().nth(most) {
        Some((at, _)) => (&said[..at], said[at..].chars().count()),
        None => (said, 0),
    }
}

/// What a question asks leave for, said before the tool it would run.
const TO_RUN: &str = "to run ";

/// What a question about a skill asks leave for, said before the skill: the
/// skill is what the operator is deciding on, and `Skill` is only the tool
/// the backend uses one with.
const USE_SKILL: &str = "to use skill ";

/// `to run <tool>`, or `to use skill <name>`, wrapped to `inner` columns, the
/// name in bold on every row it takes.
fn question_head(
    lead: &'static str,
    label: &str,
    inner: usize,
    plain: Style,
) -> Vec<Line<'static>> {
    text::wrap_exact(&format!("{lead}{label}"), inner)
        .into_iter()
        .enumerate()
        .map(|(at, row)| match (at, row.strip_prefix(lead)) {
            (0, Some(name)) => Line::from(vec![
                Span::styled(lead, plain),
                Span::styled(name.to_owned(), plain.bold()),
            ]),
            _ => Line::from(Span::styled(row, plain.bold())),
        })
        .collect()
}

/// A skill's name as a question says it: no longer than a tool's name is
/// drawn, and saying how much more there is where it is longer.
fn skill_label(skill: &str) -> String {
    match capped(skill, TOOL_NAME_CHARS) {
        (name, 0) => name.to_owned(),
        (name, more) => format!("{name}… ({more} more characters)"),
    }
}

/// `┌ ? claude asks ──── blocks turn 3 ┐`: who is asking at the left, in the
/// title colour — a sub-agent by the name its calls' rows give it — and what
/// is waiting on the answer at the right, dimmed.
///
/// A frame putting the agent's questions to the operator is titled by the
/// question on screen instead — `┌ Deploy · question 1 of 2 ──┐` — since that
/// is what the operator reads first; the turn it holds up is left unsaid, and
/// a sub-agent that asks is named at the right. A plan's frame is titled the
/// same way, by its `plan` title (see [`plan_title`]), never by the tool the
/// backend ends planning with.
fn question_top(
    app: &App,
    ask: &Ask,
    plan: Option<String>,
    outer: usize,
    theme: &Theme,
) -> Line<'static> {
    let border = Style::new().fg(theme.hot);
    let waiting = match app.asks_waiting() {
        0 => None,
        n => Some(format!("{n} more waiting")),
    };
    let place = plan.or_else(|| {
        app.question_on_screen().and_then(|(question, step)| {
            question_place(question, step, ask.questions().map_or(1, <[_]>::len))
        })
    });
    let (title, aside) = match place {
        Some(place) => {
            let asker = ask
                .agent
                .as_ref()
                .map(|_| format!("{} asks", app.asker(ask)));
            (place, [asker, waiting])
        }
        None => {
            let blocks = match ask.turn {
                0 => "blocks this turn".to_owned(),
                turn => format!("blocks turn {turn}"),
            };
            (
                format!("? {} asks", app.asker(ask)),
                [Some(blocks), waiting],
            )
        }
    };
    let aside = aside.into_iter().flatten().collect::<Vec<_>>().join(" · ");
    let title = format!(" {title} ");
    let aside = match aside.is_empty() {
        true => aside,
        false => format!(" {aside} "),
    };
    let room = outer.saturating_sub(2);
    let title = text::truncate(&title, room);
    let aside = text::truncate(&aside, room.saturating_sub(text::width(&title) + 1));
    let rule = room.saturating_sub(text::width(&title) + text::width(&aside) + 1);
    Line::from(vec![
        Span::raw(" ".repeat(GUTTER)),
        Span::styled("┌─", border),
        Span::styled(title, Style::new().fg(theme.title).bold()),
        Span::styled("─".repeat(rule), border),
        Span::styled(aside, Style::new().fg(theme.dim)),
        Span::styled("┐", border),
    ])
}

/// What titles the frame of a plan's question `outer` columns wide: `Plan · `
/// and the heading the plan opens with where the border holds the two whole
/// beside a cell of its rule, and `Plan` otherwise — and whether the heading
/// is in it, which the body then leaves out. `None` for a call that is no
/// plan.
///
/// A heading the border cannot hold is never cut there: a plan is approved as
/// written, so the heading stays in the body, every word of it drawn.
fn plan_title(ask: &Ask, outer: usize) -> Option<(String, bool)> {
    let proposed = ask
        .proposed
        .as_ref()
        .filter(|proposed| proposed.is_plan())?;
    let room = outer.saturating_sub(2);
    let titled = proposed
        .plan_heading()
        .map(|(heading, _)| format!("{PLAN} · {}", text::controls_shown(heading)))
        .filter(|title| text::width(title) + 3 <= room);
    Some(match titled {
        Some(title) => (title, true),
        None => (PLAN.to_owned(), false),
    })
}

/// What a plan's question is titled by.
const PLAN: &str = "Plan";

/// What titles the frame of question `step` of `of`: the word it is filed
/// under and how far through them it is — or neither, for the one question
/// filed under nothing, whose frame says who asks instead.
fn question_place(question: &niobe_core::Question, step: usize, of: usize) -> Option<String> {
    let filed = question
        .header
        .as_deref()
        .map(|header| text::controls_shown(header.trim()).into_owned());
    match (filed, of) {
        (Some(header), 1) => Some(header),
        (Some(header), of) => Some(format!("{header} · question {} of {of}", step + 1)),
        (None, 1) => None,
        (None, of) => Some(format!("question {} of {of}", step + 1)),
    }
}

/// The most of an answer's hint its row reads: more bytes than any row has
/// cells, even with every character four bytes long.
const HINT_BYTES: usize = 4 * 1024;

/// One numbered answer: the selection mark, the number, what the answer is
/// and, at the right, what choosing it does — with whether the consequence
/// fitted whole.
///
/// The label is kept whole before the consequence is, because it is what the
/// operator is choosing; the consequence takes what is left.
///
/// The selected row is inverted whole — mark, number, label and consequence —
/// so the selection is a solid bar, and it carries the `▶` besides, which is
/// what makes it legible without colour.
fn option_row(
    number: usize,
    (label, hint): (&str, &str),
    lit: bool,
    width: usize,
    theme: &Theme,
) -> (Line<'static>, bool) {
    let lead = format!("{} {number}. ", if lit { "▶" } else { " " });
    let rest = width.saturating_sub(text::width(&lead));
    let label = text::truncate(label, rest);
    let hint_room = rest.saturating_sub(text::width(&label) + 2);
    // A hint holding a control character is drawn with each shown by its
    // glyph, and a tab or a line break turned into a space or a `↵`, which is
    // not the rule as it is kept, so it is said again whole below however
    // short it is.
    //
    // Read no further than a row could show: a hint past [`HINT_BYTES`] is
    // wider than any row, so it is not whole either, and a rule naming a
    // command that carries a file was read whole with every tick.
    let long = hint.len() > HINT_BYTES;
    let read = match long {
        true => hint
            .char_indices()
            .map(|(at, _)| at)
            .take_while(|at| *at <= HINT_BYTES)
            .last()
            .unwrap_or_default(),
        false => hint.len(),
    };
    let hint = &hint[..read];
    let altered = long || hint.contains(char::is_control);
    let hint = text::controls_shown_in_rows(hint);
    let whole = text::width(&hint) <= hint_room && !altered;
    let hint = text::truncate(&hint, hint_room);
    let gap = rest.saturating_sub(text::width(&label) + text::width(&hint));

    let (base, dim) = match lit {
        true => {
            let bar = Style::new().bg(theme.title).fg(theme.pane_bg).bold();
            (bar, bar)
        }
        false => (Style::new().fg(theme.fg), Style::new().fg(theme.dim)),
    };
    let row = Line::from(vec![
        Span::styled(lead, base),
        Span::styled(label, base),
        Span::styled(" ".repeat(gap), base),
        Span::styled(hint, dim),
    ]);
    (row, whole)
}

/// What an answer is called, and what choosing it does.
///
/// Both are Niobe's own words, not the agent's: the backend offers no answers
/// of its own for a permission prompt. So the consequences say what Niobe
/// does — `niobe saves …` for a standing answer — or what happens to the call,
/// and never what the agent will say or think about it.
///
/// A tool whose name the transcript shows in other words — an MCP tool, as
/// `Notion·create-pages` — has its standing answer said in those words, as
/// what is kept and where, since the label already names the tool. The rule
/// as it is written into the config is shown where `spelled` asks for it,
/// which Ctrl+T does: it is for the operator who wants the exact text.
fn option_words(answer: Answer, ask: &Ask, spelled: bool) -> (String, String) {
    let plan = ask
        .proposed
        .as_ref()
        .is_some_and(|proposed| proposed.is_plan());
    match (answer, plan) {
        (Answer::Once, true) => (
            "Go ahead with the plan".to_owned(),
            "the agent stops planning".to_owned(),
        ),
        (Answer::No, true) => (
            "Keep planning".to_owned(),
            "Tab says what to change".to_owned(),
        ),
        (answer, _) => answer_words(answer, ask, spelled),
    }
}

/// What an answer to any call but a plan is called, and what choosing it does.
/// A call that uses a skill names the skill, which is what its standing
/// answer about the target allows, and says what the one about the tool
/// allows: every skill.
fn answer_words(answer: Answer, ask: &Ask, spelled: bool) -> (String, String) {
    let skill = ask
        .proposed
        .as_ref()
        .and_then(crate::proposed::Proposed::skill);
    match answer {
        Answer::Once => ("Allow once".to_owned(), "this call only".to_owned()),
        Answer::AlwaysTool => (
            match skill {
                Some(_) => "Always allow every skill".to_owned(),
                None => format!("Always allow {}", tool_label(&ask.tool)),
            },
            ask.tool_rule()
                .map(|rule| match spelled || tool_label(&ask.tool) == ask.tool {
                    true => format!("niobe saves {rule}"),
                    false => "saved in this repo's config".to_owned(),
                })
                .unwrap_or_default(),
        ),
        Answer::AlwaysTarget => (
            match skill {
                Some(skill) => format!("Always allow skill {}", skill_label(skill)),
                None => "Always allow this target".to_owned(),
            },
            ask.target_rule()
                .map(|rule| format!("niobe saves {rule}"))
                .unwrap_or_default(),
        ),
        Answer::No => ("Deny".to_owned(), "the call does not run".to_owned()),
        // Offered only by a question, which says what its own answers are.
        Answer::Choose(_) => (String::new(), String::new()),
    }
}

/// What an answer being written opens with, before its first line.
const ANSWER_MARK: &str = "› ";

/// `words` someone is writing, `width` columns wide in `style`, after `mark`,
/// with the cursor drawn where it stands where `cursor`: each line they broke wrapped on
/// its own, under the first's text rather than under the mark, so the words
/// read as one block.
fn typed_rows(
    mark: &str,
    words: &crate::written::Written,
    cursor: bool,
    width: usize,
    style: Style,
) -> Vec<Line<'static>> {
    let indent = " ".repeat(text::width(mark));
    let room = width.saturating_sub(indent.len()).max(1);
    let (before, after) = words.as_str().split_at(words.cursor());
    let typed = match cursor {
        true => format!("{before}▏{after}"),
        false => words.as_str().to_owned(),
    };
    let mut lines = Vec::new();
    for (at, line) in typed.split('\n').enumerate() {
        for (row, wrapped) in text::wrap(line, room).into_iter().enumerate() {
            let lead = match (at, row) {
                (0, 0) => mark,
                _ => indent.as_str(),
            };
            lines.push(Line::from(format!("{lead}{wrapped}")).style(style));
        }
    }
    lines
}

/// The answer being written in place of the numbered ones, wrapped, with its
/// cursor — and, written in place of leave to run a call, a line
/// saying that the call is refused with it. Written at a question, it is
/// plainly the answer, and a line saying so only stood between the operator
/// and what they were writing.
fn written_answer(
    draft: &crate::written::Written,
    question: bool,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = typed_rows(ANSWER_MARK, draft, true, width, Style::new().fg(theme.hot));
    if !question {
        lines.extend(
            text::wrap(
                "Sent with a refusal: the call does not run, and the agent is given these words.",
                width,
            )
            .into_iter()
            .map(|wrapped| Line::from(wrapped).style(Style::new().fg(theme.dim).italic())),
        );
    }
    lines
}

/// The most characters of the agent's own words a question is drawn with —
/// its text, an answer's name or what an answer means — each past this
/// counted rather than drawn.
const QUESTION_CHARS: usize = 4_096;

/// `said` wrapped as words to `width` columns, at most [`QUESTION_CHARS`]
/// of it and the rest counted, in `style`.
fn agent_words(said: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let (shown, more) = capped(said.trim(), QUESTION_CHARS);
    let said = match more {
        0 => shown.to_owned(),
        more => format!("{shown}… ({more} more characters)"),
    };
    // A control is shown by its glyph rather than handed to the terminal,
    // and a line break is still one.
    text::wrap(&text::controls_shown_in_rows(&said), width)
        .into_iter()
        .map(|row| Line::from(row).style(style))
        .collect()
}

/// How the agent's markdown is drawn: [`crate::markdown::render`], or
/// [`crate::markdown::render_as_written`] where its lines are laid out by
/// hand.
type MarkdownDrawn = fn(&str, usize, &Theme) -> Vec<Line<'static>>;

/// `said`, the agent's markdown, drawn by `drawn` `width` columns wide, at
/// most [`QUESTION_CHARS`] of it and a row counting the rest, with `style`
/// laid over what is drawn in the body colour — code and links keep theirs
/// — but as words, wrapped, with `style` over every one, where markdown would
/// draw some of them as nothing or they hold a control, as a plan is: the
/// operator answers every word of it.
fn agent_markdown(
    said: &str,
    (width, drawn): (usize, MarkdownDrawn),
    theme: &Theme,
    style: Style,
) -> Vec<Line<'static>> {
    let (shown, more) = capped(said.trim(), QUESTION_CHARS);
    let hidden = crate::markdown::hides_text(shown)
        || matches!(
            text::controls_shown_in_rows(shown),
            std::borrow::Cow::Owned(_)
        );
    if hidden {
        return agent_words(said, width, style);
    }
    let plain = |span: &Span<'_>| span.style.fg.is_none_or(|fg| fg == theme.fg);
    let mut rows: Vec<Line<'static>> = drawn(shown, width, theme)
        .into_iter()
        .map(|line| {
            let spans = line
                .spans
                .into_iter()
                .map(|span| match plain(&span) {
                    true => span.patch_style(style),
                    false => span,
                })
                .collect::<Vec<_>>();
            Line::from(spans).style(line.style)
        })
        .collect();
    if more > 0 {
        rows.extend(agent_words(
            &format!("… ({more} more characters)"),
            width,
            Style::new().fg(theme.dim),
        ));
    }
    rows
}

/// The question on screen of those a call puts to the operator, `inner`
/// columns wide, in place of the tool it runs: what is asked, drawn as the
/// markdown the agent wrote it in — the word it is filed under and how far
/// through them it is being the frame's title. How the call's arguments were
/// sent is still behind Ctrl+T.
fn put_question(
    question: &niobe_core::Question,
    inner: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut rows = agent_markdown(
        &question.text,
        (inner, crate::markdown::render),
        theme,
        Style::new(),
    );
    if question.options.is_empty() {
        rows.extend(agent_words(
            "It offers no answers to choose from: Tab writes yours.",
            inner,
            Style::new().fg(theme.dim).italic(),
        ));
    }
    rows
}

/// One answer a question offers, numbered `number`: its name on the row,
/// with a tick box where `ticked` says whether it is ticked, and what it
/// means under the name, dimmed, drawn as the agent's markdown with its
/// lines as written and its code in the code's colours. The selected
/// answer's row is a solid bar with the `▶` beside it, as every other
/// answer's is.
fn choice_rows(
    number: usize,
    (label, means): (&str, &str),
    ticked: Option<bool>,
    lit: bool,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let lead = format!("{} {number}. ", if lit { "▶" } else { " " });
    let boxed = match ticked {
        Some(true) => "[x] ",
        Some(false) => "[ ] ",
        None => "",
    };
    let under = text::width(&lead) + text::width(boxed);
    let room = width.saturating_sub(under).max(1);
    let base = match lit {
        true => Style::new().bg(theme.title).fg(theme.pane_bg).bold(),
        false => Style::new().fg(theme.fg),
    };
    let named = agent_words(label, room, base);
    let mut rows = Vec::new();
    for (at, line) in named.into_iter().enumerate() {
        let used = under + line.width();
        let mut spans = match at {
            0 => vec![
                Span::styled(lead.clone(), base),
                Span::styled(boxed.to_owned(), base),
            ],
            _ => vec![Span::styled(" ".repeat(under), base)],
        };
        spans.extend(line.spans.into_iter().map(|span| span.patch_style(base)));
        if lit {
            spans.push(Span::styled(" ".repeat(width.saturating_sub(used)), base));
        }
        rows.push(Line::from(spans));
    }
    if rows.is_empty() {
        rows.push(Line::from(vec![
            Span::styled(lead, base),
            Span::styled(boxed.to_owned(), base),
        ]));
    }
    let indent = " ".repeat(under);
    rows.extend(
        agent_markdown(
            means,
            (room, crate::markdown::render_as_written),
            theme,
            Style::new().fg(theme.dim),
        )
        .into_iter()
        .map(|line| {
            let mut spans = vec![Span::raw(indent.clone())];
            spans.extend(line.spans);
            Line::from(spans).style(line.style)
        }),
    );
    rows
}

/// The keys that work at a question a call puts to the operator, for the
/// state it is in: Space ticks where it takes several answers, `n` writes
/// notes where it offers answers to choose, `?` asks about it, and `r` has
/// it asked again once something asked about it was `told`.
fn question_keys(
    focus: AskFocus,
    options: usize,
    several: bool,
    told: bool,
) -> Vec<(String, &'static str)> {
    match focus {
        AskFocus::Choosing => {
            let mut keys = vec![("↑↓".to_owned(), "move"), (format!("1-{options}"), "jump")];
            if several {
                keys.push(("Space".to_owned(), "tick"));
            }
            keys.extend([
                ("Enter".to_owned(), "answer"),
                ("Tab".to_owned(), "write your own"),
            ]);
            // Every question offers Chat about this; one that offers more
            // has answers to write notes on.
            if options > 1 {
                keys.push(("n".to_owned(), "notes"));
            }
            keys.push(("?".to_owned(), "ask about it"));
            if told {
                keys.push(("r".to_owned(), "ask again"));
            }
            keys.push(("Esc".to_owned(), "decide later"));
            keys
        }
        AskFocus::Clarifying => vec![
            ("Enter".to_owned(), "ask, billed as a side question"),
            ("Ctrl+J".to_owned(), "new line"),
            ("Esc".to_owned(), "back to the options"),
        ],
        AskFocus::Noting => vec![
            ("Enter".to_owned(), "answer"),
            ("Ctrl+J".to_owned(), "new line"),
            ("Esc".to_owned(), "back to the options"),
        ],
        AskFocus::Writing | AskFocus::Deferred => ask_keys(focus, options),
    }
}

/// The keys that work at a question, as (key, what it does), for the state it
/// is in.
fn ask_keys(focus: AskFocus, options: usize) -> Vec<(String, &'static str)> {
    match focus {
        AskFocus::Choosing => vec![
            ("↑↓".to_owned(), "move"),
            (format!("1-{options}"), "jump"),
            ("Enter".to_owned(), "confirm"),
            ("Tab".to_owned(), "type your own"),
            ("Esc".to_owned(), "decide later"),
        ],
        // Notes and questions about the question are written only at a
        // question, whose keys say so.
        AskFocus::Writing | AskFocus::Noting | AskFocus::Clarifying => vec![
            ("Enter".to_owned(), "send"),
            ("Ctrl+J".to_owned(), "new line"),
            ("Esc".to_owned(), "back to the options"),
        ],
        AskFocus::Deferred => vec![
            (String::new(), "put aside · the turn waits on your answer"),
            ("Esc".to_owned(), "back to this question"),
        ],
    }
}

/// Key hints on as many rows as the width needs, each key accented and bold,
/// broken between hints rather than inside one.
fn key_rows(keys: &[(String, &str)], width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let key_style = Style::new().fg(theme.hot).bold();
    let word_style = Style::new().fg(theme.dim);
    let mut rows: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut used = 0;
    for (key, does) in keys {
        let cells = match key.is_empty() {
            true => text::width(does),
            false => text::width(key) + 1 + text::width(does),
        };
        let sep = if used == 0 { 0 } else { 3 };
        if used > 0 && used + sep + cells > width {
            rows.push(Vec::new());
            used = 0;
        }
        let Some(row) = rows.last_mut() else {
            break;
        };
        if used > 0 {
            row.push(Span::styled(" · ", word_style));
            used += 3;
        }
        if !key.is_empty() {
            row.push(Span::styled(key.clone(), key_style));
            row.push(Span::raw(" "));
        }
        row.push(Span::styled((*does).to_owned(), word_style));
        used += cells;
    }
    rows.into_iter().map(Line::from).collect()
}

/// One transcript entry, wrapped to the pane: a head line and its body, or a
/// reply or notice with its glyph beside its first line, or a prompt in its
/// bubble.
fn entry_lines(
    entry: &Entry,
    width: usize,
    detail: Detail,
    theme: &Theme,
    commands: &[SlashCommand],
) -> Vec<Line<'static>> {
    if !entry.calls.is_empty() {
        return crate::calls::lines(entry, width, detail, theme);
    }
    match &entry.kind {
        // The end of a turn is where the next prompt starts, and the prompt's
        // bubble already says so: see [`order`].
        EntryKind::Turn(_) => return Vec::new(),
        EntryKind::Compacted(row) => return crate::compaction::compacted(row, width, theme),
        EntryKind::SubAgent => return crate::calls::said(entry, width, detail, theme),
        EntryKind::Background | EntryKind::AgentEnded => {
            return quiet_lines(entry, width, detail, theme);
        }
        EntryKind::User => {
            let words = body_lines(entry, crate::bubble::room(width), detail, theme, commands);
            return crate::bubble::lines(
                &entry.head,
                words,
                &entry.meta,
                (&entry.pictures, detail.pictures),
                width,
                theme,
            );
        }
        EntryKind::Agent
        | EntryKind::Narration
        | EntryKind::Tool
        | EntryKind::Failure
        | EntryKind::Notice => {}
    }
    let colour = match entry.queued {
        true => theme.dim,
        false => entry.kind.colour(theme),
    };
    let body_width = width.saturating_sub(GUTTER);
    // What an agent says of its work is drawn as its reply is, under its
    // own mark and in a voice of its own, and names no one but the sub-agent
    // whose thinking it is: see [`narration_lines`].
    if matches!(entry.kind, EntryKind::Agent | EntryKind::Narration)
        || entry.kind == EntryKind::Notice && entry.head.is_empty()
    {
        return reply_lines(entry, body_width, detail, theme, commands);
    }

    let mut head = vec![
        Span::styled(
            format!("{} ", entry.kind.glyph()),
            Style::new().fg(colour).bold(),
        ),
        Span::styled(entry.head.clone(), Style::new().fg(colour).bold()),
    ];
    let room = body_width.saturating_sub(text::width(&entry.head) + 2);
    // Anything else of an agent's — a refusal of its call — says the agent's
    // tag the way its calls' rows do.
    let agent = entry
        .agent
        .as_ref()
        .map(|agent| crate::calls::agent_tag(agent, &entry.meta, room))
        .filter(|tag| !tag.is_empty());
    if agent.is_some() || !entry.meta.is_empty() {
        head.push(Span::raw("  "));
    }
    let room = match agent {
        Some(tag) => {
            let left = room.saturating_sub(text::width(&tag));
            head.push(Span::styled(tag, Style::new().fg(theme.agent)));
            left
        }
        None => room,
    };
    if !entry.meta.is_empty() {
        head.push(Span::styled(
            text::truncate(&entry.meta, room),
            Style::new().fg(theme.dim),
        ));
    }

    let mut lines = vec![Line::from(head)];
    lines.extend(
        body_lines(entry, body_width, detail, theme, commands)
            .into_iter()
            .map(|line| {
                let mut spans = vec![Span::raw(" ".repeat(GUTTER))];
                spans.extend(line.spans);
                Line::from(spans)
            }),
    );
    lines.push(Line::from(""));
    lines
}

/// `line`, the first of a reply, with the glyph in its gutter read as the
/// blank cells it stands in.
/// A transcript row as a copy reads it: as the terminal shows it, the
/// reply's glyph read as a blank where the row is `marked` with it, and a
/// code block's gutter read as blanks — the drawing is not the code — with a
/// row the pane cut from the line above said to go on with it.
fn copied_row(line: &Line<'_>, marked: bool, theme: &Theme) -> crate::select::CopiedLine {
    use crate::select::{CopiedLine, shown_spans};

    let read = |shown: String| match marked {
        true => unmarked(shown),
        false => shown,
    };
    let skip = usize::from(marked);
    let gutter = line
        .spans
        .get(skip..)
        .and_then(|spans| crate::markdown::code_gutter(spans, theme))
        .map(|(at, cut)| (at + skip, cut));
    let Some((at, cut)) = gutter else {
        return read(crate::select::shown(line)).into();
    };
    let (before, rest) = line.spans.split_at(at);
    let Some((mark, after)) = rest.split_first() else {
        return read(crate::select::shown(line)).into();
    };
    let mut row = read(shown_spans(before));
    let blanks = text::width(&mark.content);
    let own = text::width(&row) + blanks;
    row.extend(std::iter::repeat_n(' ', blanks));
    crate::select::push_shown(&mut row, after);
    match cut {
        true => CopiedLine::going_on(row, own),
        false => row.into(),
    }
}

fn unmarked(line: String) -> String {
    let mark = format!("{} ", EntryKind::Agent.glyph());
    match line.strip_prefix(&mark) {
        Some(said) => format!("{}{said}", " ".repeat(text::width(&mark))),
        None => line,
    }
}

/// The session's own reply, or a notice of its own: its words, with the
/// entry's glyph in the gutter of their first line and no head line naming
/// it. The session has one agent, and its words are most of what the
/// transcript is read for, so a line a reply saying whose it is would be read
/// over and over to no end; the glyph and the colour tell it from the
/// operator's words and the sub-agents', which keep their heads. What became
/// of the reply — cut off where the session stopped — is said dim under it.
fn reply_lines(
    entry: &Entry,
    width: usize,
    detail: Detail,
    theme: &Theme,
    commands: &[SlashCommand],
) -> Vec<Line<'static>> {
    let glyph = Span::styled(
        format!("{} ", entry.kind.glyph()),
        Style::new().fg(entry.kind.colour(theme)).bold(),
    );
    let gutter = || Span::raw(" ".repeat(GUTTER));
    let mut body = body_lines(entry, width, detail, theme, commands).into_iter();
    let first = match body.next() {
        Some(line) => {
            let mut spans = vec![glyph];
            spans.extend(line.spans);
            Line::from(spans)
        }
        None => Line::from(glyph),
    };
    let mut lines = vec![first];
    lines.extend(body.map(|line| {
        let mut spans = vec![gutter()];
        spans.extend(line.spans);
        Line::from(spans)
    }));
    if !entry.meta.is_empty() {
        lines.push(Line::from(vec![
            gutter(),
            Span::styled(
                text::truncate(&entry.meta, width),
                Style::new().fg(theme.dim),
            ),
        ]));
    }
    lines.push(Line::from(""));
    lines
}

/// An entry's body, wrapped to the pane.
///
/// The assistant writes markdown and is drawn from it. The operator's own
/// words and the shell's notices are shown as typed: a prompt with an asterisk
/// in it means the asterisk, though a command it names where the backend
/// reads one is drawn in the command colour, as it was in the composer. A
/// tool call carries its whole story on the head line, so its empty body is
/// no lines at all rather than a blank one.
fn body_lines(
    entry: &Entry,
    width: usize,
    detail: Detail,
    theme: &Theme,
    commands: &[SlashCommand],
) -> Vec<Line<'static>> {
    match entry.kind {
        EntryKind::Agent | EntryKind::SubAgent => {
            crate::markdown::render(entry.body.trim_end(), width, theme)
        }
        // The rule and the compaction's row carry their figures on their one
        // line and have no body.
        EntryKind::Turn(_) | EntryKind::Compacted(_) => Vec::new(),
        // The operator's words keep their own colour through the body, so a
        // prompt is found at a glance scrolling back through replies — all
        // but one the backend has not taken in, which is dim throughout, so
        // what the agent has read is told from what it has not.
        EntryKind::User => {
            let body = entry.body.trim_end();
            let named = crate::slash::named_in_prompt(body, commands);
            let (words, command) = match entry.queued {
                true => (theme.dim, theme.dim),
                false => (theme.user, theme.command),
            };
            text::wrap_marked(body, width, &named)
                .into_iter()
                .map(|pieces| {
                    let spans: Vec<Span<'static>> = pieces
                        .into_iter()
                        .map(|(piece, marked)| match marked {
                            true => Span::styled(piece, Style::new().fg(command)),
                            false => Span::styled(piece, Style::new().fg(words)),
                        })
                        .collect();
                    Line::from(spans).style(Style::new().fg(words))
                })
                .collect()
        }
        EntryKind::Narration => narration_lines(entry, width, detail, theme),
        EntryKind::Tool
        | EntryKind::Failure
        | EntryKind::Notice
        | EntryKind::Background
        | EntryKind::AgentEnded => plain_lines(&entry.body, width, theme.fg),
    }
}

/// The model's thinking, wrapped to `width`: dim and slanted, as an aside —
/// the agent saying what it is about to do, which the reply it ends with is
/// read over.
///
/// A sub-agent's thinking opens with the agent's tag, as its calls and its
/// refusals do: with every call drawn, several agents' thinking interleaves
/// with the session's, and the mark alone would read as the session's own.
/// Grouped by agent, the heading above names the agent instead, as it does
/// for the calls under it.
fn narration_lines(
    entry: &Entry,
    width: usize,
    detail: Detail,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let body = entry.body.trim_end();
    let words = Style::new().fg(theme.dim).add_modifier(Modifier::ITALIC);
    let tag = entry
        .agent
        .as_deref()
        .filter(|_| !detail.grouped)
        .map(|agent| crate::calls::agent_tag(agent, body, width))
        .unwrap_or_default();
    text::wrap(&format!("{tag}{body}"), width)
        .into_iter()
        .enumerate()
        .map(|(row, wrapped)| match row {
            0 => thinking_opening(&wrapped, &tag, theme),
            _ => Line::from(Span::styled(wrapped, words)),
        })
        .collect()
}

/// The first row of a thinking's lines: the agent's `tag` where it has one,
/// in the colour a call's tag is drawn in — only where the row holds it
/// whole — and the words slanted.
fn thinking_opening(row: &str, tag: &str, theme: &Theme) -> Line<'static> {
    let words = Style::new().fg(theme.dim).add_modifier(Modifier::ITALIC);
    let mut spans = Vec::new();
    let rest = match row.strip_prefix(tag) {
        Some(rest) if !tag.is_empty() => {
            spans.push(Span::styled(tag.to_owned(), Style::new().fg(theme.agent)));
            rest
        }
        _ => row,
    };
    spans.push(Span::styled(rest.to_owned(), words));
    Line::from(spans)
}

/// A background command's end, or a sub-agent's, as the rows of one dim line
/// under the gutter's mark: news the foot already gave by no longer listing
/// the command or the agent, so it is drawn as quietly as the transcript
/// draws anything, and never in the voice the agent's words are drawn in. A
/// sub-agent's opens with its tag, in the colour its calls' tags are drawn
/// in, but where the rows are grouped under its heading.
fn quiet_lines(entry: &Entry, width: usize, detail: Detail, theme: &Theme) -> Vec<Line<'static>> {
    let style = Style::new().fg(theme.dim);
    let said = entry.body.trim_end();
    let room = width.saturating_sub(GUTTER);
    let tag = entry
        .agent
        .as_deref()
        .filter(|_| !detail.grouped)
        .map(|agent| crate::calls::agent_tag(agent, said, room))
        .unwrap_or_default();
    text::wrap(&format!("{tag}{said}"), room)
        .into_iter()
        .enumerate()
        .map(|(row, piece)| {
            let lead = match row {
                0 => format!("{} ", entry.kind.glyph()),
                _ => " ".repeat(GUTTER),
            };
            let mut spans = vec![Span::styled(lead, style)];
            match piece.strip_prefix(tag.as_str()) {
                Some(rest) if row == 0 && !tag.is_empty() => {
                    spans.push(Span::styled(tag.clone(), Style::new().fg(theme.agent)));
                    spans.push(Span::styled(rest.to_owned(), style));
                }
                _ => spans.push(Span::styled(piece, style)),
            }
            Line::from(spans)
        })
        .chain(std::iter::once(Line::from("")))
        .collect()
}

/// Text shown as typed, wrapped to `width`, in `colour`.
///
/// The colour is on each span rather than on the line, because the entry's
/// lines are rebuilt behind a gutter from their spans alone.
fn plain_lines(body: &str, width: usize, colour: Color) -> Vec<Line<'static>> {
    text::wrap(body.trim_end(), width)
        .into_iter()
        .map(|wrapped| Line::from(Span::styled(wrapped, Style::new().fg(colour))))
        .collect()
}

/// The rows the Usage pane needs: its frame, whatever windows the session has
/// been told about, a row per model and the cache, the session's cost and its
/// budget, how full the context is, and what the agent's work took from the
/// machine.
///
/// Read before the pane is drawn, because the column above it is laid out
/// from it — the pane takes the rows its figures need and leaves the rest to
/// the panes that grow with the session.
fn usage_height(app: &App) -> u16 {
    let money = money_rows(app);
    let windows = window_rows(app);
    let spend = spend_rows(app);
    // The groups [`arranged`] puts the blocks in, a rule between each two
    // that have rows, and two rows of border round them — and no pane at all
    // where none has a row, since a frame with nothing in it says nothing.
    let groups = match metered(app) {
        true => [money + windows, spend],
        false => [windows, spend + money],
    };
    let groups = groups
        .into_iter()
        .chain([context_rows(app), machine_rows(app)])
        .filter(|rows| *rows > 0);
    let (shown, rows) = groups.fold((0usize, 0usize), |(shown, rows), group| {
        (shown + 1, rows + group)
    });
    let rows = match shown {
        0 => 0,
        _ => 2 + rows + (shown - 1),
    };
    u16::try_from(rows).unwrap_or(u16::MAX)
}

/// Whether the session is billed by use, which makes money the pane's
/// headline.
///
/// Only where something said so and nothing said otherwise. A session
/// nothing has said of keeps the plan's order, windows first where there are
/// any, and shows no dollar figure at all; one billed both ways keeps it too,
/// and its models' rows carry no cost, since each model's figure runs across
/// both parts and only the metered one is money: see [`money_lines`].
fn metered(app: &App) -> bool {
    Billed::of(app.session()) == Billed::Metered
}

/// How wide the Usage pane's label column is, drawn `width` columns wide:
/// the widest label any of its rows carries and a column of gap, or what is
/// left once every row's figures are paid for, whichever is less.
///
/// Every block of the pane — the windows, the models and the cache, the
/// money on a plan, the context — draws its rows in one grid of a label, a
/// share, a meter and what follows it, so the shares stand in one column and
/// the meters start in one. The column is as wide as the widest label the
/// pane is drawing, so a session on one short-named model is not drawn as if
/// it ran on the longest. A label is what gives way where the pane is too
/// narrow for it: a figure pushed past the pane's edge is cut by it, and
/// `200k` cut to `20` is a different number.
fn usage_label_column(app: &App, width: usize) -> usize {
    let room = width.saturating_sub(usage_figure_columns(app)).max(1);
    usage_label_widest(app).saturating_add(1).min(room)
}

/// The widest label the Usage pane's rows carry.
fn usage_label_widest(app: &App) -> usize {
    let windows = match app.plan_windows() {
        PlanWindows::None => 0,
        PlanWindows::Awaited => text::width("5h"),
        PlanWindows::Reported { windows, .. } | PlanWindows::Carried { windows, .. } => [
            (windows.five_hour.is_some(), "5h"),
            (windows.seven_day.is_some(), "7d"),
            (extra(&windows).is_some(), "extra"),
        ]
        .into_iter()
        .filter(|(shown, _)| *shown)
        .map(|(_, label)| text::width(label))
        .max()
        .unwrap_or(0),
    };
    // With no model to list, the block has no rows.
    let spent = models(app);
    let models = match spent.is_empty() {
        true => 0,
        false => usage::labels(spent.iter().map(|(model, _)| model.as_str()))
            .iter()
            .map(|label| text::width(label))
            .chain([text::width(CACHE_LABEL)])
            .max()
            .unwrap_or(0),
    };
    let context = match context_rows(app) {
        0 => 0,
        _ => text::width(CONTEXT_LABEL),
    };
    let machine = match machine_rows(app) {
        0 => 0,
        _ => MACHINE_LABELS
            .iter()
            .map(|label| text::width(label))
            .max()
            .unwrap_or(0),
    };
    windows.max(models).max(context).max(machine)
}

/// The most any row of the Usage pane needs beside its label with no meter
/// drawn: the share, its gap and the figures after it, each whole.
///
/// The context's window figure is counted, though the row can drop it: a
/// label is cut before a figure is given up.
fn usage_figure_columns(app: &App) -> usize {
    let share = SHARE_COLUMNS + SHARE_GAP.len();
    let windows = match app.plan_windows() {
        PlanWindows::None => 0,
        PlanWindows::Awaited => SHARE_COLUMNS,
        PlanWindows::Reported { windows, .. } | PlanWindows::Carried { windows, .. } => {
            let reported = [windows.five_hour, windows.seven_day]
                .into_iter()
                .flatten()
                .map(|window| share + reset_clause(app, &window).as_deref().map_or(0, text::width))
                .max()
                .unwrap_or(0);
            let extra =
                extra(&windows).map_or(0, |(said, _)| text::width(NO_FIGURE) + text::width(said));
            reported.max(extra)
        }
    };
    let spend = match models(app).is_empty() {
        true => 0,
        false => share + model_token_columns(app) + model_cost_columns(app),
    };
    let floor = app.session().context_is_a_floor();
    let context = match app.session().context() {
        Some(context) => match context_window(app, context) {
            Some(window) => share + text::width(&context_figures(context.tokens, window, floor)),
            None => text::width(&context_size(context.tokens, floor)),
        },
        None => match app.compaction_unmeasured() {
            true => text::width(NO_FIGURE),
            false => 0,
        },
    };
    let base = app
        .session()
        .base_context()
        .map_or(0, |base| text::width(&base_figure(base)));
    let context = context.max(base);
    // The disk row is left out: it gives up its own gap before the column
    // every other row's label is set in narrows for it (`disk_row`).
    let machine = app.resources().map_or(0, |reading| {
        share + text::width(&memory_figure(reading.memory.as_ref()))
    });
    windows.max(spend).max(context).max(machine)
}

/// A label set in the Usage pane's label column `columns` wide: cut to leave
/// the column of gap, and padded to the column.
fn usage_label(label: &str, columns: usize) -> String {
    text::pad(&text::truncate(label, columns.saturating_sub(1)), columns)
}

/// What a share is drawn in: three columns for the figure and the sign, one
/// more than a full window needs so that a window reported past its end
/// still lines up with the ones that are not.
const SHARE_COLUMNS: usize = 4;

/// What stands between a share and its meter.
const SHARE_GAP: &str = " ";

/// The longest a meter is drawn. Twelve cells read a share to within a tenth,
/// which is as fine as a window is worth reading, and it leaves the reset time
/// beside it room in a pane forty columns wide.
const METER_CELLS: usize = 12;

/// A share of a window as its column draws it: a percent, no wider than the
/// column holds, and an em dash for a level that is not one — below nothing,
/// or not a number — rather than a `0%` nobody measured. A level above
/// nothing that rounds to nothing reads `<1%`, and one short of the whole
/// that rounds to it reads `>99%`, as [`share_label`] draws them: `100%` says
/// the window is gone, which the meter beside it, keeping a cell of track,
/// does not. A level of the whole or past it is drawn as it is.
fn window_share(utilization: f64) -> String {
    if !utilization.is_finite() || utilization < 0.0 {
        return format!("{:>3} ", "—");
    }
    share_label(
        crate::app::percent(utilization).min(999),
        utilization > 0.0,
        utilization < 1.0,
    )
}

/// How many rows the plan's windows take: one per window a backend reported
/// and one under each of those whose reset the pane names, one more where the
/// plan has started spending beyond its flat fee, and one that dates windows
/// carried over from an earlier session; or, while they are awaited, a row for
/// each window and one saying when they come.
///
/// The pane is sized from this before it is drawn, so it has to agree with
/// [`window_lines`] exactly; a test holds the two together.
fn window_rows(app: &App) -> usize {
    let levels = |windows: UsageWindows| {
        let window = |window: Option<UsageWindow>| {
            window.map_or(0, |window| {
                1 + usize::from(reset_clause(app, &window).is_some())
            })
        };
        window(windows.five_hour)
            + window(windows.seven_day)
            + usize::from(extra(&windows).is_some())
    };
    match app.plan_windows() {
        PlanWindows::None => 0,
        PlanWindows::Reported { windows, .. } => levels(windows),
        PlanWindows::Carried { windows, .. } => levels(windows) + 1,
        PlanWindows::Awaited => AWAITED.len() + 1,
    }
}

/// The windows a plan reports, labelled as their rows are, while none has
/// been reported yet.
const AWAITED: [&str; 2] = ["5h", "7d"];

/// What the pane says under windows it has no figure for yet: the backend is
/// asked for them as it starts, and a turn reports them too, so what comes
/// first is not known in advance.
const AWAITED_SAID: &str = "asked of the backend";

/// The line under windows carried over from an earlier session: when they
/// were recorded, since they are not a measurement of now, and that they are
/// an earlier session's where nothing says when.
fn carried_said(app: &App, at: Option<Stamp>) -> String {
    match at
        .zip(app.stamp())
        .and_then(|(at, now)| clock::past(now, at))
    {
        Some(when) => format!("as of {when}, before this session"),
        None => "as of an earlier session".to_owned(),
    }
}

/// When a window comes back, as the row says it: ` resets 16:40` later today
/// and ` resets Tue 09:00` on another day.
///
/// `None` where there is no reset to name — the backend reported the share
/// without one or with one past what the clock holds, the machine named no
/// timezone, or the reset has already come around, which is what a recorded session read back a day later has. The row
/// then carries the share alone rather than a time that is no longer true.
fn reset_clause(app: &App, window: &UsageWindow) -> Option<String> {
    let at = window.resets_at?;
    let when = clock::upcoming(app.stamp()?, app.moment(at)?)?;
    Some(format!(" resets {when}"))
}

/// The plan's windows, which on a flat-rate plan are what a budget is: a
/// meter for each one a backend reported, the share beside it, and when it
/// comes back, with how long that is and how fast it is going under it.
///
/// Before this session's backend has reported them, the levels an earlier
/// session recorded stand in, under a line saying when they were recorded;
/// and where none were, each window's row carries an em dash and a line says
/// when a figure comes, rather than leaving the pane blank.
fn window_lines(app: &App, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let dim = Style::new().fg(theme.dim);
    let said = |text: &str| Line::from(Span::styled(text::truncate(text, width), dim));
    match app.plan_windows() {
        PlanWindows::None => Vec::new(),
        PlanWindows::Reported { windows, at } => level_lines(app, &windows, at, width, theme),
        PlanWindows::Carried { windows, at } => {
            let mut lines = level_lines(app, &windows, at, width, theme);
            lines.push(said(&carried_said(app, at)));
            lines
        }
        PlanWindows::Awaited => {
            let labels = usage_label_column(app, width);
            let mut lines: Vec<Line<'static>> = AWAITED
                .iter()
                .map(|label| {
                    Line::from(vec![
                        Span::styled(usage_label(label, labels), dim),
                        Span::styled(format!("{NO_FIGURE:>3}"), dim),
                    ])
                })
                .collect();
            lines.push(said(AWAITED_SAID));
            lines
        }
    }
}

/// A meter for each window `windows` holds, the share beside it and when it
/// comes back, the line under it that says how long that is and how fast the
/// window is going, and the row that says the plan is spending beyond its fee.
/// `read` is when the levels were read, which is what a pace is taken at.
///
/// A window no backend reported is not a window at zero — it draws no row at
/// all. The meter shrinks before the reset time does: how much of a window is
/// gone is worth a cell more or less, and `resets Tue 09:00` cut to
/// `resets Tue 09` is a different time.
fn level_lines(
    app: &App,
    windows: &UsageWindows,
    read: Option<Stamp>,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let reported: Vec<(&str, u64, UsageWindow, Option<String>)> = [
        ("5h", pace::FIVE_HOURS, windows.five_hour),
        ("7d", pace::SEVEN_DAYS, windows.seven_day),
    ]
    .into_iter()
    .filter_map(|(label, span, window)| window.map(|window| (label, span, window)))
    .map(|(label, span, window)| {
        let clause = reset_clause(app, &window);
        (label, span, window, clause)
    })
    .collect();

    let clause_columns = reported
        .iter()
        .filter_map(|(_, _, _, clause)| clause.as_deref().map(text::width))
        .max()
        .unwrap_or(0);
    let labels = usage_label_column(app, width);
    let cells = width
        .saturating_sub(labels + SHARE_COLUMNS + SHARE_GAP.len() + clause_columns)
        .min(METER_CELLS);

    let dim = Style::new().fg(theme.dim);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (label, span, window, clause) in reported {
        let outlook = clause
            .is_some()
            .then(|| outlook_line(app, &window, span, read, width, theme))
            .flatten();
        lines.push(match window.utilization.is_finite() {
            false => unmeasured_line(usage_label(label, labels), clause, cells, dim),
            true => {
                let (filled, track) = meter(window.utilization, cells);
                let style = window_style(&window, theme);
                Line::from(vec![
                    Span::styled(usage_label(label, labels), dim),
                    Span::styled(window_share(window.utilization), style.bold()),
                    Span::raw(SHARE_GAP),
                    Span::styled(filled, style),
                    Span::styled(track, dim),
                    Span::styled(clause.unwrap_or_default(), dim),
                ])
            }
        });
        lines.extend(outlook);
    }

    // What the extra costs is a figure no backend reports: the CLI says that
    // the plan is spending beyond its flat fee and never how much, so the
    // money side is an em dash. A `$0.00` there would be a figure nobody
    // measured, and the one it would be mistaken for is zero.
    //
    // The row is there only while the plan spends beyond its fee or may:
    // see [`extra`].
    if let Some((said, spending)) = extra(windows) {
        let style = match spending {
            true => Style::new().fg(theme.warn).bold(),
            false => dim,
        };
        lines.push(Line::from(vec![
            Span::styled(usage_label("extra", labels), dim),
            Span::styled(NO_FIGURE, dim),
            Span::styled(said, style),
        ]));
    }

    lines
}

/// How far in from the pane's edge the line under a window's row starts: past
/// the window's own two-cell label and a column of gap, so it reads as that
/// window's, and with as much of the pane left as a narrow pane can give.
const OUTLOOK_INDENT: usize = 3;

/// What stands between the parts of the line under a window's row.
const OUTLOOK_GAP: &str = " · ";

/// The line under a window's row: how long until it resets and, where its
/// pace can be read, how fast it is being used and what that comes to —
/// `in 2h 59m · ~31%/h · out ~14:52`, `in 4d 1h · ~6.1%/d · lasts`.
///
/// The countdown is the backend's reset against the shell's clock; the pace
/// and what it comes to are [`pace::pace`]'s estimate from the share as it
/// was read at `read`, which no backend reports, so the pace and the moment
/// it runs out carry `~`, and `lasts` stands after the pace it rests on. A
/// window whose pace would use it up before it resets says when in the
/// theme's warning colour, and one used up already says so in its error
/// colour, as its meter is drawn.
///
/// Where the pane is too narrow for all of it, the pace goes first and then
/// what it comes to: how long is left is a measurement, and the rest is a
/// guess at it. `None` where the row above names no reset — there is nothing
/// to count down to — which is what [`window_rows`] counts by.
fn outlook_line(
    app: &App,
    window: &UsageWindow,
    span: u64,
    read: Option<Stamp>,
    width: usize,
    theme: &Theme,
) -> Option<Line<'static>> {
    let now = app.stamp()?;
    let left = app.moment(window.resets_at?)?.since(now)?;
    let dim = Style::new().fg(theme.dim);
    let countdown = (format!("in {}", clock::left(left)), dim);
    let read_at = read
        .and_then(|read| read.at().duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_secs());
    let paced = read_at.and_then(|read_at| pace::pace(*window, span, read_at));
    let parts: Vec<(String, Style)> = match paced {
        None => vec![countdown],
        Some(paced) => {
            let outlook = match paced.outlook() {
                Outlook::Lasts => ("lasts".to_owned(), dim),
                Outlook::RunsOut(at) => {
                    let when = app
                        .moment(at)
                        .and_then(|at| clock::upcoming(now, at))
                        .unwrap_or_else(|| "now".to_owned());
                    (format!("out ~{when}"), Style::new().fg(theme.warn))
                }
                Outlook::Spent => ("used up".to_owned(), Style::new().fg(theme.del)),
            };
            vec![countdown, (paced.rate(), dim), outlook]
        }
    };
    let room = width.saturating_sub(OUTLOOK_INDENT);
    let fitted = outlook_fitted(parts, room);
    let mut spans = vec![Span::raw(" ".repeat(OUTLOOK_INDENT.min(width)))];
    for (at, (part, style)) in fitted.into_iter().enumerate() {
        if at > 0 {
            spans.push(Span::styled(OUTLOOK_GAP, dim));
        }
        spans.push(Span::styled(part, style));
    }
    Some(Line::from(spans))
}

/// The parts of the line under a window's row that fit in `room` columns:
/// all of them, or without the second — the pace — or the first alone, cut to
/// the room where even that is too wide.
fn outlook_fitted(mut parts: Vec<(String, Style)>, room: usize) -> Vec<(String, Style)> {
    let wide = |parts: &[(String, Style)]| {
        parts
            .iter()
            .map(|(part, _)| text::width(part))
            .sum::<usize>()
            + text::width(OUTLOOK_GAP) * parts.len().saturating_sub(1)
    };
    if parts.len() == 3 && wide(&parts) > room {
        parts.remove(1);
    }
    if parts.len() > 1 && wide(&parts) > room {
        parts.truncate(1);
    }
    if let Some((first, _)) = parts.first_mut() {
        *first = text::truncate(first, room);
    }
    parts
}

/// A window's row where nothing measured its level — one carried from an
/// earlier reading whose reset has come around since: an em dash where the
/// share stands and no meter, since an empty track would read as nothing
/// used. Where it names a reset, blank cells hold the meter's place so the
/// reset stands in the column the other rows' do.
fn unmeasured_line(
    label: String,
    clause: Option<String>,
    cells: usize,
    dim: Style,
) -> Line<'static> {
    let mut spans = vec![
        Span::styled(label, dim),
        Span::styled(format!("{NO_FIGURE:>3}"), dim),
    ];
    if let Some(clause) = clause {
        let blank = " ".repeat(SHARE_COLUMNS - 3 + SHARE_GAP.len() + cells);
        spans.push(Span::raw(blank));
        spans.push(Span::styled(clause, dim));
    }
    Line::from(spans)
}

/// What the overage row draws where a figure would be: no backend reports
/// what the extra costs.
const NO_FIGURE: &str = "—";

/// What the overage row says of the plan spending beyond its flat fee.
const OVERAGE_ON: &str = " · on";

/// What the `extra` row says after its em dash, and whether it is the plan
/// spending beyond its fee, which is drawn as a warning. `None` where nothing beyond
/// the fee is being spent or may be — the backend refused it, for whatever
/// reason, or said nothing — which is no row at all: a row that only says
/// nothing more can be charged carries no figure and nothing to act on.
///
/// Spending is said first whatever else was: the CLI keeps reporting extra
/// in use at the moment the extra itself runs out.
fn extra(windows: &UsageWindows) -> Option<(&'static str, bool)> {
    if windows.using_overage {
        return Some((OVERAGE_ON, true));
    }
    match windows.overage {
        Overage::Unreported | Overage::Refused(_) => None,
        Overage::Allowed => Some((" · allowed", false)),
    }
}

/// The least a model's tokens are drawn in: the widest figure [`compact`]
/// produces for a session under a hundred million tokens (`999k`, `12.3M`)
/// and a column of gap before it, which is drawn whatever the figure's width.
/// A wider count widens the column: see [`model_token_columns`].
const MODEL_TOKENS: usize = 6;

/// What the models' token counts are drawn in this frame: [`MODEL_TOKENS`],
/// or the widest count a row draws and its gap where that is wider —
/// `≥150.0M` is — so that no count pushes the cost after it past the pane's
/// edge, where `$12.34` cut by a column is `$12.3`.
fn model_token_columns(app: &App) -> usize {
    models(app)
        .iter()
        .map(|(_, tokens)| text::width(&model_tokens(app, *tokens)) + 1)
        .fold(MODEL_TOKENS, usize::max)
}

/// A model's tokens as its row writes them: what its messages reported, and
/// that as the floor it is where the backend's turn totals carried tokens
/// beyond what any message did, which no message says which model spent.
fn model_tokens(app: &App, tokens: u64) -> String {
    match beyond_messages(app) {
        0 => compact(tokens),
        _ => format!("≥{}", compact_floor(tokens)),
    }
}

/// The least a model's cost is drawn in on a metered account: the widest
/// figure under a hundred dollars the pane prints for one (`≥~$12.34`) and a
/// column of gap before it, so that the costs of a session stand in one
/// column as they grow. A wider one widens the column: see
/// [`model_cost_columns`].
const MODEL_COST: usize = 9;

/// What the models' costs are drawn in this frame: [`MODEL_COST`], or the
/// widest cost a row draws and its gap where that is wider, so that no cost
/// is cut by the pane's edge. Nothing where the account is not metered and
/// the rows carry no cost.
fn model_cost_columns(app: &App) -> usize {
    if !metered(app) {
        return 0;
    }
    let totals = app.session().totals();
    models(app)
        .iter()
        .map(|(model, _)| text::width(&model_cost(totals, model, app.prices())) + 1)
        .fold(MODEL_COST, usize::max)
}

/// The label the cache row carries. It names what its figure means, because a
/// hit rate and a share of the session are two different questions and the
/// column they are drawn in is the same.
const CACHE_LABEL: &str = "cache hit";

/// How many rows the tokens block takes: one per model that spent something
/// and one for the cache, none where nothing has been billed yet.
///
/// The pane is sized from this before it is drawn, so it has to agree with
/// [`spend_lines`] exactly; a test holds the two together.
fn spend_rows(app: &App) -> usize {
    let models = match models(app).len() {
        0 => 0,
        rows => rows + 1,
    };
    models + uncounted_rows(app)
}

/// The tokens the backend's turn totals carried beyond what the turns'
/// messages reported, over the session.
fn beyond_messages(app: &App) -> u64 {
    app.session().beyond_messages().total()
}

/// What heads the rows of agents started in processes of their own.
const NOT_COUNTED: &str = "not counted: agent processes";

/// The most programs and models named under [`NOT_COUNTED`]; the rest are
/// counted on a row of their own.
const UNCOUNTED_KINDS: usize = 3;

/// How many rows [`uncounted_lines`] draws.
fn uncounted_rows(app: &App) -> usize {
    match app.uncounted().kinds().len() {
        0 => 0,
        kinds if kinds > UNCOUNTED_KINDS => UNCOUNTED_KINDS + 2,
        kinds => kinds + 1,
    }
}

/// The agents the conversation's work started in processes of their own,
/// which bill the account while none of their tokens reach the session, so
/// that no figure above silently leaves them out: each program and model,
/// and how many of it ran — at least that many where too many ran to tell
/// apart.
///
/// ```text
/// not counted: agent processes
///   niobe · sonnet ×264
///   claude ×1
/// ```
fn uncounted_lines(app: &App, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let uncounted = app.uncounted();
    let kinds = uncounted.kinds();
    if kinds.is_empty() {
        return Vec::new();
    }
    let at_least = if uncounted.floor() { "\u{2265}" } else { "" };
    let row =
        |text: String| Line::from(text::truncate(&text, width)).style(Style::new().fg(theme.dim));
    let mut lines = vec![row(NOT_COUNTED.to_owned())];
    lines.extend(kinds.iter().take(UNCOUNTED_KINDS).map(|(kind, count)| {
        let program = text::controls_shown(&kind.program);
        row(match &kind.model {
            Some(model) => format!(
                "  {program} \u{b7} {} \u{d7}{at_least}{count}",
                text::controls_shown(model)
            ),
            None => format!("  {program} \u{d7}{at_least}{count}"),
        })
    }));
    if kinds.len() > UNCOUNTED_KINDS {
        let more: u64 = kinds
            .iter()
            .skip(UNCOUNTED_KINDS)
            .fold(0, |sum, (_, count)| sum.saturating_add(*count));
        lines.push(row(format!("  and {at_least}{more} more")));
    }
    lines
}

/// The models that spent something, largest first, with their tokens.
///
/// A model that spent nothing is not a model at 0% — it gets no row. Ties go
/// to the id, so the order of two models that spent alike does not depend on
/// the order their records arrived in.
fn models(app: &App) -> Vec<(String, u64)> {
    let mut spent: Vec<(String, u64)> = app
        .session()
        .totals()
        .models_spent()
        .map(|(model, tokens)| (model.to_owned(), tokens))
        .collect();
    spent.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    spent
}

/// Who spent the session's tokens, and what the cache saved.
///
/// A row per model, the share it spent of the session's own tokens, and how
/// much — then the cache row, which is a **hit rate** rather than a share of
/// anything on the rows above it. Two meanings in one column, so the cache row
/// says which it is in its label and is drawn in a colour of its own.
///
/// Every model row is drawn in the same colour. The busiest is not a warning —
/// [`Theme::hot`] means *nearly gone* everywhere else in the shell, and a model
/// that spent the most has not gone wrong — and the bar beside it already says
/// which spent most.
///
/// On a metered account each model's row also says what it cost, labelled as
/// the session's cost is. The cache row has no cost of its own to show: its
/// reads are billed in the rows above it.
fn spend_lines(app: &App, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let dim = Style::new().fg(theme.dim);
    let spent = models(app);
    let uncounted = uncounted_lines(app, width, theme);
    if spent.is_empty() {
        return uncounted;
    }

    let columns = usage_label_column(app, width);
    let labels = usage::fitted(
        &usage::labels(spent.iter().map(|(model, _)| model.as_str())),
        columns.saturating_sub(1),
    );
    // The meter gives up cells until the row fits, the way a window row's
    // does: how much of a bar is drawn is worth less than the figure beside it.
    let costed = metered(app);
    let cost_columns = model_cost_columns(app);
    let token_columns = model_token_columns(app);
    let cells = width
        .saturating_sub(columns + SHARE_COLUMNS + SHARE_GAP.len() + token_columns + cost_columns)
        .min(METER_CELLS);

    // A label, a figure, a meter of the share that figure rounds, a count, and
    // on a metered account a cost. The meter is drawn from the share itself
    // rather than from the whole percent beside it, so a model that spent too
    // little to round up to one still keeps the cell the meter gives anything
    // above nothing.
    let row = |label: &str,
               figure: String,
               share: f64,
               count: String,
               cost: Option<String>,
               style: Style| {
        let (filled, track) = meter(share, cells);
        let mut spans = vec![
            Span::styled(usage_label(label, columns), dim),
            Span::styled(figure, style.bold()),
            Span::raw(SHARE_GAP),
            Span::styled(filled, style),
            Span::styled(track, dim),
            Span::styled(format!(" {count:>width$}", width = token_columns - 1), dim),
        ];
        if let Some(cost) = cost {
            spans.push(Span::styled(
                format!(" {cost:>width$}", width = cost_columns - 1),
                Style::new().fg(theme.fg),
            ));
        }
        Line::from(spans)
    };

    let totals = app.session().totals();
    let session_tokens = totals.tokens().max(1);
    let percents = usage::shares(&spent.iter().map(|(_, tokens)| *tokens).collect::<Vec<_>>());
    let models = spent.iter().filter(|(_, tokens)| *tokens > 0).count();
    let mut lines: Vec<Line<'static>> = spent
        .iter()
        .zip(labels)
        .zip(percents)
        .map(|(((model, tokens), label), percent)| {
            row(
                &label,
                share_label(percent, *tokens > 0, *tokens > 0 && models > 1),
                *tokens as f64 / session_tokens as f64,
                model_tokens(app, *tokens),
                costed.then(|| model_cost(totals, model, app.prices())),
                Style::new().fg(colour(0.0, Reads::Neither, theme)),
            )
        })
        .collect();

    // The share alone: the tokens read from the cache are a count beside the
    // models' that says nothing a reader can act on. An em dash stands where
    // nothing has been eligible for a cache yet: a `0%` there would say the
    // cache was offered the work and missed.
    let hit = usage::cache_hit_rate(totals);
    lines.push(row(
        CACHE_LABEL,
        match hit {
            Some(hit) => share_label(crate::app::percent(hit), hit > 0.0, hit < 1.0),
            None => format!("{:>4}", "—"),
        },
        hit.unwrap_or(0.0),
        String::new(),
        None,
        Style::new().fg(colour(hit.unwrap_or(0.0), Reads::HighIsGood, theme)),
    ));
    lines.extend(uncounted);
    lines
}

/// A share as its column draws it, four cells wide. One that rounds to
/// nothing but is not nothing reads `<1%`, and one that rounds to the whole
/// but is not all of it reads `>99%`: a `0%` beside tokens, or a `100%`
/// beside a second model, says something that is not so.
fn share_label(percent: u64, some: bool, not_all: bool) -> String {
    match percent {
        0 if some => " <1%".to_owned(),
        100.. if not_all => ">99%".to_owned(),
        _ => format!("{percent:>3}%"),
    }
}

/// The label the context row carries.
const CONTEXT_LABEL: &str = "context";

/// How many rows the context takes: one once the main agent has sent a
/// request, and none before — nothing has been measured, and a row at `0%`
/// would say the context is empty. A compaction that did not say what it left
/// keeps the row, as a dash, until the next request measures it: the figure
/// it had is of a conversation the model no longer has. And one more, once
/// the backend has counted what a fresh conversation carries, which it can
/// before any request.
///
/// The pane is sized from this before it is drawn, so it has to agree with
/// [`context_lines`] exactly; a test holds the two together.
fn context_rows(app: &App) -> usize {
    usize::from(app.session().context().is_some() || app.compaction_unmeasured())
        + usize::from(app.session().base_context().is_some())
}

/// The label the base context's row carries.
const BASE_LABEL: &str = "base";

/// What the base context's figure is said to be, after it, where the row has
/// room: the count is the CLI's, and may be its own estimate.
const BASE_GLOSS: &str = " counted by the CLI";

/// What every request of a fresh conversation carries, as the backend
/// counted it: marked `~`, since the CLI's count may be its own estimate,
/// and said to be the CLI's where the row has room. `b` lists its parts.
fn base_figure(base: &niobe_core::event::BaseContext) -> String {
    format!("~{}", compact(base.total))
}

/// The base context's row, under the context's meter: none until the
/// backend has counted it, as the context's own row waits for a request.
fn base_line(app: &App, labels: usize, width: usize, theme: &Theme) -> Option<Line<'static>> {
    let base = app.session().base_context()?;
    let figure = base_figure(base);
    let column = labels.min(width.saturating_sub(text::width(&figure)));
    let room = width.saturating_sub(column + text::width(&figure));
    let gloss = match text::width(BASE_GLOSS) <= room {
        true => BASE_GLOSS,
        false => "",
    };
    Some(Line::from(vec![
        Span::styled(usage_label(BASE_LABEL, column), Style::new().fg(theme.dim)),
        Span::styled(
            text::truncate(&figure, width.saturating_sub(column)),
            Style::new().fg(theme.fg),
        ),
        Span::styled(gloss, Style::new().fg(theme.dim)),
    ]))
}

/// How big the window the last request went into is: what the backend
/// reported for the model, or else what the provider published for it.
///
/// The backend's figure wins because it is the window the session actually
/// has — a plan or a flag can select another than the published default. With
/// neither, there is no window, and nothing is assumed in its place.
fn context_window(app: &App, context: &Context) -> Option<u64> {
    context
        .window
        .or_else(|| app.prices()?.context_window(&context.model))
}

/// How full the context is: the prompt the main agent's last request sent,
/// against the window it went into.
///
/// The row claims the last request, the reading Claude Code's own context
/// figure has: a request's input and cache tokens against the window. The
/// next request is larger by the last reply and whatever comes back from the
/// calls it made, and nothing reports that until it goes.
///
/// A model whose window nobody knows gets the size alone — no bar, and no
/// share of a window assumed for it. A context past its window fills the bar,
/// and the figure says by how much, up to the most its column holds.
///
/// Between a compaction and the next request the figure is what the backend
/// said the compaction left, which leaves out what every request sends beside
/// it: the share and the size are marked `≥` and rounded down, so the row
/// claims no more than was reported.
///
/// Under it, what every request of a fresh conversation carries, once the
/// backend has counted it ([`base_line`]).
fn context_lines(app: &App, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = context_meter_lines(app, width, theme);
    lines.extend(base_line(app, usage_label_column(app, width), width, theme));
    lines
}

/// The context's own row: see [`context_lines`].
fn context_meter_lines(app: &App, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let dim = Style::new().fg(theme.dim);
    let labels = usage_label_column(app, width);
    let label = Span::styled(usage_label(CONTEXT_LABEL, labels), dim);
    let Some(context) = app.session().context() else {
        return match app.compaction_unmeasured() {
            true => vec![Line::from(vec![label, Span::styled(NO_FIGURE, dim)])],
            false => Vec::new(),
        };
    };
    let floor = app.session().context_is_a_floor();
    let Some(window) = context_window(app, context) else {
        return vec![Line::from(vec![
            label,
            Span::styled(
                context_size(context.tokens, floor),
                Style::new().fg(theme.fg),
            ),
        ])];
    };

    let share = context.tokens as f64 / window.max(1) as f64;
    // The bar goes first and then the window's size, whole: `12k / 20` is
    // not what `12k / 200k` reads as with a cell less.
    let beside = labels + SHARE_COLUMNS + SHARE_GAP.len();
    let figures = context_figures(context.tokens, window, floor);
    let (figures, cells) = match beside + text::width(&figures) <= width {
        true => {
            let cells = width - beside - text::width(&figures);
            (figures, cells.min(METER_CELLS))
        }
        false => (format!(" {}", context_size(context.tokens, floor)), 0),
    };
    let shown = match floor {
        true => floor_share(share),
        false => window_share(share),
    };
    let (filled, track) = meter(share, cells);
    let style = Style::new().fg(colour(share, LOAD, theme));
    vec![Line::from(vec![
        label,
        Span::styled(shown, style.bold()),
        Span::raw(SHARE_GAP),
        Span::styled(filled, style),
        Span::styled(track, dim),
        Span::styled(figures, dim),
    ])]
}

/// What the context row says beside its meter: the size the last request
/// sent, and the size of the window it went into.
fn context_figures(tokens: u64, window: u64, floor: bool) -> String {
    format!(" {} / {}", context_size(tokens, floor), compact(window))
}

/// The context's size: as [`compact`] draws a measurement, or for a `floor`
/// marked `≥` and rounded down, since rounding up would claim more than the
/// backend reported.
fn context_size(tokens: u64, floor: bool) -> String {
    match floor {
        true => format!("≥{}", compact_floor(tokens)),
        false => compact(tokens),
    }
}

/// A floor's share of its window, in the share's four columns: marked `≥`
/// and rounded down. A share of no whole point is `>0%`, which is all a floor
/// that small says; one of a whole window or more is `>99%`, the most four
/// columns hold of a floor.
fn floor_share(share: f64) -> String {
    if !share.is_finite() || share < 0.0 {
        return format!("{:>3} ", NO_FIGURE);
    }
    match (share * 100.0).floor() as u64 {
        0 => " >0%".to_owned(),
        100.. => ">99%".to_owned(),
        percent => format!("{:>4}", format!("≥{percent}%")),
    }
}

/// What the machine rows are labelled, in the order they are drawn.
const MACHINE_LABELS: [&str; 3] = ["cpu", "memory", "disk"];

/// How many rows what the agent's work took from the machine takes: one
/// each for the CPU, the memory and the disk once anything has read them,
/// a part nothing could read a dash; and none where nothing reads them — a
/// session read back, or one with no backend — which would be three dashes
/// saying nothing.
///
/// The pane is sized from this before it is drawn, so it has to agree with
/// [`machine_lines`] exactly; a test holds the two together.
fn machine_rows(app: &App) -> usize {
    match app.resources() {
        Some(_) => MACHINE_LABELS.len(),
        None => 0,
    }
}

/// What the agent's work took from the machine, in the pane's grid: how
/// busy it keeps the machine's processors now and the share of the
/// machine's memory it holds, each on the share's column and a meter, the
/// memory with how much that is beside it; and how much the repository grew.
fn machine_lines(app: &App, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let Some(reading) = app.resources() else {
        return Vec::new();
    };
    let dim = Style::new().fg(theme.dim);
    let labels = usage_label_column(app, width);
    let label = |name: &str| Span::styled(usage_label(name, labels), dim);
    let [cpu, memory, disk] = MACHINE_LABELS;
    let busy = reading.cpu.and_then(|cpu| cpu.busy);
    let held = reading.memory.as_ref();
    vec![
        Line::from(
            [
                vec![label(cpu)],
                share_spans(busy, String::new(), labels, width, theme),
            ]
            .concat(),
        ),
        Line::from(
            [
                vec![label(memory)],
                share_spans(
                    held.and_then(Memory::share),
                    memory_figure(held),
                    labels,
                    width,
                    theme,
                ),
            ]
            .concat(),
        ),
        disk_row(
            disk,
            disk_figure(reading.disk.as_ref()),
            labels,
            width,
            theme,
        ),
    ]
}

/// Where the disk figure says what it measured, which is the first of it
/// given up on a narrow pane: the label already says disk, and `/session` is
/// what tells it apart from the rows beside it.
const IN_THE_REPO: &str = " in the repo";

/// The disk row: its label in the column the other rows' labels are set in
/// where the figure leaves room for it, and nearer the figure where it does
/// not, so a long figure narrows its own row's gap rather than cutting the
/// other rows' labels; where even the label alone leaves too little, the
/// figure without [`IN_THE_REPO`], and cut past that.
fn disk_row(
    label: &str,
    figure: String,
    labels: usize,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let least = text::width(label) + 1;
    let figure = match least + text::width(&figure) > width {
        true => figure
            .strip_suffix(IN_THE_REPO)
            .map_or(figure.clone(), str::to_owned),
        false => figure,
    };
    let column = labels
        .min(width.saturating_sub(text::width(&figure)))
        .max(least);
    Line::from(vec![
        Span::styled(usage_label(label, column), Style::new().fg(theme.dim)),
        Span::styled(
            text::truncate(&figure, width.saturating_sub(column)),
            Style::new().fg(theme.fg),
        ),
    ])
}

/// A machine row after its label: the share, its meter as long as the row
/// has room for once `figure` is paid for, and `figure`. With no share to
/// show — a first reading has nothing to measure the time between against,
/// and a machine whose memory could not be read has nothing to take a share
/// of — the share is a dash and no meter is drawn, since an empty one would
/// read as nothing used.
fn share_spans(
    share: Option<f64>,
    figure: String,
    labels: usize,
    width: usize,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let dim = Style::new().fg(theme.dim);
    let Some(share) = share else {
        return vec![
            Span::styled(format!("{:>3} ", NO_FIGURE), dim),
            Span::styled(figure, dim),
        ];
    };
    let beside = labels + SHARE_COLUMNS + SHARE_GAP.len();
    let cells = width
        .saturating_sub(beside)
        .saturating_sub(text::width(&figure))
        .min(METER_CELLS);
    let (filled, track) = meter(share, cells);
    let style = Style::new().fg(colour(share, LOAD, theme));
    vec![
        Span::styled(window_share(share), style.bold()),
        Span::raw(SHARE_GAP),
        Span::styled(filled, style),
        Span::styled(track, dim),
        Span::styled(figure, dim),
    ]
}

/// The memory the agent's processes hold now, after a space; nothing where
/// they could not be listed, which the share's dash already says.
fn memory_figure(memory: Option<&Memory>) -> String {
    memory.map_or_else(String::new, |memory| {
        format!(" {}", niobe_core::resources::bytes(memory.now))
    })
}

/// How much the repository grew since the session began, saying it is over
/// the session — the CPU share and the memory beside it are what is held now
/// — and the repository, so the figure is not read as all the agent wrote; a
/// dash where it could not be measured.
fn disk_figure(disk: Option<&Disk>) -> String {
    match disk {
        Some(disk) => format!(
            "{}/session{IN_THE_REPO}",
            niobe_core::resources::grown(disk.grown)
        ),
        None => NO_FIGURE.to_owned(),
    }
}

/// The rule the mock draws between the pane's blocks. Its blocks answer
/// different questions — what the plan has left, and who spent the session's
/// tokens — and without it they read as one list.
fn divider(width: usize, theme: &Theme) -> Line<'static> {
    Line::from("─".repeat(width)).style(Style::new().fg(theme.frame))
}

fn draw_usage(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    // Usage has nothing to scroll and nothing to fold, so it never has the
    // keyboard.
    let block = pane("Usage", Border::of(false, theme), theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }

    let mut lines = usage_lines(app, usize::from(inner.width), theme);
    lines.truncate(usize::from(inner.height));
    frame.render_widget(Paragraph::new(lines), inner);
}

/// Everything the Usage pane draws inside its frame, in order.
///
/// The pane is sized from [`usage_height`] before it is drawn, so the two have
/// to agree exactly; a test holds them together.
fn usage_lines(app: &App, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    arranged(
        app,
        UsageBlocks {
            money: money_lines(app, width, theme),
            windows: window_lines(app, width, theme),
            spend: spend_lines(app, width, theme),
            context: context_lines(app, width, theme),
            machine: machine_lines(app, width, theme),
        },
        width,
        theme,
    )
}

/// The blocks of rows usage is told in, before they are put in order.
struct UsageBlocks {
    money: Vec<Line<'static>>,
    windows: Vec<Line<'static>>,
    spend: Vec<Line<'static>>,
    context: Vec<Line<'static>>,
    machine: Vec<Line<'static>>,
}

/// `blocks` in the order they are read in, a rule between each two groups
/// that have rows.
///
/// What runs out comes first. On a flat-rate plan that is the windows, and
/// the money is a row under the tokens; on a metered account it is the
/// money, and a window — which such an account reports only where its
/// provider has one — follows it. Last, under a rule: how full the context
/// is answers a question about the next request rather than about what has
/// been spent. Under that, under a rule of its own, what the agent's work
/// took from the machine rather than from the account.
fn arranged(app: &App, blocks: UsageBlocks, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let UsageBlocks {
        mut money,
        mut windows,
        mut spend,
        context,
        machine,
    } = blocks;
    let groups = match metered(app) {
        true => {
            money.append(&mut windows);
            [money, spend]
        }
        false => {
            spend.append(&mut money);
            [windows, spend]
        }
    };
    ruled(groups.into_iter().chain([context, machine]), width, theme)
}

/// The groups that have rows, one after another, a rule `width` wide
/// between each two.
pub(crate) fn ruled(
    groups: impl IntoIterator<Item = Vec<Line<'static>>>,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for group in groups.into_iter().filter(|group| !group.is_empty()) {
        if !lines.is_empty() {
            lines.push(divider(width, theme));
        }
        lines.extend(group);
    }
    lines
}

/// How many rows the money takes: the session's cost, where some of it is
/// money spent, and the budget where the session runs against one.
fn money_rows(app: &App) -> usize {
    let cost = match Billed::of(app.session()) {
        Billed::Plan | Billed::Unknown => 0,
        Billed::Metered | Billed::Both => 1,
    };
    cost + usize::from(app.budget().is_some())
}

/// What the session cost, labelled for what is known about it, and what it
/// has spent of its budget.
///
/// What is drawn depends on how the session is billed. On a metered account
/// the cost is the bill, drawn as the headline. On a plan no money moves with
/// the work and what runs out is the windows above, so there is no row: the
/// figure the backend prints is what the work would have cost on the API,
/// which tells a plan user nothing the tokens and the windows do not. Where
/// nothing has said which it is — a CLI says so as its first turn ends — there
/// is no row either: the figure could be either, and a row with no figure in
/// it tells the operator nothing. A session billed both ways — resumed under a
/// profile billed differently — shows what its metered part cost, named as a
/// part.
fn money_lines(app: &App, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let dim = Style::new().fg(theme.dim);
    let billed = Billed::of(app.session());
    let mut lines = Vec::new();
    match billed {
        Billed::Both => {
            let totals = app.session().metered_totals();
            let head = format!("{METERED_PART} ");
            let cost = cost_of(totals, app.prices());
            let mut spans = vec![
                Span::styled(head.clone(), dim),
                Span::styled(cost.clone(), Style::new().fg(theme.fg)),
            ];
            let used = text::width(&head) + text::width(&cost);
            push_age(&mut spans, totals, used, width, dim);
            lines.push(Line::from(spans));
        }
        Billed::Metered => {
            let cost = session_cost(app.session(), app.prices());
            let mut spans = vec![
                Span::styled("session ", dim),
                Span::styled(cost.clone(), Style::new().fg(theme.hot).bold()),
            ];
            let used = text::width("session ") + text::width(&cost);
            let used = push_age(&mut spans, app.session().totals(), used, width, dim);
            let rate = spend_rate(app).map(|rate| format!(" · {rate}/h worked"));
            if let Some(rate) = rate.filter(|rate| used + text::width(rate) <= width) {
                spans.push(Span::styled(rate, dim));
            }
            lines.push(Line::from(spans));
        }
        Billed::Plan | Billed::Unknown => {}
    }
    if let Some(budget) = app.budget() {
        lines.push(budget_line(app, budget, width, theme));
    }
    lines
}

/// What a floor says where it may be low only because the session was
/// recorded before its records said what a cost settles — so that a figure an
/// older recording leaves is not read as the backend having reported nothing.
pub const OLDER_RECORDING: &str = "older recording";

/// Appends ` · older recording` to a cost row of `used` columns where
/// `totals` is a floor [`OLDER_RECORDING`] explains and the row has room for
/// it, and returns the columns the row then takes.
fn push_age(
    spans: &mut Vec<Span<'static>>,
    totals: &Totals,
    used: usize,
    width: usize,
    style: Style,
) -> usize {
    if !totals.settlement_unrecorded() {
        return used;
    }
    let age = format!(" · {OLDER_RECORDING}");
    let wide = used + text::width(&age);
    if wide > width {
        return used;
    }
    spans.push(Span::styled(age, style));
    wide
}

/// The `budget ~$1.15/$5.00` row: what the session has spent, labelled as
/// the session's cost is, against the budget it was given.
///
/// An em dash where nothing was reported and nothing could be valued, never a
/// `$0.00` that would read as a session that has cost nothing. A session
/// billed both ways counts its metered part, and says so as its cost does.
/// Where nothing said how the session is billed, the spend is an em dash as
/// the session's cost is, and on a plan the row draws no dollar figure at all:
/// it shows none the pane withholds, though it still turns to a warning as
/// what the backend counts nears the budget, as the warning in the transcript
/// still comes, and to an error once it is spent ([`BUDGET`]).
fn budget_line(app: &App, budget: f64, width: usize, theme: &Theme) -> Line<'static> {
    let billed = Billed::of(app.session());
    let spent = known_spend(billed.counted(app.session()), app.prices());
    let share = spent
        .as_ref()
        .map_or(0.0, |(_, usd)| *usd / budget.max(f64::MIN_POSITIVE));
    let hot = share >= BUDGET_SHOWN_HOT;
    let figure = match billed {
        Billed::Metered | Billed::Both => spent.as_ref().map(|(text, _)| text.as_str()),
        Billed::Plan | Billed::Unknown => None,
    }
    .unwrap_or("—");
    let row = match billed {
        Billed::Plan => format!("budget {figure}"),
        Billed::Metered | Billed::Both | Billed::Unknown => {
            let amounts = format!("{figure}/{}", dollars(budget));
            let heads: &[&'static str] = match billed {
                Billed::Both => &["metered part budget ", "metered budget "],
                Billed::Metered | Billed::Plan | Billed::Unknown => &["budget "],
            };
            let head = heads
                .iter()
                .find(|head| text::width(head) + text::width(&amounts) <= width)
                .or(heads.last())
                .copied()
                .unwrap_or("budget ");
            format!("{head}{amounts}")
        }
    };
    let style = Style::new().fg(colour(share, BUDGET, theme));
    Line::from(row).style(match hot {
        true => style.bold(),
        false => style,
    })
}

/// The most columns a tool's name gets in the mix; the column is as wide as
/// the widest family it lists, up to this.
const BAR_NAME: usize = 16;

/// Columns a tool's count gets, right-aligned.
const BAR_COUNT: usize = 4;

/// Columns a family's own failure count gets beside its bar — ` ✗ 3`.
const BAR_FAILED: usize = 4;

/// The longest a bar is drawn. The bars compare the tools with one another,
/// which a dozen cells does as well as the whole pane, and a bar across the
/// pane is a block of colour the count beside it gets lost in.
const BAR_CELLS: usize = 12;

/// One `Notion·*  16 ▓▓ ✗ 3` row: the family in a column `name` wide, its
/// calls, a bar for how it compares with the busiest family, and its own
/// failures where it has any.
///
/// The busiest family's bar is drawn in the hot colour and the rest dim: the
/// bars are read for which tool the session leans on, and one bright bar
/// answers that before any is measured against another.
///
/// The failures are on the family's own row because the header's count says
/// only that the session failed three calls, not which tool it kept failing
/// at. A family with no failures carries no column at all — `✗ 0` is a
/// reassurance dressed as a measurement.
fn bar_line(
    (family, name): (&str, usize),
    count: u64,
    failed: u64,
    busiest: u64,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    // At least one cell for a tool that ran, so the least used still shows.
    let filled = match busiest {
        0 => 0,
        _ => ((count as usize * width) / busiest as usize).max(1),
    };
    let failures = match failed {
        0 => String::new(),
        failed => format!(" ✗ {failed}"),
    };
    let bar = match count == busiest {
        true => theme.hot,
        false => theme.dim,
    };

    Line::from(vec![
        Span::styled(
            format!(
                "{ROW_INDENT}{}",
                text::pad(&text::truncate(family, name), name)
            ),
            Style::new().fg(theme.dim),
        ),
        Span::styled(format!("{count:>BAR_COUNT$} "), Style::new().fg(theme.fg)),
        Span::styled(
            format!("{:<width$}", "▓".repeat(filled.min(width))),
            Style::new().fg(bar),
        ),
        Span::styled(failures, Style::new().fg(theme.del)),
    ])
}

/// The Activity pane, in `area`: what is at work now — the sub-agents
/// running and the shell commands running — and the tools the session
/// called, by the kind of work they did. It scrolls, and its sections fold on
/// the same mechanism the Changes pane uses.
///
/// A section with nothing in it is left out rather than drawn empty, and a
/// pane with no section at all is not drawn: `0 running` and `none spawned`
/// are rows the operator reads to learn nothing.
///
/// The main view does not draw it: what it lists running is drawn at the foot
/// of the transcript instead (see [`live_rows`]), where the operator reads
/// what the session is doing. It is public so that a view of its own can draw
/// it whole — its sections, their folding and the tool mix — and the tests do.
pub fn draw_activity(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    if !has_activity(app) {
        app.pane_not_drawn(Pane::Activity);
        return;
    }
    draw_scrolling_pane(
        frame,
        area,
        app,
        Pane::Activity,
        "Activity",
        theme,
        activity_rows,
    );
}

/// Whether the Activity pane has anything to show: a sub-agent or a shell
/// command running, or a tool called.
fn has_activity(app: &App) -> bool {
    agents_at_work(app)
        || !app.running_shells().is_empty()
        || !app.session().tools().by_name.is_empty()
}

/// Whether any agent is at work: a sub-agent of the session's, or an agent
/// in a process of its own.
fn agents_at_work(app: &App) -> bool {
    app.agents().iter().any(SubAgent::is_running) || !app.separate_agents().is_empty()
}

/// Every row the Activity pane has, folded sections included as their header
/// alone, and sections with nothing in them left out.
fn activity_rows(app: &App, width: usize, theme: &Theme) -> PaneRows {
    let session = app.session();
    let mut rows = PaneRows::default();
    if agents_at_work(app) {
        rows.section(Section::SubAgents, agent_rows(app, session, width, theme));
    }
    let shells = app.running_shells();
    if !shells.is_empty() {
        rows.section(Section::Shells, shell_rows(app, &shells, width, theme));
    }
    if !session.tools().by_name.is_empty() {
        rows.section(Section::Tools, tool_rows(app, session, width, theme));
    }
    rows
}

/// The shell commands running now: a row each with what it runs and how
/// long it has run, and under it, where the same command ran to the end
/// earlier in the session, a bar of this run's time against that one's.
///
/// The backend says nothing of a command's progress until it ends, so the
/// bar is the clock against the last run, said as `~` and named as such,
/// and never claims to be the command's own count. A command the agent is
/// waiting on opens with `$`, one the backend moved to the background with
/// `&`, as a shell writes them.
fn shell_rows(
    app: &App,
    shells: &[crate::app::RunningShell],
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let folded = app.folded(Section::Shells);
    let mut rows = vec![section_header(
        folded,
        "Shells",
        vec![Figure::lead(
            0,
            Span::styled(
                format!("{} running", shells.len()),
                Style::new().fg(theme.fg),
            ),
        )],
        width,
        theme,
    )];
    if folded {
        return rows;
    }
    for shell in shells {
        let ran = shell
            .since
            .zip(app.stamp())
            .and_then(|(since, now)| now.since(since));
        rows.push(shell_row(shell, ran, width, theme));
        if let Some(line) = ran
            .zip(shell.last_run)
            .and_then(|(ran, last)| shell_progress(ran, last, width, theme))
        {
            rows.push(line);
        }
    }
    rows
}

/// `$ cargo test --workspace     1m 12s`: what a shell command runs, cut to
/// fit, and how long it has run at the pane's right edge, or `running` where
/// the shell has no clock to say.
fn shell_row(
    shell: &crate::app::RunningShell,
    ran: Option<std::time::Duration>,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let mark = match shell.background {
        true => "& ",
        false => "$ ",
    };
    let time = ran.map_or_else(|| "running".to_owned(), clock::spent);
    let room = width.saturating_sub(text::width(mark) + 1 + text::width(&time));
    let command = text::truncate(&shell.command, room);
    let pad = room.saturating_sub(text::width(&command));
    Line::from(vec![
        Span::styled(mark, Style::new().fg(theme.hot).bold()),
        Span::styled(command, Style::new().fg(theme.fg)),
        Span::raw(" ".repeat(pad + 1)),
        Span::styled(time, Style::new().fg(theme.hot)),
    ])
}

/// `  ▓▓▓▓░░░░░░ ~40% of last 2m 30s`: a running command's time against the
/// last whole run of the same command, full and `past last 2m 30s` once it
/// has gone on longer. `None` where the pane has no room for a bar.
fn shell_progress(
    ran: std::time::Duration,
    last: std::time::Duration,
    width: usize,
    theme: &Theme,
) -> Option<Line<'static>> {
    let share = match last.as_millis() {
        0 => 1.0,
        last => ran.as_millis() as f64 / last as f64,
    };
    let said = match share >= 1.0 {
        true => format!("past last {}", clock::took(last)),
        false => format!(
            "~{}% of last {}",
            (share * 100.0).floor(),
            clock::took(last)
        ),
    };
    let cells = width
        .saturating_sub(text::width(ROW_INDENT) + 1 + text::width(&said))
        .min(SHELL_BAR);
    if cells < SHELL_BAR_LEAST {
        return None;
    }
    let (filled, track) = crate::meter::meter(share.min(1.0), cells);
    Some(Line::from(vec![
        Span::raw(ROW_INDENT),
        Span::styled(filled, Style::new().fg(theme.hot)),
        Span::styled(track, Style::new().fg(theme.dim)),
        Span::styled(format!(" {said}"), Style::new().fg(theme.dim)),
    ]))
}

/// The longest a shell command's bar is drawn.
const SHELL_BAR: usize = 12;

/// The shortest a shell command's bar is drawn: fewer cells than this read
/// as no bar at all, and the time on the row above already says the rest.
const SHELL_BAR_LEAST: usize = 4;

/// What the sub-agents section says about itself: how many are running, how
/// many were spawned in all, and how many failed.
///
/// A count that is zero is left out rather than drawn: `0 failed` is a line
/// the operator has to read to learn nothing. Where the pane is narrow what is
/// running now is kept longest, and what failed after it: the total spawned,
/// the cancellations and the agents the session ended under are history the
/// rows below already tell.
fn agent_summary(session: &SessionState, theme: &Theme) -> Vec<Figure> {
    agent_figures(
        session.running_agents().len(),
        session.agents_spawned(),
        session.agents_failed(),
        (session.agents_cancelled(), session.agents_interrupted()),
        theme,
    )
}

/// The section's figures, from its counts: the cancelled and the cut short
/// travel together because they are drawn at the same rank.
fn agent_figures(
    running: usize,
    spawned: u64,
    failed: u64,
    (cancelled, interrupted): (u64, u64),
    theme: &Theme,
) -> Vec<Figure> {
    let dim = Style::new().fg(theme.dim);
    let mut figures = vec![
        Figure::lead(
            0,
            Span::styled(format!("{running} running"), Style::new().fg(theme.fg)),
        ),
        Figure::after(" · ", 3, Span::styled(format!("{spawned} spawned"), dim)),
    ];
    for (count, word, rank) in [
        (failed, "failed", 1),
        (cancelled, "cancelled", 2),
        (interrupted, "cut short", 2),
    ] {
        if count > 0 {
            figures.push(Figure::after(
                " · ",
                rank,
                Span::styled(format!("{count} {word}"), dim),
            ));
        }
    }
    figures
}

/// A running sub-agent per row: its face, its tag — the word the
/// transcript's rows name it by — what it was spawned to do, a few words of
/// what it is doing, the model it answers with, and how long it has run on
/// the right.
///
/// Only what is running is listed. An agent that finished, failed or was
/// cancelled, or that the session ended under, leaves the list, and the
/// header's counts are where it went: in a long session a list of every
/// agent spawned buries the ones at work under the ones that stopped.
///
/// Every column is the list's and not the row's, so each starts in one place
/// on every row. The model is drawn only where the agent's own messages named
/// one, by its family where no other listed agent's model shares it, and its
/// cell is blank where none did.
///
/// What it is doing is what it is on in the task's words where it wrote any,
/// and otherwise its open call said briefly ([`App::agent_focus`]); an agent
/// nothing is known of leaves its cell blank.
fn agent_rows(
    app: &App,
    session: &SessionState,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let folded = app.folded(Section::SubAgents);
    let mut rows = vec![section_header(
        folded,
        "Sub-agents",
        agent_summary(session, theme),
        width,
        theme,
    )];
    if folded {
        return rows;
    }
    rows.extend(running_agent_rows(app, width, theme));
    rows
}

/// A row for each sub-agent running now, and then for each agent at work in
/// a process of its own: see [`agent_rows`]. Nothing where none is running.
///
/// One in a process of its own is an agent to whoever reads the list, named
/// by the program it is and by its prompt. What it is doing is its own
/// process's to know, so its row leaves that blank.
///
/// Each row ends in how long the agent has run. How many calls it has made
/// is not said while it runs, since the count says nothing of how far along
/// it is and takes cells from what it is doing; the row it leaves as it ends
/// says it.
fn running_agent_rows(app: &App, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    // Tagged among every agent the session spawned, so that an agent keeps
    // the tag the transcript names it by when another one stops.
    let (running, tags): (Vec<&SubAgent>, Vec<&String>) = app
        .agents()
        .iter()
        .zip(app.agent_tags())
        .filter(|(agent, _)| agent.is_running())
        .unzip();
    let separate = app.separate_agents();
    let models = agent_models(
        running
            .iter()
            .map(|agent| agent.model.as_deref())
            .chain(separate.iter().map(|agent| agent.model.as_deref())),
    );
    let doing: Vec<Option<String>> = running
        .iter()
        .map(|agent| app.agent_focus(&agent.id))
        .collect();
    let sub_agents = running
        .into_iter()
        .zip(tags)
        .zip(doing)
        .map(|((agent, tag), doing)| (tag.as_str(), agent.task(), doing, agent.at));
    let processes = separate.iter().map(|agent| {
        let since = Some(agent.since);
        (agent.tag.as_str(), agent.task.as_str(), None, since)
    });
    let lines: Vec<AgentLine<'_>> = sub_agents
        .chain(processes)
        .zip(models)
        .enumerate()
        .map(|(seat, ((tag, task, doing, since), model))| AgentLine {
            face: agent_face(app.stamp(), seat),
            tag,
            task,
            doing,
            model,
            ran: agent_ran(since, app.stamp()),
        })
        .collect();
    let columns = AgentColumns::of(&lines).fitted(width);
    lines
        .iter()
        .map(|line| agent_row(line, columns, theme))
        .collect()
}

/// A sub-agent's face, which opens its row: a robot's head, so an agent
/// reads apart from a shell command's `$` at a glance. It blinks now and
/// then by the clock the shell last read, each agent at its `seat` in the
/// list a little after the one above, so a list of them does not blink as
/// one. Without a clock — a log read back that kept no times — it does not.
fn agent_face(now: Option<Stamp>, seat: usize) -> &'static str {
    let Some(millis) = now.and_then(|now| {
        now.at()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|since| since.as_millis())
    }) else {
        return AGENT_FACE;
    };
    let offset = u128::try_from(seat)
        .unwrap_or(0)
        .saturating_mul(BLINK_STAGGER_MS);
    let phase = millis.saturating_add(offset) % BLINK_EVERY_MS;
    match (BLINK_AT_MS..BLINK_AT_MS + BLINK_FOR_MS).contains(&phase) {
        true => AGENT_BLINK,
        false => AGENT_FACE,
    }
}

/// A sub-agent's face with its eyes open, and shut.
const AGENT_FACE: &str = "[•_•]";
const AGENT_BLINK: &str = "[-_-]";

/// How often a face blinks, when in that span its eyes shut, how long they
/// stay shut — two frames of the loop's tenth of a second, so a blink is
/// seen rather than flickered — and how far apart two agents' blinks fall.
///
/// The blink is off the whole second so that a picture of the screen taken
/// at a round moment shows the first agent's eyes open.
const BLINK_EVERY_MS: u128 = 4_000;
const BLINK_AT_MS: u128 = 1_700;
const BLINK_FOR_MS: u128 = 200;
const BLINK_STAGGER_MS: u128 = 1_300;

/// What one agent's row says, as [`agent_row`] lays it out.
struct AgentLine<'a> {
    face: &'static str,
    tag: &'a str,
    task: &'a str,
    doing: Option<String>,
    model: Option<String>,
    /// How long it has run.
    ran: String,
}

/// The columns every agent's row is drawn in.
#[derive(Debug, Clone, Copy)]
struct AgentColumns {
    tag: usize,
    task: usize,
    doing: usize,
    model: usize,
    ran: usize,
}

impl AgentColumns {
    /// The columns wide enough for every one of `lines`.
    ///
    /// What an agent is doing changes with every call it makes, so its
    /// column is as wide whatever it says: one as wide as its words would
    /// move every column after it a few times a second.
    fn of(lines: &[AgentLine<'_>]) -> Self {
        let widest = |cell: &dyn Fn(&AgentLine<'_>) -> usize| lines.iter().map(cell).max();
        let column = |cell: &dyn Fn(&AgentLine<'_>) -> usize| widest(cell).unwrap_or(0);
        let some_doing = lines.iter().any(|line| line.doing.is_some());
        Self {
            tag: column(&|line| text::width(line.tag)),
            task: column(&|line| text::width(line.task)),
            doing: if some_doing { AGENT_DOING_WANTED } else { 0 },
            model: column(&|line| line.model.as_deref().map_or(0, text::width)),
            ran: column(&|line| text::width(&line.ran)),
        }
    }

    /// The columns in a row `width` wide, filling it: the task has the room
    /// it needs and what the agent is doing the rest of the row.
    ///
    /// Where there is not room for both, the task narrows first, to
    /// [`AGENT_LABEL_LEAST`], and no further: a row that names the model and
    /// not what the agent is for says nothing about which agent it is. Then
    /// the model gives way, since what the agent is doing is worth more than
    /// which model does it, once that would have under [`AGENT_DOING_FAIR`];
    /// and under [`AGENT_DOING_LEAST`] it gives way itself, the model drawn
    /// again where it fits without it.
    fn fitted(self, width: usize) -> Self {
        let room = |model: usize| {
            width.saturating_sub(
                AGENT_GLYPH
                    + self.tag
                    + AGENT_GAP
                    + gapped(model)
                    + text::width(AGENT_RAN_GAP)
                    + self.ran,
            )
        };
        let shared = |model: usize, least: usize| {
            let room = room(model).checked_sub(2 * AGENT_GAP + text::width(AGENT_DOING_MARK))?;
            let most = room.saturating_sub(self.doing).max(AGENT_LABEL_LEAST);
            let task = self.task.min(most);
            let doing = room.checked_sub(task).filter(|&doing| doing >= least)?;
            Some(Self {
                task,
                doing,
                model,
                ..self
            })
        };
        let alone = |model: usize| Self {
            task: room(model),
            doing: 0,
            model,
            ..self
        };
        let both = match self.doing {
            0 => None,
            _ => shared(self.model, AGENT_DOING_FAIR).or_else(|| shared(0, AGENT_DOING_LEAST)),
        };
        both.unwrap_or_else(|| match room(self.model) >= AGENT_LABEL_LEAST {
            true => alone(self.model),
            false => alone(0),
        })
    }
}

/// A column and the gap before it, or nothing for a column not drawn.
fn gapped(column: usize) -> usize {
    match column {
        0 => 0,
        column => AGENT_GAP + column,
    }
}

/// One agent's row, in `columns`.
fn agent_row(line: &AgentLine<'_>, columns: AgentColumns, theme: &Theme) -> Line<'static> {
    let cell = |said: &str, column: usize| text::pad(&text::truncate(said, column), column);
    let agent = Style::new().fg(theme.agent);
    let dim = Style::new().fg(theme.dim);
    let mut row = vec![
        Span::styled(line.face, agent.bold()),
        Span::raw(AGENT_SPACE),
        Span::styled(cell(line.tag, columns.tag), agent),
        Span::raw(AGENT_SPACE),
        Span::styled(cell(line.task, columns.task), Style::new().fg(theme.fg)),
    ];
    if columns.doing > 0 {
        let mark = match line.doing {
            Some(_) => AGENT_DOING_MARK,
            None => " ",
        };
        row.push(Span::styled(format!(" {mark}{AGENT_SPACE}"), agent));
        let doing = line.doing.as_deref().unwrap_or_default();
        row.push(Span::styled(cell(doing, columns.doing), dim));
    }
    if columns.model > 0 {
        let model = line.model.as_deref().unwrap_or_default();
        row.push(Span::styled(
            format!(" {}", cell(model, columns.model)),
            dim,
        ));
    }
    row.push(Span::styled(
        format!("{AGENT_RAN_GAP}{:>width$}", line.ran, width = columns.ran),
        agent,
    ));
    Line::from(row)
}

/// What each agent's model is called on its row, in the pane's order: its
/// family — `opus`, `sonnet` — where no other agent's model is of the same
/// family, and the Usage pane's short name where one is.
fn agent_models<'a>(models: impl Iterator<Item = Option<&'a str>>) -> Vec<Option<String>> {
    let models: Vec<Option<&str>> = models.collect();
    let mut labels = usage::families(models.iter().copied().flatten()).into_iter();
    models
        .iter()
        .map(|model| model.and_then(|_| labels.next()))
        .collect()
}

/// How long an agent has run, where the shell has both the moment it
/// started and the moment it is drawing at. A session read back from a log
/// that kept no times has neither, and an em dash is what there is to say.
fn agent_ran(since: Option<Stamp>, now: Option<Stamp>) -> String {
    match since.zip(now).and_then(|(at, now)| now.since(at)) {
        Some(ran) => clock::spent(ran),
        None => NO_FIGURE.to_owned(),
    }
}

/// The face a sub-agent row opens with, and the space after it: both faces
/// are as wide, so a blink moves nothing.
const AGENT_GLYPH: usize = 6;

/// What stands before what an agent is doing, setting it off from its task.
const AGENT_DOING_MARK: &str = "▸";

/// What stands between how many calls an agent has made and how long it has
/// run: no mark, since each is right-aligned in a column of its own.
const AGENT_RAN_GAP: &str = "  ";

/// The room what an agent is doing is given before a long task narrows for
/// it: a glance, not the call, whose own row says it whole.
const AGENT_DOING_WANTED: usize = 24;

/// The least of what an agent is doing the model is drawn beside.
const AGENT_DOING_FAIR: usize = 20;

/// The least of what an agent is doing its row narrows it to before giving
/// it up: fewer cells than this say a verb and nothing it is done to.
const AGENT_DOING_LEAST: usize = 10;

/// What stands between one column of an agent's row and the next.
const AGENT_SPACE: &str = " ";

/// How wide [`AGENT_SPACE`] is.
const AGENT_GAP: usize = AGENT_SPACE.len();

/// The least of an agent's task its model is drawn beside: fewer cells than
/// this and the model is left off.
const AGENT_LABEL_LEAST: usize = 12;

/// The Changes pane: the branch, and what the repository says the working
/// tree holds that is not committed — whoever changed it.
fn draw_changes(frame: &mut Frame, area: Rect, app: &mut App, theme: &Theme) {
    draw_scrolling_pane(
        frame,
        area,
        app,
        Pane::Changes,
        "Changes",
        theme,
        changes_rows,
    );
}

/// One of the two panes that scroll and hold folding sections.
///
/// The drawing is in two halves: the rows are listed whole, which is what lets
/// the pane know how far it can be scrolled, and then the height the pane got
/// decides which of them the operator sees. A row that waits on
/// [`PaneRow::line`] is laid out only once it is one of those, so a working
/// tree of fifty thousand files costs a frame what a screenful does.
fn draw_scrolling_pane(
    frame: &mut Frame,
    area: Rect,
    app: &mut App,
    which: Pane,
    title: &str,
    theme: &Theme,
    rows: fn(&App, usize, &Theme) -> PaneRows,
) {
    let border = Border::of(app.focus() == Focus::Pane(which), theme);
    let block = pane(title, border, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let width = usize::from(inner.width);
    let PaneRows { rows, headers } = rows(app, width, theme);
    let held = rows.len();
    let height = usize::from(inner.height);
    app.measured_pane(which, inner, held, height);
    app.measured_sections(which, headers.clone());
    let at = app.pane_scroll(which);
    // Only what is on screen is laid out, and handed over from its first row
    // rather than scrolled to, which also leaves no `u16` offset to run out.
    let mut shown: Vec<Line<'static>> = rows
        .into_iter()
        .skip(at)
        .take(height)
        .map(|row| row.line(app, width, theme))
        .collect();
    if let Some(cursor) = app.section_cursor(which) {
        mark_cursor(&mut shown, at, &headers, cursor);
    }

    frame.render_widget(Paragraph::new(shown), inner);
    // The same treatment the transcript gets. A terminal has no pointer to
    // hover a pane with and nothing else to hint that one scrolls, so a pane
    // that scrolled invisibly would be a pane nobody scrolled, and the rows
    // below the fold might as well not be drawn.
    draw_scrollbar(
        frame,
        inner,
        (area.right().saturating_sub(1), border),
        (at, held, usize::from(inner.height)),
        theme,
    );
}

/// A scrolling pane's rows, with the row each section's header is on.
#[derive(Default)]
struct PaneRows {
    rows: Vec<PaneRow>,
    headers: Vec<(Section, usize)>,
}

impl PaneRows {
    /// Rows that belong to no section, such as the branch above them.
    fn extend(&mut self, rows: impl IntoIterator<Item = Line<'static>>) {
        self.rows.extend(rows.into_iter().map(PaneRow::Drawn));
    }

    /// A row that is a section's header, at the next row.
    fn header(&mut self, section: Section, line: Line<'static>) {
        self.headers.push((section, self.rows.len()));
        self.rows.push(PaneRow::Drawn(line));
    }

    /// A stop for the section cursor at the next row, which is laid out
    /// once it is on screen.
    fn stop(&mut self, section: Section) {
        self.headers.push((section, self.rows.len()));
    }

    /// A section's rows, the first of which is its header.
    fn section(&mut self, section: Section, rows: Vec<Line<'static>>) {
        self.section_of(section, rows.into_iter().map(PaneRow::Drawn).collect());
    }

    /// A section's rows, some of which may wait to be laid out until they are
    /// on screen; the first is its header.
    fn section_of(&mut self, section: Section, rows: Vec<PaneRow>) {
        if !rows.is_empty() {
            self.headers.push((section, self.rows.len()));
        }
        self.rows.extend(rows);
    }
}

/// One row of a scrolling pane, laid out already or once it is on screen.
enum PaneRow {
    /// A row laid out as it was listed.
    Drawn(Line<'static>),
    /// A file of the working tree, by where it is in the repository's list,
    /// with how many directories it hangs under, the bytes of its path they
    /// already said and the columns every file's counts are drawn in.
    WorkingFile {
        at: usize,
        depth: usize,
        under: usize,
        columns: Columns,
    },
}

impl PaneRow {
    /// The row as drawn, `width` cells wide.
    fn line(self, app: &App, width: usize, theme: &Theme) -> Line<'static> {
        match self {
            PaneRow::Drawn(line) => line,
            PaneRow::WorkingFile {
                at,
                depth,
                under,
                columns,
            } => match app.repo().working.get(at) {
                Some(file) => working_file_row(
                    (file, file_tag(file)),
                    (depth, under),
                    columns,
                    width,
                    theme,
                ),
                None => Line::default(),
            },
        }
    }
}

/// Draws the section cursor: the header's marker and name as a solid bar.
/// `shown` are the rows on screen, the first of them the pane's row `from`.
///
/// Reversed rather than painted, so the cursor
/// is there on a terminal with no colour.
fn mark_cursor(
    shown: &mut [Line<'static>],
    from: usize,
    headers: &[(Section, usize)],
    cursor: Section,
) {
    let span = headers
        .iter()
        .find(|(section, _)| *section == cursor)
        .and_then(|(_, row)| row.checked_sub(from))
        .and_then(|row| shown.get_mut(row))
        .and_then(|line| {
            line.spans
                .iter_mut()
                .find(|span| !span.content.trim().is_empty())
        });
    if let Some(span) = span {
        span.style = span.style.add_modifier(Modifier::REVERSED);
    }
}

/// Every row the pane has, the working tree folded to its header alone.
///
/// A directory that is not a repository has no branch and no working tree,
/// and a section drawn empty would say it had nothing changed rather than
/// that there is no repository to have changed anything; the pane says so in
/// a line instead of standing empty.
fn changes_rows(app: &App, width: usize, theme: &Theme) -> PaneRows {
    let repo = app.repo();
    let mut rows = PaneRows::default();
    match &repo.branch {
        Some(branch) => {
            rows.extend([branch_row(branch, repo, width, theme)]);
            working_tree_rows(app, repo, width, theme, &mut rows);
            commit_rows(app, repo, width, theme, &mut rows);
            pull_request_rows(app, repo, width, theme, &mut rows);
        }
        None => rows.extend([Line::from(Span::styled(
            text::truncate(NOT_A_REPOSITORY, width),
            Style::new().fg(theme.dim),
        ))]),
    }
    rows
}

/// The commits made on the branch since the session began, the newest first
/// within each group of [`commit_group_rows`]: a row each of its short hash,
/// when it was committed and its subject, cut to fit, each a stop for the
/// section cursor that Enter opens whole. A session that has made none has
/// no section, rather than one saying so.
///
/// The subject is drawn without the conventional prefix — `feat(tui): ` —
/// which says what kind of change it was rather than what changed, and takes
/// the columns of a pane a third of the screen wide that the rest needs.
fn commit_rows(
    app: &App,
    repo: &crate::app::Repo,
    width: usize,
    theme: &Theme,
    rows: &mut PaneRows,
) {
    if repo.commits.is_empty() {
        return;
    }
    let folded = app.folded(Section::Commits);
    let summary = vec![Figure::lead(
        0,
        Span::styled(
            format!("{} this session", repo.commits.len()),
            Style::new().fg(theme.fg),
        ),
    )];
    rows.header(
        Section::Commits,
        section_header(folded, "Commits", summary, width, theme),
    );
    if folded {
        return;
    }
    for standing in Standing::ALL {
        commit_group_rows(app, (repo, standing), width, theme, rows);
    }
}

/// `▾ not pushed  3` and the commits that stand there under it: a group of
/// its own for what is on this machine alone, what is pushed and what is
/// merged, so a long session's history folds into a row while what is left
/// to push stays listed. A group nothing stands in has no row.
fn commit_group_rows(
    app: &App,
    (repo, standing): (&crate::app::Repo, Standing),
    width: usize,
    theme: &Theme,
    rows: &mut PaneRows,
) {
    let commits: Vec<&crate::app::Commit> = repo
        .commits
        .iter()
        .filter(|commit| commit.standing == standing)
        .collect();
    if commits.is_empty() {
        return;
    }
    let section = Section::CommitGroup(standing);
    let folded = app.folded(section.clone());
    rows.header(
        section,
        commit_group_row(
            (folded, &standing_said(standing, repo), commits.len()),
            width,
            theme,
        ),
    );
    if folded {
        return;
    }
    for commit in commits {
        rows.header(
            Section::Commit(commit.id.clone()),
            commit_row(app, commit, width, theme),
        );
    }
}

/// The checked-out branch's pull requests, as `gh` answered for them: a row
/// each of its number, its state in a word and its title, cut to fit, under a
/// header counting the open and the merged. Nothing where they were never
/// asked for; the header alone, saying so, while they are asked for, where
/// there are none and where they could not be read.
fn pull_request_rows(
    app: &App,
    repo: &crate::app::Repo,
    width: usize,
    theme: &Theme,
    rows: &mut PaneRows,
) {
    // What the header has room for beside its marker and name, so that why
    // they could not be read is cut to it rather than left off whole.
    let room = width.saturating_sub(text::width("▸ Pull requests  "));
    let said = |text: &str| said_dim(&text::truncate(text, room), theme);
    let (summary, pulls) = match &repo.pulls {
        PullRequests::Unasked => return,
        PullRequests::Asking => (said("asking gh…"), &[][..]),
        PullRequests::Failed(why) => (said(why), &[][..]),
        PullRequests::Read(pulls) if pulls.is_empty() => (said("none"), &[][..]),
        PullRequests::Read(pulls) => (pull_request_counts(pulls, theme), pulls.as_slice()),
    };
    let folded = app.folded(Section::PullRequests);
    rows.header(
        Section::PullRequests,
        section_header(folded, "Pull requests", summary, width, theme),
    );
    if folded {
        return;
    }
    rows.extend(
        pulls
            .iter()
            .map(|pull| pull_request_row(pull, width, theme)),
    );
}

/// A header's one figure, `text` in the dim colour.
fn said_dim(text: &str, theme: &Theme) -> Vec<Figure> {
    vec![Figure::lead(
        0,
        Span::styled(text.to_owned(), Style::new().fg(theme.dim)),
    )]
}

/// `2 open · 1 merged`: how many of `pulls` are open, drafts among them, and
/// how many merged; the closed are only listed.
fn pull_request_counts(pulls: &[PullRequest], theme: &Theme) -> Vec<Figure> {
    let open = pulls
        .iter()
        .filter(|pull| matches!(pull.state, PullState::Open | PullState::Draft))
        .count();
    let merged = pulls
        .iter()
        .filter(|pull| pull.state == PullState::Merged)
        .count();
    let figures: Vec<Figure> = [(open, "open", theme.add), (merged, "merged", theme.tool)]
        .into_iter()
        .filter(|(count, _, _)| *count > 0)
        .enumerate()
        .map(|(at, (count, word, colour))| {
            let span = Span::styled(format!("{count} {word}"), Style::new().fg(colour));
            match at {
                0 => Figure::lead(0, span),
                _ => Figure::after(" · ", 1, span),
            }
        })
        .collect();
    match figures.is_empty() {
        true => said_dim("none open", theme),
        false => figures,
    }
}

/// `#31 open fix the branch's own`: one pull request's row.
fn pull_request_row(pull: &PullRequest, width: usize, theme: &Theme) -> Line<'static> {
    let (word, colour) = match pull.state {
        PullState::Draft => ("draft", theme.dim),
        PullState::Open => ("open", theme.add),
        PullState::Merged => ("merged", theme.tool),
        PullState::Closed => ("closed", theme.dim),
    };
    let number = text::truncate(
        &format!("#{}", pull.number),
        width.saturating_sub(ROW_INDENT.len()),
    );
    let word = text::truncate(
        &format!(" {word}"),
        width.saturating_sub(ROW_INDENT.len() + text::width(&number)),
    );
    let room =
        width.saturating_sub(ROW_INDENT.len() + text::width(&number) + text::width(&word) + 1);
    Line::from(vec![
        Span::raw(ROW_INDENT),
        Span::styled(number, Style::new().fg(theme.warn)),
        Span::styled(word, Style::new().fg(colour)),
        Span::raw(" "),
        Span::styled(
            text::truncate(unprefixed(&pull.title), room),
            Style::new().fg(theme.fg),
        ),
    ])
}

/// What a group of commits is called: where they stand.
fn standing_said(standing: Standing, repo: &crate::app::Repo) -> String {
    match (standing, &repo.merged_into) {
        (Standing::Local, _) => "not pushed".to_owned(),
        (Standing::Pushed, _) => "pushed".to_owned(),
        (Standing::Merged, Some(into)) => format!("merged into {into}"),
        (Standing::Merged, None) => "merged".to_owned(),
    }
}

/// `  ▾ not pushed  3`: a group's header, drawn as a directory of the
/// working tree is, under the section it is part of.
fn commit_group_row(
    (folded, name, count): (bool, &str, usize),
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let marker = match folded {
        true => "▸ ",
        false => "▾ ",
    };
    let count = format!("  {count}");
    let room = width.saturating_sub(ROW_INDENT.len() + text::width(marker) + text::width(&count));
    Line::from(vec![
        Span::raw(ROW_INDENT),
        Span::styled(
            format!("{marker}{}", text::truncate(name, room)),
            Style::new().fg(theme.dim),
        ),
        Span::styled(
            text::truncate(
                &count,
                width.saturating_sub(ROW_INDENT.len() + text::width(marker)),
            ),
            Style::new().fg(theme.fg),
        ),
    ])
}

/// What a commit's row is indented by: under its group's header.
const COMMIT_INDENT: &str = "    ";

/// `1f3706d 14:05 record no session…`: one commit's row, its time a clock
/// time today and a weekday's on another day, as [`clock::past`] says it.
/// The hash is drawn hot where the commit is on this machine alone, which is
/// what the operator still has to push.
fn commit_row(
    app: &App,
    commit: &crate::app::Commit,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let hash = text::truncate(&commit.hash, width.saturating_sub(COMMIT_INDENT.len()));
    let when = commit_time(app, commit).map(|when| format!(" {when}"));
    let when = text::truncate(
        when.as_deref().unwrap_or_default(),
        width.saturating_sub(COMMIT_INDENT.len() + text::width(&hash)),
    );
    let room =
        width.saturating_sub(COMMIT_INDENT.len() + text::width(&hash) + text::width(&when) + 1);
    let hashed = match commit.standing {
        Standing::Local => theme.hot,
        Standing::Pushed => theme.warn,
        Standing::Merged => theme.dim,
    };
    Line::from(vec![
        Span::raw(COMMIT_INDENT),
        Span::styled(hash, Style::new().fg(hashed)),
        Span::styled(when, Style::new().fg(theme.dim)),
        Span::raw(" "),
        Span::styled(
            text::truncate(unprefixed(&commit.subject), room),
            Style::new().fg(theme.fg),
        ),
    ])
}

/// When `commit` was committed, as its row says it: `None` where the
/// repository or the clock cannot say. A committer's clock a little ahead of
/// this machine's still names the time it gave, rather than nothing.
fn commit_time(app: &App, commit: &crate::app::Commit) -> Option<String> {
    let now = app.stamp()?;
    let at = app.moment(commit.at?)?;
    clock::past(now, at).or_else(|| clock::upcoming(now, at))
}

/// `subject` without the conventional-commit prefix it opens with — a type,
/// a scope in parentheses, a `!` and the colon and space after them — or
/// whole where it opens with none.
pub(crate) fn unprefixed(subject: &str) -> &str {
    let Some((prefix, rest)) = subject.split_once(": ") else {
        return subject;
    };
    let prefix = prefix.strip_suffix('!').unwrap_or(prefix);
    let (kind, scope) = match prefix.split_once('(') {
        Some((kind, scope)) => (kind, scope.strip_suffix(')')),
        None => (prefix, Some("")),
    };
    let is_type = !kind.is_empty() && kind.chars().all(|c| c.is_ascii_lowercase());
    let is_scope = scope.is_some_and(|scope| !scope.contains(['(', ')']));
    match is_type && is_scope && !rest.trim().is_empty() {
        true => rest,
        false => subject,
    }
}

/// What the Changes pane says where the session is not in a repository.
const NOT_A_REPOSITORY: &str = "not a git repository";

/// What the branch row says of a branch that is neither ahead of its upstream
/// nor behind it. Not `origin`: the upstream is whatever remote the branch
/// tracks, and the repository's report does not name it.
const IN_SYNC: &str = " · in sync with upstream";

/// `⎇ main  ↑3 ↓1`: the branch, and how far it has drifted from its upstream.
///
/// A branch with no upstream carries neither figure: it is not zero commits
/// ahead of anything, it is ahead of nothing.
fn branch_row(branch: &str, repo: &crate::app::Repo, width: usize, theme: &Theme) -> Line<'static> {
    let drift = drift(repo);
    Line::from(vec![
        Span::styled(
            format!(
                "⎇ {}",
                text::truncate(branch, width.saturating_sub(2 + text::width(&drift)))
            ),
            Style::new().fg(theme.tool),
        ),
        Span::styled(drift, Style::new().fg(theme.dim)),
    ])
}

/// ` ↑3 ↓1`, or ` · in sync with upstream`: how far the branch has drifted
/// from its upstream, as the branch row says it.
fn drift(repo: &crate::app::Repo) -> String {
    // Zero in both directions is a count, so it is said; no upstream is not.
    if let (Some(0), Some(0)) = (repo.ahead, repo.behind) {
        return IN_SYNC.to_owned();
    }
    [(repo.ahead, '↑'), (repo.behind, '↓')]
        .into_iter()
        .filter_map(|(count, arrow)| match count {
            Some(0) | None => None,
            Some(count) => Some(format!(" {arrow}{count}")),
        })
        .collect()
}

/// One figure in a section header's summary — `✗ 2`, `+977`, `4s ago` — and
/// how much the operator needs it when the header cannot carry them all.
///
/// `rank` 0 is what the section is read for; a higher rank gives way first.
/// `sep` is what sets it off from the figure before it, and is dropped with
/// it, so a summary that lost a figure has no doubled or dangling separator.
#[derive(Debug, Clone)]
struct Figure {
    rank: u8,
    sep: &'static str,
    spans: Vec<Span<'static>>,
}

impl Figure {
    /// The first figure of a summary, which nothing precedes.
    fn lead(rank: u8, span: Span<'static>) -> Self {
        Self {
            rank,
            sep: "",
            spans: vec![span],
        }
    }

    /// A figure after another, set off by `sep`.
    fn after(sep: &'static str, rank: u8, span: Span<'static>) -> Self {
        Self {
            rank,
            sep,
            spans: vec![span],
        }
    }

    fn width(&self, first: bool) -> usize {
        let sep = if first { 0 } else { text::width(self.sep) };
        sep + self
            .spans
            .iter()
            .map(|span| text::width(&span.content))
            .sum::<usize>()
    }
}

/// What the figures take drawn in order, the first without its separator.
fn figures_width(figures: &[Figure]) -> usize {
    figures
        .iter()
        .enumerate()
        .map(|(i, figure)| figure.width(i == 0))
        .sum()
}

/// The figures of a summary that fit `room`, in the order they were given.
///
/// **The rule: the least important figure is dropped until the rest fit, the
/// rightmost first between two of the same rank, and a figure is kept whole or
/// not at all.** A number cut anywhere is a different number — `+14` cut to
/// `+1` is a lie — so no span is ever truncated. Dropping the whole summary
/// when it does not fit, the alternative this replaces, left a narrow pane's
/// headers reading `▾ Tools` with the failure count that is the reason to read
/// it gone along with the byte count nobody needed. Nothing marks a summary
/// that lost figures: an ellipsis would spend the columns that are short, and
/// what is left is a whole, true statement on its own.
fn narrowed(mut figures: Vec<Figure>, room: usize) -> Vec<Figure> {
    while figures_width(&figures) > room {
        let Some(least) = figures
            .iter()
            .enumerate()
            .max_by_key(|(i, figure)| (figure.rank, *i))
            .map(|(i, _)| i)
        else {
            break;
        };
        figures.remove(least);
    }
    figures
}

/// A section's header: the fold marker, its name, and what it summarises —
/// as many of the summary's figures as fit, by [`narrowed`]'s rule.
///
/// The marker is the fold's only affordance, so it is drawn whether or not the
/// section has a key: a section that is folded must say so even when the way
/// it was folded was the one key the F-key bar names.
fn section_header(
    folded: bool,
    name: &str,
    summary: Vec<Figure>,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let marker = match folded {
        true => "▸ ",
        false => "▾ ",
    };
    let mut spans = vec![Span::styled(
        format!("{marker}{name}"),
        Style::new().fg(theme.title).bold(),
    )];
    let room = width.saturating_sub(text::width(marker) + text::width(name) + 2);
    let kept = narrowed(summary, room);
    if !kept.is_empty() {
        spans.push(Span::raw("  "));
    }
    for (i, figure) in kept.into_iter().enumerate() {
        if i > 0 {
            spans.push(match figure.sep.trim().is_empty() {
                true => Span::raw(figure.sep),
                false => Span::styled(figure.sep, Style::new().fg(theme.dim)),
            });
        }
        spans.extend(figure.spans);
    }
    Line::from(spans)
}

/// What the repository measured the working tree to have changed.
///
/// These are git's figures, exact, about every file in the tree — including
/// files this session never touched — and for a file git does not track yet,
/// its lines counted as git counts them once it is added, with the file marked
/// new. They are never mixed with the session's own counts, which are a
/// different claim by a different party and have their own section below.
///
/// A file's row is left to [`PaneRow::line`], since only the rows on screen
/// are laid out.
fn working_tree_rows(
    app: &App,
    repo: &crate::app::Repo,
    width: usize,
    theme: &Theme,
    rows: &mut PaneRows,
) {
    let (added, removed) = working_counts(repo);
    let summary = match repo.read {
        false => vec![Figure::lead(
            0,
            Span::styled("—", Style::new().fg(theme.dim)),
        )],
        true => changed_figures(repo.working.len(), added, removed, theme),
    };

    let folded = app.folded(Section::WorkingTree);
    rows.header(
        Section::WorkingTree,
        section_header(folded, "Working tree", summary, width, theme),
    );
    if folded {
        return;
    }
    // Nobody has looked yet, which is not the repository saying nothing
    // changed.
    if !repo.read {
        rows.extend([Line::from("  not read yet").style(Style::new().fg(theme.dim))]);
        return;
    }
    if repo.working.is_empty() {
        rows.extend([Line::from("  nothing changed yet").style(Style::new().fg(theme.dim))]);
        return;
    }

    let columns = Columns::of(&repo.working);
    let shut = |path: &str| app.folded(Section::Directory(path.to_owned()));
    for node in app.tree().visible(shut) {
        match node {
            tree::Node::Dir(dir) => rows.header(
                Section::Directory(dir.path.clone()),
                directory_row(dir, shut(&dir.path), columns, width, theme),
            ),
            tree::Node::File { at, depth, under } => {
                if let Some(path) = app.working_path(*at) {
                    rows.stop(Section::WorkingFile(path));
                }
                rows.rows.push(PaneRow::WorkingFile {
                    at: *at,
                    depth: *depth,
                    under: *under,
                    columns,
                });
            }
        }
    }
}

/// How far a row of the working tree `depth` directories down is indented:
/// a step past the section's own indent for each directory above it, so a
/// file's name starts under its directory's.
fn tree_indent(depth: usize) -> String {
    format!("{ROW_INDENT}{}", TREE_STEP.repeat(depth))
}

/// What each directory a row of the working tree is under indents it by.
const TREE_STEP: &str = "  ";

/// A directory's row: its fold marker and its name, and, folded, how many
/// files it holds and the lines they add and remove, in the columns the
/// files' own counts are drawn in, since its files are no longer there to
/// say so.
fn directory_row(
    dir: &tree::Dir,
    folded: bool,
    columns: Columns,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let indent = tree_indent(dir.depth);
    let style = Style::new().fg(theme.dim);
    if !folded {
        let room = width.saturating_sub(text::width(&indent) + 2);
        return Line::from(vec![
            Span::raw(indent),
            Span::styled(
                format!("▾ {}", text::truncate_start(&dir.name, room)),
                style,
            ),
        ]);
    }
    let added = count('+', dir.added.0, dir.added.1);
    let removed = count('−', dir.removed.0, dir.removed.1);
    let name = format!("{}  {}", dir.name, files_said(dir.files));
    let mut row = counted_row(
        (&indent, "▸ "),
        &name,
        (Tag::None, &added, &removed),
        columns,
        width,
        theme,
    );
    if let Some(span) = row.spans.get_mut(1) {
        span.style = style;
    }
    row
}

/// The lines the working tree adds and removes across its files, as
/// `+977` and `−259`.
///
/// Git gives a binary file no line counts, and each side marks that the way
/// a file's own row does: a floor where some file had none, and a dash where
/// no file had any, never a zero standing in for the count.
fn working_counts(repo: &crate::app::Repo) -> (String, String) {
    let side = |count_of: fn(&crate::app::WorkingFile) -> Option<u64>, sign: char| {
        let lines = repo
            .working
            .iter()
            .filter_map(count_of)
            .fold(0u64, u64::saturating_add);
        count(
            sign,
            lines,
            repo.working.iter().all(|file| count_of(file).is_some()),
        )
    };
    (side(|file| file.added, '+'), side(|file| file.removed, '−'))
}

/// How a working-tree file's row is tagged: whether the repository tracks it.
fn file_tag(file: &crate::app::WorkingFile) -> Tag {
    Tag::of(file.new)
}

/// A working-tree file's row, its path less the `under` bytes the directory
/// row above it already said.
fn working_file_row(
    (file, tag): (&crate::app::WorkingFile, Tag),
    (depth, under): (usize, usize),
    columns: Columns,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    // A rename is one claim about one file, and keeps the whole of it.
    let name = file.named(under);
    counted_row(
        (&tree_indent(depth), ""),
        &name,
        (tag, &measured('+', file.added), &removed_of(file)),
        columns,
        width,
        theme,
    )
}

/// A tool's family, which is the row it is counted under.
///
/// **The rule: a tool an MCP server provides is counted under that server, and
/// every other tool under its own name.** A session reaches for one MCP server
/// a dozen ways — `Notion·search`, `Notion·fetch`, `Notion·update-page` — and
/// a row each says less about where the session spent its calls than one row
/// saying sixteen went to Notion. A backend's own tools are already the family
/// they belong to: `Bash` is `Bash`.
fn tool_family(name: &str) -> String {
    let label = crate::app::tool_label(name);
    match label.split_once('·') {
        Some((server, _)) => format!("{server}·*"),
        None => label,
    }
}

/// What the session called, and how often: a row per kind of work it did,
/// or, while the operator has asked for them, a row per family of tools.
fn tool_rows(app: &App, session: &SessionState, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let tools = session.tools();
    let folded = app.folded(Section::Tools);
    let mut rows = vec![section_header(
        folded,
        "Tools",
        tool_summary(tools, theme),
        width,
        theme,
    )];
    if folded {
        return rows;
    }

    match app.tools_by_name() {
        true => rows.extend(name_rows(tools, width, theme)),
        false => rows.extend(work_rows(tools, width, theme)),
    }
    rows
}

/// A row per family of tools, busiest first, with a bar for how it compares
/// and its own failures and refusals beside it, as a kind of work's row has.
fn name_rows(tools: &ToolTotals, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut families: BTreeMap<String, Family> = BTreeMap::new();
    let of = |counts: &BTreeMap<String, u64>, name: &str| counts.get(name).copied().unwrap_or(0);
    for (name, count) in &tools.by_name {
        let family = families.entry(tool_family(name)).or_default();
        family.calls = family.calls.saturating_add(*count);
        family.failed = family
            .failed
            .saturating_add(of(&tools.failed_by_name, name));
        family.denied = family
            .denied
            .saturating_add(of(&tools.denied_by_name, name));
        family.stopped = family
            .stopped
            .saturating_add(of(&tools.stopped_by_name, name));
    }
    let mut mix: Vec<(&String, &Family)> = families.iter().collect();
    mix.sort_by(|a, b| b.1.calls.cmp(&a.1.calls).then_with(|| a.0.cmp(b.0)));

    // The pane scrolls, so every family the session reached for gets a row.
    // The cap the Usage pane drew them under was the price of a pane sized to
    // its content; here the rows below the fold are scrolled to.
    let busiest = mix.first().map(|(_, n)| n.calls).unwrap_or(1).max(1);
    let name = mix
        .iter()
        .map(|(family, _)| text::width(family))
        .max()
        .unwrap_or(0)
        .min(BAR_NAME);
    let bar_width = bar_width(width, name);
    mix.into_iter()
        .map(|(name_of, family)| {
            let mut row = bar_line(
                (name_of, name),
                family.calls,
                family.failed,
                busiest,
                bar_width,
                theme,
            );
            push_unrun(&mut row, (family.denied, family.stopped), theme);
            row
        })
        .collect()
}

/// One family of tools' calls, and how many of them failed, were refused or
/// were stopped.
#[derive(Debug, Default)]
struct Family {
    calls: u64,
    failed: u64,
    denied: u64,
    stopped: u64,
}

/// Ends a tools row with how many of its calls were refused and how many
/// stopped, where any were: a refused call never ran and a stopped one did
/// not run to its end, and a row that counted either without saying so
/// would read as work done.
fn push_unrun(row: &mut Line<'static>, (denied, stopped): (u64, u64), theme: &Theme) {
    for (count, said) in [(denied, "denied"), (stopped, "stopped")] {
        if count > 0 {
            row.spans.push(Span::styled(
                format!(" {count} {said}"),
                Style::new().fg(theme.dim),
            ));
        }
    }
}

/// A row per kind of work, busiest first, with a bar for how it compares, its
/// own failures and refusals beside it, and under it a dim line of what did
/// the work.
fn work_rows(tools: &ToolTotals, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut mix: Vec<(&niobe_core::work::Work, &WorkTotals)> = tools.by_work.iter().collect();
    mix.sort_by(|a, b| b.1.calls.cmp(&a.1.calls).then_with(|| a.0.cmp(b.0)));
    let busiest = mix.first().map(|(_, kind)| kind.calls).unwrap_or(1).max(1);
    let name = mix
        .iter()
        .map(|(work, _)| text::width(work.label()))
        .max()
        .unwrap_or(0)
        .min(BAR_NAME);
    let bar_width = bar_width(width, name);
    let mut rows = Vec::with_capacity(mix.len() * 2);
    for (work, kind) in mix {
        let mut row = bar_line(
            (work.label(), name),
            kind.calls,
            kind.failed,
            busiest,
            bar_width,
            theme,
        );
        push_unrun(&mut row, (kind.denied, kind.stopped), theme);
        rows.push(row);
    }
    rows
}

/// How long a tools row's bar may be beside a name column `name` wide.
fn bar_width(width: usize, name: usize) -> usize {
    width
        .saturating_sub(text::width(ROW_INDENT) + name + BAR_COUNT + 2 + BAR_FAILED)
        .min(BAR_CELLS)
}

/// The tools section's header: the calls, the failures in the error colour,
/// and the rest dimmed, because a failure is the one figure in the line the
/// operator has to notice without looking for it — and so the last to give
/// way where the pane is narrow, with the bytes out the first.
fn tool_summary(tools: &ToolTotals, theme: &Theme) -> Vec<Figure> {
    let dim = Style::new().fg(theme.dim);
    let mut figures = vec![Figure::lead(
        1,
        Span::styled(
            match tools.finished {
                1 => "1 call".to_owned(),
                calls => format!("{calls} calls"),
            },
            Style::new().fg(theme.fg),
        ),
    )];
    if tools.failed > 0 {
        figures.push(Figure::after(
            " ",
            0,
            Span::styled(format!("✗ {}", tools.failed), Style::new().fg(theme.del)),
        ));
    }
    figures.push(Figure::after(
        " · ",
        2,
        Span::styled(format!("{} denied", tools.denied), dim),
    ));
    // Said only where a call was stopped, as the failures are: a stop is the
    // operator's own act, and a header that counted it among the calls
    // without saying so would read it as one that ran.
    if tools.stopped > 0 {
        figures.push(Figure::after(
            " · ",
            2,
            Span::styled(format!("{} stopped", tools.stopped), dim),
        ));
    }
    figures.push(Figure::after(
        " · ",
        3,
        Span::styled(
            format!("{} out", crate::app::human_bytes(tools.output_bytes)),
            dim,
        ),
    ));
    figures
}

/// `23 files  +977 −259`: a changes section's summary. The line counts are
/// what it is read for, so the file count gives way first; the two counts
/// share a rank, and a pane too narrow for both keeps the lines added.
fn changed_figures(files: usize, added: String, removed: String, theme: &Theme) -> Vec<Figure> {
    vec![
        Figure::lead(
            1,
            Span::styled(files_said(files), Style::new().fg(theme.fg)),
        ),
        Figure::after("  ", 0, Span::styled(added, Style::new().fg(theme.add))),
        Figure::after(" ", 0, Span::styled(removed, Style::new().fg(theme.del))),
    ]
}

/// `23 files`, `1 file`, `no files`.
fn files_said(files: usize) -> String {
    match files {
        0 => "no files".to_owned(),
        1 => "1 file".to_owned(),
        files => format!("{files} files"),
    }
}

/// A file's removed column. A file the repository does not track yet removed
/// nothing by construction, so its column is left blank rather than saying
/// `−0` as though that were a measurement.
fn removed_of(file: &crate::app::WorkingFile) -> String {
    match (file.new, file.removed) {
        (true, Some(0)) => String::new(),
        (_, removed) => measured('−', removed),
    }
}

/// One side of a file's counts as the repository reported them.
///
/// Exact, because git counts every line it reports: `+0` is a file that
/// changed by no lines and is still a changed file. The em dash is kept for
/// what nobody counted — a binary file, which git declines to count, and a new
/// file too large to read — where no number exists rather than a number
/// nobody read.
fn measured(sign: char, lines: Option<u64>) -> String {
    match lines {
        Some(lines) => format!("{sign}{lines}"),
        None => "—".to_owned(),
    }
}

/// What a row under a section header is indented by.
const ROW_INDENT: &str = "  ";

/// What a counted row says of its file between the name and the counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    /// Nothing: a file the repository already tracks, however it was changed.
    None,
    /// `new`: a file the repository does not track yet.
    New,
}

impl Tag {
    fn of(new: bool) -> Self {
        match new {
            false => Tag::None,
            true => Tag::New,
        }
    }

    /// The tag as drawn, with the space before the counts.
    fn text(self) -> &'static str {
        match self {
            Tag::None => "",
            Tag::New => "new ",
        }
    }
}

/// The cells each part of a counted row's figures takes, the same on every
/// row of a list, so the added counts end on one column and the removed on
/// another however many digits each has, as `git diff --stat` lines them up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Columns {
    tag: usize,
    added: usize,
    removed: usize,
}

impl Columns {
    /// The columns as wide as the widest of each part across `files`, each
    /// tagged as [`file_tag`] tags it.
    fn of(files: &[crate::app::WorkingFile]) -> Self {
        files.iter().fold(Columns::default(), |columns, file| {
            columns.widened(
                file_tag(file),
                &measured('+', file.added),
                &removed_of(file),
            )
        })
    }

    /// The columns widened, where they need to be, to hold one row's parts.
    fn widened(self, tag: Tag, added: &str, removed: &str) -> Self {
        Columns {
            tag: self.tag.max(text::width(tag.text())),
            added: self.added.max(text::width(added)),
            removed: self.removed.max(text::width(removed)),
        }
    }

    /// The cells all the figures take, the space between the sides included.
    fn width(self) -> usize {
        self.tag + self.added + 1 + self.removed
    }
}

/// A row whose counts keep their columns and whose name gives way.
///
/// Each count is right-aligned in its column, and the tag stands to the left
/// of the added column, so a file the repository does not track yet, which
/// removed nothing, leaves the removed column blank rather than moving its
/// added count into it.
///
/// The name loses its front rather than its tail: a path cut at the front
/// still names the file, and a count cut anywhere is a different number. The
/// tag keeps its place beside the counts for the same reason, and so does a
/// marker before the name, such as a folded directory's `▸`, which says what
/// the row is: it is drawn whole at the front of the name's span, which is
/// the span the section cursor reverses, while the indent stays a blank span
/// of its own.
fn counted_row(
    (indent, marker): (&str, &str),
    name: &str,
    (tag, added, removed): (Tag, &str, &str),
    columns: Columns,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    // A row wider than the columns it was given still draws every figure
    // whole, which is the narrower misalignment of the two.
    let columns = columns.widened(tag, added, removed);
    let counts = columns.width();
    let room = width.saturating_sub(text::width(indent) + text::width(marker) + counts + 1);
    let name = format!("{marker}{}", text::truncate_start(name, room));
    let gap = width
        .saturating_sub(text::width(indent) + counts)
        .saturating_sub(text::width(&name));
    let pad = |column: usize, part: &str| " ".repeat(column.saturating_sub(text::width(part)));

    Line::from(vec![
        Span::raw(indent.to_owned()),
        Span::styled(name, Style::new().fg(theme.fg)),
        Span::raw(" ".repeat(gap)),
        Span::styled(tag.text(), Style::new().fg(theme.dim)),
        Span::raw(pad(columns.tag, tag.text()) + &pad(columns.added, added)),
        Span::styled(added.to_owned(), Style::new().fg(theme.add)),
        Span::raw(" ".to_owned() + &pad(columns.removed, removed)),
        Span::styled(removed.to_owned(), Style::new().fg(theme.del)),
    ])
}

/// How a window's meter and share are coloured: plain, then in the theme's
/// warning colour from half gone, then in its error colour from nine tenths
/// ([`WINDOW`]).
///
/// A window gets three states where a budget gets two because the window is
/// the one the operator can do nothing about until it comes back: half gone
/// is when pacing the rest of it starts to matter, and nine tenths is when the
/// next long turn may not finish inside it. A share that is not a share — a
/// negative or a NaN, which [`window_share`] draws as a dash — is drawn plain,
/// since nothing was reported to be low.
fn window_style(window: &UsageWindow, theme: &Theme) -> Style {
    Style::new().fg(colour(window.utilization, WINDOW, theme))
}

/// The F-key bar: Esc and what it stops, then the ten keys, each sized by
/// [`crate::menu::fkey_widths`]. A key that cannot do anything in this
/// session is drawn dimmed, as its menu item is.
fn draw_fkeys(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let bar = Style::new().bg(theme.keybar_bg);
    let key_style = Style::new().fg(theme.keybar_fg).bg(theme.keybar_bg).bold();
    let label_style = Style::new().fg(theme.fkey_fg).bg(theme.fkey_bg);
    let (stop_key, stop_label) = crate::menu::STOP;
    let stopped = |able: bool| match able {
        true => label_style,
        false => label_style.add_modifier(Modifier::DIM),
    };
    let mut spans = vec![
        Span::styled(stop_key, key_style),
        // Esc is the shell's in the Terminal view, where it stops nothing.
        Span::styled(
            stop_label,
            stopped(
                app.can(crate::menu::Action::Stop)
                    && app.screen() != crate::screen::Screen::Terminal,
            ),
        ),
        Span::styled(" ", bar),
    ];

    let keys = app.fkey_labels();
    let widths = crate::menu::fkey_widths_for(area.width, &keys);
    // The views' keys are the strip of views: the one on screen in the
    // menus' accent, as the project's name is drawn on the menu row, and the
    // Session's on the theme's warning colour while it wants the operator
    // from another view, which no theme draws the view on screen in.
    let on_screen = Style::new().bg(theme.menu_hot).fg(theme.menu_bg).bold();
    let wants_eyes = Style::new().bg(theme.warn).fg(theme.pane_bg).bold();
    for (at, (((_, label, action), key), width)) in
        crate::menu::FKEYS.iter().zip(&keys).zip(widths).enumerate()
    {
        let gap = crate::menu::fkey_gap(at);
        let room = usize::from(width).saturating_sub(key.chars().count() + gap);
        let style = match action {
            crate::menu::Action::Screen(screen) if *screen == app.screen() => on_screen,
            crate::menu::Action::Screen(crate::screen::Screen::Session)
                if app.session_wants_eyes() =>
            {
                wants_eyes
            }
            _ => stopped(app.can(*action)),
        };
        spans.push(Span::styled(key.clone(), key_style));
        spans.push(Span::styled(
            text::pad(&text::truncate(label, room), room),
            style,
        ));
        spans.push(Span::styled(" ".repeat(gap), bar));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)).style(bar), area);
}

/// What the session is on, by the release an alias the operator chose runs
/// on where the backend said, so a choice reads as the model it started on
/// does.
///
/// `None` until a backend has said which model it ended up on or the operator
/// chose one: a profile names a backend, not a model, so naming one before
/// either would be a guess in the place the operator reads to know what they
/// are paying for. A model the operator has just chosen is what the session
/// is on from its next turn, and naming the one it is moving off would read
/// as a switch that did not land.
fn model_named(session: &SessionState) -> Option<&str> {
    session.model_release()
}

/// Which of a session's dollar figures are money, from what was said of how
/// it is billed.
///
/// Every place that prints the session's money — the Usage pane's rows, its
/// budget row, the budget warning and the printed summary — reads it here, so
/// that no two of them show a different part of it or name it two ways.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Billed {
    /// Billed by use throughout: the figure is money spent.
    Metered,
    /// On a flat-rate plan throughout. No money moves with the work, and
    /// what limits it is the plan's usage windows, so no dollar figure is
    /// shown: the figure the backend prints is what the work would have cost
    /// on the API, which nobody pays.
    Plan,
    /// One way for part of the session and the other way for the rest, as a
    /// session resumed under a profile billed differently is. Only the part
    /// billed by use is money, and it is the only part shown, named as a
    /// part.
    Both,
    /// Nothing said: the figure may be either, so none is shown as spent.
    Unknown,
}

impl Billed {
    /// How `session` has been billed, by every billing it was told of.
    pub fn of(session: &SessionState) -> Self {
        match (session.billing(), session.billing_changed()) {
            (Some(_), true) => Billed::Both,
            (Some(Billing::Metered), false) => Billed::Metered,
            (Some(Billing::Plan), false) => Billed::Plan,
            (None, _) => Billed::Unknown,
        }
    }

    /// The usage whose cost is money spent, which every dollar figure of
    /// `session` is drawn from: all of it where it was billed by use
    /// throughout, the metered part where it was billed both ways, and none
    /// on a plan or where nothing said.
    pub fn spent(self, session: &SessionState) -> Option<&Totals> {
        match self {
            Billed::Metered => Some(session.totals()),
            Billed::Both => Some(session.metered_totals()),
            Billed::Plan | Billed::Unknown => None,
        }
    }

    /// The usage a budget is measured against: what was spent where there
    /// is money, and otherwise every figure the backend reported, which is
    /// what the backend stops the session on even where no money moved.
    pub(crate) fn counted(self, session: &SessionState) -> &Totals {
        self.spent(session).unwrap_or_else(|| session.totals())
    }

    /// The words a dollar figure of this kind is printed after, where it is
    /// not the whole session's: `None` where it is, and where no figure is
    /// printed at all.
    pub fn qualifier(self) -> Option<&'static str> {
        match self {
            Billed::Both => Some(METERED_PART),
            Billed::Metered | Billed::Plan | Billed::Unknown => None,
        }
    }
}

/// What the money of a session billed both ways is called: the part of it
/// billed by use.
const METERED_PART: &str = "metered part";

/// The session's cost, labelled for what it is.
///
/// Each label says exactly how much is known:
///
/// * `$1.15` — every record is covered by a cost the backend reported, and
///   no sub-agent has worked since.
/// * `~$1.15` — some are not, and `prices` valued all of them, so the figure
///   is what was reported plus an estimate at published rates.
/// * `≥~$1.15` — some are not, `prices` valued the models it lists and not
///   the rest, or a sub-agent has worked since the last bill and spent what
///   no record holds, so the figure is what was reported plus the estimate
///   for what could be valued: a floor that is itself partly an estimate.
///   Counting the priced models' estimate keeps the session from reading
///   less than one of its own models' `~$` rows.
/// * `≥$1.15` — some are not and none of them could be valued, or a
///   sub-agent has worked since the last bill and nothing is owed that could
///   be, so the figure is a floor of reported money only.
/// * `unpriced` — nothing was reported and nothing could be valued.
/// * `—` — no usage record measured anything: there is none, or each owes
///   for a request only a later bill states ([`Totals::measured`]). Never a
///   zero, and never `unpriced`, which says there is something to price.
///
/// Public so that anything else printing a session's cost prints the same
/// label the Usage pane does.
pub fn session_cost(session: &SessionState, prices: Option<&dyn Prices>) -> String {
    cost_of(session.totals(), prices)
}

/// The cost of `totals`, labelled as [`session_cost`] labels a session's:
/// for a part of a session, such as what of it was billed by use.
pub fn cost_of(totals: &Totals, prices: Option<&dyn Prices>) -> String {
    if !totals.measured() {
        return "—".to_owned();
    }
    labelled(
        totals.reported_cost_usd,
        totals.cost_fully_reported(),
        value_unsettled(totals, prices),
    )
    .unwrap_or_else(|| "unpriced".to_owned())
}

/// What `totals` cost, drawn with the label [`cost_of`] gives it, and the
/// figure behind that label, which is a floor or an estimate wherever the
/// label says so. `None` where no usage record measured anything, or where
/// nothing was reported and nothing could be valued.
pub(crate) fn known_spend(totals: &Totals, prices: Option<&dyn Prices>) -> Option<(String, f64)> {
    if !totals.measured() {
        return None;
    }
    let (label, usd) = known_cost(
        totals.reported_cost_usd,
        totals.cost_fully_reported(),
        value_unsettled(totals, prices),
    )?;
    Some((label.format(usd), usd))
}

/// The least time worked a spend rate is drawn over.
///
/// Over the first seconds of a session one request's price is the whole
/// figure — a five-cent first reply ten seconds in reads eighteen dollars an
/// hour — and multiplying it up to an hour sells one request as a rate. A
/// minute of work spans several requests, where the figure starts to describe
/// the session rather than its first reply.
const RATED: std::time::Duration = std::time::Duration::from_secs(60);

/// What the session costs per hour the agent worked, labelled as the
/// session's cost is: a floor under the cost is a floor under the rate, an
/// estimate an estimated rate.
///
/// Worked, not elapsed: the idle between turns is the operator's, and a rate
/// that fell every time they stepped away would say nothing about the agent.
/// `None` wherever the time worked was not measured throughout, before a
/// minute of it, and wherever the cost has no figure — never a zero standing
/// in for a rate nobody measured.
fn spend_rate(app: &App) -> Option<String> {
    let worked = app.worked().filter(|worked| *worked >= RATED)?;
    let totals = app.session().totals();
    if !totals.measured() {
        return None;
    }
    let (label, usd) = known_cost(
        totals.reported_cost_usd,
        totals.cost_fully_reported(),
        value_unsettled(totals, app.prices()),
    )?;
    Some(label.format(usd / worked.as_secs_f64() * 3_600.0))
}

/// One model's cost, labelled the way [`session_cost`] labels the session's:
/// what was reported for it, and what `prices` makes of whatever of it no
/// reported cost covers.
///
/// An em dash where nothing reported the model's cost and nothing prices it —
/// the model's row still carries its tokens, which are measured — and a floor
/// at nothing where the backend reported it at nothing and something it has
/// not billed, a sub-agent's work or a record nothing prices, may be its.
///
/// Where the backend settled the model at nothing because another id of it
/// billed its tokens ([`billed_elsewhere`]), the row draws that id's cost
/// where the id has no row of its own and this row is the only one it
/// billed, and otherwise says which row the money is in — `in [1m]`, `in
/// us.anthropic` — since `$0.00` beside tokens that were spent reads as free.
fn model_cost(totals: &Totals, model: &str, prices: Option<&dyn Prices>) -> String {
    let reported = totals.reported_cost_by_model.get(model).copied();
    let owed = totals.unsettled.get(model);
    if reported.is_none() && owed.is_none() {
        return "—".to_owned();
    }
    if owed.is_none()
        && reported == Some(0.0)
        && let Some(billed) = billed_elsewhere(totals, model)
    {
        return match only_row_billed_by(totals, billed) {
            true => model_cost(totals, billed, prices),
            false => format!("in {}", text::controls_shown(spelled_beyond(billed, model))),
        };
    }
    // A sub-agent's work no bill has covered yet may be any model's, and no
    // row can say whose, so while there is any every row is short of it, as
    // the session's figure is.
    let short = totals.agent_work_unbilled;
    let valued = match owed.and_then(|owed| prices?.estimate_owed(owed)) {
        Some(usd) if short => Valued::Part(usd),
        Some(usd) => Valued::All(usd),
        None => Valued::Nothing,
    };
    labelled(
        reported.unwrap_or_default(),
        owed.is_none() && !short,
        valued,
    )
    .unwrap_or_else(|| match reported {
        // A cost reported as nothing is a measured zero, and what is short of
        // it a floor at that zero, not a figure nobody has.
        Some(usd) => format!("≥{}", dollars(usd)),
        None => "—".to_owned(),
    })
}

/// Another id of `model` that was reported a cost, under which the backend
/// billed what was named `model` ([`niobe_core::model::bills`]): the
/// 1M-window id beside it, where a sub-agent's messages name the family and
/// the session runs on the window, or the id a cloud provider spells it by,
/// where the messages name Anthropic's. The backend settles `model` itself
/// at nothing.
fn billed_elsewhere<'a>(totals: &'a Totals, model: &str) -> Option<&'a str> {
    totals
        .reported_cost_by_model
        .iter()
        .find(|(id, usd)| **usd > 0.0 && niobe_core::model::bills(id, model))
        .map(|(id, _)| id.as_str())
}

/// Whether `billed` spent no token of its own, so has no row to draw its
/// money on, and at most one row's tokens are of what it billed: that row
/// can draw the money as its own without another drawing it again.
fn only_row_billed_by(totals: &Totals, billed: &str) -> bool {
    let mut rows = totals.models_spent().map(|(id, _)| id);
    let billed_rows = totals
        .models_spent()
        .filter(|(id, _)| niobe_core::model::bills(billed, id))
        .count();
    !rows.any(|id| id == billed) && billed_rows <= 1
}

/// What `billed`'s id spells beyond `model`'s, the part that tells the two
/// rows apart: `[1m]` of `claude-opus-5[1m]` over `claude-opus-5`, and
/// `us.anthropic` of `us.anthropic.claude-opus-5-5` over `claude-opus-5-5`.
/// The whole id where nothing is left once the shared ends are taken off.
fn spelled_beyond<'a>(billed: &'a str, model: &str) -> &'a str {
    let front: usize = billed
        .chars()
        .zip(model.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let (rest, model_rest) = (&billed[front..], &model[front..]);
    let back: usize = rest
        .chars()
        .rev()
        .zip(model_rest.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    match rest[..rest.len() - back].trim_matches('.') {
        "" => billed,
        beyond => beyond,
    }
}

/// A cost, labelled for how much of it is known: `$` where a reported cost
/// covers all of it, `~$` where the rest was valued at published rates, `≥~$`
/// where only part of the rest was and the figure is a partly estimated floor,
/// `≥$` where none of it could be and the figure is a floor. `None` where
/// nothing was reported and nothing could be valued, which each caller words
/// its own way.
fn labelled(reported: f64, settled: bool, valued: Valued) -> Option<String> {
    known_cost(reported, settled, valued).map(|(label, usd)| label.format(usd))
}

/// How much of a cost is known, which is what its figure is prefixed with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CostLabel {
    /// Reported in full.
    Reported,
    /// Reported, and the rest valued at published rates.
    Estimate,
    /// Reported in part, and of the rest only some could be valued.
    EstimatedFloor,
    /// Reported in part, and the rest could not be valued.
    Floor,
}

impl CostLabel {
    fn format(self, usd: f64) -> String {
        let prefix = match self {
            Self::Reported => "",
            Self::Estimate => "~",
            Self::EstimatedFloor => "≥~",
            Self::Floor => "≥",
        };
        match self {
            Self::Reported | Self::Estimate if usd > 0.0 && usd < HALF_A_CENT => {
                format!("<{prefix}$0.01")
            }
            Self::EstimatedFloor | Self::Floor if usd < HALF_A_CENT => ">$0.00".to_owned(),
            Self::Reported | Self::Estimate | Self::EstimatedFloor | Self::Floor => {
                format!("{prefix}{}", dollars(usd))
            }
        }
    }
}

/// The least a figure can be and still be drawn in cents as something.
const HALF_A_CENT: f64 = 0.005;

/// `$0.75`, or `<$0.01` for money that was spent and rounds to no cents: a
/// real spend drawn as `$0.00` reads as a session that has cost nothing.
pub(crate) fn dollars(usd: f64) -> String {
    match usd > 0.0 && usd < HALF_A_CENT {
        true => "<$0.01".to_owned(),
        false => format!("${usd:.2}"),
    }
}

/// The figure [`labelled`] draws and how it is labelled, kept apart so that a
/// figure derived from the cost — a rate — carries the same label.
fn known_cost(reported: f64, settled: bool, valued: Valued) -> Option<(CostLabel, f64)> {
    if settled {
        return Some((CostLabel::Reported, reported));
    }
    match valued {
        Valued::All(estimated) => Some((CostLabel::Estimate, reported + estimated)),
        Valued::Part(estimated) => Some((CostLabel::EstimatedFloor, reported + estimated)),
        Valued::Nothing if reported == 0.0 => None,
        Valued::Nothing => Some((CostLabel::Floor, reported)),
    }
}

/// How much of the tokens no reported cost covers published rates could
/// value, and what that much comes to.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Valued {
    /// Every model owed for is priced.
    All(f64),
    /// Some models owed for are priced and some are not; the figure is the
    /// priced ones' share alone, so it understates what is owed.
    Part(f64),
    /// No model owed for is priced, or there is no price sheet.
    Nothing,
}

/// What the tokens no reported cost covers come to at published rates.
///
/// A model the sheet does not list leaves the sum short of what is owed, so it
/// is [`Valued::Part`] and read as a floor: an understated total shown as an
/// estimate is worse than an honest floor. So is every figure while a
/// sub-agent has worked since the last bill
/// ([`Totals::agent_work_unbilled`]): what it spent is in no record to value.
fn value_unsettled(totals: &Totals, prices: Option<&dyn Prices>) -> Valued {
    let Some(prices) = prices else {
        return Valued::Nothing;
    };
    let (mut sum, mut priced, mut unpriced) = (0.0, false, false);
    for owed in totals.unsettled.values() {
        match prices.estimate_owed(owed) {
            Some(usd) => {
                sum += usd;
                priced = true;
            }
            None => unpriced = true,
        }
    }
    let short = unpriced || totals.agent_work_unbilled;
    match (priced, short) {
        (_, false) => Valued::All(sum),
        (true, true) => Valued::Part(sum),
        (false, true) => Valued::Nothing,
    }
}

/// The units a token count is written in past a million: millions,
/// billions, trillions and quadrillions, as a count of things is read — the
/// giga and tera of bytes read as no number of tokens.
const COUNT_UNITS: [(u64, &str); 4] = [
    (1_000_000, "M"),
    (1_000_000_000, "B"),
    (1_000_000_000_000, "T"),
    (1_000_000_000_000_000, "Q"),
];

/// The largest of [`COUNT_UNITS`], which a count past a thousand of it is
/// written in whole: `18447Q` is the most a `u64` holds.
const LARGEST_UNIT: (u64, &str) = COUNT_UNITS[COUNT_UNITS.len() - 1];

/// `n` as [`compact`] writes it, but rounded down rather than to the
/// nearest, for a figure that is a floor: `10,763` is `10k`, not `11k`.
pub(crate) fn compact_floor(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{}k", n / 1_000),
        _ => {
            let (size, unit) = COUNT_UNITS
                .iter()
                .rev()
                .find(|&&(size, _)| n >= size)
                .copied()
                .unwrap_or(COUNT_UNITS[0]);
            let tenths = n / (size / 10);
            match tenths / 10 {
                1_000.. => format!("{}{unit}", tenths / 10),
                whole => format!("{whole}.{}{unit}", tenths % 10),
            }
        }
    }
}

/// Token counts, short enough for a column of them: thousands above ten
/// thousand, millions from the count that would round to a thousand
/// thousands — `1000k` is a million drawn in the wrong unit — and each larger
/// unit from the count that would round to a thousand of the one below, so
/// no count a `u64` holds takes more than six columns.
pub(crate) fn compact(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_499 => format!("{:.0}k", n as f64 / 1_000.0),
        _ => {
            let scaled = COUNT_UNITS
                .iter()
                .map(|&(size, unit)| (n as f64 / size as f64, unit))
                .find(|&(scaled, _)| scaled < 999.95);
            match scaled {
                Some((scaled, unit)) => format!("{scaled:.1}{unit}"),
                None => {
                    let (size, unit) = LARGEST_UNIT;
                    format!("{:.0}{unit}", n as f64 / size as f64)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use niobe_core::resources::Reading;

    /// What an answer means is dimmed under its name, but the code in it is
    /// still drawn as code: dimmed with the words, it read as the words.
    #[test]
    fn the_code_in_what_an_answer_means_keeps_the_code_colour() {
        let theme = crate::theme::classic();
        let rows = choice_rows(
            1,
            ("Optional borrows", "Like `let y = l[0]` spelled out."),
            None,
            false,
            60,
            &theme,
        );
        let spans: Vec<&Span<'_>> = rows.iter().skip(1).flat_map(|row| &row.spans).collect();
        let code = spans
            .iter()
            .find(|span| span.content.contains("let y"))
            .expect("the code span is drawn");
        assert_eq!(code.style.fg, Some(theme.code));
        let words = spans
            .iter()
            .find(|span| span.content.contains("Like"))
            .expect("the words are drawn");
        assert_eq!(words.style.fg, Some(theme.dim));
    }

    /// The goal's label on the rule is held to [`GOAL_COLUMNS`] and three
    /// quarters of it, however long the reason the check gave, so a stretch
    /// of plain rule always parts it from the prompt below; a recalled
    /// prompt's label is not held so.
    #[test]
    fn the_goal_on_the_rule_leaves_a_stretch_of_it_plain() {
        let theme = Theme::default();
        let goal = [
            niobe_core::GoalReport::Set {
                condition: "every task is done".to_owned(),
            },
            niobe_core::GoalReport::NotMet {
                reason: "only 4 of the required 20 tasks are complete ".repeat(10),
            },
        ]
        .iter()
        .fold(None, Goal::after)
        .expect("the reports set a goal");
        for (width, held) in [(200, 72), (80, 60)] {
            let rule = line_text(&divider_line(None, Some(&goal), 0, width, &theme));
            assert_eq!(text::width(&rule), usize::from(width), "{rule}");
            assert!(
                rule.starts_with("─ ◎ goal · not met after 1 check: only 4"),
                "{rule}"
            );
            let label = rule.trim_start_matches('─').trim_end_matches('─');
            assert_eq!(text::width(label), held, "{rule}");
            assert!(label.ends_with("… "), "{rule}");
        }

        let recalled = "a recalled prompt ".repeat(10);
        let rule = line_text(&divider_line(Some(recalled), None, 0, 100, &theme));
        assert_eq!(text::width(&rule), 100, "{rule}");
        assert!(
            rule.ends_with("… "),
            "a recalled prompt is cut only at the rule's end: {rule}"
        );
    }

    /// The questions the agent asked in its replies are far up the
    /// transcript once it moves on, so the rule says how many wait and
    /// where they are listed, and nothing once none does.
    #[test]
    fn the_rule_says_how_many_questions_asked_in_replies_wait_and_where_they_are() {
        let theme = Theme::default();

        let rule = line_text(&divider_line(None, None, 2, 80, &theme));
        assert_eq!(text::width(&rule), 80, "{rule}");
        assert!(
            rule.starts_with("─ ? 2 questions in replies · /questions ─"),
            "{rule}"
        );
        let one = line_text(&divider_line(None, None, 1, 80, &theme));
        assert!(one.contains("? 1 question in a reply ·"), "{one}");
        let none = line_text(&divider_line(None, None, 0, 80, &theme));
        assert_eq!(none, "─".repeat(80));
    }

    /// A row of the list is cut at the box's edge; the question under the
    /// cursor is drawn whole beneath the rows, so what is about to be
    /// answered is read in full, its choices with it.
    #[test]
    fn the_list_of_questions_shows_the_one_under_the_cursor_whole() {
        let question = format!("option A, B or C? {}I recommend C", "context ".repeat(20));
        let mut app = App::new(crate::app::Repo::default());
        app.apply(&niobe_core::event::Event::AssistantMessage {
            text: format!("QUESTION: {question}"),
            agent: None,
        });
        app.perform(crate::menu::Action::Questions);

        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30))
            .expect("a test terminal");
        let picker = app.picking().expect("the questions are listed").clone();
        terminal
            .draw(|frame| {
                draw_pick(frame, frame.area(), &picker, None, &Theme::default());
            })
            .expect("drawing never fails on a test backend");
        let buffer = terminal.backend().buffer();
        let frame: String = (0..30)
            .map(|y| {
                (0..100)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect();

        assert!(
            frame.contains("Questions the agent asked in its replies"),
            "{frame}"
        );
        assert!(frame.contains("I recommend C"), "{frame}");
        assert!(frame.contains("Enter answer it in the prompt"), "{frame}");
    }

    /// A folded directory's row keeps the marker that says it is folded
    /// however little room its name has, as an open one keeps its own: the
    /// name is cut at its front after the marker, never through it.
    #[test]
    fn a_folded_directory_cut_for_room_keeps_its_fold_marker() {
        let dir = tree::Dir {
            path: "crates/niobe-bridge-claude/src/".to_owned(),
            name: "niobe-bridge-claude/src/".to_owned(),
            depth: 1,
            end: 3,
            files: 2,
            added: (13, true),
            removed: (4, true),
        };
        let columns = Columns {
            tag: 0,
            added: 4,
            removed: 3,
        };
        for width in [20, 24, 36] {
            let row = directory_row(&dir, true, columns, width, &crate::theme::neo());
            let drawn: String = row.spans.iter().map(|span| span.content.as_ref()).collect();
            assert!(
                drawn.trim_start().starts_with("▸ "),
                "at {width} the folded row reads {drawn:?}"
            );
            if width >= 24 {
                assert!(drawn.contains("2 files"), "at {width}: {drawn:?}");
            }
            assert!(text::width(&drawn) <= width, "at {width}: {drawn:?}");
        }
    }

    /// Scrolled back, the pane's last row is under the way back down, and a
    /// row of the question there is not read; following the newest line,
    /// nothing is drawn over it.
    #[test]
    fn a_question_row_under_the_way_down_is_not_counted_as_on_screen() {
        assert_eq!(question_on_screen((10, 18), (0, 100), 0, false), 10..27);
        assert_eq!(question_on_screen((10, 18), (0, 100), 0, true), 10..28);
        assert_eq!(question_on_screen((0, 18), (5, 100), 5, false), 0..12);
        assert_eq!(question_on_screen((0, 18), (5, 4), 5, false), 0..4);
        // Ending above the pane's last row, nothing of it is under the way down.
        assert_eq!(question_on_screen((95, 18), (0, 100), 0, false), 95..100);
    }
    /// `n` writes notes on a chosen answer, and is offered only where there
    /// are answers to choose; at a question that takes only words it types.
    #[test]
    fn notes_are_offered_only_where_there_are_answers_to_choose() {
        let offers_notes = |options| {
            question_keys(AskFocus::Choosing, options, false, false)
                .iter()
                .any(|(key, _)| key == "n")
        };
        assert!(offers_notes(3), "two answers and Chat about this");
        assert!(!offers_notes(1), "Chat about this alone");
    }

    use niobe_core::event::UsageWindows;

    #[test]
    fn a_rule_naming_a_command_that_carries_a_file_is_said_again_only_as_far_as_a_change_is_laid_out()
     {
        let command = (0..crate::hunks::OPEN_ROWS + 50)
            .map(|at| format!("line {at}"))
            .collect::<Vec<_>>()
            .join("\n");
        let said = format!("3. niobe saves Bash(cat <<'EOF'\n{command}\nEOF)");
        let rows: Vec<String> = consequence_rows(&said, 60, &crate::theme::classic())
            .iter()
            .map(|row| row.spans.iter().map(|span| span.content.as_ref()).collect())
            .collect();
        assert_eq!(rows.len(), crate::hunks::OPEN_ROWS + 1);
        assert_eq!(rows[1], "line 0");
        assert_eq!(
            rows[crate::hunks::OPEN_ROWS],
            "▴ the first 2000 rows are shown · the rest is not drawn"
        );

        let short = consequence_rows("3. niobe saves Bash(ls)", 60, &crate::theme::classic());
        assert_eq!(short.len(), 1);
    }

    #[test]
    fn an_answer_whose_consequence_is_longer_than_any_row_is_not_whole() {
        let hint = format!("niobe saves Bash({})", "x".repeat(HINT_BYTES * 2));
        let (row, whole) = option_row(
            3,
            ("Always allow this target", &hint),
            false,
            60,
            &crate::theme::classic(),
        );
        assert!(!whole);
        let drawn: String = row.spans.iter().map(|span| span.content.as_ref()).collect();
        assert!(drawn.contains("niobe saves Bash(x"), "{drawn}");
        assert!(drawn.ends_with('…'), "{drawn}");
    }
    use niobe_core::event::{Backend, OverageRefusal, SessionMeta, Usage, UsageWindow};

    fn priced(cost: Option<f64>) -> niobe_core::event::Event {
        niobe_core::event::Event::Usage(Usage {
            input: 1_000,
            output: 100,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: "opus-5".to_owned(),
            cost_usd: cost,
            settles_model: Some(false),
            fast: false,
        })
    }

    /// A tenth of a cent per thousand tokens, so the arithmetic in the tests
    /// below is done by hand rather than by the thing under test.
    #[derive(Debug)]
    struct ATenthOfACentPerThousand;

    impl Prices for ATenthOfACentPerThousand {
        fn estimate(&self, usage: &Usage) -> Option<f64> {
            Some(usage.tokens() as f64 / 1_000.0 * 0.001)
        }
    }

    /// What the bundled table does with a model it has never heard of.
    #[derive(Debug)]
    struct NothingIsPriced;

    impl Prices for NothingIsPriced {
        fn estimate(&self, _usage: &Usage) -> Option<f64> {
            None
        }
    }

    fn said(text: &str) -> niobe_core::event::Event {
        niobe_core::event::Event::UserMessage {
            text: text.to_owned(),
        }
    }

    #[test]
    fn a_session_with_nothing_said_is_titled_by_its_repository() {
        let session = SessionState::new();
        assert_eq!(
            session_caption(session.caption(), "niobe", 80),
            "Session ─ niobe"
        );
        assert_eq!(session_caption(session.caption(), "", 80), "Session");
    }

    #[test]
    fn a_session_is_titled_by_what_it_is_about() {
        let session = SessionState::replay(&[said("Cost floors and replay pricing")]);
        assert_eq!(
            session_caption(session.caption(), "niobe", 80),
            "Cost floors and replay pricing"
        );
    }

    #[test]
    fn a_caption_longer_than_its_pane_is_cut_between_words_inside_the_margin() {
        let session = SessionState::replay(&[said("Cost floors and replay pricing")]);
        // Thirty columns of caption and six of margin: one short, and the
        // last word goes whole.
        assert_eq!(
            session_caption(session.caption(), "niobe", 35),
            "Cost floors and replay…"
        );
        for width in 0..=40 {
            let caption = session_caption(session.caption(), "niobe", width);
            assert!(
                text::width(&caption) <= usize::from(width.saturating_sub(TITLE_MARGIN)),
                "{width}: {caption}"
            );
        }
    }

    #[test]
    fn a_session_with_no_usage_shows_a_dash_not_a_zero() {
        let session = SessionState::new();
        assert_eq!(session_cost(&session, None), "—");
        assert_eq!(session_cost(&session, Some(&ATenthOfACentPerThousand)), "—");
    }

    #[test]
    fn a_partly_reported_cost_reads_as_a_floor() {
        let fully = SessionState::replay(&[priced(Some(0.25)), priced(Some(0.50))]);
        assert_eq!(session_cost(&fully, None), "$0.75");

        let partly = SessionState::replay(&[priced(Some(0.25)), priced(None)]);
        assert_eq!(session_cost(&partly, None), "≥$0.25");

        let none = SessionState::replay(&[priced(None)]);
        assert_eq!(session_cost(&none, None), "unpriced");
    }

    /// A request the backend owes for until its next bill — a title, a guess
    /// at the next prompt — is a record of no tokens and no cost, which
    /// measured nothing: alone it leaves the cost a dash, as it does the
    /// tokens, not `unpriced`, which says there is something to price; beside
    /// a reported cost it leaves that cost a floor.
    #[test]
    fn a_cost_of_only_requests_owed_for_is_a_dash_and_beside_a_bill_a_floor() {
        let owed = niobe_core::event::Event::Usage(Usage {
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: "opus-5".to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        });
        let only = SessionState::replay(std::slice::from_ref(&owed));
        assert_eq!(session_cost(&only, None), "—");
        assert_eq!(session_cost(&only, Some(&ATenthOfACentPerThousand)), "—");
        assert_eq!(session_cost(&only, Some(&NothingIsPriced)), "—");

        let billed = SessionState::replay(&[priced(Some(0.25)), owed]);
        assert_eq!(session_cost(&billed, None), "≥$0.25");
        assert_eq!(
            session_cost(&billed, Some(&ATenthOfACentPerThousand)),
            "≥$0.25"
        );
    }

    /// A dollar per record, and ten for a record whose input is past 1,500
    /// tokens: a long-context tier with round numbers.
    #[derive(Debug)]
    struct DearerPastFifteenHundred;

    impl Prices for DearerPastFifteenHundred {
        fn estimate(&self, usage: &Usage) -> Option<f64> {
            Some(if usage.input > 1_500 { 10.0 } else { 1.0 })
        }
    }

    #[test]
    fn records_owed_for_are_each_priced_as_the_request_they_were() {
        // Two records of 1,000 input tokens: each is under the threshold, so
        // $1 each, although their sum of 2,000 is past it.
        let running = SessionState::replay(&[priced(None), priced(None)]);
        let prices: &dyn Prices = &DearerPastFifteenHundred;
        assert_eq!(session_cost(&running, Some(prices)), "~$2.00");
        assert_eq!(
            model_cost(running.totals(), "opus-5", Some(prices)),
            "~$2.00"
        );
    }

    #[test]
    fn a_turn_the_backend_has_not_priced_is_estimated_rather_than_left_unpriced() {
        // Two records of 1,100 tokens each: 2,200 tokens at a tenth of a cent
        // per thousand is $0.0022, which is under a cent.
        let running = SessionState::replay(&[priced(None), priced(None)]);
        assert_eq!(
            session_cost(&running, Some(&ATenthOfACentPerThousand)),
            "<~$0.01"
        );

        // The estimate is added to what was already reported, not shown
        // instead of it.
        let after_one = SessionState::replay(&[priced(Some(0.25)), priced(None)]);
        assert_eq!(
            session_cost(&after_one, Some(&ATenthOfACentPerThousand)),
            "~$0.25"
        );
    }

    #[test]
    fn a_model_the_table_does_not_list_is_unpriced_rather_than_estimated() {
        let running = SessionState::replay(&[priced(None)]);
        assert_eq!(session_cost(&running, Some(&NothingIsPriced)), "unpriced");

        // A figure that leaves one model's share out is a floor, not an
        // estimate, so what was reported is still shown as a floor.
        let partly = SessionState::replay(&[priced(Some(0.25)), priced(None)]);
        assert_eq!(session_cost(&partly, Some(&NothingIsPriced)), "≥$0.25");
    }

    /// The table as it stands for a session on two models, one it lists and
    /// one it does not: a tenth of a cent per thousand for `opus-5`, nothing
    /// for anything else.
    #[derive(Debug)]
    struct OnlyOpusIsPriced;

    impl Prices for OnlyOpusIsPriced {
        fn estimate(&self, usage: &Usage) -> Option<f64> {
            (usage.model == "opus-5").then(|| ATenthOfACentPerThousand.estimate(usage))?
        }
    }

    fn on(model: &str, cost: Option<f64>) -> niobe_core::event::Event {
        let mut event = priced(cost);
        if let niobe_core::event::Event::Usage(usage) = &mut event {
            usage.model = model.to_owned();
        }
        event
    }

    #[test]
    fn a_floor_counts_the_estimate_for_every_model_the_table_prices() {
        // $0.04 reported; 110,000 opus tokens owed, which is $0.11 at a tenth
        // of a cent per thousand; haiku owed and unpriced. The session is at
        // least roughly $0.15, never less than opus's own ~$0.11.
        let mut opus = on("opus-5", None);
        if let niobe_core::event::Event::Usage(usage) = &mut opus {
            usage.input = 100_000;
            usage.output = 10_000;
        }
        let session =
            SessionState::replay(&[on("opus-5", Some(0.04)), opus, on("haiku-4-5", None)]);
        assert_eq!(session_cost(&session, Some(&OnlyOpusIsPriced)), "≥~$0.15");
        assert_eq!(
            model_cost(session.totals(), "opus-5", Some(&OnlyOpusIsPriced)),
            "~$0.15"
        );

        // Nothing reported and only part of it priced is still a figure: at
        // least what the priced part comes to, rather than "unpriced".
        let unreported = SessionState::replay(&[on("opus-5", None), on("haiku-4-5", None)]);
        assert_eq!(session_cost(&unreported, Some(&OnlyOpusIsPriced)), ">$0.00");
    }

    #[test]
    fn a_settled_turn_is_the_backends_own_figure_and_carries_no_mark() {
        let mut settled = priced(Some(1.1521625));
        if let niobe_core::event::Event::Usage(usage) = &mut settled {
            usage.settles_model = Some(true);
        }
        let session = SessionState::replay(&[priced(None), priced(None), settled]);
        assert_eq!(
            session_cost(&session, Some(&ATenthOfACentPerThousand)),
            "$1.15",
            "a settled session is the CLI's own total, neither a floor nor an estimate"
        );
    }

    /// A resumed session whose earlier spend could not be read leaves its
    /// first turn's money uncounted, and the Claude bridge says so after each
    /// settlement by owing for a record of no tokens. No price of tokens
    /// values that record, so the figure stays the floor it is, priced or not:
    /// `~$0.05` would claim roughly the whole bill while a turn is missing.
    #[test]
    fn a_record_owed_for_with_no_tokens_keeps_the_cost_a_floor_with_a_price_sheet() {
        let mut settled = priced(Some(0.05));
        let mut shortfall = priced(None);
        if let (
            niobe_core::event::Event::Usage(settled),
            niobe_core::event::Event::Usage(shortfall),
        ) = (&mut settled, &mut shortfall)
        {
            settled.settles_model = Some(true);
            (shortfall.input, shortfall.output) = (0, 0);
        }
        let prices: &dyn Prices = &ATenthOfACentPerThousand;

        let session = SessionState::replay(&[priced(None), settled.clone(), shortfall.clone()]);
        assert_eq!(session_cost(&session, None), "≥$0.05");
        assert_eq!(session_cost(&session, Some(prices)), "≥$0.05");
        assert_eq!(
            model_cost(session.totals(), "opus-5", Some(prices)),
            "≥$0.05"
        );

        // Another model's tokens owed beside it are still valued, and the
        // figure is an estimated floor: the shortfall is still not in it.
        let session =
            SessionState::replay(&[priced(None), settled, shortfall, on("haiku-4-5", None)]);
        assert_eq!(session_cost(&session, Some(prices)), "≥~$0.05");
    }

    #[test]
    fn an_unstarted_session_names_no_model_it_was_never_told_about() {
        assert_eq!(
            model_named(&SessionState::new()),
            None,
            "nothing has said what this session is on"
        );

        let running = SessionState::replay(&[niobe_core::event::Event::SessionMeta(SessionMeta {
            backend: Backend::Codex,
            profile: "default".to_owned(),
            model: Some("gpt-5-codex".to_owned()),
            backend_session: None,
        })]);
        assert_eq!(model_named(&running), Some("gpt-5-codex"));
    }

    /// A session read in from a conversation no reply named a model in knows
    /// the conversation and not the model: the row names no model rather than
    /// an empty one.
    #[test]
    fn a_meta_that_names_no_model_names_none_in_the_row() {
        let unnamed = SessionState::replay(&[niobe_core::event::Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: None,
            backend_session: Some("conv-1".to_owned()),
        })]);
        assert_eq!(model_named(&unnamed), None);
    }

    /// The backend and the profile are named in the Settings sheet, not on
    /// the row: beside the plan the backend named, a profile called `max`
    /// read as a second plan.
    #[test]
    fn the_menu_row_names_neither_the_backend_nor_the_profile() {
        let mut app = started_on_max();
        app.apply(&niobe_core::event::Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: Some("claude-opus-5-5".to_owned()),
            backend_session: None,
        }));
        let row = row_of(&app);
        assert!(
            !row.iter()
                .any(|segment| segment.contains("claude ·") || segment.contains("max")),
            "{row:?}"
        );
    }

    #[test]
    fn a_backend_that_has_started_and_not_yet_spoken_is_starting_not_absent() {
        let max = crate::app::SelectedProfile {
            name: "max".to_owned(),
            backend: Backend::Claude,
            models: Vec::new(),
            billing: None,
        };
        let selected = App::new(crate::app::Repo {
            name: "niobe".to_owned(),
            branch: None,
            ..Default::default()
        })
        .with_profile(max);

        assert_eq!(
            row_of(&selected),
            vec!["○ not attached".to_owned()],
            "a prompt typed here would go nowhere, and the row says so"
        );
        assert_eq!(
            row_of(&selected.attached()),
            vec!["○ starting".to_owned()],
            "a subprocess that has not spoken is starting, not absent"
        );
    }

    fn started_on_max() -> App {
        App::new(crate::app::Repo {
            name: "niobe".to_owned(),
            branch: None,
            ..Default::default()
        })
        .with_profile(crate::app::SelectedProfile {
            name: "max".to_owned(),
            backend: Backend::Claude,
            models: Vec::new(),
            billing: None,
        })
        .attached()
    }

    fn typed(app: &mut App, text: &str) {
        for c in text.chars() {
            app.type_into_composer(ratatui_textarea::Input {
                key: ratatui_textarea::Key::Char(c),
                ..Default::default()
            });
        }
    }

    /// A CLI that died as it started never says what it runs, and the row
    /// that said "starting" would say it for ever. A prompt it could not take
    /// does not become the session's caption either: nothing was asked.
    #[test]
    fn a_backend_that_ended_before_it_spoke_is_ended_not_starting() {
        let mut app = started_on_max();
        app.apply(&niobe_core::event::Event::Error {
            message: "the `claude` session ended with exit status: 1".to_owned(),
            fatal: true,
        });
        assert_eq!(row_of(&app).last(), Some(&"○ ended".to_owned()));

        typed(&mut app, "hello there");
        app.submit();
        app.not_sent("hello there", "the `claude` session has ended");
        assert_eq!(row_of(&app).last(), Some(&"○ ended".to_owned()));
        assert_eq!(
            session_caption(app.caption(), &app.repo().name, 80),
            "Session ─ niobe"
        );
    }

    /// The key that clears a session, pressed after its CLI has ended, sends
    /// nothing anywhere: the row still says the session ended, not that it
    /// is idle and would take the next prompt.
    #[test]
    fn a_clear_the_ended_backend_never_took_leaves_the_session_ended() {
        let mut app = started_on_max();
        app.apply(&niobe_core::event::Event::Commands {
            commands: vec![niobe_core::event::SlashCommand {
                name: "clear".to_owned(),
                description: String::new(),
                argument_hint: None,
                mid_prompt: false,
            }],
        });
        app.apply(&niobe_core::event::Event::Error {
            message: "the `claude` session ended with exit status: 1".to_owned(),
            fatal: true,
        });

        app.perform(crate::menu::Action::NewSession);
        app.not_sent("/clear", "the `claude` session has ended");

        assert_eq!(row_of(&app).last(), Some(&"○ ended".to_owned()));
    }

    /// A CLI that has answered what it offers has spoken, though it says what
    /// it runs only when a turn starts: the row no longer says it is
    /// starting.
    #[test]
    fn a_backend_that_listed_its_models_is_not_starting() {
        let mut app = started_on_max();
        assert_eq!(row_of(&app).last(), Some(&"○ starting".to_owned()));

        app.apply(&niobe_core::event::Event::Models { models: Vec::new() });

        assert_ne!(row_of(&app).last(), Some(&"○ starting".to_owned()));
    }

    /// A model chosen before the first turn is what that turn will run on,
    /// and the row names it rather than nothing.
    #[test]
    fn a_model_chosen_before_the_backend_said_what_it_runs_is_named_in_the_row() {
        let mut app = started_on_max();

        app.apply(&niobe_core::event::Event::ModelSelected {
            model: "haiku".to_owned(),
        });

        assert_eq!(row_of(&app).first(), Some(&"haiku".to_owned()));
    }

    /// An alias chosen in the picker is named in the row by the release the
    /// backend said it runs on, as the model it started on is, not by the
    /// alias with no version.
    #[test]
    fn a_chosen_alias_is_named_in_the_row_by_its_release() {
        let mut app = started_on_max();
        app.apply(&niobe_core::event::Event::ModelConfigured {
            model: "claude-sonnet-5-5".to_owned(),
            effort: None,
        });
        app.apply(&niobe_core::event::Event::Models {
            models: vec![niobe_core::event::ModelOption {
                id: "opus".to_owned(),
                name: Some("Opus".to_owned()),
                description: None,
                resolves_to: Some("claude-opus-5-5".to_owned()),
                auto_mode: None,
                effort_levels: None,
            }],
        });

        app.apply(&niobe_core::event::Event::ModelSelected {
            model: "opus".to_owned(),
        });

        assert_eq!(row_of(&app).first(), Some(&"claude-opus-5-5".to_owned()));
    }

    /// A turn sent to a CLI that has not said a word since it started — not
    /// even what it runs — is not the same as one it is working on, and the
    /// row says so rather than counting "working" up.
    #[test]
    fn a_turn_the_backend_has_said_nothing_about_is_waiting_on_an_answer() {
        let mut app = started_on_max();
        typed(&mut app, "hello there");
        app.submit();
        let sent = std::time::Instant::now();
        app.tick(sent, None);
        app.tick(sent + std::time::Duration::from_secs(30), None);
        assert_eq!(row_of(&app), vec!["● no answer yet 30s".to_owned()]);

        app.apply(&niobe_core::event::Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: Some("claude-opus-5".to_owned()),
            backend_session: None,
        }));
        assert_eq!(row_of(&app).last(), Some(&"● working 30s".to_owned()));
    }

    /// Before any turn, the row names the model the backend's settings start
    /// it on and the plan its sign-in is on, as the backend said them.
    #[test]
    fn the_row_names_the_model_and_the_plan_the_backend_said_before_any_turn() {
        let mut app = started_on_max();
        app.apply(&niobe_core::event::Event::Account {
            plan: Some("Claude Ultra".to_owned()),
        });
        app.apply(&niobe_core::event::Event::ModelConfigured {
            model: "claude-opus-5-5".to_owned(),
            effort: None,
        });
        assert_eq!(
            row_of(&app)[..3],
            [
                "claude-opus-5-5".to_owned(),
                "Claude Ultra".to_owned(),
                "○ idle".to_owned()
            ]
        );
    }

    /// The effort the backend's settings start it at is named beside the
    /// model, and a level chosen here replaces it there.
    #[test]
    fn the_row_names_the_effort_in_force_beside_the_model() {
        let mut app = started_on_max();
        app.apply(&niobe_core::event::Event::Account {
            plan: Some("Claude Ultra".to_owned()),
        });
        app.apply(&niobe_core::event::Event::ModelConfigured {
            model: "claude-opus-5-5".to_owned(),
            effort: Some("high".to_owned()),
        });
        assert_eq!(
            row_of(&app)[..3],
            [
                "claude-opus-5-5".to_owned(),
                "high effort".to_owned(),
                "Claude Ultra".to_owned(),
            ]
        );

        let chosen = started_on_max().with_effort(Some("max".to_owned()));
        assert_eq!(
            row_of(&chosen)[..2],
            ["max effort".to_owned(), "○ starting".to_owned()]
        );
    }

    /// The scale, where it fits, marks the level shown and no other; where
    /// it does not, the level alone stands between the arrows, and an em
    /// dash where none is known.
    #[test]
    fn the_effort_line_is_the_scale_where_it_fits_and_the_level_alone_where_not() {
        let theme = Theme::default();
        let mut dial = EffortDial::on(Some("high"));
        let wide = effort_line(dial, 38, &theme);
        assert_eq!(line_text(&wide), "Effort  low  medium  high  xhigh  max ");
        let marked: Vec<&str> = wide
            .spans
            .iter()
            .filter(|span| span.style.bg == Some(theme.cursor_bg))
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(marked, [" high "]);

        dial.higher(|_| true);
        assert_eq!(
            line_text(&effort_line(dial, 37, &theme)),
            "Effort ‹ xhigh ›"
        );
        assert_eq!(
            line_text(&effort_line(EffortDial::on(None), 20, &theme)),
            "Effort ‹ — ›"
        );
        let unknown = effort_line(EffortDial::on(Some("auto")), 38, &theme);
        assert!(
            unknown
                .spans
                .iter()
                .all(|span| span.style.bg != Some(theme.cursor_bg)),
            "a level the scale does not hold marked one it does"
        );
    }

    /// What the menu row's right-hand group reads as, segment by segment.
    fn menu_row(width: u16) -> Rect {
        Rect::new(0, 0, width, 1)
    }

    #[test]
    fn the_project_is_centred_on_the_menu_row_where_the_gap_allows() {
        let (at, label) =
            project_badge("niobe", menu_row(120), 44, 30).expect("a 46-column gap holds the name");
        assert_eq!(label, " niobe ");
        assert_eq!(at, Rect::new(56, 0, 7, 1), "(120 - 7) / 2 is column 56");
    }

    #[test]
    fn the_project_moves_off_centre_rather_than_onto_the_menus_or_the_identity() {
        // The gap runs from column 46 to column 80 - 24 - 2 = 54: the centre,
        // 36, is under the menus, so the badge starts where the gap does.
        let (left, _) = project_badge("niobe", menu_row(80), 44, 24).expect("eight columns fit");
        assert_eq!(left, Rect::new(46, 0, 7, 1));
        // The gap runs from column 12 to column 120 - 90 - 2 = 28: the centre,
        // 56, is under the identity, so the badge ends where the gap does.
        let (right, _) =
            project_badge("niobe", menu_row(120), 10, 90).expect("the gap holds the name");
        assert_eq!(right, Rect::new(21, 0, 7, 1));
    }

    #[test]
    fn a_project_name_too_long_for_the_gap_is_cut_and_one_with_no_room_is_left_off() {
        // Twelve columns from 46 to 58: two of padding and ten of the name.
        let (at, label) = project_badge("a-very-long-repository-name", menu_row(80), 44, 20)
            .expect("twelve columns hold part of the name");
        assert_eq!(label, " a-very-lo… ");
        assert_eq!(at, Rect::new(46, 0, 12, 1));
        // Cut by cells, not characters: four two-cell letters and the `…`
        // are nine of the ten, and a fifth letter would make eleven.
        assert_eq!(
            project_badge("日本語プロジェクト", menu_row(80), 44, 20),
            Some((Rect::new(46, 0, 11, 1), " 日本語プ… ".to_owned()))
        );
        assert_eq!(
            project_badge("a-very-long-repository-name", menu_row(80), 44, 26),
            None,
            "four columns of name would keep three letters of it, which names nothing"
        );
        assert_eq!(
            project_badge("app", menu_row(80), 44, 27),
            Some((Rect::new(46, 0, 5, 1), " app ".to_owned())),
            "a short name that fits whole is drawn in the narrowest gap that holds it"
        );
        assert_eq!(project_badge("", menu_row(120), 44, 30), None);
        assert_eq!(project_badge("  ", menu_row(120), 44, 30), None);
    }

    #[test]
    fn the_menu_row_names_the_project_highlighted_between_the_menus_and_the_model() {
        let mut app = App::new(crate::app::Repo {
            name: "niobe".to_owned(),
            ..Default::default()
        });
        let theme = *app.theme();
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30))
            .expect("a test terminal");
        terminal
            .draw(|frame| draw(frame, &mut app))
            .expect("drawing never fails on a test backend");
        let buffer = terminal.backend().buffer();
        let row: String = (0..120).map(|x| buffer[(x, 0)].symbol()).collect();
        assert_eq!(row.find(" niobe "), Some(56), "centred on the row: {row:?}");
        for x in 56..63 {
            let cell = &buffer[(x, 0)];
            assert_eq!(
                (cell.bg, cell.fg),
                (theme.menu_hot, theme.menu_bg),
                "column {x}"
            );
            assert!(cell.modifier.contains(Modifier::BOLD), "column {x}");
        }
    }

    fn row_of(app: &App) -> Vec<String> {
        identity_segments(app, &Theme::default())
            .into_iter()
            .map(|segment| segment.text)
            .collect()
    }

    fn attached_session() -> App {
        let mut app = App::new(crate::app::Repo {
            name: "niobe".to_owned(),
            branch: None,
            ..Default::default()
        })
        .attached();
        app.apply(&niobe_core::event::Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: Some("claude-opus-5".to_owned()),
            backend_session: None,
        }));
        app
    }

    #[test]
    fn the_menu_row_says_what_the_session_is_on_and_what_it_is_doing() {
        assert_eq!(
            row_of(&attached_session()),
            vec!["claude-opus-5".to_owned(), "○ idle".to_owned()],
        );
    }

    #[test]
    fn a_shell_that_has_not_been_told_the_time_draws_none_rather_than_a_guess() {
        let app = attached_session();
        assert!(
            !row_of(&app).iter().any(|segment| segment.contains(':')),
            "no clock until the event loop has read one: {:?}",
            row_of(&app)
        );

        let mut ticked = attached_session();
        ticked.tick(
            std::time::Instant::now(),
            Some(crate::clock::Stamp::new(
                std::time::SystemTime::UNIX_EPOCH,
                crate::clock::LocalMoment::at(0, 14, 7),
            )),
        );
        assert_eq!(
            row_of(&ticked).last().map(String::as_str),
            Some("14:07"),
            "the time of day is the rightmost thing the row says"
        );
    }

    #[test]
    fn a_running_turn_fills_the_glyph_and_an_idle_one_does_not() {
        let mut app = attached_session();
        let t0 = std::time::Instant::now();

        app.tick(t0, None);
        assert_eq!(
            row_of(&app).get(1).map(String::as_str),
            Some("○ idle 0s"),
            "a session that has not been asked anything is idle, and says for how long"
        );

        app.tick(t0 + std::time::Duration::from_secs(72), None);
        assert_eq!(
            row_of(&app).get(1).map(String::as_str),
            Some("○ idle 1m 12s")
        );

        app.type_into_composer(ratatui_textarea::Input {
            key: ratatui_textarea::Key::Char('x'),
            ..Default::default()
        });
        app.submit();
        app.tick(t0 + std::time::Duration::from_secs(72), None);
        app.tick(t0 + std::time::Duration::from_secs(110), None);
        assert_eq!(
            row_of(&app).get(1).map(String::as_str),
            Some("● working 38s"),
            "a turn sent from here fills the glyph and is timed from when the shell saw it"
        );
    }

    #[test]
    fn a_session_that_hit_errors_says_so_without_a_pane_being_opened() {
        let mut app = attached_session();
        assert!(!row_of(&app).iter().any(|segment| segment.contains("error")));

        app.apply(&niobe_core::event::Event::Error {
            message: "the backend stopped answering".to_owned(),
            fatal: false,
        });
        assert_eq!(
            row_of(&app).first().map(String::as_str),
            Some("⚠ 1 error"),
            "errors lead the group, so they are the last segment a narrow row drops"
        );
    }

    /// The count is what is still to be read of what went wrong: an error an
    /// earlier turn hit is read by the time the operator sends the next
    /// prompt, so the row stops saying it, and a count that only ever grew
    /// would be one nobody reads.
    #[test]
    fn errors_from_before_the_last_prompt_leave_the_row() {
        let mut app = attached_session();
        app.apply(&niobe_core::event::Event::Error {
            message: "the backend stopped answering".to_owned(),
            fatal: false,
        });
        app.apply(&niobe_core::event::Event::TurnEnded);
        assert_eq!(row_of(&app).first().map(String::as_str), Some("⚠ 1 error"));

        app.apply(&niobe_core::event::Event::UserMessage {
            text: "try again".to_owned(),
        });

        assert!(
            !row_of(&app).iter().any(|segment| segment.contains("error")),
            "{:?}",
            row_of(&app)
        );
    }

    #[test]
    fn a_narrowing_row_drops_whole_segments_from_the_right() {
        let mut app = attached_session();
        app.tick(
            std::time::Instant::now(),
            Some(crate::clock::Stamp::new(
                std::time::SystemTime::UNIX_EPOCH,
                crate::clock::LocalMoment::at(0, 14, 7),
            )),
        );

        let whole = identity_segments(&app, &Theme::default());
        let full = segments_width(&whole);

        // One column short of the whole group, and the rightmost segment —
        // the clock — is what gives way, entire.
        let kept = drawn_segments(&app, full - 1);
        assert_eq!(
            kept,
            vec!["claude-opus-5".to_owned(), "○ idle 0s".to_owned()]
        );

        assert_eq!(
            drawn_segments(&app, 0),
            Vec::<String>::new(),
            "a row with no room for a whole segment says nothing rather than half of something"
        );
    }

    /// The segments that survive a group with `room` columns for them.
    fn drawn_segments(app: &App, room: usize) -> Vec<String> {
        fitted(identity_segments(app, &Theme::default()), room)
            .into_iter()
            .map(|s| s.text)
            .collect()
    }

    /// The backend's guess shows where the composer's placeholder would, and
    /// the bar says Tab takes it rather than moving to the panes.
    #[test]
    fn an_empty_composer_shows_the_suggestion_and_the_bar_says_tab_takes_it() {
        let mut app = App::new(crate::app::Repo::default()).attached();
        for event in [
            niobe_core::Event::UserMessage {
                text: "fix the bug".to_owned(),
            },
            niobe_core::Event::TurnEnded,
            niobe_core::Event::PromptSuggested {
                text: "run the tests".to_owned(),
            },
        ] {
            app.apply(&event);
        }
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 40))
            .expect("a test terminal");
        terminal
            .draw(|frame| draw(frame, &mut app))
            .expect("drawing never fails on a test backend");
        let buffer = terminal.backend().buffer();
        let bar = (0..40)
            .map(|y| {
                (0..140)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .find(|row| row.contains("Shift+Tab"))
            .unwrap_or_default();

        assert!(bar.contains("run the tests"), "{bar}");
        assert!(bar.contains("Tab takes suggestion"), "{bar}");
        assert!(!bar.contains("Tab panes"), "{bar}");
        assert!(!bar.contains("Ask for a change"), "{bar}");
    }

    /// The guess is something the operator may send, not a key to press, so
    /// it is drawn in a colour of its own rather than the key hints' beside it.
    #[test]
    fn the_suggestion_is_drawn_in_a_colour_apart_from_the_key_hints() {
        let mut app = App::new(crate::app::Repo::default()).attached();
        for event in [
            niobe_core::Event::UserMessage {
                text: "fix the bug".to_owned(),
            },
            niobe_core::Event::TurnEnded,
            niobe_core::Event::PromptSuggested {
                text: "run the tests".to_owned(),
            },
        ] {
            app.apply(&event);
        }
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 40))
            .expect("a test terminal");
        terminal
            .draw(|frame| draw(frame, &mut app))
            .expect("drawing never fails on a test backend");
        let buffer = terminal.backend().buffer();
        let colour_of = |text: &str| {
            (0..40u16).find_map(|y| {
                let row: Vec<&str> = (0..140u16).map(|x| buffer[(x, y)].symbol()).collect();
                let at = row.concat().find(text)?;
                let x = u16::try_from(at).expect("the row is ASCII and 140 columns wide");
                Some(buffer[(x, y)].fg)
            })
        };

        let suggestion = colour_of("run the tests").expect("the suggestion is drawn");
        let hint = colour_of("Tab takes suggestion").expect("the hint is drawn");
        assert_eq!(suggestion, app.theme().suggestion);
        assert_eq!(hint, app.theme().dim);
        assert_ne!(suggestion, hint);
    }

    /// Where Tab finishes the word being typed, the bar does not offer it as
    /// the way to the panes.
    #[test]
    fn the_bar_offers_tab_for_the_panes_only_where_tab_moves_to_them() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let bar_of = |text: &str| {
            let mut app = App::new(crate::app::Repo::default()).attached();
            app.apply(&niobe_core::Event::Commands {
                commands: vec![niobe_core::event::SlashCommand {
                    name: "compact".to_owned(),
                    description: String::new(),
                    argument_hint: None,
                    mid_prompt: false,
                }],
            });
            for c in text.chars() {
                app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
            }
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 40))
                .expect("a test terminal");
            terminal
                .draw(|frame| draw(frame, &mut app))
                .expect("drawing never fails on a test backend");
            let buffer = terminal.backend().buffer();
            (0..40)
                .map(|y| {
                    (0..140)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .find(|row| row.contains("Shift+Tab"))
                .unwrap_or_default()
        };
        assert!(
            bar_of("tidy up").contains("Tab panes"),
            "{}",
            bar_of("tidy up")
        );
        for text in ["/co", "/zzz", "/mem"] {
            let bar = bar_of(text);
            assert!(bar.contains(text), "{bar}");
            assert!(!bar.contains("Tab panes"), "{text}: {bar}");
        }
    }

    #[test]
    fn the_pane_that_shows_what_a_session_used_is_called_usage_everywhere() {
        let labels: Vec<&str> = crate::menu::MENUS
            .iter()
            .flat_map(|menu| menu.items)
            .map(|item| item.label)
            .collect();
        assert!(labels.contains(&"Usage pane"), "{labels:?}");
        assert!(
            !labels.iter().any(|label| label.starts_with("Cost pane")),
            "nothing the operator reads still calls this pane Cost"
        );
    }

    #[test]
    fn the_bar_names_the_digit_after_esc_and_every_label_is_whole_at_the_narrowest() {
        // A Mac's top row is media keys unless Fn is held, so the bar names
        // the key that reaches every terminal: Esc, then one digit.
        assert!(
            crate::menu::FKEYS.iter().all(|(key, _, _)| key.len() == 1),
            "one digit per action, 0 for the tenth"
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(MIN_SIZE.0, MIN_SIZE.1))
                .expect("a test terminal");
        let mut app = App::new(crate::app::Repo::default());
        terminal
            .draw(|frame| draw(frame, &mut app))
            .expect("drawing never fails on a test backend");
        let buffer = terminal.backend().buffer();
        let row: String = (0..MIN_SIZE.0)
            .map(|x| buffer[(x, MIN_SIZE.1 - 1)].symbol().to_owned())
            .collect();
        assert!(row.starts_with("EscStop 1Help"), "{row}");
        for (key, label, _) in crate::menu::FKEYS {
            assert!(
                row.contains(&format!("{key}{label}")),
                "{key}{label} is cut: {row}"
            );
        }
    }

    /// A shadow darkens what it falls on and hides none of it: every cell
    /// keeps its own character, blanks included, so the words under it still
    /// read as words, in every theme.
    #[test]
    fn a_shadow_keeps_every_character_under_it() {
        for theme in crate::theme::builtins() {
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 6))
                .expect("a test terminal");
            let under = "a b  cd e f g h i j ";
            terminal
                .draw(|frame| {
                    let body = frame.area();
                    let text = Line::from(under).style(Style::new().fg(theme.fg).bold());
                    frame.render_widget(Paragraph::new(vec![text; 6]), body);
                    cast_shadow(frame, Rect::new(2, 1, 10, 3), body, &theme);
                })
                .expect("drawing never fails on a test backend");
            let buffer = terminal.backend().buffer();
            let right = (2..=4).flat_map(|y| [(12, y), (13, y)]);
            let below = (4..14).map(|x| (x, 4));
            for (x, y) in right.chain(below) {
                let cell = &buffer[(x, y)];
                let kept = under.chars().nth(usize::from(x)).map(String::from);
                assert_eq!(
                    Some(cell.symbol().to_owned()),
                    kept,
                    "{}: column {x}, row {y}",
                    theme.name
                );
                assert_eq!(
                    (cell.fg, cell.bg, cell.modifier),
                    (theme.shadow_fg, theme.shadow, Modifier::empty()),
                    "{}: column {x}, row {y}",
                    theme.name
                );
            }
        }
    }

    /// The foreground of a picture's cell says which picture it is a part
    /// of, so darkening it would leave a hole in the picture.
    #[test]
    fn a_shadow_leaves_the_picture_under_it_drawn() {
        let theme = Theme::default();
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 6))
            .expect("a test terminal");
        let which = ratatui::style::Color::Rgb(1, 2, 3);
        terminal
            .draw(|frame| {
                let body = frame.area();
                let row = Line::from("\u{10eeee}\u{305}\u{305}\u{305}".repeat(20))
                    .style(Style::new().fg(which));
                frame.render_widget(Paragraph::new(vec![row; 6]), body);
                cast_shadow(frame, Rect::new(2, 1, 10, 3), body, &theme);
            })
            .expect("drawing never fails on a test backend");
        let cell = &terminal.backend().buffer()[(12, 2)];
        assert_eq!((cell.fg, cell.bg), (which, theme.shadow));
    }

    #[test]
    fn a_dialog_over_wide_characters_keeps_its_left_border() {
        let theme = Theme::default();
        let set = theme.border_focus.to_border_set();
        // Shifted by a column, so that one of the two runs has a character
        // whose second half is under the border.
        for lead in ["", " "] {
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 12))
                .expect("a test terminal");
            let mut inner = Rect::default();
            terminal
                .draw(|frame| {
                    let body = frame.area();
                    let under = format!("{lead}{}", "漢字".repeat(20));
                    frame.render_widget(Paragraph::new(vec![Line::from(under); 12]), body);
                    inner = dialog(frame, body, (20, 4), ("History", ""), &theme);
                })
                .expect("drawing never fails on a test backend");
            let left = inner.x - 3;
            let buffer = terminal.backend().buffer();
            for y in inner.y - 1..=inner.bottom() {
                let border = match y {
                    y if y < inner.y => set.top_left,
                    y if y == inner.bottom() => set.bottom_left,
                    _ => set.vertical_left,
                };
                let shown = as_a_terminal_shows(buffer, y);
                assert_eq!(
                    shown.get(usize::from(left)).copied(),
                    Some(border),
                    "row {y} with {lead:?} before it: {shown:?}"
                );
            }
        }
    }

    /// The address a sign-in prints is on screen while it runs, under its
    /// row in the foot of the transcript, and gone with its end.
    #[test]
    fn what_a_running_command_printed_is_drawn_under_it_in_the_foot() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut app = App::new(crate::app::Repo::default()).runs_commands();
        for c in "!claude auth login".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let (id, _) = app
            .take_commands()
            .first()
            .cloned()
            .expect("the command was queued");
        let output = "Opening browser\nVisit https://x.test/sign-in\n".to_owned();
        app.printing(crate::shell::Printing {
            id: id.clone(),
            bytes: output.len() as u64,
            output,
        });
        let screen = |app: &mut App| {
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30))
                .expect("a test terminal");
            terminal
                .draw(|frame| draw(frame, app))
                .expect("drawing never fails on a test backend");
            let buffer = terminal.backend().buffer().clone();
            (0..buffer.area.height)
                .map(|y| as_a_terminal_shows(&buffer, y).concat())
                .collect::<Vec<String>>()
        };
        let rows = screen(&mut app);
        let at = |rows: &[String], what: &str| rows.iter().position(|row| row.contains(what));
        let command = at(&rows, "claude auth login").expect("the command's row is drawn");
        let address = at(&rows, "Visit https://x.test/sign-in");
        assert!(
            address.is_some_and(|address| address > command),
            "{rows:#?}"
        );

        app.ran(crate::shell::Ran {
            id,
            output: "signed in\n".to_owned(),
            bytes: 10,
            whole: true,
            exit_code: Some(0),
            error: None,
        });
        let rows = screen(&mut app);
        assert_eq!(at(&rows, "Visit https://x.test/sign-in"), None, "{rows:#?}");
    }

    /// A command for the operator's shell reads apart from a prompt before a
    /// word of it is read: the badge, the marker and the rule above the
    /// composer change colour, not only the marker's glyph.
    #[test]
    fn a_command_in_the_composer_draws_the_bar_and_the_rule_above_it_in_the_command_colour() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let drawn = |command: bool| {
            let mut app = App::new(crate::app::Repo::default()).runs_commands();
            if command {
                app.on_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
                assert!(app.shell_mode());
            }
            let theme = *app.theme();
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30))
                .expect("a test terminal");
            terminal
                .draw(|frame| draw(frame, &mut app))
                .expect("drawing never fails on a test backend");
            let buffer = terminal.backend().buffer().clone();
            let marker = if command { "$" } else { ">" };
            let bar = (0..buffer.area.height)
                .rev()
                .find(|&y| {
                    as_a_terminal_shows(&buffer, y)
                        .iter()
                        .take(20)
                        .any(|cell| *cell == marker)
                })
                .expect("the composer's row is drawn");
            let column = |y: u16, symbol: &str| {
                (0..buffer.area.width)
                    .find(|&x| buffer[(x, y)].symbol() == symbol)
                    .unwrap_or_else(|| panic!("{symbol:?} is drawn on row {y}"))
            };
            let badge = buffer[(column(bar, if command { "s" } else { "—" }), bar)].bg;
            let marked = buffer[(column(bar, marker), bar)].fg;
            let rule = buffer[(column(bar - 1, "─"), bar - 1)].fg;
            (theme, badge, marked, rule)
        };

        let (theme, badge, marker, rule) = drawn(true);
        assert_eq!(
            (badge, marker, rule),
            (theme.command, theme.command, theme.command)
        );
        let (theme, badge, marker, rule) = drawn(false);
        assert_eq!((badge, marker, rule), (theme.hot, theme.hot, theme.frame));
    }

    /// An open menu's list, and the list of what a `/` word could become,
    /// hang over a transcript that can hold a reply in CJK. A character two
    /// columns wide whose second half is under the list's left border would
    /// be drawn over that border by the terminal, and ratatui sends nothing
    /// for the column after such a character, so the border would never
    /// reach the screen.
    #[test]
    fn an_open_menu_and_a_completion_list_over_wide_characters_keep_their_left_border() {
        use niobe_core::event::Event;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        /// What a list is called here, and the key that opens it.
        type Opening = (&'static str, fn(&mut App));
        let opened: [Opening; 2] = [
            ("menu", |app| {
                app.on_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT));
            }),
            ("completion", |app| {
                app.on_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
            }),
        ];
        // Shifted by a column, so that one of the two runs has a character
        // whose second half is under the border.
        for (what, open) in opened {
            for lead in ["", "a"] {
                let mut app = App::new(crate::app::Repo::default());
                app.apply(&Event::Commands {
                    commands: vec![niobe_core::event::SlashCommand {
                        name: "review".to_owned(),
                        description: "Review the branch".to_owned(),
                        argument_hint: None,
                        mid_prompt: false,
                    }],
                });
                // Short enough not to wrap, so every row starts with `lead`.
                let line = format!("{lead}{}", "漢字".repeat(10));
                app.apply(&Event::AssistantMessage {
                    text: vec![line; 30].join("\n\n"),
                    agent: None,
                });
                open(&mut app);
                let mut terminal =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30))
                        .expect("a test terminal");
                terminal
                    .draw(|frame| draw(frame, &mut app))
                    .expect("drawing never fails on a test backend");
                let buffer = terminal.backend().buffer();
                let (left, top) = list_corner(buffer, what);
                // The right border, which nothing wide is drawn beside, says
                // which rows the list takes.
                let right = (left + 1..buffer.area.width)
                    .find(|&x| buffer[(x, top)].symbol() == "┐")
                    .expect("the list has a top-right corner");
                let mut y = top.saturating_add(1);
                while buffer[(right, y)].symbol() == "│" {
                    let shown = as_a_terminal_shows(buffer, y);
                    assert_eq!(
                        shown.get(usize::from(left)).copied(),
                        Some("│"),
                        "{what}, row {y} with {lead:?} before it: {shown:?}"
                    );
                    y = y.saturating_add(1);
                }
                let shown = as_a_terminal_shows(buffer, y);
                assert_eq!(
                    shown.get(usize::from(left)).copied(),
                    Some("└"),
                    "{what}, bottom row {y} with {lead:?} before it: {shown:?}"
                );
            }
        }
    }

    /// Where the list `what` names has its top-left corner: the open View
    /// menu hangs from its name on the bar, and the completion list is the
    /// one whose title says it lists commands.
    fn list_corner(buffer: &ratatui::buffer::Buffer, what: &str) -> (u16, u16) {
        if what == "menu" {
            let view = crate::menu::MENUS
                .iter()
                .position(|menu| menu.name == "View")
                .expect("there is a View menu");
            return (crate::menu::title_columns()[view].0, 1);
        }
        for y in 0..buffer.area.height {
            let row: Vec<&str> = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            let joined = row.concat();
            if let Some(at) = joined.find("/ command") {
                let column = joined[..at].chars().count();
                let left = row[..column]
                    .iter()
                    .rposition(|symbol| matches!(*symbol, "┌" | "╔" | "╭" | "┏"))
                    .expect("the title is on the list's top edge");
                return (u16::try_from(left).expect("a column fits"), y);
            }
        }
        panic!("no completion list drawn");
    }

    /// Row `y` of `buffer` as a terminal draws it, a cell to a column: a
    /// character two columns wide covers the column after it, whatever the
    /// buffer holds there.
    fn as_a_terminal_shows(buffer: &ratatui::buffer::Buffer, y: u16) -> Vec<&str> {
        let mut shown = Vec::new();
        let mut x = 0;
        while x < buffer.area.width {
            let symbol = buffer[(x, y)].symbol();
            let wide = text::width(symbol).max(1);
            shown.push(symbol);
            shown.extend(std::iter::repeat_n("", wide - 1));
            x = x.saturating_add(u16::try_from(wide).unwrap_or(1));
        }
        shown
    }

    /// What one row of the working tree reads as, counts and all.
    fn row(path: &str, added: Option<u64>, removed: Option<u64>, width: usize) -> String {
        counted_row(
            (ROW_INDENT, ""),
            path,
            (Tag::None, &measured('+', added), &measured('−', removed)),
            Columns::default(),
            width,
            &Theme::default(),
        )
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
    }

    #[test]
    fn a_count_no_call_stated_is_an_em_dash_and_never_a_zero() {
        assert_eq!(count('+', 0, true), "+0");
        assert_eq!(count('−', 9, true), "−9");
        assert_eq!(count('+', 0, false), "—");
        assert_eq!(
            count('+', 38, false),
            "+≥38",
            "a figure some calls did not add to was shown as the whole of it"
        );
    }

    #[test]
    fn a_file_row_reads_as_the_counts_the_repository_gave() {
        assert_eq!(
            row("catalog/fetch.ts", Some(38), Some(9), 40),
            "  catalog/fetch.ts                +38 −9"
        );
        assert_eq!(
            row("notes.md", Some(1), Some(0), 40),
            "  notes.md                         +1 −0"
        );
        assert_eq!(
            row("run.ipynb", None, None, 40),
            "  run.ipynb                          — —"
        );
    }

    /// The counts are what the row is for. A path cut at the front still names
    /// the file; a count cut anywhere is a different number.
    #[test]
    fn a_path_too_long_for_the_pane_gives_way_to_its_counts() {
        let row = row(
            "crates/niobe-bridge-claude/src/translate.rs",
            Some(120),
            Some(44),
            32,
        );
        assert!(row.ends_with(" +120 −44"), "{row:?}");
        assert!(row.contains("translate.rs"), "{row:?}");
        assert_eq!(text::width(&row), 32, "{row:?}");
    }

    /// `+0 −0` is a file the repository counted and found unchanged by any
    /// line; the em dash is a file it counted no lines in at all. Reading one
    /// as the other is the difference between a measurement and a gap.
    #[test]
    fn a_file_that_changed_by_no_lines_is_not_the_same_as_one_with_no_count() {
        assert_eq!(measured('+', Some(0)), "+0");
        assert_eq!(measured('−', Some(12)), "−12");
        assert_eq!(measured('+', None), "—");
    }

    #[test]
    fn token_counts_stay_short() {
        assert_eq!(compact(0), "0");
        assert_eq!(compact(9_999), "9999");
        assert_eq!(compact(25_500), "26k");
        assert_eq!(compact(1_260_000), "1.3M");
        // The two boundaries: where a figure starts being thousands, and where
        // thousands become millions.
        assert_eq!(compact(10_000), "10k");
        assert_eq!(compact(999_499), "999k");
        assert_eq!(compact(999_500), "1.0M");
        assert_eq!(compact(999_999), "1.0M");
        assert_eq!(compact(1_000_000), "1.0M");
    }

    /// Past a thousand millions the figure moves up a unit rather than
    /// growing digits, so any count a backend can report fits the column, in
    /// the units a count of things is read in — billions and trillions, not
    /// the giga and tera of bytes — and in whole quadrillions past a thousand
    /// of them, where no unit after it reads as one.
    #[test]
    fn a_count_past_any_real_size_still_fits_in_six_columns() {
        assert_eq!(compact(999_949_999), "999.9M");
        assert_eq!(compact(999_950_000), "1.0B");
        assert_eq!(compact(1_830_000_000), "1.8B");
        assert_eq!(compact(1_500_000_000_000), "1.5T");
        assert_eq!(compact(2_500_000_000_000_000), "2.5Q");
        assert_eq!(compact(999_900_000_000_000_000), "999.9Q");
        assert_eq!(compact(999_950_000_000_000_000), "1000Q");
        assert_eq!(compact(u64::MAX), "18447Q");
        for n in [999_999_999, 999_999_999_999, 999_999_999_999_999, u64::MAX] {
            assert!(compact(n).len() <= 6, "{n}: {}", compact(n));
        }
    }

    #[test]
    fn a_share_that_rounds_to_nothing_or_to_everything_says_it_does_not() {
        assert_eq!(share_label(0, true, true), " <1%");
        assert_eq!(share_label(100, true, true), ">99%");
        assert_eq!(share_label(100, true, false), "100%");
        assert_eq!(share_label(0, false, false), "  0%");
        assert_eq!(share_label(42, true, true), " 42%");
    }

    #[test]
    fn a_level_that_is_not_a_level_draws_a_dash_and_a_huge_one_fits_its_column() {
        assert_eq!(window_share(-5.0), "  — ");
        assert_eq!(window_share(f64::NAN), "  — ");
        assert_eq!(window_share(1e300), "999%");
        assert_eq!(window_share(0.5), " 50%");
    }

    #[test]
    fn a_level_above_nothing_that_rounds_to_nothing_reads_under_one_percent() {
        assert_eq!(window_share(0.004), " <1%");
        assert_eq!(window_share(6.0 / 1_000_000.0), " <1%");
        assert_eq!(window_share(0.0), "  0%");
        assert_eq!(window_share(0.005), "  1%");
    }

    fn window(utilization: f64, resets_at: Option<u64>) -> UsageWindow {
        UsageWindow {
            utilization,
            resets_at,
        }
    }

    /// Either window running low is the plan running low: on a flat-rate plan
    /// the seven-day window running out stops the session just as surely as
    /// the five-hour one, so neither may be marked at the other's expense.
    #[test]
    fn a_window_reads_plain_then_running_low_then_run_out() {
        for theme in crate::theme::builtins() {
            let plain = Style::new().fg(theme.fg);
            let low = Style::new().fg(theme.warn);
            let out = Style::new().fg(theme.del);

            assert_eq!(window_style(&window(0.0, None), &theme), plain);
            assert_eq!(window_style(&window(0.49, None), &theme), plain);
            assert_eq!(window_style(&window(0.50, None), &theme), low);
            assert_eq!(window_style(&window(0.89, None), &theme), low);
            assert_eq!(window_style(&window(0.90, None), &theme), out);
            assert_eq!(window_style(&window(1.04, None), &theme), out);
        }
    }

    /// A share no backend could mean is not a window running low.
    #[test]
    fn a_window_whose_share_is_not_a_share_is_drawn_plain() {
        let theme = Theme::default();
        let plain = Style::new().fg(theme.fg);

        assert_eq!(window_style(&window(f64::NAN, None), &theme), plain);
        assert_eq!(window_style(&window(-0.5, None), &theme), plain);
    }

    /// The first moment of a day twenty thousand days after the epoch, which
    /// is a Friday. Every window figure below is read against it, so the rows
    /// read the same on every machine and in every month.
    const A_FRIDAY: u64 = 20_000 * 86_400;

    /// A session on a plan with the windows a test names, read at 13:41 on
    /// [`A_FRIDAY`] by a clock that never moves for daylight saving.
    fn windowed(windows: UsageWindows) -> App {
        let clock = crate::clock::Clock::fixed(0).expect("UTC is an offset");
        let mut app = App::new(crate::app::Repo {
            name: "niobe".to_owned(),
            branch: None,
            ..Default::default()
        })
        .with_clock(clock.clone());
        app.apply(&niobe_core::event::Event::UsageWindows(windows));
        app.tick(
            std::time::Instant::now(),
            Some(clock.at(std::time::UNIX_EPOCH
                + std::time::Duration::from_secs(A_FRIDAY + 13 * 3_600 + 41 * 60))),
        );
        app
    }

    /// A fresh session, attached, read at 13:41 on [`A_FRIDAY`] as
    /// [`windowed`] is, whose earlier session under the same profile recorded
    /// `windows` at 13:02 the same day, where it recorded any.
    fn fresh(windows: Option<UsageWindows>) -> App {
        let clock = crate::clock::Clock::fixed(0).expect("UTC is an offset");
        let mut app = App::new(crate::app::Repo {
            name: "niobe".to_owned(),
            branch: None,
            ..Default::default()
        })
        .with_clock(clock.clone())
        .attached();
        if let Some(windows) = windows {
            app = app.with_carried_windows(
                windows,
                std::time::UNIX_EPOCH
                    + std::time::Duration::from_secs(A_FRIDAY + 13 * 3_600 + 2 * 60),
            );
        }
        app.tick(
            std::time::Instant::now(),
            Some(clock.at(std::time::UNIX_EPOCH
                + std::time::Duration::from_secs(A_FRIDAY + 13 * 3_600 + 41 * 60))),
        );
        app
    }

    /// A sub-agent's messages can name the family while the CLI bills them
    /// under the 1M-window id beside it, which settles the family's row at
    /// no cost of its own. Its money is in the `[1m]` row, and the row says
    /// so rather than drawing `$0.00` beside tokens that were spent. Where
    /// the `[1m]` row was reported no money either, there is none to point to.
    #[test]
    fn a_family_row_billed_under_its_1m_window_says_where_its_money_is() {
        let usage = |model: &str, input: u64, cost: Option<f64>, settles: bool| {
            niobe_core::event::Event::Usage(Usage {
                input,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: Some(0),
                reasoning: 0,
                model: model.to_owned(),
                cost_usd: cost,
                settles_model: Some(settles),
                fast: false,
            })
        };
        let session = SessionState::replay(&[
            usage("opus-5[1m]", 100, None, false),
            usage("opus-5", 50, None, false),
            usage("opus-5[1m]", 0, Some(0.9), true),
            usage("opus-5", 0, Some(0.0), true),
        ]);

        assert_eq!(model_cost(session.totals(), "opus-5", None), "in [1m]");
        assert_eq!(model_cost(session.totals(), "opus-5[1m]", None), "$0.90");

        let free = SessionState::replay(&[usage("opus-5", 50, Some(0.0), true)]);
        assert_eq!(model_cost(free.totals(), "opus-5", None), "$0.00");

        let both_free = SessionState::replay(&[
            usage("opus-5[1m]", 100, Some(0.0), true),
            usage("opus-5", 50, Some(0.0), true),
        ]);
        assert_eq!(model_cost(both_free.totals(), "opus-5", None), "$0.00");
    }

    /// On Bedrock the messages name `claude-opus-5-5` and the bill
    /// `us.anthropic.claude-opus-5-5`, which the bridge settles the plain id
    /// against at nothing: the tokens sit on one row and the money on an id
    /// with no row of its own, since every token it billed was a message's.
    /// The money is drawn with the tokens, never `$0.00` beside them. Where
    /// the billed id spent tokens of its own and has a row, the plain row
    /// says which row its money is in.
    #[test]
    fn a_row_billed_under_the_providers_id_for_it_is_not_drawn_free() {
        let usage = |model: &str, input: u64, cost: Option<f64>, settles: bool| {
            niobe_core::event::Event::Usage(Usage {
                input,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: Some(0),
                reasoning: 0,
                model: model.to_owned(),
                cost_usd: cost,
                settles_model: Some(settles),
                fast: false,
            })
        };
        // 30,000 input tokens under the plain id, billed under the regional id,
        // which spent none beyond them, at Opus 5.5's $4.00 per million in
        // `prices.toml`: 30,000 × 4.00 = 120,000 millionths, $0.12.
        let session = SessionState::replay(&[
            usage("claude-opus-5-5", 30_000, None, false),
            niobe_core::event::Event::ServedElsewhere,
            usage("us.anthropic.claude-opus-5-5", 0, Some(0.12), true),
            usage("claude-opus-5-5", 0, Some(0.0), true),
        ]);
        assert_eq!(
            model_cost(session.totals(), "claude-opus-5-5", None),
            "$0.12"
        );

        // The same messages with 2,000 tokens the CLI spent beyond them, which
        // give the regional id a row of its own: 32,000 × 4.00 = 128,000
        // millionths, $0.128, drawn `$0.13`.
        let beyond = SessionState::replay(&[
            usage("claude-opus-5-5", 30_000, None, false),
            usage("us.anthropic.claude-opus-5-5", 2_000, Some(0.128), true),
            usage("claude-opus-5-5", 0, Some(0.0), true),
        ]);
        assert_eq!(
            model_cost(beyond.totals(), "claude-opus-5-5", None),
            "in us.anthropic"
        );
        assert_eq!(
            model_cost(beyond.totals(), "us.anthropic.claude-opus-5-5", None),
            "$0.13"
        );
    }

    /// A bill with no row of its own that covered two rows' tokens is drawn
    /// on neither, which would count it twice: each says where it is.
    #[test]
    fn a_bill_two_rows_share_is_pointed_at_rather_than_drawn_twice() {
        let usage = |model: &str, input: u64, cost: Option<f64>| {
            niobe_core::event::Event::Usage(Usage {
                input,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: Some(0),
                reasoning: 0,
                model: model.to_owned(),
                cost_usd: cost,
                settles_model: Some(cost.is_some()),
                fast: false,
            })
        };
        let session = SessionState::replay(&[
            usage("claude-opus-5", 100, None),
            usage("anthropic.claude-opus-5", 50, None),
            usage("us.anthropic.claude-opus-5", 0, Some(0.9)),
            usage("claude-opus-5", 0, Some(0.0)),
            usage("anthropic.claude-opus-5", 0, Some(0.0)),
        ]);
        assert_eq!(
            model_cost(session.totals(), "claude-opus-5", None),
            "in us.anthropic"
        );
        assert_eq!(
            model_cost(session.totals(), "anthropic.claude-opus-5", None),
            "in us"
        );
    }

    /// What tells two ids apart is cut on characters, never inside one, and
    /// a control character in it is drawn as one that says where it was.
    #[test]
    fn what_tells_two_ids_apart_is_cut_on_characters_and_drawn_safely() {
        assert_eq!(spelled_beyond("opus-é[1m]", "opus-é"), "[1m]");
        assert_eq!(spelled_beyond("é.anthropic.opus", "opus"), "é.anthropic");
        assert_eq!(spelled_beyond("opus-5.", "opus-5"), "opus-5.");
        assert!(
            !text::controls_shown(spelled_beyond("opus-5[\u{1b}]", "opus-5")).contains('\u{1b}')
        );
    }

    /// A model's cost carries the same labels the session's does, with an em
    /// dash where the session would say `unpriced`: a column of figures reads
    /// the dash as "no figure", and a word there would crowd the tokens.
    #[test]
    fn a_models_cost_is_labelled_for_what_is_known_of_it() {
        let reported = SessionState::replay(&[priced(Some(0.75))]);
        let owed = SessionState::replay(&[priced(Some(0.25)), priced(None)]);
        let nothing = SessionState::replay(&[priced(None)]);
        let cost = |session: &SessionState, prices: Option<&dyn Prices>| {
            model_cost(session.totals(), "opus-5", prices)
        };

        assert_eq!(cost(&reported, None), "$0.75");
        assert_eq!(cost(&owed, Some(&ATenthOfACentPerThousand)), "~$0.25");
        assert_eq!(cost(&owed, Some(&NothingIsPriced)), "≥$0.25");
        assert_eq!(cost(&nothing, Some(&NothingIsPriced)), "—");
        assert_eq!(model_cost(reported.totals(), "haiku-4-5", None), "—");
    }

    /// A sub-agent's work no bill has covered yet may be any model's, so
    /// while there is any each model's row reads as short of it, as the
    /// session's figure does, rather than whole beside a session that is not.
    #[test]
    fn a_models_cost_reads_as_a_floor_while_a_sub_agents_work_is_unbilled() {
        let worked = niobe_core::event::Event::AssistantMessage {
            text: "looked".to_owned(),
            agent: Some(niobe_core::event::AgentId::new("toolu_agent")),
        };
        let reported = SessionState::replay(&[priced(Some(0.75)), worked.clone()]);
        let owed = SessionState::replay(&[priced(Some(0.25)), priced(None), worked]);

        assert_eq!(model_cost(reported.totals(), "opus-5", None), "≥$0.75");
        assert_eq!(session_cost(&reported, None), "≥$0.75");
        assert_eq!(
            model_cost(owed.totals(), "opus-5", Some(&ATenthOfACentPerThousand)),
            "≥~$0.25"
        );
    }

    /// A model the backend settled at nothing — its spend covered under
    /// another id, as the CLI settles a family billed under its 1M window —
    /// has a measured zero, and while a sub-agent's work is unbilled that
    /// zero is a floor like every other row's, not a figure nobody has.
    #[test]
    fn a_model_settled_at_nothing_reads_as_a_floor_at_nothing_while_a_sub_agents_work_is_unbilled()
    {
        let settled = |model: &str, cost: f64| {
            niobe_core::event::Event::Usage(Usage {
                input: 100,
                output: 10,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: Some(0),
                reasoning: 0,
                model: model.to_owned(),
                cost_usd: Some(cost),
                settles_model: Some(true),
                fast: false,
            })
        };
        let worked = niobe_core::event::Event::AssistantMessage {
            text: "summarised".to_owned(),
            agent: Some(niobe_core::event::AgentId::new("toolu_agent")),
        };
        let session =
            SessionState::replay(&[settled("opus-5", 0.75), settled("haiku-4-5", 0.0), worked]);

        assert_eq!(session_cost(&session, None), "≥$0.75");
        assert_eq!(model_cost(session.totals(), "opus-5", None), "≥$0.75");
        assert_eq!(model_cost(session.totals(), "haiku-4-5", None), "≥$0.00");
    }

    /// The column above the pane is laid out from the height it asks for, so
    /// a row it draws and did not count is a row cut off the bottom, and one
    /// it counted and did not draw is a blank the other panes lose.
    /// The budget row of a session billed `billing` that has seen `events`,
    /// drawn `width` columns wide.
    fn budget_row(billing: Billing, events: &[niobe_core::event::Event], width: usize) -> String {
        let mut app = App::new(crate::app::Repo::default()).with_budget(5.0);
        app.apply(&niobe_core::event::Event::Billing { billing });
        for event in events {
            app.apply(event);
        }
        let lines = money_lines(&app, width, &crate::theme::classic());
        line_text(lines.last().expect("a budget draws its row"))
    }

    /// A line ratatui measures wider than the width it was laid out for is
    /// clipped at the pane's edge, and what it held past it is lost with no
    /// mark. A drawn buffer cannot show that — every write is clipped to it —
    /// so the lines themselves are measured, the way ratatui measures them.
    #[test]
    fn every_line_laid_out_fits_the_width_ratatui_draws_it_in() {
        use niobe_core::event::Event;

        let heart = "\u{2764}\u{fe0f}";
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        let mut app = App::new(crate::app::Repo::default()).with_budget(5.0);
        for event in [
            Event::UserMessage {
                text: format!("{} end {}", heart.repeat(30), family.repeat(12)),
            },
            Event::AssistantMessage {
                text: format!(
                    "{} 漢字かな混じり文 {}\n\n```\n\tindented\t{}\n```\n- {}",
                    heart.repeat(25),
                    "終わり".repeat(9),
                    heart.repeat(8),
                    family.repeat(20)
                ),
                agent: None,
            },
            Event::ToolCallStart {
                id: "t1".into(),
                name: "Bash".to_owned(),
                input: format!(r#"{{"command":"echo {}"}}"#, heart.repeat(40)),
                summary: Some(format!("echo {}", heart.repeat(40))),
                agent: None,
                touches: Vec::new(),
            },
            priced(None),
        ] {
            app.apply(&event);
        }

        // From narrower than the session pane is at the shell's least size,
        // and than the Usage pane is inside its border, up.
        let transcript = (40..=120).step_by(7).map(|width| {
            let lines: Vec<Line<'static>> = app
                .entries()
                .iter()
                .flat_map(|entry| {
                    entry_lines(
                        entry,
                        width,
                        Detail::default(),
                        &crate::theme::classic(),
                        &[],
                    )
                })
                .collect();
            (width, lines)
        });
        let usage = (30..=60)
            .step_by(3)
            .map(|width| (width, usage_lines(&app, width, &crate::theme::classic())));
        for (width, lines) in transcript.chain(usage) {
            for line in &lines {
                assert!(
                    line.width() <= width,
                    "a line ratatui draws {} wide was laid out for {width}: {:?}",
                    line.width(),
                    line_text(line)
                );
            }
        }
    }

    #[test]
    fn a_budget_against_a_cost_nobody_reported_draws_a_dash_not_a_zero() {
        assert_eq!(
            budget_row(Billing::Metered, &[priced(None)], 40),
            "budget —/$5.00"
        );
        assert_eq!(budget_row(Billing::Metered, &[], 40), "budget —/$5.00");
    }

    #[test]
    fn a_budget_against_a_partly_reported_cost_draws_the_floor() {
        assert_eq!(
            budget_row(Billing::Metered, &[priced(Some(1.25)), priced(None)], 40),
            "budget ≥$1.25/$5.00"
        );
    }

    /// A budget near spent reads as a warning and one spent as an error, in
    /// the theme's colours for them, never in its accent: in a green theme
    /// the accent says all is well.
    #[test]
    fn a_budget_reads_plain_then_warning_then_error_as_it_is_spent() {
        for theme in crate::theme::builtins() {
            for (spent, expected) in [(1.0, theme.fg), (4.25, theme.warn), (5.5, theme.del)] {
                let mut app = App::new(crate::app::Repo::default()).with_budget(5.0);
                app.apply(&niobe_core::event::Event::Billing {
                    billing: Billing::Metered,
                });
                app.apply(&priced(Some(spent)));
                let lines = money_lines(&app, 40, &theme);
                let row = lines.last().expect("a budget draws its row");
                assert_eq!(row.style.fg, Some(expected), "${spent} in {}", theme.name);
            }
        }
    }

    #[test]
    fn a_budget_on_a_plan_draws_a_dash_and_no_dollars() {
        assert_eq!(
            budget_row(Billing::Plan, &[priced(Some(1.25))], 40),
            "budget —"
        );
        assert_eq!(budget_row(Billing::Plan, &[priced(None)], 40), "budget —");
    }

    /// The rows a pane drawing `lines` takes: those and its frame, or none
    /// where it has nothing to draw.
    fn framed(lines: usize) -> usize {
        match lines {
            0 => 0,
            lines => lines + 2,
        }
    }

    #[test]
    fn the_usage_pane_asks_for_exactly_the_rows_it_draws() {
        let windows = niobe_core::event::Event::UsageWindows(UsageWindows {
            five_hour: Some(UsageWindow {
                utilization: 0.4,
                resets_at: None,
            }),
            seven_day: None,
            using_overage: true,
            overage: niobe_core::event::Overage::Unreported,
        });
        let spent = priced(Some(0.25));
        let context = niobe_core::event::Event::Context(Context {
            tokens: 1_000,
            model: "opus-5".to_owned(),
            window: Some(200_000),
        });
        for billing in [None, Some(Billing::Plan), Some(Billing::Metered)] {
            for events in [
                vec![],
                vec![spent.clone()],
                vec![windows.clone(), spent.clone()],
                vec![windows.clone(), spent.clone(), context.clone()],
            ] {
                for (budget, measured) in [None, Some(0.50)]
                    .into_iter()
                    .flat_map(|budget| [(budget, None), (budget, Some(Reading::default()))])
                {
                    let mut app = App::new(crate::app::Repo::default());
                    if let Some(budget) = budget {
                        app = app.with_budget(budget);
                    }
                    if let Some(billing) = billing {
                        app.apply(&niobe_core::event::Event::Billing { billing });
                    }
                    for event in &events {
                        app.apply(event);
                    }
                    if let Some(reading) = measured {
                        app.set_resources(reading);
                    }
                    assert_eq!(
                        usize::from(usage_height(&app)),
                        framed(usage_lines(&app, 40, &crate::theme::classic()).len()),
                        "{billing:?} {events:?} {budget:?} {measured:?}"
                    );
                }
            }
        }
        let carried = UsageWindows {
            five_hour: Some(window(0.37, None)),
            seven_day: Some(window(0.12, None)),
            using_overage: true,
            overage: niobe_core::event::Overage::Unreported,
        };
        for app in [fresh(None), fresh(Some(carried))] {
            assert_eq!(
                usize::from(usage_height(&app)),
                framed(usage_lines(&app, 40, &crate::theme::classic()).len()),
                "{:?}",
                app.plan_windows()
            );
        }
    }

    fn rows_of(app: &App, width: usize) -> Vec<String> {
        window_lines(app, width, &Theme::default())
            .iter()
            .map(Line::to_string)
            .collect()
    }

    #[test]
    fn a_window_reads_as_a_meter_its_share_and_when_it_comes_back() {
        let app = windowed(UsageWindows {
            five_hour: Some(window(0.51, Some(A_FRIDAY + 16 * 3_600 + 40 * 60))),
            // Day 20_004 is a Tuesday.
            seven_day: Some(window(0.71, Some(A_FRIDAY + 4 * 86_400 + 9 * 3_600))),
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        });

        assert_eq!(
            rows_of(&app, 66),
            vec![
                "5h  51% ▓▓▓▓▓▓░░░░░░ resets 16:40".to_owned(),
                "   in 2h 59m".to_owned(),
                "7d  71% ▓▓▓▓▓▓▓▓▓░░░ resets Tue 09:00".to_owned(),
                "   in 3d 19h".to_owned(),
            ]
        );
    }

    #[test]
    fn a_window_reported_without_a_reset_shows_the_share_and_no_reset() {
        let app = windowed(UsageWindows {
            five_hour: Some(window(0.51, None)),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        });

        assert_eq!(
            rows_of(&app, 66),
            vec!["5h  51% ▓▓▓▓▓▓░░░░░░".to_owned()],
            "a window nobody timed was given a reset, or the window nobody \
             reported was given a row"
        );
    }

    #[test]
    fn a_reset_that_has_already_come_around_leaves_the_level_unmeasured() {
        let app = windowed(UsageWindows {
            five_hour: Some(window(0.51, Some(A_FRIDAY + 9 * 3_600))),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        });

        assert_eq!(rows_of(&app, 66), vec!["5h   —".to_owned()]);
    }

    #[test]
    fn a_session_no_backend_metered_draws_no_window_row_at_all() {
        let app = App::new(crate::app::Repo {
            name: "niobe".to_owned(),
            branch: None,
            ..Default::default()
        });

        assert!(rows_of(&app, 66).is_empty());
        assert_eq!(window_rows(&app), 0);
    }

    #[test]
    fn what_the_extra_costs_is_an_em_dash_until_a_backend_reports_it() {
        let app = windowed(UsageWindows {
            five_hour: Some(window(1.0, None)),
            seven_day: None,
            using_overage: true,
            overage: niobe_core::event::Overage::Unreported,
        });
        let rows = rows_of(&app, 66);

        assert_eq!(rows.last().map(String::as_str), Some("extra — · on"));
        assert!(
            !rows.iter().any(|row| row.contains("$0.00")),
            "a figure nobody reported reached the pane: {rows:?}"
        );
    }

    /// Extra usage is a row only where it may cost something: allowed, in
    /// the pane's words, and no row where it is refused, whatever the reason,
    /// or where the backend said nothing.
    #[test]
    fn extra_usage_is_a_row_only_where_it_is_allowed() {
        for (overage, row) in [
            (Overage::Refused(OverageRefusal::OutOfCredits), None),
            (Overage::Refused(OverageRefusal::NotSetUp), None),
            (Overage::Refused(OverageRefusal::TurnedOff), None),
            (Overage::Refused(OverageRefusal::ZeroLimit), None),
            (Overage::Refused(OverageRefusal::Unstated), None),
            (Overage::Allowed, Some("extra — · allowed")),
            (Overage::Unreported, None),
        ] {
            let app = windowed(UsageWindows {
                five_hour: Some(window(0.4, None)),
                seven_day: None,
                using_overage: false,
                overage,
            });
            let rows = rows_of(&app, 66);
            let extra = rows.iter().find(|row| row.starts_with("extra"));
            assert_eq!(extra.map(String::as_str), row, "{overage:?}: {rows:?}");
            assert_eq!(window_rows(&app), rows.len(), "{overage:?}");
        }
    }

    /// Spending beyond the fee is what the row says while it happens, whatever
    /// the backend says of whether more may follow.
    #[test]
    fn a_plan_spending_extra_says_on_even_where_more_is_refused() {
        let app = windowed(UsageWindows {
            five_hour: Some(window(1.0, None)),
            seven_day: None,
            using_overage: true,
            overage: Overage::Refused(OverageRefusal::OutOfCredits),
        });
        assert_eq!(
            rows_of(&app, 66).last().map(String::as_str),
            Some("extra — · on")
        );
    }

    /// A plan not spending beyond its flat fee and a backend that never said
    /// are the same `false`, so the row is absent rather than promising that
    /// nothing extra is being charged.
    #[test]
    fn a_plan_that_did_not_say_it_is_spending_extra_gets_no_extra_row() {
        let app = windowed(UsageWindows {
            five_hour: Some(window(0.51, None)),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        });

        assert!(!rows_of(&app, 66).iter().any(|row| row.contains("extra")));
    }

    /// The pane is sized from the row count before the rows are built, so the
    /// two have to agree or the pane clips its own last row.
    #[test]
    fn the_rows_the_pane_is_sized_for_are_the_rows_it_draws() {
        for windows in [
            UsageWindows::default(),
            UsageWindows {
                five_hour: Some(window(0.51, Some(A_FRIDAY + 16 * 3_600))),
                seven_day: None,
                using_overage: false,
                overage: niobe_core::event::Overage::Unreported,
            },
            UsageWindows {
                five_hour: Some(window(0.51, None)),
                seven_day: Some(window(0.71, None)),
                using_overage: true,
                overage: niobe_core::event::Overage::Unreported,
            },
        ] {
            let app = windowed(windows);
            assert_eq!(window_rows(&app), rows_of(&app, 66).len(), "{windows:?}");
        }
    }

    /// A session on a plan whose backend reported `windows` at 13:41 on
    /// [`A_FRIDAY`], as a live one does: the loop has read its clock before
    /// the report is folded, so the levels are dated and carry a pace.
    fn read_live(windows: UsageWindows) -> App {
        let clock = crate::clock::Clock::fixed(0).expect("UTC is an offset");
        let mut app = App::new(crate::app::Repo {
            name: "niobe".to_owned(),
            branch: None,
            ..Default::default()
        })
        .with_clock(clock.clone());
        let now = clock
            .at(std::time::UNIX_EPOCH
                + std::time::Duration::from_secs(A_FRIDAY + 13 * 3_600 + 41 * 60));
        app.tick(std::time::Instant::now(), Some(now));
        app.apply(&niobe_core::event::Event::UsageWindows(windows));
        app.tick(std::time::Instant::now(), Some(now));
        app
    }

    /// The 5h window began at 11:40, five hours before it resets: 62% in
    /// 121 minutes is 30.7% an hour, and the other 38% goes in 74 minutes
    /// more, at 14:55. The 7d window began a week before Tuesday 15:00, 70
    /// hours and 41 minutes ago: 18% in 2.945 days is 6.1% a day, which
    /// leaves 13.4 days for the rest, past the reset.
    #[test]
    fn a_window_says_how_long_is_left_how_fast_it_goes_and_whether_it_lasts() {
        let app = read_live(UsageWindows {
            five_hour: Some(window(0.62, Some(A_FRIDAY + 16 * 3_600 + 40 * 60))),
            seven_day: Some(window(0.18, Some(A_FRIDAY + 4 * 86_400 + 15 * 3_600))),
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        });

        assert_eq!(
            rows_of(&app, 66),
            vec![
                "5h  62% ▓▓▓▓▓▓▓░░░░░ resets 16:40".to_owned(),
                "   in 2h 59m · ~31%/h · out ~14:55".to_owned(),
                "7d  18% ▓▓░░░░░░░░░░ resets Tue 15:00".to_owned(),
                "   in 4d 1h · ~6.1%/d · lasts".to_owned(),
            ]
        );
        assert_eq!(window_rows(&app), 4);
    }

    /// Running out before the reset is the warning, drawn as a window running
    /// low is; used up is drawn as a window run out is. The rest stays dim.
    #[test]
    fn running_out_is_drawn_as_a_warning_and_used_up_as_run_out() {
        let theme = Theme::default();
        let styled = |app: &App, said: &str| {
            window_lines(app, 66, &theme)
                .iter()
                .flat_map(|line| line.spans.clone())
                .find(|span| span.content == said)
                .map(|span| span.style)
        };
        let five_hour = |used: f64| {
            read_live(UsageWindows {
                five_hour: Some(window(used, Some(A_FRIDAY + 16 * 3_600 + 40 * 60))),
                seven_day: None,
                using_overage: false,
                overage: niobe_core::event::Overage::Unreported,
            })
        };

        let warn = Some(Style::new().fg(theme.warn));
        let dim = Some(Style::new().fg(theme.dim));
        assert_eq!(styled(&five_hour(0.62), "out ~14:55"), warn);
        assert_eq!(styled(&five_hour(0.62), "~31%/h"), dim);
        assert_eq!(styled(&five_hour(0.62), "in 2h 59m"), dim);
        assert_eq!(styled(&five_hour(0.2), "lasts"), dim);
        assert_eq!(
            styled(&five_hour(1.0), "used up"),
            Some(Style::new().fg(theme.del))
        );
    }

    /// The narrowest pane is thirty-two columns inside its border: the pace
    /// goes before what it comes to, and how long is left goes last.
    #[test]
    fn a_narrow_pane_gives_up_the_pace_then_the_outlook_then_cuts_the_countdown() {
        let parts = || {
            ["in 4d 1h", "~6.1%/d", "out ~Mon 11:00"]
                .map(|part| (part.to_owned(), Style::new()))
                .to_vec()
        };
        let said = |room: usize| {
            outlook_fitted(parts(), room)
                .into_iter()
                .map(|(part, _)| part)
                .collect::<Vec<_>>()
        };

        assert_eq!(said(35), ["in 4d 1h", "~6.1%/d", "out ~Mon 11:00"]);
        assert_eq!(said(34), ["in 4d 1h", "out ~Mon 11:00"]);
        assert_eq!(said(25), ["in 4d 1h", "out ~Mon 11:00"]);
        assert_eq!(said(24), ["in 4d 1h"]);
        assert_eq!(said(8), ["in 4d 1h"]);
        assert_eq!(text::width(&said(5)[0]), 5);
        let app = read_live(UsageWindows {
            five_hour: Some(window(0.62, Some(A_FRIDAY + 16 * 3_600 + 40 * 60))),
            seven_day: Some(window(0.97, Some(A_FRIDAY + 3 * 86_400 + 11 * 3_600))),
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        });
        // The line under a window — every second row — fits at every width;
        // the window's own row from the narrowest pane the shell draws.
        for width in 0..=52 {
            for (at, row) in rows_of(&app, width).into_iter().enumerate() {
                let under = at % 2 == 1;
                assert!(
                    text::width(&row) <= width || (!under && width < 32),
                    "{row:?} in {width}"
                );
            }
        }
    }

    /// The right-hand column is thirty-nine columns wide at a hundred and
    /// twenty, and the reset time is what the row is for: the meter gives up
    /// cells until the row fits, and a row still too wide for the pane is one
    /// the terminal would cut mid-word.
    #[test]
    fn a_row_fits_the_pane_it_is_drawn_in() {
        let app = windowed(UsageWindows {
            five_hour: Some(window(0.51, Some(A_FRIDAY + 16 * 3_600 + 40 * 60))),
            seven_day: Some(window(0.71, Some(A_FRIDAY + 4 * 86_400 + 9 * 3_600))),
            using_overage: true,
            overage: niobe_core::event::Overage::Unreported,
        });

        for width in [39, 45, 66] {
            for row in rows_of(&app, width) {
                assert!(
                    text::width(&row) <= width,
                    "{row:?} is {} columns in a pane {width} wide",
                    text::width(&row)
                );
            }
        }
        assert!(
            rows_of(&app, 39).iter().all(|row| row.contains("resets")
                || row.contains("extra")
                || row.starts_with("   in ")),
            "the reset time was dropped before the meter gave up a cell"
        );
    }

    /// A plan's windows are the account's, so a fresh session shows the last
    /// level an earlier one saw, saying when it was seen, rather than an empty
    /// pane until its first reply.
    #[test]
    fn a_fresh_session_shows_the_windows_an_earlier_one_recorded_and_when() {
        let app = fresh(Some(UsageWindows {
            five_hour: Some(window(0.37, Some(A_FRIDAY + 16 * 3_600 + 40 * 60))),
            seven_day: Some(window(0.12, Some(A_FRIDAY + 4 * 86_400 + 9 * 3_600))),
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        }));

        assert_eq!(
            rows_of(&app, 66),
            vec![
                "5h  37% ▓▓▓▓░░░░░░░░ resets 16:40".to_owned(),
                "   in 2h 59m · ~27%/h · out ~15:21".to_owned(),
                "7d  12% ▓░░░░░░░░░░░ resets Tue 09:00".to_owned(),
                "   in 3d 19h · ~3.8%/d · lasts".to_owned(),
                "as of 13:02, before this session".to_owned(),
            ]
        );
        assert_eq!(window_rows(&app), 5);
    }

    #[test]
    fn the_first_report_replaces_what_was_carried_and_its_date() {
        let mut app = fresh(Some(UsageWindows {
            five_hour: Some(window(0.37, None)),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        }));
        app.apply(&niobe_core::event::Event::UsageWindows(UsageWindows {
            five_hour: Some(window(0.40, None)),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        }));

        assert_eq!(rows_of(&app, 66), vec!["5h  40% ▓▓▓▓▓░░░░░░░".to_owned()]);
    }

    /// A level recorded before a window came back is not the level now, and
    /// nothing has measured the level since: other clients on the account may
    /// have spent from it. It reads as an em dash, never a `0%`. The seven-day
    /// window comes back at the same moment every week, so its next reset is
    /// still named, where a meter would stand; the five-hour one starts again
    /// with the next request.
    #[test]
    fn a_carried_window_that_has_reset_since_has_no_level() {
        let app = fresh(Some(UsageWindows {
            five_hour: Some(window(0.87, Some(A_FRIDAY + 9 * 3_600))),
            // A week before the Tuesday the window comes back on.
            seven_day: Some(window(0.64, Some(A_FRIDAY - 3 * 86_400 + 9 * 3_600))),
            using_overage: true,
            overage: niobe_core::event::Overage::Unreported,
        }));

        let rows = rows_of(&app, 66);
        assert_eq!(
            rows,
            vec![
                "5h   —".to_owned(),
                "7d   —               resets Tue 09:00".to_owned(),
                "   in 3d 19h".to_owned(),
                "as of 13:02, before this session".to_owned(),
            ]
        );
        assert!(
            rows.iter().all(|row| !row.contains('%')),
            "a reset window drew a level: {rows:?}"
        );
        assert_eq!(window_rows(&app), 4);
    }

    /// A window at its limit still names when it comes back, in the column the
    /// other rows' reset times stand in.
    #[test]
    fn a_reported_window_at_its_limit_names_its_reset() {
        let app = windowed(UsageWindows {
            five_hour: Some(window(1.0, Some(A_FRIDAY + 16 * 3_600 + 40 * 60))),
            seven_day: Some(window(0.64, Some(A_FRIDAY + 4 * 86_400 + 3_600))),
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        });

        let rows = rows_of(&app, 66);
        assert!(rows[0].contains("100%"), "{rows:?}");
        assert!(rows[0].ends_with("resets 16:40"), "{rows:?}");
    }

    /// A limited session hears nothing more from the CLI, so the draw clock is
    /// what ends a reported level once its window has come back: an em dash,
    /// never the old share.
    #[test]
    fn a_reported_window_whose_reset_has_passed_stops_reading_as_current() {
        let mut app = windowed(UsageWindows {
            five_hour: Some(window(1.0, Some(A_FRIDAY + 14 * 3_600))),
            seven_day: Some(window(0.64, Some(A_FRIDAY + 4 * 86_400 + 3_600))),
            using_overage: true,
            overage: niobe_core::event::Overage::Unreported,
        });
        assert!(rows_of(&app, 66)[0].contains("100%"));

        let clock = crate::clock::Clock::fixed(0).expect("UTC is an offset");
        app.tick(
            std::time::Instant::now(),
            Some(
                clock.at(std::time::UNIX_EPOCH
                    + std::time::Duration::from_secs(A_FRIDAY + 14 * 3_600 + 60)),
            ),
        );

        let rows = rows_of(&app, 66);
        assert_eq!(
            rows[0].split_whitespace().collect::<Vec<_>>(),
            ["5h", "—"],
            "{rows:?}"
        );
        assert!(rows[1].contains("64%"), "{rows:?}");
        assert!(rows.iter().all(|row| !row.contains("100%")), "{rows:?}");
        assert_eq!(rows.len(), window_rows(&app), "{rows:?}");
    }

    /// A window that has reset since stands in the same columns as one that
    /// has not, so the reset times still read down one column.
    #[test]
    fn a_reset_carried_window_keeps_the_reset_column_of_one_that_has_not() {
        let app = fresh(Some(UsageWindows {
            five_hour: Some(window(0.37, Some(A_FRIDAY + 16 * 3_600 + 40 * 60))),
            seven_day: Some(window(0.64, Some(A_FRIDAY - 3 * 86_400 + 9 * 3_600))),
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        }));

        assert_eq!(
            rows_of(&app, 66),
            vec![
                "5h  37% ▓▓▓▓░░░░░░░░ resets 16:40".to_owned(),
                "   in 2h 59m · ~27%/h · out ~15:21".to_owned(),
                "7d   —               resets Tue 09:00".to_owned(),
                "   in 3d 19h".to_owned(),
                "as of 13:02, before this session".to_owned(),
            ]
        );
    }

    /// A session recorded on the Tuesday before [`A_FRIDAY`], whose record
    /// holds `windows` reported at 13:02 that day, taken up again and read at
    /// 13:41 on the Friday, as `niobe --resume` folds it in.
    fn resumed(windows: UsageWindows) -> App {
        let clock = crate::clock::Clock::fixed(0).expect("UTC is an offset");
        let mut app = App::new(crate::app::Repo {
            name: "niobe".to_owned(),
            branch: None,
            ..Default::default()
        })
        .with_clock(clock.clone());
        let recorded = clock.at(std::time::UNIX_EPOCH
            + std::time::Duration::from_secs(A_FRIDAY - 3 * 86_400 + 13 * 3_600 + 2 * 60));
        let event = niobe_core::event::Event::UsageWindows(windows);
        app.extend_at([(&event, recorded)]);
        app.resumed();
        app.leave();
        let mut app = app.attached();
        app.tick(
            std::time::Instant::now(),
            Some(clock.at(std::time::UNIX_EPOCH
                + std::time::Duration::from_secs(A_FRIDAY + 13 * 3_600 + 41 * 60))),
        );
        app
    }

    /// What a resumed session's record says the windows stood at is a reading
    /// from when it was recorded, not from now: it is dated, and a window
    /// whose reset has come around since is drawn reset, as a level an earlier
    /// session recorded is.
    #[test]
    fn a_resumed_session_draws_the_windows_it_recorded_dated_and_reset_since() {
        let app = resumed(UsageWindows {
            five_hour: Some(window(
                0.83,
                Some(A_FRIDAY - 3 * 86_400 + 13 * 3_600 + 2 * 60 + 10_000),
            )),
            // The Thursday before the Friday it is read on.
            seven_day: Some(window(0.40, Some(A_FRIDAY - 86_400 + 9 * 3_600))),
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        });

        assert!(
            matches!(app.plan_windows(), PlanWindows::Carried { .. }),
            "{:?}",
            app.plan_windows()
        );
        assert_eq!(
            rows_of(&app, 66),
            vec![
                "5h   —".to_owned(),
                "7d   —               resets Thu 09:00".to_owned(),
                "   in 5d 19h".to_owned(),
                "as of Tue 13:02, before this session".to_owned(),
            ]
        );
        assert_eq!(window_rows(&app), 4);
    }

    /// A record whose events carry no times, as a log replayed on a terminal
    /// may, still holds the windows it recorded: they are drawn, and marked
    /// as an earlier session's reading, with no date and no reset to name,
    /// since nothing says when they were read.
    #[test]
    fn an_undated_record_read_back_draws_its_windows_as_recorded_with_no_date() {
        let mut app = App::new(crate::app::Repo {
            name: "niobe".to_owned(),
            branch: None,
            ..Default::default()
        });
        app.apply(&niobe_core::event::Event::UsageWindows(UsageWindows {
            five_hour: Some(window(0.83, Some(4_000_000_000))),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        }));
        app.resumed();

        assert!(
            matches!(app.plan_windows(), PlanWindows::Carried { at: None, .. }),
            "{:?}",
            app.plan_windows()
        );
        assert_eq!(
            rows_of(&app, 66),
            vec![
                "5h  83% ▓▓▓▓▓▓▓▓▓▓░░".to_owned(),
                "as of an earlier session".to_owned(),
            ]
        );
        assert_eq!(window_rows(&app), 2);
    }

    /// Once the resumed session's own backend reports, its figures are the
    /// ones drawn, undated.
    #[test]
    fn a_resumed_session_draws_its_backends_first_report_as_reported() {
        let mut app = resumed(UsageWindows {
            five_hour: Some(window(0.83, None)),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        });
        let live = UsageWindows {
            five_hour: Some(window(0.05, None)),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        };
        app.apply(&niobe_core::event::Event::UsageWindows(live));

        assert!(matches!(
            app.plan_windows(),
            PlanWindows::Reported { windows, .. } if windows == live
        ));
        assert_eq!(rows_of(&app, 66), vec!["5h   5% ▓░░░░░░░░░░░".to_owned()]);
    }

    /// A report that names no window says only whether the plan spends
    /// beyond its fee: the levels the record held are still a reading from
    /// when it was recorded, and stay dated, not drawn as this session's own.
    #[test]
    fn a_report_naming_no_window_leaves_the_recorded_levels_dated() {
        let mut app = resumed(UsageWindows {
            five_hour: Some(window(0.83, None)),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        });
        app.apply(&niobe_core::event::Event::UsageWindows(UsageWindows {
            five_hour: None,
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Allowed,
        }));

        assert!(
            matches!(app.plan_windows(), PlanWindows::Carried { .. }),
            "{:?}",
            app.plan_windows()
        );
        assert_eq!(
            rows_of(&app, 66),
            vec![
                "5h     83% ▓▓▓▓▓▓▓▓▓▓░░".to_owned(),
                "extra — · allowed".to_owned(),
                "as of Tue 13:02, before this session".to_owned(),
            ]
        );
    }

    /// An earlier session under the same profile that saw the windows later
    /// than the resumed one's record did is the newer reading, and is the one
    /// drawn; and the other way round.
    #[test]
    fn a_resumed_session_draws_the_newer_of_its_own_record_and_another_sessions() {
        let own = UsageWindows {
            five_hour: Some(window(0.83, None)),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        };
        let other = UsageWindows {
            five_hour: Some(window(0.21, None)),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        };
        let at = |secs: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);

        let newer = resumed(own).with_carried_windows(other, at(A_FRIDAY + 9 * 3_600));
        assert_eq!(
            rows_of(&newer, 66),
            vec![
                "5h  21% ▓▓▓░░░░░░░░░".to_owned(),
                "as of 09:00, before this session".to_owned(),
            ]
        );

        let older = resumed(own).with_carried_windows(other, at(A_FRIDAY - 5 * 86_400));
        assert_eq!(
            rows_of(&older, 66),
            vec![
                "5h  83% ▓▓▓▓▓▓▓▓▓▓░░".to_owned(),
                "as of Tue 13:02, before this session".to_owned(),
            ]
        );
    }

    /// A plan's windows are the account's, and the profile names the account:
    /// a session recorded under one profile and resumed under another runs on
    /// another account, whose levels its record says nothing of.
    #[test]
    fn a_session_resumed_under_another_profile_draws_none_of_the_windows_it_recorded() {
        let under = |name: &str| crate::app::SelectedProfile {
            name: name.to_owned(),
            backend: Backend::Claude,
            models: Vec::new(),
            billing: None,
        };
        let recorded = |profile: &str| {
            let clock = crate::clock::Clock::fixed(0).expect("UTC is an offset");
            let mut app = App::new(crate::app::Repo {
                name: "niobe".to_owned(),
                branch: None,
                ..Default::default()
            })
            .with_clock(clock.clone());
            let at = clock.at(std::time::UNIX_EPOCH + std::time::Duration::from_secs(A_FRIDAY));
            let meta = niobe_core::event::Event::SessionMeta(SessionMeta {
                backend: Backend::Claude,
                profile: "max".to_owned(),
                model: Some("claude-opus-5".to_owned()),
                backend_session: None,
            });
            let windows = niobe_core::event::Event::UsageWindows(UsageWindows {
                five_hour: Some(window(0.83, None)),
                seven_day: None,
                using_overage: false,
                overage: niobe_core::event::Overage::Unreported,
            });
            app.extend_at([(&meta, at), (&windows, at)]);
            app.resumed();
            app.with_profile(under(profile)).attached()
        };

        assert_eq!(recorded("company").plan_windows(), PlanWindows::Awaited);
        assert!(
            matches!(recorded("max").plan_windows(), PlanWindows::Carried { .. }),
            "{:?}",
            recorded("max").plan_windows()
        );
    }

    /// Nothing recorded and nothing reported yet: the rows are there, with no
    /// figure, and say when one comes rather than leaving the pane blank.
    #[test]
    fn a_fresh_session_with_nothing_recorded_says_the_windows_come_with_the_first_reply() {
        let app = fresh(None);

        assert_eq!(
            rows_of(&app, 66),
            vec![
                "5h   —".to_owned(),
                "7d   —".to_owned(),
                "asked of the backend".to_owned(),
            ]
        );
        assert_eq!(window_rows(&app), 3);
    }

    /// A metered account has no plan windows, and a profile that says it is
    /// metered is drawn none while its first reply is awaited, nor any an
    /// earlier session recorded.
    #[test]
    fn a_metered_profile_draws_no_plan_rows_before_its_first_reply() {
        let metered = || crate::app::SelectedProfile {
            name: "api".to_owned(),
            backend: niobe_core::event::Backend::Claude,
            models: Vec::new(),
            billing: Some(Billing::Metered),
        };
        let recorded = UsageWindows {
            five_hour: Some(window(0.37, None)),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        };
        for app in [
            fresh(None).with_profile(metered()),
            fresh(Some(recorded)).with_profile(metered()),
        ] {
            assert!(rows_of(&app, 66).is_empty());
            assert_eq!(window_rows(&app), 0);
        }

        let mut told = fresh(None);
        told.apply(&niobe_core::event::Event::Billing {
            billing: Billing::Metered,
        });
        assert!(rows_of(&told, 66).is_empty());
    }

    /// A session that spent tokens under three models, one of which settled.
    fn spending(records: &[(&str, u64)]) -> App {
        let mut app = App::new(crate::app::Repo {
            name: "example".to_owned(),
            branch: None,
            ..Default::default()
        });
        for (model, input) in records {
            app.apply(&niobe_core::event::Event::Usage(Usage {
                input: *input,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: Some(0),
                reasoning: 0,
                model: (*model).to_owned(),
                cost_usd: Some(0.01),
                settles_model: Some(false),
                fast: false,
            }));
        }
        app
    }

    fn spend_of(app: &App, width: usize) -> Vec<String> {
        spend_lines(app, width, &Theme::default())
            .iter()
            .map(Line::to_string)
            .collect()
    }

    /// A table of published windows with one model in it, standing in for
    /// the bundled one.
    #[derive(Debug)]
    struct OpusHasTwoHundredThousand;

    impl Prices for OpusHasTwoHundredThousand {
        fn estimate(&self, _usage: &Usage) -> Option<f64> {
            None
        }

        fn context_window(&self, model: &str) -> Option<u64> {
            (model == "opus-5").then_some(200_000)
        }
    }

    fn sent(app: &mut App, tokens: u64, model: &str, window: Option<u64>) {
        app.apply(&niobe_core::event::Event::Context(
            niobe_core::event::Context {
                tokens,
                model: model.to_owned(),
                window,
            },
        ));
    }

    fn context_of(app: &App, width: usize) -> Vec<String> {
        context_lines(app, width, &Theme::default())
            .iter()
            .map(Line::to_string)
            .collect()
    }

    fn bare() -> App {
        App::new(crate::app::Repo {
            name: "niobe".to_owned(),
            branch: None,
            ..Default::default()
        })
    }

    /// 76,000 of 200,000 is 38%, which twelve cells draw as five.
    #[test]
    fn the_context_reads_as_a_meter_its_share_and_both_figures() {
        let mut app = bare();
        sent(&mut app, 76_000, "opus-5", Some(200_000));
        assert_eq!(
            context_of(&app, 39),
            ["context  38% ▓▓▓▓▓░░░░░░░ 76k / 200k"]
        );
    }

    /// Nothing has been sent, so nothing has been measured: no row, where a
    /// `0%` would say the context is empty.
    #[test]
    fn a_session_that_has_sent_nothing_draws_no_context_row() {
        let app = bare().with_prices(Box::new(OpusHasTwoHundredThousand));
        assert!(context_of(&app, 39).is_empty());
        assert_eq!(context_rows(&app), 0);
    }

    /// The backend did not say how big the window is, so the published one
    /// is read — and only where the table lists the model.
    #[test]
    fn a_window_the_backend_did_not_report_is_read_from_the_published_table() {
        let mut app = bare().with_prices(Box::new(OpusHasTwoHundredThousand));
        sent(&mut app, 50_000, "opus-5", None);
        assert_eq!(
            context_of(&app, 39),
            ["context  25% ▓▓▓░░░░░░░░░ 50k / 200k"]
        );
    }

    /// What the backend reported for the model it is running wins over the
    /// table: a plan can select another window than the published default.
    #[test]
    fn the_window_the_backend_reported_wins_over_the_published_one() {
        let mut app = bare().with_prices(Box::new(OpusHasTwoHundredThousand));
        sent(&mut app, 50_000, "opus-5", Some(1_000_000));
        assert_eq!(
            context_of(&app, 39),
            ["context   5% ▓░░░░░░░░░░░ 50k / 1.0M"]
        );
    }

    /// No window anywhere: the size alone, with no bar and no share, the way
    /// an unlisted model reads `unpriced` rather than a guessed price.
    #[test]
    fn a_model_with_no_known_window_shows_its_context_and_no_share() {
        let mut app = bare().with_prices(Box::new(OpusHasTwoHundredThousand));
        sent(&mut app, 76_000, "gpt-5.6", None);
        let rows = context_of(&app, 39);
        assert_eq!(rows, ["context 76k"]);
        assert!(!rows[0].contains('%'), "{rows:?}");
    }

    fn compacted(app: &mut App, after: Option<u64>) {
        app.apply(&niobe_core::event::Event::Compacted {
            trigger: niobe_core::event::CompactTrigger::Auto,
            before: Some(180_000),
            after,
        });
    }

    /// A compaction makes the next request smaller, and the row follows it
    /// down rather than keeping the largest context the session ever had.
    #[test]
    fn a_compacted_context_is_drawn_at_the_size_of_the_next_request() {
        let mut app = bare();
        sent(&mut app, 180_000, "opus-5", Some(200_000));
        compacted(&mut app, Some(10_763));
        sent(&mut app, 30_000, "opus-5", Some(200_000));
        assert_eq!(
            context_of(&app, 39),
            ["context  15% ▓▓░░░░░░░░░░ 30k / 200k"]
        );
    }

    /// Between a compaction and the next request the row is what the backend
    /// said is left, drawn as the floor it is: the share and the size each
    /// say "at least", the share rounded down so that it never claims more.
    #[test]
    fn a_compacted_context_is_drawn_as_a_floor_until_the_next_request() {
        let mut app = bare();
        sent(&mut app, 180_000, "opus-5", Some(200_000));
        compacted(&mut app, Some(10_763));
        assert_eq!(
            context_of(&app, 39),
            ["context  ≥5% ▓░░░░░░░░░░░ ≥10k / 200k"]
        );
    }

    /// A floor is never written larger than it is: each size rounds down
    /// where a measurement would round to the nearest.
    #[test]
    fn a_floor_is_written_rounded_down() {
        for (tokens, written) in [
            (4_282, "4282"),
            (10_763, "10k"),
            (999_999, "999k"),
            (1_049_999, "1.0M"),
            (1_899_999_999, "1.8B"),
            (999_999_999_999_999_999, "999.9Q"),
            (u64::MAX, "18446Q"),
        ] {
            assert_eq!(compact_floor(tokens), written, "{tokens}");
        }
        assert_eq!(floor_share(0.004), " >0%");
        assert_eq!(floor_share(0.059), " ≥5%");
        assert_eq!(floor_share(1.2), ">99%");
    }

    /// A compaction that did not say what it left has no figure, and the row
    /// says so with a dash rather than going on with the old size or a zero.
    #[test]
    fn a_compacted_context_with_no_figure_is_a_dash() {
        let mut app = bare();
        sent(&mut app, 180_000, "opus-5", Some(200_000));
        compacted(&mut app, None);
        assert_eq!(context_of(&app, 39), ["context —"]);
        assert_eq!(context_rows(&app), 1);
    }

    /// A context short of its window by less than half a point rounds to the
    /// whole of it, and `100%` would say the window is full while the meter
    /// beside it keeps a cell of room: the figure says it is nearly full.
    #[test]
    fn a_context_just_short_of_its_window_does_not_read_as_full() {
        let mut app = bare();
        sent(&mut app, 199_200, "opus-5", Some(200_000));
        assert_eq!(
            context_of(&app, 39),
            ["context >99% ▓▓▓▓▓▓▓▓▓▓▓░ 199k / 200k"]
        );
        assert_eq!(window_share(0.996), ">99%");
        assert_eq!(window_share(1.0), "100%");
    }

    /// Past the window, the bar is full and the figure says by how much.
    #[test]
    fn a_context_past_its_window_is_not_clamped() {
        let mut app = bare();
        sent(&mut app, 210_000, "opus-5", Some(200_000));
        assert_eq!(
            context_of(&app, 39),
            ["context 105% ▓▓▓▓▓▓▓▓▓▓▓▓ 210k / 200k"]
        );
    }

    /// A context no window could hold draws the most the column shows rather
    /// than twenty digits of percent.
    #[test]
    fn a_context_far_past_its_window_draws_at_most_999_percent() {
        let mut app = bare();
        sent(&mut app, u64::MAX, "opus-5", Some(1));
        assert_eq!(
            context_of(&app, 39),
            ["context 999% ▓▓▓▓▓▓▓▓▓▓▓▓ 18447Q / 1"]
        );
    }

    /// The meter gives up cells before the figures give up characters.
    #[test]
    fn a_narrow_pane_shortens_the_meter_and_keeps_the_figures() {
        let mut app = bare();
        sent(&mut app, 76_000, "opus-5", Some(200_000));
        assert_eq!(context_of(&app, 30), ["context  38% ▓▓░░░░ 76k / 200k"]);
    }

    #[test]
    fn the_context_rows_the_pane_is_sized_for_are_the_rows_it_draws() {
        let mut app = bare();
        assert_eq!(context_rows(&app), context_of(&app, 39).len());
        sent(&mut app, 76_000, "opus-5", None);
        assert_eq!(context_rows(&app), context_of(&app, 39).len());
    }

    /// The pane is sized from the row count before the rows are built, so the
    /// two have to agree or the pane clips the cache row off its own bottom.
    #[test]
    fn the_token_rows_the_pane_is_sized_for_are_the_rows_it_draws() {
        for records in [
            &[][..],
            &[("opus-5", 100)][..],
            &[("opus-5", 100), ("haiku-4-5", 50), ("sonnet-5", 20)][..],
        ] {
            let app = spending(records);
            assert_eq!(spend_rows(&app), spend_of(&app, 66).len(), "{records:?}");
        }
    }

    /// Tokens only the backend's turn totals reported, which no message says
    /// which model spent, get no row of their own: each model's count reads
    /// as the floor it then is, and the pane is sized for what it draws.
    #[test]
    fn tokens_no_message_reported_make_each_models_count_a_floor() {
        let mut app = spending(&[("opus-5", 100), ("haiku-4-5", 50)]);
        let counts = |input, cache_read| niobe_core::event::TokenCounts {
            input,
            output: 0,
            cache_read,
            cache_write: 0,
            cache_write_1h: None,
        };
        app.apply(&niobe_core::event::Event::TurnTotalDiffers {
            per_message: counts(10, 0),
            reported: counts(12, 118_070),
            backend_session: None,
            unfinished: Vec::new(),
        });

        let rows = spend_of(&app, 66);
        assert_eq!(spend_rows(&app), rows.len());
        assert_eq!(rows.len(), 3, "two models and the cache: {rows:?}");
        assert!(rows[0].trim_end().ends_with(" ≥100"), "{rows:?}");
        assert!(rows[1].trim_end().ends_with(" ≥50"), "{rows:?}");
        assert!(rows[2].starts_with(CACHE_LABEL), "{rows:?}");
        assert!(!rows.iter().any(|row| row.contains("118k")), "{rows:?}");
    }

    /// A model nothing was billed under is not a model at 0%: the row is
    /// absent, and with no model at all the block has no rows, rather than
    /// a bar at nothing or a line saying there is none.
    #[test]
    fn a_model_that_spent_nothing_gets_no_row() {
        assert!(spend_of(&spending(&[]), 66).is_empty());

        let nothing_spent = spending(&[("opus-5", 0)]);
        assert_eq!(
            nothing_spent.session().totals().records,
            1,
            "the record was folded"
        );
        assert!(spend_of(&nothing_spent, 66).is_empty());
    }

    /// The label column is as wide as the widest label in the block, so the
    /// figures line up, and the meter gives up cells until the row fits — the
    /// same order of precedence a window row has.
    #[test]
    fn a_token_row_fits_the_pane_it_is_drawn_in() {
        let app = spending(&[
            ("claude-opus-5", 62_000),
            ("claude-sonnet-5-20250929", 11_000),
            ("claude-haiku-4-5-20251001", 3_000),
        ]);

        for width in [39, 45, 66] {
            for row in spend_of(&app, width) {
                assert!(
                    text::width(&row) <= width,
                    "{row:?} is {} columns in a pane {width} wide",
                    text::width(&row)
                );
            }
        }
        // The shares and the counts survive the narrowest width; only the
        // meter gives ground.
        // 62k of 76k is 81.6%, 11k is 14.5% and 3k is 3.9%; floored that is
        // 81 + 14 + 3, and the two percent left over go to the two shares
        // flooring cut by most.
        let narrow = spend_of(&app, 39);
        assert!(
            narrow[0].contains(" 82%") && narrow[0].contains("62k"),
            "{narrow:?}"
        );
        assert!(narrow[1].contains(" 14%"), "{narrow:?}");
        assert!(narrow[2].contains("  4%"), "{narrow:?}");
        assert_eq!(narrow.len(), 4, "{narrow:?}");
    }

    /// Where no request has been eligible for a cache, the row has no figure —
    /// and no count beside one either.
    #[test]
    fn the_cache_row_reads_an_em_dash_before_anything_was_eligible() {
        let mut app = spending(&[]);
        app.apply(&niobe_core::event::Event::Usage(Usage {
            input: 0,
            output: 400,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: "opus-5".to_owned(),
            cost_usd: Some(0.01),
            settles_model: Some(false),
            fast: false,
        }));

        let rows = spend_of(&app, 66);
        let cache = rows.last().expect("the cache row is the last of them");
        assert!(cache.starts_with("cache hit"), "{rows:?}");
        assert!(cache.contains('—'), "{rows:?}");
        assert!(!cache.contains('%'), "{rows:?}");
        assert!(!cache.contains('0'), "{rows:?}");
    }

    /// Every section's header, each at its fullest: every figure it can
    /// carry, with the failures, cancellations and ignored tests that a quiet
    /// session leaves out.
    fn every_header(theme: &Theme) -> Vec<(&'static str, Vec<Figure>)> {
        let tools = ToolTotals {
            finished: 1234,
            failed: 17,
            denied: 3,
            stopped: 5,
            output_bytes: 168_000,
            ..ToolTotals::default()
        };
        vec![
            ("Sub-agents", agent_figures(2, 13, 4, (1, 0), theme)),
            (
                "Working tree",
                changed_figures(23, "+9770".to_owned(), "−2590".to_owned(), theme),
            ),
            ("Tools", tool_summary(&tools, theme)),
        ]
    }

    /// A sub-agent still running when the conversation is cleared goes on in
    /// the new one, and the fold counts it running there: the section lists
    /// it under the header that counts it, rather than saying none was
    /// spawned beneath `1 running`.
    #[test]
    fn a_sub_agent_running_across_a_clear_is_listed_under_the_count_of_it() {
        use niobe_core::event::{AgentId, Event};
        let mut app = App::new(crate::app::Repo::default());
        app.apply(&Event::UserMessage {
            text: "look around".to_owned(),
        });
        for id in ["a1", "a2"] {
            app.apply(&Event::AgentSpawn {
                id: AgentId::new(id),
                parent: None,
                kind: None,
                label: format!("explore {id}"),
            });
        }
        app.apply(&Event::AgentExit {
            id: AgentId::new("a2"),
            outcome: niobe_core::event::AgentOutcome::Completed,
        });
        app.apply(&Event::TurnEnded);
        app.apply(&Event::Cleared);

        let theme = Theme::default();
        let rows: Vec<String> = agent_rows(&app, app.session(), 60, &theme)
            .iter()
            .map(line_text)
            .collect();
        assert!(rows[0].contains("1 running"), "{rows:?}");
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows[1].contains("explore a1"), "{rows:?}");
    }

    /// The greeting's card is drawn whole where it fits, and over a pane too
    /// short for it draws nothing rather than half of it.
    #[test]
    fn the_greetings_card_is_drawn_whole_or_not_at_all() {
        let theme = Theme::default();
        let shown = |height: u16| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, height))
                    .expect("a test terminal");
            let mut rows = 0;
            terminal
                .draw(|frame| {
                    if let Some((lines, card)) = welcome_card(frame.area(), &theme) {
                        draw_card(frame, card, lines, &theme);
                        rows = card.height;
                    }
                })
                .expect("drawing never fails on a test backend");
            let buffer = terminal.backend().buffer();
            let text: String = (0..height)
                .map(|y| {
                    as_a_terminal_shows(buffer, y)
                        .into_iter()
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            (rows, text)
        };

        let (rows, whole) = shown(14);
        assert!(whole.contains("Welcome to Niobe"), "{whole}");
        assert!(whole.contains("Start by entering"), "{whole}");
        assert_eq!(rows, 6, "{whole}");

        let (rows, none) = shown(5);
        assert_eq!(rows, 0, "{none}");
        assert!(none.trim().is_empty(), "{none}");
    }

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    fn figure_text(figure: &Figure) -> String {
        figure
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// The header drawn from exactly `kept`, in order, each whole and set off
    /// by its own separator.
    fn header_of(name: &str, kept: &[&Figure]) -> String {
        let mut said = format!("▾ {name}");
        for (i, figure) in kept.iter().enumerate() {
            said.push_str(match i {
                0 => "  ",
                _ => figure.sep,
            });
            said.push_str(&figure_text(figure));
        }
        said
    }

    /// Which of `figures` the drawn header kept, read back by rebuilding the
    /// header from every subset in order until one matches exactly.
    fn kept_by<'a>(name: &str, figures: &'a [Figure], drawn: &str) -> Option<Vec<&'a Figure>> {
        (0u32..1 << figures.len()).find_map(|mask| {
            let kept: Vec<&Figure> = figures
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, figure)| figure)
                .collect();
            (header_of(name, &kept) == drawn).then_some(kept)
        })
    }

    #[test]
    fn a_wide_agent_tag_leaves_the_agents_status_whole_at_the_pane_edge() {
        let theme = Theme::default();
        let line = AgentLine {
            tag: "漢字漢字",
            task: "書く",
            doing: None,
            model: None,
            ..agent_line("", "", None)
        };
        let columns = AgentColumns::of(std::slice::from_ref(&line));
        let row = line_text(&agent_row(&line, columns.fitted(60), &theme));
        assert!(row.ends_with("  5m 38s"), "{row:?}");
        assert_eq!(text::width(&row), 60, "{row:?}");
    }

    #[test]
    fn a_wide_tool_family_keeps_the_count_column_in_line() {
        let theme = Theme::default();
        let name = text::width("漢字サーバー");
        let wide = line_text(&bar_line(("漢字サーバー", name), 3, 0, 3, 12, &theme));
        let plain = line_text(&bar_line(("Read", name), 3, 0, 3, 12, &theme));
        let count_cell = |row: &str| row.find(" 3 ").map(|at| text::width(&row[..at]));
        assert_eq!(count_cell(&wide), count_cell(&plain), "{wide:?} {plain:?}");
        assert_eq!(
            text::width(&wide),
            text::width(&plain),
            "{wide:?} {plain:?}"
        );
    }

    #[test]
    fn a_narrow_header_keeps_whole_figures_and_the_one_it_is_read_for() {
        let theme = Theme::default();
        for (name, figures) in every_header(&theme) {
            let line = section_header(false, name, figures.clone(), 39, &theme);
            let drawn = line_text(&line);
            assert!(text::width(&drawn) <= 39, "{drawn:?} overflows 39 columns");
            let kept = kept_by(name, &figures, &drawn)
                .unwrap_or_else(|| panic!("{drawn:?} is not whole figures of {name}"));
            assert!(
                kept.iter().any(|figure| figure.rank == 0),
                "{drawn:?} lost the figure {name} is read for"
            );
        }
    }

    #[test]
    fn a_tools_header_too_narrow_for_its_bytes_keeps_its_failures() {
        let theme = Theme::default();
        let tools = ToolTotals {
            finished: 6,
            failed: 2,
            denied: 0,
            output_bytes: 168_000,
            ..ToolTotals::default()
        };
        let line = section_header(false, "Tools", tool_summary(&tools, &theme), 34, &theme);
        assert_eq!(line_text(&line), "▾ Tools  6 calls ✗ 2 · 0 denied");
        let line = section_header(false, "Tools", tool_summary(&tools, &theme), 19, &theme);
        assert_eq!(line_text(&line), "▾ Tools  ✗ 2");
    }

    #[test]
    fn no_header_figure_is_ever_cut_at_any_width() {
        let theme = Theme::default();
        for (name, figures) in every_header(&theme) {
            for width in 0..=120 {
                let line = section_header(false, name, figures.clone(), width, &theme);
                let drawn = line_text(&line);
                assert!(
                    kept_by(name, &figures, &drawn).is_some(),
                    "{drawn:?} at {width} columns is not whole figures of {name}"
                );
            }
        }
    }

    #[test]
    fn the_least_important_figure_gives_way_first_and_the_rest_keep_their_order() {
        let theme = Theme::default();
        let figures = agent_figures(2, 13, 4, (1, 0), &theme);
        let full = section_header(false, "Sub-agents", figures.clone(), 200, &theme);
        assert_eq!(
            line_text(&full),
            "▾ Sub-agents  2 running · 13 spawned · 4 failed · 1 cancelled"
        );
        let narrow = section_header(false, "Sub-agents", figures, 39, &theme);
        assert_eq!(line_text(&narrow), "▾ Sub-agents  2 running · 4 failed");
    }

    /// An edit of `lines` lines to `path`, as the transcript's own entry.
    fn edited(app: &mut App, id: &str, lines: usize) {
        use niobe_core::event::{Event, ToolOutcome};
        let path = format!("{id}.rs");
        app.apply(&Event::ToolCallStart {
            id: id.into(),
            name: "Write".to_owned(),
            input: path.clone(),
            summary: Some(path.clone()),
            agent: None,
            touches: Vec::new(),
        });
        app.apply(&Event::ToolCallEnd {
            id: id.into(),
            name: "Write".to_owned(),
            input: path.clone(),
            output: String::new(),
            bytes: 64,
            outcome: ToolOutcome::Ok,
            summary: Some(path.clone()),
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        });
        let written: String = (1..=lines).map(|n| format!("line {n}\n")).collect();
        app.apply(&Event::FileChange {
            path,
            added: Some(lines as u64),
            removed: Some(0),
            hunks: vec![niobe_core::diff::Hunk::created(&written).expect("lines to write")],
            scope: niobe_core::event::ChangeScope::Project,
        });
        app.apply(&Event::AssistantMessage {
            text: format!("wrote {id}"),
            agent: None,
        });
    }

    /// Calls with nothing under them are rows of one table: no blank line
    /// between them, and one after the last before the assistant speaks. A
    /// call with a diff under it keeps its blank line.
    #[test]
    fn calls_with_nothing_under_them_are_drawn_on_consecutive_lines() {
        use niobe_core::event::{Event, ToolOutcome};
        let mut app = App::new(crate::app::Repo::default());
        for (id, name) in [("t1", "Read"), ("t2", "Bash"), ("t3", "Read")] {
            app.apply(&Event::ToolCallStart {
                id: id.into(),
                name: name.to_owned(),
                input: String::new(),
                summary: Some(format!("{id} does")),
                agent: None,
                touches: Vec::new(),
            });
            app.apply(&Event::ToolCallEnd {
                id: id.into(),
                name: name.to_owned(),
                input: String::new(),
                output: String::new(),
                bytes: 64,
                outcome: ToolOutcome::Ok,
                summary: Some(format!("{id} does")),
                exit_code: None,
                error: None,
                command: None,
                untrimmed: None,
                decided: None,
                images: Vec::new(),
            });
        }
        edited(&mut app, "after", 2);

        let theme = Theme::default();
        let (entries, commands, drawn) = app.entries_to_draw();
        drawn.update(
            entries,
            commands,
            60,
            Detail::default(),
            Arrangement::default(),
            &theme,
        );
        let rows: Vec<String> = drawn
            .lines(0, 12)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();
        // The name column is as wide as `Write`, the widest name drawn.
        assert!(rows[0].starts_with("⚙ Read  t1 does"), "{rows:?}");
        // A shell call names the program it ran, `t2`, not the command.
        assert!(rows[1].starts_with("⚙ Bash  t2 "), "{rows:?}");
        assert!(rows[2].starts_with("⚙ Read  t3 does"), "{rows:?}");
        assert_eq!(rows[3], "", "a call with a diff stands apart: {rows:?}");
        assert!(rows[4].starts_with("⚙ Write after.rs"), "{rows:?}");
        let diff_ends = rows
            .iter()
            .position(|row| row.contains("wrote after"))
            .expect("the reply is drawn");
        assert!(rows[diff_ends].starts_with("◆ "), "{rows:?}");
        assert_eq!(
            rows[diff_ends - 1],
            "",
            "a diff keeps its blank line: {rows:?}"
        );
    }

    /// Notable only, each run of routine entries is one row saying how many
    /// it left out, where they were; what is notable is drawn as it was.
    #[test]
    fn summed_up_each_run_of_the_sessions_calls_is_one_line_and_what_asks_to_be_read_stays() {
        use crate::app::Call;
        let entry = |kind, head: &str, calls: Vec<Call>, agent: Option<&str>| Entry {
            queued: false,
            kind,
            head: head.to_owned(),
            meta: String::new(),
            body: String::new(),
            streaming: false,
            at: None,
            calls,
            agent: agent.map(str::to_owned),
            attention: Attention::Routine,
            pictures: Vec::new(),
        };
        let ok = |what: &str| {
            let mut call = Call::started(what.to_owned(), None);
            call.outcome = Some(niobe_core::event::ToolOutcome::Ok);
            call
        };
        let failing = |what: &str| {
            let mut call = ok(what);
            call.outcome = Some(niobe_core::event::ToolOutcome::Failed);
            call
        };
        let failed = failing("gone.py");
        let entries = [
            entry(EntryKind::Agent, "claude", Vec::new(), None),
            entry(EntryKind::Tool, "Read", vec![ok("a.py")], None),
            entry(EntryKind::SubAgent, "deep1", Vec::new(), Some("deep1")),
            entry(EntryKind::Tool, "Read", vec![ok("b.py")], Some("deep1")),
            entry(EntryKind::Tool, "Grep", vec![ok("etag")], None),
            entry(EntryKind::Tool, "Read", vec![failed.clone()], Some("deep1")),
            entry(EntryKind::Tool, "Read", vec![ok("c.py")], None),
            entry(EntryKind::Tool, "Read", vec![failed], None),
            entry(EntryKind::Tool, "Agent", vec![ok("review")], None),
            entry(EntryKind::Agent, "claude", Vec::new(), None),
            entry(EntryKind::Tool, "Edit", vec![ok("a.py")], None),
            entry(
                EntryKind::Failure,
                "Bash",
                vec![ok("ls"), failing("make"), ok("pwd")],
                None,
            ),
        ];

        assert_eq!(
            order(&entries, false, false, None, true),
            [
                Slot::Entry(0),
                Slot::Summary { first: 1, last: 4 },
                Slot::Entry(5),
                Slot::Summary { first: 6, last: 6 },
                Slot::Entry(7),
                Slot::Summary { first: 8, last: 8 },
                Slot::Entry(9),
                Slot::Summary {
                    first: 10,
                    last: 11
                },
                Slot::Entry(11),
            ],
            "a sub-agent's words and calls are left out without ending the run; \
             its failure, the session's own and a hand-off are rows, and a run \
             with a failure in it is counted on the line and drawn after it"
        );
        assert_eq!(
            summary_of(&entries, 10, 11),
            "Edited 1 file, ran 2 shell commands"
        );
        assert_eq!(
            summary_of(&entries, 1, 4),
            "Read 1 file, searched for 1 pattern"
        );

        let every: Vec<Slot> = (0..entries.len()).map(Slot::Entry).collect();
        assert_eq!(order(&entries, false, false, None, false), every);
        assert_eq!(
            order(&entries, false, false, Some("deep1"), true),
            [
                Slot::Entry(2),
                Slot::Summary { first: 3, last: 3 },
                Slot::Entry(5),
            ],
            "narrowed to one agent, its calls are summed up as the session's are"
        );
        assert_eq!(summary_of(&entries, 3, 3), "Read 1 file");
    }

    /// A command that exited non-zero asks nothing of the operator, whoever
    /// ran it: a sub-agent's is left to the view narrowed to it, as its other
    /// calls are, while one refused stays a row.
    #[test]
    fn a_sub_agents_command_that_exited_non_zero_is_no_row_of_the_sessions_view() {
        use niobe_core::event::{AgentId, Event, ToolOutcome};
        let mut app = App::new(crate::app::Repo::default());
        let agent = AgentId::new("a1");
        app.apply(&Event::AgentSpawn {
            id: agent.clone(),
            parent: None,
            kind: None,
            label: "deep".to_owned(),
        });
        let mut ran = |id: &str, outcome, exit_code| {
            app.apply(&Event::ToolCallStart {
                id: id.into(),
                name: "Bash".to_owned(),
                input: String::new(),
                summary: Some("./fuzz".to_owned()),
                agent: Some(agent.clone()),
                touches: Vec::new(),
            });
            app.apply(&Event::ToolCallEnd {
                id: id.into(),
                name: "Bash".to_owned(),
                input: String::new(),
                output: String::new(),
                bytes: 0,
                outcome,
                summary: Some("./fuzz".to_owned()),
                exit_code,
                error: Some("sh: fuzz: not found".to_owned()),
                command: Some("./fuzz".to_owned()),
                untrimmed: None,
                decided: None,
                images: Vec::new(),
            });
        };
        ran("t1", ToolOutcome::Failed, Some(127));
        ran("t2", ToolOutcome::Denied, None);

        let mut row = |compact| {
            let detail = Detail {
                compact,
                ..Detail::default()
            };
            let (entries, commands, drawn) = app.entries_to_draw();
            drawn.update(
                entries,
                commands,
                80,
                detail,
                Arrangement::default(),
                &Theme::default(),
            );
            drawn
                .lines(0, 40)
                .iter()
                .flat_map(|line| &line.spans)
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };
        let every = row(false);
        assert!(
            every.contains("1 failed") && every.contains("1 denied"),
            "{every}"
        );
        let summed = row(true);
        assert!(summed.contains("denied"), "{summed}");
        assert!(
            !summed.contains("failed") && !summed.contains("exit 127"),
            "{summed}"
        );
    }

    #[test]
    fn notable_only_leaves_each_run_of_routine_entries_as_a_count_where_it_was() {
        use niobe_core::event::{Event, ToolOutcome};
        let mut app = App::new(crate::app::Repo::default());
        let read = |app: &mut App, id: &str| {
            app.apply(&Event::ToolCallStart {
                id: id.into(),
                name: if id == "t2" { "Grep" } else { "Read" }.to_owned(),
                input: String::new(),
                summary: Some(format!("{id} does")),
                agent: None,
                touches: Vec::new(),
            });
            app.apply(&Event::ToolCallEnd {
                id: id.into(),
                name: "Read".to_owned(),
                input: String::new(),
                output: String::new(),
                bytes: 64,
                outcome: ToolOutcome::Ok,
                summary: Some(format!("{id} does")),
                exit_code: None,
                error: None,
                command: None,
                untrimmed: None,
                decided: None,
                images: Vec::new(),
            });
        };
        read(&mut app, "t1");
        read(&mut app, "t2");
        edited(&mut app, "after", 1);
        read(&mut app, "t3");

        let theme = Theme::default();
        let detail = Detail {
            notable_only: true,
            ..Detail::default()
        };
        let (entries, commands, drawn) = app.entries_to_draw();
        drawn.update(
            entries,
            commands,
            60,
            detail,
            Arrangement::default(),
            &theme,
        );
        let rows: Vec<String> = drawn
            .lines(0, 40)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();
        let text = rows.join("\n");
        assert!(rows[0].starts_with("… 2 routine entries hidden"), "{text}");
        assert!(
            !text.contains("t1 does") && !text.contains("t3 does"),
            "{text}"
        );
        assert!(text.contains("⚙ Write after.rs"), "{text}");
        assert!(text.contains("wrote after"), "{text}");
        assert!(
            rows.iter()
                .any(|row| row.starts_with("… 1 routine entry hidden")),
            "the read after the reply is counted where it was: {text}"
        );
    }

    /// Grouped by agent and notable only, the count under an agent's heading
    /// is of that agent's rows alone: the session's routine rows after the
    /// group are counted where they are, on a row of their own, not added
    /// to what the heading says the agent left out.
    #[test]
    fn grouped_and_notable_only_the_count_under_a_heading_is_the_agents_alone() {
        use niobe_core::event::{AgentId, Event};
        let mut app = App::new(crate::app::Repo::default());
        app.apply(&Event::UserMessage {
            text: "go".to_owned(),
        });
        app.apply(&Event::AgentSpawn {
            id: AgentId::new("toolu_a"),
            parent: None,
            kind: Some("Explore".to_owned()),
            label: "Explore: look".to_owned(),
        });
        let start = |id: &str, agent: Option<&str>| Event::ToolCallStart {
            id: id.into(),
            name: if agent.is_some() { "Read" } else { "Grep" }.to_owned(),
            input: String::new(),
            summary: Some(format!("{id}.rs")),
            agent: agent.map(AgentId::new),
            touches: Vec::new(),
        };
        app.apply(&start("a1", Some("toolu_a")));
        app.apply(&start("m1", None));

        let at = |head: &str| {
            app.entries()
                .iter()
                .position(|entry| entry.head == head)
                .expect("the entry is in the transcript")
        };
        let (agents, session) = (at("Read"), at("Grep"));
        let order = order(app.entries(), true, true, None, true);
        assert_eq!(
            order[1..3],
            [
                Slot::Heading {
                    first: agents,
                    calls: 1
                },
                Slot::Hidden {
                    first: agents,
                    last: agents,
                    count: 1
                },
            ],
            "{order:?}"
        );
        assert_eq!(
            order.get(3),
            Some(&Slot::Hidden {
                first: session,
                last: session,
                count: 1
            }),
            "the session's own row is counted on its own: {order:?}"
        );
    }

    /// A count of routine rows stands for every row it counts, from its
    /// first to its last; grouped by agent, a session's row between an
    /// agent's two is counted in another place and is not among them.
    #[test]
    fn a_count_of_routine_rows_stands_for_the_rows_it_counts_alone() {
        use niobe_core::event::{AgentId, Event};
        let mut app = App::new(crate::app::Repo::default());
        app.apply(&Event::UserMessage {
            text: "go".to_owned(),
        });
        app.apply(&Event::AgentSpawn {
            id: AgentId::new("toolu_a"),
            parent: None,
            kind: Some("Explore".to_owned()),
            label: "Explore: look".to_owned(),
        });
        for (id, name, agent) in [
            ("a1", "Read", Some("toolu_a")),
            ("m1", "Grep", None),
            ("a2", "Glob", Some("toolu_a")),
        ] {
            app.apply(&Event::ToolCallStart {
                id: id.into(),
                name: name.to_owned(),
                input: String::new(),
                summary: Some(format!("{id}.rs")),
                agent: agent.map(AgentId::new),
                touches: Vec::new(),
            });
        }
        let at = |head: &str| {
            app.entries()
                .iter()
                .position(|entry| entry.head == head)
                .expect("the entry is in the transcript")
        };
        let (first, session, last) = (at("Read"), at("Grep"), at("Glob"));
        let entries = app.entries();

        let grouped = order(entries, true, true, None, true);
        let agents = Slot::Hidden {
            first,
            last,
            count: 2,
        };
        assert!(grouped.contains(&agents), "{grouped:?}");
        assert!(agents.stands_for(last, entries, true));
        assert!(!agents.stands_for(session, entries, true));

        let flat = order(entries, false, true, None, false);
        let all = Slot::Hidden {
            first,
            last,
            count: 3,
        };
        assert!(flat.contains(&all), "{flat:?}");
        assert!(all.stands_for(session, entries, false));
        assert!(!all.stands_for(last.saturating_add(1), entries, false));
    }

    /// Grouped by agent, each agent's rows in a turn are drawn together
    /// under a heading where it first did something; the session's own row
    /// stays where it was, and so does the next turn's prompt.
    #[test]
    fn grouped_by_agent_each_agents_rows_are_drawn_under_its_heading() {
        use niobe_core::event::{AgentId, Event};
        let mut app = App::new(crate::app::Repo::default());
        app.apply(&Event::UserMessage {
            text: "go".to_owned(),
        });
        for (id, kind) in [("toolu_a", "Explore"), ("toolu_b", "general-purpose")] {
            app.apply(&Event::AgentSpawn {
                id: AgentId::new(id),
                parent: None,
                kind: Some(kind.to_owned()),
                label: format!("{kind}: look at {id}"),
            });
        }
        let start = |id: &str, agent: Option<&str>| Event::ToolCallStart {
            id: id.into(),
            name: "Read".to_owned(),
            input: String::new(),
            summary: Some(format!("{id}.rs")),
            agent: agent.map(AgentId::new),
            touches: Vec::new(),
        };
        app.apply(&start("a1", Some("toolu_a")));
        app.apply(&start("b1", Some("toolu_b")));
        app.apply(&start("m1", None));
        app.apply(&start("a2", Some("toolu_a")));
        app.apply(&start("b2", Some("toolu_b")));

        let theme = Theme::default();
        let drawn_as = |app: &mut App| -> Vec<String> {
            let headings = app.grouped_by_agent().then(|| app.agent_headings());
            let (entries, commands, drawn) = app.entries_to_draw();
            drawn.update(
                entries,
                commands,
                60,
                Detail::default(),
                Arrangement {
                    headings: headings.as_deref(),
                    only: None,
                },
                &theme,
            );
            drawn
                .lines(0, 20)
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect()
                })
                .map(|row: String| row.trim_end().to_owned())
                .filter(|row| !row.is_empty())
                .collect()
        };

        // The prompt's bubble is three rows: its top end, its words and its
        // bottom end.
        let interleaved = drawn_as(&mut app);
        assert!(interleaved[3].contains("explore a1.rs"), "{interleaved:?}");
        assert!(interleaved[4].contains("general b1.rs"), "{interleaved:?}");

        app.group_by_agent();
        let grouped = drawn_as(&mut app);
        let rows: Vec<&str> = grouped.iter().skip(3).map(String::as_str).collect();
        assert!(
            rows[0].starts_with("▾ explore") && rows[0].contains("look at toolu_a"),
            "{grouped:?}"
        );
        assert!(rows[0].ends_with("2 calls"), "{grouped:?}");
        assert!(
            rows[1].contains("a1.rs") && rows[2].contains("a2.rs"),
            "{grouped:?}"
        );
        assert!(
            !rows[1].contains("explore"),
            "the heading names the agent: {grouped:?}"
        );
        assert!(rows[3].starts_with("▾ general"), "{grouped:?}");
        assert!(
            rows[4].contains("b1.rs") && rows[5].contains("b2.rs"),
            "{grouped:?}"
        );
        assert!(
            rows[6].contains("m1.rs"),
            "the session's own row stays: {grouped:?}"
        );
    }

    /// Narrowed to one agent, the transcript's places hold other entries
    /// than they did: the agent's second reply now stands where its first
    /// was drawn. Two replies of one length folded in the same tick differ
    /// in nothing a laid-out entry was keyed by but their words, and each
    /// must still be drawn with its own.
    #[test]
    fn narrowed_to_one_agent_each_of_its_replies_is_drawn_with_its_own_words() {
        use niobe_core::event::{AgentId, Event};
        let mut app = App::new(crate::app::Repo::default());
        let agent = AgentId::new("toolu_a");
        app.apply(&Event::UserMessage {
            text: "look".to_owned(),
        });
        app.apply(&Event::AgentSpawn {
            id: agent.clone(),
            parent: None,
            kind: Some("Explore".to_owned()),
            label: "find it".to_owned(),
        });
        for said in ["first words", "later reply"] {
            app.apply(&Event::AssistantMessage {
                text: said.to_owned(),
                agent: Some(agent.clone()),
            });
        }

        let theme = Theme::default();
        let drawn_as = |app: &mut App, only: Option<&str>| -> String {
            let (entries, commands, drawn) = app.entries_to_draw();
            drawn.update(
                entries,
                commands,
                60,
                Detail::default(),
                Arrangement {
                    headings: None,
                    only,
                },
                &theme,
            );
            drawn
                .lines(0, 40)
                .iter()
                .flat_map(|line| line.spans.iter().map(|span| span.content.to_string()))
                .collect()
        };

        let everything = drawn_as(&mut app, None);
        assert!(everything.contains("later reply"), "{everything}");
        let tag = app.agent_tags()[0].clone();
        let narrowed = drawn_as(&mut app, Some(&tag));
        assert_eq!(narrowed.matches("first words").count(), 1, "{narrowed}");
        assert_eq!(narrowed.matches("later reply").count(), 1, "{narrowed}");
    }

    /// An agent's edit, drawn with its diff under it, and a call of its the
    /// operator refused before it ran are that agent's work as much as its
    /// reads: grouped, they are drawn under its heading and counted there,
    /// not left among the session's own rows, where the grouping draws no
    /// tag on a row and they would read as the session's.
    #[test]
    fn grouped_by_agent_an_agents_edit_and_refusal_are_drawn_under_its_heading() {
        use niobe_core::event::{AgentId, Event, PermissionDecision, ToolOutcome};
        let mut app = App::new(crate::app::Repo::default());
        app.apply(&Event::UserMessage {
            text: "go".to_owned(),
        });
        app.apply(&Event::AgentSpawn {
            id: AgentId::new("toolu_a"),
            parent: None,
            kind: Some("Explore".to_owned()),
            label: "Explore: fix a".to_owned(),
        });
        let start = |id: &str, name: &str, agent: Option<&str>| Event::ToolCallStart {
            id: id.into(),
            name: name.to_owned(),
            input: String::new(),
            summary: Some(format!("{id}.rs")),
            agent: agent.map(AgentId::new),
            touches: Vec::new(),
        };
        app.apply(&start("a1", "Read", Some("toolu_a")));
        app.apply(&start("m1", "Read", None));
        app.apply(&start("a2", "Write", Some("toolu_a")));
        app.apply(&Event::ToolCallEnd {
            id: "a2".into(),
            name: "Write".to_owned(),
            input: String::new(),
            output: String::new(),
            bytes: 0,
            outcome: ToolOutcome::Ok,
            summary: Some("a2.rs".to_owned()),
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        });
        app.apply(&Event::FileChange {
            path: "a2.rs".to_owned(),
            added: Some(1),
            removed: Some(0),
            hunks: vec![niobe_core::diff::Hunk::created("one\n").expect("a line to write")],
            scope: niobe_core::event::ChangeScope::Project,
        });
        app.apply(&Event::PermissionRequest {
            id: "a3".into(),
            tool: "Bash".to_owned(),
            input: "rm -rf /".to_owned(),
            target: Some("rm -rf /".to_owned()),
            proposal: None,
            reason: None,
            agent: Some(AgentId::new("toolu_a")),
            no_standing_answer: false,
        });
        app.apply(&Event::PermissionResponse {
            id: "a3".into(),
            decision: PermissionDecision::Deny,
            message: None,
            answers: Vec::new(),
        });
        app.apply(&start("m2", "Grep", None));

        let index = |head: &str, meta: &str| {
            app.entries()
                .iter()
                .position(|entry| entry.head == head && entry.meta.contains(meta))
                .expect("the entry is in the transcript")
        };
        let (read, session, write, denied, grep) = (
            index("Read", ""),
            app.entries()
                .iter()
                .rposition(|entry| entry.head == "Read")
                .expect("the session's read"),
            index("Write", ""),
            index("denied", "Bash"),
            index("Grep", ""),
        );
        let user = 0;
        assert_eq!(
            order(app.entries(), true, false, None, true),
            vec![
                Slot::Entry(user),
                Slot::Heading {
                    first: read,
                    calls: 2
                },
                Slot::Entry(read),
                Slot::Entry(write),
                Slot::Entry(denied),
                Slot::Entry(session),
                Slot::Entry(grep),
            ]
        );
    }

    /// A test run in progress says how long it has run, so the clock moving
    /// lays it out again — once a second, and nothing else with it.
    #[test]
    fn the_clock_lays_out_again_only_a_test_run_still_going_and_once_a_second() {
        let second = |millis: u64| {
            crate::clock::Stamp::new(
                std::time::UNIX_EPOCH + std::time::Duration::from_millis(millis),
                None,
            )
        };
        let start = |id: &str, command: &str| niobe_core::Event::ToolCallStart {
            id: id.into(),
            name: "Bash".to_owned(),
            input: String::new(),
            summary: Some(command.to_owned()),
            agent: None,
            touches: Vec::new(),
        };
        let mut app = App::new(crate::app::Repo::default());
        app.apply_at(&start("l1", "ls"), second(0));
        app.apply_at(
            &niobe_core::Event::UserMessage {
                text: "and the tests".to_owned(),
            },
            second(0),
        );
        app.apply_at(&start("t1", "cargo test"), second(1_000));
        let keys = |now: u64| -> Vec<u64> {
            let detail = Detail {
                now: Some(second(now)),
                ..Detail::default()
            };
            app.entries()
                .iter()
                .map(|entry| drawn_from(entry, 120, detail, colours_key(&Theme::default()), 0))
                .collect()
        };

        let at = keys(5_000);
        assert_eq!(at, keys(5_900), "the same whole second draws the same");
        let later = keys(6_000);
        let changed: Vec<usize> = (0..at.len()).filter(|&i| at[i] != later[i]).collect();
        assert_eq!(changed, vec![at.len() - 1], "only the test run moved");
    }

    #[test]
    fn a_themes_scene_is_no_part_of_what_the_transcript_is_laid_out_from() {
        use crate::theme::Scene;
        let skyline = crate::cyber();
        let raining = Theme {
            scene: Scene::Rain,
            ..skyline
        };
        let recoloured = Theme {
            fg: ratatui::style::Color::Rgb(1, 2, 3),
            ..raining
        };

        assert_ne!(skyline.scene, raining.scene, "the two scenes differ");
        assert_eq!(colours_key(&skyline), colours_key(&raining));
        assert_ne!(colours_key(&raining), colours_key(&recoloured));
    }

    #[test]
    fn opening_the_diffs_lays_out_again_only_the_entries_that_hold_a_cut_one() {
        let mut app = App::new(crate::app::Repo::default());
        edited(&mut app, "short", 3);
        edited(&mut app, "long", crate::hunks::MAX_ROWS + 10);
        let keys = |detail: Detail| -> Vec<u64> {
            app.entries()
                .iter()
                .map(|entry| drawn_from(entry, 120, detail, colours_key(&Theme::default()), 0))
                .collect()
        };

        let cut = keys(Detail::default());
        let open = keys(Detail {
            diffs_open: true,
            ..Detail::default()
        });

        let changed: Vec<usize> = (0..cut.len()).filter(|&at| cut[at] != open[at]).collect();
        let long = app
            .entries()
            .iter()
            .position(holds_a_cut_diff)
            .expect("the long write is cut");
        assert_eq!(changed, vec![long]);
    }

    /// An edit to one of the agent's own notes the backend sent no lines of
    /// — a sub-agent's edit, or a `replace_all` with no patch — still reads
    /// `updated memory` only while the diffs are shut, so Ctrl+T draws it
    /// again, both ways, as a shell that opened on that switch draws it.
    #[test]
    fn opening_the_diffs_draws_again_a_note_edited_with_no_lines_both_ways() {
        use niobe_core::event::{ChangeScope, Event, ToolOutcome};
        let note = "/home/me/.claude/projects/-w-app/memory/notes.md";
        let session = |diffs_open: bool| {
            let mut app = App::new(crate::app::Repo::default());
            app.show_every_call();
            if diffs_open {
                app.open_diffs();
            }
            app.apply(&Event::ToolCallStart {
                id: "n1".into(),
                name: "Edit".to_owned(),
                input: String::new(),
                summary: Some(note.to_owned()),
                agent: None,
                touches: Vec::new(),
            });
            app.apply(&Event::ToolCallEnd {
                id: "n1".into(),
                name: "Edit".to_owned(),
                input: String::new(),
                output: String::new(),
                bytes: 64,
                outcome: ToolOutcome::Ok,
                summary: Some(note.to_owned()),
                exit_code: None,
                error: None,
                command: None,
                untrimmed: None,
                decided: None,
                images: Vec::new(),
            });
            app.apply(&Event::FileChange {
                path: note.to_owned(),
                added: Some(1),
                removed: Some(0),
                hunks: Vec::new(),
                scope: ChangeScope::AgentMemory,
            });
            app
        };
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30))
            .expect("a test terminal");
        let mut frame_of = |app: &mut App| -> String {
            terminal
                .draw(|frame| draw(frame, app))
                .expect("drawing never fails on a test backend");
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .map(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        for from_open in [false, true] {
            let mut app = session(from_open);
            let before = frame_of(&mut app);
            app.open_diffs();
            let switched = frame_of(&mut app);
            let fresh = frame_of(&mut session(!from_open));
            assert_ne!(before, fresh, "the switch changes how the note reads");
            assert_eq!(
                switched, fresh,
                "Ctrl+T from diffs open = {from_open} left the note as it was"
            );
        }
    }

    /// A metered session that spent `cost` over one turn of `seconds`.
    fn metered_for(seconds: u64, cost: f64) -> App {
        use niobe_core::event::Event;
        let at = |seconds| {
            crate::clock::Stamp::new(
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds),
                None,
            )
        };
        let mut app = App::new(crate::app::Repo::default());
        app.apply_at(
            &Event::Billing {
                billing: Billing::Metered,
            },
            at(0),
        );
        app.apply_at(
            &Event::UserMessage {
                text: "go".to_owned(),
            },
            at(0),
        );
        app.apply_at(&priced(Some(cost)), at(0));
        app.apply_at(&Event::TurnEnded, at(seconds));
        app
    }

    /// A metered session whose message records were folded with `then`
    /// after them: a turn's cost that does or does not say what it settles.
    fn floored_by(settles: Option<bool>) -> Vec<String> {
        use niobe_core::event::Event;
        let mut app = App::new(crate::app::Repo::default());
        app.apply(&Event::Billing {
            billing: Billing::Metered,
        });
        app.apply(&priced(None));
        let mut turn = priced(Some(0.5));
        if let Event::Usage(usage) = &mut turn {
            usage.settles_model = settles;
        }
        app.apply(&turn);
        money_lines(&app, 40, &crate::theme::classic())
            .iter()
            .map(line_text)
            .collect()
    }

    #[test]
    fn a_floor_left_by_a_recording_older_than_settlement_says_so() {
        let said = floored_by(None);
        assert!(said[0].starts_with("session ≥$0.50"), "{said:?}");
        assert!(said[0].contains(OLDER_RECORDING), "{said:?}");
    }

    #[test]
    fn a_floor_the_backend_left_carries_no_mark_of_age() {
        let said = floored_by(Some(false));
        assert!(said[0].starts_with("session ≥$0.50"), "{said:?}");
        assert!(!said[0].contains(OLDER_RECORDING), "{said:?}");
    }

    #[test]
    fn a_session_billed_both_ways_draws_only_what_it_spent_by_use() {
        use niobe_core::event::Event;
        let mut app = metered_for(1_800, 0.5);
        for billing in [Billing::Plan, Billing::Metered] {
            app.apply(&Event::Billing { billing });
        }

        let said: Vec<String> = money_lines(&app, 40, &crate::theme::classic())
            .iter()
            .map(line_text)
            .collect();
        assert_eq!(said[0], "metered part $0.50");
    }

    /// The rows of the Usage pane, 38 columns wide, that draw a dollar sign.
    fn dollar_rows(app: &App) -> Vec<String> {
        pane_of(app, 38)
            .into_iter()
            .filter(|row| row.contains('$'))
            .collect()
    }

    #[test]
    fn every_dollar_figure_of_a_session_billed_both_ways_is_its_metered_part() {
        use niobe_core::event::Event;
        for ([first, then], spent) in [
            ([Billing::Plan, Billing::Metered], "$2.00"),
            ([Billing::Metered, Billing::Plan], "$1.00"),
        ] {
            let mut app = App::new(crate::app::Repo::default()).with_budget(5.0);
            app.apply(&Event::Billing { billing: first });
            app.apply(&priced(Some(1.0)));
            app.apply(&Event::Billing { billing: then });
            app.apply(&priced(Some(2.0)));

            assert_eq!(
                dollar_rows(&app),
                [
                    format!("metered part {spent}"),
                    format!("metered part budget {spent}/$5.00")
                ],
                "{first:?} then {then:?}"
            );
        }
    }

    #[test]
    fn a_plan_session_draws_no_dollar_figure_anywhere_in_the_pane() {
        use niobe_core::event::Event;
        let mut app = App::new(crate::app::Repo::default()).with_budget(5.0);
        app.apply(&Event::Billing {
            billing: Billing::Plan,
        });
        app.apply(&Event::UsageWindows(UsageWindows {
            five_hour: Some(UsageWindow {
                utilization: 0.4,
                resets_at: None,
            }),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        }));
        app.apply(&priced(Some(1.25)));

        let pane = pane_of(&app, 38);
        assert_eq!(dollar_rows(&app), Vec::<String>::new(), "{pane:?}");
        assert!(!pane.iter().any(|row| row.contains("API")), "{pane:?}");
        assert_eq!(
            pane.last().map(String::as_str),
            Some("budget —"),
            "{pane:?}"
        );
    }

    #[test]
    fn a_session_nothing_said_the_billing_of_draws_no_dollar_spend_against_its_budget() {
        let mut app = App::new(crate::app::Repo::default()).with_budget(5.0);
        app.apply(&priced(Some(1.25)));

        assert_eq!(dollar_rows(&app), ["budget —/$5.00"]);
    }

    #[test]
    fn a_pane_too_narrow_for_the_rate_keeps_the_cost_and_drops_the_rate() {
        let app = metered_for(1_800, 0.5);
        let wide: Vec<String> = money_lines(&app, 40, &crate::theme::classic())
            .iter()
            .map(line_text)
            .collect();
        assert_eq!(wide[0], "session $0.50 · $1.00/h worked");

        let narrow: Vec<String> = money_lines(&app, 29, &crate::theme::classic())
            .iter()
            .map(line_text)
            .collect();
        assert_eq!(narrow[0], "session $0.50");
    }

    #[test]
    fn a_spend_under_a_cent_reads_as_under_a_cent_not_as_nothing() {
        assert_eq!(
            session_cost(&SessionState::replay(&[priced(Some(0.004))]), None),
            "<$0.01"
        );
        assert_eq!(
            session_cost(&SessionState::replay(&[priced(Some(0.0))]), None),
            "$0.00"
        );
        // 1,100 tokens at a tenth of a cent per thousand is $0.0011.
        let owed = SessionState::replay(&[priced(None)]);
        assert_eq!(
            session_cost(&owed, Some(&ATenthOfACentPerThousand)),
            "<~$0.01"
        );
        let floor = SessionState::replay(&[priced(Some(0.004)), priced(None)]);
        assert_eq!(session_cost(&floor, Some(&NothingIsPriced)), ">$0.00");
        assert_eq!(model_cost(floor.totals(), "opus-5", None), ">$0.00");

        // $0.002 over half an hour is $0.004 an hour: both under a cent.
        let app = metered_for(1_800, 0.002);
        let said: Vec<String> = money_lines(&app, 40, &crate::theme::classic())
            .iter()
            .map(line_text)
            .collect();
        assert_eq!(said[0], "session <$0.01 · <$0.01/h worked");
    }

    #[test]
    fn a_models_cost_is_set_off_from_its_count_however_wide_it_is() {
        for cost in [150.0, 1_000.0, 1e12] {
            let mut app = spending(&[]);
            app.apply(&niobe_core::event::Event::Billing {
                billing: Billing::Metered,
            });
            app.apply(&niobe_core::event::Event::Usage(Usage {
                input: 1_000_000,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: Some(0),
                reasoning: 0,
                model: "opus-5".to_owned(),
                cost_usd: Some(cost),
                settles_model: Some(false),
                fast: false,
            }));
            let rows = spend_of(&app, 66);
            let (count, cost_drawn) = rows[0]
                .split_once('$')
                .expect("a metered model's row carries its cost");
            assert!(
                count.ends_with(' ') && count.trim_end().ends_with("1.0M"),
                "{cost}: {rows:?}"
            );
            assert_eq!(cost_drawn, format!("{cost:.2}"), "{cost}: {rows:?}");
        }
    }

    /// A metered session on `records` of a model, the input it sent and the
    /// cost reported for it, whose last request sent 12,000 tokens into a
    /// window of 200,000.
    fn metered_on(records: &[(&str, u64, Option<f64>)]) -> App {
        use niobe_core::event::Event;
        let mut app = bare();
        app.apply(&Event::Billing {
            billing: Billing::Metered,
        });
        for (model, input, cost) in records {
            app.apply(&Event::Usage(Usage {
                input: *input,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: Some(0),
                reasoning: 0,
                model: (*model).to_owned(),
                cost_usd: *cost,
                settles_model: Some(false),
                fast: false,
            }));
        }
        sent(&mut app, 12_000, "opus-5", Some(200_000));
        app
    }

    fn pane_of(app: &App, width: usize) -> Vec<String> {
        usage_lines(app, width, &Theme::default())
            .iter()
            .map(Line::to_string)
            .collect()
    }

    /// Thirty-eight columns is the pane inside its border at 120. The two ids
    /// differ only in their date, so their labels are cut at the front; the
    /// meters go before any figure does.
    #[test]
    fn two_long_ids_that_collide_give_way_to_every_figure_beside_them() {
        let app = metered_on(&[
            ("claude-opus-5-20251001", 10_000, Some(12.34)),
            ("claude-opus-5-20260101", 5_100, Some(3.21)),
        ]);
        assert_eq!(
            pane_of(&app, 38),
            [
                "session $15.55",
                "──────────────────────────────────────",
                "…-opus-5-20251001  66%    10k   $12.34",
                "…-opus-5-20260101  34%   5100    $3.21",
                "cache hit           0%       ",
                "──────────────────────────────────────",
                "context             6% ▓░░░ 12k / 200k",
            ]
        );
    }

    /// A Bedrock inference profile's id is longer than the pane is wide; the
    /// cache keeps its share and the context its share and its figures at 120
    /// columns and at 160.
    #[test]
    fn an_inference_profile_id_leaves_the_cache_and_the_context_their_figures() {
        let profile =
            "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/a1b2c3d4e5f6";
        let app = metered_on(&[
            (
                "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
                9_000,
                Some(2.5),
            ),
            (profile, 1_000, Some(0.25)),
        ]);
        for width in [38, 52] {
            let rows = pane_of(&app, width);
            for row in &rows {
                assert!(text::width(row) <= width, "{row:?} overflows {width}");
            }
            let cache = rows
                .iter()
                .find(|row| row.starts_with("cache hit"))
                .unwrap_or_else(|| panic!("no cache row at {width}: {rows:?}"));
            assert!(cache.contains("  0%"), "{rows:?}");
            assert!(
                cache.trim_end().ends_with('%'),
                "the cache is its share alone, no count of tokens beside it: {rows:?}"
            );
            let context = rows.last().expect("the context row is the last");
            assert!(context.starts_with("context"), "{rows:?}");
            assert!(context.contains("  6%"), "{rows:?}");
            assert!(context.ends_with(" 12k / 200k"), "{rows:?}");
            assert!(rows[2].ends_with(" $2.50"), "{rows:?}");
            assert!(rows[3].ends_with(" $0.25"), "{rows:?}");
        }
    }

    /// `≥$1234.56` is a column wider than `≥~$12.34`, the widest the pane
    /// sets aside by default; the cost column grows to it rather than cut it.
    #[test]
    fn a_cost_wider_than_its_column_is_drawn_whole() {
        let app = metered_on(&[("opus-5", 2_000, Some(1_234.56)), ("opus-5", 200, None)]);
        let rows = pane_of(&app, 38);
        assert_eq!(rows[2], "opus-5    100% ▓▓▓▓▓▓▓  2200 ≥$1234.56");
    }

    /// A hundred million tokens is `100.0M`, a column wider than `12.3M`; a
    /// long session's cache reads pass it. The count's column grows to it
    /// rather than push the cost past the pane's edge, where `$12.34` cut by
    /// a column reads `$12.3`.
    #[test]
    fn a_count_of_a_hundred_million_tokens_is_drawn_whole_and_so_is_the_cost_after_it() {
        let app = metered_on(&[
            ("opus-5", 150_000_000, Some(12.34)),
            ("sonnet-5", 20_000_000, Some(3.21)),
        ]);
        let rows = pane_of(&app, 38);
        for row in &rows {
            assert!(text::width(row) <= 38, "{row:?} overflows 38: {rows:?}");
        }
        assert!(rows[2].ends_with(" 150.0M   $12.34"), "{rows:?}");
        assert!(rows[3].ends_with("  20.0M    $3.21"), "{rows:?}");
    }

    /// Too narrow for the window's size beside the share, the row gives up
    /// the bar and then the size whole, never a digit of it.
    #[test]
    fn a_context_row_too_narrow_for_its_window_drops_the_window_whole() {
        let mut app = bare();
        sent(&mut app, 76_000, "opus-5", Some(200_000));
        assert_eq!(context_of(&app, 15), ["  38%  76k"]);
    }

    #[test]
    fn a_plan_is_approved_or_planned_further_in_those_words() {
        let ask = Ask {
            id: "t1".into(),
            serial: 1,
            tool: "ExitPlanMode".to_owned(),
            input: r#"{"plan":"1. Guard it."}"#.to_owned(),
            target: None,
            proposed: Some(crate::proposed::Proposed::new(niobe_core::Proposal::new(
                niobe_core::Action::Plan {
                    plan: "1. Guard it.".to_owned(),
                },
                ["plan"],
            ))),
            reason: None,
            turn: 1,
            agent: None,
            no_standing_answer: false,
        };

        assert_eq!(
            option_words(Answer::Once, &ask, false).0,
            "Go ahead with the plan"
        );
        assert_eq!(option_words(Answer::No, &ask, false).0, "Keep planning");
    }

    fn live_of(head: &str, items: &[&str]) -> Live {
        Live {
            head: Line::from(head.to_owned()),
            items: items
                .iter()
                .map(|row| Item::from(Line::from((*row).to_owned())))
                .collect(),
        }
    }

    /// What a command the operator runs has printed hangs under its row,
    /// carried on the branch where another thing at work follows it; short
    /// of rows, it gives way before any thing at work does.
    #[test]
    fn what_a_running_command_printed_hangs_under_its_row_where_there_is_room() {
        let theme = crate::theme::stellar();
        let live = || {
            let mut live = live_of("head", &["$ claude auth login", "& dev"]);
            if let Some(first) = live.items.first_mut() {
                first.under = printed_under(
                    &[
                        "Open this address:".to_owned(),
                        "https://x.test/a".to_owned(),
                    ],
                    40,
                    &theme,
                );
            }
            live
        };
        assert_eq!(live().rows(), 5);
        let rows: Vec<String> = fit_live(live(), 10, &theme).iter().map(line_text).collect();
        assert_eq!(
            rows,
            [
                "head",
                "  ├ $ claude auth login",
                "  │   Open this address:",
                "  │   https://x.test/a",
                "  └ & dev"
            ]
        );
        let rows: Vec<String> = fit_live(live(), 4, &theme).iter().map(line_text).collect();
        assert_eq!(rows, ["head", "  ├ $ claude auth login", "  └ & dev"]);
    }

    /// Every thing at work hangs from a branch under the head, the last from
    /// the last branch.
    #[test]
    fn what_is_at_work_hangs_from_branches_under_its_head() {
        let theme = crate::theme::stellar();
        let live = live_of("head", &["$ make", "[•_•] test", "& dev"]);
        let rows: Vec<String> = fit_live(live, 10, &theme).iter().map(line_text).collect();
        assert_eq!(rows, ["head", "  ├ $ make", "  ├ [•_•] test", "  └ & dev"]);
    }

    /// Short of rows, the last row counts what was left out; one row is the
    /// head.
    #[test]
    fn what_is_at_work_is_cut_between_things_and_counts_the_rest() {
        let theme = crate::theme::stellar();
        let live = || live_of("head", &["$ make", "[•_•] test", "& dev"]);
        let rows: Vec<String> = fit_live(live(), 3, &theme).iter().map(line_text).collect();
        assert_eq!(rows, ["head", "  ├ $ make", "  └ +2 more at work"]);
        let rows: Vec<String> = fit_live(live(), 4, &theme).iter().map(line_text).collect();
        assert_eq!(rows, ["head", "  ├ $ make", "  ├ [•_•] test", "  └ & dev"]);
        let rows: Vec<String> = fit_live(live(), 1, &theme).iter().map(line_text).collect();
        assert_eq!(rows, ["head"]);
        assert_eq!(live_height(5, 30), 5);
        assert_eq!(live_height(50, 30), 10, "a third of the transcript at most");
        assert_eq!(live_height(5, 2), 1);
    }

    fn shell(command: &str, last_run: Option<u64>) -> crate::app::RunningShell {
        crate::app::RunningShell {
            command: command.to_owned(),
            since: None,
            last_run: last_run.map(std::time::Duration::from_secs),
            background: false,
            agent: None,
            tally: None,
            printed: Vec::new(),
        }
    }

    /// A build or test run the binary follows says what its output has
    /// printed as done in place of the word that it is testing — counted,
    /// so not marked as an estimate as the bar beside it is — a failure in
    /// the removed colour, and gives the counts up before the bar.
    #[test]
    fn a_followed_runs_row_says_what_it_has_printed_as_done() {
        use niobe_core::progress::Tally;
        let theme = crate::theme::stellar();
        let ran = Some(std::time::Duration::from_secs(60));
        let counted = |tally: Tally| crate::app::RunningShell {
            tally: Some(tally),
            ..shell("cargo test --workspace", Some(150))
        };
        let tests = counted(Tally {
            passed: 312,
            failed: 2,
            suites: 4,
            ..Tally::default()
        });
        let line = live_shell_row(&tests, ran, 100, &theme);
        let wide = line_text(&line);
        assert!(
            wide.contains(" 312 passed, 2 failed · 4 suites · ▓"),
            "{wide:?}"
        );
        assert!(!wide.contains("testing"), "{wide:?}");
        assert!(wide.ends_with("~40% of last 2m 30s · 1m 00s"), "{wide:?}");
        assert_eq!(text::width(&wide), 100);
        let failed = line
            .spans
            .iter()
            .find(|span| span.content.contains("2 failed"));
        assert_eq!(failed.and_then(|span| span.style.fg), Some(theme.del));
        let narrow = line_text(&live_shell_row(&tests, ran, 40, &theme));
        assert!(
            !narrow.contains("passed") && narrow.contains('▓'),
            "{narrow:?}"
        );

        let pytest = counted(Tally {
            passed: 55,
            skipped: 1,
            total: Some(120),
            ..Tally::default()
        });
        let row = line_text(&live_shell_row(&pytest, None, 80, &theme));
        assert!(
            row.contains(" 56 of 120 · 55 passed, 1 skipped · running"),
            "{row:?}"
        );
        let building = counted(Tally {
            compiled: 1,
            ..Tally::default()
        });
        let row = line_text(&live_shell_row(&building, None, 80, &theme));
        assert!(row.contains(" compiled 1 crate · running"), "{row:?}");
    }

    /// A shell row's mark and clock are drawn in the command colour and an
    /// agent's face in the agent's, so the two read apart in every theme
    /// that gives them different colours.
    #[test]
    fn a_shell_and_a_sub_agent_are_drawn_in_their_own_colours() {
        let theme = crate::theme::neo();
        let ran = Some(std::time::Duration::from_secs(5));
        let shell_row = live_shell_row(&shell("make", None), ran, 60, &theme);
        let colour = |line: &Line<'_>, text: &str| {
            line.spans
                .iter()
                .find(|span| span.content.contains(text))
                .and_then(|span| span.style.fg)
        };
        assert_eq!(colour(&shell_row, "$"), Some(theme.command));
        assert_eq!(colour(&shell_row, "5s"), Some(theme.command));

        let line = agent_line("test", "Cover the cache", Some("reading cache.rs"));
        let columns = AgentColumns::of(std::slice::from_ref(&line));
        let agent = agent_row(&line, columns.fitted(80), &theme);
        assert_eq!(colour(&agent, AGENT_FACE), Some(theme.agent));
        assert_ne!(theme.command, theme.agent);
    }

    /// The face blinks by the clock, each agent at its own moment, and stays
    /// open without one: a blink is as wide as the open face.
    #[test]
    fn an_agents_face_blinks_by_the_clock_and_never_in_step_with_the_next() {
        let at = |millis: u64| {
            Some(crate::clock::Stamp::new(
                std::time::UNIX_EPOCH + std::time::Duration::from_millis(millis),
                None,
            ))
        };
        assert_eq!(agent_face(None, 0), AGENT_FACE);
        assert_eq!(
            agent_face(at(8_000), 0),
            AGENT_FACE,
            "open at a round moment"
        );
        assert_eq!(agent_face(at(9_700), 0), AGENT_BLINK);
        assert_eq!(agent_face(at(9_850), 0), AGENT_BLINK);
        assert_eq!(agent_face(at(9_950), 0), AGENT_FACE);
        assert_eq!(
            agent_face(at(9_700), 1),
            AGENT_FACE,
            "the next is staggered"
        );
        assert_eq!(agent_face(at(8_400), 1), AGENT_BLINK);
        assert_eq!(text::width(AGENT_FACE), text::width(AGENT_BLINK));
        assert_eq!(text::width(AGENT_FACE) + 1, AGENT_GLYPH);
    }

    fn agent_line<'a>(tag: &'a str, task: &'a str, doing: Option<&str>) -> AgentLine<'a> {
        AgentLine {
            face: AGENT_FACE,
            tag,
            task,
            doing: doing.map(str::to_owned),
            model: Some("haiku".to_owned()),
            ran: "5m 38s".to_owned(),
        }
    }

    /// `lines` drawn as one list in a pane `width` cells wide.
    fn agent_list(lines: &[AgentLine<'_>], width: usize) -> Vec<String> {
        let theme = crate::theme::stellar();
        let columns = AgentColumns::of(lines).fitted(width);
        lines
            .iter()
            .map(|line| line_text(&agent_row(line, columns, &theme)))
            .collect()
    }

    /// Where `cell` starts in `row`, in cells.
    fn starts_at(row: &str, cell: &str) -> usize {
        let at = row.find(cell).expect("the row holds the cell");
        text::width(&row[..at])
    }

    /// An agent is one row: its face, tag and task, then what it is doing,
    /// the model and its clock, filling the row exactly.
    #[test]
    fn an_agents_row_says_what_it_is_doing_beside_its_task() {
        let line = agent_line("test", "Cover the cache", Some("echo · grep"));
        let row = agent_list(&[line], 100).remove(0);
        assert!(
            row.starts_with("[•_•] test Cover the cache ▸ echo · grep  "),
            "{row:?}"
        );
        assert!(row.ends_with(" haiku  5m 38s"), "{row:?}");
        assert_eq!(text::width(&row), 100, "{row:?}");
    }

    /// Four agents whose every cell is of another width, one with no model
    /// and one that said nothing of what it is doing: each column starts, or
    /// for the clock ends, in one place on every row, in a pane of any width
    /// that draws it.
    #[test]
    fn every_column_of_the_agents_list_is_in_line_on_every_row() {
        let lines: Vec<AgentLine<'_>> = [
            ("gener1", "Vera", Some("reading ui.rs"), Some("opus"), "9s"),
            (
                "test",
                "Review the fetcher",
                Some("cargo test · tail"),
                Some("sonnet"),
                "12m 40s",
            ),
            ("gener2", "漢字", None, None, "1h 31m"),
            (
                "plan",
                "Plan",
                Some("searching fn main in crates and tests"),
                Some("fable"),
                "—",
            ),
        ]
        .into_iter()
        .map(|(tag, task, doing, model, ran)| AgentLine {
            model: model.map(str::to_owned),
            ran: ran.to_owned(),
            ..agent_line(tag, task, doing)
        })
        .collect();

        for width in [80, 100, 160] {
            let rows = agent_list(&lines, width);
            for row in &rows {
                assert_eq!(text::width(row), width, "{row:?}");
            }
            for at in [1, 3] {
                assert_eq!(
                    starts_at(&rows[at], "▸"),
                    starts_at(&rows[0], "▸"),
                    "{rows:#?}"
                );
            }
            assert_eq!(starts_at(&rows[1], "sonnet"), starts_at(&rows[0], "opus"));
            assert_eq!(starts_at(&rows[3], "fable"), starts_at(&rows[0], "opus"));
            assert!(!rows[2].contains('▸'), "{rows:#?}");
        }
    }

    /// What an agent is doing changes several times a second, and no other
    /// column moves with it.
    #[test]
    fn what_an_agent_is_doing_moves_no_other_column() {
        for width in [60, 80, 120] {
            let row = |doing| {
                let line = agent_line("test", "Cover the cache", Some(doing));
                let row = agent_list(&[line], width).remove(0);
                (starts_at(&row, "▸"), starts_at(&row, "5m 38s"))
            };
            assert_eq!(row("ls"), row("searching fn main in crates and tests"));
        }
    }

    /// Narrowed, a long task gives way to twelve cells, then the model goes,
    /// then what the agent is doing, and the task is kept: it is what tells
    /// one agent from another.
    #[test]
    fn a_narrow_agents_row_gives_up_its_model_then_what_it_is_doing() {
        let row = |width| {
            let line = agent_line("test", "Cover the cache", Some("searching fn main in"));
            let row = agent_list(&[line], width).remove(0);
            assert_eq!(text::width(&row), width, "{row:?}");
            row
        };
        // Face, tag, mark and clock take 22 cells, the model 6 more;
        // the task keeps twelve, and what it is doing 20 beside a model.
        let whole = row(60);
        assert!(
            whole.contains("Cover the c… ▸ searching fn main in haiku"),
            "{whole:?}"
        );
        let no_model = row(59);
        assert!(
            no_model.contains("▸ searching") && !no_model.contains("haiku"),
            "{no_model:?}"
        );
        // Then what it is doing narrows, to ten cells, before it goes.
        let narrowest = row(44);
        assert!(
            narrowest.contains("Cover the c… ▸ searching…  5m"),
            "{narrowest:?}"
        );
        // Past that it gives way, and the model is drawn again where it fits.
        let modelled = row(43);
        assert!(
            !modelled.contains('▸') && modelled.contains("haiku"),
            "{modelled:?}"
        );
        assert!(modelled.contains("Cover the cache"), "{modelled:?}");
        let bare = row(36);
        assert!(!bare.contains('▸') && !bare.contains("haiku"), "{bare:?}");
    }

    /// A running command's row says how long it has run at its right edge,
    /// and against the last whole run of it, a bar and the share said as an
    /// estimate; a test run says it is testing. Narrowed, the words give way
    /// first, then the bar, and the clock never.
    #[test]
    fn a_running_commands_row_gives_up_its_bar_before_its_clock() {
        let theme = crate::theme::stellar();
        let ran = Some(std::time::Duration::from_secs(60));
        let tests = shell("cargo test --workspace", Some(150));
        let row = |width| line_text(&live_shell_row(&tests, ran, width, &theme));

        let wide = row(90);
        assert!(wide.starts_with("$ cargo test --workspace"), "{wide:?}");
        assert!(wide.contains("testing ▓▓▓▓"), "{wide:?}");
        assert!(wide.ends_with("~40% of last 2m 30s · 1m 00s"), "{wide:?}");
        assert_eq!(text::width(&wide), 90);

        let barred = row(40);
        assert!(!barred.contains('%') && barred.contains('▓'), "{barred:?}");
        assert!(barred.ends_with("1m 00s"), "{barred:?}");
        assert_eq!(text::width(&barred), 40);

        let bare = row(26);
        assert!(!bare.contains('▓'), "{bare:?}");
        assert!(bare.ends_with("1m 00s"), "{bare:?}");

        let build = line_text(&live_shell_row(
            &shell("cargo build", None),
            ran,
            90,
            &theme,
        ));
        assert!(
            !build.contains("testing") && !build.contains('▓'),
            "{build:?}"
        );
        assert!(build.ends_with(" 1m 00s"), "{build:?}");
        let unclocked = line_text(&live_shell_row(&shell("make", None), None, 30, &theme));
        assert!(unclocked.ends_with(" running"), "{unclocked:?}");
    }

    /// A commit's subject is drawn without its conventional prefix, and
    /// whole where what opens it is not one.
    #[test]
    fn a_commits_conventional_prefix_is_left_off_its_subject() {
        for (subject, drawn) in [
            (
                "feat(tui): draw the cyborg in pixels",
                "draw the cyborg in pixels",
            ),
            ("fix: open on a tower", "open on a tower"),
            ("refactor(core)!: rename the fold", "rename the fold"),
            ("chore!: drop the old flag", "drop the old flag"),
            (
                "skyline starts on a building",
                "skyline starts on a building",
            ),
            ("Merge branch 'x': y", "Merge branch 'x': y"),
            ("feat(a(b)): nested", "feat(a(b)): nested"),
            ("feat(tui): ", "feat(tui): "),
            ("Fix: capitalised", "Fix: capitalised"),
            ("v2: the ratio", "v2: the ratio"),
            (": nothing before", ": nothing before"),
        ] {
            assert_eq!(unprefixed(subject), drawn, "{subject:?}");
        }
    }
}
