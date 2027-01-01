// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The Editor view: the repository's files in a tree, and the files opened
//! from it beside the tree, highlighted.
//!
//! The tree is every file the repository lists — tracked, staged, or new and
//! not ignored — as the session's read of the repository hands it in, each
//! directory folded until it is opened, and a file the working tree has
//! changed marked with its counts. A file opened from it, or by a few letters
//! of its path with Ctrl+P, is asked of [`crate::files::Files`] and arrives
//! on a later tick; until it does its buffer says it is being read.
//!
//! A file read as text is edited where it is drawn ([`edit`]): typed into,
//! its lines broken, indented and commented, a selection cut, copied and
//! pasted, each change undone and done again. The cursor moves through it,
//! Ctrl+F finds in it and `:` with a number in quick open goes to a line
//! ([`buffer`]). Ctrl+S saves it through [`crate::files::Files::save`],
//! which writes it only where the file still holds what it was edited from:
//! where the agent changed it meanwhile, nothing is written, and the shell
//! asks the operator whether to compare the two, write over the agent's
//! change or take it. A file with edits of its own that changed on disk is
//! not read again over them; its head says so. No more than [`MOST_OPEN`]
//! are open at once, and a file with unsaved edits is never closed to make
//! room, or by Ctrl+W without a second press.
//!
//! `c` in the tree lists only the files the working tree changed, as the
//! Changes pane does, each directory open until it is folded, and `c` again
//! every file; the cursor stays on its path where both list it. A file the
//! working tree changed says the lines it added and removed, and a folded
//! directory what the files under it add up to ([`counted`]).
//!
//! What the session is doing is marked on both sides, from the fold
//! ([`marks`]): a file or directory an agent is reading or changing now
//! carries that agent's glyph and tag in the tree, a file's name drawn in
//! the colour of what it does, a folded directory the glyph of the most the
//! agents under it do, and the lines the session changed are barred beside
//! the text where they still hold what it wrote
//! ([`marks::Marks::locate`]), as the lines the last commit does not hold
//! are, more lightly. The agents at work are listed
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
pub(crate) mod counted;
mod decided;
mod draw;
mod edit;
pub(crate) mod grep;
pub(crate) mod marks;
pub(crate) mod quick;

use std::collections::{BTreeSet, HashMap, HashSet};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use crate::app::WorkingFile;
use crate::files::{Content, Opened, Outcome, Save, Saved};
use crate::tree::{Node, Tree};
use agents::AgentRow;
use buffer::{Recovered, Relocate, find_in, push_capped, snap_column, step_glyph};
use marks::{Head, Located, Marks};

pub(crate) use buffer::{Buffer, FLASH, Find, Flash, Matcher};
pub(crate) use draw::{Around, Moment, draw};

/// The keys the Editor answers to, as the shortcuts sheet lists them.
pub(crate) const KEYS: [(&str, &str); 23] = [
    (
        "Tab Ctrl+B",
        "move the keyboard between the tree and the file; while editing, Tab indents and Ctrl+B moves",
    ),
    (
        "e Esc",
        "a file opens to be read; e edits it, Esc goes back to reading it — the pane's foot says which",
    ),
    ("↑↓ PgUp PgDn", "move through the tree or the file"),
    ("Enter →", "in the tree, open a directory or a file"),
    ("←", "in the tree, fold a directory, or go up to it"),
    (
        "c",
        "in the tree, list only the files the working tree changed, or every file again",
    ),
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
    (
        "Ctrl+W ×",
        "close the file, or click the × on its tab; with unsaved edits, again to close it anyway",
    ),
    (
        "f",
        "in the tree or a file being read, follow the agents: open the file the newest call works in; any other key stops",
    ),
    (
        "Home End",
        "the start or end of the line; with Ctrl, of the file",
    ),
    ("Shift+arrows", "select; Ctrl+A selects the whole file"),
    (
        "Ctrl+S",
        "save; refused where the file changed since it was read, which it then asks about",
    ),
    (
        "Ctrl+Z Ctrl+Y",
        "while editing, undo, and do again; Ctrl+Shift+Z does again too",
    ),
    (
        "Ctrl+C Ctrl+X",
        "copy the selection, or while editing cut it; Ctrl+C with nothing selected does what it does elsewhere",
    ),
    (
        "Ctrl+V",
        "while editing, paste the clipboard's text, or what was cut or copied here where it cannot be read",
    ),
    (
        "Tab Shift+Tab",
        "while editing, indent, or put in the file's indentation; outdent",
    ),
    (
        "Ctrl+/",
        "while editing, make the lines a comment, or code again",
    ),
    (
        "Ctrl+E",
        "search every file; Enter opens a line found, Tab replaces, Ctrl+R in every file listed",
    ),
    (
        "Ctrl+K",
        "put the lines selected, or the cursor's, in the prompt as @path#L3-4, to ask about them; \
         save first, as the agent reads them from disk",
    ),
    (
        "Esc",
        "let go of the selection, then stop editing; in a file it stops no turn, from the tree it does",
    ),
    (
        "click",
        "open what is under it, or put the cursor there; drag to select; the wheel scrolls",
    ),
];

/// What the Editor says of a key that would edit a file being read.
const READ_ONLY: &str = "The file is open to read: e edits it, and Esc goes back to reading it";

/// The most files open at once: opening another closes the one opened
/// first that is not shown. Following the agents opens a file for every
/// one they move to, and the row of names along the pane's top is laid out
/// every frame.
pub(crate) const MOST_OPEN: usize = 32;

/// Which side of the Editor has the keyboard, and, in the file, whether
/// what is typed goes into it.
///
/// A file is opened to be read: the Editor is mostly where the operator
/// reads what the agents are doing, so a key pressed out of habit changes
/// nothing, and Tab moves between the tree and the file as it does between
/// the shell's panes. `e` edits it, and Esc goes back to reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Side {
    /// The tree of files.
    #[default]
    Tree,
    /// The file open beside it, read.
    Buffer,
    /// The file open beside it, edited: what is typed goes into it.
    Editing,
}

impl Side {
    /// Whether the file, read or edited, has the keyboard.
    pub(crate) const fn is_file(self) -> bool {
        match self {
            Self::Tree => false,
            Self::Buffer | Self::Editing => true,
        }
    }
}

/// Where a file's name is drawn on the row of open files, by columns from
/// the first a name can be drawn in: its name, which shows it, and the `×`
/// after it, which closes it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tab {
    /// The column the name starts in.
    pub(crate) start: u16,
    /// The columns the name and its `×` take together.
    pub(crate) width: u16,
    /// The column the `×` is in.
    pub(crate) close: u16,
}

/// The file shown, as a frame lays it out: its buffer, where the session's
/// changes and the last commit's differences are in it, the lines decisions
/// stand on and the search, where it is up.
pub(crate) struct Shown<'a> {
    pub(crate) buffer: &'a mut Buffer,
    pub(crate) located: Located<'a>,
    pub(crate) head: &'a [niobe_core::diff::Mark],
    pub(crate) decided: &'a [decided::LineMark],
    pub(crate) find: Option<&'a Find>,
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
    working: std::sync::Arc<crate::app::Worked>,
    tree: std::sync::Arc<Tree>,
    /// The directories of the full tree the operator opened: each starts
    /// folded, since a repository's tree opened whole is thousands of rows.
    unfolded: BTreeSet<String>,
    /// Which files the tree lists.
    view: TreeView,
    /// The directories of the changes the operator folded: each starts
    /// open, since what changed is few files and the point is to see them.
    folded_changes: BTreeSet<String>,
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
    /// Which change to the working tree it was last handed, as the shell
    /// counts them.
    worked: Option<u64>,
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
    /// The files to write, for the loop to hand the reader.
    saves: Vec<Save>,
    /// What was last cut or copied here, which Ctrl+V pastes where the
    /// system's clipboard cannot be read.
    clipboard: Option<String>,
    /// The lines Ctrl+K named as a mention since the shell last looked.
    mention: Option<String>,
    /// The search of the repository, while its dialog is up.
    grep: Option<grep::Grep>,
    /// The number of the last search asked for.
    searched_last: u64,
    /// The searches to hand the files seam, for the loop.
    searches: Vec<crate::files::Search>,
    /// The replacements to hand the files seam, for the loop.
    replaces: Vec<crate::files::Replace>,
    /// The replacement on its way, while one is.
    replacing: Option<grep::Replacing>,
    /// The line each file opened from a search's list opens at once read.
    lines_on_reading: HashMap<String, usize>,
    /// The lines each file open holds that its last commit does not.
    head: Head,
    /// The files to ask the reader for their lines against the last commit,
    /// for the loop to hand it.
    heads: Vec<String>,
    /// What Logos holds about the files open: the lines decisions stand on,
    /// and the card of the part under the cursor.
    decided: decided::Decided,
    /// The unsaved edits the session before kept, by path, each held until
    /// its file is read and then put over it: see [`Editor::recover`].
    recovering: HashMap<String, crate::files::Unsaved>,
    /// The unsaved edits the session before kept that are not text the
    /// Editor holds, kept again as this session ends rather than lost.
    unheld: Vec<crate::files::Unsaved>,
    /// Whether Ctrl+V asked for the system's clipboard since the shell last
    /// looked: it is read by another program, off the draw path, and pasted
    /// once it is handed back.
    asks_clipboard: bool,
    /// What the Editor has to say to the operator since this was last
    /// asked, which the shell puts on its bar.
    said: Option<String>,
    /// The file Ctrl+W was pressed on with unsaved edits, which a second
    /// press closes.
    closing: Option<String>,
    /// The line and column a drag of the mouse started selecting from.
    dragging: Option<(usize, usize)>,
    /// What was cut or copied since this was last asked, for the shell to
    /// hand the clipboard.
    copied: Option<String>,
}

/// What became of a save, for the shell to tell the operator or ask them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SaveNews {
    /// Written.
    Written(String),
    /// Not written: the file changed since it was read. The shell asks
    /// what to do.
    Changed(String),
    /// Not written, and why.
    Refused(String, String),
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
    /// The row of open files, and where each one's name and `×` are on it.
    tabs: Option<(Rect, Vec<Tab>)>,
    /// The file's text, and the columns its line numbers take at its left.
    text: Option<(Rect, u16)>,
    /// Quick open's box, which takes every click while it is up.
    quick: Option<Rect>,
}

impl Editor {
    /// Hands it what the repository lists now: every file, and the working
    /// tree's changes, as the shell's `listing`th change to them left them,
    /// the working tree's as its `worked`th. A file open whose entry in the
    /// working tree is not what the last list said is to be read again:
    /// something wrote it, whether or not the session did. What is kept of
    /// the working tree is built again only where it changed, and the tree of
    /// files, `tree`, taken only where the list of files did, keeping its
    /// cursor on the row it was on: for fifty thousand files each costs more
    /// than a frame.
    pub(crate) fn list(
        &mut self,
        (files, tree): (&[String], &std::sync::Arc<Tree>),
        (working, worked): (&std::sync::Arc<crate::app::Worked>, u64),
        listing: u64,
    ) {
        self.listed = Some(listing);
        let work_moved = self.worked != Some(worked);
        let list_moved = self.files != files;
        let shown_moved = match self.view {
            TreeView::All => list_moved,
            TreeView::Changes => work_moved,
        };
        let under = shown_moved.then(|| self.row_path()).flatten();
        let quick_under = list_moved.then(|| self.quick_path()).flatten();
        if work_moved {
            self.worked = Some(worked);
            self.work(working);
        }
        if list_moved {
            self.files = files.to_vec();
            self.lowered = None;
            self.tree = tree.clone();
            self.rematch_quick(quick_under.as_deref());
        }
        if shown_moved {
            self.place_tree_cursor(under.as_deref());
        }
    }

    /// Puts the tree's cursor on the row of `path` where the tree as it
    /// stands has one, and on its first row otherwise.
    fn place_tree_cursor(&mut self, path: Option<&str>) {
        self.tree_cursor = path
            .and_then(|path| self.row_of(path))
            .unwrap_or(0)
            .min(self.row_count().saturating_sub(1));
    }

    /// Which files the tree lists.
    pub(crate) fn view(&self) -> TreeView {
        self.view
    }

    /// `c` in the tree: every file the repository lists, or only those the
    /// working tree changed, the cursor kept on its path where the other
    /// lists it.
    fn switch_view(&mut self) {
        let under = self.row_path();
        self.view = match self.view {
            TreeView::All => TreeView::Changes,
            TreeView::Changes => TreeView::All,
        };
        self.tree_top = 0;
        self.place_tree_cursor(under.as_deref());
    }

    /// The tree the view lists.
    fn shown_tree(&self) -> &Tree {
        match self.view {
            TreeView::All => &self.tree,
            TreeView::Changes => &self.working.tree,
        }
    }

    /// The path of the tree's `at`th file, the one its row opens: as the
    /// repository lists it, or, in the changes, the path the change left the
    /// file at — for a rename, the one it was renamed to.
    pub(crate) fn file_at(&self, at: usize) -> Option<&str> {
        match self.view {
            TreeView::All => self.files.get(at).map(String::as_str),
            TreeView::Changes => self.working.path(at),
        }
    }

    /// What the tree's `at`th file's row names it by, less the `under`
    /// bytes the directory row above it said: a rename in the changes whole,
    /// `old => new`, as the Changes pane draws it.
    pub(crate) fn named_at(&self, at: usize, under: usize) -> std::borrow::Cow<'_, str> {
        let path = self.file_at(at).unwrap_or_default();
        match (self.view, self.working.by_path.get(path)) {
            (TreeView::Changes, Some(file)) => file.named(under),
            (TreeView::All, _) | (TreeView::Changes, None) => {
                std::borrow::Cow::Borrowed(path.get(under..).unwrap_or(path))
            }
        }
    }

    /// Whether the directory at `dir` is folded in the tree as it is listed.
    fn is_folded(&self, dir: &str) -> bool {
        match self.view {
            TreeView::All => !self.unfolded.contains(dir),
            TreeView::Changes => self.folded_changes.contains(dir),
        }
    }

    /// Folds the directory at `dir` in the tree as it is listed, or opens it.
    fn set_folded(&mut self, dir: &str, folded: bool) {
        let (set, inside) = match self.view {
            TreeView::All => (&mut self.unfolded, !folded),
            TreeView::Changes => (&mut self.folded_changes, folded),
        };
        match inside {
            true => set.insert(dir.to_owned()),
            false => set.remove(dir),
        };
    }

    /// Takes in what the working tree has changed: see [`Editor::list`].
    /// Only the files open are compared, against the index built where the
    /// repository was read.
    fn work(&mut self, working: &std::sync::Arc<crate::app::Worked>) {
        for buffer in &mut self.buffers {
            if self.working.by_path.get(&buffer.path) != working.by_path.get(&buffer.path) {
                buffer.owe_reread(false);
            }
        }
        self.working = working.clone();
    }

    /// Which change to the repository's list it was last handed.
    pub(crate) fn listed(&self) -> Option<u64> {
        self.listed
    }

    /// Every file the repository lists.
    pub(crate) fn files(&self) -> &[String] {
        &self.files
    }

    /// The working tree's entry for the file at `path`, where it changed it.
    pub(crate) fn working_file(&self, path: &str) -> Option<&WorkingFile> {
        self.working.by_path.get(path)
    }

    /// What the working tree changed under the directory `dir`, its path
    /// slash-ended, where it changed anything: see
    /// [`counted::Counted::under`].
    pub(crate) fn changes_under(&self, dir: &str) -> Option<(counted::Side, counted::Side)> {
        self.working.under.under(dir)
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
        self.shown_tree().visible(|dir| self.is_folded(dir))
    }

    /// How many rows the tree has as it stands.
    fn row_count(&self) -> usize {
        self.shown_tree().visible_len(|dir| self.is_folded(dir))
    }

    /// Whether the directory at `dir` is open.
    pub(crate) fn is_unfolded(&self, dir: &str) -> bool {
        !self.is_folded(dir)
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

    /// The sharp pictures of the images open, no more than [`MOST_OPEN`] of
    /// them, for the terminal to be sent one a frame drew.
    pub(crate) fn pictures(&self) -> impl Iterator<Item = &niobe_core::thumbnail::Sharp> {
        self.buffers
            .iter()
            .filter_map(|buffer| match buffer.content() {
                Some(Content::Image(image)) => image.picture.sharp(),
                Some(
                    Content::Text(_)
                    | Content::Binary { .. }
                    | Content::TooLarge { .. }
                    | Content::TooManyLines { .. }
                    | Content::Unreadable(_),
                )
                | None => None,
            })
    }

    /// Quick open, where it is up.
    pub(crate) fn quick(&self) -> Option<&Quick> {
        self.quick.as_ref()
    }

    /// The search of the repository, where its dialog is up.
    pub(crate) fn grep(&self) -> Option<&grep::Grep> {
        self.grep.as_ref()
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
        let (read_before, change) = buffer.landed(opened.content, opened.version, now);
        let path = buffer.path.clone();
        if let Some(kept) = self.recovering.remove(&buffer.path) {
            match buffer.recover(&kept.bytes, kept.base.clone()) {
                Recovered::Held => {
                    self.said = Some(format!(
                        "{path}: the unsaved edits the last session ended with are back — \
                         Ctrl+S saves them, Ctrl+W twice closes the file without them"
                    ));
                }
                Recovered::Already => {}
                Recovered::NotHeld => {
                    self.said = Some(format!(
                        "{path}: the unsaved edits the last session ended with are not text \
                         the Editor opens — they are kept for the next session, unless this \
                         session ends with edits to it unsaved, which are kept instead"
                    ));
                    self.unheld.push(kept);
                }
            }
        }
        if !buffer.is_dirty() {
            self.marks.locate(&buffer.path, buffer.text_lines(), None);
            self.head.locate(&buffer.path, buffer.text_lines());
            self.heads.push(buffer.path.clone());
            let path = buffer.path.clone();
            self.decided.want_marks(&path);
        }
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
        self.go_where_asked(&path);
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
        // A file shown is read until the operator says to edit it, whichever
        // way it came up.
        self.side = Side::Buffer;
        self.reveal(path);
        // Said as the file opens rather than as it lands, a tick later: a
        // hint lasts until the next key, and one raised after that key would
        // cover the foot it changed.
        if let Some(said) = self.decided.absent_said() {
            self.said = Some(said);
        }
    }

    /// Closes the file opened first that is not the one shown and holds no
    /// unsaved edits; where every other one does, none.
    fn close_oldest_not_shown(&mut self) {
        let Some(at) = (0..self.buffers.len()).find(|at| {
            *at != self.current
                && self
                    .buffers
                    .get(*at)
                    .is_some_and(|buffer| !buffer.is_dirty())
        }) else {
            return;
        };
        let closed = self.buffers.remove(at);
        self.head.forget(&closed.path);
        self.decided.forget(&closed.path);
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
        if (key.code, key.modifiers) != (KeyCode::Char('w'), KeyModifiers::CONTROL) {
            self.closing = None;
        }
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
        if self.grep.is_some() {
            return self.on_grep_key(key);
        }
        if self.quick.is_some() {
            return self.on_quick_key(key);
        }
        if self.find.is_some() && self.on_find_key(key) {
            return true;
        }
        if self.decided.card().is_some() && self.side != Side::Editing && self.on_card_key(key) {
            return true;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Char('p'), KeyModifiers::CONTROL) => self.open_quick(),
            (KeyCode::Char('e'), KeyModifiers::CONTROL) => self.open_grep(),
            (KeyCode::Char('f'), KeyModifiers::CONTROL) if self.shown().is_some() => {
                if !self.side.is_file() {
                    self.side = Side::Buffer;
                }
                self.find = Some(Find::default());
            }
            (KeyCode::Char('w'), KeyModifiers::CONTROL) => self.close_current(),
            (KeyCode::Char('s'), KeyModifiers::CONTROL) => self.save_current(),
            (KeyCode::Char('k'), KeyModifiers::CONTROL) if self.side.is_file() => {
                self.name_lines();
            }
            (KeyCode::Char('b'), KeyModifiers::CONTROL) => self.switch_side(),
            (KeyCode::Left | KeyCode::Char('b'), KeyModifiers::ALT) => self.step_buffer(false),
            (KeyCode::Right | KeyCode::Char('f'), KeyModifiers::ALT) => self.step_buffer(true),
            (KeyCode::Tab, KeyModifiers::NONE) if !self.edits_shown() => self.switch_side(),
            (KeyCode::Char('e'), KeyModifiers::NONE) if self.side == Side::Buffer => {
                self.start_editing();
            }
            (KeyCode::Char('l'), KeyModifiers::NONE) if self.side == Side::Buffer => {
                self.open_card();
            }
            _ => {
                return match self.side {
                    Side::Tree => self.on_tree_key(key),
                    Side::Buffer | Side::Editing => self.on_buffer_key(key),
                };
            }
        }
        true
    }

    /// Text pasted while the Editor is on screen, which goes to whatever is
    /// being typed into: quick open, or the search — its first line, as
    /// much of it as the query holds, the bar saying what of the rest was
    /// left out — or the file being edited. Pasted
    /// into a file being read, it changes nothing and says how to edit it.
    /// Returns whether any of them took it.
    pub(crate) fn on_paste(&mut self, pasted: &str) -> bool {
        if self.paste_into_grep(pasted) {
            return true;
        }
        let line = pasted.lines().next().unwrap_or_default();
        if let Some(quick) = self.quick.as_mut() {
            push_capped(&mut quick.query, line);
            self.refilter();
            self.say_lines_left_out(pasted);
            return true;
        }
        if let Some(find) = self.find.as_mut() {
            find.push(line);
            self.search(true, false);
            self.say_lines_left_out(pasted);
            return true;
        }
        if self.edits_shown() {
            self.unfollow();
            let put = self
                .buffers
                .get_mut(self.current)
                .is_some_and(|buffer| buffer.put_in(pasted, false));
            if !put {
                self.said = Some(TOO_MANY_LINES.to_owned());
            }
            return true;
        }
        if self.reads_shown() {
            self.said = Some(READ_ONLY.to_owned());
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
    /// names, a file's name on the row of open files shows it and the `×`
    /// after it closes it, and a place in the text puts the cursor there.
    /// While quick open is up, a click outside its box closes it and lands
    /// on nothing under it.
    pub(crate) fn click(&mut self, column: u16, row: u16) {
        self.unfollow();
        let at = (column, row).into();
        let closing = self.closing.take();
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
            let clicked = names
                .iter()
                .position(|tab| (tab.start..tab.start.saturating_add(tab.width)).contains(&offset));
            let on_close = clicked
                .and_then(|at| names.get(at))
                .is_some_and(|tab| tab.close == offset);
            match clicked {
                Some(at) if on_close => {
                    self.closing = closing;
                    self.close_at(at);
                }
                Some(at) => self.show(at),
                None => {}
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
                buffer.anchor = None;
                snap_column(buffer);
                self.dragging = Some(buffer.cursor());
            }
            if self.side == Side::Tree {
                self.side = Side::Buffer;
            }
        }
    }

    /// The mouse dragged to a place on the screen with its button down: from
    /// where the click put the cursor in the text, the text to here is
    /// selected, a place above or below the text its first or last line on
    /// screen.
    pub(crate) fn drag(&mut self, column: u16, row: u16) {
        let Some(from) = self.dragging else {
            return;
        };
        let Some((area, gutter)) = self.drawn.text else {
            return;
        };
        let Some(buffer) = self.buffers.get_mut(self.current) else {
            return;
        };
        let row = row.clamp(area.y, area.bottom().saturating_sub(1));
        let line =
            (buffer.top + usize::from(row - area.y)).min(buffer.lines().len().saturating_sub(1));
        buffer.line = line;
        buffer.column =
            buffer.left + usize::from(column.saturating_sub(area.x).saturating_sub(gutter));
        snap_column(buffer);
        buffer.follow_cursor = true;
        buffer.anchor = (buffer.cursor() != from).then_some(from);
    }

    /// The mouse's button let go: a drag, if one was going, ends.
    pub(crate) fn let_go(&mut self) {
        self.dragging = None;
    }

    /// The buffer shown, where one is open.
    pub(crate) fn shown(&self) -> Option<&Buffer> {
        self.buffers.get(self.current)
    }

    /// The buffer shown, to lay out, where the session's changes to it are
    /// and the search, where it is up.
    ///
    /// Where an edit moved its lines since, the session's changes are held
    /// against them again first: once a frame, not once a key.
    pub(crate) fn shown_with_marks(&mut self) -> Option<Shown<'_>> {
        let buffer = self.buffers.get_mut(self.current)?;
        match std::mem::take(&mut buffer.relocate) {
            Relocate::Kept => {}
            Relocate::Moved(moved) => {
                if let Some(text) = buffer.text_lines() {
                    self.marks.moved(&buffer.path, &moved, text);
                    self.head.moved(&buffer.path, &moved, text);
                }
                self.decided.moved(&buffer.path, &moved);
            }
            Relocate::Whole => {
                self.marks.locate(&buffer.path, buffer.text_lines(), None);
                self.head.locate(&buffer.path, buffer.text_lines());
            }
        }
        let located = self.marks.located(&buffer.path);
        let head = self.head.marks(&buffer.path);
        let decided = self.decided.marks(&buffer.path);
        Some(Shown {
            buffer,
            located,
            head,
            decided,
            find: self.find.as_ref(),
        })
    }

    /// The files to ask the reader for their lines against the last commit,
    /// since this was last asked.
    pub(crate) fn take_head_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.heads)
    }

    /// What the reader found of a file's lines against the last commit: held
    /// against the file's text where it is open and as the disk holds it,
    /// and passed over otherwise, since what is on disk is what was diffed.
    pub(crate) fn headed(&mut self, headed: crate::files::Headed) {
        let Some(buffer) = self
            .buffers
            .iter()
            .find(|buffer| buffer.path == headed.path)
        else {
            return;
        };
        if buffer.is_dirty() {
            return;
        }
        let marks = headed.marks.unwrap_or_default();
        self.head.found(&headed.path, marks, buffer.text_lines());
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
            KeyCode::Char('c') if key.modifiers == KeyModifiers::NONE => self.switch_view(),
            _ => return false,
        }
        true
    }

    fn on_buffer_key(&mut self, key: KeyEvent) -> bool {
        self.on_edit_key(key) || self.on_motion_key(key)
    }

    /// A key that moves the cursor, with Shift selecting as it goes.
    fn on_motion_key(&mut self, key: KeyEvent) -> bool {
        let page = self
            .drawn
            .text
            .map_or(20, |(area, _)| usize::from(area.height).max(1));
        let Some(buffer) = self.buffers.get_mut(self.current) else {
            return false;
        };
        let last = buffer.lines().len().saturating_sub(1);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let before = buffer.cursor();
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
        buffer.anchor = match key.modifiers.contains(KeyModifiers::SHIFT) {
            true => buffer.anchor.or(Some(before)),
            false => None,
        };
        true
    }

    /// A key that edits the file shown, where it is text and being edited.
    /// Returns whether it was one.
    ///
    /// In a file being read, selecting the whole of it and letting go of a
    /// selection are still done, a key that would edit it changes nothing
    /// and says how to edit it, and `f` is left to follow the agents. Esc
    /// with nothing selected in a file being edited goes back to reading it.
    fn on_edit_key(&mut self, key: KeyEvent) -> bool {
        if !self.reads_shown() {
            return false;
        }
        let Some(edit) = self.edit_of(key) else {
            if key.code == KeyCode::Esc && self.side == Side::Editing {
                self.side = Side::Buffer;
                return true;
            }
            return false;
        };
        if self.side == Side::Editing || matches!(edit, Edit::SelectAll | Edit::LetGo) {
            self.apply(edit);
            return true;
        }
        if is_follow_key(key) {
            return false;
        }
        self.said = Some(READ_ONLY.to_owned());
        true
    }

    /// The edit `key` asks for in a file, where it asks for one.
    fn edit_of(&self, key: KeyEvent) -> Option<Edit> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let typed = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let edit = match key.code {
            KeyCode::Char('z') if ctrl && !key.modifiers.contains(KeyModifiers::SHIFT) => {
                Edit::Undo
            }
            KeyCode::Char('y') if ctrl => Edit::Redo,
            KeyCode::Char('z' | 'Z') if ctrl => Edit::Redo,
            KeyCode::Char('a') if ctrl => Edit::SelectAll,
            KeyCode::Char('x') if ctrl => Edit::Cut,
            KeyCode::Char('v') if ctrl => Edit::Paste,
            // Ctrl+/ arrives as Ctrl+_ from a terminal that sends it as the
            // control byte, and as Ctrl+7 from one that names the key.
            KeyCode::Char('/' | '_' | '7') if ctrl => Edit::Comment,
            KeyCode::Enter if key.modifiers.is_empty() => Edit::Break,
            KeyCode::Backspace => Edit::Back,
            KeyCode::Delete => Edit::On,
            KeyCode::Tab if key.modifiers.is_empty() => Edit::Indent,
            KeyCode::BackTab => Edit::Outdent,
            KeyCode::Esc if self.shown().is_some_and(|buffer| buffer.anchor().is_some()) => {
                Edit::LetGo
            }
            KeyCode::Char(c) if typed => Edit::Type(c),
            _ => return None,
        };
        Some(edit)
    }

    /// Makes `edit` to the file shown, saying where it could not be made.
    fn apply(&mut self, edit: Edit) {
        if edit == Edit::Paste {
            self.asks_clipboard = true;
            return;
        }
        let Some(buffer) = self.buffers.get_mut(self.current) else {
            return;
        };
        let said = match edit {
            Edit::Type(c) => {
                (!buffer.put_in(c.encode_utf8(&mut [0; 4]), true)).then_some(TOO_MANY_LINES)
            }
            Edit::Break => (!buffer.break_line()).then_some(TOO_MANY_LINES),
            Edit::Back => {
                let _ = buffer.delete_back();
                None
            }
            Edit::On => {
                let _ = buffer.delete_on();
                None
            }
            Edit::Indent => {
                let unit = buffer.indent_unit();
                let _ = buffer.indent(&unit);
                None
            }
            Edit::Outdent => {
                let unit = buffer.indent_unit();
                let _ = buffer.outdent(&unit);
                None
            }
            Edit::Comment => match buffer
                .text_language()
                .and_then(crate::syntax::Language::line_comment)
            {
                Some(marker) => {
                    let _ = buffer.toggle_comment(marker);
                    None
                }
                None => Some("This file's language has no comment to the end of a line"),
            },
            Edit::Undo => (!buffer.undo()).then_some("Nothing to undo"),
            Edit::Redo => (!buffer.redo()).then_some("Nothing to do again"),
            Edit::SelectAll => {
                buffer.select_all();
                None
            }
            Edit::LetGo => {
                buffer.anchor = None;
                None
            }
            Edit::Cut => match buffer.selected_text() {
                Some(text) => {
                    let _ = buffer.delete_back();
                    self.clipboard = Some(text.clone());
                    self.copied = Some(text);
                    None
                }
                None => Some("Nothing is selected to cut"),
            },
            Edit::Paste => None,
        };
        if let Some(said) = said {
            self.said = Some(said.to_owned());
        }
    }

    /// Ctrl+C or Ctrl+X with the file shown having the keyboard and
    /// something selected in it: the selection, which a cut also takes out,
    /// kept for Ctrl+V and returned for the clipboard. `None`, changing
    /// nothing, where nothing is selected.
    pub(crate) fn copy(&mut self, cut: bool) -> Option<String> {
        if !self.side.is_file() || self.quick.is_some() || self.find.is_some() {
            return None;
        }
        let buffer = self.buffers.get_mut(self.current)?;
        let text = buffer.selected_text()?;
        if cut {
            let _ = buffer.delete_back();
        }
        self.unfollow();
        self.clipboard = Some(text.clone());
        self.copied = Some(text.clone());
        Some(text)
    }

    /// What was cut or copied since this was last asked.
    pub(crate) fn take_copied(&mut self) -> Option<String> {
        self.copied.take()
    }

    /// Opens each of `unsaved`, the files the session before held unsaved
    /// edits to as it ended, and once each is read puts those edits over
    /// it, unsaved: see [`Buffer::recover`].
    pub(crate) fn recover(&mut self, unsaved: Vec<crate::files::Unsaved>) {
        for kept in unsaved.into_iter().take(MOST_OPEN) {
            self.open(&kept.path);
            self.recovering.insert(kept.path.clone(), kept);
        }
    }

    /// The text of every file it holds unsaved edits to, as a save would
    /// write it, and the version each was edited over — and the edits the
    /// session before kept that it does not hold, whose file was not read
    /// yet or which are not text it opens, since they were taken from where
    /// they were kept and are nowhere else.
    ///
    /// A file has one entry at most: what is kept is named by its path, so
    /// a second entry would replace the first. Where the operator holds
    /// edits to a file unsaved, those are its entry and what the session
    /// before kept of it is left out — they were made after it was handed
    /// in, over the file as it reads now.
    pub(crate) fn unsaved_texts(&self) -> Vec<crate::files::Unsaved> {
        let mut unsaved: Vec<crate::files::Unsaved> = self
            .buffers
            .iter()
            .filter(|buffer| buffer.is_dirty())
            .filter_map(|buffer| {
                let Some(Content::Text(text)) = buffer.content() else {
                    return None;
                };
                Some(crate::files::Unsaved {
                    path: buffer.path.clone(),
                    bytes: text.bytes(),
                    base: buffer.version.clone(),
                })
            })
            .collect();
        unsaved.extend(self.kept_unshown());
        unsaved
    }

    /// The edits the session before kept that no file open here holds
    /// unsaved: their file was not read yet, or they are not text it opens.
    fn kept_unshown(&self) -> Vec<crate::files::Unsaved> {
        let held: HashSet<&str> = self.unsaved().into_iter().collect();
        self.recovering
            .values()
            .chain(&self.unheld)
            .filter(|kept| !held.contains(kept.path.as_str()))
            .cloned()
            .collect()
    }

    /// Ctrl+K: the lines selected in the file shown, or the cursor's line,
    /// named as a mention the agent is handed those lines by, for the shell
    /// to put in the prompt. A selection that ends at the start of a line
    /// does not name that line.
    ///
    /// None are named while the file holds edits not yet written, its own
    /// or those the session before left: the CLI attaches the lines the file
    /// on disk holds under those numbers, so the agent would be handed lines
    /// the operator was not looking at, and nothing would say so.
    fn name_lines(&mut self) {
        let Some(buffer) = self.shown() else {
            return;
        };
        if buffer.text_lines().is_none() {
            self.said = Some("Ctrl+K names lines of a file that is text".to_owned());
            return;
        }
        if buffer.is_dirty() {
            // The key first: the bar cuts what does not fit at its end.
            self.said = Some(format!(
                "Ctrl+S first: {} has unsaved edits, and the agent reads the lines named \
                 from disk",
                buffer.path
            ));
            return;
        }
        let (first, last) = match buffer.selected() {
            Some((from, to)) if to.line > from.line && to.byte == 0 => (from.line, to.line - 1),
            Some((from, to)) => (from.line, to.line),
            None => (buffer.line, buffer.line),
        };
        match crate::mention::of_lines(&buffer.path, first + 1, last + 1) {
            Some(mention) => self.mention = Some(mention),
            None => {
                self.said = Some(format!(
                    "{} cannot be named so that the agent reads it whole",
                    buffer.path
                ));
            }
        }
    }

    /// The mention Ctrl+K made since this was last asked.
    pub(crate) fn take_mention(&mut self) -> Option<String> {
        self.mention.take()
    }

    /// Whether Ctrl+V asked for the system's clipboard since this was last
    /// asked.
    pub(crate) fn take_clipboard_ask(&mut self) -> bool {
        std::mem::take(&mut self.asks_clipboard)
    }

    /// Ctrl+V where the system's clipboard could not be read: what was last
    /// cut or copied here, pasted into the file being edited. Returns
    /// whether there was anything to paste and somewhere to paste it.
    pub(crate) fn paste_kept(&mut self) -> bool {
        let Some(text) = self.clipboard.clone() else {
            return false;
        };
        self.edits_shown() && self.on_paste(&text)
    }

    /// Whether the file shown has the keyboard and can be edited, with
    /// nothing open over it that takes what is typed.
    pub(crate) fn edits_shown(&self) -> bool {
        self.side == Side::Editing && self.reads_shown()
    }

    /// Whether the file shown has the keyboard, read or edited, and is
    /// text, with nothing open over it that takes what is typed.
    fn reads_shown(&self) -> bool {
        self.side.is_file()
            && self.quick.is_none()
            && self.grep.is_none()
            && self.find.is_none()
            && self.shown().is_some_and(Buffer::is_editable)
    }

    /// Ctrl+S: the file shown, asked to be saved, where it has anything to
    /// save or changed on disk since it was read.
    fn save_current(&mut self) {
        let at = self.current;
        if let Some(said) = self.save_at(at, false) {
            self.said = Some(said);
        }
    }

    /// Asks for the buffer at `at` to be written — over what changed on disk
    /// since it was read where `over`, but never over a change since that —
    /// and says why not where it is not.
    fn save_at(&mut self, at: usize, over: bool) -> Option<String> {
        let buffer = self.buffers.get_mut(at)?;
        let Some(Content::Text(text)) = buffer.content() else {
            return Some("Only a file read as text can be saved".to_owned());
        };
        if buffer.is_saving() {
            return Some(format!("{} is being saved", buffer.path()));
        }
        if !buffer.is_dirty() && buffer.disk().is_none() {
            return Some(format!("{} has nothing to save", buffer.path()));
        }
        let base = match (over, buffer.disk()) {
            (true, Some(disk)) => disk.version.clone(),
            (true, None) | (false, _) => buffer.version.clone(),
        };
        self.saves.push(Save {
            path: buffer.path().to_owned(),
            bytes: text.bytes(),
            base,
        });
        buffer.history.save_sent();
        None
    }

    /// Every file open with unsaved edits asked to be saved.
    pub(crate) fn save_all(&mut self) {
        for at in 0..self.buffers.len() {
            if self.buffers.get(at).is_some_and(Buffer::is_dirty) {
                let _ = self.save_at(at, false);
            }
        }
    }

    /// The file at `path` written over what it holds on disk now, which
    /// changed since it was read — but not over anything that changes after
    /// that.
    pub(crate) fn overwrite(&mut self, path: &str) {
        if let Some(at) = self.buffers.iter().position(|buffer| buffer.path == path)
            && let Some(said) = self.save_at(at, true)
        {
            self.said = Some(said);
        }
    }

    /// The file at `path` given what it holds on disk now in place of its
    /// edits, which are gone.
    pub(crate) fn take_disk(&mut self, path: &str) {
        if let Some(buffer) = self.buffer_mut(path) {
            buffer.take_disk();
        }
    }

    /// What the file at `path` holds on disk and what its buffer holds, as
    /// their lines, where both are text.
    pub(crate) fn both_sides(&self, path: &str) -> Option<(Vec<String>, Vec<String>)> {
        let buffer = self.buffers.iter().find(|buffer| buffer.path == path)?;
        let Some(Content::Text(disk)) = buffer.disk().map(|disk| &disk.content) else {
            return None;
        };
        Some((disk.lines().to_vec(), buffer.lines().to_vec()))
    }

    /// The saves asked for since this was last asked, for the loop to hand
    /// the reader.
    pub(crate) fn take_saves(&mut self) -> Vec<Save> {
        std::mem::take(&mut self.saves)
    }

    /// Hands in what became of a save, and returns it for the shell to tell
    /// the operator, or ask them about. A save of a file since closed is
    /// dropped.
    pub(crate) fn saved(&mut self, saved: Saved) -> Option<SaveNews> {
        let buffer = self.buffer_mut(&saved.path)?;
        Some(match saved.outcome {
            Outcome::Written(version) => {
                buffer.version = Some(version);
                buffer.disk = None;
                buffer.history.save_written();
                // What the last commit does not hold moved with the write,
                // and the parts Logos reads in it may have.
                self.heads.push(saved.path.clone());
                self.decided.want_marks(&saved.path);
                SaveNews::Written(saved.path)
            }
            Outcome::Changed { now, version } => {
                buffer.history.save_not_written();
                buffer.disk = Some(buffer::Disk {
                    content: now,
                    version,
                });
                SaveNews::Changed(saved.path)
            }
            Outcome::Refused(why) => {
                buffer.history.save_not_written();
                SaveNews::Refused(saved.path, why)
            }
        })
    }

    /// The paths of the files open with unsaved edits.
    pub(crate) fn unsaved(&self) -> Vec<&str> {
        self.buffers
            .iter()
            .filter(|buffer| buffer.is_dirty())
            .map(Buffer::path)
            .collect()
    }

    /// Whether a save is on its way.
    pub(crate) fn saving(&self) -> bool {
        self.buffers.iter().any(Buffer::is_saving)
    }

    /// Says on the bar how many lines of `pasted` past its first, which a
    /// query took, were left out — those with something on them — as the
    /// composer says what it left out of a paste.
    fn say_lines_left_out(&mut self, pasted: &str) {
        let left_out = pasted
            .lines()
            .skip(1)
            .filter(|line| !line.trim().is_empty())
            .count();
        let said = match left_out {
            0 => return,
            1 => "1 line was left out of the paste".to_owned(),
            n => format!("{n} lines were left out of the paste"),
        };
        self.said = Some(format!("{said}: a query is one line"));
    }

    /// Says why Logos cannot be asked here, or that it can.
    pub(crate) fn set_logos_absent(&mut self, absent: Option<String>) {
        self.decided.set_absent(absent);
    }

    /// What the Editor asks Logos since the loop last asked.
    pub(crate) fn take_logos_asks(&mut self) -> Vec<crate::logos::Asked> {
        self.decided.take_asks()
    }

    /// Takes in Logos' `answer` where it is the Editor's, and hands it back
    /// otherwise.
    pub(crate) fn logos_answered(
        &mut self,
        answer: crate::logos::Answer,
    ) -> Option<crate::logos::Answer> {
        let buffers = &self.buffers;
        if let crate::logos::Answer::Withdrawn { .. } = &answer {
            // A file with unsaved edits asks as it is saved.
            for buffer in buffers.iter().filter(|buffer| !buffer.is_dirty()) {
                self.decided.want_marks(&buffer.path);
            }
        }
        self.decided.answered(answer, |path| {
            buffers
                .iter()
                .any(|buffer| buffer.path == path && !buffer.is_dirty())
        })
    }

    /// The card open beside the file shown, where one is.
    pub(crate) fn card(&self) -> Option<&decided::Card> {
        self.decided.card()
    }

    /// Opens the card of the part under the cursor of the file shown.
    fn open_card(&mut self) {
        let Some(buffer) = self.shown() else {
            return;
        };
        let (path, line) = (buffer.path.clone(), buffer.line);
        if let Err(why) = self.decided.open_card(&path, line) {
            self.said = Some(why);
        }
    }

    /// A key while the card is open and the file is read: Esc or `l` closes
    /// it, `d` turns the detail on or off, and the page keys
    /// scroll it. Any other key is the file's, and a file being edited
    /// takes every key, as typing.
    fn on_card_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers != KeyModifiers::NONE {
            return false;
        }
        let Some(card) = self.decided.card_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('l') => self.decided.close_card(),
            KeyCode::Char('d') => {
                card.all = !card.all;
                card.scroll = 0;
            }
            KeyCode::PageDown => card.scroll = card.scroll.saturating_add(5),
            KeyCode::PageUp => card.scroll = card.scroll.saturating_sub(5),
            _ => return false,
        }
        true
    }

    /// What the Editor has to say since this was last asked.
    pub(crate) fn take_said(&mut self) -> Option<String> {
        self.said.take()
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

    /// The path under quick open's cursor, where it is up and shows one.
    fn quick_path(&self) -> Option<String> {
        let quick = self.quick.as_ref()?;
        let at = *quick.shown.get(quick.cursor)?;
        self.files.get(at).cloned()
    }

    /// Matches quick open's query again against the list just taken in, its
    /// cursor back on `under` where that is still shown: what it held were
    /// places in the list before, which name other paths in this one.
    fn rematch_quick(&mut self, under: Option<&str>) {
        let Some(quick) = self.quick.as_mut() else {
            return;
        };
        quick.letters.clear();
        quick.matched = None;
        self.refilter();
        let Some(quick) = self.quick.as_mut() else {
            return;
        };
        if let Some(at) = under.and_then(|under| {
            quick
                .shown
                .iter()
                .position(|&at| self.files.get(at).is_some_and(|path| path == under))
        }) {
            quick.cursor = at;
        }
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

    /// Ctrl+W: the file shown closed, as [`Editor::close_at`] closes it.
    fn close_current(&mut self) {
        self.close_at(self.current);
    }

    /// The file open `at` closed — Ctrl+W or a click on its `×`. Where it
    /// has unsaved edits, it is shown and closed only when asked again
    /// straight after, the first time saying so, so the edits dropped are
    /// the ones on screen.
    fn close_at(&mut self, at: usize) {
        let Some(buffer) = self.buffers.get(at) else {
            return;
        };
        if buffer.is_dirty() && self.closing.as_deref() != Some(buffer.path()) {
            let path = buffer.path().to_owned();
            self.said = Some(format!(
                "{path} has unsaved edits: Ctrl+W or its × again closes it without saving, \
                 Ctrl+S saves it"
            ));
            self.show(at);
            self.closing = Some(path);
            return;
        }
        self.closing = None;
        let closed = self.buffers.remove(at);
        self.head.forget(&closed.path);
        self.decided.forget(&closed.path);
        if at == self.current {
            self.find = None;
            if self.side == Side::Editing {
                self.side = Side::Buffer;
            }
        }
        if at < self.current {
            self.current -= 1;
        }
        self.current = self.current.min(self.buffers.len().saturating_sub(1));
        if self.buffers.is_empty() {
            self.side = Side::Tree;
        }
    }

    /// Shows the file open `at`, to be read where it is not the one shown
    /// already, and gives it the keyboard.
    fn show(&mut self, at: usize) {
        if at != self.current || self.side == Side::Tree {
            self.find = None;
            self.side = Side::Buffer;
        }
        self.current = at;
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
        if self.side == Side::Editing {
            self.side = Side::Buffer;
        }
    }

    fn switch_side(&mut self) {
        self.side = match self.side {
            Side::Tree if !self.buffers.is_empty() => Side::Buffer,
            Side::Tree | Side::Buffer | Side::Editing => Side::Tree,
        };
    }

    /// `e` in a file being read: what is typed goes into it from now on,
    /// where it is text; otherwise why it cannot be.
    fn start_editing(&mut self) {
        let Some(buffer) = self.shown() else {
            return;
        };
        if buffer.is_editable() {
            self.side = Side::Editing;
            return;
        }
        let why = match buffer.content() {
            None => "it is still being read",
            Some(_) => "it is not text the Editor can edit",
        };
        self.said = Some(format!("{} cannot be edited: {why}", buffer.path()));
    }

    /// Enter on the tree's row: a directory opens or folds, a file opens.
    fn enter_row(&mut self) {
        match self.rows().get(self.tree_cursor).copied().cloned() {
            Some(Node::Dir(dir)) => {
                let folded = self.is_folded(&dir.path);
                self.set_folded(&dir.path, !folded);
            }
            Some(Node::File { at, .. }) => {
                if let Some(path) = self.file_at(at).map(str::to_owned) {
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
            Some(Node::Dir(dir)) if !self.is_folded(&dir.path) => {
                self.tree_cursor = (self.tree_cursor + 1).min(self.row_count().saturating_sub(1));
            }
            Some(Node::Dir(dir)) => self.set_folded(&dir.path, false),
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
                Node::Dir(dir) if !self.is_folded(&dir.path) => (Some(dir.path.clone()), 0),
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
            (Some(dir), _) => self.set_folded(&dir, true),
            (None, Some(parent)) => self.tree_cursor = parent,
            (None, None) => {}
        }
    }

    /// Opens every directory `path` is under, and puts the tree's cursor on
    /// its row: each directory by the path up to one of its slashes, which
    /// is how the tree names a directory, joined or not.
    fn reveal(&mut self, path: &str) {
        for (at, _) in path.match_indices('/') {
            if let Some(dir) = path.get(..=at) {
                self.set_folded(dir, false);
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
            Node::File { at, .. } => self.file_at(*at).map(str::to_owned),
        }
    }

    /// The row the file or directory at `path` is drawn on, where it is.
    fn row_of(&self, path: &str) -> Option<usize> {
        self.rows().iter().position(|node| match node {
            Node::Dir(dir) => dir.path == path,
            Node::File { at, .. } => self.file_at(*at) == Some(path),
        })
    }
}

/// Which files the Editor's tree lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TreeView {
    /// Every file the repository lists.
    #[default]
    All,
    /// Only the files the working tree changed, as the Changes pane lists
    /// them.
    Changes,
}

/// An edit a key asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edit {
    Type(char),
    Break,
    Back,
    On,
    Indent,
    Outdent,
    Comment,
    Undo,
    Redo,
    SelectAll,
    LetGo,
    Cut,
    Paste,
}

/// What the bar says where an edit would give a file more lines than the
/// Editor holds.
const TOO_MANY_LINES: &str = "Not made: the file would hold more lines than the Editor opens";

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

/// The lines that differ between `disk`, what a file holds on disk, and
/// `edited`, what the Editor holds of it, as a page reads them: each run of
/// lines taken out or put in, `−` and `+`, under the number of the line it
/// starts at, with up to [`COMPARED_CONTEXT`] lines that are the same around
/// it, the lines between runs left out.
///
/// Every line is shown as the Editor shows it, its controls drawn rather
/// than sent to the terminal. Where the two are too different to compare
/// within a moment, the page says so.
pub(crate) fn compared(
    disk: &[String],
    edited: &[String],
) -> Vec<Vec<(String, crate::detail::Tone)>> {
    use crate::detail::Tone;
    use niobe_core::diff::Line;

    let (old, new) = (disk.join("\n"), edited.join("\n"));
    if old == new {
        return vec![vec![("The two are the same.".to_owned(), Tone::Dim)]];
    }
    let Some(lines) = niobe_core::diff::replacement_lines(&old, &new) else {
        return vec![vec![(
            "The two differ too much to compare here.".to_owned(),
            Tone::Failed,
        )]];
    };
    let near = |at: usize| {
        let from = at.saturating_sub(COMPARED_CONTEXT);
        lines
            .get(from..=(at + COMPARED_CONTEXT).min(lines.len().saturating_sub(1)))
            .unwrap_or_default()
            .iter()
            .any(|line| !matches!(line, Line::Context(_)))
    };
    let mut rows = Vec::new();
    let mut number = 1usize;
    let mut skipped = true;
    for (at, line) in lines.iter().enumerate() {
        let shown =
            |mark: &str, text: &str| format!("{mark} {}", crate::text::controls_shown(text));
        if near(at) {
            if skipped {
                rows.push(vec![(format!("line {number}"), Tone::Hint)]);
            }
            skipped = false;
            rows.push(vec![match line {
                Line::Context(text) => (shown(" ", text), Tone::Dim),
                Line::Removed(text) => (shown("−", text), Tone::Removed),
                Line::Added(text) => (shown("+", text), Tone::Added),
            }]);
        } else {
            skipped = true;
        }
        if !matches!(line, Line::Removed(_)) {
            number += 1;
        }
    }
    rows
}

/// The lines that are the same shown around a run that differs.
const COMPARED_CONTEXT: usize = 2;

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
    use crate::app::WorkingFile;
    use crate::files::Version;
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
        let listed = files(list);
        editor.list(
            (&listed, &std::sync::Arc::new(Tree::of(&listed))),
            (&std::sync::Arc::default(), 1),
            1,
        );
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
                Node::File { at, .. } => editor.file_at(*at).unwrap_or_default().to_owned(),
            })
            .collect()
    }

    /// `editor` handed `list` and `working` as the `listing`th list.
    fn relist(editor: &mut Editor, list: &[&str], working: &[WorkingFile], listing: u64) {
        let listed = files(list);
        editor.list(
            (&listed, &std::sync::Arc::new(Tree::of(&listed))),
            (
                &std::sync::Arc::new(crate::app::Worked::of(working)),
                listing,
            ),
            listing,
        );
    }

    fn read(editor: &mut Editor, path: &str, held: &str) {
        assert_eq!(editor.take_asked(), [path]);
        landed(editor, path, held, None);
    }

    /// `held` arrives as what the file at `path` holds, at the tick `now`.
    fn landed(editor: &mut Editor, path: &str, held: &str, now: Option<Instant>) {
        editor.opened(
            Opened {
                version: None,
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
            was: None,
            added: Some(1),
            removed: Some(0),
            new: false,
        }
    }

    /// The working tree's entry for a file git sees as moved from `from` to
    /// `to`, adding six lines and removing three.
    fn renamed(from: &str, to: &str) -> WorkingFile {
        WorkingFile {
            path: to.to_owned(),
            was: Some(from.to_owned()),
            added: Some(6),
            removed: Some(3),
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

    /// The Editor over `a.rs`, open and read as `held`, which is version
    /// `v1`, and `e` pressed to edit it.
    fn editing(held: &str) -> Editor {
        let mut editor = viewing(held);
        assert!(editor.on_key(key(KeyCode::Char('e'))), "e was taken");
        assert_eq!(editor.side(), Side::Editing);
        editor
    }

    /// The Editor over `a.rs`, open and read as `held`, which is version
    /// `v1`, as a file opens: to be read.
    fn viewing(held: &str) -> Editor {
        let mut editor = listed(&["a.rs", "b.rs"]);
        editor.open("a.rs");
        assert_eq!(editor.take_asked(), ["a.rs"]);
        editor.opened(
            Opened {
                path: "a.rs".to_owned(),
                content: Content::of("a.rs", held.as_bytes().to_vec()),
                version: Some(Version::new("v1".to_owned())),
            },
            None,
        );
        editor
    }

    fn text_of(editor: &Editor) -> String {
        match editor.shown().and_then(Buffer::content) {
            Some(Content::Text(text)) => String::from_utf8(text.bytes()).expect("text"),
            other => panic!("not text: {other:?}"),
        }
    }

    fn written(path: &str, version: &str) -> Saved {
        Saved {
            changed: None,
            path: path.to_owned(),
            outcome: Outcome::Written(Version::new(version.to_owned())),
        }
    }

    fn shift(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::SHIFT)
    }

    /// What the session before kept of `a.rs`: `bytes`, edited over `v1`.
    fn kept(bytes: &[u8]) -> crate::files::Unsaved {
        crate::files::Unsaved {
            path: "a.rs".to_owned(),
            bytes: bytes.to_vec(),
            base: Some(Version::new("v1".to_owned())),
        }
    }

    /// The Editor handed `kept` to recover, and `a.rs` read as `content`.
    fn recovered_over(kept: crate::files::Unsaved, content: Content) -> Editor {
        let mut editor = listed(&["a.rs"]);
        editor.recover(vec![kept]);
        assert_eq!(editor.take_asked(), ["a.rs"]);
        editor.opened(
            Opened {
                path: "a.rs".to_owned(),
                content,
                version: None,
            },
            None,
        );
        editor
    }

    #[test]
    fn kept_edits_to_a_file_that_is_not_text_or_not_there_now_are_held_over_it_unsaved() {
        for read in [
            Content::Unreadable("it is not there".to_owned()),
            Content::Binary { bytes: 3 },
        ] {
            let mut editor = recovered_over(kept(b"mine\n"), read.clone());
            assert_eq!(text_of(&editor), "mine\n", "{read:?}");
            assert_eq!(editor.unsaved_texts(), [kept(b"mine\n")], "{read:?}");
            assert_eq!(
                editor
                    .shown()
                    .and_then(Buffer::disk)
                    .map(|disk| &disk.content),
                Some(&read),
                "what the file is now is what it changed to on disk"
            );
            assert!(
                editor
                    .take_said()
                    .is_some_and(|said| said.contains("are back")),
                "{read:?}"
            );
            editor.on_key(ctrl('s'));
            assert_eq!(
                editor.take_saves().first().map(|save| save.base.clone()),
                Some(kept(b"mine\n").base),
                "written only over what they were edited from, so a change is asked about"
            );
        }
    }

    #[test]
    fn kept_edits_the_editor_cannot_hold_as_text_are_kept_again_and_said_so() {
        let mut editor = recovered_over(kept(b"a\0b"), Content::of("a.rs", b"theirs\n".to_vec()));
        assert_eq!(text_of(&editor), "theirs\n", "the file as it is");
        assert_eq!(editor.unsaved_texts(), [kept(b"a\0b")]);
        assert!(
            editor
                .take_said()
                .is_some_and(|said| said.contains("kept for the next session")
                    && said.contains("edits to it unsaved, which are kept instead")),
            "and that edits left unsaved here take their place"
        );
    }

    #[test]
    fn edits_left_unsaved_over_kept_edits_that_were_not_text_are_kept_in_their_place() {
        let mut editor = recovered_over(kept(b"a\0b"), Content::of("a.rs", b"theirs\n".to_vec()));
        assert!(editor.on_key(key(KeyCode::Char('e'))), "e was taken");
        typed(&mut editor, "mine");
        assert_eq!(
            editor.unsaved_texts(),
            [crate::files::Unsaved {
                path: "a.rs".to_owned(),
                bytes: b"minetheirs\n".to_vec(),
                base: None,
            }],
            "the session after keeps one entry per path, the last written: the bytes the \
             Editor could not hold must not replace the edits made over the file since"
        );
        editor.on_key(ctrl('z'));
        assert!(
            editor.unsaved().is_empty(),
            "one word typed is one step undone"
        );
        assert_eq!(
            editor.unsaved_texts(),
            [kept(b"a\0b")],
            "with nothing of the operator's unsaved, the kept bytes are all there is"
        );
    }

    #[test]
    fn edits_kept_for_a_file_already_open_with_edits_do_not_replace_them() {
        let mut editor = editing("theirs\n");
        typed(&mut editor, "mine ");
        editor.recover(vec![kept(b"older\n")]);
        assert_eq!(
            editor.unsaved_texts(),
            [crate::files::Unsaved {
                path: "a.rs".to_owned(),
                bytes: b"mine theirs\n".to_vec(),
                base: Some(Version::new("v1".to_owned())),
            }]
        );
    }

    #[test]
    fn kept_edits_whose_file_was_never_read_are_kept_again() {
        let mut editor = listed(&["a.rs"]);
        editor.recover(vec![kept(b"mine\n")]);
        assert_eq!(editor.unsaved_texts(), [kept(b"mine\n")]);
    }

    #[test]
    fn what_the_last_commit_does_not_hold_is_asked_after_a_read_and_a_save_and_moves_with_edits() {
        use niobe_core::diff::{Mark, line_hash};

        let mut editor = editing("one\ntwo\n");
        assert_eq!(editor.take_head_requests(), ["a.rs"]);
        editor.headed(crate::files::Headed {
            path: "a.rs".to_owned(),
            marks: Ok(vec![Mark::Added {
                start: 2,
                lines: vec![line_hash("two")],
            }]),
        });
        editor.on_key(key(KeyCode::Enter));
        let head = editor.shown_with_marks().map(|shown| shown.head.to_vec());
        assert_eq!(
            head,
            Some(vec![Mark::Added {
                start: 3,
                lines: vec![line_hash("two")],
            }]),
            "carried down with the line broken above it"
        );

        editor.headed(crate::files::Headed {
            path: "a.rs".to_owned(),
            marks: Ok(Vec::new()),
        });
        let head = editor.shown_with_marks().map(|shown| shown.head.to_vec());
        assert_eq!(
            head.map(|marks| marks.len()),
            Some(1),
            "an answer for the disk is passed over while edits are unsaved"
        );

        editor.on_key(ctrl('s'));
        let saves = editor.take_saves();
        assert_eq!(saves.len(), 1);
        editor.saved(Saved {
            changed: None,
            path: "a.rs".to_owned(),
            outcome: Outcome::Written(Version::new("v2".to_owned())),
        });
        assert_eq!(
            editor.take_head_requests(),
            ["a.rs"],
            "asked again once written"
        );
    }

    #[test]
    fn where_logos_cannot_be_asked_the_first_file_opened_says_so_and_its_landing_says_nothing() {
        let mut editor = listed(&["a.rs", "b.rs"]);
        editor.set_logos_absent(Some("Logos is not installed.".to_owned()));

        editor.open("a.rs");
        assert_eq!(
            editor.take_said().as_deref(),
            Some("No decisions are marked: Logos is not installed."),
            "said with the key that opened it"
        );
        editor.opened(
            Opened {
                path: "a.rs".to_owned(),
                content: Content::of("a.rs", b"one\n".to_vec()),
                version: Some(Version::new("v1".to_owned())),
            },
            None,
        );
        assert_eq!(
            editor.take_said(),
            None,
            "a file landing on a later tick leaves the foot to the keys since"
        );
        editor.open("b.rs");
        assert_eq!(editor.take_said(), None, "said once");
        assert_eq!(editor.take_logos_asks(), []);
    }

    #[test]
    fn logos_is_asked_for_a_files_marks_once_read_and_again_once_a_save_is_written() {
        use crate::logos::Asked;

        let mut editor = editing("one\n");
        assert_eq!(editor.take_logos_asks(), [Asked::Marks("a.rs".to_owned())]);
        editor.on_key(key(KeyCode::Char('x')));
        assert_eq!(editor.take_logos_asks(), [], "an edit asks nothing");

        editor.on_key(ctrl('s'));
        assert_eq!(editor.take_saves().len(), 1);
        assert_eq!(editor.take_logos_asks(), [], "nor a save not yet written");
        editor.saved(Saved {
            changed: None,
            path: "a.rs".to_owned(),
            outcome: Outcome::Written(Version::new("v2".to_owned())),
        });
        assert_eq!(
            editor.take_logos_asks(),
            [Asked::Marks("a.rs".to_owned())],
            "asked again once written"
        );
    }

    fn found_beta(id: u64) -> crate::files::Searched {
        let found = |path: &str, line: usize, text: &str| crate::files::Match {
            path: path.to_owned(),
            line,
            text: text.to_owned(),
        };
        crate::files::Searched {
            id,
            matches: Ok(vec![found("a.rs", 1, "beta"), found("b.rs", 3, "a beta")]),
            files: vec![
                ("a.rs".to_owned(), Some(Version::new("v1".to_owned()))),
                ("b.rs".to_owned(), Some(Version::new("b1".to_owned()))),
            ],
            cut: false,
        }
    }

    #[test]
    fn a_search_of_the_repository_is_asked_off_the_loop_and_opens_a_line_found_at_it() {
        let mut editor = editing("beta\n");
        editor.on_key(ctrl('e'));
        for c in "beta".chars() {
            editor.on_key(key(KeyCode::Char(c)));
        }
        editor.on_key(key(KeyCode::Enter));
        assert_eq!(
            editor.take_searches(),
            [crate::files::Search {
                id: 1,
                query: "beta".to_owned()
            }]
        );
        assert!(editor.grep().is_some_and(super::grep::Grep::searching));
        editor.searched(found_beta(0));
        assert!(
            editor.grep().is_some_and(|grep| grep.found().is_none()),
            "an older search is passed over"
        );
        editor.searched(found_beta(1));
        assert!(editor.grep().and_then(super::grep::Grep::found).is_some());

        editor.on_key(key(KeyCode::Down));
        editor.on_key(key(KeyCode::Enter));
        assert!(editor.grep().is_none(), "closed once a line is opened");
        assert_eq!(editor.take_asked(), ["b.rs"]);
        editor.opened(
            Opened {
                path: "b.rs".to_owned(),
                content: Content::of("b.rs", b"one\ntwo\na beta\n".to_vec()),
                version: Some(Version::new("b1".to_owned())),
            },
            None,
        );
        assert_eq!(
            editor.shown().map(Buffer::cursor),
            Some((2, 0)),
            "at the line found"
        );
    }

    #[test]
    fn a_replacement_skips_a_file_with_unsaved_edits_and_reads_again_one_it_wrote() {
        let mut editor = editing("beta\n");
        editor.open("b.rs");
        assert_eq!(editor.take_asked(), ["b.rs"]);
        editor.opened(
            Opened {
                path: "b.rs".to_owned(),
                content: Content::of("b.rs", b"one\ntwo\na beta\n".to_vec()),
                version: Some(Version::new("b1".to_owned())),
            },
            None,
        );
        editor.on_key(key(KeyCode::Char('e')));
        editor.on_key(key(KeyCode::Char('x')));
        assert_eq!(editor.unsaved(), ["b.rs"]);

        editor.on_key(ctrl('e'));
        for c in "beta".chars() {
            editor.on_key(key(KeyCode::Char(c)));
        }
        editor.on_key(key(KeyCode::Enter));
        let _ = editor.take_searches();
        editor.searched(found_beta(1));
        editor.on_key(key(KeyCode::Tab));
        for c in "gamma".chars() {
            editor.on_key(key(KeyCode::Char(c)));
        }
        editor.on_key(ctrl('r'));
        assert_eq!(
            editor.take_replaces(),
            [crate::files::Replace {
                query: "beta".to_owned(),
                with: "gamma".to_owned(),
                files: vec![("a.rs".to_owned(), Version::new("v1".to_owned()))],
            }],
            "never under the edits of a file open with them"
        );
        let _ = editor.take_said();
        let _ = editor.take_refreshes();
        editor.replaced(crate::files::Replaced {
            changed: None,
            path: "a.rs".to_owned(),
            outcome: Ok(1),
        });
        let said = editor.take_said().expect("said once every file answered");
        assert!(said.starts_with("Replaced 1 in 1 file"), "{said}");
        assert!(
            said.contains("not b.rs: it has unsaved edits here"),
            "{said}"
        );
        assert_eq!(
            editor.take_refreshes(),
            ["a.rs"],
            "the file written is read again"
        );
    }

    #[test]
    fn ctrl_k_names_the_lines_selected_or_the_cursors_as_the_cli_reads_a_mention() {
        let mut editor = editing("one\ntwo\nthree\nfour\n");
        editor.on_key(ctrl('k'));
        assert_eq!(editor.take_mention().as_deref(), Some("@a.rs#L1"));
        assert_eq!(editor.take_mention(), None, "once");

        editor.on_key(key(KeyCode::Down));
        editor.on_key(shift(KeyCode::Down));
        editor.on_key(shift(KeyCode::End));
        editor.on_key(ctrl('k'));
        assert_eq!(editor.take_mention().as_deref(), Some("@a.rs#L2-3"));

        editor.on_key(key(KeyCode::Home));
        editor.on_key(shift(KeyCode::Down));
        editor.on_key(ctrl('k'));
        assert_eq!(
            editor.take_mention().as_deref(),
            Some("@a.rs#L3"),
            "a selection that ends at the start of a line does not name that line"
        );
        assert_eq!(
            text_of(&editor),
            "one\ntwo\nthree\nfour\n",
            "nothing changed"
        );
    }

    /// The CLI attaches a mention's lines from the file on disk, so lines
    /// named while the file shown holds unsaved edits are not the lines the
    /// operator sees: Ctrl+K names none until the file is saved, and says so.
    #[test]
    fn ctrl_k_names_no_lines_of_a_file_with_unsaved_edits_until_it_is_saved() {
        let mut editor = editing("one\ntwo\n");
        typed(&mut editor, "zero\n");
        editor.on_key(ctrl('k'));
        assert_eq!(editor.take_mention(), None, "nothing named");
        let said = editor.take_said().expect("why is said");
        assert!(said.contains("unsaved edits"), "{said}");
        assert!(said.contains("Ctrl+S"), "{said}");
        assert_eq!(editor.unsaved(), ["a.rs"], "nothing was saved for it");
        assert!(editor.take_saves().is_empty(), "nothing was saved for it");

        editor.on_key(ctrl('s'));
        assert_eq!(editor.take_saves().len(), 1);
        editor.on_key(ctrl('k'));
        assert_eq!(
            editor.take_mention(),
            None,
            "nor while the save is on its way"
        );
        let _ = editor.take_said();
        let _ = editor.saved(written("a.rs", "v2"));
        editor.on_key(ctrl('k'));
        assert_eq!(
            editor.take_mention().as_deref(),
            Some("@a.rs#L2"),
            "the line the cursor is on, as the file on disk holds it"
        );
    }

    #[test]
    fn ctrl_k_names_no_lines_of_edits_the_session_before_left_unsaved() {
        let mut editor = recovered_over(kept(b"mine\n"), Content::of("a.rs", b"theirs\n".to_vec()));
        let _ = editor.take_said();
        assert!(editor.side().is_file(), "the file has the keyboard");
        assert_eq!(text_of(&editor), "mine\n");
        editor.on_key(ctrl('k'));
        assert_eq!(editor.take_mention(), None);
        assert!(
            editor
                .take_said()
                .is_some_and(|said| said.contains("Ctrl+S")),
            "why is said"
        );
    }

    #[test]
    fn a_mention_of_a_path_the_cli_reads_quoted_carries_its_lines_inside_the_quotes() {
        assert_eq!(
            crate::mention::of_lines("dir with space/a b.rs", 3, 4).as_deref(),
            Some("@\"dir with space/a b.rs#L3-4\"")
        );
        assert_eq!(
            crate::mention::of_lines("a.rs", 7, 7).as_deref(),
            Some("@a.rs#L7")
        );
        assert_eq!(
            crate::mention::of_lines("odd#L2.rs", 1, 1),
            None,
            "a path the CLI would cut at its # is named in no form"
        );
    }

    #[test]
    fn a_key_typed_into_a_file_edits_it_and_ctrl_s_saves_it_from_the_version_it_was_read_as() {
        let mut editor = editing("fn a() {}\n");
        typed(&mut editor, "// ");
        assert_eq!(text_of(&editor), "// fn a() {}\n");
        assert_eq!(editor.unsaved(), ["a.rs"]);

        assert!(editor.on_key(ctrl('s')));
        let saves = editor.take_saves();
        assert_eq!(
            saves,
            [Save {
                path: "a.rs".to_owned(),
                bytes: b"// fn a() {}\n".to_vec(),
                base: Some(Version::new("v1".to_owned())),
            }]
        );
        assert!(editor.saving());
        assert_eq!(
            editor.saved(written("a.rs", "v2")),
            Some(SaveNews::Written("a.rs".to_owned()))
        );
        assert!(editor.unsaved().is_empty());
        assert!(!editor.saving());

        editor.on_key(ctrl('s'));
        assert!(editor.take_saves().is_empty(), "nothing left to save");
        assert_eq!(
            editor.take_said().as_deref(),
            Some("a.rs has nothing to save")
        );
        typed(&mut editor, "x");
        editor.on_key(ctrl('s'));
        assert_eq!(
            editor
                .take_saves()
                .first()
                .and_then(|save| save.base.clone()),
            Some(Version::new("v2".to_owned())),
            "the version it was last saved as"
        );
    }

    #[test]
    fn a_save_refused_for_a_change_on_disk_keeps_the_edits_and_offers_either_side() {
        let mut editor = editing("one\n");
        typed(&mut editor, "mine ");
        editor.on_key(ctrl('s'));
        let _ = editor.take_saves();
        let theirs = Content::of("a.rs", b"one\ntheirs\n".to_vec());
        let news = editor.saved(Saved {
            changed: None,
            path: "a.rs".to_owned(),
            outcome: Outcome::Changed {
                now: theirs,
                version: Some(Version::new("v9".to_owned())),
            },
        });
        assert_eq!(news, Some(SaveNews::Changed("a.rs".to_owned())));
        assert_eq!(text_of(&editor), "mine one\n", "the edits are kept");
        assert_eq!(
            editor.both_sides("a.rs"),
            Some((
                vec!["one".to_owned(), "theirs".to_owned()],
                vec!["mine one".to_owned()]
            ))
        );

        editor.overwrite("a.rs");
        assert_eq!(
            editor
                .take_saves()
                .first()
                .and_then(|save| save.base.clone()),
            Some(Version::new("v9".to_owned())),
            "over what the file holds now, and nothing newer"
        );
        let _ = editor.saved(Saved {
            changed: None,
            path: "a.rs".to_owned(),
            outcome: Outcome::Refused("disk full".to_owned()),
        });
        editor.take_disk("a.rs");
        assert_eq!(text_of(&editor), "one\ntheirs\n");
        assert!(editor.unsaved().is_empty(), "the edits are gone");
    }

    /// A save is answered on a later tick, and the file holds what it wrote
    /// from then on — so an edit undone while it is on its way leaves the
    /// buffer holding what the file will not.
    #[test]
    fn an_edit_undone_while_its_save_is_on_its_way_reads_unsaved_before_and_after_it_lands() {
        let mut editor = editing("one\n");
        typed(&mut editor, "x");
        editor.on_key(ctrl('s'));
        assert_eq!(editor.take_saves().len(), 1);
        editor.on_key(ctrl('z'));
        assert_eq!(text_of(&editor), "one\n");
        assert_eq!(
            editor.unsaved(),
            ["a.rs"],
            "the file is being written as xone"
        );
        assert_eq!(
            editor.saved(written("a.rs", "v2")),
            Some(SaveNews::Written("a.rs".to_owned()))
        );
        assert_eq!(editor.unsaved(), ["a.rs"], "the file holds xone");
        editor.on_key(ctrl('y'));
        assert_eq!(text_of(&editor), "xone\n");
        assert!(editor.unsaved().is_empty(), "done again to what was saved");
        editor.on_key(ctrl('z'));
        assert_eq!(editor.unsaved(), ["a.rs"]);
    }

    #[test]
    fn a_character_typed_while_a_save_is_on_its_way_undoes_back_to_what_it_saved() {
        let mut editor = editing("one\n");
        typed(&mut editor, "x");
        editor.on_key(ctrl('s'));
        let _ = editor.take_saves();
        typed(&mut editor, "y");
        let _ = editor.saved(written("a.rs", "v2"));
        assert_eq!(editor.unsaved(), ["a.rs"]);
        editor.on_key(ctrl('z'));
        assert_eq!(text_of(&editor), "xone\n", "not joined to the word saved");
        assert!(editor.unsaved().is_empty(), "what the file holds");
    }

    #[test]
    fn an_edit_undone_once_its_save_landed_reads_unsaved_and_done_again_reads_saved() {
        let mut editor = editing("one\n");
        typed(&mut editor, "x");
        editor.on_key(ctrl('s'));
        let _ = editor.take_saves();
        let _ = editor.saved(written("a.rs", "v2"));
        editor.on_key(ctrl('z'));
        assert_eq!(editor.unsaved(), ["a.rs"]);
        editor.on_key(ctrl('y'));
        assert!(editor.unsaved().is_empty());
    }

    #[test]
    fn a_save_the_file_did_not_take_leaves_an_edit_undone_meanwhile_reading_as_the_file_does() {
        let mut editor = editing("one\n");
        typed(&mut editor, "x");
        editor.on_key(ctrl('s'));
        let _ = editor.take_saves();
        editor.on_key(ctrl('z'));
        let _ = editor.saved(Saved {
            changed: None,
            path: "a.rs".to_owned(),
            outcome: Outcome::Refused("disk full".to_owned()),
        });
        assert!(
            editor.unsaved().is_empty(),
            "the file still holds what it was read as"
        );
        editor.on_key(ctrl('y'));
        assert_eq!(editor.unsaved(), ["a.rs"]);
    }

    #[test]
    fn a_file_read_again_before_its_save_lands_keeps_the_edit_undone_meanwhile() {
        let mut editor = editing("one\n");
        typed(&mut editor, "x");
        editor.on_key(ctrl('s'));
        let _ = editor.take_saves();
        editor.on_key(ctrl('z'));
        editor.opened(
            Opened {
                path: "a.rs".to_owned(),
                content: Content::of("a.rs", b"xone\n".to_vec()),
                version: Some(Version::new("v2".to_owned())),
            },
            None,
        );
        assert_eq!(text_of(&editor), "one\n", "the undo is not read over");
        let _ = editor.saved(written("a.rs", "v2"));
        assert_eq!(editor.unsaved(), ["a.rs"]);
        editor.on_key(ctrl('y'));
        assert_eq!(text_of(&editor), "xone\n");
        assert!(editor.unsaved().is_empty(), "what the file holds");
    }

    #[test]
    fn a_file_with_unsaved_edits_read_again_keeps_them_and_says_what_the_disk_holds() {
        let mut editor = editing("one\n");
        typed(&mut editor, "x");
        let read_again = |editor: &mut Editor, held: &str, version: &str| {
            editor.opened(
                Opened {
                    path: "a.rs".to_owned(),
                    content: Content::of("a.rs", held.as_bytes().to_vec()),
                    version: Some(Version::new(version.to_owned())),
                },
                None,
            );
        };
        read_again(&mut editor, "two\n", "v2");
        assert_eq!(text_of(&editor), "xone\n");
        assert!(editor.shown().and_then(Buffer::disk).is_some());
        read_again(&mut editor, "one\n", "v1");
        assert!(
            editor.shown().and_then(Buffer::disk).is_none(),
            "back to what the edits were made from"
        );
    }

    #[test]
    fn ctrl_w_on_unsaved_edits_closes_only_when_pressed_again() {
        let mut editor = editing("one\n");
        typed(&mut editor, "x");
        editor.on_key(ctrl('w'));
        assert_eq!(editor.buffers().0.len(), 1);
        assert!(
            editor
                .take_said()
                .is_some_and(|said| said.contains("Ctrl+W or its × again"))
        );
        editor.on_key(key(KeyCode::Left));
        editor.on_key(ctrl('w'));
        assert_eq!(
            editor.buffers().0.len(),
            1,
            "another key between starts over"
        );
        editor.on_key(ctrl('w'));
        assert!(editor.buffers().0.is_empty());
    }

    #[test]
    fn a_file_with_unsaved_edits_is_never_closed_to_make_room() {
        let paths: Vec<String> = (0..=MOST_OPEN).map(|n| format!("f{n}.rs")).collect();
        let mut editor = listed(&paths.iter().map(String::as_str).collect::<Vec<_>>());
        editor.open(&paths[0]);
        let _ = editor.take_asked();
        landed(&mut editor, &paths[0], "a\n", None);
        typed(&mut editor, "ex");
        for path in paths.iter().skip(1) {
            editor.open(path);
        }
        let open = editor.open_paths();
        assert_eq!(open.len(), MOST_OPEN);
        assert_eq!(open.first().copied(), Some("f0.rs"), "the edited one stays");
        assert!(!open.contains(&"f1.rs"), "the oldest clean one goes");
    }

    #[test]
    fn shift_selects_and_a_cut_is_pasted_back_with_ctrl_v() {
        let mut editor = editing("alpha beta\n");
        for _ in 0..5 {
            editor.on_key(shift(KeyCode::Right));
        }
        assert_eq!(editor.copy(false).as_deref(), Some("alpha"));
        assert_eq!(editor.take_copied().as_deref(), Some("alpha"));
        editor.on_key(ctrl('x'));
        assert_eq!(text_of(&editor), " beta\n");
        assert_eq!(
            editor.take_copied().as_deref(),
            Some("alpha"),
            "for the clipboard"
        );
        editor.on_key(key(KeyCode::End));
        editor.on_key(ctrl('v'));
        assert!(editor.take_clipboard_ask(), "Ctrl+V asks for the clipboard");
        assert_eq!(
            text_of(&editor),
            " beta\n",
            "and pastes nothing until it is read"
        );
        assert!(editor.paste_kept(), "what was cut here, where it cannot be");
        assert_eq!(text_of(&editor), " betaalpha\n");
        editor.on_key(key(KeyCode::Left));
        assert!(
            editor.copy(false).is_none(),
            "an arrow lets go of the selection"
        );
    }

    #[test]
    fn ctrl_v_with_nothing_cut_here_has_nothing_of_its_own_to_paste() {
        let mut editor = editing("a\n");
        editor.on_key(ctrl('v'));
        assert!(editor.take_clipboard_ask());
        assert!(!editor.paste_kept());
        assert_eq!(text_of(&editor), "a\n");
    }

    #[test]
    fn a_paste_goes_into_the_file_whole_and_into_a_search_as_its_first_line() {
        let mut editor = editing("end\n");
        assert!(editor.on_paste("one\ntwo\n"));
        assert_eq!(text_of(&editor), "one\ntwo\nend\n");
        editor.on_key(ctrl('f'));
        assert!(editor.on_paste("two\nthree"));
        assert_eq!(editor.find().map(Find::query), Some("two"));
        assert_eq!(text_of(&editor), "one\ntwo\nend\n");
    }

    #[test]
    fn tab_indents_in_the_file_and_moves_to_the_file_from_the_tree_and_ctrl_b_goes_either_way() {
        let mut editor = editing("a\n");
        editor.on_key(key(KeyCode::Tab));
        assert_eq!(text_of(&editor), "    a\n");
        editor.on_key(ctrl('b'));
        assert_eq!(editor.side(), Side::Tree);
        editor.on_key(key(KeyCode::Tab));
        assert_eq!(editor.side(), Side::Buffer, "back in the file, to read it");
        editor.on_key(ctrl('b'));
        editor.on_key(ctrl('b'));
        assert_eq!(editor.side(), Side::Buffer);
    }

    #[test]
    fn a_file_opens_to_be_read_and_what_is_typed_there_changes_nothing_but_says_e_edits() {
        let mut editor = viewing("a\n");
        assert_eq!(editor.side(), Side::Buffer);
        assert!(!editor.edits_shown());
        for typed in [
            key(KeyCode::Char('x')),
            key(KeyCode::Enter),
            key(KeyCode::Backspace),
            key(KeyCode::Delete),
            ctrl('v'),
            ctrl('x'),
        ] {
            editor.on_key(typed);
            assert_eq!(text_of(&editor), "a\n", "{typed:?} changed the file");
            let said = editor.take_said().unwrap_or_default();
            assert!(said.contains("e edits"), "{typed:?}: {said:?}");
        }
        assert!(editor.on_paste("pasted"), "a paste is taken, to say so");
        assert_eq!(text_of(&editor), "a\n", "and not put in");
        let said = editor.take_said().unwrap_or_default();
        assert!(said.contains("e edits"), "{said:?}");
    }

    #[test]
    fn tab_moves_between_the_tree_and_a_file_being_read_either_way() {
        let mut editor = viewing("a\n");
        editor.on_key(key(KeyCode::Tab));
        assert_eq!(editor.side(), Side::Tree);
        editor.on_key(key(KeyCode::Tab));
        assert_eq!(editor.side(), Side::Buffer);
        assert_eq!(text_of(&editor), "a\n");
    }

    #[test]
    fn e_edits_the_file_and_esc_lets_go_of_the_selection_then_goes_back_to_reading_it() {
        let mut editor = viewing("ab\n");
        editor.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
        assert!(
            editor.shown().and_then(Buffer::anchor).is_some(),
            "selects while read"
        );
        editor.on_key(key(KeyCode::Char('e')));
        assert_eq!(editor.side(), Side::Editing);
        assert!(editor.edits_shown());
        editor.on_key(key(KeyCode::Esc));
        assert_eq!(editor.side(), Side::Editing, "the first Esc lets go");
        assert!(editor.shown().and_then(Buffer::anchor).is_none());
        editor.on_key(key(KeyCode::Char('x')));
        assert_eq!(text_of(&editor), "axb\n");
        assert!(editor.on_key(key(KeyCode::Esc)));
        assert_eq!(editor.side(), Side::Buffer);
        assert!(
            !editor.on_key(key(KeyCode::Esc)),
            "Esc while reading is the shell's"
        );
    }

    #[test]
    fn showing_another_file_or_leaving_for_the_tree_ends_editing() {
        let mut editor = editing("a\n");
        editor.open("b.rs");
        assert_eq!(editor.side(), Side::Buffer, "opened to be read");
        editor.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
        assert_eq!(editor.shown().map(Buffer::path), Some("a.rs"));
        editor.on_key(key(KeyCode::Char('e')));
        editor.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        assert_eq!(editor.side(), Side::Buffer, "stepped to another file");
        editor.on_key(key(KeyCode::Char('e')));
        editor.on_key(ctrl('b'));
        editor.on_key(ctrl('b'));
        assert_eq!(editor.side(), Side::Buffer, "back from the tree, to read");
    }

    #[test]
    fn a_file_that_is_not_text_says_why_e_does_not_edit_it() {
        let mut editor = listed(&["a.rs"]);
        editor.open("a.rs");
        editor.on_key(key(KeyCode::Char('e')));
        assert_eq!(editor.side(), Side::Buffer);
        let said = editor.take_said().unwrap_or_default();
        assert!(said.contains("cannot be edited"), "{said:?}");
    }

    #[test]
    fn ctrl_z_undoes_and_ctrl_y_does_again_and_saying_so_where_there_is_nothing() {
        let mut editor = editing("a\n");
        editor.on_key(ctrl('z'));
        assert_eq!(editor.take_said().as_deref(), Some("Nothing to undo"));
        typed(&mut editor, "bc");
        editor.on_key(ctrl('z'));
        assert_eq!(text_of(&editor), "a\n");
        editor.on_key(ctrl('y'));
        assert_eq!(text_of(&editor), "bca\n");
        editor.on_key(ctrl('z'));
        editor.on_key(KeyEvent::new(
            KeyCode::Char('Z'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert_eq!(text_of(&editor), "bca\n");
    }

    #[test]
    fn ctrl_slash_comments_the_line_in_the_files_language_however_the_terminal_sends_it() {
        for sent in ['/', '_', '7'] {
            let mut editor = editing("let a = 1;\n");
            editor.on_key(ctrl(sent));
            assert_eq!(text_of(&editor), "// let a = 1;\n", "Ctrl+{sent}");
        }
    }

    #[test]
    fn a_file_not_read_as_text_takes_no_edit_and_f_still_follows() {
        let mut editor = listed(&["a.png"]);
        editor.open("a.png");
        let _ = editor.take_asked();
        editor.opened(
            Opened {
                path: "a.png".to_owned(),
                content: Content::Binary { bytes: 4 },
                version: None,
            },
            None,
        );
        assert!(editor.on_key(key(KeyCode::Char('f'))));
        assert!(editor.following());
        assert!(editor.unsaved().is_empty());
    }

    #[test]
    fn a_drag_in_the_text_selects_from_where_it_was_clicked() {
        let mut editor = editing("alpha\nbeta\n");
        editor.drew(Drawn {
            text: Some((Rect::new(10, 5, 40, 10), 4)),
            ..Drawn::default()
        });
        editor.click(14, 5);
        editor.drag(17, 6);
        editor.let_go();
        assert_eq!(editor.copy(false).as_deref(), Some("alpha\nbet"));
        editor.drag(20, 6);
        assert_eq!(
            editor.copy(false).as_deref(),
            Some("alpha\nbet"),
            "a drag after the button is let go selects nothing more"
        );
    }

    #[test]
    fn the_comparison_shows_the_runs_that_differ_under_their_line_with_a_little_around_them() {
        use crate::detail::Tone;
        let disk: Vec<String> = (1..=20).map(|n| format!("{n}")).collect();
        let mut edited = disk.clone();
        edited[9] = "ten".to_owned();
        let rows = compared(&disk, &edited);
        let read: Vec<(String, Tone)> = rows
            .into_iter()
            .map(|row| row.into_iter().next().expect("a piece"))
            .collect();
        assert_eq!(
            read,
            [
                ("line 8".to_owned(), Tone::Hint),
                ("  8".to_owned(), Tone::Dim),
                ("  9".to_owned(), Tone::Dim),
                ("− 10".to_owned(), Tone::Removed),
                ("+ ten".to_owned(), Tone::Added),
                ("  11".to_owned(), Tone::Dim),
                ("  12".to_owned(), Tone::Dim),
            ]
        );
        assert_eq!(compared(&disk, &disk).len(), 1, "the same, said once");
    }

    #[test]
    fn a_file_said_to_move_is_read_again_once_however_often_it_was_said() {
        let mut editor = listed(&["a.rs", "b.rs"]);
        editor.open("a.rs");
        read(&mut editor, "a.rs", "one\n");
        assert!(editor.take_refreshes().is_empty(), "nothing moved yet");

        editor.changed("a.rs");
        relist(&mut editor, &["a.rs", "b.rs"], &[working("a.rs")], 2);
        editor.moved_all();
        assert_eq!(editor.take_refreshes(), ["a.rs"]);
        assert!(editor.take_refreshes().is_empty(), "asked for once");

        relist(
            &mut editor,
            &["a.rs", "b.rs"],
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
    fn a_file_open_is_read_again_where_the_working_tree_says_it_was_renamed_to() {
        let mut editor = listed(&["b.rs"]);
        editor.open("b.rs");
        read(&mut editor, "b.rs", "one\n");
        assert!(editor.take_refreshes().is_empty(), "nothing moved yet");
        relist(&mut editor, &["b.rs"], &[renamed("a.rs", "b.rs")], 2);
        assert_eq!(editor.take_refreshes(), ["b.rs"]);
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
    fn a_line_broken_above_the_sessions_lines_keeps_them_marked_where_they_moved() {
        use niobe_core::diff::Hunk;
        use niobe_core::event::{ChangeScope, Event};

        let written = "one\ntwo\nthree\n";
        let session = niobe_core::SessionState::replay(&[Event::FileChange {
            path: "a.rs".to_owned(),
            added: Some(3),
            removed: Some(0),
            hunks: vec![Hunk::created(written).expect("three lines")],
            scope: ChangeScope::Project,
        }]);
        let mut editor = listed(&["a.rs"]);
        editor.open("a.rs");
        read(&mut editor, "a.rs", written);
        editor.mark(
            Marks::build([], session.files(), &["a.rs"], |_| "claude".to_owned()),
            Vec::new(),
            1,
        );
        editor.on_key(key(KeyCode::Char('e')));
        editor.on_key(key(KeyCode::Enter));
        editor.on_key(key(KeyCode::Up));
        editor.on_key(key(KeyCode::Char('x')));

        let Shown {
            buffer, located, ..
        } = editor.shown_with_marks().expect("a file is shown");
        assert_eq!(buffer.lines(), ["x", "one", "two", "three"]);
        let hash = niobe_core::diff::line_hash;
        assert_eq!(
            located,
            Located::At {
                marks: &[niobe_core::diff::Mark::Added {
                    start: 2,
                    lines: vec![hash("one"), hash("two"), hash("three")],
                }],
                whole: true,
            },
            "the line put in above is the operator's, the three below still the session's"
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
                // In the file `f` is typed: follow is the tree's key.
                editor.on_key(ctrl('b'));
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
        let located = editor.shown_with_marks().map(|shown| shown.located);
        assert_eq!(
            located,
            Some(Located::At {
                marks: &[],
                whole: false
            })
        );

        landed(&mut editor, "a.rs", "a\nx\nb\nc\nd\ny\ne\n", None);
        let located = editor.shown_with_marks().map(|shown| shown.located);
        assert!(
            matches!(located, Some(Located::At { marks, whole: true }) if marks.len() == 2),
            "the file as the session left it holds every mark: {located:?}"
        );
    }

    #[test]
    fn a_removal_above_a_run_stays_before_it_once_an_edit_below_carries_them() {
        use niobe_core::diff::{Hunk, Line, Mark};
        use niobe_core::event::{ChangeScope, Event};

        let edit = |hunk: Hunk, added: u64, removed: u64| Event::FileChange {
            path: "a.rs".to_owned(),
            added: Some(added),
            removed: Some(removed),
            hunks: vec![hunk],
            scope: ChangeScope::Project,
        };
        let added = |text: &str| Line::Added(text.to_owned());
        let wrote = Hunk::checked(
            1,
            1,
            1,
            4,
            vec![
                Line::Context("o1".to_owned()),
                added("A"),
                added("B"),
                added("C"),
            ],
        )
        .expect("counted");
        let taken =
            Hunk::checked(1, 1, 0, 0, vec![Line::Removed("o1".to_owned())]).expect("counted");
        let session = niobe_core::SessionState::replay(&[edit(wrote, 3, 0), edit(taken, 0, 1)]);

        let mut editor = editing("A\nB\nC\no3\n");
        let build =
            |open: &[&str]| Marks::build([], session.files(), open, |_| "claude".to_owned());
        editor.mark(build(&["a.rs"]), Vec::new(), 1);
        for _ in 0..3 {
            editor.on_key(key(KeyCode::Down));
        }
        typed(&mut editor, "z");

        let marks = editor
            .shown_with_marks()
            .and_then(|shown| match shown.located {
                Located::At { marks, .. } => Some(marks.to_vec()),
                Located::Untouched | Located::Unlocated | Located::Unread => None,
            })
            .expect("the session's lines are located in the file");
        assert!(
            marks.is_sorted_by_key(Mark::place),
            "a removal comes before the line it sits above: {marks:?}"
        );
        let added = draw::AddedLines::of(&marks);
        let marked: Vec<bool> = (1..=4).map(|line| added.holds(line)).collect();
        assert_eq!(marked, [true, true, true, false]);
    }

    /// A repository of four files, two of which the working tree changed.
    fn half_changed() -> Editor {
        let list = ["src/a.rs", "src/b.rs", "docs/x.md", "README.md"];
        let mut editor = listed(&list);
        relist(
            &mut editor,
            &list,
            &[working("src/b.rs"), working("README.md")],
            2,
        );
        editor
    }

    #[test]
    fn c_in_the_tree_lists_only_what_the_working_tree_changed_and_again_every_file() {
        let mut editor = half_changed();
        assert_eq!(rows(&editor), ["src/", "docs/", "README.md"]);
        assert_eq!(editor.view(), TreeView::All);
        assert!(editor.on_key(key(KeyCode::Char('c'))));
        assert_eq!(editor.view(), TreeView::Changes);
        assert_eq!(rows(&editor), ["src/", "src/b.rs", "README.md"]);
        assert!(editor.on_key(key(KeyCode::Char('c'))));
        assert_eq!(rows(&editor), ["src/", "docs/", "README.md"]);
    }

    #[test]
    fn switching_the_trees_view_keeps_the_cursor_on_its_path_where_both_list_it() {
        let mut editor = half_changed();
        editor.on_key(key(KeyCode::End));
        assert_eq!(rows(&editor)[editor.tree_view().0], "README.md");
        editor.on_key(key(KeyCode::Char('c')));
        assert_eq!(rows(&editor)[editor.tree_view().0], "README.md");
        editor.on_key(key(KeyCode::Up));
        editor.on_key(key(KeyCode::Char('c')));
        assert_eq!(
            editor.tree_view().0,
            0,
            "src/b.rs is under a folded directory there"
        );
    }

    #[test]
    fn a_directory_of_the_changes_folds_and_opens_apart_from_the_full_trees() {
        let mut editor = half_changed();
        editor.on_key(key(KeyCode::Char('c')));
        editor.on_key(key(KeyCode::Left));
        assert_eq!(rows(&editor), ["src/", "README.md"]);
        editor.on_key(key(KeyCode::Char('c')));
        editor.on_key(key(KeyCode::Right));
        assert_eq!(
            rows(&editor),
            ["src/", "src/a.rs", "src/b.rs", "docs/", "README.md"]
        );
        editor.on_key(key(KeyCode::Char('c')));
        assert_eq!(rows(&editor), ["src/", "README.md"]);
    }

    #[test]
    fn enter_on_a_change_opens_its_file_and_a_rename_the_file_it_became() {
        let list = ["src/new/x.rs", "b.rs"];
        let mut editor = listed(&list);
        relist(
            &mut editor,
            &list,
            &[
                renamed("src/old/x.rs", "src/new/x.rs"),
                renamed("a.rs", "b.rs"),
            ],
            2,
        );
        editor.on_key(key(KeyCode::Char('c')));
        assert_eq!(rows(&editor), ["src/new/x.rs", "b.rs"]);
        let named: Vec<_> = (0..2).map(|at| editor.named_at(at, 0)).collect();
        assert_eq!(named, ["src/old/x.rs => src/new/x.rs", "a.rs => b.rs"]);
        editor.on_key(key(KeyCode::Enter));
        editor.on_key(key(KeyCode::Tab));
        editor.on_key(key(KeyCode::Down));
        editor.on_key(key(KeyCode::Enter));
        assert_eq!(editor.take_asked(), ["src/new/x.rs", "b.rs"]);
    }

    #[test]
    fn a_rename_between_names_holding_braces_opens_the_name_it_became() {
        let list = ["{b}.txt"];
        let mut editor = listed(&list);
        relist(&mut editor, &list, &[renamed("{a}.txt", "{b}.txt")], 2);
        editor.on_key(key(KeyCode::Char('c')));
        editor.on_key(key(KeyCode::Enter));
        assert_eq!(editor.take_asked(), ["{b}.txt"]);
    }

    #[test]
    fn every_file_finds_a_renamed_file_by_the_path_it_has_now() {
        let list = ["src/b.rs"];
        let mut editor = listed(&list);
        relist(&mut editor, &list, &[renamed("old/a.rs", "src/b.rs")], 2);
        let file = editor.working_file("src/b.rs");
        assert_eq!(
            file.map(|file| (file.added, file.removed)),
            Some((Some(6), Some(3))),
            "the row of the file it became carries the rename's counts"
        );
        assert_eq!(
            editor.changes_under("src/"),
            Some(((6, true), (3, true))),
            "summed under the directory it is in now"
        );
        assert_eq!(editor.changes_under("old/"), None);
    }

    #[test]
    fn the_changes_follow_the_working_tree_and_keep_the_cursor_on_its_path() {
        let list = ["a.rs", "b.rs", "c.rs"];
        let mut editor = listed(&list);
        relist(&mut editor, &list, &[working("b.rs"), working("c.rs")], 2);
        editor.on_key(key(KeyCode::Char('c')));
        editor.on_key(key(KeyCode::Down));
        assert_eq!(rows(&editor)[editor.tree_view().0], "c.rs");
        relist(
            &mut editor,
            &list,
            &[working("a.rs"), working("b.rs"), working("c.rs")],
            3,
        );
        assert_eq!(rows(&editor), ["a.rs", "b.rs", "c.rs"]);
        assert_eq!(rows(&editor)[editor.tree_view().0], "c.rs");
        relist(&mut editor, &list, &[], 4);
        assert!(rows(&editor).is_empty());
        assert_eq!(editor.tree_view().0, 0);
    }

    #[test]
    fn a_folded_directory_knows_a_change_under_it_at_any_depth() {
        let mut editor = listed(&["src/a/b.rs", "docs/x.md"]);
        relist(
            &mut editor,
            &["src/a/b.rs", "docs/x.md"],
            &[WorkingFile {
                path: "src/a/b.rs".to_owned(),
                was: None,
                added: Some(1),
                removed: Some(0),
                new: false,
            }],
            2,
        );
        let lines = Some(((1, true), (0, true)));
        assert_eq!(editor.changes_under("src/"), lines);
        assert_eq!(editor.changes_under("src/a/"), lines);
        assert_eq!(editor.changes_under("docs/"), None);
        assert_eq!(editor.changes_under("sr/"), None);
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
                version: None,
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

    /// The agents write and delete files while quick open is up, and what it
    /// shows are places in the repository's list: the list taken in again
    /// matches the query again, never reads the old places in the new list.
    #[test]
    fn quick_open_matches_again_when_the_repository_lists_other_files() {
        let mut editor = listed(&["src/lib.rs", "src/main.rs"]);
        editor.on_key(ctrl('p'));
        typed(&mut editor, "lib");
        editor.on_key(key(KeyCode::Down));
        relist(
            &mut editor,
            &["src/a.rs", "src/lib.rs", "src/main.rs"],
            &[],
            2,
        );

        let quick = editor.quick().expect("quick open is still up");
        let shown: Vec<&str> = quick
            .shown()
            .iter()
            .map(|&at| editor.files[at].as_str())
            .collect();
        assert_eq!(shown, ["src/lib.rs"]);
        typed(&mut editor, ".");
        let quick = editor.quick().expect("quick open is still up");
        assert_eq!(quick.shown().len(), 1, "a longer query still finds it");
        editor.on_key(key(KeyCode::Enter));
        assert_eq!(editor.take_asked(), ["src/lib.rs"]);
    }

    /// The cursor stays on the path it was on where that path is still shown.
    #[test]
    fn quick_opens_cursor_keeps_its_path_when_the_list_moves() {
        let mut editor = listed(&["src/lib.rs", "src/libs.rs"]);
        editor.on_key(ctrl('p'));
        typed(&mut editor, "lib");
        editor.on_key(key(KeyCode::Down));
        let quick = editor.quick().expect("quick open is up");
        let under = editor.files[quick.shown()[quick.cursor()]].clone();
        relist(
            &mut editor,
            &["a/lib.rs", "src/lib.rs", "src/libs.rs"],
            &[],
            2,
        );

        let quick = editor.quick().expect("quick open is still up");
        assert_eq!(editor.files[quick.shown()[quick.cursor()]], under);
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

    /// A C# file saved with a byte order mark: the mark is drawn as `�`, a
    /// cell of its own, so the word found after it is found a cell in and
    /// what is typed there goes in before the word, not inside it.
    #[test]
    fn a_key_typed_where_find_lands_after_a_byte_order_mark_goes_in_before_the_word_found() {
        let mut editor = editing("\u{feff}using System;\n");
        editor.on_key(ctrl('f'));
        typed(&mut editor, "using");
        assert_eq!(editor.shown().map(Buffer::cursor), Some((0, 1)));
        editor.on_key(key(KeyCode::Esc));
        assert!(editor.find().is_none());
        typed(&mut editor, "X");
        assert_eq!(text_of(&editor), "\u{feff}Xusing System;\n");
    }

    /// Shift+End selects to where the line is drawn to end, the `;` after
    /// a byte order mark's `�` included, which is what Ctrl+C copies; and
    /// with nothing selected, Delete there joins the next line.
    #[test]
    fn shift_end_after_a_byte_order_mark_selects_what_is_copied_and_end_stands_past_the_line() {
        let mut editor = editing("\u{feff}using System;\nnext\n");
        editor.on_key(shift(KeyCode::End));
        assert_eq!(
            editor.shown().map(Buffer::cursor),
            Some((0, 14)),
            "the line draws in fourteen cells, the mark's among them"
        );
        assert_eq!(editor.copy(false).as_deref(), Some("\u{feff}using System;"));
        editor.on_key(key(KeyCode::Home));
        editor.on_key(key(KeyCode::End));
        editor.on_key(key(KeyCode::Left));
        editor.on_key(key(KeyCode::Delete));
        assert_eq!(
            text_of(&editor),
            "\u{feff}using System\nnext\n",
            "the glyph before the end is the ;"
        );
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
        relist(
            &mut editor,
            &["a.rs", "b.rs", "c.rs"],
            &[WorkingFile {
                path: "b.rs".to_owned(),
                was: None,
                added: Some(1),
                removed: Some(0),
                new: true,
            }],
            2,
        );
        let cursor = editor.tree_view().0;
        assert_eq!(rows(&editor)[cursor], "c.rs");
        assert!(editor.working_file("b.rs").is_some());
        assert!(editor.working_file("a.rs").is_none());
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

    /// A query is one line, so a paste of several keeps its first, and the
    /// bar says how many lines with something on them were left out rather
    /// than drop them unseen, as the composer says what it left out of a
    /// paste; a paste that left out nothing but blank lines says nothing.
    #[test]
    fn a_paste_of_several_lines_into_a_query_keeps_the_first_and_says_the_rest_was_left_out() {
        let mut editor = listed(&["a.txt"]);
        editor.open("a.txt");
        read(&mut editor, "a.txt", "a\n");

        editor.on_key(ctrl('p'));
        assert!(editor.on_paste("app\n"));
        assert_eq!(
            editor.take_said(),
            None,
            "a line break at its end leaves nothing out"
        );
        assert!(editor.on_paste("\nsecond\n \nthird\n\n"));
        assert_eq!(editor.quick().map(Quick::query), Some("app"));
        assert_eq!(
            editor.take_said().as_deref(),
            Some("2 lines were left out of the paste: a query is one line")
        );
        editor.on_key(key(KeyCode::Esc));

        editor.on_key(ctrl('f'));
        assert!(editor.on_paste("needle\nhay"));
        assert_eq!(editor.find().map(|find| find.query()), Some("needle"));
        assert_eq!(
            editor.take_said().as_deref(),
            Some("1 line was left out of the paste: a query is one line")
        );
        editor.on_key(key(KeyCode::Esc));

        editor.on_key(ctrl('e'));
        assert!(editor.on_paste("fn main\n{"));
        assert_eq!(editor.grep().map(super::grep::Grep::query), Some("fn main"));
        assert_eq!(
            editor.take_said().as_deref(),
            Some("1 line was left out of the paste: a query is one line")
        );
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
        // In the file `f` is typed: follow is the tree's key.
        editor.on_key(ctrl('b'));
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
