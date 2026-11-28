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
//! changes what it holds ([`buffer`]). No more than [`MOST_OPEN`] are open
//! at once.
//!
//! What the session is doing is marked on both sides, from the fold
//! ([`marks`]): a file or directory an agent is reading or changing now
//! carries that agent's tag in the tree, a file the session changed its
//! counts, a folded directory a mark for what is under it, and the lines the
//! session changed are marked beside the text where they still hold what it
//! wrote ([`marks::Marks::locate`]). The agents at work are listed
//! under the tree. A file open is read again when the session says it
//! changed it, when a shell command ends or when the repository's read shows
//! it moved, and keeps the place it is read at; the lines that came out
//! different are flashed. `f` follows the agents: the file the newest call
//! reads or changes is opened, and once a change the session made to it is
//! read — read again after the session said it, or found already in the text
//! read, as the marks held against it say — its first changed line is shown,
//! once.
//!
//! What the keys and the mouse do is here; [`draw`] draws it, and says where
//! it drew each part, so that a click lands on what the operator sees.

pub(crate) mod agents;
mod buffer;
mod draw;
pub(crate) mod marks;
pub(crate) mod quick;

use std::collections::{BTreeSet, HashMap};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use crate::app::WorkingFile;
use crate::files::Opened;
use crate::tree::{Node, Tree};
use agents::AgentRow;
use buffer::{find_in, push_capped, snap_column, step_glyph};
use marks::{Located, Marks, Under};

pub(crate) use buffer::{Buffer, FLASH, Find, Flash, Matcher};
pub(crate) use draw::{Around, Moment, draw};

/// The keys the Editor answers to, as the shortcuts sheet lists them.
pub(crate) const KEYS: [(&str, &str); 11] = [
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
    (
        "Alt+← Alt+→",
        "the file opened before or after this one; Alt+b and Alt+f too",
    ),
    ("Ctrl+W", "close the file"),
    (
        "f",
        "follow the agents: open the file the newest call works in; any other key stops",
    ),
    (
        "Home End",
        "the start or end of the line; with Ctrl, of the file",
    ),
    ("click", "open what is under it; the wheel scrolls it"),
];

/// The most files open at once: opening another closes the one opened
/// first that is not shown. Following the agents opens a file for every
/// one they move to, and the row of names along the pane's top is laid out
/// every frame.
pub(crate) const MOST_OPEN: usize = 32;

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
    /// against: made the first time quick open comes up after the list
    /// changed, not for a list nobody searches.
    lowered: Option<Vec<String>>,
    /// The working tree's entry for each file it changed, as the last list
    /// said: a file open whose entry moves is read again.
    working: HashMap<String, WorkingFile>,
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
    /// Every directory under which the working tree changed a file: what a
    /// folded directory's `●` says, worked out once for each list rather
    /// than for each row of each frame.
    changed_dirs: Under,
    /// What the session's fold says of the files, as it last stood.
    marks: Marks,
    /// The agents at work, as the fold last stood.
    agents: Vec<AgentRow>,
    /// Which state of the fold [`Editor::marks`] was built from, by
    /// [`niobe_core::SessionState::touches_revision`]; `None` where it is
    /// owed again, as it is once a file is opened whose lines it holds
    /// nothing of.
    marked: Option<u64>,
    /// Whether the Editor follows the agents.
    follow: Follow,
}

/// Whether the Editor follows the agents, and where to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Follow {
    /// It does not.
    #[default]
    Off,
    /// It does.
    On {
        /// The file it went to last, so that it goes again only once the
        /// newest call works somewhere else.
        went: Option<String>,
    },
}

/// Quick open, while it is up.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Quick {
    query: String,
    shown: Vec<usize>,
    cursor: usize,
    /// The path letters, lowercased, the paths were last matched against.
    letters: String,
    /// The places of every path those letters matched, which letters typed
    /// after them are matched among; `None` for every path.
    matched: Option<Vec<usize>>,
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

/// Where the last frame drew the Editor's parts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Drawn {
    /// The tree's rows.
    tree: Option<Rect>,
    /// The row of open files, and the columns each one's name takes on it.
    tabs: Option<(Rect, Vec<(u16, u16)>)>,
    /// The file's text, and the columns its line numbers take at its left.
    text: Option<(Rect, u16)>,
    /// Quick open's box, which takes every click while it is up.
    quick: Option<Rect>,
}

impl Editor {
    /// Hands it what the repository lists now: every file, and the working
    /// tree's changes, as the shell's `listing`th change to them left them.
    /// A file open whose entry in the working tree is not what the last list
    /// said is to be read again: something wrote it, whether or not the
    /// session did. The tree is built again only where the list of files
    /// changed, and keeps its cursor on the row it was on.
    pub(crate) fn list(&mut self, files: &[String], working: &[WorkingFile], listing: u64) {
        self.listed = Some(listing);
        let working: HashMap<String, WorkingFile> = working
            .iter()
            .map(|file| (file.path.clone(), file.clone()))
            .collect();
        for buffer in &mut self.buffers {
            if self.working.get(&buffer.path) != working.get(&buffer.path) {
                buffer.owe_reread(false);
            }
        }
        self.changed_dirs = Under::of(working.keys().map(String::as_str));
        self.working = working;
        if self.files == files {
            return;
        }
        let under = self.row_path();
        self.files = files.to_vec();
        self.lowered = None;
        self.tree = Tree::of(&self.files);
        self.tree_cursor = under.and_then(|path| self.row_of(&path)).unwrap_or(0).min(
            self.tree
                .visible_len(|dir| !self.unfolded.contains(dir))
                .saturating_sub(1),
        );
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
        self.working.contains_key(path)
    }

    /// Whether the working tree has changed a file under the directory
    /// `dir`, its path slash-ended.
    pub(crate) fn changes_under(&self, dir: &str) -> bool {
        self.changed_dirs.holds(dir)
    }

    /// Hands it what the fold says of the files and the agents at work, as
    /// the fold's `revision`th state of where its calls work left them,
    /// follows the agents where it follows them and the newest call works
    /// somewhere new, and shows a followed file at a change the session
    /// said it made once its text holds the change.
    pub(crate) fn mark(&mut self, marks: Marks, agents: Vec<AgentRow>, revision: u64) {
        let before = std::mem::replace(&mut self.marks, marks);
        for buffer in &self.buffers {
            self.marks
                .locate(&buffer.path, buffer.text_lines(), Some(&before));
        }
        self.agents = agents;
        self.marked = Some(revision);
        self.go_where_followed();
        for at in 0..self.buffers.len() {
            self.settle_change(at, false);
        }
    }

    /// Which state of the fold it was last handed, or `None` where it is
    /// owed one again.
    pub(crate) fn marked(&self) -> Option<u64> {
        self.marked
    }

    /// What the fold says of the files.
    pub(crate) fn marks(&self) -> &Marks {
        &self.marks
    }

    /// The agents at work.
    pub(crate) fn agents(&self) -> &[AgentRow] {
        &self.agents
    }

    /// The paths of the files open, which the fold's marks keep the lines of.
    pub(crate) fn open_paths(&self) -> Vec<&str> {
        self.buffers
            .iter()
            .map(|buffer| buffer.path.as_str())
            .collect()
    }

    /// Whether the Editor follows the agents.
    pub(crate) fn following(&self) -> bool {
        matches!(self.follow, Follow::On { .. })
    }

    /// `f`: follows the agents, going at once to where the newest call
    /// works, or stops following them.
    fn toggle_follow(&mut self) {
        self.follow = match self.follow {
            Follow::Off => Follow::On { went: None },
            Follow::On { .. } => Follow::Off,
        };
        self.go_where_followed();
    }

    /// Opens the file the newest call works in, where the Editor follows
    /// the agents and that is not the file it went to last.
    fn go_where_followed(&mut self) {
        let newest = self.marks.newest().map(str::to_owned);
        let Follow::On { went } = &mut self.follow else {
            return;
        };
        if *went == newest {
            return;
        }
        went.clone_from(&newest);
        if let Some(path) = newest {
            self.open(&path);
        }
    }

    /// The operator moved something themselves: the Editor stops following.
    fn unfollow(&mut self) {
        self.follow = Follow::Off;
    }

    /// A change the session said it made to the buffer at `at`, held against
    /// its text as last read: where every line the session added holds what
    /// it wrote, or the text read after the saying just `landed`, the change
    /// has been read, and a followed buffer shown is put on its first line.
    fn settle_change(&mut self, at: usize, landed: bool) {
        let followed = self.following() && at == self.current;
        let Some(buffer) = self.buffers.get_mut(at) else {
            return;
        };
        if !landed && !buffer.reread.after_change() {
            return;
        }
        let located = self.marks.located(&buffer.path);
        if !landed && !matches!(located, Located::At { whole: true, .. }) {
            return;
        }
        buffer.change_read();
        if followed && let Some(line) = first_added(located) {
            buffer.go_to(line);
        }
    }

    /// The session said it changed the file at `path`: where it is open it
    /// is read again, and shown where the change is if it is followed.
    pub(crate) fn changed(&mut self, path: &str) {
        if let Some(buffer) = self.buffer_mut(path) {
            buffer.owe_reread(true);
        }
    }

    /// Every file open may have changed: a shell command ended.
    pub(crate) fn moved_all(&mut self) {
        for buffer in &mut self.buffers {
            buffer.owe_reread(false);
        }
    }

    /// The buffer of the file at `path`, where it is open.
    fn buffer_mut(&mut self, path: &str) -> Option<&mut Buffer> {
        self.buffers.iter_mut().find(|buffer| buffer.path == path)
    }

    /// The files open to read again since this was last asked, each once
    /// however often it was said to have moved, for the loop to ask the
    /// reader for while the Editor is on screen.
    pub(crate) fn take_refreshes(&mut self) -> Vec<String> {
        self.buffers
            .iter_mut()
            .filter_map(|buffer| buffer.ask_reread().then(|| buffer.path.clone()))
            .collect()
    }

    /// The tree's rows as they stand, each directory not opened folded.
    pub(crate) fn rows(&self) -> Vec<&Node> {
        self.tree.visible(|dir| !self.unfolded.contains(dir))
    }

    /// How many rows the tree has as it stands.
    fn row_count(&self) -> usize {
        self.tree.visible_len(|dir| !self.unfolded.contains(dir))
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

    /// Hands in a file that was read, at the tick `now`. One no buffer waits
    /// on any more — it was closed while it was read — is dropped.
    /// A file read again keeps where it was read at — the cursor, the view
    /// and the search — moved back only where the file is now shorter, and
    /// flashes the lines that came out different. A followed one read after
    /// the session said it changed it is shown at the first line the
    /// session put there.
    pub(crate) fn opened(&mut self, opened: Opened, now: Option<std::time::Instant>) {
        let Some(at) = self
            .buffers
            .iter()
            .position(|buffer| buffer.path == opened.path)
        else {
            return;
        };
        let Some(buffer) = self.buffers.get_mut(at) else {
            return;
        };
        let (read_before, change) = buffer.landed(opened.content, now);
        self.marks.locate(&buffer.path, buffer.text_lines(), None);
        if change {
            self.settle_change(at, true);
        }
        let Some(buffer) = self.buffers.get_mut(at) else {
            return;
        };
        buffer.line = buffer.line.min(buffer.lines().len().saturating_sub(1));
        if read_before {
            snap_column(buffer);
        }
    }

    /// Opens the file at `path`, or shows it where it is open already, and
    /// gives it the keyboard. Past [`MOST_OPEN`], the file opened first
    /// that is not shown is closed.
    pub(crate) fn open(&mut self, path: &str) {
        match self.buffers.iter().position(|buffer| buffer.path == path) {
            Some(at) => self.current = at,
            None => {
                if self.buffers.len() >= MOST_OPEN {
                    self.close_oldest_not_shown();
                }
                self.buffers.push(Buffer::reading(path));
                self.current = self.buffers.len() - 1;
                self.asked.push(path.to_owned());
                // The fold's marks keep the lines of the files open, and
                // hold none of this one's yet.
                self.marked = None;
            }
        }
        self.side = Side::Buffer;
        self.reveal(path);
    }

    /// Closes the file opened first that is not the one shown.
    fn close_oldest_not_shown(&mut self) {
        let Some(at) = (0..self.buffers.len()).find(|at| *at != self.current) else {
            return;
        };
        self.buffers.remove(at);
        if at < self.current {
            self.current -= 1;
        }
    }

    /// One key. Returns whether the Editor took it: a key it passes is the
    /// shell's, as Esc with nothing open is.
    ///
    /// `f` follows the agents or stops; any other key it takes is the
    /// operator moving through the files themselves, which stops it.
    pub(crate) fn on_key(&mut self, key: KeyEvent) -> bool {
        let taken = self.on_own_key(key);
        if taken {
            self.unfollow();
        }
        if !taken && self.quick.is_none() && self.find.is_none() && is_follow_key(key) {
            self.toggle_follow();
            return true;
        }
        taken
    }

    /// One key, but for `f`: see [`Editor::on_key`].
    ///
    /// Alt+b and Alt+f are what Terminal.app and iTerm2's natural text
    /// editing send for Alt+← and Alt+→, and no menu opens with either.
    fn on_own_key(&mut self, key: KeyEvent) -> bool {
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
            (KeyCode::Left | KeyCode::Char('b'), KeyModifiers::ALT) => self.step_buffer(false),
            (KeyCode::Right | KeyCode::Char('f'), KeyModifiers::ALT) => self.step_buffer(true),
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
    /// being typed into: quick open, or the search — its first line, as
    /// much of it as the query holds. Returns whether either took it.
    pub(crate) fn on_paste(&mut self, pasted: &str) -> bool {
        let line = pasted.lines().next().unwrap_or_default();
        if let Some(quick) = self.quick.as_mut() {
            push_capped(&mut quick.query, line);
            self.refilter();
            return true;
        }
        if let Some(find) = self.find.as_mut() {
            find.push(line);
            self.search(true, false);
            return true;
        }
        false
    }

    /// A notch of the wheel at a place on the screen, `down` or up: the tree
    /// or the file under the pointer scrolls, and the cursor stays where it
    /// is. Quick open, while it is up, is not scrolled under.
    pub(crate) fn wheel(&mut self, column: u16, row: u16, down: bool, lines: usize) {
        self.unfollow();
        if self.quick.is_some() {
            return;
        }
        let at = (column, row).into();
        if self.drawn.tree.is_some_and(|area| area.contains(at)) {
            let most = self.row_count().saturating_sub(1);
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
    /// in the text puts the cursor there. While quick open is up, a click
    /// outside its box closes it and lands on nothing under it.
    pub(crate) fn click(&mut self, column: u16, row: u16) {
        self.unfollow();
        let at = (column, row).into();
        if self.quick.is_some() {
            if !self.drawn.quick.is_some_and(|area| area.contains(at)) {
                self.quick = None;
            }
            return;
        }
        if let Some(area) = self.drawn.tree.filter(|area| area.contains(at)) {
            let clicked = self.tree_top + usize::from(row - area.y);
            if clicked < self.row_count() {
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

    /// The buffer shown, to lay out, where the session's changes to it are
    /// and the search, where it is up.
    pub(crate) fn shown_with_marks(&mut self) -> Option<(&mut Buffer, Located<'_>, Option<&Find>)> {
        let buffer = self.buffers.get_mut(self.current)?;
        let located = self.marks.located(&buffer.path);
        Some((buffer, located, self.find.as_ref()))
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
        let count = self.row_count();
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
                push_capped(&mut quick.query, c.encode_utf8(&mut [0; 4]));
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
                find.pop();
                self.search(true, false);
            }
            KeyCode::Char(c) if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => {
                find.push(c.encode_utf8(&mut [0; 4]));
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
        self.quick = Some(Quick::default());
        self.find = None;
        self.refilter();
    }

    /// Matches the paths against what quick open holds: among those the
    /// last letters matched where the letters only grew since.
    fn refilter(&mut self) {
        let Some(quick) = self.quick.as_mut() else {
            return;
        };
        quick.cursor = 0;
        let letters = match quick::asked(&quick.query) {
            quick::Asked::Path(letters) => quick::lowered(letters),
            quick::Asked::Line(_) => {
                quick.shown = Vec::new();
                return;
            }
        };
        let files = &self.files;
        let lowered = self
            .lowered
            .get_or_insert_with(|| files.iter().map(|path| quick::lowered(path)).collect());
        let among = match letters.starts_with(quick.letters.as_str()) {
            true => quick.matched.as_deref(),
            false => None,
        };
        let matched = quick::matching(lowered, among, &letters);
        quick.shown = matched.shown;
        quick.matched = matched.all;
        quick.letters = letters;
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
            buffer.go_to(line);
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
        if find.query().is_empty() {
            find.missed = false;
            return;
        }
        let found = find_in(buffer, find.matcher(), onward, step);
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
                self.tree_cursor = (self.tree_cursor + 1).min(self.row_count().saturating_sub(1));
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
    /// its row: each directory by the path up to one of its slashes, which
    /// is how the tree names a directory, joined or not.
    fn reveal(&mut self, path: &str) {
        for (at, _) in path.match_indices('/') {
            if let Some(dir) = path.get(..=at)
                && !self.unfolded.contains(dir)
            {
                self.unfolded.insert(dir.to_owned());
            }
        }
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

/// Whether `key` is `f`, which follows the agents or stops.
fn is_follow_key(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('f') && key.modifiers == KeyModifiers::NONE
}

/// The first line, counted from 0, the session put in a file where its
/// changes are `located`, of those that still hold what it wrote.
fn first_added(located: Located<'_>) -> Option<usize> {
    let Located::At { marks, .. } = located else {
        return None;
    };
    marks
        .iter()
        .find_map(niobe_core::diff::Mark::added)
        .and_then(|lines| usize::try_from(lines.start.saturating_sub(1)).ok())
}

/// `at` moved `lines` down or up.
fn step(at: usize, down: bool, lines: usize) -> usize {
    match down {
        true => at.saturating_add(lines),
        false => at.saturating_sub(lines),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::Content;
    use std::time::Instant;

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
        landed(editor, path, held, None);
    }

    /// `held` arrives as what the file at `path` holds, at the tick `now`.
    fn landed(editor: &mut Editor, path: &str, held: &str, now: Option<Instant>) {
        editor.opened(
            Opened {
                path: path.to_owned(),
                content: Content::of(path, held.as_bytes().to_vec()),
            },
            now,
        );
    }

    /// The fold's marks where each of `newest` is a file the session's own
    /// calls work in, the newest first.
    fn working_in(newest: &[(&str, niobe_core::TouchKind)]) -> Marks {
        let touches = newest.iter().map(|(path, kind)| marks::Touched {
            path,
            kind: *kind,
            agent: None,
            asked: false,
        });
        Marks::build(touches, &[], &[], |_| "claude".to_owned())
    }

    /// The working tree's entry for a file it changed by a line.
    fn working(path: &str) -> WorkingFile {
        WorkingFile {
            path: path.to_owned(),
            added: Some(1),
            removed: Some(0),
            new: false,
        }
    }

    /// `ranges` as the pairs of their ends.
    fn pairs(ranges: &[std::ops::Range<usize>]) -> Vec<(usize, usize)> {
        ranges
            .iter()
            .map(|range| (range.start, range.end))
            .collect()
    }

    fn numbered(lines: usize) -> String {
        (1..=lines).map(|n| format!("line {n}\n")).collect()
    }

    #[test]
    fn a_file_said_to_move_is_read_again_once_however_often_it_was_said() {
        let mut editor = listed(&["a.rs", "b.rs"]);
        editor.open("a.rs");
        read(&mut editor, "a.rs", "one\n");
        assert!(editor.take_refreshes().is_empty(), "nothing moved yet");

        editor.changed("a.rs");
        editor.list(&files(&["a.rs", "b.rs"]), &[working("a.rs")], 2);
        editor.moved_all();
        assert_eq!(editor.take_refreshes(), ["a.rs"]);
        assert!(editor.take_refreshes().is_empty(), "asked for once");

        editor.list(
            &files(&["a.rs", "b.rs"]),
            &[working("a.rs"), working("b.rs")],
            3,
        );
        editor.changed("b.rs");
        assert!(
            editor.take_refreshes().is_empty(),
            "a file not open is not read"
        );

        editor.moved_all();
        editor.on_key(ctrl('w'));
        assert!(
            editor.take_refreshes().is_empty(),
            "a file closed is not read again"
        );
    }

    #[test]
    fn a_file_read_again_keeps_the_cursor_the_view_and_the_search() {
        let mut editor = listed(&["a.txt"]);
        editor.open("a.txt");
        read(&mut editor, "a.txt", &numbered(40));
        for _ in 0..30 {
            editor.on_key(key(KeyCode::Down));
        }
        editor.on_key(ctrl('f'));
        // `line 31` holds it at its sixth cell, past the end of either line
        // of the short file it is read as last.
        typed(&mut editor, "31");
        let (cursor, view) = editor
            .shown()
            .map(|buffer| (buffer.cursor(), buffer.view()))
            .expect("a file is open");
        if let Some(buffer) = editor.buffers.get_mut(editor.current) {
            buffer.top = 20;
        }

        landed(&mut editor, "a.txt", &numbered(50), None);
        assert_eq!(editor.shown().map(Buffer::cursor), Some(cursor));
        assert_eq!(editor.shown().map(Buffer::view), Some((20, view.1)));
        assert_eq!(cursor, (30, 5));
        assert_eq!(editor.find().map(Find::query), Some("31"));

        landed(&mut editor, "a.txt", "short\nfile\n", None);
        assert_eq!(
            editor.shown().map(Buffer::cursor),
            Some((1, 4)),
            "a cursor past the end goes to the end"
        );
    }

    #[test]
    fn the_lines_a_file_read_again_changed_are_flashed_from_the_tick_it_landed() {
        let now = Instant::now();
        let flashed = |editor: &Editor| editor.shown().and_then(Buffer::flash).cloned();
        let mut editor = listed(&["a.txt"]);
        editor.open("a.txt");
        assert_eq!(editor.take_asked(), ["a.txt"]);
        landed(&mut editor, "a.txt", "a\nb\nc\nd\n", Some(now));
        assert_eq!(flashed(&editor), None, "a file read the first time");

        landed(&mut editor, "a.txt", "a\nB\nX\nd\n", Some(now));
        assert_eq!(
            flashed(&editor),
            Some(Flash {
                at: now,
                lines: std::iter::once(1..3).collect()
            })
        );

        landed(&mut editor, "a.txt", "a\nnew\nB\nX\nd\n", Some(now));
        assert_eq!(
            flashed(&editor).map(|flash| pairs(&flash.lines)),
            Some(vec![(1, 2)]),
            "a line put in flashes alone"
        );

        landed(&mut editor, "a.txt", "a\nnew\nB\nX\nd\n", Some(now));
        assert_eq!(flashed(&editor), None, "nothing changed");

        landed(&mut editor, "a.txt", "a\nnew\nX\nd\n", Some(now));
        assert_eq!(
            flashed(&editor).map(|flash| pairs(&flash.lines)),
            Some(vec![(2, 3)]),
            "a line taken out flashes the line now where it was"
        );

        landed(&mut editor, "a.txt", "zzz\n", None);
        assert_eq!(flashed(&editor), None, "no tick to flash from");
    }

    #[test]
    fn follow_opens_the_file_the_newest_call_works_in_only_when_that_changes() {
        let mut editor = listed(&["a.rs", "b.rs"]);
        editor.mark(
            working_in(&[("a.rs", niobe_core::TouchKind::Read)]),
            Vec::new(),
            1,
        );
        assert!(editor.take_asked().is_empty(), "not following yet");

        assert!(editor.on_key(key(KeyCode::Char('f'))));
        assert!(editor.following());
        assert_eq!(editor.take_asked(), ["a.rs"], "the newest at once");
        assert_eq!(editor.shown().map(Buffer::path), Some("a.rs"));

        editor.mark(
            working_in(&[("a.rs", niobe_core::TouchKind::Read)]),
            Vec::new(),
            2,
        );
        assert!(editor.take_asked().is_empty());

        editor.mark(
            working_in(&[
                ("src", niobe_core::TouchKind::Search),
                ("b.rs", niobe_core::TouchKind::Edit),
            ]),
            Vec::new(),
            3,
        );
        assert_eq!(editor.take_asked(), ["b.rs"]);
        assert_eq!(editor.shown().map(Buffer::path), Some("b.rs"));
        assert!(editor.following(), "following goes on");

        assert!(editor.on_key(key(KeyCode::Char('f'))));
        assert!(!editor.following());
        editor.mark(
            working_in(&[("a.rs", niobe_core::TouchKind::Read)]),
            Vec::new(),
            4,
        );
        assert_eq!(editor.shown().map(Buffer::path), Some("b.rs"));
    }

    #[test]
    fn a_key_a_click_or_the_wheel_ends_following() {
        let mut editor = listed(&["a.rs"]);
        let follow = |editor: &mut Editor| {
            if !editor.following() {
                editor.on_key(key(KeyCode::Char('f')));
            }
            assert!(editor.following());
        };
        follow(&mut editor);
        editor.on_key(key(KeyCode::Down));
        assert!(!editor.following(), "a cursor key");

        follow(&mut editor);
        editor.on_key(key(KeyCode::Tab));
        assert!(!editor.following(), "Tab");

        follow(&mut editor);
        editor.on_key(ctrl('p'));
        assert!(!editor.following(), "Ctrl+P");
        editor.on_key(key(KeyCode::Esc));

        follow(&mut editor);
        editor.click(0, 0);
        assert!(!editor.following(), "a click");

        follow(&mut editor);
        editor.wheel(0, 0, true, 3);
        assert!(!editor.following(), "the wheel");

        follow(&mut editor);
        assert!(!editor.on_key(key(KeyCode::Char('x'))));
        assert!(
            editor.following(),
            "a key the Editor passes on is not its own"
        );
    }

    #[test]
    fn a_followed_file_read_again_after_a_change_shows_its_first_changed_line() {
        use niobe_core::diff::{Hunk, Line};
        use niobe_core::event::{ChangeScope, Event};

        let inserted = Hunk::checked(
            2,
            2,
            2,
            3,
            vec![
                Line::Context("line 2".to_owned()),
                Line::Added("new".to_owned()),
                Line::Context("line 3".to_owned()),
            ],
        )
        .expect("the header counts the lines");
        let session = niobe_core::SessionState::replay(&[Event::FileChange {
            path: "a.rs".to_owned(),
            added: Some(1),
            removed: Some(0),
            hunks: vec![inserted],
            scope: ChangeScope::Project,
        }]);
        let marks = |open: &[&str]| {
            let touches = [marks::Touched {
                path: "a.rs",
                kind: niobe_core::TouchKind::Edit,
                agent: None,
                asked: false,
            }];
            Marks::build(touches, session.files(), open, |_| "claude".to_owned())
        };

        for follow in [true, false] {
            let mut editor = listed(&["a.rs"]);
            editor.open("a.rs");
            read(&mut editor, "a.rs", &numbered(4));
            if follow {
                editor.on_key(key(KeyCode::Char('f')));
            }
            editor.changed("a.rs");
            editor.mark(marks(&["a.rs"]), Vec::new(), 1);
            assert_eq!(editor.take_refreshes(), ["a.rs"]);
            landed(
                &mut editor,
                "a.rs",
                "line 1\nline 2\nnew\nline 3\nline 4\n",
                None,
            );

            let line = editor.shown().map(|buffer| buffer.cursor().0);
            match follow {
                true => assert_eq!(line, Some(2), "the line the session put in"),
                false => assert_eq!(line, Some(0), "the cursor stays"),
            }
        }
    }

    /// `a b c d e`: the session puts `x` after `a`; a shell command nobody
    /// reported puts `header` at the top; the session puts `y` after `d`,
    /// which is line 5 now. The fold, told of the two edits only, places
    /// `x` at line 2 and `y` at line 6, where the file holds `a` and `d`.
    #[test]
    fn an_unreported_change_between_two_edits_marks_no_line_the_session_did_not_write() {
        use niobe_core::diff::{Hunk, Line, Mark};
        use niobe_core::event::{ChangeScope, Event};

        let edit = |hunk: Hunk| Event::FileChange {
            path: "a.rs".to_owned(),
            added: Some(1),
            removed: Some(0),
            hunks: vec![hunk],
            scope: ChangeScope::Project,
        };
        let context = |text: &str| Line::Context(text.to_owned());
        let added = |text: &str| Line::Added(text.to_owned());
        let first = Hunk::checked(1, 1, 1, 2, vec![context("a"), added("x")]).expect("counted");
        let second = Hunk::checked(5, 1, 5, 2, vec![context("d"), added("y")]).expect("counted");
        let session = niobe_core::SessionState::replay(&[edit(first), edit(second)]);
        let placed: Vec<_> = session.files()[0]
            .marks()
            .expect("both edits said their lines")
            .iter()
            .filter_map(Mark::added)
            .collect();
        assert_eq!(placed, [2..3, 6..7]);

        let mut editor = listed(&["a.rs"]);
        editor.open("a.rs");
        read(&mut editor, "a.rs", "header\na\nx\nb\nc\nd\ny\ne\n");
        let build =
            |open: &[&str]| Marks::build([], session.files(), open, |_| "claude".to_owned());
        editor.mark(build(&["a.rs"]), Vec::new(), 1);
        let located = editor.shown_with_marks().map(|(_, located, _)| located);
        assert_eq!(
            located,
            Some(Located::At {
                marks: &[],
                whole: false
            })
        );

        landed(&mut editor, "a.rs", "a\nx\nb\nc\nd\ny\ne\n", None);
        let located = editor.shown_with_marks().map(|(_, located, _)| located);
        assert!(
            matches!(located, Some(Located::At { marks, whole: true }) if marks.len() == 2),
            "the file as the session left it holds every mark: {located:?}"
        );
    }

    #[test]
    fn a_folded_directory_knows_a_change_under_it_at_any_depth() {
        let mut editor = listed(&["src/a/b.rs", "docs/x.md"]);
        editor.list(
            &files(&["src/a/b.rs", "docs/x.md"]),
            &[WorkingFile {
                path: "src/a/b.rs".to_owned(),
                added: Some(1),
                removed: Some(0),
                new: false,
            }],
            2,
        );
        assert!(editor.changes_under("src/"));
        assert!(editor.changes_under("src/a/"));
        assert!(!editor.changes_under("docs/"));
        assert!(!editor.changes_under("sr/"));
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
        editor.opened(
            Opened {
                path: "b.rs".to_owned(),
                content: Content::Unreadable("gone".to_owned()),
            },
            None,
        );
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

    fn alt(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
    }

    /// A followed file the session changed, whose change is read before the
    /// session says it made it, with a reader that never answers the
    /// reread that saying asks for.
    #[test]
    fn a_change_said_after_its_reread_landed_still_shows_its_first_line_once() {
        use niobe_core::diff::{Hunk, Line};
        use niobe_core::event::{ChangeScope, Event};

        let inserted = Hunk::checked(
            2,
            2,
            2,
            3,
            vec![
                Line::Context("line 2".to_owned()),
                Line::Added("new".to_owned()),
                Line::Context("line 3".to_owned()),
            ],
        )
        .expect("the header counts the lines");
        let session = niobe_core::SessionState::replay(&[Event::FileChange {
            path: "a.rs".to_owned(),
            added: Some(1),
            removed: Some(0),
            hunks: vec![inserted],
            scope: ChangeScope::Project,
        }]);
        let mut editor = listed(&["a.rs"]);
        editor.open("a.rs");
        read(&mut editor, "a.rs", &numbered(4));
        editor.on_key(key(KeyCode::Char('f')));
        assert!(editor.following());
        editor.moved_all();
        assert_eq!(editor.take_refreshes(), ["a.rs"]);
        landed(
            &mut editor,
            "a.rs",
            "line 1\nline 2\nnew\nline 3\nline 4\n",
            None,
        );
        assert_eq!(editor.shown().map(|buffer| buffer.cursor().0), Some(0));

        editor.changed("a.rs");
        let build =
            |open: &[&str]| Marks::build([], session.files(), open, |_| "claude".to_owned());
        editor.mark(build(&["a.rs"]), Vec::new(), 1);
        assert_eq!(
            editor.shown().map(|buffer| buffer.cursor().0),
            Some(2),
            "the change is in the text already read"
        );

        if let Some(buffer) = editor.buffers.get_mut(editor.current) {
            buffer.line = 0;
        }
        editor.moved_all();
        let _ = editor.take_refreshes();
        landed(
            &mut editor,
            "a.rs",
            "line 1\nline 2\nnew\nline 3\nline 4\n",
            None,
        );
        editor.mark(build(&["a.rs"]), Vec::new(), 2);
        assert_eq!(
            editor.shown().map(|buffer| buffer.cursor().0),
            Some(0),
            "a reread nothing said changed does not jump again"
        );
    }

    #[test]
    fn alt_b_and_alt_f_step_through_the_files_open_as_alt_arrows_do() {
        let mut editor = listed(&["a.rs", "b.rs", "c.rs"]);
        for path in ["a.rs", "b.rs", "c.rs"] {
            editor.open(path);
        }
        assert!(editor.on_key(alt('b')), "Alt+b is taken");
        assert_eq!(editor.shown().map(Buffer::path), Some("b.rs"));
        assert!(editor.on_key(alt('f')), "Alt+f is taken");
        assert_eq!(editor.shown().map(Buffer::path), Some("c.rs"));
        assert!(!editor.following(), "Alt+f is not f");
    }

    #[test]
    fn no_more_than_the_most_files_stay_open_and_the_oldest_not_shown_goes_first() {
        let paths: Vec<String> = (0..40).map(|n| format!("f{n}.rs")).collect();
        let list: Vec<&str> = paths.iter().map(String::as_str).collect();
        let mut editor = listed(&list);
        editor.open("f0.rs");
        for path in &paths {
            editor.open(path);
            editor.open("f0.rs");
        }
        let (buffers, current) = editor.buffers();
        assert_eq!(buffers.len(), 32);
        assert_eq!(buffers[current].path(), "f0.rs", "the one shown is kept");
        assert!(
            buffers.iter().any(|buffer| buffer.path() == "f39.rs"),
            "the newest is open"
        );
        assert!(
            !buffers.iter().any(|buffer| buffer.path() == "f1.rs"),
            "the oldest not shown went"
        );
    }

    #[test]
    fn a_query_typed_or_pasted_is_held_to_its_most() {
        let mut editor = listed(&["a.txt"]);
        editor.open("a.txt");
        read(&mut editor, "a.txt", "a\n");
        editor.on_key(ctrl('f'));
        assert!(editor.on_paste(&"x".repeat(5_000)));
        assert_eq!(editor.find().map(|find| find.query().len()), Some(1024));
        typed(&mut editor, "yy");
        assert_eq!(editor.find().map(|find| find.query().len()), Some(1024));
        editor.on_key(key(KeyCode::Esc));

        editor.on_key(ctrl('p'));
        assert!(editor.on_paste(&"é".repeat(1_000)));
        let held = editor.quick().map(|quick| quick.query().len());
        assert_eq!(held, Some(1024), "cut at a character's boundary");
        typed(&mut editor, "z");
        assert_eq!(editor.quick().map(|quick| quick.query().len()), Some(1024));
    }

    #[test]
    fn case_is_ignored_without_moving_a_match_off_the_characters_it_covers() {
        let ranges = |query: &str, line: &str| pairs(&Matcher::new(query).ranges(line));
        // Ⱥ lowercases to three bytes from two, and the Kelvin sign to one
        // from three: the same length lowercased, in different places.
        let line = "\u{23a}\u{23a}\u{212a} hello";
        assert_eq!(ranges("k", line), [(4, 7)]);
        assert_eq!(ranges("hello", line), [(8, 13)]);
        // ẞ lowercases to ß, a byte shorter.
        assert_eq!(ranges("ß", "aẞb"), [(1, 4)]);
        // İ lowercases to i and a combining dot.
        assert_eq!(ranges("i\u{307}x", "İx"), [(0, 3)]);
        assert_eq!(ranges("İ", "aİ"), [(1, 3)], "a capital matches case");
        // A decomposed é is one glyph: a match of its letter covers it whole.
        assert_eq!(ranges("e", "ae\u{301}b"), [(1, 4)]);
        for (query, line) in [("k", line), ("ß", "aẞb"), ("e", "ae\u{301}b")] {
            for (start, end) in ranges(query, line) {
                assert!(line.is_char_boundary(start) && line.is_char_boundary(end));
            }
        }
    }

    #[test]
    fn follow_goes_where_a_sub_agents_read_is_the_newest_call() {
        let agent = niobe_core::AgentId::new("explore");
        let mut editor = listed(&["a.rs", "b.rs"]);
        editor.on_key(key(KeyCode::Char('f')));
        let touches = [
            marks::Touched {
                path: "b.rs",
                kind: niobe_core::TouchKind::Read,
                agent: Some(&agent),
                asked: false,
            },
            marks::Touched {
                path: "a.rs",
                kind: niobe_core::TouchKind::Edit,
                agent: None,
                asked: false,
            },
        ];
        editor.mark(
            Marks::build(touches, &[], &[], |_| "claude".to_owned()),
            Vec::new(),
            1,
        );
        assert_eq!(editor.take_asked(), ["b.rs"]);
        assert_eq!(editor.shown().map(Buffer::path), Some("b.rs"));
    }

    #[test]
    fn quick_open_finds_a_path_outside_ascii_by_its_letters_in_either_case() {
        let mut editor = listed(&["docs/Straße.md", "src/über.rs", "README.md"]);
        editor.on_key(ctrl('p'));
        typed(&mut editor, "ÜBER");
        editor.on_key(key(KeyCode::Enter));
        assert_eq!(editor.take_asked(), ["src/über.rs"]);
        editor.on_key(ctrl('p'));
        typed(&mut editor, "straß");
        assert_eq!(editor.quick().map(Quick::shown), Some(&[0][..]));
        editor.on_key(key(KeyCode::Backspace));
        typed(&mut editor, "ße");
        assert_eq!(
            editor.quick().map(Quick::shown),
            Some(&[0][..]),
            "a letter taken off and two typed match as typed afresh"
        );
    }
}
