// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What the Editor marks in its tree and beside a file's lines, read off the
//! session's fold: which files the agents are working in now, what the
//! session changed in each and where those lines are.
//!
//! Built again only when where the fold's calls work may have moved
//! ([`SessionState::touches_revision`]) or a file is opened, never per row or
//! per frame, nor for the words a reply streams: a
//! frame looks each row it draws up here, so a tree of fifty thousand files
//! and two thousand calls at work costs it the rows on screen. Nothing here
//! folds an event of its own; the calls at work are
//! [`SessionState::open_touches`] and the changes [`SessionState::files`],
//! and a call the fold cut short is in neither.
//!
//! A path outside the repository — one that climbs out with `..`, or an
//! absolute one — is no row of the tree, and is neither marked nor followed;
//! nor is `.`, the directory itself, which a search with no path names, nor
//! a path longer than a touch may be ([`niobe_core::Touch::MOST_BYTES`]).
//!
//! The fold places the session's lines by the changes it was told of, and a
//! file can change without it being told: a shell command's `sed -i` or
//! formatter, a `!` command, a checkout, the operator's own editor. So the
//! marks of a file open are held against the file as it was last read
//! ([`Marks::locate`]): a line is marked the session's only where it holds
//! what the session wrote there, by [`niobe_core::diff::line_hash`], and
//! where any line the session added does not, the file is said to have
//! changes not located and no removal is marked, since its place is
//! reckoned by the same numbering that no longer holds.
//!
//! [`SessionState::open_touches`]: niobe_core::SessionState::open_touches
//! [`SessionState::touches_revision`]: niobe_core::SessionState::touches_revision
//! [`SessionState::files`]: niobe_core::SessionState::files

use std::collections::{HashMap, HashSet};

use niobe_core::diff::{self, Mark};
use niobe_core::path::is_inside;
use niobe_core::{AgentId, FileChanges, Touch, TouchKind};

use crate::counts::count_in;

/// What the agents are doing to one path now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Doing {
    /// A call is changing or writing it.
    Editing,
    /// A call is reading or searching it, or waits on a question before it
    /// may change it.
    Reading,
}

impl Doing {
    /// What a call doing `kind` to a path does to it: an edit a question
    /// waits on, `asked`, has not started changing anything, and reads as
    /// reading until the operator lets it.
    pub(crate) fn of(kind: TouchKind, asked: bool) -> Self {
        match (kind, asked) {
            (TouchKind::Edit, false) => Doing::Editing,
            (TouchKind::Edit, true) | (TouchKind::Read | TouchKind::Search, _) => Doing::Reading,
        }
    }
}

/// The agents at work on one path, as its row in the tree says them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Activity {
    /// The most any of them is doing: editing outranks reading.
    pub doing: Doing,
    /// The tag of the agent the row names: the newest call's that does what
    /// [`Activity::doing`] says.
    pub tag: String,
    /// How many agents are at work on it, the session's own counted as one.
    pub agents: usize,
}

/// One place a call at work touches, as the shell hands it in.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Touched<'a> {
    /// The path, relative to where the session runs.
    pub path: &'a str,
    /// What the call does there.
    pub kind: TouchKind,
    /// The sub-agent that made the call, or `None` for the session's own.
    pub agent: Option<&'a AgentId>,
    /// Whether a question about the call waits on the operator, so it has
    /// not started changing anything.
    pub asked: bool,
}

/// What the session changed in a file, as its row's counts say it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Counts {
    /// `+12`, `+≥12`, `+1.2k`, or an em dash where no call said.
    pub added: String,
    /// The same for the lines removed, with `−`.
    pub removed: String,
}

/// Where the session's changes to a file are in it now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Located<'a> {
    /// The session changed nothing in it.
    Untouched,
    /// The session changed it, and a change did not say which lines.
    Unlocated,
    /// The session changed it, and the file has not been read as text to
    /// hold the changes against.
    Unread,
    /// The session's changes as they hold in the file as it was last read,
    /// in the file's order: each line it added that still holds what it
    /// wrote there, and its removals only where every added line does.
    At {
        /// The marks that hold.
        marks: &'a [Mark],
        /// Whether every line the session added holds what it wrote, so
        /// that `marks` are all the fold's.
        whole: bool,
    },
}

/// The session's changes to a file as they hold in its text: see
/// [`Located::At`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    marks: Vec<Mark>,
    whole: bool,
}

/// Everything the Editor marks, built from one state of the fold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Marks {
    /// The agents at work on each path, files and directories alike, each
    /// without a trailing slash.
    activity: HashMap<String, Activity>,
    /// What the session changed in each file.
    counts: HashMap<String, Counts>,
    /// Where the session's changes sit in each file asked for: `None` where
    /// a change did not say.
    lines: HashMap<String, Option<Vec<Mark>>>,
    /// Those of `lines` held against each file's text as it was last read,
    /// for each file that has been.
    found: HashMap<String, Found>,
    /// Every directory that holds a path an agent is at work on or the
    /// session changed: what a folded directory's row marks.
    under: Under,
    /// The file the newest call at work reads or changes, where one does:
    /// what the Editor follows.
    newest: Option<String>,
}

impl Marks {
    /// The marks of the calls `touched` are at work in, newest first, and
    /// of the session's changes `files`, with where the lines are kept for
    /// each of `open`. `tag` names an agent: the session's own for `None`.
    pub(crate) fn build<'a>(
        touched: impl IntoIterator<Item = Touched<'a>>,
        files: &[FileChanges],
        open: &[&str],
        tag: impl Fn(Option<&AgentId>) -> String,
    ) -> Self {
        let mut marks = Self::default();
        let mut at_work: HashMap<&str, HashSet<Option<&AgentId>>> = HashMap::new();
        for touch in touched.into_iter().filter(|touch| marked(touch.path)) {
            if marks.newest.is_none() && touch.kind != TouchKind::Search {
                marks.newest = Some(touch.path.to_owned());
            }
            let agents = at_work.entry(touch.path).or_default();
            agents.insert(touch.agent);
            let count = agents.len();
            marks.at_work(&touch, count, &tag);
        }
        let changed: Vec<&FileChanges> = files.iter().filter(|file| marked(&file.path)).collect();
        for file in &changed {
            marks.changed(file);
        }
        marks.under = Under::of(
            at_work
                .keys()
                .copied()
                .chain(changed.iter().map(|file| file.path.as_str())),
        );
        for path in open {
            if let Some(file) = files.iter().find(|file| file.path == *path) {
                marks
                    .lines
                    .insert((*path).to_owned(), file.marks().map(<[Mark]>::to_vec));
            }
        }
        marks
    }

    /// Marks `touch`'s path as worked on by its agent, `agents` agents being
    /// at work there with it. Touches come newest first, so a path keeps the
    /// first agent it met unless a later one does more.
    fn at_work(
        &mut self,
        touch: &Touched<'_>,
        agents: usize,
        tag: impl Fn(Option<&AgentId>) -> String,
    ) {
        let doing = Doing::of(touch.kind, touch.asked);
        match self.activity.get_mut(touch.path) {
            Some(known) if known.doing == Doing::Reading && doing == Doing::Editing => {
                known.doing = doing;
                known.tag = tag(touch.agent);
                known.agents = agents;
            }
            Some(known) => known.agents = agents,
            None => {
                self.activity.insert(
                    touch.path.to_owned(),
                    Activity {
                        doing,
                        tag: tag(touch.agent),
                        agents,
                    },
                );
            }
        }
    }

    /// Marks what the session changed in `file`.
    fn changed(&mut self, file: &FileChanges) {
        self.counts.insert(
            file.path.clone(),
            Counts {
                added: count_in('+', file.added, file.added_stated(), short),
                removed: count_in('−', file.removed, file.removed_stated(), short),
            },
        );
    }

    /// The agents at work on the file or directory at `path`, a directory's
    /// with or without its trailing slash.
    pub(crate) fn activity(&self, path: &str) -> Option<&Activity> {
        self.activity.get(path.strip_suffix('/').unwrap_or(path))
    }

    /// What the session changed in the file at `path`, where it changed it.
    pub(crate) fn counts(&self, path: &str) -> Option<&Counts> {
        self.counts.get(path)
    }

    /// Whether something under the directory `dir`, slash-ended, is being
    /// worked on or was changed by the session.
    pub(crate) fn is_under(&self, dir: &str) -> bool {
        self.under.holds(dir)
    }

    /// Where the session's changes to the file at `path` are, for a path
    /// [`Marks::build`] was asked to keep them for, as they held in its text
    /// when [`Marks::locate`] was last handed it.
    pub(crate) fn located(&self, path: &str) -> Located<'_> {
        match (self.lines.get(path), self.found.get(path)) {
            (None, _) => Located::Untouched,
            (Some(None), _) => Located::Unlocated,
            (Some(Some(_)), None) => Located::Unread,
            (Some(Some(_)), Some(found)) => Located::At {
                marks: &found.marks,
                whole: found.whole,
            },
        }
    }

    /// Holds the session's changes to the file at `path` against `text`, its
    /// lines as it was just read, or forgets them where it is not text.
    ///
    /// Where `before` held the same changes for it, what it found is kept
    /// rather than found again: the fold changes with every event, and
    /// hashing every line of a file the session wrote whole at each one
    /// would cost the loop in proportion to the file.
    pub(crate) fn locate(&mut self, path: &str, text: Option<&[String]>, before: Option<&Marks>) {
        let (Some(text), Some(Some(marks))) = (text, self.lines.get(path)) else {
            self.found.remove(path);
            return;
        };
        let known = before
            .filter(|before| before.lines.get(path) == self.lines.get(path))
            .and_then(|before| before.found.get(path));
        let found = match known {
            Some(found) => found.clone(),
            None => found_in(marks, text),
        };
        self.found.insert(path.to_owned(), found);
    }

    /// Carries what was found of the session's changes to the file at
    /// `path` through `moved`, the edits made to its text since, `text` its
    /// lines now.
    ///
    /// Only the lines an edit replaced are held against what the session
    /// wrote there again; the rest move with the lines they marked. Holding
    /// every line again would cost a key in a file the session wrote whole
    /// in proportion to the file, and would hold the lines below a line
    /// broken in two against the numbering they had before it.
    pub(crate) fn moved(&mut self, path: &str, moved: &[Moved], text: &[String]) {
        let Some(found) = self.found.get_mut(path) else {
            return;
        };
        for edit in moved {
            *found = carried(found, *edit, text);
        }
    }

    /// The file the newest call at work reads or changes.
    pub(crate) fn newest(&self) -> Option<&str> {
        self.newest.as_deref()
    }
}

/// The lines each file open holds that the commit checked out does not, as
/// the reader last found them on disk: held against the file's text, and
/// carried through its edits, as the session's marks are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Head {
    /// What the reader found of each file, as it found it.
    read: HashMap<String, Vec<Mark>>,
    /// What of that holds in each file's text now.
    found: HashMap<String, Found>,
}

impl Head {
    /// `marks`, the reader's answer for the file at `path`, held against
    /// `text`, its lines.
    pub(crate) fn found(&mut self, path: &str, marks: Vec<Mark>, text: Option<&[String]>) {
        self.read.insert(path.to_owned(), marks);
        self.locate(path, text);
    }

    /// What the reader found of `path` held against `text` again, its lines
    /// read anew; forgotten where it is not text.
    pub(crate) fn locate(&mut self, path: &str, text: Option<&[String]>) {
        match (text, self.read.get(path)) {
            (Some(text), Some(marks)) => {
                let found = found_in(marks, text);
                self.found.insert(path.to_owned(), found);
            }
            (None, _) | (_, None) => {
                self.found.remove(path);
            }
        }
    }

    /// The marks of `path` carried through `moved`, the edits made since,
    /// `text` its lines now.
    pub(crate) fn moved(&mut self, path: &str, moved: &[Moved], text: &[String]) {
        if let Some(found) = self.found.get_mut(path) {
            for edit in moved {
                *found = carried(found, *edit, text);
            }
        }
    }

    /// Where the lines of `path` the last commit does not hold are now.
    pub(crate) fn marks(&self, path: &str) -> &[Mark] {
        self.found
            .get(path)
            .map_or(&[], |found| found.marks.as_slice())
    }

    /// Forgets `path`, which is no longer open.
    pub(crate) fn forget(&mut self, path: &str) {
        self.read.remove(path);
        self.found.remove(path);
    }
}

/// Every directory that holds one of a set of paths at any depth, kept as
/// the paths themselves, sorted: a directory holds one where a path opens
/// with it, and the paths that do sit together in their order.
///
/// Kept so rather than as each directory above each path, which a path of
/// `n` directories would make `n` copies of, of up to its whole length each:
/// one path of 200,000 directories would be gigabytes. This is what the
/// paths are long, and a question is a search of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Under {
    paths: Vec<String>,
}

impl Under {
    /// The directories above each of `paths`.
    pub(crate) fn of<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut paths: Vec<String> = paths.into_iter().map(str::to_owned).collect();
        paths.sort_unstable();
        paths.dedup();
        Self { paths }
    }

    /// Whether the directory `dir`, slash-ended, holds one of the paths: a
    /// `dir` that does not end in `/` names no directory, and holds none.
    pub(crate) fn holds(&self, dir: &str) -> bool {
        if !dir.ends_with('/') {
            return false;
        }
        let at = self.paths.partition_point(|path| path.as_str() < dir);
        self.paths.get(at).is_some_and(|path| path.starts_with(dir))
    }
}

/// Whether `path` can be a row of the tree: inside the repository, and no
/// longer than a touch may be ([`Touch::MOST_BYTES`]), whether a call names
/// it or a change — the fold keeps a change's path as it came, and a log
/// written by hand says what it likes.
fn marked(path: &str) -> bool {
    is_inside(path) && Touch::fits(path)
}

/// `marks` as they hold in `text`, a file's lines: each run of lines the
/// session added kept only where a line holds what it wrote, and the
/// removals only where every added line does.
fn found_in(marks: &[Mark], text: &[String]) -> Found {
    let holds = |line: u64, wrote: u64| {
        let at = line.checked_sub(1).and_then(|at| usize::try_from(at).ok());
        at.and_then(|at| text.get(at))
            .is_some_and(|held| diff::line_hash(held) == wrote)
    };
    let mut kept = Vec::new();
    let mut whole = true;
    for mark in marks {
        let Mark::Added { start, lines } = mark else {
            continue;
        };
        let mut run: Option<(u64, Vec<u64>)> = None;
        for (line, wrote) in (*start..).zip(lines) {
            match holds(line, *wrote) {
                true => run.get_or_insert_with(|| (line, Vec::new())).1.push(*wrote),
                false => {
                    whole = false;
                    kept.extend(
                        run.take()
                            .map(|(start, lines)| Mark::Added { start, lines }),
                    );
                }
            }
        }
        kept.extend(run.map(|(start, lines)| Mark::Added { start, lines }));
    }
    match whole {
        true => Found {
            marks: marks.to_vec(),
            whole,
        },
        false => Found { marks: kept, whole },
    }
}

/// What one edit did to a file's lines: those from `first`, zero-based,
/// `removed` of them — at least the one it started on — replaced by
/// `inserted`, at least one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Moved {
    pub(crate) first: usize,
    pub(crate) removed: usize,
    pub(crate) inserted: usize,
}

/// `found` carried through `moved`, `text` the file's lines after it: a mark
/// above the lines replaced stays, one below moves with its line, and one on
/// a line replaced is kept where a line the edit left holds what the session
/// wrote, the first such after the last one kept, so a line an edit pushed
/// down stays marked. A removal is kept only while every mark is.
fn carried(found: &Found, moved: Moved, text: &[String]) -> Found {
    let to_u64 = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let first = to_u64(moved.first).saturating_add(1);
    let last_before = to_u64(moved.first).saturating_add(to_u64(moved.removed.max(1)));
    let last_after = to_u64(moved.first).saturating_add(to_u64(moved.inserted.max(1)));
    let shifted = |line: u64| line.saturating_sub(last_before).saturating_add(last_after);
    let mut left = Left::new(first, last_after, text);
    let mut whole = found.whole;
    let mut runs = Runs::default();
    let mut removals = Vec::new();
    for mark in &found.marks {
        match mark {
            Mark::Added { start, lines } => {
                for (line, wrote) in (*start..).zip(lines) {
                    let now = match line {
                        line if line < first => Some(line),
                        line if line > last_before => Some(shifted(line)),
                        _ => left.holding(*wrote),
                    };
                    match now {
                        Some(now) => runs.push(now, *wrote),
                        None => {
                            whole = false;
                            runs.end();
                        }
                    }
                }
                runs.end();
            }
            Mark::RemovedAbove(above) if *above <= first => {
                removals.push(Mark::RemovedAbove(*above));
            }
            Mark::RemovedAbove(above) if *above > last_before => {
                removals.push(Mark::RemovedAbove(shifted(*above)));
            }
            Mark::RemovedAbove(_) => whole = false,
        }
    }
    let mut marks = runs.done;
    if whole {
        marks.extend(removals);
        marks.sort_by_key(|mark| match mark {
            Mark::Added { start, .. } => *start,
            Mark::RemovedAbove(above) => *above,
        });
    }
    Found { marks, whole }
}

/// The lines an edit left, one-based from `first` to `last`, by the hash of
/// what each holds, hashed only once a marked line is asked after, and
/// handed out in the file's order: a line once matched, and every line above
/// it, is not matched again.
struct Left<'a> {
    first: u64,
    last: u64,
    text: &'a [String],
    by_hash: Option<HashMap<u64, Vec<u64>>>,
    next: u64,
}

impl<'a> Left<'a> {
    fn new(first: u64, last: u64, text: &'a [String]) -> Self {
        Self {
            first,
            last,
            text,
            by_hash: None,
            next: first,
        }
    }

    /// The first line left at or after the last one handed out that holds
    /// `wrote`, a line's hash.
    fn holding(&mut self, wrote: u64) -> Option<u64> {
        let (first, last, text) = (self.first, self.last, self.text);
        let by_hash = self.by_hash.get_or_insert_with(|| {
            let mut by_hash: HashMap<u64, Vec<u64>> = HashMap::new();
            for line in first..=last {
                let held = usize::try_from(line - 1).ok().and_then(|at| text.get(at));
                if let Some(held) = held {
                    by_hash.entry(diff::line_hash(held)).or_default().push(line);
                }
            }
            by_hash
        });
        let lines = by_hash.get(&wrote)?;
        let at = lines.partition_point(|line| *line < self.next);
        let line = *lines.get(at)?;
        self.next = line.saturating_add(1);
        Some(line)
    }
}

/// Added marks gathered a line at a time, each run of lines one after
/// another one mark.
#[derive(Default)]
struct Runs {
    done: Vec<Mark>,
    open: Option<(u64, Vec<u64>)>,
}

impl Runs {
    fn push(&mut self, line: u64, wrote: u64) {
        if let Some((start, lines)) = &mut self.open
            && start.saturating_add(u64::try_from(lines.len()).unwrap_or(u64::MAX)) == line
        {
            lines.push(wrote);
            return;
        }
        self.end();
        self.open = Some((line, vec![wrote]));
    }

    fn end(&mut self) {
        if let Some((start, lines)) = self.open.take() {
            self.done.push(Mark::Added { start, lines });
        }
    }
}

/// A count of lines in the few cells a row of the tree gives it: as it is up
/// to 999, then in thousands — `1.2k`, `12k` — and millions, each cut down,
/// never rounded up, so a figure never claims more than was counted.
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

#[cfg(test)]
mod tests {
    use super::*;
    use niobe_core::SessionState;
    use niobe_core::diff::Hunk;
    use niobe_core::event::{ChangeScope, Event};

    fn touched<'a>(path: &'a str, kind: TouchKind, agent: Option<&'a AgentId>) -> Touched<'a> {
        Touched {
            path,
            kind,
            agent,
            asked: false,
        }
    }

    fn tag(agent: Option<&AgentId>) -> String {
        agent.map_or_else(|| "claude".to_owned(), ToString::to_string)
    }

    fn built(touches: Vec<Touched<'_>>) -> Marks {
        Marks::build(touches, &[], &[], tag)
    }

    fn changes(events: &[Event]) -> Vec<FileChanges> {
        SessionState::replay(events).files().to_vec()
    }

    fn lines(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    fn wrote(start: u64, texts: &[&str]) -> Mark {
        Mark::Added {
            start,
            lines: texts.iter().map(|text| diff::line_hash(text)).collect(),
        }
    }

    fn change(path: &str, added: Option<u64>, removed: Option<u64>, hunks: Vec<Hunk>) -> Event {
        Event::FileChange {
            path: path.to_owned(),
            added,
            removed,
            hunks,
            scope: ChangeScope::Project,
        }
    }

    #[test]
    fn a_file_being_read_is_marked_reading_by_the_agent_reading_it() {
        let marks = built(vec![touched("src/lib.rs", TouchKind::Read, None)]);
        assert_eq!(
            marks.activity("src/lib.rs"),
            Some(&Activity {
                doing: Doing::Reading,
                tag: "claude".to_owned(),
                agents: 1,
            })
        );
        assert_eq!(marks.activity("src/main.rs"), None);
    }

    #[test]
    fn editing_outranks_reading_and_names_the_newest_editor() {
        let reader = AgentId::new("reader");
        let editor = AgentId::new("editor");
        let marks = built(vec![
            touched("a.rs", TouchKind::Read, Some(&reader)),
            touched("a.rs", TouchKind::Edit, Some(&editor)),
            touched("a.rs", TouchKind::Edit, None),
        ]);
        assert_eq!(
            marks.activity("a.rs"),
            Some(&Activity {
                doing: Doing::Editing,
                tag: "editor".to_owned(),
                agents: 3,
            })
        );
    }

    #[test]
    fn two_calls_of_one_agent_on_a_path_are_one_agent_at_work_there() {
        let marks = built(vec![
            touched("a.rs", TouchKind::Read, None),
            touched("a.rs", TouchKind::Search, None),
        ]);
        assert_eq!(marks.activity("a.rs").map(|at| at.agents), Some(1));
    }

    #[test]
    fn an_edit_waiting_on_a_question_is_not_editing_yet() {
        let mut asked = touched("a.rs", TouchKind::Edit, None);
        asked.asked = true;
        let marks = built(vec![asked]);
        assert_eq!(
            marks.activity("a.rs").map(|at| at.doing),
            Some(Doing::Reading)
        );
    }

    #[test]
    fn a_search_of_a_directory_marks_the_directory_and_the_root_marks_nothing() {
        let marks = built(vec![
            touched("src", TouchKind::Search, None),
            touched(".", TouchKind::Search, None),
        ]);
        assert!(marks.activity("src/").is_some());
        assert!(marks.activity("src").is_some());
        assert!(marks.activity(".").is_none());
        assert!(marks.activity("").is_none());
    }

    #[test]
    fn a_path_outside_the_repository_is_neither_marked_nor_followed() {
        let marks = built(vec![
            touched("../elsewhere/a.rs", TouchKind::Edit, None),
            touched("/etc/hosts", TouchKind::Read, None),
            touched("..", TouchKind::Search, None),
        ]);
        assert_eq!(marks, Marks::default());
    }

    #[test]
    fn every_directory_above_a_path_at_work_or_changed_holds_something() {
        let files = changes(&[change("web/hooks/use.ts", Some(1), Some(0), Vec::new())]);
        let marks = Marks::build(
            [touched("src/a/b.rs", TouchKind::Read, None)],
            &files,
            &[],
            tag,
        );
        for dir in ["src/", "src/a/", "web/", "web/hooks/"] {
            assert!(marks.is_under(dir), "{dir}");
        }
        assert!(!marks.is_under("src/a/b.rs/"));
        assert!(!marks.is_under("docs/"));
    }

    /// A path past what a touch may hold is no row of a repository's tree,
    /// whether a call names it or a change: a log written by hand can say
    /// either, and the fold keeps a change's path as it came.
    #[test]
    fn a_path_longer_than_a_touch_may_be_is_neither_marked_nor_counted() {
        let deep = format!("{}x.rs", "a/".repeat(2_049));
        let files = changes(&[change(&deep, Some(1), Some(0), Vec::new())]);
        let marks = Marks::build([touched(&deep, TouchKind::Edit, None)], &files, &[], tag);

        assert_eq!(marks, Marks::default());
    }

    /// Every directory above a path is held in the path's own bytes, so a
    /// path of 200,000 directories costs what it is long rather than what
    /// each of its directories would be, copied.
    #[test]
    fn the_directories_above_a_path_of_any_depth_are_held_in_its_own_bytes() {
        let deep = format!("{}x.rs", "a/".repeat(200_000));
        let under = Under::of([deep.as_str(), "src/lib.rs"]);

        assert!(under.holds("a/"));
        assert!(under.holds(&"a/".repeat(200_000)));
        assert!(!under.holds(&"a/".repeat(200_001)));
        assert!(under.holds("src/"));
        assert!(!under.holds("src"), "a directory is slash-ended");
        assert!(!under.holds(""));
        assert!(!under.holds("sr/"));
    }

    #[test]
    fn the_newest_file_read_or_changed_is_followed_and_a_search_is_not() {
        let marks = built(vec![
            touched("src", TouchKind::Search, None),
            touched("../out.rs", TouchKind::Edit, None),
            touched("src/new.rs", TouchKind::Edit, None),
            touched("src/old.rs", TouchKind::Read, None),
        ]);
        assert_eq!(marks.newest(), Some("src/new.rs"));
        assert_eq!(built(Vec::new()).newest(), None);
    }

    #[test]
    fn counts_say_both_sides_with_a_floor_or_a_dash_where_a_call_did_not_say() {
        let files = changes(&[
            change("whole.rs", Some(12), Some(3), Vec::new()),
            change("floor.rs", Some(4), None, Vec::new()),
            change("floor.rs", Some(2), Some(1), Vec::new()),
            change("unsaid.rs", None, None, Vec::new()),
            change("big.rs", Some(1_234), Some(56_789), Vec::new()),
        ]);
        let marks = Marks::build([], &files, &[], tag);
        let said = |path: &str| {
            marks
                .counts(path)
                .map(|counts| (counts.added.as_str(), counts.removed.as_str()))
        };
        assert_eq!(said("whole.rs"), Some(("+12", "−3")));
        assert_eq!(said("floor.rs"), Some(("+6", "−≥1")));
        assert_eq!(said("unsaid.rs"), Some(("—", "—")));
        assert_eq!(said("big.rs"), Some(("+1.2k", "−56k")));
        assert_eq!(said("other.rs"), None);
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
    fn where_the_lines_are_is_kept_for_the_files_open_and_unknown_where_unsaid() {
        let added = Hunk::created("one\ntwo\n").expect("two lines");
        let files = changes(&[
            change("a.rs", Some(2), Some(0), vec![added]),
            change("b.rs", None, None, Vec::new()),
        ]);
        let mut marks = Marks::build([], &files, &["a.rs", "b.rs", "c.rs"], tag);
        assert_eq!(marks.located("a.rs"), Located::Unread, "not read yet");
        marks.locate("a.rs", Some(&lines(&["one", "two"])), None);
        let wrote = Mark::Added {
            start: 1,
            lines: vec![diff::line_hash("one"), diff::line_hash("two")],
        };
        assert_eq!(
            marks.located("a.rs"),
            Located::At {
                marks: &[wrote],
                whole: true
            }
        );
        assert_eq!(marks.located("b.rs"), Located::Unlocated);
        assert_eq!(marks.located("c.rs"), Located::Untouched);

        let unasked = Marks::build([], &files, &[], tag);
        assert_eq!(unasked.located("a.rs"), Located::Untouched);
    }

    /// Lines 2 and 3 the session wrote and line 5 above which it removed
    /// some; the file now holds the session's `b` but not its `c`, which a
    /// change nobody reported rewrote. Only `b` is the session's, and the
    /// removal, placed by the numbering that no longer holds, is not drawn.
    #[test]
    fn only_a_line_that_holds_what_the_session_wrote_is_marked_and_no_removal_once_one_does_not() {
        let fold = [
            wrote(2, &["b", "c"]),
            Mark::RemovedAbove(5),
            wrote(7, &["g"]),
        ];
        let found = found_in(&fold, &lines(&["a", "b", "C", "d", "e", "f", "g"]));
        assert_eq!(
            found,
            Found {
                marks: vec![wrote(2, &["b"]), wrote(7, &["g"])],
                whole: false,
            }
        );

        let held = found_in(&fold, &lines(&["a", "b", "c", "d", "e", "f", "g"]));
        assert_eq!(
            held,
            Found {
                marks: fold.to_vec(),
                whole: true,
            }
        );

        let shorter = found_in(&fold, &lines(&["a", "b"]));
        assert_eq!(shorter.marks, [wrote(2, &["b"])]);
        assert!(!shorter.whole, "a line past the file's end holds nothing");
    }

    fn held(marks: Vec<Mark>) -> Found {
        Found { marks, whole: true }
    }

    #[test]
    fn a_line_broken_above_the_sessions_lines_carries_every_mark_down_one() {
        let found = held(vec![
            wrote(2, &["b", "c"]),
            Mark::RemovedAbove(5),
            wrote(7, &["g"]),
        ]);
        let text = lines(&["", "a", "b", "c", "d", "e", "f", "g"]);
        let broken = Moved {
            first: 0,
            removed: 1,
            inserted: 2,
        };
        assert_eq!(
            carried(&found, broken, &text),
            held(vec![
                wrote(3, &["b", "c"]),
                Mark::RemovedAbove(6),
                wrote(8, &["g"]),
            ])
        );
    }

    #[test]
    fn a_line_typed_into_is_the_sessions_no_longer_and_the_lines_around_it_stay() {
        let found = held(vec![
            wrote(2, &["b", "c"]),
            Mark::RemovedAbove(5),
            wrote(7, &["g"]),
        ]);
        let text = lines(&["a", "bx", "c", "d", "e", "f", "g"]);
        let typed = Moved {
            first: 1,
            removed: 1,
            inserted: 1,
        };
        assert_eq!(
            carried(&found, typed, &text),
            Found {
                marks: vec![wrote(3, &["c"]), wrote(7, &["g"])],
                whole: false,
            },
            "a removal is drawn only while every line holds what the session wrote"
        );
    }

    #[test]
    fn lines_joined_lose_their_marks_and_the_lines_below_move_up() {
        let found = held(vec![wrote(2, &["b", "c"]), wrote(7, &["g"])]);
        let text = lines(&["a", "bc", "d", "e", "f", "g"]);
        let joined = Moved {
            first: 1,
            removed: 2,
            inserted: 1,
        };
        assert_eq!(
            carried(&found, joined, &text),
            Found {
                marks: vec![wrote(6, &["g"])],
                whole: false,
            }
        );
    }

    #[test]
    fn a_line_that_held_none_of_the_sessions_stays_unmarked_whatever_is_typed_into_it() {
        let found = Found {
            marks: vec![wrote(1, &["a"]), wrote(3, &["c"])],
            whole: false,
        };
        let text = lines(&["a", "b", "c"]);
        let edited = Moved {
            first: 1,
            removed: 1,
            inserted: 1,
        };
        assert_eq!(
            carried(&found, edited, &text).marks,
            [wrote(1, &["a"]), wrote(3, &["c"])],
            "line 2 was never the session's"
        );
        let mut marks = Marks::default();
        marks
            .lines
            .insert("a.rs".to_owned(), Some(vec![wrote(1, &["a", "b"])]));
        marks.found.insert(
            "a.rs".to_owned(),
            Found {
                marks: vec![wrote(1, &["a"])],
                whole: false,
            },
        );
        marks.moved("a.rs", &[edited], &lines(&["a", "b"]));
        assert_eq!(
            marks.located("a.rs"),
            Located::At {
                marks: &[wrote(1, &["a"])],
                whole: false
            },
            "what the found marks no longer hold is not found again from the fold"
        );
    }

    #[test]
    fn what_was_found_is_kept_while_the_fold_says_the_same_and_found_again_when_it_does_not() {
        let added = Hunk::created("one\n").expect("one line");
        let files = changes(&[change("a.rs", Some(1), Some(0), vec![added])]);
        let mut before = Marks::build([], &files, &["a.rs"], tag);
        before.locate("a.rs", Some(&lines(&["one"])), None);

        let mut same = Marks::build([], &files, &["a.rs"], tag);
        same.locate("a.rs", Some(&lines(&["other"])), Some(&before));
        assert!(
            matches!(same.located("a.rs"), Located::At { whole: true, .. }),
            "the same changes are not hashed again"
        );

        let more = Hunk::created("two\n").expect("one line");
        let files = changes(&[change("a.rs", Some(1), Some(0), vec![more])]);
        let mut changed = Marks::build([], &files, &["a.rs"], tag);
        changed.locate("a.rs", Some(&lines(&["one"])), Some(&before));
        assert!(matches!(
            changed.located("a.rs"),
            Located::At { whole: false, .. }
        ));

        changed.locate("a.rs", None, None);
        assert_eq!(changed.located("a.rs"), Located::Unread, "not text");
    }
}
