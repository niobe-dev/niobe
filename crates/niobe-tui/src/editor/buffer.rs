// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A file open in the Editor, and how the cursor and a search move through
//! it as it is drawn.
//!
//! A line is moved through by the glyphs it draws as ([`glyph_cells`]): a
//! tab to its stop, a control character or one that draws as nothing as wide
//! as what shows it, a wide glyph two cells. A search ([`Matcher`]) finds the
//! query in a line as it is drawn, ignoring case unless the query holds a
//! capital, by characters, so that a place it finds is a place in the line
//! whatever lowercasing does to a character's length, and covers whole
//! glyphs. A line that cannot hold the query is passed over before anything
//! of it is laid out, so a search of a long file costs a pass over its bytes.

use std::ops::Range;
use std::time::{Duration, Instant};

use crate::files::{self, Content, Spot, Version};
use crate::syntax::State;
use crate::text;

use super::edit::{History, Saving};
use super::marks::Moved;

/// How long the lines a file read again came out different are flashed.
pub(crate) const FLASH: Duration = Duration::from_millis(1_500);

/// The most runs of lines a file read again flashes: past them, the last
/// run reaches to the last line that came out different.
const MOST_FLASHED_RUNS: usize = 64;

/// The most of a query the Editor's search and quick open hold, in bytes:
/// a query is drawn and matched against every line, and a paste of
/// megabytes into it would be both on every key.
pub(crate) const QUERY_BYTES: usize = 1024;

/// The lines of a file read again that came out different, from the moment
/// it landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Flash {
    /// The tick it landed on.
    pub(crate) at: Instant,
    /// The runs of lines, counted from 0 as the file now holds them, in
    /// order and apart.
    pub(crate) lines: Vec<Range<usize>>,
}

impl Flash {
    /// Whether line `line`, counted from 0, is flashed.
    pub(crate) fn holds(&self, line: usize) -> bool {
        let after = self.lines.partition_point(|run| run.end <= line);
        self.lines.get(after).is_some_and(|run| run.contains(&line))
    }
}

/// Whether a file open is to be read again, and whether the session said it
/// changed it since it was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Reread {
    /// Nothing said it moved since it was read.
    #[default]
    Current,
    /// It may have changed, and is to be asked for again once the Editor is
    /// on screen.
    Owed {
        /// Whether the session said it changed it, which a followed file is
        /// shown at the first changed line of once the change is read.
        after_change: bool,
    },
    /// Asked for again, and not landed yet: the reader may answer nothing
    /// where nothing changed.
    Asked {
        /// As [`Reread::Owed`]'s.
        after_change: bool,
    },
}

impl Reread {
    /// Whether a change the session said it made is still to be read.
    pub(crate) fn after_change(self) -> bool {
        match self {
            Reread::Current => false,
            Reread::Owed { after_change } | Reread::Asked { after_change } => after_change,
        }
    }

    /// Owed again, a change said now or before kept.
    fn owed(self, change: bool) -> Self {
        Reread::Owed {
            after_change: change || self.after_change(),
        }
    }

    /// The same, but with the session's change read.
    fn change_read(self) -> Self {
        match self {
            Reread::Current => Reread::Current,
            Reread::Owed { .. } => Reread::Owed {
                after_change: false,
            },
            Reread::Asked { .. } => Reread::Asked {
                after_change: false,
            },
        }
    }
}

/// A file open in the Editor, and where it is being read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Buffer {
    pub(super) path: String,
    pub(super) content: Option<Content>,
    pub(super) line: usize,
    pub(super) column: usize,
    pub(super) top: usize,
    pub(super) left: usize,
    pub(super) follow_cursor: bool,
    /// The lines the last reading again changed, while they are flashed.
    pub(super) flash: Option<Flash>,
    /// Whether it is to be read again.
    pub(super) reread: Reread,
    /// Where the highlighter stood at the start of the first line the last
    /// frame drew, so that the next frame at or a little below it resumes
    /// there rather than at the checkpoint above.
    pub(super) lexed: Option<(usize, State)>,
    /// The lines the last frame highlighted above its first row to know how
    /// that row starts.
    pub(super) lexed_above: usize,
    /// Which bytes of the file it was read as, or last saved as: what a save
    /// says it was edited from.
    pub(super) version: Option<Version>,
    /// The edits made to it, to undo and do again, and which of them the
    /// file on disk holds.
    pub(super) history: History,
    /// The other end of the selection from the cursor, a line and a column,
    /// where something is selected.
    pub(super) anchor: Option<(usize, usize)>,
    /// What the file holds now, where it changed on disk since it was read
    /// and it has edits of its own that reading it again would lose.
    pub(super) disk: Option<Disk>,
    /// Which edits the save on its way holds, where one is.
    pub(super) saving: Option<Saving>,
    /// What its edits moved since the session's changes to it were last
    /// held against its lines.
    pub(super) relocate: Relocate,
}

/// What a buffer's edits owe the session's marks on it: nothing, the lines
/// each edit moved, or — once its text was put back whole, or more edits
/// were made than are worth carrying one by one — holding them against
/// every line again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Relocate {
    #[default]
    Kept,
    Moved(Vec<Moved>),
    Whole,
}

impl Relocate {
    /// The most edits carried one by one between two frames.
    const MOST_MOVED: usize = 64;

    /// What is owed once `moved` is owed too.
    fn and(self, moved: Moved) -> Self {
        match self {
            Self::Kept => Self::Moved(vec![moved]),
            Self::Moved(mut all) if all.len() < Self::MOST_MOVED => {
                all.push(moved);
                Self::Moved(all)
            }
            Self::Moved(_) | Self::Whole => Self::Whole,
        }
    }
}

/// What a file holds on disk, where that is not what its buffer was edited
/// from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Disk {
    /// What it holds.
    pub(crate) content: Content,
    /// Which bytes those are; `None` where it is not there.
    pub(crate) version: Option<Version>,
}

/// What became of the edits a session before kept, put over the file they
/// were made to: see [`Buffer::recover`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Recovered {
    /// They are held, unsaved.
    Held,
    /// The file holds them already, which leaves nothing to hold.
    Already,
    /// They are not held: they are not text the Editor holds — a NUL, or
    /// more lines than it opens — or the file was not read yet.
    NotHeld,
}

impl Buffer {
    /// A buffer for the file at `path`, which is being read.
    pub(super) fn reading(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            content: None,
            line: 0,
            column: 0,
            top: 0,
            left: 0,
            follow_cursor: true,
            flash: None,
            reread: Reread::Current,
            lexed: None,
            lexed_above: 0,
            version: None,
            history: History::default(),
            anchor: None,
            disk: None,
            saving: None,
            relocate: Relocate::Kept,
        }
    }

    /// Whether it holds edits the file on disk does not.
    pub(crate) fn is_dirty(&self) -> bool {
        self.history.is_dirty()
    }

    /// What the file holds on disk, where it changed there since it was read
    /// and the buffer holds edits of its own.
    pub(crate) fn disk(&self) -> Option<&Disk> {
        self.disk.as_ref()
    }

    /// Whether a save of it is on its way.
    pub(crate) fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// The selection's other end from the cursor, where something is
    /// selected.
    pub(crate) fn anchor(&self) -> Option<(usize, usize)> {
        self.anchor
    }

    /// The language its text is in, where it is text in one.
    pub(super) fn text_language(&self) -> Option<crate::syntax::Language> {
        match &self.content {
            Some(Content::Text(text)) => text.language(),
            Some(
                Content::Binary { .. }
                | Content::TooLarge { .. }
                | Content::TooManyLines { .. }
                | Content::Unreadable(_),
            )
            | None => None,
        }
    }

    /// What the file holds on disk now taken in place of the buffer's
    /// edits, which are forgotten, the cursor kept where the file still
    /// reaches.
    pub(super) fn take_disk(&mut self) {
        let Some(disk) = self.disk.take() else {
            return;
        };
        self.content = Some(disk.content);
        self.version = disk.version;
        self.history = History::default();
        self.anchor = None;
        self.lexed = None;
        self.flash = None;
        self.relocate = Relocate::Whole;
        self.line = self.line.min(self.lines().len().saturating_sub(1));
        snap_column(self);
    }

    /// The lines the last reading again changed, where it changed any.
    pub(crate) fn flash(&self) -> Option<&Flash> {
        self.flash.as_ref()
    }

    /// Its path in the repository.
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    /// What it holds, or `None` while it is still being read.
    pub(crate) fn content(&self) -> Option<&Content> {
        self.content.as_ref()
    }

    /// Its lines, where it has been read as text.
    pub(super) fn text_lines(&self) -> Option<&[String]> {
        match &self.content {
            Some(Content::Text(text)) => Some(text.lines()),
            Some(
                Content::Binary { .. }
                | Content::TooLarge { .. }
                | Content::TooManyLines { .. }
                | Content::Unreadable(_),
            )
            | None => None,
        }
    }

    /// Its lines, where it is text.
    pub(super) fn lines(&self) -> &[String] {
        self.text_lines().unwrap_or_default()
    }

    /// The line the cursor is on, counted from 0, and its column in cells.
    pub(crate) fn cursor(&self) -> (usize, usize) {
        (self.line, self.column)
    }

    /// The first line on screen, and the first column.
    pub(crate) fn view(&self) -> (usize, usize) {
        (self.top, self.left)
    }

    /// The lines the last frame highlighted above its first row.
    #[cfg(test)]
    pub(crate) fn lexed_above(&self) -> usize {
        self.lexed_above
    }

    /// It may have changed since it was read: `change` where the session
    /// said it changed it.
    pub(super) fn owe_reread(&mut self, change: bool) {
        self.reread = self.reread.owed(change);
    }

    /// Asked for again, where it was owed: returns whether it was.
    pub(super) fn ask_reread(&mut self) -> bool {
        match self.reread {
            Reread::Owed { after_change } => {
                self.reread = Reread::Asked { after_change };
                true
            }
            Reread::Current | Reread::Asked { .. } => false,
        }
    }

    /// A change the session said it made has been read.
    pub(super) fn change_read(&mut self) {
        self.reread = self.reread.change_read();
    }

    /// `content`, which is `version`, landed at the tick `now`: it holds that
    /// from now on, flashing the lines that came out different from what it
    /// held, and its edits are forgotten. A reread asked for is answered; one
    /// owed since is still owed. Returns whether it had been read before,
    /// and whether this read answers one asked for after the session said it
    /// changed it.
    ///
    /// A buffer with edits of its own keeps them, and what landed is kept
    /// beside them as what the file holds on disk now — unless it is what
    /// they were edited from, which leaves nothing to say.
    pub(super) fn landed(
        &mut self,
        content: Content,
        version: Option<Version>,
        now: Option<Instant>,
    ) -> (bool, bool) {
        let change = match self.reread {
            Reread::Asked { after_change } => {
                self.reread = Reread::Current;
                after_change
            }
            Reread::Current | Reread::Owed { .. } => false,
        };
        if self.is_dirty() && matches!(self.content, Some(Content::Text(_))) {
            self.disk = (version != self.version).then_some(Disk { content, version });
            return (true, change);
        }
        let before = self.content.replace(content);
        self.flash = flash_of(before.as_ref(), self.content.as_ref(), now);
        self.lexed = None;
        self.version = version;
        self.history = History::default();
        self.anchor = None;
        self.disk = None;
        self.relocate = Relocate::Kept;
        (before.is_some(), change)
    }

    /// Holds `bytes`, the text the session before held unsaved for it, made
    /// over the file's version `base`, in place of what it was just read as:
    /// unsaved, byte for byte, and where the file is no longer `base`, beside
    /// what it holds now, which it says changed on disk. That holds for a
    /// file read as no text at all — gone, binary or too large — since the
    /// edits are the operator's either way, and a save of them writes only
    /// over what they were edited from and asks about anything else.
    pub(super) fn recover(&mut self, bytes: &[u8], base: Option<Version>) -> Recovered {
        if let Some(Content::Text(text)) = self.content.as_ref()
            && text.bytes() == bytes
        {
            return Recovered::Already;
        }
        let recovered = files::Content::of(&self.path, bytes.to_vec());
        if !matches!(recovered, Content::Text(_)) {
            return Recovered::NotHeld;
        }
        let Some(read) = self.content.take() else {
            return Recovered::NotHeld;
        };
        self.content = Some(recovered);
        if base.is_none() || base != self.version {
            let version = std::mem::replace(&mut self.version, base);
            self.disk = Some(Disk {
                content: read,
                version,
            });
        }
        self.history = History::unsaved();
        self.anchor = None;
        self.lexed = None;
        self.flash = None;
        self.relocate = Relocate::Whole;
        self.line = self.line.min(self.lines().len().saturating_sub(1));
        snap_column(self);
        Recovered::Held
    }

    /// Owes the session's marks on it the lines from `from` to `to`, as
    /// they stood, replaced by those from `from` to `end`.
    pub(super) fn moved(&mut self, from: Spot, to: Spot, end: Spot) {
        let moved = Moved {
            first: from.line,
            removed: to.line.saturating_sub(from.line).saturating_add(1),
            inserted: end.line.saturating_sub(from.line).saturating_add(1),
        };
        self.relocate = std::mem::take(&mut self.relocate).and(moved);
    }

    /// Puts the cursor at the start of line `line`, counted from 0, and the
    /// view where it shows it.
    pub(super) fn go_to(&mut self, line: usize) {
        self.line = line.min(self.lines().len().saturating_sub(1));
        self.column = 0;
        self.follow_cursor = true;
    }
}

/// What a file read again at the tick `now` flashes, from what it held
/// `before` to what it holds `after`: only text read over text flashes, and
/// only where there is a tick to time the flash from.
fn flash_of(
    before: Option<&Content>,
    after: Option<&Content>,
    now: Option<Instant>,
) -> Option<Flash> {
    let (Some(Content::Text(old)), Some(Content::Text(new)), Some(at)) = (before, after, now)
    else {
        return None;
    };
    let lines = changed_lines(old.lines(), new.lines());
    (!lines.is_empty()).then_some(Flash { at, lines })
}

/// The lines of `new` that came out different from `old`, as runs: once the
/// lines both start with and both end with are taken off, each line of what
/// is left that is not the line `old` held in its place, and where only
/// lines were taken out, the line now where they were. One pass over each
/// file, and no more than [`MOST_FLASHED_RUNS`] runs. Empty where the two
/// are the same.
pub(super) fn changed_lines(old: &[String], new: &[String]) -> Vec<Range<usize>> {
    if old == new || new.is_empty() {
        return Vec::new();
    }
    let same_start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let same_end = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(old.len().min(new.len()) - same_start)
        .take_while(|(a, b)| a == b)
        .count();
    let was = old
        .get(same_start..old.len() - same_end)
        .unwrap_or_default();
    let now = new
        .get(same_start..new.len() - same_end)
        .unwrap_or_default();
    if now.is_empty() {
        let at = same_start.min(new.len() - 1);
        return std::iter::once(at..at + 1).collect();
    }
    let mut runs: Vec<Range<usize>> = Vec::new();
    for (offset, line) in now.iter().enumerate() {
        if was.get(offset) == Some(line) {
            continue;
        }
        let at = same_start + offset;
        let full = runs.len() >= MOST_FLASHED_RUNS;
        match runs.last_mut() {
            Some(run) if run.end == at => run.end = at + 1,
            Some(run) if full => {
                run.end = same_start + now.len();
                break;
            }
            Some(_) | None => runs.push(at..at + 1),
        }
    }
    runs
}

/// `text` added to `query`, cut where the query would pass
/// [`QUERY_BYTES`], at a character's boundary.
pub(super) fn push_capped(query: &mut String, text: &str) {
    let room = QUERY_BYTES.saturating_sub(query.len());
    let mut end = room.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    query.push_str(text.get(..end).unwrap_or_default());
}

/// A search in the file open, while it is up.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Find {
    query: String,
    /// Whether the last search found nothing.
    pub(super) missed: bool,
    /// The query read, made again only when it changes.
    matcher: Matcher,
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

    /// The query, read for matching.
    pub(crate) fn matcher(&self) -> &Matcher {
        &self.matcher
    }

    /// `text` added to the query, as much as it holds.
    pub(super) fn push(&mut self, text: &str) {
        push_capped(&mut self.query, text);
        self.matcher = Matcher::new(&self.query);
    }

    /// The query's last character taken off.
    pub(super) fn pop(&mut self) {
        self.query.pop();
        self.matcher = Matcher::new(&self.query);
    }
}

/// The cells each glyph of `line` starts at as it is drawn, and how wide it
/// is there: a tab reaches the next stop, and a control character or one
/// that draws as nothing is as wide as what shows it.
pub(super) fn glyph_cells(line: &str) -> Vec<(usize, usize)> {
    glyphs(line)
        .into_iter()
        .map(|glyph| (glyph.cell, glyph.width))
        .collect()
}

/// A glyph of a line as it is drawn: the byte it starts at, the cell it
/// starts in and how many cells it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Glyph {
    pub(super) byte: usize,
    pub(super) cell: usize,
    pub(super) width: usize,
}

/// Each glyph the Editor draws of `line`, in order.
///
/// Read off what is drawn ([`files::shown_before_tabs`]) rather than off the
/// line itself, since a character that draws as nothing is drawn as a `�`
/// that takes a cell and may stand apart from the glyph the line would join
/// it to: measured on the line instead, the cursor would be drawn a cell from
/// where it edits. What is drawn shows each character of the line by one of
/// its own, so a glyph's characters stand for as many of the line's, which
/// give the byte it starts at.
pub(super) fn glyphs(line: &str) -> Vec<Glyph> {
    let drawn = files::shown_before_tabs(line);
    let mut held = files::laid_out(line).chars();
    let (mut cell, mut byte) = (0, 0);
    text::graphemes(&drawn)
        .map(|(glyph, width)| {
            let width = match glyph {
                "\t" => text::TAB_STOP - cell % text::TAB_STOP,
                _ => width,
            };
            let found = Glyph { byte, cell, width };
            cell += width;
            byte += held
                .by_ref()
                .take(glyph.chars().count())
                .map(char::len_utf8)
                .sum::<usize>();
            found
        })
        .collect()
}

/// The column of the glyph after or before the cursor's, in the cursor's
/// line as it is drawn: past its last glyph is the end of the line.
pub(super) fn step_glyph(buffer: &Buffer, onward: bool) -> usize {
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
pub(super) fn snap_column(buffer: &mut Buffer) {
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

/// How wide the glyph the cursor is on is drawn, where it is on one.
pub(super) fn cursor_glyph_width(buffer: &Buffer) -> usize {
    glyph_cells(buffer.lines().get(buffer.line).map_or("", String::as_str))
        .into_iter()
        .find(|(at, _)| *at == buffer.column)
        .map_or(1, |(_, width)| width.max(1))
}

/// Where `matcher`'s query is next found in `buffer`'s lines as they are
/// drawn, as a line and the column it starts at: after the cursor where
/// `onward`, before it otherwise, round the file's end. Where `step` is
/// false, a match at the cursor is the one found.
pub(super) fn find_in(
    buffer: &Buffer,
    matcher: &Matcher,
    onward: bool,
    step: bool,
) -> Option<(usize, usize)> {
    let Some(Content::Text(text)) = buffer.content() else {
        return None;
    };
    let lines = text.lines();
    let count = lines.len();
    if count == 0 || matcher.is_empty() {
        return None;
    }
    let here = buffer.line.min(count - 1);
    let in_line = |line: usize, after: Option<usize>, before: Option<usize>| {
        let raw = lines.get(line)?;
        if !matcher.may_hold(raw, text.is_plain(line)) {
            return None;
        }
        let starts = matcher.columns(&files::shown(raw));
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
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Matcher {
    /// The query as typed where case counts, and lowercased where not.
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

    /// Whether it matches nothing, being empty.
    pub(crate) fn is_empty(&self) -> bool {
        self.query.is_empty()
    }

    /// Whether `line`, as the file holds it, may hold a match once it is
    /// drawn: worked out from its bytes, before anything of it is laid out,
    /// `plain` saying whether it is printable ASCII and tabs
    /// ([`crate::files::Text::is_plain`]).
    ///
    /// A line of printable ASCII and tabs draws as itself with the tabs
    /// made spaces, so it holds the query only where its bytes do — or,
    /// for a query holding a space, where a tab may have become one. Any
    /// other line may: a character outside ASCII can lowercase into it.
    pub(crate) fn may_hold(&self, line: &str, plain: bool) -> bool {
        if self.query.is_empty() {
            return false;
        }
        if !plain {
            return true;
        }
        let raw = files::laid_out(line);
        if !self.query.is_ascii() {
            return false;
        }
        if self.query.contains(' ') && raw.contains('\t') {
            return true;
        }
        if self.exact {
            return raw.contains(self.query.as_str());
        }
        // Each place the query's first letter is, in either case, found by
        // the standard library's byte search rather than a window at a
        // time, and the window there compared.
        let query = self.query.as_bytes();
        let held_at = |at: usize| {
            raw.as_bytes()
                .get(at..at + query.len())
                .is_some_and(|window| window.eq_ignore_ascii_case(query))
        };
        let first = query.first().copied().unwrap_or(b' ');
        let (lower, upper) = (
            char::from(first.to_ascii_lowercase()),
            char::from(first.to_ascii_uppercase()),
        );
        raw.match_indices(lower).any(|(at, _)| held_at(at))
            || (upper != lower && raw.match_indices(upper).any(|(at, _)| held_at(at)))
    }

    /// The byte ranges of `shown` the query matches, apart and in order,
    /// each covering whole glyphs.
    pub(crate) fn ranges(&self, shown: &str) -> Vec<Range<usize>> {
        if self.query.is_empty() {
            return Vec::new();
        }
        let found = match self.exact {
            true => shown
                .match_indices(self.query.as_str())
                .map(|(at, found)| at..at + found.len())
                .collect(),
            false => self.folded_ranges(shown),
        };
        whole_glyphs(shown, found)
    }

    /// The places the query is in `shown`, case ignored a character at a
    /// time.
    fn folded_ranges(&self, shown: &str) -> Vec<Range<usize>> {
        let mut found = Vec::new();
        if shown.is_ascii() && self.query.is_ascii() {
            let (held, query) = (shown.as_bytes(), self.query.as_bytes());
            let mut at = 0;
            while let Some(window) = held.get(at..at + query.len()) {
                match window.eq_ignore_ascii_case(query) {
                    true => {
                        found.push(at..at + query.len());
                        at += query.len();
                    }
                    false => at += 1,
                }
            }
            return found;
        }
        let mut chars = shown.char_indices().peekable();
        while let Some((at, _)) = chars.next() {
            if let Some(end) = self.folded_at(shown, at) {
                found.push(at..end);
                while chars.next_if(|(next, _)| *next < end).is_some() {}
            }
        }
        found
    }

    /// Where a match of the lowercased query that starts at byte `from` of
    /// `shown` ends: after the character the query ends in, even where it
    /// ends partway through what that character lowercases to.
    fn folded_at(&self, shown: &str, from: usize) -> Option<usize> {
        let mut wanted = self.query.chars().peekable();
        for (at, c) in shown.get(from..)?.char_indices() {
            for lower in c.to_lowercase() {
                match wanted.peek() {
                    Some(want) if *want == lower => {
                        wanted.next();
                    }
                    Some(_) => return None,
                    None => break,
                }
            }
            if wanted.peek().is_none() {
                return Some(from + at + c.len_utf8());
            }
        }
        None
    }

    /// The columns of `shown` where the query starts, in one pass over it.
    pub(super) fn columns(&self, shown: &str) -> Vec<usize> {
        let ranges = self.ranges(shown);
        let mut starts = ranges.iter().map(|range| range.start).peekable();
        let mut columns = Vec::with_capacity(ranges.len());
        let (mut byte, mut column) = (0, 0);
        for (glyph, width) in text::graphemes(shown) {
            if starts.peek().is_none() {
                break;
            }
            while starts.next_if(|start| *start <= byte).is_some() {
                columns.push(column);
            }
            byte += glyph.len();
            column += width;
        }
        columns.extend(starts.map(|_| column));
        columns
    }
}

/// `found`, places in `shown` in order, each widened to the glyphs it
/// touches and joined with one it then overlaps, so that a match is never
/// part of a glyph.
fn whole_glyphs(shown: &str, found: Vec<Range<usize>>) -> Vec<Range<usize>> {
    if found.is_empty() || shown.is_ascii() {
        return found;
    }
    let mut bounds = Vec::new();
    let mut byte = 0;
    for (glyph, _) in text::graphemes(shown) {
        bounds.push(byte);
        byte += glyph.len();
    }
    bounds.push(byte);
    let below = |at: usize| {
        let after = bounds.partition_point(|bound| *bound <= at);
        bounds
            .get(after.saturating_sub(1))
            .copied()
            .unwrap_or_default()
    };
    let above = |at: usize| {
        let from = bounds.partition_point(|bound| *bound < at);
        bounds.get(from).copied().unwrap_or(shown.len())
    };
    let mut whole: Vec<Range<usize>> = Vec::with_capacity(found.len());
    for range in found {
        let range = below(range.start)..above(range.end);
        match whole.last_mut() {
            Some(last) if last.end > range.start => last.end = last.end.max(range.end),
            Some(_) | None => whole.push(range),
        }
    }
    whole
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ranges` as the pairs of their ends, which read as plainly in an
    /// assertion when there is one.
    fn pairs(ranges: &[Range<usize>]) -> Vec<(usize, usize)> {
        ranges
            .iter()
            .map(|range| (range.start, range.end))
            .collect()
    }

    fn lines(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    #[test]
    fn only_the_lines_that_came_out_different_flash_and_a_line_taken_out_flashes_where_it_was() {
        let old = lines(&["a", "b", "c", "d", "e"]);
        assert_eq!(
            pairs(&changed_lines(&old, &lines(&["a", "B", "c", "D", "e"]))),
            [(1, 2), (3, 4)]
        );
        assert_eq!(changed_lines(&old, &old), Vec::<Range<usize>>::new());
        assert_eq!(
            pairs(&changed_lines(&old, &lines(&["a", "b", "d", "e"]))),
            [(2, 3)],
            "the line now where c was"
        );
        assert_eq!(
            pairs(&changed_lines(&old, &lines(&["a", "b", "c", "d"]))),
            [(3, 4)],
            "the last line, after the end taken out"
        );
    }

    #[test]
    fn a_flash_keeps_no_more_than_its_most_runs() {
        let old: Vec<String> = (0..1_000).map(|n| format!("{n}")).collect();
        let new: Vec<String> = (0..1_000)
            .map(|n| match n % 2 {
                0 => format!("{n}"),
                _ => format!("changed {n}"),
            })
            .collect();
        let runs = changed_lines(&old, &new);
        assert_eq!(runs.len(), MOST_FLASHED_RUNS);
        assert_eq!(runs.last().map(|run| run.end), Some(1_000));
        let flash = Flash {
            at: Instant::now(),
            lines: runs,
        };
        assert!(flash.holds(1) && !flash.holds(2) && flash.holds(999));
    }

    #[test]
    fn a_line_of_plain_ascii_that_cannot_hold_the_query_is_passed_over_before_it_is_laid_out() {
        let matcher = Matcher::new("needle");
        assert!(!matcher.may_hold("let value = 1;\tand a tab", true));
        assert!(matcher.may_hold("a NEEDLE here", true));
        assert!(matcher.may_hold("a nEeDlE here", true));
        assert!(
            matcher.may_hold("the K\u{212a}elvin sign", false),
            "not ASCII"
        );
        assert!(matcher.may_hold("a\u{1b}[31m", false), "a control");
        assert!(
            !Matcher::new("Needle").may_hold("a needle here", true),
            "case counts"
        );
        assert!(
            Matcher::new("a b").may_hold("a\tb", true),
            "a tab may be the space"
        );
        assert!(!Matcher::new("ß").may_hold("plain ascii", true));
        assert!(!Matcher::new("").may_hold("anything", false), "empty");
    }

    #[test]
    fn the_columns_a_query_starts_at_are_read_in_one_pass_by_cells() {
        let matcher = Matcher::new("x");
        assert_eq!(matcher.columns("x界x界x"), [0, 3, 6]);
        assert_eq!(matcher.columns("abc"), Vec::<usize>::new());
    }

    #[test]
    fn a_query_is_held_to_its_most_at_a_characters_boundary() {
        let mut query = "a".repeat(QUERY_BYTES - 1);
        push_capped(&mut query, "éé");
        assert_eq!(query.len(), QUERY_BYTES - 1, "é would pass the most");
        push_capped(&mut query, "bc");
        assert_eq!(query.len(), QUERY_BYTES);
    }
}
