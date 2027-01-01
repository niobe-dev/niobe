// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The repository's files, read for the Editor view.
//!
//! The shell touches no filesystem, so it says what it needs — a file read,
//! by its path in the repository — and the binary hands it something that
//! reads one, as [`crate::watch`] is handed a reader of the repository.
//! [`Files::open`] returns at once, and the file arrives through
//! [`Files::opened`] on a later tick, so a file on a slow disk costs a frame
//! nothing. [`Files::refresh`] asks for one open again where it may have
//! changed, and is answered the same way, or not at all where it did not.
//!
//! What arrives is already laid out for drawing: split into lines, each said
//! to be plain ASCII where it is, and for a language the highlighter reads,
//! with where it stands at every [`CHECKPOINT`]th line ([`Text::of`]). That is work in proportion to the
//! file, done where the file is read rather than on the loop, so that a frame
//! scrolled to the end of a file of a hundred thousand lines highlights the
//! rows on screen and a few hundred above them, not every line before them.
//! An image arrives decoded for the same reason ([`Pictured`]).
//!
//! A file is written back the same way: [`Files::save`] hands over the bytes
//! and the [`Version`] of the file they were edited from, and the answer
//! arrives through [`Files::saved`]. A file that no longer holds that
//! version is not written — the agent, or anything else, changed it since —
//! and the answer says what it holds now, so the work done in it is never
//! written over unseen.

use std::borrow::Cow;

use niobe_core::image::{MediaType, dimensions};
use niobe_core::thumbnail::Large;

use crate::syntax::{Highlighter, Language, State};
use crate::text;

/// Lines between one kept [`State`] and the next: the most a frame has to
/// highlight above its first row to know how that row starts.
pub const CHECKPOINT: usize = 256;

/// The most of one line the Editor lays out, in bytes. What a longer line
/// holds past it is not drawn, and the line says it was cut: a minified
/// bundle is one line of megabytes, and walking all of it on every key and
/// every frame held the shell up for a second at a time.
pub const SHOWN_LINE_BYTES: usize = 16 * 1024;

/// The most lines the Editor opens a file of.
///
/// A line is a `String` of its own once the file is laid out, so a file of
/// sixteen mebibytes of nothing but line breaks would be sixteen million of
/// them, some four hundred megabytes; a million lines is far past any source
/// file a person reads, and is refused by counting the line breaks before
/// any line is made.
pub const MOST_LINES: usize = 1_000_000;

/// Where the shell gets the repository's files from.
pub trait Files {
    /// Asks for the file at `path`, relative to the repository's root.
    /// Returns at once; the file arrives through [`Files::opened`].
    fn open(&mut self, path: &str);

    /// Asks for the file at `path` again, where it may have changed since
    /// it was read. Returns at once; where it did change, it arrives through
    /// [`Files::opened`] as an opened file does, and where nothing says it
    /// did, a reader may answer nothing at all. One asked for again while it
    /// is still being read is the same request.
    ///
    /// Reads it again whole unless a reader knows better.
    fn refresh(&mut self, path: &str) {
        self.open(path);
    }

    /// A file asked for that has been read since the last call, or `None`.
    /// Never blocks.
    fn opened(&mut self) -> Option<Opened>;

    /// Asks for `save` to be written. Returns at once; the answer arrives
    /// through [`Files::saved`].
    fn save(&mut self, save: Save);

    /// A save asked for that has been answered since the last call, or
    /// `None`. Never blocks.
    fn saved(&mut self) -> Option<Saved>;

    /// Keeps `unsaved`, the files the Editor held unsaved edits to as the
    /// session ended without the operator choosing to lose them, where the
    /// next session finds them, beside what another session in the
    /// repository kept, which keeping nothing leaves. What was kept before
    /// this session began it was handed as it started. Called once, as the
    /// session ends, after the last frame: it may wait on the disk.
    fn keep(&mut self, unsaved: Vec<Unsaved>);

    /// Asks which lines of the file at `path` the commit checked out does
    /// not hold, as the file is on disk. Returns at once; the answer arrives
    /// through [`Files::headed`].
    fn head(&mut self, path: &str);

    /// An answer to [`Files::head`] that arrived since the last call, or
    /// `None`. Never blocks.
    fn headed(&mut self) -> Option<Headed>;
    /// Asks for `search` to be made of every file the repository lists.
    /// Returns at once; the answer arrives through [`Files::searched`].
    fn search(&mut self, search: Search);

    /// An answer to [`Files::search`] that arrived since the last call, or
    /// `None`. Never blocks.
    fn searched(&mut self) -> Option<Searched>;

    /// Asks for `replace` to be written, in the order saves are. Returns at
    /// once; what became of each file arrives through [`Files::replaced`].
    fn replace(&mut self, replace: Replace);

    /// What became of a file of a [`Replace`] since the last call, or
    /// `None`. Never blocks.
    fn replaced(&mut self) -> Option<Replaced>;
}

/// What a reader says identifies the bytes of a file it read, so that a
/// save can say which it was edited from: equal only for the same bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version(String);

impl Version {
    /// The version a reader names `said`.
    pub fn new(said: String) -> Self {
        Self(said)
    }

    /// What the reader said it is, to keep it by.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A file to write, edited from what a reader read of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Save {
    /// Its path, relative to the repository's root, as it was opened by.
    pub path: String,
    /// What it is to hold.
    pub bytes: Vec<u8>,
    /// The version it was edited from, which it must still be for the save
    /// to go ahead; `None` where it was not there, which it must still not
    /// be.
    pub base: Option<Version>,
}

/// A search of every file the repository lists for a literal query, by
/// [`niobe_core::literal`]'s rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Search {
    /// Which search this is, so an answer to one asked for before it is
    /// told apart.
    pub id: u64,
    /// What is looked for.
    pub query: String,
}

/// A line a search found the query on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// The file's path, relative to the repository's root.
    pub path: String,
    /// The line, counted from one.
    pub line: usize,
    /// What the line holds.
    pub text: String,
}

/// What a [`Search`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Searched {
    /// The search it answers.
    pub id: u64,
    /// Every line found, file by file in the order the repository lists
    /// them, each file's in its order; or why there are none.
    pub matches: Result<Vec<Match>, String>,
    /// Each file a line was found in, and the version of it the lines were
    /// found in, where it was read whole: what a replacement is made over.
    pub files: Vec<(String, Option<Version>)>,
    /// Whether more was found than is listed.
    pub cut: bool,
}

/// Every occurrence of a query in some files made another text, each file
/// only where it is still the version it was searched in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replace {
    /// What is replaced, by [`niobe_core::literal`]'s rule.
    pub query: String,
    /// What it is replaced with.
    pub with: String,
    /// The files, and the version of each the search found the query in.
    pub files: Vec<(String, Version)>,
}

/// What became of one file of a [`Replace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replaced {
    /// The file's path, relative to the repository's root.
    pub path: String,
    /// Written, with how many occurrences were replaced; or not, and why.
    pub outcome: Result<usize, String>,
    /// What the write changed in the file, where it was written.
    pub changed: Option<Changed>,
}

/// What a reader found of the lines a file holds that the commit checked
/// out does not: the marks the Editor's gutter draws beside the session's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Headed {
    /// The file's path, relative to the repository's root.
    pub path: String,
    /// Each run of lines added or rewritten since the commit, with the hash
    /// of what each line holds, and each place lines were taken out — or
    /// why they could not be read: no commit, no repository, a file git
    /// does not track as such.
    pub marks: Result<Vec<niobe_core::diff::Mark>, String>,
}

/// A file's text the Editor held unsaved as a session ended with nobody to
/// ask whether to keep it — a signal, a closed terminal — kept for the next
/// session to offer back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsaved {
    /// The file's path, relative to the repository's root.
    pub path: String,
    /// What the Editor held for it, as a save would have written it.
    pub bytes: Vec<u8>,
    /// The version of the file the edits were made over, where it was read
    /// whole: a file that no longer is that version changed since.
    pub base: Option<Version>,
}

/// What became of a [`Save`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// The path it was asked for by.
    pub path: String,
    /// Whether it was written.
    pub outcome: Outcome,
    /// What the write changed in the file, where it was written.
    pub changed: Option<Changed>,
}

/// What a write the operator asked for changed in a file: the lines it
/// added and removed, and the hunk they make, as the bytes before and after
/// compare — what the session records of the operator's save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    /// Lines added; `None` where the two could not be compared.
    pub added: Option<u64>,
    /// Lines removed; `None` where the two could not be compared.
    pub removed: Option<u64>,
    /// The hunk; empty where the two could not be compared.
    pub hunks: Vec<niobe_core::diff::Hunk>,
}

impl Changed {
    /// The most lines either side of a save may hold to be compared.
    pub const MOST_LINES: usize = 200_000;

    /// What replacing `before`, a file's bytes, with `after` changed: by
    /// [`niobe_core::diff`]'s line arithmetic, where both are text.
    ///
    /// A side of more than [`Changed::MOST_LINES`] lines is not compared,
    /// and its counts are unknown: the comparison holds each line of both
    /// sides in memory, which for a file of short lines is many times its
    /// size.
    pub fn of(before: &[u8], after: &[u8]) -> Self {
        let lines = |bytes: &[u8]| bytes.iter().filter(|byte| **byte == b'\n').count();
        let comparable = lines(before) <= Self::MOST_LINES && lines(after) <= Self::MOST_LINES;
        let texts = std::str::from_utf8(before)
            .ok()
            .zip(std::str::from_utf8(after).ok())
            .filter(|_| comparable);
        let hunks = texts.and_then(|(before, after)| niobe_core::diff::file_hunks(before, after));
        let counts = match hunks.as_deref() {
            Some([]) => Some((0, 0)),
            Some(hunks) => niobe_core::diff::hunks_changed(hunks),
            None => None,
        };
        Self {
            added: counts.map(|(added, _)| added),
            removed: counts.map(|(_, removed)| removed),
            hunks: hunks.unwrap_or_default(),
        }
    }
}

/// Whether a save was written, and if not, why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Written whole: the file holds the bytes, which are this version.
    Written(Version),
    /// Not written: the file is no longer what it was edited from. What it
    /// holds now, and its version — `None` where it is not there at all.
    Changed {
        /// What it holds now.
        now: Content,
        /// Its version now.
        version: Option<Version>,
    },
    /// Not written, and why, in words the operator reads.
    Refused(String),
}

/// A file read for the Editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    /// The path it was asked for by.
    pub path: String,
    /// What it holds, or why it is not shown.
    pub content: Content,
    /// Which bytes it held, where it was read whole.
    pub version: Option<Version>,
}

/// What a file opened in the Editor holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// Text, laid out for drawing.
    Text(Text),
    /// An image that was decoded, to draw as a picture.
    Image(Pictured),
    /// Not text: bytes that are not UTF-8, or that hold a NUL, and no image
    /// that decodes. Its size.
    Binary {
        /// Its size in bytes.
        bytes: u64,
    },
    /// Larger than the Editor opens. Its size.
    TooLarge {
        /// Its size in bytes.
        bytes: u64,
        /// The most the Editor opens, in bytes.
        limit: u64,
        /// Whether `bytes` is what was read of a file that grew while it
        /// was read, which it holds at least, rather than the size it said.
        at_least: bool,
    },
    /// Text of more than [`MOST_LINES`] lines, which the Editor does not
    /// open. How many lines it holds.
    TooManyLines {
        /// Its lines, counted as [`Text::of`] would split them.
        lines: u64,
    },
    /// It could not be read, and why, in words the operator reads: not a
    /// regular file, outside the repository, gone.
    Unreadable(String),
}

/// An image file, as the Editor draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pictured {
    /// The file's size in bytes.
    pub bytes: u64,
    /// What kind of image it is, by its bytes and never its name.
    pub kind: MediaType,
    /// The image's width and height in pixels, as its header says them.
    pub sides: (u32, u32),
    /// The picture it is drawn as.
    pub picture: Large,
}

impl Pictured {
    /// The image `bytes` hold, decoded; `None` where they hold none that is.
    fn of(bytes: &[u8]) -> Option<Self> {
        Some(Self {
            bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            kind: MediaType::sniff(bytes)?,
            sides: dimensions(bytes)?,
            picture: Large::of(bytes)?,
        })
    }
}

impl Content {
    /// What `bytes`, read from `path`, are to the Editor: [`Content::text`],
    /// and where they are no text, an image where they decode to one and
    /// otherwise binary.
    ///
    /// Decoding a large image takes long enough to be seen, so it is called
    /// where a file is read and never on the loop.
    pub fn of(path: &str, bytes: Vec<u8>) -> Self {
        Self::text(path, bytes).unwrap_or_else(|bytes| match Pictured::of(&bytes) {
            Some(image) => Content::Image(image),
            None => Content::Binary {
                bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            },
        })
    }

    /// The text `bytes`, read from `path`, are, where they are UTF-8 with no
    /// NUL in them; and text of more than [`MOST_LINES`] lines is its count,
    /// worked out before any line is laid out. Handed back where they are not
    /// text.
    ///
    /// A NUL is valid UTF-8, but no text file holds one, and an image or an
    /// archive often happens to be valid UTF-8 for its first few kilobytes.
    pub(crate) fn text(path: &str, bytes: Vec<u8>) -> Result<Self, Vec<u8>> {
        if bytes.contains(&0) {
            return Err(bytes);
        }
        let held = String::from_utf8(bytes).map_err(std::string::FromUtf8Error::into_bytes)?;
        Ok(match lines_in(&held) {
            lines if lines > MOST_LINES => Content::TooManyLines {
                lines: u64::try_from(lines).unwrap_or(u64::MAX),
            },
            _ => Content::Text(Text::of(path, &held)),
        })
    }
}

/// A text file's lines, and where the highlighter stands every
/// [`CHECKPOINT`] lines of it.
///
/// It holds the file exactly: the line ending its lines share, and whether
/// the last of them ends with one, so that [`Text::bytes`] gives back the
/// bytes it was read from, and a file saved after an edit differs from what
/// was read only where it was edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    lines: Vec<String>,
    /// For each line, whether what [`laid_out`] keeps of it is printable
    /// ASCII and tabs, which draws as itself with the tabs made spaces.
    plain: Vec<bool>,
    language: Option<Language>,
    checkpoints: Checkpoints,
    crlf: bool,
    /// Whether the last line ends with a line break.
    last_break: bool,
}

/// A place in a [`Text`]: a line, counted from 0, and a byte of it, at a
/// character's boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Spot {
    /// The line, counted from 0.
    pub line: usize,
    /// The byte of the line, from its start.
    pub byte: usize,
}

impl Text {
    /// The text `held`, read from `path`, whose name says what language it
    /// is in.
    ///
    /// A file that ends with a line break has no empty line after it, as an
    /// editor shows it; an empty file is one empty line. Where every line
    /// break follows a carriage return, the two are the line ending and the
    /// lines hold neither; where only some do, a carriage return is the
    /// line's own, and is kept in it, so that writing the lines back changes
    /// none of the ones not edited. Every line is made, so [`Content::of`],
    /// which counts them first, is how a file of more than [`MOST_LINES`] is
    /// refused.
    pub fn of(path: &str, held: &str) -> Self {
        let (body, last_break) = match held.strip_suffix('\n') {
            Some(body) => (body, true),
            None => (held, false),
        };
        let mut lines: Vec<String> = body.split('\n').map(str::to_owned).collect();
        // A line a break follows: every one but the last, and the last too
        // where the file ends with one.
        let broken = lines.len() - usize::from(!last_break);
        let crlf = broken > 0
            && lines
                .get(..broken)
                .unwrap_or_default()
                .iter()
                .all(|line| line.ends_with('\r'));
        if crlf {
            for line in lines.iter_mut().take(broken) {
                line.pop();
            }
        }
        let language = Language::from_path(path);
        let checkpoints = Checkpoints::of(language, &lines);
        let plain = lines.iter().map(|line| is_plain(laid_out(line))).collect();
        Self {
            lines,
            plain,
            language,
            checkpoints,
            crlf,
            last_break,
        }
    }

    /// The bytes the text is: its lines, each ended as the file it was read
    /// from ends them, the last only where that one's was.
    pub fn bytes(&self) -> Vec<u8> {
        let ending = match self.crlf {
            true => "\r\n",
            false => "\n",
        };
        let size = self
            .lines
            .iter()
            .map(|line| line.len() + ending.len())
            .sum();
        let mut bytes = Vec::with_capacity(size);
        for (at, line) in self.lines.iter().enumerate() {
            if at > 0 {
                bytes.extend_from_slice(ending.as_bytes());
            }
            bytes.extend_from_slice(line.as_bytes());
        }
        if self.last_break {
            bytes.extend_from_slice(ending.as_bytes());
        }
        bytes
    }

    /// Whether the file holds nothing at all, which is still one empty line
    /// to draw.
    pub fn is_empty(&self) -> bool {
        !self.last_break
            && self.lines.len() == 1
            && self.lines.first().is_some_and(String::is_empty)
    }

    /// Every line, without its line ending.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Whether line `at`, counted from 0, draws as itself but for its tabs:
    /// worked out where the file is read, so that a search reading every
    /// line at each key reads no byte of one that cannot hold its query.
    pub(crate) fn is_plain(&self, at: usize) -> bool {
        self.plain.get(at).copied().unwrap_or(false)
    }

    /// The language its name says it is in, where the highlighter reads one.
    pub fn language(&self) -> Option<Language> {
        self.language
    }

    /// Whether its lines end in a carriage return and a line break.
    pub fn crlf(&self) -> bool {
        self.crlf
    }

    /// A highlighter that has read every line before `line`, resumed from
    /// the nearest checkpoint at or above it, and the line it stands at:
    /// the caller reads the lines from there to `line` to catch it up.
    ///
    /// Where an edit left the checkpoints below it as they were, they are
    /// read again first, from the edit down to `line`, until one reads as it
    /// did — after which the rest still hold — so a frame after a key typed
    /// reads the lines the key could have changed the reading of, and no
    /// more.
    pub(crate) fn highlighter_near(&mut self, line: usize) -> Option<(Highlighter, usize)> {
        let language = self.language?;
        self.checkpoints.read_down_to(language, &self.lines, line);
        let (at, state) = self.checkpoints.at_or_above(line);
        Some((Highlighter::resume(language, state), at))
    }

    /// The text from `from` to `to`, its lines joined by line breaks; empty
    /// where `to` is not after `from`.
    pub(crate) fn slice(&self, from: Spot, to: Spot) -> String {
        let (from, to) = (self.clamped(from), self.clamped(to));
        if to <= from {
            return String::new();
        }
        let line = |at: usize| self.lines.get(at).map_or("", String::as_str);
        if from.line == to.line {
            return line(from.line)
                .get(from.byte..to.byte)
                .unwrap_or_default()
                .to_owned();
        }
        let mut out = line(from.line)
            .get(from.byte..)
            .unwrap_or_default()
            .to_owned();
        for between in from.line + 1..to.line {
            out.push('\n');
            out.push_str(line(between));
        }
        out.push('\n');
        out.push_str(line(to.line).get(..to.byte).unwrap_or_default());
        out
    }

    /// Puts `with` where the text from `from` to `to` was, a line break in
    /// it starting a line, and returns what was there and the spot after
    /// what was put in; `None`, changing nothing, where the text would come
    /// to hold more than [`MOST_LINES`] lines.
    ///
    /// The lines from the first changed on lose their checkpoints' standing
    /// (see [`Text::highlighter_near`]), and only those changed are looked
    /// at again for being plain.
    pub(crate) fn replace(&mut self, from: Spot, to: Spot, with: &str) -> Option<(String, Spot)> {
        let (from, to) = (self.clamped(from), self.clamped(to));
        let (from, to) = (from.min(to), from.max(to));
        let removed = self.slice(from, to);
        let breaks = with.bytes().filter(|byte| *byte == b'\n').count();
        let kept = self.lines.len() - (to.line - from.line);
        if kept.saturating_add(breaks) > MOST_LINES {
            return None;
        }
        let head = self
            .lines
            .get(from.line)
            .and_then(|line| line.get(..from.byte))
            .unwrap_or_default();
        let tail = self
            .lines
            .get(to.line)
            .and_then(|line| line.get(to.byte..))
            .unwrap_or_default();
        let joined = format!("{head}{with}{tail}");
        let made: Vec<String> = joined.split('\n').map(str::to_owned).collect();
        let last = from.line + made.len() - 1;
        let end = Spot {
            line: last,
            byte: made.last().map_or(0, |line| line.len() - tail.len()),
        };
        let plain: Vec<bool> = made.iter().map(|line| is_plain(laid_out(line))).collect();
        let count = made.len();
        self.lines.splice(from.line..=to.line, made);
        self.plain.splice(from.line..=to.line, plain);
        self.checkpoints.edited(from.line, to.line, count);
        Some((removed, end))
    }

    /// `spot` moved onto the text: onto its last line where it is below it,
    /// and onto a character's boundary no further than its line's end.
    pub(crate) fn clamped(&self, spot: Spot) -> Spot {
        let last = self.lines.len().saturating_sub(1);
        let line = spot.line.min(last);
        let held = self.lines.get(line).map_or("", String::as_str);
        let mut byte = spot.byte.min(held.len());
        while !held.is_char_boundary(byte) {
            byte -= 1;
        }
        Spot { line, byte }
    }

    /// The spot after the last character.
    pub(crate) fn end(&self) -> Spot {
        let line = self.lines.len().saturating_sub(1);
        Spot {
            line,
            byte: self.lines.get(line).map_or(0, String::len),
        }
    }
}

/// Where a highlighter reading a text stands at lines spread down it, no
/// more than [`CHECKPOINT`] apart, the first at its first line.
///
/// An edit leaves the ones below it where their lines went, but standing as
/// they did before it ([`Checkpoints::edited`]): they are read again on the
/// way down to a line asked for, and once one below every edit reads as it
/// did, the edits made no difference to how anything below it reads, and
/// every one below it stands again.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Checkpoints {
    /// Each line, counted from 0, and where the highlighter stands at its
    /// start, in order of the lines.
    kept: Vec<(usize, State)>,
    /// How many of `kept`, from the first, are known to stand.
    fresh: usize,
    /// The line after the lowest edit since every one stood: a checkpoint
    /// above it that reads as it did says nothing of those below, since an
    /// edit between changed what they follow.
    edited_to: usize,
}

impl Checkpoints {
    /// Where a highlighter reading `lines` in `language` stands at the start
    /// of every [`CHECKPOINT`]th line; none where it reads no language.
    fn of(language: Option<Language>, lines: &[String]) -> Self {
        let Some(language) = language else {
            return Self::default();
        };
        let mut highlighter = Highlighter::new(language);
        let mut kept = Vec::with_capacity(lines.len() / CHECKPOINT + 1);
        for (at, line) in lines.iter().enumerate() {
            if at % CHECKPOINT == 0 {
                kept.push((at, highlighter.state()));
            }
            let _ = highlighter.line(&shown(line));
        }
        if kept.is_empty() {
            kept.push((0, highlighter.state()));
        }
        let fresh = kept.len();
        Self {
            kept,
            fresh,
            edited_to: 0,
        }
    }

    /// The lines from `first` to `last`, counted from 0, were made `count`
    /// lines: a checkpoint at or above `first` still stands, one among the
    /// lines replaced is gone, and one below them moves with its line and no
    /// longer stands.
    fn edited(&mut self, first: usize, last: usize, count: usize) {
        if self.kept.is_empty() {
            return;
        }
        let was = last - first + 1;
        let below = self.kept.partition_point(|(line, _)| *line <= first);
        let after = self.kept.partition_point(|(line, _)| *line <= last);
        self.kept.drain(below..after);
        for (line, _) in self.kept.iter_mut().skip(below) {
            *line = *line + count - was;
        }
        // An edit read past since stands, and says nothing of this one.
        if self.fresh == self.kept.len() {
            self.edited_to = 0;
        }
        let moved = match self.edited_to {
            to if to > last => to + count - was,
            to => to.min(first + count),
        };
        self.edited_to = moved.max(first + count);
        self.fresh = self.fresh.min(below);
    }

    /// Reads `lines` down from the last checkpoint that stands until one
    /// stands within [`CHECKPOINT`] lines above `line`, each one passed read
    /// again and one put in wherever the gap would be wider; and once one
    /// reads as it did, every one below it stands.
    fn read_down_to(&mut self, language: Language, lines: &[String], line: usize) {
        let line = line.min(lines.len().saturating_sub(1));
        let Some(&(mut at, state)) = self
            .fresh
            .checked_sub(1)
            .and_then(|last| self.kept.get(last))
        else {
            return;
        };
        let mut reading: Option<Highlighter> = None;
        loop {
            let next = self.kept.get(self.fresh).map(|(next, _)| *next);
            if at + CHECKPOINT > line && next.is_none_or(|next| next > line) {
                return;
            }
            let stop = next.map_or(at + CHECKPOINT, |next| next.min(at + CHECKPOINT));
            let highlighter = reading.get_or_insert_with(|| Highlighter::resume(language, state));
            for read in lines.get(at..stop).unwrap_or_default() {
                let _ = highlighter.line(&shown(read));
            }
            at = stop;
            let now = highlighter.state();
            match self.kept.get_mut(self.fresh) {
                Some((next, stood)) if *next == at => {
                    if *stood == now && at >= self.edited_to {
                        self.fresh = self.kept.len();
                        return;
                    }
                    *stood = now;
                }
                Some(_) | None => self.kept.insert(self.fresh, (at, now)),
            }
            self.fresh += 1;
        }
    }

    /// The checkpoint that stands nearest at or above `line`.
    fn at_or_above(&self, line: usize) -> (usize, State) {
        let standing = self.kept.get(..self.fresh).unwrap_or_default();
        let after = standing.partition_point(|(at, _)| *at <= line);
        standing
            .get(after.saturating_sub(1))
            .copied()
            .unwrap_or_default()
    }
}

/// How many lines [`Text::of`] splits `held` into: one more than the line
/// breaks before a last one that ends the file.
fn lines_in(held: &str) -> usize {
    let body = held.strip_suffix('\n').unwrap_or(held);
    body.bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        .saturating_add(1)
}

/// The start of `line` the Editor lays out: all of it, or its first
/// [`SHOWN_LINE_BYTES`] cut at a character's boundary.
pub(crate) fn laid_out(line: &str) -> &str {
    if line.len() <= SHOWN_LINE_BYTES {
        return line;
    }
    let mut end = SHOWN_LINE_BYTES;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line.get(..end).unwrap_or_default()
}

/// What [`laid_out`] keeps of `line` as the Editor draws it, and as its
/// highlighter reads it: [`shown_before_tabs`], and then tabs expanded to
/// their stops, since a cell cannot hold one — in that order, so that a tab
/// counts the cell a control before it is shown in, as the cursor does.
pub(crate) fn shown(line: &str) -> String {
    match shown_before_tabs(line) {
        Cow::Borrowed(kept) => text::expand_tabs(kept),
        Cow::Owned(kept) => text::expand_tabs(&kept),
    }
}

/// What [`laid_out`] keeps of `line` with every control character and every
/// character that draws as nothing yet carries text shown, by
/// [`text::controls_shown_in_rows`], its tabs left as they are: a file is
/// whatever the repository holds, and an escape in it would act on the
/// terminal and a byte order mark or a zero-width space read as nothing.
///
/// Each character of what is laid out is shown by one character, in order,
/// so the character at any place here stands for the one at that place
/// there: which is how the cursor, moving by the glyphs drawn, finds the
/// bytes of the line it edits (`editor::buffer::glyphs`).
pub(crate) fn shown_before_tabs(line: &str) -> Cow<'_, str> {
    text::controls_shown_in_rows(laid_out(line))
}

/// Whether `line` is printable ASCII and tabs.
fn is_plain(line: &str) -> bool {
    line.bytes()
        .all(|byte| (0x20..0x7f).contains(&byte) || byte == b'\t')
}

/// Files read from nowhere: a recorded log being looked at, or a session
/// running outside any repository. Every file asked for is answered as one
/// that could not be read.
#[derive(Debug, Default)]
pub struct Unfiled {
    asked: Vec<String>,
    saves: Vec<String>,
    heads: Vec<String>,
    searches: Vec<u64>,
    replaces: Vec<String>,
}

impl Files for Unfiled {
    fn open(&mut self, path: &str) {
        self.asked.push(path.to_owned());
    }

    fn opened(&mut self) -> Option<Opened> {
        let path = self.asked.pop()?;
        Some(Opened {
            path,
            content: Content::Unreadable("this session reads no files".to_owned()),
            version: None,
        })
    }

    fn save(&mut self, save: Save) {
        self.saves.push(save.path);
    }

    fn saved(&mut self) -> Option<Saved> {
        let path = self.saves.pop()?;
        Some(Saved {
            changed: None,
            path,
            outcome: Outcome::Refused("this session writes no files".to_owned()),
        })
    }

    fn keep(&mut self, _: Vec<Unsaved>) {}

    fn head(&mut self, path: &str) {
        self.heads.push(path.to_owned());
    }

    fn headed(&mut self) -> Option<Headed> {
        let path = self.heads.pop()?;
        Some(Headed {
            path,
            marks: Err("this session reads no repository".to_owned()),
        })
    }
    fn search(&mut self, search: Search) {
        self.searches.push(search.id);
    }

    fn searched(&mut self) -> Option<Searched> {
        let id = self.searches.pop()?;
        Some(Searched {
            id,
            matches: Err("this session reads no repository".to_owned()),
            files: Vec::new(),
            cut: false,
        })
    }

    fn replace(&mut self, replace: Replace) {
        self.replaces
            .extend(replace.files.into_iter().map(|(path, _)| path));
    }

    fn replaced(&mut self) -> Option<Replaced> {
        let path = self.replaces.pop()?;
        Some(Replaced {
            changed: None,
            path,
            outcome: Err("this session writes no files".to_owned()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_save_changed_is_counted_by_its_lines_whatever_their_endings() {
        let crlf = Changed::of(b"a\r\nb\r\n", b"a\r\nB\r\n");
        assert_eq!((crlf.added, crlf.removed), (Some(1), Some(1)));
        let made = Changed::of(b"", b"one\ntwo\n");
        assert_eq!(
            (made.added, made.removed),
            (Some(2), Some(0)),
            "a file not there before"
        );
        let unended = Changed::of(b"a\nb", b"a\nb\n");
        assert_eq!(
            (unended.added, unended.removed),
            (Some(1), Some(1)),
            "a last line that gained its break"
        );
        let binary = Changed::of(b"a\0", b"b\0");
        assert_eq!(
            (binary.added, binary.removed, binary.hunks.len()),
            (None, None, 0)
        );
        let not_text = Changed::of(b"\xff\n", b"a\n");
        assert_eq!(not_text.added, None);
    }

    #[test]
    fn a_save_of_more_lines_than_are_compared_is_counted_as_unknown_rather_than_held_whole() {
        let many = "x\n".repeat(Changed::MOST_LINES + 1);
        let changed = Changed::of(many.as_bytes(), b"x\n");
        assert_eq!((changed.added, changed.removed), (None, None));
        assert!(changed.hunks.is_empty());
    }

    fn text(path: &str, held: &str) -> Text {
        match Content::of(path, held.as_bytes().to_vec()) {
            Content::Text(text) => text,
            other => panic!("{path} read as {other:?}"),
        }
    }

    #[test]
    fn a_file_is_its_lines_without_their_endings_or_a_last_empty_one() {
        assert_eq!(text("a.txt", "one\ntwo\n").lines(), ["one", "two"]);
        assert_eq!(text("a.txt", "one\ntwo").lines(), ["one", "two"]);
        assert_eq!(text("a.txt", "").lines(), [""]);
        assert_eq!(text("a.txt", "\n\n").lines(), ["", ""]);
        let crlf = text("a.txt", "one\r\ntwo\r\n");
        assert_eq!(crlf.lines(), ["one", "two"]);
        assert!(crlf.crlf());
        assert!(!text("a.txt", "one\n").crlf());
    }

    /// A file of nothing but line breaks is as many lines as it has bytes,
    /// each a `String` of its own: past the most the Editor opens it is
    /// refused before one is made, and quickly.
    #[test]
    fn a_file_of_more_lines_than_the_editor_opens_is_its_count_and_one_at_the_most_is_text() {
        let refused = Content::of("a.txt", vec![b'\n'; MOST_LINES + 1]);
        let over = u64::try_from(MOST_LINES + 1).expect("a million fits");
        assert!(
            matches!(refused, Content::TooManyLines { lines } if lines == over),
            "laid out as text rather than counted"
        );

        let mut most = vec![b'\n'; MOST_LINES - 1];
        most.push(b'x');
        match Content::of("a.txt", most) {
            Content::Text(text) => assert_eq!(text.lines().len(), MOST_LINES),
            other => panic!("refused: {other:?}"),
        }
    }

    #[test]
    fn a_line_of_printable_ascii_and_tabs_is_plain_and_any_other_is_not() {
        let file = text("a.txt", "let a = 1;\tok\ncaf\u{e9}\na\u{1b}b\n\u{7f}\n");
        let plain: Vec<bool> = (0..5).map(|at| file.is_plain(at)).collect();
        assert_eq!(plain, [true, false, false, false, false]);
    }

    #[test]
    fn an_empty_file_is_empty_and_a_file_of_one_empty_line_is_not() {
        assert!(text("a.txt", "").is_empty());
        assert!(!text("a.txt", "\n").is_empty());
        assert!(!text("a.txt", "x").is_empty());
    }

    #[test]
    fn bytes_that_are_not_utf_8_or_hold_a_nul_are_binary_with_their_size() {
        assert_eq!(
            Content::of("a.png", vec![0x89, b'P', b'N', b'G', 0xff]),
            Content::Binary { bytes: 5 }
        );
        assert_eq!(
            Content::of("a.txt", b"text\0more".to_vec()),
            Content::Binary { bytes: 9 }
        );
    }

    /// Two pixels by one, saved as a PNG.
    fn two_pixels() -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("sides above zero");
        writer
            .write_image_data(&[200, 30, 30, 30, 30, 200])
            .expect("two pixels");
        writer.finish().expect("an image written whole");
        bytes
    }

    #[test]
    fn an_image_is_read_by_its_bytes_whatever_it_is_named_and_one_cut_short_is_binary() {
        let bytes = two_pixels();
        let size = u64::try_from(bytes.len()).expect("a few bytes");

        let Content::Image(image) = Content::of("logo.txt", bytes.clone()) else {
            panic!("not read as an image");
        };
        assert_eq!((image.bytes, image.sides), (size, (2, 1)));
        assert_eq!(image.kind, MediaType::Png);
        assert_eq!(image.picture.pixels().pixel(1, 0), [30, 30, 200, 255]);

        let cut = bytes[..bytes.len() - 20].to_vec();
        assert_eq!(
            Content::of("logo.png", cut),
            Content::Binary { bytes: size - 20 }
        );
    }

    /// What the loop asks of bytes kept from the session before, which are
    /// never decoded there.
    #[test]
    fn an_image_asked_for_as_text_is_handed_back_undecoded() {
        let bytes = two_pixels();
        assert_eq!(Content::text("logo.png", bytes.clone()), Err(bytes));
    }

    #[test]
    fn a_highlighter_resumed_from_a_checkpoint_reads_a_line_as_one_from_the_top_does() {
        // A block comment opened far above and closed far below every
        // checkpoint between: a highlighter that started fresh at a
        // checkpoint would read the lines inside it as code.
        let mut held = String::from("/*\n");
        for n in 0..(CHECKPOINT * 3) {
            held.push_str(&format!("let x{n} = \"{n}\"; // a\tb\n"));
        }
        held.push_str("*/\nfn after() {}\n");
        let mut file = text("long.rs", &held);
        assert_eq!(file.language(), Language::from_path("a.rs"));
        assert_reads_as_from_the_top(&mut file);
    }

    #[test]
    fn a_markdown_file_is_read_as_markdown_and_its_fence_as_code_past_every_checkpoint() {
        // A fence opened above and closed below the checkpoints between: a
        // highlighter that started fresh at one would read the fenced
        // shell's comments as headings.
        let mut held = String::from("# Notes\n\n```sh\n");
        for n in 0..(CHECKPOINT * 3) {
            held.push_str(&format!("# step {n}\necho \"{n}\" # it's *done*\n"));
        }
        held.push_str("```\n\nSee **this**.\n");
        let mut file = text("docs/README.md", &held);
        assert_eq!(file.language(), Some(Language::Markdown));
        let deep = 3 + CHECKPOINT * 2;
        let lines = file.lines().to_vec();
        let (mut near, start) = file.highlighter_near(deep).expect("a language");
        for before in lines.get(start..deep).expect("in the file") {
            let _ = near.line(&shown(before));
        }
        let comment = shown(&lines[deep]);
        assert!(comment.starts_with("# step"), "{comment}");
        assert_eq!(
            near.line(&comment).first().map(|token| token.kind),
            Some(crate::syntax::TokenKind::Comment),
            "a shell comment in the fence, not a heading"
        );
        assert_reads_as_from_the_top(&mut file);
    }

    /// Every line of `file`, read by a highlighter caught up from the
    /// checkpoint [`Text::highlighter_near`] gives, reads as it does read by
    /// one that started at the top.
    fn assert_reads_as_from_the_top(file: &mut Text) {
        let lines = file.lines().to_vec();
        let mut from_top = Highlighter::new(file.language().expect("a language"));
        for (at, line) in lines.iter().enumerate() {
            let expected = from_top.line(&shown(line));
            let (mut near, start) = file.highlighter_near(at).expect("a language");
            for before in lines.get(start..at).expect("in the file") {
                let _ = near.line(&shown(before));
            }
            assert_eq!(near.line(&shown(line)), expected, "line {at}");
        }
    }

    /// A small seeded generator, so a failing stream can be named by its seed.
    struct Seeded(u64);

    impl Seeded {
        fn below(&mut self, bound: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 % u64::try_from(bound.max(1)).expect("fits")).expect("fits")
        }
    }

    #[test]
    fn a_text_gives_back_every_byte_it_was_read_from() {
        for seed in 1..=2_000_u64 {
            let mut random = Seeded(seed);
            let length = random.below(12);
            let held: String = (0..length)
                .map(|_| ['a', '\r', '\n', 'é'][random.below(4)])
                .collect();
            let file = text("a.txt", &held);
            assert_eq!(
                String::from_utf8(file.bytes()).expect("text"),
                held,
                "seed {seed}"
            );
        }
    }

    #[test]
    fn a_carriage_return_before_every_break_is_the_ending_and_before_only_some_is_kept() {
        let crlf = text("a.txt", "a\r\nb\r\n");
        assert_eq!(
            (crlf.lines(), crlf.crlf()),
            (&["a".to_owned(), "b".to_owned()][..], true)
        );
        let mixed = text("a.txt", "a\r\nb\n");
        assert_eq!(mixed.lines(), ["a\r", "b"]);
        assert!(!mixed.crlf());
        let last = text("a.txt", "a\r\nb\r");
        assert_eq!(last.lines(), ["a", "b\r"], "no break follows the last line");
    }

    #[test]
    fn a_replacement_puts_its_text_in_and_says_what_it_took_out_and_where_it_ends() {
        let mut file = text("a.txt", "one\ntwo\nthree\n");
        let taken = file.replace(Spot { line: 0, byte: 1 }, Spot { line: 2, byte: 2 }, "X\nY");
        assert_eq!(
            taken,
            Some(("ne\ntwo\nth".to_owned(), Spot { line: 1, byte: 1 }))
        );
        assert_eq!(file.lines(), ["oX", "Yree"]);
        assert_eq!(file.bytes(), b"oX\nYree\n");
        assert_eq!(
            file.slice(Spot { line: 0, byte: 1 }, Spot { line: 1, byte: 1 }),
            "X\nY"
        );
        assert!(file.is_plain(1));
        let _ = file.replace(Spot { line: 1, byte: 0 }, Spot { line: 1, byte: 0 }, "é");
        assert!(!file.is_plain(1), "a line made not plain says so");
    }

    #[test]
    fn a_replacement_that_would_pass_the_most_lines_is_refused_and_changes_nothing() {
        let mut most = vec![b'\n'; MOST_LINES - 1];
        most.push(b'x');
        let Content::Text(mut file) = Content::of("a.txt", most) else {
            panic!("a file of the most lines is text");
        };
        let before = file.clone();
        assert_eq!(file.replace(Spot::default(), Spot::default(), "\n"), None);
        assert_eq!(file, before);
        assert!(
            file.replace(Spot::default(), Spot::default(), "x")
                .is_some()
        );
    }

    /// Pieces of Rust: mostly code that reads the same wherever it is, and
    /// now and then what opens or closes a comment or a string, so that an
    /// edit can change how hundreds of lines below it read, or none.
    fn piece(random: &mut Seeded) -> &'static str {
        const RARE: [&str; 3] = ["/*", "*/", "\""];
        const COMMON: [&str; 5] = ["let a = 1;", "// x", "\n", "\n\n", "fn b() {}"];
        match random.below(300) {
            0 => RARE[random.below(RARE.len())],
            _ => COMMON[random.below(COMMON.len())],
        }
    }

    #[test]
    fn a_comment_opened_above_every_checkpoint_is_read_down_past_them_and_closing_it_again_too() {
        let held = "let a = 1;\n".repeat(CHECKPOINT * 3);
        let mut file = text("a.rs", &held);
        let last = file.lines().len() - 1;
        let kind_of = |file: &mut Text, line: usize| {
            let lines = file.lines().to_vec();
            let (mut near, start) = file.highlighter_near(line).expect("a language");
            for before in lines.get(start..line).expect("in the file") {
                let _ = near.line(&shown(before));
            }
            near.line(&shown(&lines[line]))
                .first()
                .map(|token| token.kind)
        };
        let code = kind_of(&mut file, last);

        let opened = Spot { line: 10, byte: 0 };
        let _ = file.replace(opened, opened, "/*");
        assert_eq!(
            kind_of(&mut file, last),
            Some(crate::syntax::TokenKind::Comment),
            "every checkpoint below the edit is read again"
        );
        let _ = file.replace(opened, Spot { line: 10, byte: 2 }, "");
        assert_eq!(
            kind_of(&mut file, last),
            code,
            "and again once it is closed"
        );
        assert_reads_as_from_the_top(&mut file);
    }

    #[test]
    fn after_any_edits_every_line_reads_as_it_does_from_the_top() {
        for seed in 1..=60_u64 {
            let mut random = Seeded(seed);
            let mut held = String::new();
            for _ in 0..(CHECKPOINT * 4) {
                held.push_str(piece(&mut random));
                held.push('\n');
            }
            let mut file = text("a.rs", &held);
            for _ in 0..12 {
                let lines = file.lines().len();
                let from = file.clamped(Spot {
                    line: random.below(lines),
                    byte: random.below(4),
                });
                let to = file.clamped(Spot {
                    line: from.line + random.below(CHECKPOINT * 2),
                    byte: random.below(4),
                });
                let mut with = String::new();
                for _ in 0..random.below(CHECKPOINT) {
                    with.push_str(piece(&mut random));
                }
                let _ = file.replace(from, to, &with);
                // Read down to somewhere first, as a frame would, so that
                // the next edit lands on checkpoints read again and not.
                let _ = file.highlighter_near(random.below(file.lines().len()));
            }
            assert_reads_as_from_the_top(&mut file);
        }
    }

    #[test]
    fn a_file_in_no_language_the_highlighter_reads_has_no_highlighter() {
        assert_eq!(text("notes.unknownext", "a\n").highlighter_near(0), None);
    }

    #[test]
    fn a_line_is_drawn_with_its_tabs_expanded_and_its_controls_shown() {
        assert_eq!(shown("\tx"), "    x");
        let escaped = shown("a\u{1b}[31mb");
        assert!(!escaped.contains('\u{1b}'), "{escaped:?}");
        assert!(
            escaped.starts_with('a') && escaped.ends_with("[31mb"),
            "{escaped:?}"
        );
    }

    #[test]
    fn a_control_before_a_tab_is_a_cell_the_tab_counts_from() {
        assert_eq!(shown("\u{1}\tx"), "\u{2401}   x");
    }

    #[test]
    fn a_line_past_the_most_laid_out_is_cut_at_a_characters_boundary() {
        let short = "ab";
        assert_eq!(laid_out(short), short);
        let long = format!("{}é{}", "a".repeat(SHOWN_LINE_BYTES - 1), "b".repeat(10));
        let kept = laid_out(&long);
        assert_eq!(
            kept.len(),
            SHOWN_LINE_BYTES - 1,
            "é straddles the limit and is left off"
        );
        assert_eq!(shown(&long).len(), SHOWN_LINE_BYTES - 1);
    }

    #[test]
    fn a_session_that_reads_no_files_answers_each_as_unreadable() {
        let mut files = Unfiled::default();
        assert_eq!(files.opened(), None);
        files.open("src/lib.rs");
        let opened = files.opened().expect("an answer");
        assert_eq!(opened.path, "src/lib.rs");
        assert!(matches!(opened.content, Content::Unreadable(_)));
        assert_eq!(files.opened(), None);
    }
}
