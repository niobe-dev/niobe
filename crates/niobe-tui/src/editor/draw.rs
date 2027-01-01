// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The Editor drawn: the tree of files on the left, as wide as the Session
//! view's stack of panes, with the agents at work under it, and the file
//! open on the right, the files open named along its top edge and a row
//! under it saying what the one shown is.
//!
//! Each row of the tree says, at its right, who is at work on it and what
//! the session changed in it, from the fold's marks ([`super::marks`]); each
//! line of the file says in its first cell whether the session added it or
//! removed lines beside it, and the lines a reading again changed are
//! flashed there and in their numbers for [`super::FLASH`].
//!
//! Only the rows on screen are laid out. A file's highlighting starts at the
//! checkpoint nearest above the first row on screen ([`crate::files`]), so a
//! frame of a file of any length reads at most a few hundred lines it does
//! not draw. A line is cut at the pane's edge rather than wrapped, as a code
//! editor shows it, and scrolls sideways with the cursor.
//!
//! An image has no lines, and is drawn as its picture with what it is under
//! it, by [`crate::picture`] as the transcript's are.

use std::ops::Range;
use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use niobe_core::diff::Mark;

use super::buffer::cursor_glyph_width;
use super::decided::LineMark;
use super::marks::{Activity, Doing, Located};
use super::{Buffer, Drawn, Editor, Find, Matcher, Shown, Side, Tab, TreeView, agents, quick};
use crate::clock::Stamp;
use crate::counts::count_in;
use crate::files::{Content, MOST_LINES, Pictured, SHOWN_LINE_BYTES, shown};
use crate::picture::{self, Drawing};
use crate::syntax::{Highlighter, paint};
use crate::text;
use crate::theme::Theme;
use crate::tree::{Dir, Node};
use crate::ui::{
    Border, DESKTOP_MARGIN, DIALOG_INSET, WIDE_COLUMNS, dialog, draw_scrollbar, frame_of, pane,
};

/// Rows of the file pane above the text: what the file shown is.
const HEAD_ROWS: u16 = 1;

/// The fewest rows the left column has where the Agents pane is drawn under
/// the tree: below it the tree keeps them all.
const AGENTS_FROM_ROWS: u16 = 12;

/// The moment a frame is drawn at, as the shell's loop last read it.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Moment {
    /// The tick, which a flash is timed against; `None` draws no flash.
    pub(crate) now: Option<Instant>,
    /// The wall clock, which how long an agent has been at work is read
    /// against.
    pub(crate) at: Option<Stamp>,
}

/// What the shell says around the Editor that is not the Editor's: where a
/// question waiting in the Session view is, since the question itself is not
/// on screen here, the hint the last key left, and how its terminal draws.
#[derive(Debug, Clone, Default)]
pub(crate) struct Around {
    /// Where the question waiting is, and the keys that reach it.
    pub(crate) waiting: Option<String>,
    /// The hint on the bar, which the Session view draws above its
    /// composer.
    pub(crate) hint: Option<String>,
    /// How the terminal draws a picture, which an image open is one of.
    pub(crate) pictures: Drawing,
}

/// Draws the Editor into `area`, the body between the menu row and the
/// F-key bar, with what is `around` it said on the foot of the pane that has
/// the keyboard — both panes' where both are drawn but the file's.
/// How wide the tree's column is on a body `width` columns wide: a quarter
/// of it, but never narrower than [`TREE_LEAST`] nor wider than
/// [`TREE_MOST`]. The Editor is where files are read, and every column the
/// tree does not need is a column of the file.
pub(crate) fn tree_columns(width: u16) -> u16 {
    (width / 4).clamp(TREE_LEAST, TREE_MOST)
}

/// The narrowest the tree's column is drawn: a file's name nested a few
/// directories deep, with the counts and marks at its right.
const TREE_LEAST: u16 = 28;

/// The widest the tree's column is drawn, past which its rows only grow
/// longer gaps between a name and its marks.
const TREE_MOST: u16 = 40;

pub(crate) fn draw(
    frame: &mut Frame,
    area: Rect,
    editor: &mut Editor,
    around: &Around,
    moment: Moment,
    theme: &Theme,
) {
    let panes = area.inner(Margin::new(DESKTOP_MARGIN, 0));
    let mut drawn = Drawn::default();
    if area.width >= WIDE_COLUMNS {
        let [left, right] = Layout::horizontal([
            Constraint::Length(tree_columns(area.width)),
            Constraint::Fill(1),
        ])
        .spacing(DESKTOP_MARGIN)
        .areas(panes);
        drawn.tree = draw_left(frame, left, editor, None, moment, theme);
        (drawn.tabs, drawn.text) = draw_file(frame, right, editor, around, moment, theme);
    } else {
        match editor.side() {
            Side::Tree => {
                drawn.tree = draw_left(frame, panes, editor, Some(around), moment, theme);
            }
            Side::Buffer | Side::Editing => {
                (drawn.tabs, drawn.text) = draw_file(frame, panes, editor, around, moment, theme);
            }
        }
    }
    drawn.quick =
        draw_quick(frame, panes, editor, theme).or_else(|| draw_grep(frame, panes, editor, theme));
    editor.drew(drawn);
}

/// The left column: the tree, and under it the agents at work where any is
/// and the column has the rows. Returns where the tree's rows were drawn.
///
/// `around` is what the shell says around the Editor where the tree is the
/// only pane drawn, on the foot of the column's last pane.
fn draw_left(
    frame: &mut Frame,
    area: Rect,
    editor: &mut Editor,
    around: Option<&Around>,
    moment: Moment,
    theme: &Theme,
) -> Option<Rect> {
    let agents = editor.agents().len();
    if agents == 0 || area.height < AGENTS_FROM_ROWS {
        return draw_tree(frame, area, editor, around, theme);
    }
    let rows = u16::try_from(agents.min(agents::MOST_ROWS)).unwrap_or(u16::MAX);
    let [tree, below] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(rows.saturating_add(2)),
    ])
    .areas(area);
    let drawn = draw_tree(frame, tree, editor, None, theme);
    let mut block = pane("Agents", Border::of(false, theme), theme);
    if let Some(around) = around {
        let room = usize::from(below.width.saturating_sub(2));
        block = block.title_bottom(around_line(around, room, theme));
    }
    let inner = block.inner(below);
    frame.render_widget(block, below);
    let lines = agents::rows(editor.agents(), usize::from(inner.width), moment.at, theme);
    frame.render_widget(Paragraph::new(lines), inner);
    drawn
}

/// The tree of files, and where its rows were drawn.
fn draw_tree(
    frame: &mut Frame,
    area: Rect,
    editor: &mut Editor,
    around: Option<&Around>,
    theme: &Theme,
) -> Option<Rect> {
    let border = Border::of(editor.side() == Side::Tree, theme);
    let title = match editor.view() {
        TreeView::All => "Files · c changes",
        TreeView::Changes => "Changes · c all files",
    };
    let mut block = pane(title, border, theme);
    if let Some(around) = around {
        let room = usize::from(area.width.saturating_sub(2));
        block = block.title_bottom(around_line(around, room, theme));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return None;
    }
    let height = usize::from(inner.height);
    editor.fit_tree(height);
    let (cursor, top) = editor.tree_view();
    let rows = editor.rows();
    let count = rows.len();
    if count == 0 {
        let note = match editor.view() {
            TreeView::All => "No files are listed here",
            TreeView::Changes => "Nothing changed yet",
        };
        let note = Line::styled(note, Style::new().fg(theme.dim));
        frame.render_widget(Paragraph::new(note), inner);
        return Some(inner);
    }
    let width = usize::from(inner.width);
    let focused = editor.side() == Side::Tree;
    let lines: Vec<Line<'static>> = rows
        .iter()
        .enumerate()
        .skip(top)
        .take(height)
        .map(|(at, node)| tree_row(editor, node, width, at == cursor, focused, theme))
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
    draw_scrollbar(
        frame,
        inner,
        (area.right().saturating_sub(1), border),
        (top, count, height),
        theme,
    );
    Some(inner)
}

/// One row of the tree: a directory with whether it is open, or a file, each
/// indented by how deep it hangs, and at its right who is at work on it now
/// and the lines the working tree changed in it — for a folded directory,
/// what the agents under it are doing and what changed under it.
fn tree_row(
    editor: &Editor,
    node: &Node,
    width: usize,
    cursor: bool,
    focused: bool,
    theme: &Theme,
) -> Line<'static> {
    let marks = editor.marks();
    let (indent, glyph, name, counts, activity, under) = match node {
        Node::Dir(dir) => {
            let open = editor.is_unfolded(&dir.path);
            let glyph = if open { "▾ " } else { "▸ " };
            let counts = editor
                .changes_under(&dir.path)
                .filter(|_| !open)
                .map(|(added, removed)| Counts::of(added, removed));
            let under = marks.doing_under(&dir.path).filter(|_| !open);
            let activity = dir_activity(editor, dir);
            let name = std::borrow::Cow::Borrowed(dir.name.as_str());
            (dir.depth, glyph, name, counts, activity, under)
        }
        Node::File { at, depth, under } => {
            let path = editor.file_at(*at).unwrap_or_default();
            let name = editor.named_at(*at, *under);
            let counts = editor.working_file(path).map(|file| {
                Counts::of(
                    (file.added.unwrap_or(0), file.added.is_some()),
                    (file.removed.unwrap_or(0), file.removed.is_some()),
                )
            });
            (*depth, "  ", name, counts, marks.activity(path), None)
        }
    };
    let tail = Tail {
        activity,
        under,
        counts: counts.as_ref(),
    };
    let lead = format!("{}{glyph}", "  ".repeat(indent));
    let style = name_style(matches!(node, Node::Dir(_)), activity, theme);
    let name_style = match (cursor, focused) {
        (true, true) => style.add_modifier(Modifier::REVERSED),
        (true, false) => style.add_modifier(Modifier::UNDERLINED),
        (false, _) => style,
    };
    laid_row(&lead, &name, &tail, width, name_style, theme)
}

/// What a row's name is drawn in: a directory in the theme's colour for
/// one, and a file an agent is at work on now in the colour of what it does
/// there, so the files being worked on stand out from the files that were
/// changed, which say so by their counts alone.
fn name_style(dir: bool, activity: Option<&Activity>, theme: &Theme) -> Style {
    match (dir, activity.map(|activity| activity.doing)) {
        (true, _) => Style::new().fg(theme.dir).bold(),
        (false, Some(Doing::Editing)) => Style::new().fg(theme.hot).bold(),
        (false, Some(Doing::Reading)) => Style::new().fg(theme.tool),
        (false, None) => Style::new().fg(theme.fg),
    }
}

/// The agents at work in directory `dir`, a row that may stand for several
/// joined into one: the deepest of them an agent is searching.
fn dir_activity<'a>(editor: &'a Editor, dir: &Dir) -> Option<&'a Activity> {
    let marks = editor.marks();
    let Some(parent) = dir.path.strip_suffix(dir.name.as_str()) else {
        return marks.activity(&dir.path);
    };
    dir.name.match_indices('/').rev().find_map(|(at, _)| {
        dir.path
            .get(..parent.len() + at + 1)
            .and_then(|path| marks.activity(path))
    })
}

/// What a row of the tree says at its right, after its name.
#[derive(Debug, Clone, Copy)]
struct Tail<'a> {
    /// The agents at work on it now.
    activity: Option<&'a Activity>,
    /// For a folded directory, the most the agents at work under it do,
    /// which its glyph alone says.
    under: Option<Doing>,
    /// What the working tree changed in it, or under a folded directory.
    counts: Option<&'a Counts>,
}

/// The lines the working tree changed in a file, or under a directory, as
/// its row says them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Counts {
    /// `+12`, `+≥12` where a file under it said none, `+1.2k`, or an em
    /// dash where no file said.
    added: String,
    /// The same for the lines removed, with `−`.
    removed: String,
}

impl Counts {
    /// The counts of the lines added and removed, each with whether every
    /// file they sum said.
    fn of((added, added_said): (u64, bool), (removed, removed_said): (u64, bool)) -> Self {
        Self {
            added: count_in('+', added, added_said, short),
            removed: count_in('−', removed, removed_said, short),
        }
    }
}

/// A count of lines in the few cells a row of the tree has for it: as it is
/// below a thousand, then in thousands and millions, a decimal place while
/// that is one digit, cut down and never rounded up.
fn short(lines: u64) -> String {
    const THOUSAND: u64 = 1_000;
    const MILLION: u64 = 1_000_000;
    match lines {
        0..THOUSAND => lines.to_string(),
        THOUSAND..10_000 => format!("{}.{}k", lines / THOUSAND, lines % THOUSAND / 100),
        10_000..MILLION => format!("{}k", lines / THOUSAND),
        MILLION..10_000_000 => format!("{}.{}M", lines / MILLION, lines % MILLION / 100_000),
        _ => format!("{}M", lines / MILLION),
    }
}

/// A row of the tree, `width` cells wide: `lead`, then `name` in
/// `name_style`, then what `tail` says, right-aligned.
fn laid_row(
    lead: &str,
    name: &str,
    tail: &Tail<'_>,
    width: usize,
    name_style: Style,
    theme: &Theme,
) -> Line<'static> {
    let lead_width = text::width(lead);
    let name = text::controls_shown(name);
    let named = text::width(&name);
    let fit = Fit::ALL
        .into_iter()
        .find(|fit| {
            let least = match fit.whole_name {
                true => named,
                false => named.min(LEAST_NAME),
            };
            lead_width + least + fit.width(tail) <= width
        })
        .unwrap_or(Fit::BARE);
    let room = width.saturating_sub(lead_width + fit.width(tail));
    let name = text::truncate(&name, room);
    let fill = room.saturating_sub(text::width(&name));
    let mut spans = vec![
        Span::styled(lead.to_owned(), Style::new().fg(theme.dim)),
        Span::styled(name, name_style),
        Span::raw(" ".repeat(fill)),
    ];
    spans.extend(fit.spans(tail, theme));
    Line::from(spans)
}

/// The fewest cells a row cuts a name to before it gives up its marks.
const LEAST_NAME: usize = 6;

/// How much of a row's [`Tail`] is drawn: as much as fits, each step down
/// giving up the next thing the operator needs least.
#[derive(Debug, Clone, Copy)]
struct Fit {
    /// The agent's tag beside its glyph.
    tag: bool,
    /// The name whole, rather than cut to no less than [`LEAST_NAME`].
    whole_name: bool,
    /// The working tree's counts.
    counts: bool,
    /// The agent's glyph, and how many agents.
    glyph: bool,
}

impl Fit {
    /// Each fit in the order a row tries them: the counts outlast the tag
    /// and the whole name, and the glyph, which says an agent is at work
    /// there now, outlasts the counts.
    const ALL: [Fit; 5] = [
        Self::drawing(true, true, true),
        Self::drawing(false, true, true),
        Self::drawing(false, false, true),
        Self::drawing(false, false, false),
        Self::BARE,
    ];

    /// The name alone.
    const BARE: Fit = Fit {
        tag: false,
        whole_name: false,
        counts: false,
        glyph: false,
    };

    /// A fit that draws the glyph, and the tag, the whole name and the
    /// counts as each says.
    const fn drawing(tag: bool, whole_name: bool, counts: bool) -> Fit {
        Fit {
            tag,
            whole_name,
            counts,
            glyph: true,
        }
    }

    /// What this fit draws of `tail`, each part with what it is, in order.
    fn parts(self, tail: &Tail<'_>) -> Vec<(String, Part)> {
        let mut parts = Vec::new();
        let glyph = |doing| match doing {
            Doing::Editing => "✎",
            Doing::Reading => "»",
        };
        if let Some(activity) = tail.activity.filter(|_| self.glyph) {
            let mut said = glyph(activity.doing).to_owned();
            if self.tag {
                said.push(' ');
                said.push_str(&text::controls_shown(&activity.tag));
            }
            if activity.agents > 1 {
                said.push_str(&format!(" ×{}", activity.agents));
            }
            parts.push((said, Part::AtWork(activity.doing)));
        } else if let Some(doing) = tail.under.filter(|_| self.glyph) {
            parts.push((glyph(doing).to_owned(), Part::AtWork(doing)));
        }
        if let Some(counts) = tail.counts.filter(|_| self.counts) {
            parts.push((counts.added.clone(), Part::Added));
            parts.push((counts.removed.clone(), Part::Removed));
        }
        parts
    }

    /// The cells this fit takes of a row after the name: a space before
    /// each of its parts.
    fn width(self, tail: &Tail<'_>) -> usize {
        self.parts(tail)
            .iter()
            .map(|(said, _)| 1 + text::width(said))
            .sum()
    }

    /// The spans this fit draws after the name and its fill.
    fn spans(self, tail: &Tail<'_>, theme: &Theme) -> Vec<Span<'static>> {
        let mut spans = Vec::new();
        for (said, part) in self.parts(tail) {
            spans.push(Span::raw(" "));
            spans.push(Span::styled(said, part.style(theme)));
        }
        spans
    }
}

/// What a part of a row's [`Tail`] is, which decides its colour.
#[derive(Debug, Clone, Copy)]
enum Part {
    /// The agents at work, and what the most of them does.
    AtWork(Doing),
    /// The lines added.
    Added,
    /// The lines removed.
    Removed,
}

impl Part {
    fn style(self, theme: &Theme) -> Style {
        match self {
            Part::AtWork(Doing::Editing) => Style::new().fg(theme.hot).bold(),
            Part::AtWork(Doing::Reading) => Style::new().fg(theme.tool),
            Part::Added => Style::new().fg(theme.add),
            Part::Removed => Style::new().fg(theme.del),
        }
    }
}

/// The lines a file's marks say are added — new, or written in place of
/// lines taken out — as runs in the file's order. Where lines were only
/// taken out nothing is marked, since no line of the text is theirs to mark.
///
/// The removals are left out rather than passed over: one can sit inside a
/// run, between two lines the session wrote, or share a run's first line,
/// so the mark before a line need not be the run that holds it. Built once
/// a frame from marks in the file's order, as the fold keeps them, so each
/// row is found by halving rather than by reading every mark.
pub(super) struct AddedLines(Vec<Range<u64>>);

impl AddedLines {
    /// The runs `marks`, in the file's order, add.
    pub(super) fn of(marks: &[Mark]) -> Self {
        Self(marks.iter().filter_map(Mark::added).collect())
    }

    /// Whether line `line`, counted from 1, is one added.
    pub(super) fn holds(&self, line: usize) -> bool {
        let Ok(line) = u64::try_from(line) else {
            return false;
        };
        let at = self.0.partition_point(|run| run.end <= line);
        self.0.get(at).is_some_and(|run| run.contains(&line))
    }
}

/// Where the names of the files open were drawn, and where each one's name
/// and `×` are.
type Tabs = Option<(Rect, Vec<Tab>)>;

/// The file pane: the files open, what the one shown is, its text, and at
/// its foot where the cursor is and the keys that matter. Returns where the
/// row of files and the text were drawn.
fn draw_file(
    frame: &mut Frame,
    area: Rect,
    editor: &mut Editor,
    around: &Around,
    moment: Moment,
    theme: &Theme,
) -> (Tabs, Option<(Rect, u16)>) {
    let focused = editor.side().is_file();
    let border = Border::of(focused, theme);
    // The names along the top edge start in the column after its corner,
    // where a block draws a title.
    let tabs_row = Rect {
        x: area.x.saturating_add(1),
        y: area.y,
        width: area.width.saturating_sub(2),
        height: 1,
    };
    let (names, tabs) = tabs_line(tabs_row.width, editor, theme);
    let block = frame_of(border, theme).title_top(names).title_bottom(foot(
        editor,
        around,
        usize::from(area.width.saturating_sub(2)),
        theme,
    ));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height <= HEAD_ROWS || inner.width == 0 {
        return (None, None);
    }
    let [head_row, body] =
        Layout::vertical([Constraint::Length(HEAD_ROWS), Constraint::Fill(1)]).areas(inner);

    let changed = editor
        .shown()
        .is_some_and(|buffer| editor.working_file(buffer.path()).is_some());
    let body = draw_card(frame, body, editor, theme);
    let Some(Shown {
        buffer,
        located,
        head: head_marks,
        decided,
        find,
    }) = editor.shown_with_marks()
    else {
        let hint = [
            Line::styled("No file is open", Style::new().fg(theme.dim)),
            Line::styled(
                "Enter on a file in the tree opens it, and Ctrl+P one by a few letters of its path",
                Style::new().fg(theme.dim),
            ),
        ];
        frame.render_widget(Paragraph::new(hint.to_vec()), body);
        return (Some((tabs_row, tabs)), None);
    };
    frame.render_widget(
        Paragraph::new(head(buffer, changed, located, theme)),
        head_row,
    );
    let Some(Content::Text(_)) = buffer.content() else {
        let said = in_place_of_text(buffer.content(), body, around.pictures, theme);
        frame.render_widget(Paragraph::new(said), body);
        return (Some((tabs_row, tabs)), None);
    };
    let seen = Seen {
        find: find
            .map(Find::matcher)
            .filter(|matcher| !matcher.is_empty()),
        focused,
        located,
        head: head_marks,
        decided,
        now: moment.now,
    };
    let gutter = draw_text(frame, body, buffer, seen, theme);
    let lines = buffer.lines().len();
    draw_scrollbar(
        frame,
        body,
        (area.right().saturating_sub(1), border),
        (buffer.view().0, lines, usize::from(body.height)),
        theme,
    );
    (Some((tabs_row, tabs)), Some((body, gutter)))
}

/// The files open as the file pane's top edge names them, the one shown in
/// the accent — or the pane's name where none is — each followed by the `×`
/// a click closes it with, and where each name and `×` are, from the first
/// column a name can be drawn in; a name with no room takes none. Where they
/// do not all fit, the first are left off until the one shown does.
fn tabs_line(width: u16, editor: &Editor, theme: &Theme) -> (Line<'static>, Vec<Tab>) {
    let (buffers, current) = editor.buffers();
    if buffers.is_empty() {
        return (
            Line::styled(" Editor ", Style::new().fg(theme.title).bold()),
            Vec::new(),
        );
    }
    let names: Vec<(String, usize)> = buffers
        .iter()
        .map(|buffer| {
            let unsaved = if buffer.is_dirty() { " ●" } else { "" };
            let name = format!(
                " {}{unsaved} ",
                text::controls_shown(file_name(buffer.path()))
            );
            let width = text::width(&name) + text::width(CLOSE);
            (name, width)
        })
        .collect();
    let room = usize::from(width);
    // The names up to the one shown, the first given up until they fit: one
    // pass, a name's width taken off as it is.
    let mut first = 0;
    let mut up_to_shown: usize = names
        .get(..=current)
        .unwrap_or_default()
        .iter()
        .map(|(_, width)| width)
        .sum();
    while first < current && up_to_shown > room {
        up_to_shown -= names.get(first).map_or(0, |(_, width)| *width);
        first += 1;
    }
    let mut spans = Vec::new();
    let mut columns = vec![Tab::default(); names.len()];
    let mut at = 0usize;
    for (index, (name, width)) in names.into_iter().enumerate().skip(first) {
        if at + width > room {
            break;
        }
        let style = match index == current {
            true => Style::new().fg(theme.hot).bold(),
            false => Style::new().fg(theme.title),
        };
        let close = at + text::width(&name);
        spans.push(Span::styled(name, style));
        spans.push(Span::styled(CLOSE, Style::new().fg(theme.dim)));
        if let Some(slot) = columns.get_mut(index) {
            let column = |at: usize| u16::try_from(at).unwrap_or(u16::MAX);
            *slot = Tab {
                start: column(at),
                width: column(width),
                close: column(close),
            };
        }
        at += width;
    }
    (Line::from(spans), columns)
}

/// What closes a file on its tab, after its name: the `×` a click lands on,
/// and the space that parts it from the next name.
const CLOSE: &str = "× ";

/// What the file shown is: its path, its language, how long it is — or that
/// it is empty — how its lines end and whether the working tree changed it,
/// and whether it holds unsaved edits or is being saved.
///
/// Where the session changed it and a change did not say which lines, it
/// says so, since the gutter then marks none of them; and where a line the
/// session added no longer holds what it wrote — the file changed in a way
/// nobody reported — it says some are not located, since the gutter marks
/// only the lines that do. Where the file changed on disk under unsaved
/// edits, it says so first after the path, in the warning colour, with what
/// to do, since a narrow pane cuts what comes last.
fn head(buffer: &Buffer, changed: bool, located: Located<'_>, theme: &Theme) -> Line<'static> {
    let dim = Style::new().fg(theme.dim);
    let mut spans = vec![Span::styled(
        text::controls_shown(buffer.path()).into_owned(),
        dim,
    )];
    if buffer.disk().is_some() {
        spans.push(Span::styled(
            " · changed on disk — Ctrl+S to compare, write over it or take it",
            Style::new().fg(theme.warn),
        ));
    }
    let mut said = Vec::new();
    if let Some(Content::Text(text)) = buffer.content() {
        if let Some(language) = text.language() {
            said.push(language.name().to_owned());
        }
        let count = text.lines().len();
        said.push(match (text.is_empty(), count) {
            (true, _) => "empty".to_owned(),
            (false, 1) => "1 line".to_owned(),
            (false, count) => format!("{count} lines"),
        });
        if text.crlf() {
            said.push("CRLF".to_owned());
        }
    }
    if changed {
        said.push("changed".to_owned());
    }
    match located {
        Located::Unlocated => said.push("changes not located".to_owned()),
        Located::At { whole: false, .. } => said.push("some changes not located".to_owned()),
        Located::Untouched | Located::Unread | Located::At { whole: true, .. } => {}
    }
    match (buffer.is_saving(), buffer.is_dirty()) {
        (true, _) => said.push("saving…".to_owned()),
        (false, true) => said.push("unsaved".to_owned()),
        (false, false) => {}
    }
    for part in said {
        spans.push(Span::styled(format!(" · {part}"), dim));
    }
    Line::from(spans)
}

/// What a file that is open and holds no text is drawn as in `body`: an
/// image as its picture, as large as fits and centred, over what it is; and
/// anything else as why it is not shown.
fn in_place_of_text(
    content: Option<&Content>,
    body: Rect,
    drawing: Drawing,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let dim = Style::new().fg(theme.dim);
    let said = not_shown(content);
    let Some(Content::Image(image)) = content else {
        return vec![Line::styled(said, dim)];
    };
    if !picture::draws(theme) {
        return vec![Line::styled(
            format!("{said} — not drawn in sixteen colours"),
            dim,
        )];
    }
    let room = (
        usize::from(body.width),
        usize::from(body.height).saturating_sub(ROWS_UNDER_PICTURE),
    );
    let mut lines = picture::lines_within((&image.picture).into(), room, drawing, theme);
    if !lines.is_empty() {
        lines.push(Line::default());
    }
    lines.push(Line::styled(said, dim));
    lines.into_iter().map(Line::centered).collect()
}

/// The rows under an image's picture: a blank one, and the one that says
/// what it is.
const ROWS_UNDER_PICTURE: usize = 2;

/// What a file that is open and shows no text is, or why it shows none.
fn not_shown(content: Option<&Content>) -> String {
    match content {
        None => "Reading…".to_owned(),
        Some(Content::Image(image)) => measured(image),
        Some(Content::Binary { bytes }) => format!("Not text: {} — not shown", size(*bytes)),
        Some(Content::TooLarge {
            bytes,
            limit,
            at_least,
        }) => format!(
            "{} — larger than the {} the Editor opens",
            larger(*bytes, *limit, *at_least),
            size(*limit)
        ),
        Some(Content::TooManyLines { lines }) => {
            format!("{lines} lines — more than the {MOST_LINES} the Editor opens")
        }
        Some(Content::Unreadable(why)) => format!("Not read: {}", text::controls_shown(why)),
        Some(Content::Text(_)) => String::new(),
    }
}

/// What `image` is and how large: its kind, its sides and the file's size.
fn measured(image: &Pictured) -> String {
    let (width, height) = image.sides;
    format!(
        "{} · {width} × {height} pixels · {}",
        image.kind.name(),
        size(image.bytes)
    )
}

/// A size in bytes, in the unit that reads best, to a tenth cut down and
/// never rounded up, so a figure never claims more than the file holds.
fn size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    let tenths = |unit: u64| format!("{}.{}", bytes / unit, bytes % unit * 10 / unit);
    match bytes {
        bytes if bytes >= MIB => format!("{} MiB", tenths(MIB)),
        bytes if bytes >= KIB => format!("{} KiB", tenths(KIB)),
        1 => "1 byte".to_owned(),
        bytes => format!("{bytes} bytes"),
    }
}

/// The size of a file too large to open, beside the `limit` it passed: in
/// whole bytes where its size cut to a tenth would read as the limit, and
/// after `≥` where it is what was read of a file that grew while it was.
fn larger(bytes: u64, limit: u64, at_least: bool) -> String {
    let shown = match size(bytes) == size(limit) {
        true => format!("{bytes} bytes"),
        false => size(bytes),
    };
    match at_least {
        true => format!("≥ {shown}"),
        false => shown,
    }
}

/// What a file's text is drawn with beside its lines.
#[derive(Debug, Clone, Copy)]
struct Seen<'a> {
    /// The search's query, while it is up and holds anything.
    find: Option<&'a Matcher>,
    /// Whether the file has the keyboard, which draws the cursor.
    focused: bool,
    /// Where the session's changes to it are.
    located: Located<'a>,
    /// Where the lines its last commit does not hold are.
    head: &'a [Mark],
    /// Where the lines decisions stand on are, as Logos read them.
    decided: &'a [LineMark],
    /// The tick the frame is drawn at.
    now: Option<Instant>,
}

/// The file's lines on screen, each after its mark and its number,
/// highlighted in its language, the cursor's glyph and the search's matches
/// marked. Returns how wide the gutter was, its mark and numbers.
fn draw_text(
    frame: &mut Frame,
    area: Rect,
    buffer: &mut Buffer,
    seen: Seen<'_>,
    theme: &Theme,
) -> u16 {
    let Seen {
        find,
        focused,
        located,
        head,
        decided,
        now,
    } = seen;
    let digits = buffer.lines().len().max(1).to_string().len();
    // A file with no decision marked keeps the gutter it always had.
    let decided_column = usize::from(!decided.is_empty());
    let gutter = MARK_COLUMN + decided_column + digits + 1;
    let rows = usize::from(area.height);
    let room = usize::from(area.width).saturating_sub(gutter).max(1);
    if buffer.follow_cursor {
        follow(buffer, rows, room);
    }
    let mut highlighter = catch_up(buffer);
    let buffer: &Buffer = buffer;
    let Some(Content::Text(file)) = buffer.content() else {
        return 0;
    };
    let lines = file.lines();
    let (top, left) = (buffer.top, buffer.left);
    let matcher = find;
    let marks = match located {
        Located::At { marks, .. } => marks,
        Located::Untouched | Located::Unlocated | Located::Unread => &[],
    };
    let (added, at_head) = (AddedLines::of(marks), AddedLines::of(head));
    let flashed = flashing(buffer.flash(), now);
    let selection = Selected::of(buffer);
    let base = Style::new().fg(theme.fg);
    let drawn: Vec<Line<'static>> = lines
        .iter()
        .enumerate()
        .skip(top)
        .take(rows)
        .map(|(at, line)| {
            let shown = shown(line);
            let tokens = highlighter
                .as_mut()
                .map(|highlighter| highlighter.line(&shown))
                .unwrap_or_default();
            let changed = changed_line(added.holds(at + 1), at_head.holds(at + 1));
            let number_style = number_style(changed.is_some(), at == buffer.line, theme);
            let (mark, mark_style) = gutter_mark(changed, theme);
            let flash = flashed.is_some_and(|flash| flash.holds(at));
            let (mark_style, number_style) = match flash {
                // The number and the mark only: the line's own text keeps
                // its colours, and REVERSED there is the cursor.
                true => {
                    let lit = Style::new().fg(theme.add).add_modifier(Modifier::REVERSED);
                    (lit, lit)
                }
                false => (mark_style, number_style),
            };
            let mut spans = vec![Span::styled(mark, mark_style)];
            if decided_column > 0 {
                spans.push(decided_mark(decided, at, theme));
            }
            spans.extend([
                Span::styled(format!("{:>digits$}", at + 1), number_style),
                Span::raw(" "),
            ]);
            let (from, to, pad) = cells(&shown, left, room);
            spans.push(Span::raw(" ".repeat(pad)));
            let piece = shown.get(from..to).unwrap_or_default();
            let mut marks: Vec<(Range<usize>, Style)> = matcher
                .map(|matcher| matcher.ranges(&shown))
                .unwrap_or_default()
                .into_iter()
                .map(|range| (range, Style::new().bg(theme.cursor_bg).fg(theme.cursor_fg)))
                .collect();
            if let Some(cells) = selection.and_then(|selection| selection.on(at)) {
                let style = Style::new().fg(theme.pane_bg).bg(theme.fg);
                marks.push((bytes_of_cells(&shown, cells), style));
            }
            let cursor_here = focused && at == buffer.line;
            let past_end = cursor_here && glyph_at(&shown, buffer.column).is_none();
            if cursor_here && let Some(glyph) = glyph_at(&shown, buffer.column) {
                marks.push((glyph, Style::new().add_modifier(Modifier::REVERSED)));
            }
            let painted = paint::spans(&shown, &tokens, from, piece, base, theme);
            spans.extend(restyle(painted, from, &marks));
            if past_end && buffer.column >= left && buffer.column < left + room {
                spans.push(Span::styled(
                    " ",
                    Style::new().add_modifier(Modifier::REVERSED),
                ));
            }
            if line.len() > SHOWN_LINE_BYTES && to == shown.len() {
                let left_off = u64::try_from(line.len() - crate::files::laid_out(line).len())
                    .unwrap_or(u64::MAX);
                spans.push(Span::styled(
                    format!(" … {} more not shown", size(left_off)),
                    Style::new().fg(theme.dim),
                ));
            }
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Paragraph::new(drawn), area);
    u16::try_from(gutter).unwrap_or(u16::MAX)
}

/// What is selected in a buffer, as the cells it covers on the lines it
/// spans.
#[derive(Debug, Clone, Copy)]
struct Selected {
    from: (usize, usize),
    to: (usize, usize),
}

impl Selected {
    /// What is selected in `buffer`, where anything is.
    fn of(buffer: &Buffer) -> Option<Self> {
        let anchor = buffer.anchor()?;
        let cursor = buffer.cursor();
        (anchor != cursor).then(|| Self {
            from: anchor.min(cursor),
            to: anchor.max(cursor),
        })
    }

    /// The cells of line `line` it covers: from where it starts on its
    /// first line, to where it ends on its last, and every cell of a line
    /// between.
    fn on(self, line: usize) -> Option<Range<usize>> {
        if line < self.from.0 || line > self.to.0 {
            return None;
        }
        let start = if line == self.from.0 { self.from.1 } else { 0 };
        let end = if line == self.to.0 {
            self.to.1
        } else {
            usize::MAX
        };
        (start < end).then_some(start..end)
    }
}

/// The bytes of `shown` drawn in the cells `cells` covers, whole glyphs.
fn bytes_of_cells(shown: &str, cells: Range<usize>) -> Range<usize> {
    let (mut column, mut byte) = (0, 0);
    let (mut from, mut to) = (None, shown.len());
    for (glyph, width) in text::graphemes(shown) {
        if from.is_none() && column + width > cells.start {
            from = Some(byte);
        }
        if column >= cells.end {
            to = byte;
            break;
        }
        column += width;
        byte += glyph.len();
    }
    let from = from.unwrap_or(shown.len());
    from..to.max(from)
}

/// The cells of the gutter before a line's number: its mark.
const MARK_COLUMN: usize = 1;

/// `flash`, while it flashes at `now`.
fn flashing(flash: Option<&super::Flash>, now: Option<Instant>) -> Option<&super::Flash> {
    let (flash, now) = flash.zip(now)?;
    let since = now.saturating_duration_since(flash.at);
    (since < super::FLASH).then_some(flash)
}

/// A highlighter for `buffer`'s file that has read every line above the
/// first one on screen, where its language is one the highlighter reads.
///
/// It starts where the last frame's started, where that is at or above the
/// first line now and no further above it than the checkpoint nearest —
/// the same frame drawn again reads none of the lines above — and at that
/// checkpoint otherwise. Where it stands is kept for the next frame.
fn catch_up(buffer: &mut Buffer) -> Option<Highlighter> {
    let top = buffer.top;
    let Some(Content::Text(file)) = buffer.content.as_mut() else {
        return None;
    };
    let (near, from) = file.highlighter_near(top)?;
    let (mut highlighter, from) = match (buffer.lexed, file.language()) {
        (Some((line, state)), Some(language)) if (from..=top).contains(&line) => {
            (Highlighter::resume(language, state), line)
        }
        _ => (near, from),
    };
    for line in file.lines().get(from..top).unwrap_or_default() {
        let _ = highlighter.line(&shown(line));
    }
    buffer.lexed_above = top - from;
    buffer.lexed = Some((top, highlighter.state()));
    Some(highlighter)
}

/// Who changed a line that is new or changed since the last commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Changed {
    /// The session wrote it, and it still holds what it wrote.
    Session,
    /// The last commit does not hold it, and the session did not write it.
    Uncommitted,
}

/// Who changed a line the session's marks say it added, `session`, and
/// the last commit's say is not its, `head`: the session's word first.
fn changed_line(session: bool, head: bool) -> Option<Changed> {
    match (session, head) {
        (true, _) => Some(Changed::Session),
        (false, true) => Some(Changed::Uncommitted),
        (false, false) => None,
    }
}

/// What a line's mark cell draws, and in what: a bar in the added colour
/// beside a new or changed line, the session's the heavier, so the two read
/// apart without colour as well as with it.
fn gutter_mark(changed: Option<Changed>, theme: &Theme) -> (&'static str, Style) {
    match changed {
        Some(Changed::Session) => ("▌", Style::new().fg(theme.add)),
        Some(Changed::Uncommitted) => ("▎", Style::new().fg(theme.add)),
        None => (" ", Style::new()),
    }
}

/// The cell beside line `at`'s number that says a decision stands on the
/// part starting there: `◆` in the accent where any is the operator's, `◇`
/// dim where every one may be someone else's, so the two read apart without
/// colour as well as with it.
fn decided_mark(decided: &[LineMark], at: usize, theme: &Theme) -> Span<'static> {
    let found = decided
        .binary_search_by_key(&at, |mark| mark.line)
        .ok()
        .and_then(|found| decided.get(found));
    match found {
        Some(mark) if mark.theirs => Span::styled("◇", Style::new().fg(theme.dim)),
        Some(_) => Span::styled("◆", Style::new().fg(theme.hot)),
        None => Span::raw(" "),
    }
}

/// The card open, drawn on the right of `body` as the Logos view draws its
/// panel — beside the text where [`TEXT_LEAST`] columns of it are left, over
/// all of it otherwise; returns what is left for the text.
fn draw_card(frame: &mut Frame, body: Rect, editor: &Editor, theme: &Theme) -> Rect {
    let Some(card) = editor.card() else {
        return body;
    };
    let (text, panel) = match body.width >= CARD_COLUMNS.saturating_add(TEXT_LEAST) {
        true => {
            let [text, panel] =
                Layout::horizontal([Constraint::Fill(1), Constraint::Length(CARD_COLUMNS)])
                    .areas(body);
            (text, panel)
        }
        false => (Rect { width: 0, ..body }, body),
    };
    let width = usize::from(panel.width).saturating_sub(2);
    let lines =
        crate::logos_facets::card_lines(&card.asked, card.read.as_ref(), card.all, width, theme);
    let rows = usize::from(panel.height);
    let scroll = card.scroll.min(lines.len().saturating_sub(rows));
    let shown: Vec<Line> = lines.into_iter().skip(scroll).take(rows).collect();
    let inner = Rect {
        x: panel.x.saturating_add(2),
        width: panel.width.saturating_sub(2),
        ..panel
    };
    let rule: Vec<Line> = (0..panel.height)
        .map(|_| Line::styled("│", Style::new().fg(theme.frame)))
        .collect();
    frame.render_widget(Paragraph::new(rule), Rect { width: 1, ..panel });
    frame.render_widget(Paragraph::new(shown), inner);
    text
}

/// How wide the card is beside the file, as the Logos view's panel is.
const CARD_COLUMNS: u16 = 50;

/// The fewest columns of the file kept beside the card, under which the
/// card is drawn over the file instead.
const TEXT_LEAST: u16 = 30;

/// What a line's number is drawn in: the added colour where the line is new
/// or changed, so the change reads along the gutter and not by its one cell
/// alone, and bold on the cursor's line.
fn number_style(changed: bool, cursor: bool, theme: &Theme) -> Style {
    let style = match (changed, cursor) {
        (true, _) => Style::new().fg(theme.add),
        (false, true) => Style::new().fg(theme.fg),
        (false, false) => Style::new().fg(theme.dim),
    };
    match cursor {
        true => style.bold(),
        false => style,
    }
}

/// Moves the view so the cursor is on screen, in a view `rows` high and
/// `room` cells wide.
fn follow(buffer: &mut Buffer, rows: usize, room: usize) {
    let rows = rows.max(1);
    if buffer.line < buffer.top {
        buffer.top = buffer.line;
    } else if buffer.line >= buffer.top + rows {
        buffer.top = buffer.line + 1 - rows;
    }
    // The whole of the glyph under the cursor, so that a wide one at the
    // right edge is not left off the view.
    let wide = cursor_glyph_width(buffer).min(room.max(1));
    if buffer.column < buffer.left {
        buffer.left = buffer.column;
    } else if buffer.column + wide > buffer.left + room {
        buffer.left = buffer.column + wide - room.max(1);
    }
}

/// The bytes of `shown` drawn in the cells from `left`, `room` of them, and
/// the spaces drawn first where a wide glyph is cut by the view's left edge.
fn cells(shown: &str, left: usize, room: usize) -> (usize, usize, usize) {
    let (mut column, mut byte) = (0, 0);
    let (mut from, mut pad) = (None, 0);
    let mut to = shown.len();
    for (glyph, width) in text::graphemes(shown) {
        if from.is_none() {
            if column >= left {
                from = Some(byte);
            } else if column + width > left {
                pad = column + width - left;
                column += width;
                byte += glyph.len();
                from = Some(byte);
                continue;
            }
        }
        if from.is_some() && column + width > left + room {
            to = byte;
            break;
        }
        column += width;
        byte += glyph.len();
    }
    let from = from.unwrap_or(shown.len());
    (from, to.max(from), pad)
}

/// The bytes of the glyph of `shown` that starts at `column`, where one does.
fn glyph_at(shown: &str, column: usize) -> Option<Range<usize>> {
    let (mut at, mut byte) = (0, 0);
    for (glyph, width) in text::graphemes(shown) {
        if at == column {
            return Some(byte..byte + glyph.len());
        }
        if at > column {
            return None;
        }
        at += width;
        byte += glyph.len();
    }
    None
}

/// `spans`, which hold the bytes of a line from `start` in order, with each
/// mark's style laid over the bytes it covers.
fn restyle(
    spans: Vec<Span<'static>>,
    start: usize,
    marks: &[(Range<usize>, Style)],
) -> Vec<Span<'static>> {
    if marks.is_empty() {
        return spans;
    }
    let mut out = Vec::with_capacity(spans.len() + marks.len() * 2);
    let mut at = start;
    for span in spans {
        let end = at + span.content.len();
        let mut cuts: Vec<usize> = marks
            .iter()
            .flat_map(|(range, _)| [range.start, range.end])
            .filter(|cut| *cut > at && *cut < end)
            .collect();
        cuts.sort_unstable();
        cuts.dedup();
        let mut from = at;
        for cut in cuts.into_iter().chain([end]) {
            let piece = span.content.get(from - at..cut - at).unwrap_or_default();
            let style = marks
                .iter()
                .filter(|(range, _)| range.start <= from && from < range.end)
                .fold(span.style, |style, (_, mark)| style.patch(*mark));
            out.push(Span::styled(piece.to_owned(), style));
            from = cut;
        }
        at = end;
    }
    out
}

/// What the file pane's foot says in `room` cells: the search while it is
/// up, and otherwise where the cursor is, whether the Editor follows the
/// agents and the keys that matter, after what the shell says around it.
fn foot(editor: &Editor, around: &Around, room: usize, theme: &Theme) -> Line<'static> {
    let dim = Style::new().fg(theme.dim);
    let mut spans = around_spans(around, room, theme);
    if let Some(find) = editor.find() {
        let keys = " · Enter next · ↑ back · Esc close ";
        let missed = if find.missed() { " not found" } else { "" };
        let lead = " Find: ";
        let fits = room.saturating_sub(
            width_of(&spans) + text::width(lead) + text::width(missed) + text::width(keys) + 1,
        );
        let query = text::truncate_start(&text::controls_shown(find.query()), fits);
        spans.push(Span::styled(
            format!("{lead}{query}▏"),
            Style::new().fg(theme.fg),
        ));
        if find.missed() {
            spans.push(Span::styled(missed, Style::new().fg(theme.del)));
        }
        spans.push(Span::styled(keys, dim));
        return Line::from(spans);
    }
    let editing = editor.side() == Side::Editing;
    // A file that holds no lines has no cursor, and no key that edits or
    // searches one; one still being read may yet hold some.
    let no_lines = editor
        .shown()
        .is_some_and(|buffer| buffer.content().is_some() && !buffer.is_editable());
    if no_lines {
        spans.push(mode("VIEW", theme.fg));
        spans.push(Span::styled(" ·", dim));
    } else if let Some(buffer) = editor.shown() {
        spans.extend(mode_spans(editing, theme));
        let (line, column) = buffer.cursor();
        spans.push(Span::styled(
            format!(" Ln {}, Col {} ·", line + 1, column + 1),
            Style::new().fg(theme.fg),
        ));
    }
    spans.push(Span::raw(" "));
    spans.push(match editor.following() {
        true => Span::styled("follow on", Style::new().fg(theme.hot)),
        false => Span::styled("follow off", dim),
    });
    let keys = match (editing, no_lines) {
        (true, _) => " · ^S save · ^B tree · ^W close · ^F find ",
        (false, true) => " · Tab tree · ^W close · ^P open ",
        (false, false) => " · Tab tree · ^W close · ^P open · ^F find · l card ",
    };
    spans.push(Span::styled(keys, dim));
    Line::from(spans)
}

/// Whether the file shown is being read or edited, first on the foot so a
/// narrow pane keeps it, and the key that changes it: the word in the
/// warning colour while what is typed goes into the file, so the two read
/// apart without colour as well as with it.
fn mode_spans(editing: bool, theme: &Theme) -> [Span<'static>; 2] {
    let dim = Style::new().fg(theme.dim);
    match editing {
        true => [mode("EDIT", theme.warn), Span::styled(" · Esc view ·", dim)],
        false => [mode("VIEW", theme.fg), Span::styled(" · e edit ·", dim)],
    }
}

/// The word for what a file is open to, as the foot opens with it.
fn mode(word: &str, colour: Color) -> Span<'static> {
    Span::styled(format!(" {word}"), Style::new().fg(colour).bold())
}

/// What the shell says `around` the Editor, first on a pane's foot `room`
/// cells wide: the hint the last key left, cut to the room, or else where a
/// question waits. The hint is the newer, and one left while a question
/// waits says where the question is itself.
fn around_spans(around: &Around, room: usize, theme: &Theme) -> Vec<Span<'static>> {
    let (said, style) = match (&around.hint, &around.waiting) {
        (Some(hint), _) => (hint, Style::new().fg(theme.warn)),
        (None, Some(waiting)) => (waiting, Style::new().fg(theme.warn).bold()),
        (None, None) => return Vec::new(),
    };
    let said = text::truncate(&text::controls_shown(said), room.saturating_sub(2));
    vec![Span::styled(format!(" {said} "), style)]
}

/// The cells `spans` take.
fn width_of(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| text::width(&span.content)).sum()
}

/// What the shell says `around` the Editor, for the foot of a pane `room`
/// cells wide that is drawn alone: see [`around_spans`].
fn around_line(around: &Around, room: usize, theme: &Theme) -> Line<'static> {
    Line::from(around_spans(around, room, theme))
}

/// The most rows of paths quick open lists.
const QUICK_ROWS: usize = 16;

/// Quick open, over the panes while it is up, as a dialog is drawn: what
/// was typed, and the files it matches, the one under the cursor marked.
/// Returns where its box was drawn.
fn draw_quick(frame: &mut Frame, area: Rect, editor: &Editor, theme: &Theme) -> Option<Rect> {
    let open = editor.quick()?;
    let width = area.width.saturating_sub(4).min(96);
    if usize::from(width) < DIALOG_INSET + 10 || area.height < 6 {
        return None;
    }
    let room = usize::from(width) - DIALOG_INSET;
    let rows = QUICK_ROWS.min(usize::from(area.height).saturating_sub(6));
    let dim = Style::new().fg(theme.dialog_dim);
    let query = text::truncate_start(&text::controls_shown(open.query()), room.saturating_sub(3));
    let mut lines = vec![Line::from(vec![
        Span::styled("› ", dim),
        Span::raw(format!("{query}▏")),
    ])];
    match quick::asked(open.query()) {
        quick::Asked::Line(Some(line)) => lines.push(Line::styled(
            match editor.shown() {
                Some(buffer) => text::truncate_start(
                    &format!(
                        "Go to line {line} of {}",
                        text::controls_shown(file_name(buffer.path()))
                    ),
                    room,
                ),
                None => "No file is open to go to a line in".to_owned(),
            },
            dim,
        )),
        quick::Asked::Line(None) => {
            lines.push(Line::styled("A line number after the colon", dim));
        }
        quick::Asked::Path(_) if open.shown().is_empty() => {
            lines.push(Line::styled("No file matches", dim));
        }
        quick::Asked::Path(_) => {
            let first = open.cursor().saturating_sub(rows.saturating_sub(1));
            for (index, at) in open.shown().iter().enumerate().skip(first).take(rows) {
                let path = editor.files().get(*at).map_or("", String::as_str);
                let shown = text::truncate_start(&text::controls_shown(path), room);
                let style = match index == open.cursor() {
                    true => Style::new().bg(theme.cursor_bg).fg(theme.cursor_fg),
                    false => Style::new(),
                };
                lines.push(Line::styled(text::pad(&shown, room), style));
            }
        }
    }
    let inner = dialog(
        frame,
        area,
        (width, lines.len()),
        ("Open file", " Enter open · Esc close "),
        theme,
    );
    frame.render_widget(Paragraph::new(lines), inner);
    Some(Rect {
        x: inner.x.saturating_sub(3),
        y: inner.y.saturating_sub(1),
        width: inner.width.saturating_add(6),
        height: inner.height.saturating_add(2),
    })
}

/// The search of the repository, where its dialog is up: the query, what
/// it is replaced with where Tab asked for that, and the lines found, each
/// after its file and line, as it would read replaced where it would be.
/// Returns where it was drawn.
fn draw_grep(frame: &mut Frame, area: Rect, editor: &Editor, theme: &Theme) -> Option<Rect> {
    use super::grep::Field;

    let open = editor.grep()?;
    let width = area.width.saturating_sub(4).min(120);
    if usize::from(width) < DIALOG_INSET + 10 || area.height < 7 {
        return None;
    }
    let room = usize::from(width) - DIALOG_INSET;
    let rows = QUICK_ROWS.min(usize::from(area.height).saturating_sub(7));
    let dim = Style::new().fg(theme.dialog_dim);
    let field = |mark: &str, typed: &str, focused: bool| {
        let typed = text::truncate_start(&text::controls_shown(typed), room.saturating_sub(4));
        let caret = if focused { "▏" } else { "" };
        Line::from(vec![
            Span::styled(mark.to_owned(), dim),
            Span::raw(format!("{typed}{caret}")),
        ])
    };
    let mut lines = vec![field("› ", open.query(), open.field() == Field::Query)];
    if let Some(with) = open.with() {
        lines.push(field("→ ", with, open.field() == Field::With));
    }
    let said = |words: &str| Line::styled(text::truncate(words, room), dim);
    match open.found() {
        None if open.searching() => lines.push(said("Searching…")),
        None if open.query().is_empty() => lines.push(said("Some text to find in every file")),
        None => lines.push(said("Enter searches every file the repository lists")),
        Some(found) => match &found.matches {
            Err(why) => lines.push(said(&format!("Not searched: {why}"))),
            Ok(matches) if matches.is_empty() => lines.push(said("No line holds it")),
            Ok(matches) => {
                let more = match found.cut {
                    true => ", and more not listed",
                    false => "",
                };
                lines.push(said(&format!(
                    "{} lines in {} files{more}",
                    matches.len(),
                    found.files.len()
                )));
                let first = open.cursor().saturating_sub(rows.saturating_sub(1));
                for (index, found) in matches.iter().enumerate().skip(first).take(rows) {
                    let held = match open.with() {
                        Some(with) => {
                            niobe_core::literal::replaced_line(&found.text, open.query(), with).0
                        }
                        None => found.text.clone(),
                    };
                    let place = format!("{}:{} ", found.path, found.line);
                    let row = format!("{place}{}", held.trim());
                    let shown = text::truncate(&text::controls_shown(&row), room);
                    let style = match index == open.cursor() {
                        true => Style::new().bg(theme.cursor_bg).fg(theme.cursor_fg),
                        false => Style::new(),
                    };
                    lines.push(Line::styled(text::pad(&shown, room), style));
                }
            }
        },
    }
    let keys = match open.with() {
        Some(_) => " Enter search · ^R replace in every file · Tab field · Esc close ",
        None => " Enter search, then open · Tab replace · Esc close ",
    };
    let inner = dialog(
        frame,
        area,
        (width, lines.len()),
        ("Search files", keys),
        theme,
    );
    frame.render_widget(Paragraph::new(lines), inner);
    Some(Rect {
        x: inner.x.saturating_sub(3),
        y: inner.y.saturating_sub(1),
        width: inner.width.saturating_add(6),
        height: inner.height.saturating_add(2),
    })
}

/// A path's last component.
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::marks::{Activity, Doing};

    fn text_of(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    fn editing(agents: usize) -> Activity {
        Activity {
            doing: Doing::Editing,
            tag: "claude".to_owned(),
            agents,
        }
    }

    fn counts() -> Counts {
        Counts {
            added: "+12".to_owned(),
            removed: "−3".to_owned(),
        }
    }

    fn laid(name: &str, tail: &Tail<'_>, width: usize) -> String {
        let theme = &crate::theme::cyber();
        text_of(&laid_row("  ", name, tail, width, Style::new(), theme))
    }

    #[test]
    fn a_row_says_who_is_at_work_on_it_and_what_the_working_tree_changed_at_its_right() {
        let (activity, counts) = (editing(1), counts());
        let tail = Tail {
            activity: Some(&activity),
            under: None,
            counts: Some(&counts),
        };
        assert_eq!(
            laid("lib.rs", &tail, 40),
            format!("  lib.rs{}✎ claude +12 −3", " ".repeat(17))
        );
        let several = editing(2);
        let tail = Tail {
            activity: Some(&several),
            ..tail
        };
        assert!(laid("lib.rs", &tail, 40).ends_with("✎ claude ×2 +12 −3"));
    }

    #[test]
    fn the_counts_end_at_the_rows_right_edge_and_a_row_with_none_is_its_name() {
        let counts = counts();
        let changed = Tail {
            activity: None,
            under: None,
            counts: Some(&counts),
        };
        assert_eq!(laid("a.rs", &changed, 20), "  a.rs        +12 −3");
        let nothing = Tail {
            counts: None,
            ..changed
        };
        assert_eq!(laid("a.rs", &nothing, 10), "  a.rs    ");
    }

    #[test]
    fn a_short_row_drops_the_tag_then_cuts_the_name_then_drops_the_counts_and_the_glyph_last() {
        let (activity, counts) = (editing(2), counts());
        let tail = Tail {
            activity: Some(&activity),
            under: None,
            counts: Some(&counts),
        };
        assert_eq!(laid("lib.rs", &tail, 24), "  lib.rs     ✎ ×2 +12 −3");
        assert_eq!(laid("a_long_name.rs", &tail, 22), "  a_long_… ✎ ×2 +12 −3");
        assert_eq!(laid("lib.rs", &tail, 16), "  lib.rs    ✎ ×2");
        assert_eq!(laid("a_long_name.rs", &tail, 13), "  a_lon… ✎ ×2");
        assert_eq!(laid("a_long_name.rs", &tail, 8), "  a_lon…");
        for width in 0..30 {
            let row = laid("a_long_name.rs", &tail, width);
            assert_eq!(text::width(&row), width.max(2), "{row:?}");
        }
    }

    #[test]
    fn a_control_in_a_name_or_a_tag_is_shown_rather_than_dropped() {
        let activity = Activity {
            doing: Doing::Reading,
            tag: "t\x07g".to_owned(),
            agents: 1,
        };
        let tail = Tail {
            activity: Some(&activity),
            under: None,
            counts: None,
        };
        let row = laid("a\x1bb.rs", &tail, 30);
        assert!(row.contains("a\u{241b}b.rs"), "{row:?}");
        assert!(row.contains("» t\u{2407}g"), "{row:?}");
    }

    #[test]
    fn a_folded_directory_says_what_the_agents_under_it_do_and_what_changed_under_it() {
        let counts = counts();
        let tail = Tail {
            activity: None,
            under: Some(Doing::Editing),
            counts: Some(&counts),
        };
        assert_eq!(laid("▸ src/", &tail, 20), "  ▸ src/    ✎ +12 −3");
    }

    #[test]
    fn a_name_reads_as_a_directory_as_what_an_agent_is_doing_to_it_or_plain() {
        let theme = &crate::theme::cyber();
        let reading = Activity {
            doing: Doing::Reading,
            ..editing(1)
        };
        assert_eq!(
            name_style(true, None, theme),
            Style::new().fg(theme.dir).bold()
        );
        assert_eq!(
            name_style(true, Some(&editing(1)), theme),
            Style::new().fg(theme.dir).bold(),
            "a directory keeps its colour: the glyph says the work"
        );
        assert_eq!(
            name_style(false, Some(&editing(1)), theme),
            Style::new().fg(theme.hot).bold()
        );
        assert_eq!(
            name_style(false, Some(&reading), theme),
            Style::new().fg(theme.tool)
        );
        assert_eq!(name_style(false, None, theme), Style::new().fg(theme.fg));
    }

    #[test]
    fn counts_say_both_sides_with_a_floor_or_a_dash_where_a_file_did_not_say() {
        let said = |added, removed| {
            let counts = Counts::of(added, removed);
            (counts.added, counts.removed)
        };
        assert_eq!(said((12, true), (3, true)), ("+12".into(), "−3".into()));
        assert_eq!(said((4, false), (0, true)), ("+≥4".into(), "−0".into()));
        assert_eq!(said((0, false), (0, false)), ("—".into(), "—".into()));
        assert_eq!(
            said((1_234, true), (56_789, true)),
            ("+1.2k".into(), "−56k".into())
        );
    }

    #[test]
    fn a_count_past_999_is_cut_down_to_thousands_and_millions() {
        assert_eq!(short(999), "999");
        assert_eq!(short(1_000), "1.0k");
        assert_eq!(short(1_299), "1.2k");
        assert_eq!(short(9_999), "9.9k");
        assert_eq!(short(10_000), "10k");
        assert_eq!(short(999_999), "999k");
        assert_eq!(short(1_999_999), "1.9M");
        assert_eq!(short(25_000_000), "25M");
        assert_eq!(short(u64::MAX), format!("{}M", u64::MAX / 1_000_000));
    }

    #[test]
    fn a_line_is_marked_where_it_is_new_or_changed_and_nowhere_lines_were_removed() {
        let added = |start: u64, count: u64| Mark::Added {
            start,
            lines: (0..count).collect(),
        };
        let marks = [
            added(2, 2),
            Mark::RemovedAbove(6),
            added(6, 1),
            Mark::RemovedAbove(9),
        ];
        let added = AddedLines::of(&marks);
        let marked: Vec<bool> = (1..=8).map(|line| added.holds(line)).collect();
        assert_eq!(
            marked,
            [false, true, true, false, false, true, false, false]
        );
        assert!(!AddedLines::of(&[Mark::RemovedAbove(5)]).holds(5));
        assert!(!AddedLines::of(&[]).holds(1));
    }

    #[test]
    fn a_removal_inside_a_run_of_added_lines_leaves_every_line_of_the_run_marked() {
        use niobe_core::diff::{Hunk, Line, rebased};
        let context = |text: &str| Line::Context(text.to_owned());
        let added = |text: &str| Line::Added(text.to_owned());
        let first = Hunk::checked(1, 1, 1, 2, vec![context("o1"), added("A")]).expect("counted");
        let second = Hunk::checked(3, 1, 3, 3, vec![context("o2"), added("B"), added("C")])
            .expect("counted");
        let taken =
            Hunk::checked(3, 1, 2, 0, vec![Line::Removed("o2".to_owned())]).expect("counted");
        let marks = [first, second, taken]
            .into_iter()
            .try_fold(Vec::new(), |marks, hunk| rebased(&marks, &[hunk]))
            .expect("every change said its lines");
        // The file now reads o1 A B C o3: the removal of o2 sits between A
        // and B, inside the run the session wrote.
        assert_eq!(marks.len(), 2, "one run and one removal: {marks:?}");
        let added = AddedLines::of(&marks);
        let marked: Vec<bool> = (1..=5).map(|line| added.holds(line)).collect();
        assert_eq!(marked, [false, true, true, true, false]);
    }

    #[test]
    fn a_line_is_cut_to_the_cells_in_view_and_a_wide_glyph_cut_by_the_edge_is_padded() {
        assert_eq!(cells("abcdef", 2, 3), (2, 5, 0));
        assert_eq!(
            cells("abc", 5, 3),
            (3, 3, 0),
            "a view past the end shows nothing"
        );
        // 界 takes cells 1 and 2; a view from cell 2 starts on its second
        // half, which is drawn as a space.
        assert_eq!(cells("a界b", 2, 5), (4, 5, 1));
        assert_eq!(
            cells("a界b", 0, 2),
            (0, 1, 0),
            "a wide glyph the right edge cuts is left off"
        );
    }

    #[test]
    fn the_glyph_at_a_column_is_found_by_where_it_starts() {
        assert_eq!(glyph_at("a界b", 1), Some(1..4));
        assert_eq!(glyph_at("a界b", 2), None, "inside a wide glyph");
        assert_eq!(glyph_at("a界b", 3), Some(4..5));
        assert_eq!(glyph_at("ab", 2), None, "past the end");
    }

    #[test]
    fn a_mark_is_laid_over_the_bytes_it_covers_across_spans() {
        let spans = vec![
            Span::styled("abc".to_owned(), Style::new()),
            Span::styled("def".to_owned(), Style::new().bold()),
        ];
        let marked = restyle(spans, 10, &[(12..14, Style::new().italic())]);
        let pieces: Vec<(&str, bool)> = marked
            .iter()
            .map(|span| {
                (
                    span.content.as_ref(),
                    span.style.add_modifier.contains(Modifier::ITALIC),
                )
            })
            .collect();
        assert_eq!(
            pieces,
            [("ab", false), ("c", true), ("d", true), ("ef", false)]
        );
    }

    #[test]
    fn a_size_reads_in_the_unit_that_suits_it() {
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(900), "900 bytes");
        assert_eq!(size(2048), "2.0 KiB");
        assert_eq!(size(16 * 1024 * 1024), "16.0 MiB");
    }

    #[test]
    fn a_size_is_cut_down_and_never_rounded_up() {
        assert_eq!(size(1_048_575), "1023.9 KiB");
        assert_eq!(size(1023), "1023 bytes");
        assert_eq!(size(1024 + 1023), "1.9 KiB");
        assert_eq!(size(2 * 1024 * 1024 - 1), "1.9 MiB");
        assert_eq!(
            size(u64::MAX),
            format!("{}.9 MiB", u64::MAX / (1024 * 1024))
        );
    }

    #[test]
    fn a_file_too_large_says_how_much_larger_and_a_floor_where_it_grew_while_read() {
        const LIMIT: u64 = 16 * 1024 * 1024;
        let said = |bytes: u64, at_least: bool| {
            not_shown(Some(&Content::TooLarge {
                bytes,
                limit: LIMIT,
                at_least,
            }))
        };
        assert_eq!(
            said(LIMIT + 1, false),
            "16777217 bytes — larger than the 16.0 MiB the Editor opens"
        );
        assert_eq!(
            said(LIMIT + 1, true),
            "≥ 16777217 bytes — larger than the 16.0 MiB the Editor opens"
        );
        assert_eq!(
            said(20 * 1024 * 1024, false),
            "20.0 MiB — larger than the 16.0 MiB the Editor opens"
        );
        assert_eq!(
            not_shown(Some(&Content::TooManyLines { lines: 1_000_001 })),
            "1000001 lines — more than the 1000000 the Editor opens"
        );
    }

    fn head_of(held: &str, located: Located<'_>) -> String {
        let mut buffer = super::super::Buffer::reading("a.txt");
        buffer.content = Some(Content::of("a.txt", held.as_bytes().to_vec()));
        text_of(&head(&buffer, false, located, &crate::theme::cyber()))
    }

    #[test]
    fn the_head_says_an_empty_file_is_empty_and_counts_the_lines_of_any_other() {
        assert_eq!(head_of("", Located::Untouched), "a.txt · empty");
        assert_eq!(head_of("\n", Located::Untouched), "a.txt · 1 line");
        assert_eq!(head_of("a\nb\n", Located::Untouched), "a.txt · 2 lines");
    }

    #[test]
    fn the_head_says_where_the_sessions_changes_are_not_all_located() {
        assert_eq!(
            head_of("a\n", Located::Unlocated),
            "a.txt · 1 line · changes not located"
        );
        let some = Located::At {
            marks: &[],
            whole: false,
        };
        assert_eq!(
            head_of("a\n", some),
            "a.txt · 1 line · some changes not located"
        );
        let all = Located::At {
            marks: &[],
            whole: true,
        };
        assert_eq!(head_of("a\n", all), "a.txt · 1 line");
        assert_eq!(head_of("a\n", Located::Unread), "a.txt · 1 line");
    }

    #[test]
    fn a_wide_glyph_under_the_cursor_at_the_right_edge_is_scrolled_into_view_whole() {
        let mut buffer = super::super::Buffer::reading("a.txt");
        buffer.content = Some(Content::of("a.txt", "ab界\n".as_bytes().to_vec()));
        buffer.column = 2;
        follow(&mut buffer, 1, 3);
        assert_eq!(
            buffer.view().1,
            1,
            "界 takes cells 2 and 3, the view's last two"
        );
    }

    #[test]
    fn the_foot_says_where_the_cursor_is_and_whether_it_follows_each_apart() {
        let mut editor = super::super::Editor::default();
        let listed = ["a.txt".to_owned()];
        editor.list(
            (
                &listed,
                &std::sync::Arc::new(crate::tree::Tree::of(&listed)),
            ),
            (&std::sync::Arc::default(), 1),
            1,
        );
        editor.open("a.txt");
        let foot = text_of(&foot(
            &editor,
            &Around::default(),
            80,
            &crate::theme::cyber(),
        ));
        assert!(
            foot.starts_with(" VIEW · e edit · Ln 1, Col 1 · follow off · "),
            "{foot:?}"
        );
    }

    /// The cells of the row of `editor`'s frame that shows `holding`, each
    /// with whether it is drawn reversed, as the cursor is.
    fn row_drawn(editor: &mut Editor, holding: &str) -> Vec<(String, bool)> {
        let buffer = cells_of_editor(editor, &Around::default(), 80, 8);
        (0..8)
            .map(|y| {
                (0..80)
                    .filter_map(|x| buffer.cell((x, y)))
                    .map(|cell| {
                        let reversed = cell.modifier.contains(Modifier::REVERSED);
                        (cell.symbol().to_owned(), reversed)
                    })
                    .collect::<Vec<_>>()
            })
            .find(|row| {
                row.iter()
                    .map(|(symbol, _)| symbol.as_str())
                    .collect::<String>()
                    .contains(holding)
            })
            .expect("the row is drawn")
    }

    /// A byte order mark is drawn as `�` in a cell of its own, and the
    /// cursor is drawn in the cell the keys put it in: End past the `;`,
    /// not on it.
    #[test]
    fn the_cursor_at_the_end_of_a_line_opening_with_a_byte_order_mark_is_drawn_past_it() {
        let mut editor = editor_over(&["a.cs"], &["a.cs"], "\u{feff}using System;\n");
        editor.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        editor.on_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        let row = row_drawn(&mut editor, "\u{fffd}using System;");
        let semicolon = row
            .iter()
            .position(|(symbol, _)| symbol == ";")
            .expect("the ; is drawn");
        let cursor: Vec<usize> = row
            .iter()
            .enumerate()
            .filter(|(_, (_, reversed))| *reversed)
            .map(|(x, _)| x)
            .collect();
        assert_eq!(cursor, [semicolon + 1], "{row:?}");
    }

    #[test]
    fn the_foot_names_the_mode_first_and_the_key_that_leaves_it() {
        let mut editor = editor_over(&["a.rs"], &["a.rs"], "one\n");
        let theme = &crate::theme::cyber();
        let read = text_of(&foot(&editor, &Around::default(), 80, theme));
        assert!(read.starts_with(" VIEW · e edit · "), "{read:?}");
        assert!(read.contains("Tab tree"), "{read:?}");
        editor.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        let edited = text_of(&foot(&editor, &Around::default(), 80, theme));
        assert!(edited.starts_with(" EDIT · Esc view · "), "{edited:?}");
        assert!(edited.contains("^B tree"), "{edited:?}");
        assert!(
            !edited.contains("Tab tree"),
            "Tab indents there: {edited:?}"
        );
    }

    #[test]
    fn each_tab_draws_a_cross_that_closes_its_file_and_one_with_unsaved_edits_on_a_second_click() {
        let mut editor = editor_over(
            &["a.rs", "b.rs", "c.rs"],
            &["a.rs", "b.rs", "c.rs"],
            "one\n",
        );
        let frame = drawn_now(&mut editor);
        assert!(
            frame
                .lines()
                .next()
                .is_some_and(|row| row.contains(" a.rs × ")),
            "{frame}"
        );
        let (tabs, cells) = editor.drawn.tabs.clone().expect("the tabs were drawn");
        let close = |cells: &[super::super::Tab], at: usize| cells[at].close;

        editor.click(tabs.x + close(&cells, 0), tabs.y);
        assert_eq!(
            editor
                .buffers()
                .0
                .iter()
                .map(Buffer::path)
                .collect::<Vec<_>>(),
            ["b.rs", "c.rs"],
            "a file not shown closed beside the one that is"
        );
        assert_eq!(editor.shown().map(Buffer::path), Some("c.rs"));

        editor.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        editor.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        let _ = drawn_now(&mut editor);
        let (tabs, cells) = editor.drawn.tabs.clone().expect("the tabs were drawn");
        editor.click(tabs.x + close(&cells, 1), tabs.y);
        assert_eq!(
            editor.buffers().0.len(),
            2,
            "unsaved edits: not on the first"
        );
        let said = editor.take_said().unwrap_or_default();
        assert!(said.contains("unsaved edits"), "{said:?}");
        editor.click(tabs.x + close(&cells, 1), tabs.y);
        assert_eq!(
            editor
                .buffers()
                .0
                .iter()
                .map(Buffer::path)
                .collect::<Vec<_>>(),
            ["b.rs"]
        );

        let _ = drawn_now(&mut editor);
        let (tabs, cells) = editor.drawn.tabs.clone().expect("the tabs were drawn");
        editor.click(tabs.x + cells[0].start, tabs.y);
        assert_eq!(
            editor.buffers().0.len(),
            1,
            "a click on the name only shows it"
        );
    }

    #[test]
    fn a_click_elsewhere_between_two_on_a_cross_asks_again() {
        let mut editor = editor_over(&["a.rs"], &["a.rs"], "one\n");
        editor.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        editor.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        let _ = drawn_now(&mut editor);
        let (tabs, cells) = editor.drawn.tabs.clone().expect("the tabs were drawn");
        let (text, _) = editor.drawn.text.expect("the text was drawn");
        editor.click(tabs.x + cells[0].close, tabs.y);
        editor.click(text.x + 6, text.y);
        editor.click(tabs.x + cells[0].close, tabs.y);
        assert_eq!(
            editor.buffers().0.len(),
            1,
            "the second click was not the next"
        );
    }

    #[test]
    fn the_tree_takes_a_quarter_of_the_width_between_28_and_40_columns() {
        assert_eq!(tree_columns(100), 28);
        assert_eq!(tree_columns(120), 30);
        assert_eq!(tree_columns(160), 40);
        assert_eq!(tree_columns(240), 40);
    }

    use crate::files::Opened;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    /// An Editor over `list`, each of `open` opened and read as `held`, the
    /// last one shown.
    fn editor_over(list: &[&str], open: &[&str], held: &str) -> Editor {
        let mut editor = Editor::default();
        let files: Vec<String> = list.iter().map(|path| (*path).to_owned()).collect();
        editor.list(
            (&files, &std::sync::Arc::new(crate::tree::Tree::of(&files))),
            (&std::sync::Arc::default(), 1),
            1,
        );
        for path in open {
            editor.open(path);
            land(
                &mut editor,
                path,
                Content::of(path, held.as_bytes().to_vec()),
            );
        }
        let _ = editor.take_asked();
        editor
    }

    fn land(editor: &mut Editor, path: &str, content: Content) {
        editor.opened(
            Opened {
                version: None,
                path: path.to_owned(),
                content,
            },
            None,
        );
    }

    /// One frame of `editor`, `width` by `height`, as the cells drawn.
    fn cells_of_editor(
        editor: &mut Editor,
        around: &Around,
        width: u16,
        height: u16,
    ) -> ratatui::buffer::Buffer {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                .expect("a test backend opens");
        terminal
            .draw(|frame| {
                let area = frame.area();
                draw(
                    frame,
                    area,
                    editor,
                    around,
                    Moment::default(),
                    &crate::theme::cyber(),
                );
            })
            .expect("a test backend draws");
        terminal.backend().buffer().clone()
    }

    /// One frame of `editor`, `width` by `height`, as the text it shows.
    fn frame_of_editor(editor: &mut Editor, around: &Around, width: u16, height: u16) -> String {
        let buffer = cells_of_editor(editor, around, width, height);
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer.cell((x, y)).map_or(" ", |cell| cell.symbol()))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn drawn_now(editor: &mut Editor) -> String {
        frame_of_editor(editor, &Around::default(), 120, 30)
    }

    #[test]
    fn the_trees_title_names_its_view_and_the_key_that_switches_it() {
        let mut editor = editor_over(&["a.rs"], &[], "");
        let frame = drawn_now(&mut editor);
        assert!(frame.contains(" Files · c changes "), "{frame}");
        assert!(frame.contains("a.rs"), "{frame}");
        editor.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        let frame = drawn_now(&mut editor);
        assert!(frame.contains(" Changes · c all files "), "{frame}");
        assert!(frame.contains("Nothing changed yet"), "{frame}");
        assert!(!frame.contains("a.rs"), "{frame}");
    }

    #[test]
    fn a_renamed_files_row_carries_its_counts_in_every_file_and_says_the_rename_in_the_changes() {
        let mut editor = editor_over(&["b.rs"], &[], "");
        let files = vec!["b.rs".to_owned()];
        let worked = crate::app::Worked::of(&[crate::app::WorkingFile {
            path: "b.rs".to_owned(),
            was: Some("a.rs".to_owned()),
            added: Some(6),
            removed: Some(3),
            new: false,
        }]);
        editor.list(
            (&files, &std::sync::Arc::new(crate::tree::Tree::of(&files))),
            (&std::sync::Arc::new(worked), 2),
            2,
        );
        let frame = drawn_now(&mut editor);
        let row = frame.lines().find(|line| line.contains("b.rs"));
        assert!(row.is_some_and(|row| row.contains("+6 −3")), "{frame}");
        editor.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        let frame = drawn_now(&mut editor);
        let row = frame.lines().find(|line| line.contains("a.rs => b.rs"));
        assert!(row.is_some_and(|row| row.contains("+6 −3")), "{frame}");
    }

    #[test]
    fn a_line_the_last_commit_does_not_hold_has_a_bar_and_lines_it_lost_none() {
        use niobe_core::diff::line_hash;

        let mut editor = editor_over(&["a.txt"], &["a.txt"], "alpha\nbeta\ngamma\n");
        assert_eq!(
            editor.take_head_requests(),
            ["a.txt"],
            "asked once it was read"
        );
        editor.headed(crate::files::Headed {
            path: "a.txt".to_owned(),
            marks: Ok(vec![
                Mark::Added {
                    start: 2,
                    lines: vec![line_hash("beta")],
                },
                Mark::RemovedAbove(3),
            ]),
        });
        let frame = drawn_now(&mut editor);
        assert!(frame.contains("┃ ▎2 beta "), "{frame}");
        assert!(frame.contains("┃  3 gamma "), "{frame}");
        assert!(frame.contains("┃  1 alpha "), "{frame}");
    }

    fn marks_answered(editor: &mut Editor, path: &str, parts: &[(usize, u64, u64)]) {
        use crate::logos::{Answer, FileMarks, PartMark, Standing};
        let parts = parts
            .iter()
            .map(|&(first, decisions, theirs)| PartMark {
                part: format!("part at {first}"),
                first,
                last: first,
                standing: Standing {
                    decisions,
                    rules: 0,
                    theirs,
                },
            })
            .collect();
        let answer = Answer::Marks {
            path: path.to_owned(),
            read: Ok(FileMarks {
                parts,
                ..FileMarks::default()
            }),
        };
        assert_eq!(editor.logos_answered(answer), None, "the Editor's own");
    }

    #[test]
    fn a_line_a_decision_stands_on_is_marked_beside_its_number_and_anothers_apart() {
        let mut editor = editor_over(&["a.rs"], &["a.rs"], "one\ntwo\nthree\n");
        assert_eq!(
            editor.take_logos_asks(),
            [crate::logos::Asked::Marks("a.rs".to_owned())],
            "asked once it was read"
        );

        marks_answered(&mut editor, "a.rs", &[(1, 1, 0), (3, 2, 2)]);

        let frame = drawn_now(&mut editor);
        assert!(frame.contains("┃  ◆1 one "), "{frame}");
        assert!(frame.contains("┃   2 two "), "{frame}");
        assert!(frame.contains("┃  ◇3 three "), "{frame}");
    }

    #[test]
    fn a_file_no_decision_stands_on_keeps_the_gutter_it_had() {
        let mut editor = editor_over(&["a.rs"], &["a.rs"], "one\ntwo\n");

        marks_answered(&mut editor, "a.rs", &[]);

        let frame = drawn_now(&mut editor);
        assert!(frame.contains("┃  1 one "), "{frame}");
    }

    #[test]
    fn a_decisions_mark_moves_down_with_a_line_put_above_it() {
        let mut editor = editor_over(&["a.rs"], &["a.rs"], "one\ntwo\nthree\n");
        marks_answered(&mut editor, "a.rs", &[(2, 1, 0)]);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        editor.on_key(key(KeyCode::Char('e')));
        editor.on_key(key(KeyCode::Enter));

        let frame = drawn_now(&mut editor);

        assert!(frame.contains("┃  ◆3 two "), "{frame}");
        assert!(frame.contains("┃   2 one "), "{frame}");
    }

    #[test]
    fn l_opens_the_card_of_the_part_under_the_cursor_beside_the_file_and_esc_closes_it() {
        use crate::logos::{Answer, Asked, Decided, Edits, Facets, Whose};
        let mut editor = editor_over(&["src/a.rs"], &["src/a.rs"], "one\ntwo\n");
        let _ = editor.take_logos_asks();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        editor.on_key(key(KeyCode::Down));

        assert!(editor.on_key(key(KeyCode::Char('l'))));

        assert_eq!(
            editor.take_logos_asks(),
            [Asked::Part("src/a.rs:2".to_owned())]
        );
        assert!(
            drawn_now(&mut editor).contains("Reading the part from Logos…"),
            "{}",
            drawn_now(&mut editor)
        );
        let facets = Facets {
            part: "cargo a . a/two().".to_owned(),
            kind: "function".to_owned(),
            decisions: vec![Decided {
                record: "aa.md".to_owned(),
                what: "Two is never one.".to_owned(),
                why: None,
                by: "you".to_owned(),
                at: "2026-12-26T00:00:00Z".to_owned(),
                whose: Whose::Yours,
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
            agents: Edits::default(),
        };
        let answer = Answer::Part {
            part: "src/a.rs:2".to_owned(),
            read: Ok(facets),
        };
        assert_eq!(editor.logos_answered(answer), None);
        let frame = drawn_now(&mut editor);
        assert!(frame.contains("cargo a . a/two(). · function"), "{frame}");
        assert!(frame.contains("Two is never one."), "{frame}");
        assert!(
            frame.contains("┃  2 two "),
            "the file is still read beside it: {frame}"
        );

        editor.on_key(key(KeyCode::Esc));

        assert!(!drawn_now(&mut editor).contains("Two is never one."));
    }

    #[test]
    fn marks_answered_for_a_file_with_unsaved_edits_are_passed_over() {
        let mut editor = editor_over(&["a.rs"], &["a.rs"], "one\n");
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        editor.on_key(key(KeyCode::Char('e')));
        editor.on_key(key(KeyCode::Char('x')));

        marks_answered(&mut editor, "a.rs", &[(1, 1, 0)]);

        assert!(!drawn_now(&mut editor).contains('◆'));
    }

    #[test]
    fn the_search_dialog_lists_each_line_found_as_it_would_read_replaced() {
        let mut editor = editor_over(&["a.txt"], &["a.txt"], "x\n");
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        editor.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        for c in "beta".chars() {
            editor.on_key(key(KeyCode::Char(c)));
        }
        editor.on_key(key(KeyCode::Enter));
        let id = editor.take_searches()[0].id;
        assert!(drawn_now(&mut editor).contains("Searching…"));
        editor.searched(crate::files::Searched {
            id,
            matches: Ok(vec![crate::files::Match {
                path: "src/a.rs".to_owned(),
                line: 12,
                text: "    let beta = Beta;".to_owned(),
            }]),
            files: vec![("src/a.rs".to_owned(), None)],
            cut: true,
        });
        let frame = drawn_now(&mut editor);
        assert!(
            frame.contains("1 lines in 1 files, and more not listed"),
            "{frame}"
        );
        assert!(frame.contains("src/a.rs:12 let beta = Beta;"), "{frame}");
        editor.on_key(key(KeyCode::Tab));
        for c in "gamma".chars() {
            editor.on_key(key(KeyCode::Char(c)));
        }
        let frame = drawn_now(&mut editor);
        assert!(frame.contains("→ gamma"), "{frame}");
        assert!(frame.contains("src/a.rs:12 let gamma = gamma;"), "{frame}");
    }

    #[test]
    fn every_way_a_file_can_be_held_is_said_on_its_frame() {
        let cases: [(Option<Content>, &str); 7] = [
            (None, "Reading…"),
            (Some(Content::Binary { bytes: 10 }), "Not text: 10 bytes"),
            (
                Some(Content::TooLarge {
                    bytes: 20 * 1024 * 1024,
                    limit: 16 * 1024 * 1024,
                    at_least: true,
                }),
                "≥ 20.0 MiB — larger than the 16.0 MiB",
            ),
            (
                Some(Content::TooManyLines { lines: 1_000_001 }),
                "1000001 lines — more than the 1000000 the Editor opens",
            ),
            (
                Some(Content::Unreadable("gone".to_owned())),
                "Not read: gone",
            ),
            (
                Some(Content::of("a.txt", b"a\r\nb\r\n".to_vec())),
                "a.txt · 2 lines · CRLF",
            ),
            (Some(Content::of("a.txt", Vec::new())), "a.txt · empty"),
        ];
        for (content, said) in cases {
            let mut editor = editor_over(&["a.txt"], &[], "");
            editor.open("a.txt");
            if let Some(content) = content {
                land(&mut editor, "a.txt", content);
            }
            let frame = drawn_now(&mut editor);
            assert!(frame.contains(said), "{said}:\n{frame}");
        }
        let mut nothing = Editor::default();
        nothing.list(
            (&[], &std::sync::Arc::default()),
            (&std::sync::Arc::default(), 1),
            1,
        );
        assert!(drawn_now(&mut nothing).contains("No files are listed here"));
    }

    /// An image of `width` by `height` pixels, its left half red and its right
    /// half blue, as a file read for the Editor holds it.
    fn image(width: u32, height: u32) -> Content {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("sides above zero");
        let pixels: Vec<u8> = (0..height)
            .flat_map(|_| 0..width)
            .flat_map(|x| match x < width / 2 {
                true => [200, 30, 30],
                false => [30, 30, 200],
            })
            .collect();
        writer
            .write_image_data(&pixels)
            .expect("as many pixels as the sides say");
        writer.finish().expect("an image written whole");
        Content::of("a.png", bytes)
    }

    /// The frame of an Editor holding `content` for `a.png`, drawn by
    /// `drawing` in `theme`, and the area its file pane's text takes.
    fn frame_of_image(
        content: Content,
        drawing: Drawing,
        theme: &Theme,
        (width, height): (u16, u16),
    ) -> ratatui::buffer::Buffer {
        let mut editor = editor_over(&["a.png"], &[], "");
        editor.open("a.png");
        land(&mut editor, "a.png", content);
        let around = Around {
            pictures: drawing,
            ..Around::default()
        };
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                .expect("a test backend opens");
        terminal
            .draw(|frame| {
                let area = frame.area();
                draw(frame, area, &mut editor, &around, Moment::default(), theme);
            })
            .expect("a test backend draws");
        terminal.backend().buffer().clone()
    }

    /// Where the cells of a picture are in `buffer`, told by `is`.
    fn bounds(
        buffer: &ratatui::buffer::Buffer,
        is: impl Fn(&ratatui::buffer::Cell) -> bool,
    ) -> Option<Rect> {
        let area = buffer.area;
        (area.top()..area.bottom())
            .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
            .filter(|at| buffer.cell(*at).is_some_and(&is))
            .map(|(x, y)| Rect::new(x, y, 1, 1))
            .reduce(Rect::union)
    }

    fn rows_of(buffer: &ratatui::buffer::Buffer) -> String {
        buffer
            .content
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn deep() -> Theme {
        crate::theme::cyber().at(crate::theme::Depth::TrueColour)
    }

    /// At 160 columns the tree takes 40, the gaps around the panes three, and
    /// the file pane's border and the blank beside it two either side: 113
    /// left. An image twice as wide as high fills them: 56 halves down, 28
    /// rows, of the 35 the pane has for a picture.
    #[test]
    fn an_image_open_fills_the_pane_in_halves_with_its_sizes_under_it() {
        let theme = deep();
        let frame = frame_of_image(image(1200, 600), Drawing::Halves, &theme, (160, 40));
        let shown = rows_of(&frame);

        let red = ratatui::style::Color::Rgb(200, 30, 30);
        let blue = ratatui::style::Color::Rgb(30, 30, 200);
        let picture = bounds(&frame, |cell| [red, blue].contains(&cell.fg)).expect("drawn");
        assert_eq!((picture.width, picture.height), (113, 28), "{shown}");
        let pixel = |x: u16| frame[(picture.x + x, picture.y)].fg;
        assert_eq!((pixel(0), pixel(55)), (red, red));
        assert_eq!((pixel(57), pixel(112)), (blue, blue));
        let below: String = (picture.left()..picture.right())
            .map(|x| frame[(x, picture.bottom() + 1)].symbol())
            .collect();
        assert!(
            below.trim().starts_with("PNG · 1200 × 600 pixels · "),
            "{shown}"
        );
        assert!(!shown.contains("Not text"), "{shown}");
    }

    /// 1200 by 600 pixels fill 134 cells of nine across, more than the 113
    /// the pane has: the same cells as halves take.
    #[test]
    fn an_image_open_is_drawn_in_its_own_pixels_where_the_terminal_draws_them() {
        let frame = frame_of_image(image(1200, 600), Drawing::Pixels, &deep(), (160, 40));
        let picture = bounds(&frame, picture::is_placeholder).expect("drawn");
        assert_eq!((picture.width, picture.height), (113, 28));
        assert_eq!(picture::named_in(&frame).len(), 1);
    }

    #[test]
    fn an_image_open_in_a_short_pane_keeps_its_shape_and_the_row_that_says_what_it_is() {
        for drawing in [Drawing::Halves, Drawing::Pixels] {
            let frame = frame_of_image(image(100, 1000), drawing, &deep(), (80, 12));
            let shown = rows_of(&frame);
            assert!(shown.contains("PNG · 100 × 1000 pixels · "), "{shown}");
            // Twelve rows less two of border, the head, and the row below the
            // picture with one above it: seven, fourteen halves, one across.
            let is = |cell: &ratatui::buffer::Cell| {
                picture::is_placeholder(cell) || cell.symbol() == picture::UPPER_HALF
            };
            let picture = bounds(&frame, is).expect("drawn");
            assert_eq!((picture.width, picture.height), (1, 7), "{shown}");
        }
    }

    #[test]
    fn an_image_open_in_a_pane_with_no_room_for_it_says_only_what_it_is() {
        let frame = frame_of_image(image(100, 100), Drawing::Halves, &deep(), (80, 5));
        let shown = rows_of(&frame);
        assert!(shown.contains("PNG · 100 × 100 pixels · "), "{shown}");
        assert!(!shown.contains(picture::UPPER_HALF), "{shown}");
    }

    #[test]
    fn an_image_open_in_the_sixteen_names_says_why_it_is_not_drawn() {
        let theme = crate::theme::cyber().at(crate::theme::Depth::Sixteen);
        let frame = frame_of_image(image(100, 100), Drawing::Halves, &theme, (120, 30));
        let shown = rows_of(&frame);
        assert!(shown.contains("PNG · 100 × 100 pixels · "), "{shown}");
        assert!(shown.contains("not drawn in sixteen colours"), "{shown}");
        assert!(!shown.contains(picture::UPPER_HALF), "{shown}");
    }

    /// Neither a cursor nor a key that edits or searches lines means anything
    /// over a file that has none.
    #[test]
    fn the_foot_of_a_file_that_is_not_text_names_no_line_and_no_key_for_one() {
        for content in [image(4, 4), Content::Binary { bytes: 4 }] {
            let mut editor = editor_over(&["a.png"], &[], "");
            editor.open("a.png");
            land(&mut editor, "a.png", content);
            let foot = text_of(&foot(
                &editor,
                &Around::default(),
                80,
                &crate::theme::cyber(),
            ));
            assert_eq!(foot, " VIEW · follow off · Tab tree · ^W close · ^P open ");
        }
    }

    #[test]
    fn a_frame_says_where_the_sessions_changes_are_not_located() {
        use niobe_core::diff::Hunk;
        use niobe_core::event::{ChangeScope, Event};

        let changed = |hunks: Vec<Hunk>| {
            niobe_core::SessionState::replay(&[Event::FileChange {
                path: "a.txt".to_owned(),
                added: Some(1),
                removed: Some(0),
                hunks,
                scope: ChangeScope::Project,
            }])
        };
        let unsaid = changed(Vec::new());
        let unheld = changed(vec![Hunk::created("x\n").expect("one line")]);
        for (session, said) in [
            (unsaid, "a.txt · 1 line · changes not located"),
            (unheld, "a.txt · 1 line · some changes not located"),
        ] {
            let mut editor = editor_over(&["a.txt"], &["a.txt"], "y\n");
            let marks =
                super::super::Marks::build([], session.files(), &["a.txt"], |_| String::new());
            editor.mark(marks, Vec::new(), 1);
            let frame = drawn_now(&mut editor);
            assert!(frame.contains(said), "{said}:\n{frame}");
        }
    }

    #[test]
    fn a_click_and_the_wheel_land_on_what_the_frame_drew_under_them() {
        let held: String = (1..=50).map(|n| format!("line {n}\n")).collect();
        let mut editor = editor_over(
            &["src/a.rs", "src/b.rs", "c.rs"],
            &["c.rs", "src/a.rs"],
            &held,
        );
        let _ = drawn_now(&mut editor);
        let tree = editor.drawn.tree.expect("the tree was drawn");
        let (text, gutter) = editor.drawn.text.expect("the text was drawn");
        let (tabs, names) = editor.drawn.tabs.clone().expect("the tabs were drawn");

        // Rows: src/, src/a.rs, src/b.rs, c.rs.
        editor.click(tree.x, tree.y + 3);
        assert_eq!(editor.shown().map(Buffer::path), Some("c.rs"));
        let _ = drawn_now(&mut editor);

        editor.click(tabs.x + names[1].start, tabs.y);
        assert_eq!(editor.shown().map(Buffer::path), Some("src/a.rs"));
        let _ = drawn_now(&mut editor);

        // The gutter is the mark's cell, two digits and a space.
        assert_eq!(gutter, 4);
        editor.click(text.x + gutter + 2, text.y + 2);
        assert_eq!(editor.shown().map(Buffer::cursor), Some((2, 2)));
        editor.click(text.x + 1, text.y + 1);
        assert_eq!(
            editor.shown().map(Buffer::cursor),
            Some((1, 0)),
            "a click in the gutter is the line's start"
        );

        editor.wheel(text.x + 5, text.y + 5, true, 3);
        assert_eq!(editor.shown().map(|buffer| buffer.view().0), Some(3));
        editor.wheel(tree.x, tree.y, true, 3);
        assert_eq!(editor.tree_view().1, 3, "the tree's last row at its top");
    }

    #[test]
    fn a_click_with_quick_open_up_closes_it_outside_its_box_and_opens_nothing_under_it() {
        let mut editor = editor_over(&["a.rs", "b.rs"], &["a.rs"], "one\n");
        editor.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        let _ = drawn_now(&mut editor);
        let quick = editor.drawn.quick.expect("quick open was drawn");
        let tree = editor.drawn.tree.expect("the tree was drawn");
        editor.click(quick.x + 3, quick.y + 1);
        assert!(editor.quick().is_some(), "a click in its box keeps it up");

        assert!(!quick.contains((tree.x, tree.y + 1).into()));
        editor.click(tree.x, tree.y + 1);
        assert!(editor.quick().is_none());
        assert_eq!(
            editor.shown().map(Buffer::path),
            Some("a.rs"),
            "the row under the click was not opened"
        );
        editor.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        editor.wheel(tree.x, tree.y, true, 3);
        assert_eq!(
            editor.tree_view().1,
            0,
            "the wheel does not scroll under it"
        );
    }

    #[test]
    fn a_control_in_a_name_a_query_or_a_reason_is_shown_wherever_it_is_drawn() {
        let named = "a\u{1b}b.rs";
        let mut editor = editor_over(&[named, "c.rs"], &[named], "one\n");
        let frame = drawn_now(&mut editor);
        assert!(!frame.contains('\u{1b}'), "{frame}");
        assert!(
            frame.contains("a\u{241b}b.rs"),
            "the tab and the head:\n{frame}"
        );
        assert!(
            frame.matches("a\u{241b}b.rs").count() >= 3,
            "the tree, the tab and the head:\n{frame}"
        );

        editor.on_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        editor.on_paste("x\u{7}y");
        let frame = drawn_now(&mut editor);
        assert!(
            frame.contains("Find: x\u{2407}y"),
            "the find foot:\n{frame}"
        );
        editor.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        editor.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        editor.on_paste("\u{1b}");
        let frame = drawn_now(&mut editor);
        assert!(frame.contains("› \u{241b}"), "the query:\n{frame}");
        assert!(frame.contains("a\u{241b}b.rs"), "a row:\n{frame}");
        editor.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        editor.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        editor.on_paste(":1");
        let frame = drawn_now(&mut editor);
        assert!(frame.contains("Go to line 1 of a\u{241b}b.rs"), "{frame}");

        assert_eq!(
            not_shown(Some(&Content::Unreadable("no\u{1b}[2J".to_owned()))),
            "Not read: no\u{241b}[2J"
        );
    }

    #[test]
    fn a_frame_drawn_again_at_the_same_line_highlights_it_the_same_reading_nothing_above() {
        let mut held = String::from("/*\n");
        for n in 0..600 {
            held.push_str(&format!("let x{n} = {n};\n"));
        }
        held.push_str("*/\n");
        let mut buffer = super::super::Buffer::reading("a.rs");
        buffer.content = Some(Content::of("a.rs", held.into_bytes()));
        buffer.top = 300;
        let row = |buffer: &mut Buffer| {
            let mut highlighter = catch_up(buffer).expect("Rust is highlighted");
            let line = buffer.lines()[300].clone();
            highlighter.line(&shown(&line))
        };
        let first = row(&mut buffer);
        assert_eq!(buffer.lexed_above(), 300 - crate::files::CHECKPOINT);
        let second = row(&mut buffer);
        assert_eq!(second, first);
        assert_eq!(buffer.lexed_above(), 0, "resumed where the last frame was");

        buffer.top = 310;
        let _ = row(&mut buffer);
        assert_eq!(
            buffer.lexed_above(),
            10,
            "from the last frame's line, not the checkpoint"
        );
        let _ = buffer.landed(Content::of("a.rs", b"fn a() {}\n".to_vec()), None, None);
        assert_eq!(
            buffer.lexed, None,
            "a file read again is highlighted afresh"
        );
    }
}
