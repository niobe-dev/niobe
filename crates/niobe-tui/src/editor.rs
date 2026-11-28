// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The Editor view: the repository's files in a tree, and the files opened
//! from it beside the tree, highlighted.
//!
//! The tree is every file the repository lists — tracked, staged, or new and
//! not ignored — as the session's read of the repository hands it in, each
//! directory folded until it is opened, and a file the working tree has
//! changed marked. A file opened from it, or by a few letters of its path
//! with Ctrl+P, is asked of [`crate::files::Files`] and arrives on a later
//! tick; until it does its buffer says it is being read.
//!
//! Files are read, not written: the cursor moves through a file, Ctrl+F
//! finds in it and `:` with a number in quick open goes to a line, and no key
//! changes what it holds.
//!
//! What the keys and the mouse do is here; [`draw`] draws it, and says where
//! it drew each part, so that a click lands on what the operator sees.

mod draw;
pub(crate) mod quick;

use std::collections::{BTreeSet, HashSet};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use crate::app::WorkingFile;
use crate::files::{Content, Opened};
use crate::text;
use crate::tree::{Node, Tree};

pub(crate) use draw::draw;

/// The keys the Editor answers to, as the shortcuts sheet lists them.
pub(crate) const KEYS: [(&str, &str); 10] = [
    ("Tab", "move the keyboard between the tree and the file"),
    ("↑↓ PgUp PgDn", "move through the tree or the file"),
    ("Enter →", "in the tree, open a directory or a file"),
    ("←", "in the tree, fold a directory, or go up to it"),
    (
        "Ctrl+P",
        "open a file by a few letters of its path; :42 goes to line 42",
    ),
    (
        "Ctrl+F",
        "find in the file; Enter the next, ↑ the one before",
    ),
    ("Alt+← Alt+→", "the file opened before or after this one"),
    ("Ctrl+W", "close the file"),
    (
        "Home End",
        "the start or end of the line; with Ctrl, of the file",
    ),
    ("click", "open what is under it; the wheel scrolls it"),
];

/// Which side of the Editor has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Side {
    /// The tree of files.
    #[default]
    Tree,
    /// The file open beside it.
    Buffer,
}

/// The Editor's state: the tree, the files open and where each is read.
#[derive(Debug, Default)]
pub(crate) struct Editor {
    files: Vec<String>,
    /// Each of `files` lowercased, which quick open matches what is typed
    /// against.
    lowered: Vec<String>,
    changed: HashSet<String>,
    tree: Tree,
    unfolded: BTreeSet<String>,
    tree_cursor: usize,
    tree_top: usize,
    side: Side,
    buffers: Vec<Buffer>,
    current: usize,
    asked: Vec<String>,
    quick: Option<Quick>,
    find: Option<Find>,
    drawn: Drawn,
    /// Which change to the repository's list it was last handed, as the
    /// shell counts them.
    listed: Option<u64>,
}

/// A file open in the Editor, and where it is being read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Buffer {
    path: String,
    content: Option<Content>,
    line: usize,
    column: usize,
    top: usize,
    left: usize,
    follow_cursor: bool,
}

impl Buffer {
    fn reading(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            content: None,
            line: 0,
            column: 0,
            top: 0,
            left: 0,
            follow_cursor: true,
        }
    }

    /// Its path in the repository.
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    /// What it holds, or `None` while it is still being read.
    pub(crate) fn content(&self) -> Option<&Content> {
        self.content.as_ref()
    }

    /// Its lines, where it is text.
    fn lines(&self) -> &[String] {
        match &self.content {
            Some(Content::Text(text)) => text.lines(),
            Some(Content::Binary { .. } | Content::TooLarge { .. } | Content::Unreadable(_))
            | None => &[],
        }
    }

    /// The line the cursor is on, counted from 0, and its column in cells.
    pub(crate) fn cursor(&self) -> (usize, usize) {
        (self.line, self.column)
    }

    /// The first line on screen, and the first column.
    pub(crate) fn view(&self) -> (usize, usize) {
        (self.top, self.left)
    }
}

/// Quick open, while it is up.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Quick {
    query: String,
    shown: Vec<usize>,
    cursor: usize,
}

impl Quick {
    /// What was typed.
    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    /// The places in the repository's list of the paths shown, best first.
    pub(crate) fn shown(&self) -> &[usize] {
        &self.shown
    }

    /// Which of them the cursor is on.
    pub(crate) fn cursor(&self) -> usize {
        self.cursor
    }
}

/// A search in the file open, while it is up.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Find {
    query: String,
    /// Whether the last search found nothing.
    missed: bool,
}

impl Find {
    /// What was typed.
    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    /// Whether the query is in the file nowhere.
    pub(crate) fn missed(&self) -> bool {
        self.missed
    }
}

/// Where the last frame drew the Editor's parts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Drawn {
    /// The tree's rows.
    tree: Option<Rect>,
    /// The row of open files, and the columns each one's name takes on it.
    tabs: Option<(Rect, Vec<(u16, u16)>)>,
    /// The file's text, and the columns its line numbers take at its left.
    text: Option<(Rect, u16)>,
}

impl Editor {
    /// Hands it what the repository lists now: every file, and the working
    /// tree's changes, as the shell's `listing`th change to them left them.
    /// The tree is built again only where the list of files changed, and
    /// keeps its cursor on the row it was on.
    pub(crate) fn list(&mut self, files: &[String], working: &[WorkingFile], listing: u64) {
        self.listed = Some(listing);
        self.changed = working.iter().map(|file| file.path.clone()).collect();
        if self.files == files {
            return;
        }
        let under = self.row_path();
        self.files = files.to_vec();
        self.lowered = files.iter().map(|path| quick::lowered(path)).collect();
        self.tree = Tree::of(&self.files);
        self.tree_cursor = under
            .and_then(|path| self.row_of(&path))
            .unwrap_or(0)
            .min(self.rows().len().saturating_sub(1));
    }

    /// Which change to the repository's list it was last handed.
    pub(crate) fn listed(&self) -> Option<u64> {
        self.listed
    }

    /// Every file the repository lists.
    pub(crate) fn files(&self) -> &[String] {
        &self.files
    }

    /// Whether the working tree has changed the file at `path`.
    pub(crate) fn is_changed(&self, path: &str) -> bool {
        self.changed.contains(path)
    }

    /// Whether the working tree has changed a file under the directory
    /// `dir`, its path slash-ended.
    pub(crate) fn changes_under(&self, dir: &str) -> bool {
        self.changed.iter().any(|path| path.starts_with(dir))
    }

    /// The tree's rows as they stand, each directory not opened folded.
    pub(crate) fn rows(&self) -> Vec<&Node> {
        self.tree.visible(|dir| !self.unfolded.contains(dir))
    }

    /// Whether the directory at `dir` is open.
    pub(crate) fn is_unfolded(&self, dir: &str) -> bool {
        self.unfolded.contains(dir)
    }

    /// The row the tree's cursor is on, and the first row on screen.
    pub(crate) fn tree_view(&self) -> (usize, usize) {
        (self.tree_cursor, self.tree_top)
    }

    /// Which side has the keyboard.
    pub(crate) fn side(&self) -> Side {
        self.side
    }

    /// Every file open, in the order they were opened, and which one is shown.
    pub(crate) fn buffers(&self) -> (&[Buffer], usize) {
        (&self.buffers, self.current)
    }

    /// Quick open, where it is up.
    pub(crate) fn quick(&self) -> Option<&Quick> {
        self.quick.as_ref()
    }

    /// The search in the file, where it is up.
    pub(crate) fn find(&self) -> Option<&Find> {
        self.find.as_ref()
    }

    /// The files the operator opened since this was last asked, for the loop
    /// to ask the reader for.
    pub(crate) fn take_asked(&mut self) -> Vec<String> {
        std::mem::take(&mut self.asked)
    }

    /// Hands in a file that was read. One no buffer waits on any more — it
    /// was closed while it was read — is dropped.
    pub(crate) fn opened(&mut self, opened: Opened) {
        if let Some(buffer) = self
            .buffers
            .iter_mut()
            .find(|buffer| buffer.path == opened.path)
        {
            buffer.content = Some(opened.content);
            buffer.line = buffer.line.min(buffer.lines().len().saturating_sub(1));
        }
    }

    /// Opens the file at `path`, or shows it where it is open already, and
    /// gives it the keyboard.
    pub(crate) fn open(&mut self, path: &str) {
        match self.buffers.iter().position(|buffer| buffer.path == path) {
            Some(at) => self.current = at,
            None => {
                self.buffers.push(Buffer::reading(path));
                self.current = self.buffers.len() - 1;
                self.asked.push(path.to_owned());
            }
        }
        self.side = Side::Buffer;
        self.reveal(path);
    }

    /// One key. Returns whether the Editor took it: a key it passes is the
    /// shell's, as Esc with nothing open is.
    pub(crate) fn on_key(&mut self, key: KeyEvent) -> bool {
        if self.quick.is_some() {
            return self.on_quick_key(key);
        }
        if self.find.is_some() && self.on_find_key(key) {
            return true;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Char('p'), KeyModifiers::CONTROL) => self.open_quick(),
            (KeyCode::Char('f'), KeyModifiers::CONTROL) if self.shown().is_some() => {
                self.side = Side::Buffer;
                self.find = Some(Find::default());
            }
            (KeyCode::Char('w'), KeyModifiers::CONTROL) => self.close_current(),
            (KeyCode::Left, KeyModifiers::ALT) => self.step_buffer(false),
            (KeyCode::Right, KeyModifiers::ALT) => self.step_buffer(true),
            (KeyCode::Tab, KeyModifiers::NONE) => self.switch_side(),
            _ => {
                return match self.side {
                    Side::Tree => self.on_tree_key(key),
                    Side::Buffer => self.on_buffer_key(key),
                };
            }
        }
        true
    }

    /// Text pasted while the Editor is on screen, which goes to whatever is
    /// being typed into: quick open, or the search. Returns whether either
    /// took it.
    pub(crate) fn on_paste(&mut self, pasted: &str) -> bool {
        let line = pasted.lines().next().unwrap_or_default();
        if let Some(quick) = self.quick.as_mut() {
            quick.query.push_str(line);
            self.refilter();
            return true;
        }
        if self.find.is_some() {
            if let Some(find) = self.find.as_mut() {
                find.query.push_str(line);
            }
            self.search(true, false);
            return true;
        }
        false
    }

    /// A notch of the wheel at a place on the screen, `down` or up: the tree
    /// or the file under the pointer scrolls, and the cursor stays where it
    /// is.
    pub(crate) fn wheel(&mut self, column: u16, row: u16, down: bool, lines: usize) {
        let at = (column, row).into();
        if self.drawn.tree.is_some_and(|area| area.contains(at)) {
            let most = self.rows().len().saturating_sub(1);
            self.tree_top = step(self.tree_top, down, lines).min(most);
        } else if self.drawn.text.is_some_and(|(area, _)| area.contains(at))
            && let Some(buffer) = self.buffers.get_mut(self.current)
        {
            let most = buffer.lines().len().saturating_sub(1);
            buffer.top = step(buffer.top, down, lines).min(most);
            buffer.follow_cursor = false;
        }
    }

    /// A click at a place on the screen: a row of the tree opens what it
    /// names, a file's name on the row of open files shows it, and a place
    /// in the text puts the cursor there.
    pub(crate) fn click(&mut self, column: u16, row: u16) {
        let at = (column, row).into();
        if let Some(area) = self.drawn.tree.filter(|area| area.contains(at)) {
            let clicked = self.tree_top + usize::from(row - area.y);
            if clicked < self.rows().len() {
                self.side = Side::Tree;
                self.tree_cursor = clicked;
                self.enter_row();
            }
            return;
        }
        if let Some((area, names)) = self
            .drawn
            .tabs
            .as_ref()
            .filter(|(area, _)| area.contains(at))
        {
            let offset = column - area.x;
            if let Some(tab) = names
                .iter()
                .position(|(start, width)| (*start..start.saturating_add(*width)).contains(&offset))
            {
                self.current = tab;
                self.side = Side::Buffer;
            }
            return;
        }
        if let Some((area, gutter)) = self.drawn.text.filter(|(area, _)| area.contains(at))
            && let Some(buffer) = self.buffers.get_mut(self.current)
        {
            let line = buffer.top + usize::from(row - area.y);
            if line < buffer.lines().len() {
                buffer.line = line;
                buffer.column = buffer.left + usize::from((column - area.x).saturating_sub(gutter));
                buffer.follow_cursor = true;
                snap_column(buffer);
            }
            self.side = Side::Buffer;
        }
    }

    /// The buffer shown, where one is open.
    pub(crate) fn shown(&self) -> Option<&Buffer> {
        self.buffers.get(self.current)
    }

    /// The buffer shown, to lay out.
    pub(crate) fn shown_mut(&mut self) -> Option<&mut Buffer> {
        self.buffers.get_mut(self.current)
    }

    /// Says where the last frame drew the Editor's parts.
    pub(crate) fn drew(&mut self, drawn: Drawn) {
        self.drawn = drawn;
    }

    /// Keeps the tree's cursor on screen in a tree `rows` rows high.
    pub(crate) fn fit_tree(&mut self, rows: usize) {
        if rows == 0 {
            return;
        }
        if self.tree_cursor < self.tree_top {
            self.tree_top = self.tree_cursor;
        } else if self.tree_cursor >= self.tree_top + rows {
            self.tree_top = self.tree_cursor + 1 - rows;
        }
    }

    fn on_tree_key(&mut self, key: KeyEvent) -> bool {
        let count = self.rows().len();
        let page = self
            .drawn
            .tree
            .map_or(10, |area| usize::from(area.height).max(1));
        let last = count.saturating_sub(1);
        match key.code {
            KeyCode::Up => self.tree_cursor = self.tree_cursor.saturating_sub(1),
            KeyCode::Down => self.tree_cursor = (self.tree_cursor + 1).min(last),
            KeyCode::PageUp => self.tree_cursor = self.tree_cursor.saturating_sub(page),
            KeyCode::PageDown => self.tree_cursor = (self.tree_cursor + page).min(last),
            KeyCode::Home => self.tree_cursor = 0,
            KeyCode::End => self.tree_cursor = last,
            KeyCode::Enter => self.enter_row(),
            KeyCode::Right => self.unfold_row(),
            KeyCode::Left => self.fold_row(),
            _ => return false,
        }
        true
    }

    fn on_buffer_key(&mut self, key: KeyEvent) -> bool {
        let page = self
            .drawn
            .text
            .map_or(20, |(area, _)| usize::from(area.height).max(1));
        let Some(buffer) = self.buffers.get_mut(self.current) else {
            return false;
        };
        let last = buffer.lines().len().saturating_sub(1);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up => buffer.line = buffer.line.saturating_sub(1),
            KeyCode::Down => buffer.line = (buffer.line + 1).min(last),
            KeyCode::PageUp => buffer.line = buffer.line.saturating_sub(page),
            KeyCode::PageDown => buffer.line = (buffer.line + page).min(last),
            KeyCode::Home if ctrl => (buffer.line, buffer.column) = (0, 0),
            KeyCode::End if ctrl => (buffer.line, buffer.column) = (last, usize::MAX),
            KeyCode::Home => buffer.column = 0,
            KeyCode::End => buffer.column = usize::MAX,
            KeyCode::Left => buffer.column = step_glyph(buffer, false),
            KeyCode::Right => buffer.column = step_glyph(buffer, true),
            _ => return false,
        }
        buffer.follow_cursor = true;
        snap_column(buffer);
        true
    }

    fn on_quick_key(&mut self, key: KeyEvent) -> bool {
        let Some(quick) = self.quick.as_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Esc => self.quick = None,
            KeyCode::Up => quick.cursor = quick.cursor.saturating_sub(1),
            KeyCode::Down => {
                quick.cursor = (quick.cursor + 1).min(quick.shown.len().saturating_sub(1));
            }
            KeyCode::Enter => self.choose_quick(),
            KeyCode::Backspace => {
                quick.query.pop();
                self.refilter();
            }
            KeyCode::Char(c) if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => {
                quick.query.push(c);
                self.refilter();
            }
            // Anything else does nothing while the list is up, rather than
            // moving the file behind it the operator is not looking at.
            _ => {}
        }
        true
    }

    /// One key while the search is up. Returns whether the search took it;
    /// a key it does not take closes it and goes on to the file, so an arrow
    /// moves the cursor from the match it was left on.
    fn on_find_key(&mut self, key: KeyEvent) -> bool {
        let Some(find) = self.find.as_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Esc => self.find = None,
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.search(false, true);
            }
            KeyCode::Enter | KeyCode::Down => self.search(true, true),
            KeyCode::Up => self.search(false, true),
            KeyCode::Backspace => {
                find.query.pop();
                self.search(true, false);
            }
            KeyCode::Char(c) if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => {
                find.query.push(c);
                self.search(true, false);
            }
            _ => {
                self.find = None;
                return false;
            }
        }
        true
    }

    fn open_quick(&mut self) {
        self.quick = Some(Quick {
            shown: quick::matching(&self.lowered, ""),
            ..Quick::default()
        });
        self.find = None;
    }

    fn refilter(&mut self) {
        let Some(quick) = self.quick.as_mut() else {
            return;
        };
        quick.shown = match quick::asked(&quick.query) {
            quick::Asked::Path(letters) => quick::matching(&self.lowered, letters),
            quick::Asked::Line(_) => Vec::new(),
        };
        quick.cursor = 0;
    }

    fn choose_quick(&mut self) {
        let Some(quick) = self.quick.take() else {
            return;
        };
        match quick::asked(&quick.query) {
            quick::Asked::Line(Some(line)) => self.go_to_line(line - 1),
            quick::Asked::Line(None) => {}
            quick::Asked::Path(_) => {
                if let Some(path) = quick
                    .shown
                    .get(quick.cursor)
                    .and_then(|at| self.files.get(*at))
                    .cloned()
                {
                    self.open(&path);
                }
            }
        }
    }

    /// Puts the cursor at the start of line `line`, counted from 0, in the
    /// file shown, or on its last line where it has fewer.
    fn go_to_line(&mut self, line: usize) {
        if let Some(buffer) = self.buffers.get_mut(self.current) {
            buffer.line = line.min(buffer.lines().len().saturating_sub(1));
            buffer.column = 0;
            buffer.follow_cursor = true;
            self.side = Side::Buffer;
        }
    }

    /// Moves the cursor to the next place the query is found, after the
    /// cursor where `onward` and before it otherwise, going round the file's
    /// end. Where `step` is false the place the cursor is on counts, so that
    /// a letter typed keeps the match it extends.
    fn search(&mut self, onward: bool, step: bool) {
        let Some(find) = self.find.as_mut() else {
            return;
        };
        let Some(buffer) = self.buffers.get_mut(self.current) else {
            return;
        };
        if find.query.is_empty() {
            find.missed = false;
            return;
        }
        let found = find_in(buffer, &find.query, onward, step);
        find.missed = found.is_none();
        if let Some((line, column)) = found {
            buffer.line = line;
            buffer.column = column;
            buffer.follow_cursor = true;
        }
    }

    fn close_current(&mut self) {
        if self.current < self.buffers.len() {
            self.buffers.remove(self.current);
        }
        self.current = self.current.min(self.buffers.len().saturating_sub(1));
        self.find = None;
        if self.buffers.is_empty() {
            self.side = Side::Tree;
        }
    }

    fn step_buffer(&mut self, onward: bool) {
        let count = self.buffers.len();
        if count == 0 {
            return;
        }
        self.current = match onward {
            true => (self.current + 1) % count,
            false => (self.current + count - 1) % count,
        };
        self.find = None;
    }

    fn switch_side(&mut self) {
        self.side = match self.side {
            Side::Tree if !self.buffers.is_empty() => Side::Buffer,
            Side::Tree | Side::Buffer => Side::Tree,
        };
    }

    /// Enter on the tree's row: a directory opens or folds, a file opens.
    fn enter_row(&mut self) {
        match self.rows().get(self.tree_cursor).copied().cloned() {
            Some(Node::Dir(dir)) => {
                if !self.unfolded.remove(&dir.path) {
                    self.unfolded.insert(dir.path);
                }
            }
            Some(Node::File { at, .. }) => {
                if let Some(path) = self.files.get(at).cloned() {
                    self.open(&path);
                }
            }
            None => {}
        }
    }

    /// → on the tree's row: a folded directory opens, an open one moves the
    /// cursor into it, a file opens.
    fn unfold_row(&mut self) {
        match self.rows().get(self.tree_cursor).copied().cloned() {
            Some(Node::Dir(dir)) if self.unfolded.contains(&dir.path) => {
                self.tree_cursor = (self.tree_cursor + 1).min(self.rows().len().saturating_sub(1));
            }
            Some(Node::Dir(dir)) => {
                self.unfolded.insert(dir.path);
            }
            Some(Node::File { .. }) => self.enter_row(),
            None => {}
        }
    }

    /// ← on the tree's row: an open directory folds, and anything else moves
    /// the cursor up to the directory it is in.
    fn fold_row(&mut self) {
        let (open, parent) = {
            let rows = self.rows();
            let Some(node) = rows.get(self.tree_cursor) else {
                return;
            };
            let (open, depth) = match node {
                Node::Dir(dir) if self.unfolded.contains(&dir.path) => (Some(dir.path.clone()), 0),
                Node::Dir(dir) => (None, dir.depth),
                Node::File { depth, .. } => (None, *depth),
            };
            let parent = rows
                .get(..self.tree_cursor)
                .unwrap_or_default()
                .iter()
                .rposition(|row| matches!(row, Node::Dir(dir) if dir.depth < depth));
            (open, parent)
        };
        match (open, parent) {
            (Some(dir), _) => {
                self.unfolded.remove(&dir);
            }
            (None, Some(parent)) => self.tree_cursor = parent,
            (None, None) => {}
        }
    }

    /// Opens every directory `path` is under, and puts the tree's cursor on
    /// its row.
    fn reveal(&mut self, path: &str) {
        let above: Vec<String> = self
            .tree
            .visible(|_| false)
            .into_iter()
            .filter_map(|node| match node {
                Node::Dir(dir) if path.starts_with(&dir.path) => Some(dir.path.clone()),
                Node::Dir(_) | Node::File { .. } => None,
            })
            .collect();
        self.unfolded.extend(above);
        if let Some(row) = self.row_of(path) {
            self.tree_cursor = row;
        }
    }

    /// The path of the row the tree's cursor is on.
    fn row_path(&self) -> Option<String> {
        match self.rows().get(self.tree_cursor)? {
            Node::Dir(dir) => Some(dir.path.clone()),
            Node::File { at, .. } => self.files.get(*at).cloned(),
        }
    }

    /// The row the file or directory at `path` is drawn on, where it is.
    fn row_of(&self, path: &str) -> Option<usize> {
        self.rows().iter().position(|node| match node {
            Node::Dir(dir) => dir.path == path,
            Node::File { at, .. } => self.files.get(*at).is_some_and(|file| file == path),
        })
    }
}

/// `at` moved `lines` down or up.
fn step(at: usize, down: bool, lines: usize) -> usize {
    match down {
        true => at.saturating_add(lines),
        false => at.saturating_sub(lines),
    }
}

/// The cells each glyph of `line` starts at as it is drawn, and how wide it
/// is there: a tab reaches the next stop, and a control character is as wide
/// as what shows it.
fn glyph_cells(line: &str) -> Vec<(usize, usize)> {
    let mut at = 0;
    text::graphemes(crate::files::laid_out(line))
        .map(|(glyph, width)| {
            let width = match glyph {
                "\t" => text::TAB_STOP - at % text::TAB_STOP,
                _ if glyph.chars().any(char::is_control) => {
                    text::width(&text::controls_shown(glyph))
                }
                _ => width,
            };
            let cell = (at, width);
            at += width;
            cell
        })
        .collect()
}

/// The column of the glyph after or before the cursor's, in the cursor's
/// line as it is drawn: past its last glyph is the end of the line.
fn step_glyph(buffer: &Buffer, onward: bool) -> usize {
    let glyphs = glyph_cells(buffer.lines().get(buffer.line).map_or("", String::as_str));
    let end = glyphs.last().map_or(0, |(at, width)| at + width);
    let column = buffer.column.min(end);
    match onward {
        true => glyphs
            .iter()
            .map(|(at, _)| *at)
            .find(|at| *at > column)
            .unwrap_or(end),
        false => glyphs
            .iter()
            .map(|(at, _)| *at)
            .rfind(|at| *at < column)
            .unwrap_or(0),
    }
}

/// Moves the cursor's column onto the start of the glyph it falls in, and
/// back to the end of its line where it is past it.
fn snap_column(buffer: &mut Buffer) {
    let glyphs = glyph_cells(buffer.lines().get(buffer.line).map_or("", String::as_str));
    let end = glyphs.last().map_or(0, |(at, width)| at + width);
    buffer.column = match buffer.column >= end {
        true => end,
        false => glyphs
            .iter()
            .map(|(at, _)| *at)
            .rfind(|at| *at <= buffer.column)
            .unwrap_or(0),
    };
}

/// Where `query` is next found in `buffer`'s lines as they are drawn, as a
/// line and the column it starts at: after the cursor where `onward`, before
/// it otherwise, round the file's end. Where `step` is false, a match at the
/// cursor is the one found. Case is ignored unless the query holds a capital.
fn find_in(buffer: &Buffer, query: &str, onward: bool, step: bool) -> Option<(usize, usize)> {
    let lines = buffer.lines();
    let count = lines.len();
    if count == 0 {
        return None;
    }
    let matcher = Matcher::new(query);
    let here = buffer.line.min(count - 1);
    let in_line = |line: usize, after: Option<usize>, before: Option<usize>| {
        let shown = crate::files::shown(lines.get(line)?);
        let starts = matcher.columns(&shown);
        match (after, before) {
            (Some(after), _) => starts.into_iter().find(|at| *at >= after),
            (None, Some(before)) => starts.into_iter().rfind(|at| *at < before),
            (None, None) => match onward {
                true => starts.into_iter().next(),
                false => starts.into_iter().last(),
            },
        }
        .map(|column| (line, column))
    };
    let from = match (onward, step) {
        (true, true) => buffer.column + 1,
        (true, false) | (false, _) => buffer.column,
    };
    let first = match onward {
        true => in_line(here, Some(from), None),
        false => in_line(here, None, Some(from.max(usize::from(!step)))),
    };
    if first.is_some() {
        return first;
    }
    (1..=count).find_map(|offset| {
        let line = match onward {
            true => (here + offset) % count,
            false => (here + count - offset % count) % count,
        };
        in_line(line, None, None)
    })
}

/// A search query, read once: what it matches, and whether case counts.
pub(crate) struct Matcher {
    query: String,
    exact: bool,
}

impl Matcher {
    /// `query`, matched ignoring case unless it holds a capital.
    pub(crate) fn new(query: &str) -> Self {
        let exact = query.chars().any(char::is_uppercase);
        Self {
            query: match exact {
                true => query.to_owned(),
                false => query.to_lowercase(),
            },
            exact,
        }
    }

    /// The byte ranges of `shown` the query matches, apart and in order.
    pub(crate) fn ranges(&self, shown: &str) -> Vec<std::ops::Range<usize>> {
        if self.query.is_empty() {
            return Vec::new();
        }
        let lowered;
        let held = match self.exact {
            true => shown,
            false => {
                lowered = shown.to_lowercase();
                // Lowercasing can change how long a character is; where it
                // did, the places found would not be places in `shown`.
                if lowered.len() != shown.len() {
                    return Vec::new();
                }
                &lowered
            }
        };
        held.match_indices(&self.query)
            .map(|(at, found)| at..at + found.len())
            .collect()
    }

    /// The columns of `shown` where the query starts.
    fn columns(&self, shown: &str) -> Vec<usize> {
        self.ranges(shown)
            .into_iter()
            .map(|range| text::width(shown.get(..range.start).unwrap_or_default()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(list: &[&str]) -> Vec<String> {
        list.iter().map(|path| (*path).to_owned()).collect()
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn typed(editor: &mut Editor, text: &str) {
        for c in text.chars() {
            assert!(editor.on_key(key(KeyCode::Char(c))), "{c} was taken");
        }
    }

    fn listed(list: &[&str]) -> Editor {
        let mut editor = Editor::default();
        editor.list(&files(list), &[], 1);
        editor
    }

    /// The tree's rows as they read: a directory by its name, a file by its
    /// path.
    fn rows(editor: &Editor) -> Vec<String> {
        editor
            .rows()
            .iter()
            .map(|node| match node {
                Node::Dir(dir) => dir.name.clone(),
                Node::File { at, .. } => editor.files[*at].clone(),
            })
            .collect()
    }

    fn read(editor: &mut Editor, path: &str, held: &str) {
        assert_eq!(editor.take_asked(), [path]);
        editor.opened(Opened {
            path: path.to_owned(),
            content: Content::of(path, held.as_bytes().to_vec()),
        });
    }

    #[test]
    fn the_tree_opens_folded_and_enter_opens_a_directory_and_then_a_file() {
        let mut editor = listed(&["src/a.rs", "src/b.rs", "README.md"]);
        assert_eq!(rows(&editor), ["src/", "README.md"]);

        assert!(editor.on_key(key(KeyCode::Enter)));
        assert_eq!(rows(&editor), ["src/", "src/a.rs", "src/b.rs", "README.md"]);

        editor.on_key(key(KeyCode::Down));
        editor.on_key(key(KeyCode::Enter));
        assert_eq!(editor.take_asked(), ["src/a.rs"]);
        assert_eq!(editor.side(), Side::Buffer);
        assert!(
            editor
                .shown()
                .is_some_and(|buffer| buffer.content().is_none())
        );
    }

    #[test]
    fn left_folds_a_directory_or_goes_up_to_it_and_right_opens_one() {
        let mut editor = listed(&["src/a.rs", "src/b.rs"]);
        editor.on_key(key(KeyCode::Right));
        assert_eq!(rows(&editor), ["src/", "src/a.rs", "src/b.rs"]);
        editor.on_key(key(KeyCode::Right));
        assert_eq!(
            editor.tree_view().0,
            1,
            "→ on an open directory goes into it"
        );
        editor.on_key(key(KeyCode::Down));
        editor.on_key(key(KeyCode::Left));
        assert_eq!(
            editor.tree_view().0,
            0,
            "← on a file goes up to its directory"
        );
        editor.on_key(key(KeyCode::Left));
        assert_eq!(rows(&editor), ["src/"]);
    }

    #[test]
    fn a_file_read_arrives_in_its_buffer_and_one_closed_meanwhile_is_dropped() {
        let mut editor = listed(&["a.rs", "b.rs"]);
        editor.open("a.rs");
        read(&mut editor, "a.rs", "fn main() {}\n");
        let lines = editor.shown().map(|buffer| buffer.lines().to_vec());
        assert_eq!(lines, Some(vec!["fn main() {}".to_owned()]));

        editor.open("b.rs");
        assert_eq!(editor.take_asked(), ["b.rs"]);
        editor.on_key(ctrl('w'));
        editor.opened(Opened {
            path: "b.rs".to_owned(),
            content: Content::Unreadable("gone".to_owned()),
        });
        assert_eq!(editor.buffers().0.len(), 1);
        assert_eq!(editor.shown().map(Buffer::path), Some("a.rs"));
    }

    #[test]
    fn a_file_open_already_is_shown_and_not_read_again() {
        let mut editor = listed(&["a.rs", "b.rs"]);
        editor.open("a.rs");
        editor.open("b.rs");
        assert_eq!(editor.take_asked(), ["a.rs", "b.rs"]);
        editor.open("a.rs");
        assert!(editor.take_asked().is_empty());
        assert_eq!(editor.buffers().1, 0);
    }

    #[test]
    fn quick_open_opens_the_best_match_and_reveals_it_in_the_tree() {
        let mut editor = listed(&["crates/tui/src/app.rs", "crates/tui/src/ui.rs", "README.md"]);
        editor.on_key(ctrl('p'));
        typed(&mut editor, "uirs");
        editor.on_key(key(KeyCode::Enter));

        assert!(editor.quick().is_none());
        assert_eq!(editor.take_asked(), ["crates/tui/src/ui.rs"]);
        let cursor = editor.tree_view().0;
        assert_eq!(rows(&editor)[cursor], "crates/tui/src/ui.rs");
    }

    #[test]
    fn a_colon_and_a_number_in_quick_open_go_to_that_line() {
        let mut editor = listed(&["a.txt"]);
        editor.open("a.txt");
        read(&mut editor, "a.txt", "1\n2\n3\n4\n");
        editor.on_key(ctrl('p'));
        typed(&mut editor, ":3");
        editor.on_key(key(KeyCode::Enter));
        assert_eq!(editor.shown().map(Buffer::cursor), Some((2, 0)));

        editor.on_key(ctrl('p'));
        typed(&mut editor, ":99");
        editor.on_key(key(KeyCode::Enter));
        assert_eq!(
            editor.shown().map(Buffer::cursor),
            Some((3, 0)),
            "past the end is the last line"
        );
    }

    #[test]
    fn find_steps_through_matches_round_the_end_and_says_when_there_are_none() {
        let mut editor = listed(&["a.txt"]);
        editor.open("a.txt");
        read(&mut editor, "a.txt", "alpha\nbeta Alpha\ngamma\nalpha\n");
        editor.on_key(ctrl('f'));
        typed(&mut editor, "alpha");
        assert_eq!(
            editor.shown().map(Buffer::cursor),
            Some((0, 0)),
            "the match under the cursor"
        );

        editor.on_key(key(KeyCode::Enter));
        assert_eq!(
            editor.shown().map(Buffer::cursor),
            Some((1, 5)),
            "case is ignored"
        );
        editor.on_key(key(KeyCode::Enter));
        assert_eq!(editor.shown().map(Buffer::cursor), Some((3, 0)));
        editor.on_key(key(KeyCode::Enter));
        assert_eq!(
            editor.shown().map(Buffer::cursor),
            Some((0, 0)),
            "round the end"
        );
        editor.on_key(key(KeyCode::Up));
        assert_eq!(
            editor.shown().map(Buffer::cursor),
            Some((3, 0)),
            "back round the start"
        );

        typed(&mut editor, "Z");
        assert!(editor.find().is_some_and(Find::missed));
        editor.on_key(key(KeyCode::Esc));
        assert!(editor.find().is_none());
    }

    #[test]
    fn a_capital_in_the_query_makes_the_search_match_case() {
        let mut editor = listed(&["a.txt"]);
        editor.open("a.txt");
        read(&mut editor, "a.txt", "alpha\nAlpha\n");
        editor.on_key(ctrl('f'));
        typed(&mut editor, "Alpha");
        assert_eq!(editor.shown().map(Buffer::cursor), Some((1, 0)));
    }

    #[test]
    fn the_cursor_moves_by_glyphs_and_stays_inside_the_line() {
        let mut editor = listed(&["a.txt"]);
        editor.open("a.txt");
        read(&mut editor, "a.txt", "\tx界y\nab\n");
        let column = |editor: &Editor| editor.shown().map(|buffer| buffer.cursor().1);
        editor.on_key(key(KeyCode::Right));
        assert_eq!(column(&editor), Some(4), "the tab is four cells");
        editor.on_key(key(KeyCode::Right));
        editor.on_key(key(KeyCode::Right));
        assert_eq!(column(&editor), Some(7), "the wide glyph is two");
        editor.on_key(key(KeyCode::End));
        assert_eq!(column(&editor), Some(8));
        editor.on_key(key(KeyCode::Down));
        assert_eq!(column(&editor), Some(2), "a shorter line ends the column");
        editor.on_key(key(KeyCode::Down));
        assert_eq!(
            editor.shown().map(Buffer::cursor),
            Some((1, 2)),
            "the last line stays"
        );
    }

    #[test]
    fn a_new_list_of_files_keeps_the_cursor_on_its_row_and_marks_the_changes() {
        let mut editor = listed(&["a.rs", "c.rs"]);
        editor.on_key(key(KeyCode::Down));
        editor.list(
            &files(&["a.rs", "b.rs", "c.rs"]),
            &[WorkingFile {
                path: "b.rs".to_owned(),
                added: Some(1),
                removed: Some(0),
                new: true,
            }],
            2,
        );
        let cursor = editor.tree_view().0;
        assert_eq!(rows(&editor)[cursor], "c.rs");
        assert!(editor.is_changed("b.rs"));
        assert!(!editor.is_changed("a.rs"));
    }

    #[test]
    fn the_cursor_stops_where_a_long_line_is_cut() {
        let mut editor = listed(&["min.js"]);
        editor.open("min.js");
        let long = "x".repeat(crate::files::SHOWN_LINE_BYTES * 4);
        read(&mut editor, "min.js", &long);
        editor.on_key(key(KeyCode::End));
        assert_eq!(
            editor.shown().map(|buffer| buffer.cursor().1),
            Some(crate::files::SHOWN_LINE_BYTES)
        );
    }

    #[test]
    fn keys_the_editor_has_no_use_for_are_passed_to_the_shell() {
        let mut editor = listed(&["a.rs"]);
        assert!(!editor.on_key(key(KeyCode::Esc)));
        assert!(!editor.on_key(key(KeyCode::Char('x'))));
        assert!(!editor.on_key(key(KeyCode::F(2))));
    }

    #[test]
    fn a_paste_goes_to_quick_open_or_the_search_and_otherwise_nowhere() {
        let mut editor = listed(&["src/app.rs"]);
        assert!(!editor.on_paste("app"));
        editor.on_key(ctrl('p'));
        assert!(editor.on_paste("app\nsecond line"));
        assert_eq!(editor.quick().map(Quick::query), Some("app"));
    }
}
