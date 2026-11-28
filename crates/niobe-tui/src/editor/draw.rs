// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The Editor drawn: the tree of files on the left, as wide as the Session
//! view's stack of panes, and the file open on the right, the files open
//! named along its top edge and a row under it saying what the one shown is.
//!
//! Only the rows on screen are laid out. A file's highlighting starts at the
//! checkpoint nearest above the first row on screen ([`crate::files`]), so a
//! frame of a file of any length reads at most a few hundred lines it does
//! not draw. A line is cut at the pane's edge rather than wrapped, as a code
//! editor shows it, and scrolls sideways with the cursor.

use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};

use super::{Buffer, Drawn, Editor, Matcher, Side, quick};
use crate::files::{Content, SHOWN_LINE_BYTES, shown};
use crate::syntax::paint;
use crate::text;
use crate::theme::Theme;
use crate::tree::Node;
use crate::ui::{
    Border, DESKTOP_MARGIN, WIDE_COLUMNS, draw_scrollbar, frame_of, pane, stack_columns,
};

/// Rows of the file pane above the text: what the file shown is.
const HEAD_ROWS: u16 = 1;

/// Draws the Editor into `area`, the body between the menu row and the
/// F-key bar. `waiting` says a question waits in the Session view, which the
/// file pane's foot says, since the question itself is not on screen here.
pub(crate) fn draw(
    frame: &mut Frame,
    area: Rect,
    editor: &mut Editor,
    waiting: bool,
    theme: &Theme,
) {
    let panes = area.inner(Margin::new(DESKTOP_MARGIN, 0));
    let mut drawn = Drawn::default();
    if area.width >= WIDE_COLUMNS {
        let [left, right] = Layout::horizontal([
            Constraint::Length(stack_columns(area.width)),
            Constraint::Fill(1),
        ])
        .spacing(DESKTOP_MARGIN)
        .areas(panes);
        drawn.tree = draw_tree(frame, left, editor, theme);
        (drawn.tabs, drawn.text) = draw_file(frame, right, editor, waiting, theme);
    } else {
        match editor.side() {
            Side::Tree => drawn.tree = draw_tree(frame, panes, editor, theme),
            Side::Buffer => {
                (drawn.tabs, drawn.text) = draw_file(frame, panes, editor, waiting, theme);
            }
        }
    }
    draw_quick(frame, panes, editor, theme);
    editor.drew(drawn);
}

/// The tree of files, and where its rows were drawn.
fn draw_tree(frame: &mut Frame, area: Rect, editor: &mut Editor, theme: &Theme) -> Option<Rect> {
    let border = Border::of(editor.side() == Side::Tree, theme);
    let block = pane("Files", border, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return None;
    }
    if editor.files().is_empty() {
        let note = Line::styled("No files are listed here", Style::new().fg(theme.dim));
        frame.render_widget(Paragraph::new(note), inner);
        return Some(inner);
    }
    let height = usize::from(inner.height);
    editor.fit_tree(height);
    let (cursor, top) = editor.tree_view();
    let rows = editor.rows();
    let count = rows.len();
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
/// indented by how deep it hangs, and marked where the working tree changed
/// it or, for a folded directory, something under it.
fn tree_row(
    editor: &Editor,
    node: &Node,
    width: usize,
    cursor: bool,
    focused: bool,
    theme: &Theme,
) -> Line<'static> {
    let (indent, glyph, name, style, changed) = match node {
        Node::Dir(dir) => {
            let open = editor.is_unfolded(&dir.path);
            let changed = !open && editor.changes_under(&dir.path);
            let glyph = if open { "▾ " } else { "▸ " };
            (
                dir.depth,
                glyph,
                dir.name.as_str(),
                Style::new().fg(theme.fg).bold(),
                changed,
            )
        }
        Node::File { at, depth, under } => {
            let path = editor.files().get(*at).map_or("", String::as_str);
            let name = path.get(*under..).unwrap_or(path);
            (
                *depth,
                "  ",
                name,
                Style::new().fg(theme.fg),
                editor.is_changed(path),
            )
        }
    };
    let mark = if changed { " ●" } else { "" };
    let lead = format!("{}{glyph}", "  ".repeat(indent));
    let room = width.saturating_sub(text::width(&lead) + text::width(mark));
    let name = text::truncate(&text::controls_shown(name), room);
    let name_style = match (cursor, focused) {
        (true, true) => style.add_modifier(Modifier::REVERSED),
        (true, false) => style.add_modifier(Modifier::UNDERLINED),
        (false, _) => style,
    };
    let fill = room.saturating_sub(text::width(&name));
    Line::from(vec![
        Span::styled(lead, Style::new().fg(theme.dim)),
        Span::styled(name, name_style),
        Span::raw(" ".repeat(fill)),
        Span::styled(mark, Style::new().fg(theme.hot)),
    ])
}

/// Where the names of the files open were drawn, and the columns each took.
type Tabs = Option<(Rect, Vec<(u16, u16)>)>;

/// The file pane: the files open, what the one shown is, its text, and at
/// its foot where the cursor is and the keys that matter. Returns where the
/// row of files and the text were drawn.
fn draw_file(
    frame: &mut Frame,
    area: Rect,
    editor: &mut Editor,
    waiting: bool,
    theme: &Theme,
) -> (Tabs, Option<(Rect, u16)>) {
    let focused = editor.side() == Side::Buffer;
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
    let block = frame_of(border, theme)
        .title_top(names)
        .title_bottom(foot(editor, waiting, theme));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height <= HEAD_ROWS || inner.width == 0 {
        return (None, None);
    }
    let [head_row, body] =
        Layout::vertical([Constraint::Length(HEAD_ROWS), Constraint::Fill(1)]).areas(inner);

    let changed = editor
        .shown()
        .is_some_and(|buffer| editor.is_changed(buffer.path()));
    let find = editor.find().map(|find| find.query().to_owned());
    let Some(buffer) = editor.shown_mut() else {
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
    frame.render_widget(Paragraph::new(head(buffer, changed, theme)), head_row);
    let Some(Content::Text(_)) = buffer.content() else {
        let said = Line::styled(not_shown(buffer.content()), Style::new().fg(theme.dim));
        frame.render_widget(Paragraph::new(said), body);
        return (Some((tabs_row, tabs)), None);
    };
    let gutter = draw_text(frame, body, buffer, find.as_deref(), focused, theme);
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
/// the accent — or the pane's name where none is — and the columns each name
/// takes, from the first a name can be drawn in; a name with no room takes
/// none. Where they do not all fit, the first are left off until the one
/// shown does.
fn tabs_line(width: u16, editor: &Editor, theme: &Theme) -> (Line<'static>, Vec<(u16, u16)>) {
    let (buffers, current) = editor.buffers();
    if buffers.is_empty() {
        return (
            Line::styled(" Editor ", Style::new().fg(theme.title).bold()),
            Vec::new(),
        );
    }
    let names: Vec<String> = buffers
        .iter()
        .map(|buffer| format!(" {} ", text::controls_shown(file_name(buffer.path()))))
        .collect();
    let room = usize::from(width);
    let mut first = 0;
    while first < current
        && names
            .get(first..=current)
            .unwrap_or_default()
            .iter()
            .map(|name| text::width(name))
            .sum::<usize>()
            > room
    {
        first += 1;
    }
    let mut spans = Vec::new();
    let mut columns = vec![(0, 0); names.len()];
    let mut at = 0usize;
    for (index, name) in names.iter().enumerate().skip(first) {
        let width = text::width(name);
        if at + width > room {
            break;
        }
        let style = match index == current {
            true => Style::new().fg(theme.hot).bold(),
            false => Style::new().fg(theme.title),
        };
        spans.push(Span::styled(name.clone(), style));
        if let Some(slot) = columns.get_mut(index) {
            *slot = (
                u16::try_from(at).unwrap_or(u16::MAX),
                u16::try_from(width).unwrap_or(u16::MAX),
            );
        }
        at += width;
    }
    (Line::from(spans), columns)
}

/// What the file shown is: its path, its language, how long it is, how its
/// lines end and whether the working tree changed it.
fn head(buffer: &Buffer, changed: bool, theme: &Theme) -> Line<'static> {
    let mut said = vec![text::controls_shown(buffer.path()).into_owned()];
    if let Some(Content::Text(text)) = buffer.content() {
        if let Some(language) = text.language() {
            said.push(language.name().to_owned());
        }
        let count = text.lines().len();
        said.push(match count {
            1 => "1 line".to_owned(),
            count => format!("{count} lines"),
        });
        if text.crlf() {
            said.push("CRLF".to_owned());
        }
    }
    if changed {
        said.push("changed".to_owned());
    }
    Line::styled(said.join(" · "), Style::new().fg(theme.dim))
}

/// Why a file that is open shows no text.
fn not_shown(content: Option<&Content>) -> String {
    match content {
        None => "Reading…".to_owned(),
        Some(Content::Binary { bytes }) => format!("Not text: {} — not shown", size(*bytes)),
        Some(Content::TooLarge { bytes, limit }) => format!(
            "{} — larger than the {} the Editor opens",
            size(*bytes),
            size(*limit)
        ),
        Some(Content::Unreadable(why)) => format!("Not read: {}", text::controls_shown(why)),
        Some(Content::Text(_)) => String::new(),
    }
}

/// A size in bytes, in the unit that reads best.
fn size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    match bytes {
        bytes if bytes >= MIB => format!("{:.1} MiB", bytes as f64 / MIB as f64),
        bytes if bytes >= KIB => format!("{:.1} KiB", bytes as f64 / KIB as f64),
        1 => "1 byte".to_owned(),
        bytes => format!("{bytes} bytes"),
    }
}

/// The file's lines on screen, each after its number, highlighted in its
/// language, the cursor's glyph and the search's matches marked. Returns how
/// wide the numbers were.
fn draw_text(
    frame: &mut Frame,
    area: Rect,
    buffer: &mut Buffer,
    find: Option<&str>,
    focused: bool,
    theme: &Theme,
) -> u16 {
    let digits = buffer.lines().len().max(1).to_string().len();
    let gutter = digits + 1;
    let rows = usize::from(area.height);
    let room = usize::from(area.width).saturating_sub(gutter).max(1);
    if buffer.follow_cursor {
        follow(buffer, rows, room);
    }
    let buffer: &Buffer = buffer;
    let Some(Content::Text(file)) = buffer.content() else {
        return 0;
    };
    let lines = file.lines();
    let (top, left) = (buffer.top, buffer.left);
    let matcher = find.filter(|query| !query.is_empty()).map(Matcher::new);

    let mut highlighter = file.highlighter_near(top).map(|(mut highlighter, from)| {
        for line in lines.get(from..top).unwrap_or_default() {
            let _ = highlighter.line(&shown(line));
        }
        highlighter
    });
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
            let number_style = match at == buffer.line {
                true => Style::new().fg(theme.fg).bold(),
                false => Style::new().fg(theme.dim),
            };
            let mut spans = vec![Span::styled(format!("{:>digits$} ", at + 1), number_style)];
            let (from, to, pad) = cells(&shown, left, room);
            spans.push(Span::raw(" ".repeat(pad)));
            let piece = shown.get(from..to).unwrap_or_default();
            let mut marks: Vec<(Range<usize>, Style)> = matcher
                .as_ref()
                .map(|matcher| matcher.ranges(&shown))
                .unwrap_or_default()
                .into_iter()
                .map(|range| (range, Style::new().bg(theme.cursor_bg).fg(theme.cursor_fg)))
                .collect();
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

/// Moves the view so the cursor is on screen, in a view `rows` high and
/// `room` cells wide.
fn follow(buffer: &mut Buffer, rows: usize, room: usize) {
    let rows = rows.max(1);
    if buffer.line < buffer.top {
        buffer.top = buffer.line;
    } else if buffer.line >= buffer.top + rows {
        buffer.top = buffer.line + 1 - rows;
    }
    if buffer.column < buffer.left {
        buffer.left = buffer.column;
    } else if buffer.column >= buffer.left + room {
        buffer.left = buffer.column + 1 - room;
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

/// What the file pane's foot says: the search while it is up, and otherwise
/// where the cursor is and the keys that matter, after a word that a
/// question waits where one does.
fn foot(editor: &Editor, waiting: bool, theme: &Theme) -> Line<'static> {
    let dim = Style::new().fg(theme.dim);
    let mut spans = Vec::new();
    if waiting {
        spans.push(Span::styled(
            " a question waits — F2 ",
            Style::new().fg(theme.warn).bold(),
        ));
    }
    if let Some(find) = editor.find() {
        spans.push(Span::styled(
            format!(" Find: {}▏", text::controls_shown(find.query())),
            Style::new().fg(theme.fg),
        ));
        if find.missed() {
            spans.push(Span::styled(" not found", Style::new().fg(theme.del)));
        }
        spans.push(Span::styled(" · Enter next · ↑ back · Esc close ", dim));
        return Line::from(spans);
    }
    if let Some(buffer) = editor.shown() {
        let (line, column) = buffer.cursor();
        spans.push(Span::styled(
            format!(" Ln {}, Col {} ", line + 1, column + 1),
            Style::new().fg(theme.fg),
        ));
    }
    spans.push(Span::styled("· ^P open · ^F find · Tab tree ", dim));
    Line::from(spans)
}

/// Quick open, over the panes while it is up: what was typed, and the files
/// it matches, the one under the cursor marked.
fn draw_quick(frame: &mut Frame, area: Rect, editor: &Editor, theme: &Theme) {
    let Some(open) = editor.quick() else {
        return;
    };
    let width = area.width.saturating_sub(4).min(90);
    let height = area.height.saturating_sub(2).min(18);
    if width < 10 || height < 3 {
        return;
    }
    let at = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + 1,
        width,
        height,
    };
    let block = Block::bordered()
        .border_type(BorderType::Plain)
        .border_style(Style::new().fg(theme.dialog_frame))
        .style(Style::new().bg(theme.dialog_bg).fg(theme.dialog_fg))
        .title_top(
            Line::styled(" Open file ", Style::new().fg(theme.dialog_title).bold()).centered(),
        );
    let inner = block.inner(at);
    frame.render_widget(Clear, at);
    frame.render_widget(block, at);
    let room = usize::from(inner.width);
    let mut lines = vec![Line::from(vec![
        Span::styled("› ", Style::new().fg(theme.dialog_dim)),
        Span::raw(format!("{}▏", text::controls_shown(open.query()))),
    ])];
    match quick::asked(open.query()) {
        quick::Asked::Line(Some(line)) => lines.push(Line::styled(
            match editor.shown() {
                Some(buffer) => format!("Go to line {line} of {}", file_name(buffer.path())),
                None => "No file is open to go to a line in".to_owned(),
            },
            Style::new().fg(theme.dialog_dim),
        )),
        quick::Asked::Line(None) => lines.push(Line::styled(
            "A line number after the colon",
            Style::new().fg(theme.dialog_dim),
        )),
        quick::Asked::Path(_) if open.shown().is_empty() => lines.push(Line::styled(
            "No file matches",
            Style::new().fg(theme.dialog_dim),
        )),
        quick::Asked::Path(_) => {
            let rows = usize::from(inner.height).saturating_sub(1);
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
    frame.render_widget(Paragraph::new(lines), inner);
}

/// A path's last component.
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
