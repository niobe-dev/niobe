// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What reads the repository's files for the shell's Editor.
//!
//! The Editor opens a file by its path in the repository; this reads it on a
//! thread of its own, one file after another in the order they were asked
//! for, since a file on a slow or network disk can take seconds and the shell
//! has a frame to draw every tick. The file is laid out for drawing there
//! too ([`niobe_tui::Content::of`]): its lines split and its highlighting's
//! checkpoints worked out, which is work in proportion to the file.
//!
//! A path is read only where it resolves, links followed, to a file inside
//! the repository's root: the tree lists what git lists, and git lists a
//! committed link to `/etc` or to a home directory's keys as readily as a
//! file. The file is then opened by the directories on the way, each from
//! the one above without following a link ([`inside::read`]), so a
//! directory changed for a link since the path was found is refused rather
//! than read through, and it must be a regular file, opened without waiting
//! on it, so a FIFO or a device is
//! refused rather than read; it is read no further than [`LIMIT`], past
//! which its size is shown instead.
//!
//! A file asked for again ([`Files::refresh`]) is read again only where its
//! length, its modification time or which file it is has changed since it
//! was last answered for, and otherwise is not answered at all: the Editor
//! asks after every shell command and every change the session makes, and a
//! file of megabytes laid out again for each would keep the thread at it. A
//! file asked for again while it is still waiting to be read is asked for
//! once.
//!
//! A file read whole is named by the SHA-256 of its bytes ([`Version`]), and
//! a save says which it was edited from. The thread writes a save — in the
//! order it was asked, after every read asked before it — only where the
//! path, links followed, leads to a file inside the root and not under any
//! `.git`, and only where the file still holds the bytes of that version, or
//! is still not there where it was not: otherwise it writes nothing, and
//! answers with what the file holds now. The write itself goes through each
//! directory on the way without following a link
//! ([`niobe_config::inside::replace`]), so a directory changed for a link
//! since the path was found is refused rather than written through. Nothing
//! is written past [`LIMIT`], which the Editor could not read back.
//!
//! A process that can start no thread reads nothing, since reading on the
//! caller's thread would hold the frame up for as long as the disk takes:
//! every file opened is answered as unread, a file asked for again is not
//! answered, so the Editor keeps what it showed of it, and every save is
//! refused.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Weak};
use std::time::SystemTime;

use niobe_config::inside::{self, Found, Replaced};
use niobe_config::read::{self, Held, Identity};
use niobe_tui::{
    Content, Files, Headed, Match, Opened, Outcome, Replace, Save, Saved, Search, Searched, Version,
};

/// The most the Editor opens of a file, in bytes: well past any source file
/// a person reads, and small enough that a file's lines and its
/// highlighting's checkpoints are laid out in a moment.
pub const LIMIT: u64 = 16 * 1024 * 1024;

/// What a file opened is answered with where no thread could start to
/// read it.
const NO_THREAD: &str = "no reader thread could start";

/// Starts the work of reading on a thread of its own, or says why not.
type Spawn = fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// Reads the files of the repository at a root, for the Editor.
#[derive(Debug)]
pub struct Reader {
    root: PathBuf,
    asking: Option<Sender<Ask>>,
    answers: Option<Receiver<Reply>>,
    /// What became of each save, on a queue of its own so that neither
    /// kind of answer is read off the other's.
    saves: Option<Receiver<Saved>>,
    /// What was found of each file against the last commit, on a queue of
    /// its own.
    heads: Option<Receiver<Headed>>,
    /// What each search found, each made on a thread of its own so that a
    /// long one holds up no file being opened.
    found: Receiver<Searched>,
    finds: Sender<Searched>,
    /// Held for the newest search alone, which holds it weakly: a search
    /// whose hold is gone — a newer one began, or the shell closed — ends
    /// its git, and nobody is answered, since the shell passes over every
    /// answer but the newest's.
    wanted: Arc<()>,
    /// What became of each file a replacement was asked for.
    replaced: Option<Receiver<niobe_tui::Replaced>>,
    /// Saves answered without writing, where no thread could start.
    unsaved: VecDeque<Saved>,
    /// Replacements answered without writing, where no thread could start.
    unreplaced: VecDeque<niobe_tui::Replaced>,
    /// The files asked for again and not yet answered.
    refreshing: HashSet<String>,
    /// Answers made without reading, where no thread could start to read.
    unread: VecDeque<Opened>,
    /// How the reading thread is started.
    spawn: Spawn,
    /// The edits the session was handed as it started, held where they
    /// were taken to until what it still holds unsaved is kept.
    taken: Option<crate::recover::Taken>,
    /// Each file's edits that could not be kept as the session ended.
    unkept: Vec<crate::recover::Unkept>,
}

/// What the thread is asked: a file read, or a save written.
#[derive(Debug)]
enum Ask {
    Read(Read),
    Save(Save),
    /// Which lines of the file the last commit does not hold.
    Head(String),
    /// A query replaced in some files.
    Replace(Replace),
}

/// A file to read, or to read again where it moved.
#[derive(Debug)]
enum Read {
    Open(String),
    Refresh(String),
}

/// What the thread says back.
#[derive(Debug)]
enum Reply {
    /// The file, read.
    Opened(Opened),
    /// The file asked for again had not moved, and was not read.
    Unmoved(String),
}

/// What says whether a file moved since it was read: its length, when it
/// was last written and which file it is, so a file replaced by another of
/// the same length and time is read again too.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    len: u64,
    modified: Option<SystemTime>,
    file: Identity,
}

/// Where a path in the repository really is, links followed, and what that
/// is, looked at as it was found.
struct Inside {
    metadata: std::fs::Metadata,
    /// The root, links followed, and the file's path inside it.
    relative: (PathBuf, PathBuf),
}

impl Reader {
    /// A reader of the repository whose root is `root`. No thread is started
    /// until a file is first asked for.
    pub fn at(root: PathBuf) -> Self {
        let (finds, found) = mpsc::channel();
        Self {
            root,
            asking: None,
            answers: None,
            saves: None,
            heads: None,
            found,
            finds,
            wanted: Arc::new(()),
            replaced: None,
            unsaved: VecDeque::new(),
            unreplaced: VecDeque::new(),
            refreshing: HashSet::new(),
            unread: VecDeque::new(),
            spawn: spawn_named,
            taken: None,
            unkept: Vec::new(),
        }
    }

    /// The reader, holding `taken`, the edits handed to the session as it
    /// started, until the session keeps what it still holds unsaved; let go
    /// of only then, so a session that ends before it does leaves them for
    /// the next.
    #[must_use]
    pub fn holding(mut self, taken: Option<crate::recover::Taken>) -> Self {
        self.taken = taken;
        self
    }

    /// Each file's unsaved edits that could not be kept as the session
    /// ended, with why, for the binary to say once the terminal is its own.
    pub fn unkept(&mut self) -> Vec<crate::recover::Unkept> {
        std::mem::take(&mut self.unkept)
    }

    /// The thread's end of the queue, started where it is not yet.
    fn queue(&mut self) -> Option<&Sender<Ask>> {
        if self.asking.is_none() {
            let (asking, asked) = mpsc::channel::<Ask>();
            let (answered, answers) = mpsc::channel();
            let (written, saves) = mpsc::channel();
            let (found, heads) = mpsc::channel();
            let (wrote, replaced) = mpsc::channel();
            let root = self.root.clone();
            let started = (self.spawn)(Box::new(move || {
                let mut seen = HashMap::new();
                for ask in asked {
                    // Nobody left to hand it to is a shell that has
                    // closed, and the thread ends with the queue.
                    let handed = match ask {
                        Ask::Save(save) => written.send(saved(&root, save, &mut seen)).is_ok(),
                        Ask::Read(read) => answered.send(answer(&root, read, &mut seen)).is_ok(),
                        Ask::Head(path) => {
                            let marks = crate::repo::head_marks(&root, &path);
                            found.send(Headed { path, marks }).is_ok()
                        }
                        Ask::Replace(replace) => replace_in(&root, replace, &mut seen)
                            .into_iter()
                            .all(|done| wrote.send(done).is_ok()),
                    };
                    if !handed {
                        break;
                    }
                }
            }));
            if started.is_err() {
                return None;
            }
            self.asking = Some(asking);
            self.answers = Some(answers);
            self.saves = Some(saves);
            self.heads = Some(heads);
            self.replaced = Some(replaced);
        }
        self.asking.as_ref()
    }
}

impl Reader {
    /// Answers `path`, opened, as unread, where no thread could start to
    /// read it.
    fn unread(&mut self, path: &str) {
        self.unread.push_back(Opened {
            path: path.to_owned(),
            content: Content::Unreadable(NO_THREAD.to_owned()),
            version: None,
        });
    }
}

impl Files for Reader {
    fn open(&mut self, path: &str) {
        let sent = self
            .queue()
            .is_some_and(|queue| queue.send(Ask::Read(Read::Open(path.to_owned()))).is_ok());
        if !sent {
            self.unread(path);
        }
    }

    fn refresh(&mut self, path: &str) {
        if self.refreshing.contains(path) {
            return;
        }
        // Where it cannot be asked, nothing answers: the file is one the
        // Editor shows, and what it shows of it stands rather than give way
        // to a reason it was not read again.
        let sent = self.queue().is_some_and(|queue| {
            queue
                .send(Ask::Read(Read::Refresh(path.to_owned())))
                .is_ok()
        });
        if sent {
            self.refreshing.insert(path.to_owned());
        }
    }

    fn save(&mut self, save: Save) {
        let path = save.path.clone();
        let sent = self
            .queue()
            .is_some_and(|queue| queue.send(Ask::Save(save)).is_ok());
        if !sent {
            self.unsaved.push_back(Saved {
                changed: None,
                path,
                outcome: Outcome::Refused(NO_THREAD.to_owned()),
            });
        }
    }

    fn saved(&mut self) -> Option<Saved> {
        if let Some(unsaved) = self.unsaved.pop_front() {
            return Some(unsaved);
        }
        self.saves.as_ref()?.try_recv().ok()
    }

    fn opened(&mut self) -> Option<Opened> {
        if let Some(unread) = self.unread.pop_front() {
            return Some(unread);
        }
        loop {
            match self.answers.as_ref()?.try_recv().ok()? {
                Reply::Opened(opened) => {
                    self.refreshing.remove(&opened.path);
                    return Some(opened);
                }
                Reply::Unmoved(path) => {
                    self.refreshing.remove(&path);
                }
            }
        }
    }

    fn head(&mut self, path: &str) {
        // Where no thread can start, nothing is found and the gutter shows
        // the session's marks alone.
        if let Some(queue) = self.queue() {
            let _ = queue.send(Ask::Head(path.to_owned()));
        }
    }

    fn headed(&mut self) -> Option<Headed> {
        self.heads.as_ref()?.try_recv().ok()
    }

    fn search(&mut self, search: Search) {
        let root = self.root.clone();
        let finds = self.finds.clone();
        // The search before, wherever it is, is given up with its hold.
        self.wanted = Arc::new(());
        let wanted = Arc::downgrade(&self.wanted);
        let started = std::thread::Builder::new()
            .name("search".to_owned())
            .spawn(move || {
                if let Some(found) = searched(&root, search, &|| superseded(&wanted)) {
                    // Nobody waits on it once the shell has closed.
                    let _ = finds.send(found);
                }
            });
        if let Err(error) = started {
            let _ = self.finds.send(Searched {
                id: 0,
                matches: Err(format!("no thread could be started to search: {error}")),
                files: Vec::new(),
                cut: false,
            });
        }
    }

    fn searched(&mut self) -> Option<Searched> {
        self.found.try_recv().ok()
    }

    fn replace(&mut self, replace: Replace) {
        let refused: Vec<String> = replace.files.iter().map(|(path, _)| path.clone()).collect();
        let sent = self
            .queue()
            .is_some_and(|queue| queue.send(Ask::Replace(replace)).is_ok());
        if !sent {
            self.unreplaced
                .extend(refused.into_iter().map(|path| niobe_tui::Replaced {
                    changed: None,
                    path,
                    outcome: Err(NO_THREAD.to_owned()),
                }));
        }
    }

    fn replaced(&mut self) -> Option<niobe_tui::Replaced> {
        if let Some(refused) = self.unreplaced.pop_front() {
            return Some(refused);
        }
        self.replaced.as_ref()?.try_recv().ok()
    }

    fn keep(&mut self, unsaved: Vec<niobe_tui::Unsaved>) {
        // The session is over and the terminal is about to be handed back:
        // what was not kept is said once it has been, by the binary.
        self.unkept = crate::recover::keep(&self.root, &unsaved);
        if let Some(taken) = self.taken.take() {
            taken.release(&self.unkept);
        }
    }
}

/// What the thread says to `read`, against what it last read of each file:
/// a file asked for again that has not moved since is not read. A file's
/// stamp is taken before it is read, so a write while it is read moves it
/// for the next ask.
fn answer(root: &Path, read: Read, seen: &mut HashMap<String, Seen>) -> Reply {
    let (path, again) = match read {
        Read::Open(path) => (path, false),
        Read::Refresh(path) => (path, true),
    };
    let now = seen_of(root, &path);
    if again && now.is_some() && seen.get(&path) == now.as_ref() {
        return Reply::Unmoved(path);
    }
    match now {
        Some(now) => seen.insert(path.clone(), now),
        None => seen.remove(&path),
    };
    let (content, version) = content(root, &path);
    Reply::Opened(Opened {
        path,
        content,
        version,
    })
}

/// What became of `save`, written under `root` where the file still holds
/// what it was edited from. A file written is what the next ask for it is
/// measured against, so the write the Editor made is not read back to it.
fn saved(root: &Path, save: Save, seen: &mut HashMap<String, Seen>) -> Saved {
    let (outcome, changed) = match write(root, &save) {
        Ok((outcome, changed)) => (outcome, changed),
        Err(why) => (Outcome::Refused(why), None),
    };
    if matches!(outcome, Outcome::Written(_)) {
        match seen_of(root, &save.path) {
            Some(now) => seen.insert(save.path.clone(), now),
            None => seen.remove(&save.path),
        };
    }
    Saved {
        changed,
        path: save.path,
        outcome,
    }
}

/// `save` written under `root`, or what the file holds now where that is not
/// what it was edited from; or why it was not, in words the operator reads.
/// What writing `save` came to, and what it changed in the file where it
/// was written: worked out from the bytes the file held as the write went
/// ahead over them, which are what the operator's save replaced.
fn write(root: &Path, save: &Save) -> Result<(Outcome, Option<niobe_tui::Changed>), String> {
    if u64::try_from(save.bytes.len()).unwrap_or(u64::MAX) > LIMIT {
        return Err(format!(
            "it would be larger than the {} MiB the Editor opens",
            LIMIT / (1024 * 1024)
        ));
    }
    let (root, relative) = writable(root, &save.path)?;
    let mut before: Vec<u8> = Vec::new();
    let replaced = inside::replace(&root, &relative, &save.bytes, LIMIT, |found| {
        if let Found::Held(Held::Bytes(held)) = found {
            before.clone_from(held);
        }
        version_found(found) == Some(save.base.clone())
    })
    .map_err(|error| error.to_string())?;
    let outcome = match replaced {
        Replaced::Written => {
            return Ok((
                Outcome::Written(version_of(&save.bytes)),
                Some(niobe_tui::Changed::of(&before, &save.bytes)),
            ));
        }
        Replaced::Kept(Found::Absent) => Outcome::Changed {
            now: Content::Unreadable("it is not there any more".to_owned()),
            version: None,
        },
        Replaced::Kept(Found::Held(Held::Bytes(bytes))) => Outcome::Changed {
            version: Some(version_of(&bytes)),
            now: Content::of(&save.path, bytes),
        },
        Replaced::Kept(Found::Held(Held::Larger { .. })) => {
            return Err(format!(
                "it is larger than the {} MiB the Editor opens now",
                LIMIT / (1024 * 1024)
            ));
        }
    };
    Ok((outcome, None))
}

/// Which version `found` is, as a save's base names it: `Some(None)` where
/// nothing is there, and `None` where what is there has no version, being
/// larger than is read.
fn version_found(found: &Found) -> Option<Option<Version>> {
    match found {
        Found::Absent => Some(None),
        Found::Held(Held::Bytes(bytes)) => Some(Some(version_of(bytes))),
        Found::Held(Held::Larger { .. }) => None,
    }
}

/// The version that names `bytes`: their SHA-256, in hex.
fn version_of(bytes: &[u8]) -> Version {
    Version::new(read::digest_of(bytes))
}

/// Whether the search that holds `wanted` has been given up.
fn superseded(wanted: &Weak<()>) -> bool {
    wanted.strong_count() == 0
}

/// What `search` finds in the repository at `root`, and the version of each
/// file it found the query in, read after the search: where a file changed
/// between the two, its lines are of the version before and a replacement
/// over the one after finds nothing it showed.
///
/// Nothing, once `superseded` says a newer search began: git is not started,
/// or is ended where it runs, and no more files are read.
fn searched(root: &Path, search: Search, superseded: &dyn Fn() -> bool) -> Option<Searched> {
    if superseded() {
        return None;
    }
    let searching = crate::repo::search(root, &search.query, superseded);
    if superseded() {
        return None;
    }
    let (found, cut) = match searching {
        Ok(found) => found,
        Err(why) => {
            return Some(Searched {
                id: search.id,
                matches: Err(why),
                files: Vec::new(),
                cut: false,
            });
        }
    };
    let mut files: Vec<(String, Option<Version>)> = Vec::new();
    for (path, ..) in &found {
        if superseded() {
            return None;
        }
        if files.last().is_none_or(|(last, _)| last != path) {
            files.push((path.clone(), read_version(root, path)));
        }
    }
    Some(Searched {
        id: search.id,
        matches: Ok(found
            .into_iter()
            .map(|(path, line, text)| Match { path, line, text })
            .collect()),
        files,
        cut,
    })
}

/// The version of the file at `path`, read whole by the directories on the
/// way, where it can be.
fn read_version(root: &Path, path: &str) -> Option<Version> {
    let (root, relative) = writable(root, path).ok()?;
    match inside::read(&root, &relative, LIMIT).ok()? {
        Held::Bytes(bytes) => Some(version_of(&bytes)),
        Held::Larger { .. } => None,
    }
}

/// Each file of `replace` with its query replaced, where it is still the
/// version it was searched in: read by the directories on the way, the
/// replacement made by [`niobe_core::literal`]'s rule, and written only
/// over those same bytes.
fn replace_in(
    root: &Path,
    replace: Replace,
    seen: &mut HashMap<String, Seen>,
) -> Vec<niobe_tui::Replaced> {
    replace
        .files
        .into_iter()
        .map(|(path, version)| {
            let done = replace_one(root, &path, &replace.query, &replace.with, &version);
            if done.is_ok() {
                // Read again at the next ask, whatever its stamp says.
                seen.remove(&path);
            }
            let (outcome, changed) = match done {
                Ok((count, changed)) => (Ok(count), changed),
                Err(why) => (Err(why), None),
            };
            niobe_tui::Replaced {
                path,
                outcome,
                changed,
            }
        })
        .collect()
}

fn replace_one(
    root: &Path,
    path: &str,
    query: &str,
    with: &str,
    version: &Version,
) -> Result<(usize, Option<niobe_tui::Changed>), String> {
    let (root, relative) = writable(root, path)?;
    let bytes = match inside::read(&root, &relative, LIMIT).map_err(|error| error.to_string())? {
        Held::Bytes(bytes) => bytes,
        Held::Larger { .. } => return Err("it is larger than the Editor opens now".to_owned()),
    };
    if version_of(&bytes) != *version {
        return Err(CHANGED_SINCE_SEARCHED.to_owned());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "it is not text".to_owned())?;
    let (new, count) = niobe_core::literal::replaced(text, query, with);
    if count == 0 {
        return Ok((0, None));
    }
    if u64::try_from(new.len()).unwrap_or(u64::MAX) > LIMIT {
        return Err("it would be larger than the Editor opens".to_owned());
    }
    let written = inside::replace(&root, &relative, new.as_bytes(), LIMIT, |found| {
        version_found(found) == Some(Some(version.clone()))
    })
    .map_err(|error| error.to_string())?;
    match written {
        Replaced::Written => Ok((count, Some(niobe_tui::Changed::of(&bytes, new.as_bytes())))),
        Replaced::Kept(_) => Err(CHANGED_SINCE_SEARCHED.to_owned()),
    }
}

/// Why a file a replacement was asked for was not written.
const CHANGED_SINCE_SEARCHED: &str = "it changed since it was searched";

/// The root, links followed, and where `path` really is inside it — links
/// followed, or for a file not there yet, its directory's — where that is
/// inside the root and under no `.git`; otherwise why it is not written.
fn writable(root: &Path, path: &str) -> Result<(PathBuf, PathBuf), String> {
    let relative = Path::new(path);
    if relative.is_absolute() || path.is_empty() {
        return Err("not a path in the repository".to_owned());
    }
    let root = root
        .canonicalize()
        .map_err(|error| format!("the repository could not be found: {error}"))?;
    let joined = root.join(relative);
    let real = match joined.canonicalize() {
        Ok(real) => real,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let name = joined
                .file_name()
                .ok_or_else(|| "the path names no file".to_owned())?;
            joined
                .parent()
                .ok_or_else(|| "the path names no file".to_owned())?
                .canonicalize()
                .map_err(|error| error.to_string())?
                .join(name)
        }
        Err(error) => return Err(error.to_string()),
    };
    let inside = real
        .strip_prefix(&root)
        .map_err(|_| "it leads outside the repository".to_owned())?
        .to_path_buf();
    if under_git(relative) || under_git(&inside) {
        return Err("Niobe writes nothing under .git".to_owned());
    }
    Ok((root, inside))
}

/// Whether `path` is under a `.git`, the repository's own or a submodule's.
fn under_git(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == std::ffi::OsStr::new(".git"))
}

/// Starts `work` on a thread named for what it does.
fn spawn_named(work: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("files".to_owned())
        .spawn(work)
        .map(drop)
}

/// What says whether the file at `path`, relative to `root`, moved, where it
/// is a file in the repository that can be looked at.
fn seen_of(root: &Path, path: &str) -> Option<Seen> {
    let Inside { metadata, .. } = within(root, path).ok()?;
    Some(Seen {
        len: metadata.len(),
        modified: metadata.modified().ok(),
        file: Identity::of(&metadata),
    })
}

/// What the file at `path`, relative to `root`, holds for the Editor, and
/// which bytes those are where it was read whole.
fn content(root: &Path, path: &str) -> (Content, Option<Version>) {
    content_after(root, path, || {})
}

/// [`content`], with `between` done once the path is found and before what
/// is there is looked at: where a directory along it can be changed for a
/// link.
///
/// The file is opened by the directories on the way, from the root, none
/// followed where it is a link ([`inside::read`]), so one changed since the
/// path was found is refused rather than read through.
fn content_after(root: &Path, path: &str, between: impl FnOnce()) -> (Content, Option<Version>) {
    let (root, relative) = match within_after(root, path, between) {
        Ok(inside) => inside.relative,
        Err(why) => return (Content::Unreadable(why), None),
    };
    match inside::read(&root, &relative, LIMIT) {
        Ok(Held::Bytes(bytes)) => {
            let version = version_of(&bytes);
            (Content::of(path, bytes), Some(version))
        }
        Ok(Held::Larger { bytes, at_least }) => (
            Content::TooLarge {
                bytes,
                limit: LIMIT,
                at_least,
            },
            None,
        ),
        Err(error) => (Content::Unreadable(error.to_string()), None),
    }
}

/// Where `path`, relative to `root`, really is, links followed, where that is
/// inside `root`, and what is there; otherwise why it is not read.
///
/// What is there is looked at without following a link. What says whether
/// the file moved goes by the path; what is read goes by the directories on
/// the way ([`content_after`]), so a directory changed for a link since is
/// not read through.
fn within(root: &Path, path: &str) -> Result<Inside, String> {
    within_after(root, path, || {})
}

/// [`within`], with `between` done once the path is found and before what
/// is there is looked at.
fn within_after(root: &Path, path: &str, between: impl FnOnce()) -> Result<Inside, String> {
    let relative = Path::new(path);
    if relative.is_absolute() {
        return Err("not a path in the repository".to_owned());
    }
    let root = root
        .canonicalize()
        .map_err(|error| format!("the repository could not be found: {error}"))?;
    let real = root
        .join(relative)
        .canonicalize()
        .map_err(|error| error.to_string())?;
    if !real.starts_with(&root) {
        return Err("it leads outside the repository".to_owned());
    }
    between();
    let metadata = std::fs::symlink_metadata(&real).map_err(|error| error.to_string())?;
    let relative = real
        .strip_prefix(&root)
        .map_err(|_| "it leads outside the repository".to_owned())?
        .to_path_buf();
    Ok(Inside {
        metadata,
        relative: (root, relative),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// How long a read may take before the test gives up on it: long enough
    /// for a loaded machine, far shorter than waiting on a FIFO forever.
    const PATIENCE: Duration = Duration::from_secs(10);

    fn read(root: &Path, path: &str) -> Content {
        let mut reader = Reader::at(root.to_path_buf());
        reader.open(path);
        let started = Instant::now();
        loop {
            if let Some(opened) = reader.opened() {
                assert_eq!(opened.path, path);
                return opened.content;
            }
            assert!(started.elapsed() < PATIENCE, "{path} was never answered");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::create_dir(dir.path().join("src")).expect("a directory is made");
        std::fs::write(dir.path().join("src/lib.rs"), "fn a() {}\n").expect("written");
        dir
    }

    #[test]
    fn a_file_in_the_repository_is_read_as_its_lines() {
        let dir = repository();
        match read(dir.path(), "src/lib.rs") {
            Content::Text(text) => assert_eq!(text.lines(), ["fn a() {}"]),
            other => panic!("read as {other:?}"),
        }
    }

    #[test]
    fn a_path_that_climbs_out_of_the_repository_is_not_read() {
        let outside = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::write(outside.path().join("secret"), "key").expect("written");
        let dir = repository();
        let climbing = format!(
            "../{}/secret",
            outside
                .path()
                .file_name()
                .and_then(|name| name.to_str())
                .expect("a temporary directory has a name")
        );
        assert!(
            dir.path().join(&climbing).exists(),
            "the climb reaches the file beside the repository"
        );

        assert_eq!(
            read(dir.path(), &climbing),
            Content::Unreadable("it leads outside the repository".to_owned())
        );
        assert!(matches!(
            read(dir.path(), "/etc/passwd"),
            Content::Unreadable(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_outside_the_repository_is_not_read() {
        let outside = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::write(outside.path().join("secret"), "key").expect("written");
        let dir = repository();
        std::os::unix::fs::symlink(outside.path().join("secret"), dir.path().join("link"))
            .expect("the link is made");

        assert_eq!(
            read(dir.path(), "link"),
            Content::Unreadable("it leads outside the repository".to_owned())
        );
    }

    /// Waits for `count` answers to a replacement.
    fn replaced_by(reader: &mut Reader, count: usize) -> Vec<niobe_tui::Replaced> {
        let started = Instant::now();
        let mut done = Vec::new();
        while done.len() < count {
            if let Some(replaced) = reader.replaced() {
                done.push(replaced);
                continue;
            }
            assert!(started.elapsed() < PATIENCE, "never answered: {done:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
        done
    }

    #[test]
    fn a_replacement_writes_only_a_file_still_the_version_it_was_searched_in() {
        let dir = repository();
        std::fs::write(dir.path().join("a.txt"), "beta\r\nBeta beta\n").expect("written");
        std::fs::write(dir.path().join("b.txt"), "beta\n").expect("written");
        let searched_a = version_of(b"beta\r\nBeta beta\n");
        let searched_b = version_of(b"beta\n");
        // The agent changes b.txt after the search.
        std::fs::write(dir.path().join("b.txt"), "beta, the agent's\n").expect("written");

        let mut reader = Reader::at(dir.path().to_path_buf());
        reader.replace(Replace {
            query: "beta".to_owned(),
            with: "gamma".to_owned(),
            files: vec![
                ("a.txt".to_owned(), searched_a),
                ("b.txt".to_owned(), searched_b),
                (".git/config".to_owned(), version_of(b"")),
            ],
        });
        let done = replaced_by(&mut reader, 3);
        assert_eq!(done[0].outcome, Ok(3));
        assert_eq!(done[1].outcome, Err(CHANGED_SINCE_SEARCHED.to_owned()));
        assert!(done[2].outcome.is_err(), "nothing under .git");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "gamma\r\ngamma gamma\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.txt")).expect("read"),
            "beta, the agent's\n",
            "the agent's change is not written over"
        );
    }

    #[test]
    fn a_search_answers_off_the_loop_with_each_files_version() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let ran = std::process::Command::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["init", "-q", "."])
            .current_dir(dir.path())
            .output()
            .expect("git runs");
        assert!(ran.status.success());
        std::fs::write(dir.path().join("a.txt"), "one beta\ntwo\nbeta three\n").expect("written");
        let mut reader = Reader::at(dir.path().to_path_buf());
        reader.search(Search {
            id: 7,
            query: "beta".to_owned(),
        });
        let started = Instant::now();
        let searched = loop {
            if let Some(searched) = reader.searched() {
                break searched;
            }
            assert!(started.elapsed() < PATIENCE, "never answered");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(searched.id, 7);
        let lines: Vec<usize> = searched
            .matches
            .expect("found")
            .iter()
            .map(|found| found.line)
            .collect();
        assert_eq!(lines, [1, 3]);
        assert_eq!(
            searched.files,
            [(
                "a.txt".to_owned(),
                Some(version_of(b"one beta\ntwo\nbeta three\n"))
            )]
        );
    }

    /// Each search holds what the reader keeps for the newest alone: a newer
    /// search, or the shell closing, gives the one before up, which then
    /// ends its git ([`crate::repo::search`]) and answers nobody.
    #[test]
    fn a_newer_search_gives_the_one_still_running_up() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut reader = Reader::at(dir.path().to_path_buf());
        let ask = |id| Search {
            id,
            query: "beta".to_owned(),
        };
        reader.search(ask(1));
        let first = Arc::downgrade(&reader.wanted);
        assert!(!superseded(&first), "the newest search is wanted");

        reader.search(ask(2));
        let second = Arc::downgrade(&reader.wanted);
        assert!(superseded(&first), "a newer search gives it up");
        assert!(!superseded(&second));

        drop(reader);
        assert!(superseded(&second), "nobody waits once the shell closed");
        assert_eq!(searched(dir.path(), ask(3), &|| true), None);
    }

    #[test]
    fn what_the_last_commit_does_not_hold_is_answered_off_the_loop() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let git = |args: &[&str]| {
            let ran = std::process::Command::new("git")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .current_dir(dir.path())
                .output()
                .expect("git runs");
            assert!(ran.status.success(), "git {args:?}: {ran:?}");
        };
        git(&["init", "-q", "--initial-branch=main", "."]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["config", "user.name", "A Test"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").expect("written");
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "first"]);
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").expect("written");

        let mut reader = Reader::at(dir.path().to_path_buf());
        reader.head("a.txt");
        let started = Instant::now();
        let headed = loop {
            if let Some(headed) = reader.headed() {
                break headed;
            }
            assert!(started.elapsed() < PATIENCE, "never answered");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(headed.path, "a.txt");
        assert_eq!(
            headed.marks,
            Ok(vec![niobe_core::diff::Mark::Added {
                start: 2,
                lines: vec![niobe_core::diff::line_hash("two")],
            }])
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_changed_for_a_link_between_finding_the_path_and_reading_is_not_read_through() {
        let outside = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::write(outside.path().join("lib.rs"), "theirs\n").expect("written");
        let dir = repository();
        let read_as_found = content_after(dir.path(), "src/lib.rs", || {});
        assert!(
            matches!(read_as_found.0, Content::Text(_)),
            "{read_as_found:?}"
        );

        let (content, version) = content_after(dir.path(), "src/lib.rs", || {
            std::fs::remove_dir_all(dir.path().join("src")).expect("removed");
            std::os::unix::fs::symlink(outside.path(), dir.path().join("src"))
                .expect("the link is made");
        });
        assert!(
            matches!(&content, Content::Unreadable(why) if why.contains("changed since the path was found")),
            "{content:?}"
        );
        assert_eq!(version, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_inside_the_repository_is_read() {
        let dir = repository();
        std::os::unix::fs::symlink(dir.path().join("src/lib.rs"), dir.path().join("link"))
            .expect("the link is made");

        assert!(matches!(read(dir.path(), "link"), Content::Text(_)));
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_refused_without_waiting_for_a_writer() {
        let dir = repository();
        let made = std::process::Command::new("mkfifo")
            .arg(dir.path().join("pipe"))
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "the FIFO is made");

        assert_eq!(
            read(dir.path(), "pipe"),
            Content::Unreadable("not a regular file".to_owned())
        );
    }

    #[test]
    fn a_file_past_the_limit_is_its_size_and_a_binary_one_is_not_text() {
        let dir = repository();
        let big = std::fs::File::create(dir.path().join("big.bin")).expect("created");
        big.set_len(LIMIT + 1).expect("the file is sized");
        std::fs::write(dir.path().join("image.png"), [0x89, b'P', 0, 0xff]).expect("written");

        assert_eq!(
            read(dir.path(), "big.bin"),
            Content::TooLarge {
                bytes: LIMIT + 1,
                limit: LIMIT,
                at_least: false,
            }
        );
        assert_eq!(read(dir.path(), "image.png"), Content::Binary { bytes: 4 });
    }

    /// A picture of two pixels, one red and one blue, saved as a PNG.
    const TWO_PIXELS: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x7b,
        0x40, 0xe8, 0xdd, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x38,
        0x21, 0x07, 0x04, 0x27, 0x00, 0x07, 0x23, 0x02, 0x09, 0xe4, 0x58, 0x88, 0x39, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn an_image_arrives_decoded_and_one_written_over_it_arrives_as_the_new_one() {
        let dir = repository();
        std::fs::write(dir.path().join("logo.png"), TWO_PIXELS).expect("written");
        let mut reader = Reader::at(dir.path().to_path_buf());

        reader.open("logo.png");
        let opened = answered(&mut reader, 1);
        let [
            Opened {
                content: Content::Image(image),
                version,
                ..
            },
        ] = opened.as_slice()
        else {
            panic!("not read as an image: {opened:?}");
        };
        assert_eq!(image.sides, (2, 1));
        assert_eq!(image.bytes, TWO_PIXELS.len() as u64);
        assert_eq!(*version, Some(version_of(TWO_PIXELS)));

        let cut = &TWO_PIXELS[..TWO_PIXELS.len() - 20];
        std::fs::write(dir.path().join("logo.png"), cut).expect("written");
        reader.refresh("logo.png");
        let again = answered(&mut reader, 1);
        assert_eq!(
            again.first().map(|opened| &opened.content),
            Some(&Content::Binary {
                bytes: cut.len() as u64
            })
        );
    }

    /// The first `count` answers `reader` gives, oldest first, waited on no
    /// longer than [`PATIENCE`].
    fn answered(reader: &mut Reader, count: usize) -> Vec<Opened> {
        let started = Instant::now();
        let mut answers = Vec::new();
        while answers.len() < count {
            answers.extend(reader.opened());
            assert!(
                started.elapsed() < PATIENCE,
                "{} of {count} answered",
                answers.len()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        answers
    }

    /// Asks `reader` for `path` again, and then for `marker`, which is
    /// always answered: once its answer is in, the reader has done with the
    /// refresh, since one thread answers in the order it was asked.
    fn refreshed(reader: &mut Reader, path: &str, marker: &str) -> Vec<Opened> {
        reader.refresh(path);
        reader.open(marker);
        let started = Instant::now();
        let mut answers = Vec::new();
        while !answers.iter().any(|opened: &Opened| opened.path == marker) {
            answers.extend(reader.opened());
            assert!(started.elapsed() < PATIENCE, "{marker} was never answered");
            std::thread::sleep(Duration::from_millis(5));
        }
        answers.retain(|opened| opened.path == path);
        answers
    }

    #[test]
    fn a_file_asked_for_again_unmoved_is_not_read_again_and_a_changed_one_is() {
        let dir = repository();
        let mut reader = Reader::at(dir.path().to_path_buf());
        reader.open("src/lib.rs");
        answered(&mut reader, 1);

        assert!(
            refreshed(&mut reader, "src/lib.rs", "gone.rs").is_empty(),
            "nothing moved, so nothing is said"
        );

        std::fs::write(dir.path().join("src/lib.rs"), "fn a() {}\nfn b() {}\n").expect("written");
        let again = refreshed(&mut reader, "src/lib.rs", "gone.rs");
        match again.as_slice() {
            [
                Opened {
                    content: Content::Text(text),
                    ..
                },
            ] => assert_eq!(text.lines(), ["fn a() {}", "fn b() {}"]),
            other => panic!("read again as {other:?}"),
        }
        assert!(
            refreshed(&mut reader, "src/lib.rs", "gone.rs").is_empty(),
            "the read again is what the next is measured against"
        );
    }

    #[test]
    fn a_file_rewritten_to_the_same_length_is_read_again_by_its_new_time() {
        let dir = repository();
        let mut reader = Reader::at(dir.path().to_path_buf());
        reader.open("src/lib.rs");
        answered(&mut reader, 1);

        let file = std::fs::File::options()
            .write(true)
            .open(dir.path().join("src/lib.rs"))
            .expect("opened");
        std::io::Write::write_all(&mut &file, b"fn z() {}\n").expect("written");
        file.set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
            .expect("the time is set");
        let again = refreshed(&mut reader, "src/lib.rs", "gone.rs");
        assert_eq!(again.len(), 1, "{again:?}");
    }

    #[test]
    fn a_file_gone_since_it_was_read_is_said_to_be_gone() {
        let dir = repository();
        let mut reader = Reader::at(dir.path().to_path_buf());
        reader.open("src/lib.rs");
        answered(&mut reader, 1);
        std::fs::remove_file(dir.path().join("src/lib.rs")).expect("removed");

        let again = refreshed(&mut reader, "src/lib.rs", "gone.rs");
        assert!(
            matches!(
                again.as_slice(),
                [Opened {
                    content: Content::Unreadable(_),
                    ..
                }]
            ),
            "{again:?}"
        );
    }

    #[test]
    fn a_file_that_is_not_there_says_why_and_the_next_one_still_reads() {
        let dir = repository();
        let mut reader = Reader::at(dir.path().to_path_buf());
        reader.open("gone.rs");
        reader.open("src/lib.rs");
        let mut answers = Vec::new();
        let started = Instant::now();
        while answers.len() < 2 {
            if let Some(opened) = reader.opened() {
                answers.push(opened);
            }
            assert!(started.elapsed() < PATIENCE, "both were answered");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(answers[0].path, "gone.rs");
        assert!(matches!(answers[0].content, Content::Unreadable(_)));
        assert_eq!(answers[1].path, "src/lib.rs");
        assert!(matches!(answers[1].content, Content::Text(_)));
    }

    /// A file renamed over the one read, of the same length and written at
    /// the same moment, is another file all the same, and is read again.
    #[test]
    fn a_file_replaced_by_another_of_the_same_length_and_time_is_read_again() {
        let dir = repository();
        let path = dir.path().join("src/lib.rs");
        let mut reader = Reader::at(dir.path().to_path_buf());
        reader.open("src/lib.rs");
        answered(&mut reader, 1);

        let modified = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .expect("the file has a time");
        let replacement = dir.path().join("src/lib.rs.new");
        std::fs::write(&replacement, "fn z() {}\n").expect("written");
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .and_then(|file| file.set_modified(modified))
            .expect("the time is set");
        std::fs::rename(&replacement, &path).expect("renamed over");

        let again = refreshed(&mut reader, "src/lib.rs", "gone.rs");
        match again.as_slice() {
            [
                Opened {
                    content: Content::Text(text),
                    ..
                },
            ] => assert_eq!(text.lines(), ["fn z() {}"]),
            other => panic!("read again as {other:?}"),
        }
    }

    /// What `reader` answers `save` with, waited on no longer than
    /// [`PATIENCE`].
    fn save(reader: &mut Reader, save: Save) -> Outcome {
        reader.save(save);
        let started = Instant::now();
        loop {
            if let Some(saved) = reader.saved() {
                return saved.outcome;
            }
            assert!(started.elapsed() < PATIENCE, "the save was never answered");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// `path` opened in `reader`, and the version it was read as.
    fn version_read(reader: &mut Reader, path: &str) -> Option<Version> {
        reader.open(path);
        answered(reader, 1).pop().and_then(|opened| opened.version)
    }

    fn edit(path: &str, bytes: &[u8], base: Option<Version>) -> Save {
        Save {
            path: path.to_owned(),
            bytes: bytes.to_vec(),
            base,
        }
    }

    /// `notes.txt` committed as a b c d, saved as a B c d e: git's
    /// `--numstat` counts `2 1` — B and e added, b removed — and so does
    /// what the save says it changed.
    #[test]
    fn what_a_save_changed_is_counted_as_git_counts_it() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let git = |args: &[&str]| {
            let ran = std::process::Command::new("git")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .current_dir(dir.path())
                .output()
                .expect("git runs");
            assert!(ran.status.success(), "git {args:?}: {ran:?}");
            String::from_utf8_lossy(&ran.stdout).into_owned()
        };
        git(&["init", "-q", "--initial-branch=main", "."]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["config", "user.name", "A Test"]);
        std::fs::write(dir.path().join("notes.txt"), "a\nb\nc\nd\n").expect("written");
        git(&["add", "notes.txt"]);
        git(&["commit", "-q", "-m", "first"]);

        let mut reader = Reader::at(dir.path().to_path_buf());
        let read = version_read(&mut reader, "notes.txt");
        reader.save(edit("notes.txt", b"a\nB\nc\nd\ne\n", read));
        let started = Instant::now();
        let saved = loop {
            if let Some(saved) = reader.saved() {
                break saved;
            }
            assert!(started.elapsed() < PATIENCE, "the save was never answered");
            std::thread::sleep(Duration::from_millis(5));
        };
        let changed = saved.changed.expect("written, so what it changed is said");
        assert_eq!((changed.added, changed.removed), (Some(2), Some(1)));
        assert_eq!(git(&["diff", "--numstat"]).trim(), "2\t1\tnotes.txt");
        assert_eq!(
            niobe_core::diff::hunks_changed(&changed.hunks),
            Some((2, 1))
        );
    }

    #[test]
    fn a_save_from_the_version_read_is_written_and_is_not_read_back_as_a_change() {
        let dir = repository();
        let mut reader = Reader::at(dir.path().to_path_buf());
        let read = version_read(&mut reader, "src/lib.rs");
        assert_eq!(read, Some(version_of(b"fn a() {}\n")));

        let outcome = save(&mut reader, edit("src/lib.rs", b"fn b() {}\n", read));
        assert_eq!(outcome, Outcome::Written(version_of(b"fn b() {}\n")));
        assert_eq!(
            std::fs::read(dir.path().join("src/lib.rs")).expect("read"),
            b"fn b() {}\n"
        );
        assert!(
            refreshed(&mut reader, "src/lib.rs", "gone.rs").is_empty(),
            "the write is what the next ask is measured against"
        );
    }

    #[test]
    fn a_save_over_a_file_changed_since_it_was_read_writes_nothing_and_says_what_it_holds() {
        let dir = repository();
        let mut reader = Reader::at(dir.path().to_path_buf());
        let read = version_read(&mut reader, "src/lib.rs");
        std::fs::write(dir.path().join("src/lib.rs"), "fn agent() {}\n").expect("written");

        let outcome = save(&mut reader, edit("src/lib.rs", b"fn mine() {}\n", read));
        match outcome {
            Outcome::Changed {
                now: Content::Text(text),
                version,
            } => {
                assert_eq!(text.lines(), ["fn agent() {}"]);
                assert_eq!(version, Some(version_of(b"fn agent() {}\n")));
            }
            other => panic!("written over the agent's change: {other:?}"),
        }
        assert_eq!(
            std::fs::read(dir.path().join("src/lib.rs")).expect("read"),
            b"fn agent() {}\n"
        );
    }

    #[test]
    fn a_file_gone_since_it_was_read_is_written_again_only_when_its_absence_is_the_base() {
        let dir = repository();
        let mut reader = Reader::at(dir.path().to_path_buf());
        let read = version_read(&mut reader, "src/lib.rs");
        std::fs::remove_file(dir.path().join("src/lib.rs")).expect("removed");

        let outcome = save(&mut reader, edit("src/lib.rs", b"x\n", read));
        assert!(
            matches!(outcome, Outcome::Changed { version: None, .. }),
            "{outcome:?}"
        );
        assert!(!dir.path().join("src/lib.rs").exists());
        let outcome = save(&mut reader, edit("src/lib.rs", b"x\n", None));
        assert_eq!(outcome, Outcome::Written(version_of(b"x\n")));
        assert_eq!(
            std::fs::read(dir.path().join("src/lib.rs")).expect("read"),
            b"x\n"
        );
    }

    #[test]
    fn a_save_under_git_or_leading_outside_the_repository_is_refused() {
        let outside = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::write(outside.path().join("secret"), "key").expect("written");
        let dir = repository();
        std::fs::create_dir(dir.path().join(".git")).expect("made");
        std::fs::write(dir.path().join(".git/config"), "[core]\n").expect("written");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path().join("secret"), dir.path().join("link"))
                .expect("linked");
            std::os::unix::fs::symlink(dir.path().join(".git"), dir.path().join("hooks"))
                .expect("linked");
        }
        let mut reader = Reader::at(dir.path().to_path_buf());
        let mut refused = vec![
            ".git/config",
            "src/../.git/config",
            "../secret",
            "/etc/passwd",
        ];
        if cfg!(unix) {
            refused.extend(["link", "hooks/config"]);
        }
        for path in refused {
            let outcome = save(&mut reader, edit(path, b"x", None));
            assert!(
                matches!(outcome, Outcome::Refused(_)),
                "{path}: {outcome:?}"
            );
        }
        assert_eq!(
            std::fs::read(outside.path().join("secret")).expect("read"),
            b"key"
        );
        assert_eq!(
            std::fs::read(dir.path().join(".git/config")).expect("read"),
            b"[core]\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_save_through_a_link_inside_the_repository_writes_the_file_it_leads_to_and_keeps_the_link()
    {
        let dir = repository();
        std::os::unix::fs::symlink(dir.path().join("src/lib.rs"), dir.path().join("link"))
            .expect("linked");
        let mut reader = Reader::at(dir.path().to_path_buf());
        let read = version_read(&mut reader, "link");
        let outcome = save(&mut reader, edit("link", b"fn c() {}\n", read));
        assert_eq!(outcome, Outcome::Written(version_of(b"fn c() {}\n")));
        assert!(
            std::fs::symlink_metadata(dir.path().join("link"))
                .expect("there")
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read(dir.path().join("src/lib.rs")).expect("read"),
            b"fn c() {}\n"
        );
    }

    #[test]
    fn a_save_larger_than_the_editor_reads_back_is_refused() {
        let dir = repository();
        let mut reader = Reader::at(dir.path().to_path_buf());
        let read = version_read(&mut reader, "src/lib.rs");
        let huge = vec![b'x'; usize::try_from(LIMIT).expect("fits") + 1];
        let outcome = save(&mut reader, edit("src/lib.rs", &huge, read));
        assert!(matches!(outcome, Outcome::Refused(_)), "{outcome:?}");
    }

    #[test]
    fn a_reader_that_can_start_no_thread_refuses_every_save() {
        let dir = repository();
        let mut reader = Reader {
            spawn: |_| Err(std::io::Error::other("no threads")),
            ..Reader::at(dir.path().to_path_buf())
        };
        reader.save(edit("src/lib.rs", b"x", None));
        assert_eq!(
            reader.saved(),
            Some(Saved {
                changed: None,
                path: "src/lib.rs".to_owned(),
                outcome: Outcome::Refused(NO_THREAD.to_owned()),
            })
        );
        assert_eq!(
            std::fs::read(dir.path().join("src/lib.rs")).expect("read"),
            b"fn a() {}\n"
        );
    }

    /// A reader whose thread cannot start says so for every file opened,
    /// rather than read it on the thread that draws the frames.
    #[test]
    fn a_reader_that_can_start_no_thread_says_so_rather_than_read_on_the_callers() {
        let dir = repository();
        let mut reader = Reader {
            spawn: |_| Err(std::io::Error::other("no threads")),
            ..Reader::at(dir.path().to_path_buf())
        };
        reader.open("src/lib.rs");
        reader.open("src/main.rs");
        let unread = |path: &str| Opened {
            path: path.to_owned(),
            content: Content::Unreadable("no reader thread could start".to_owned()),
            version: None,
        };
        assert_eq!(reader.opened(), Some(unread("src/lib.rs")));
        assert_eq!(reader.opened(), Some(unread("src/main.rs")));
        assert_eq!(reader.opened(), None);
    }

    /// A file asked for again is one the Editor shows: where no thread can
    /// start to read it again, what it shows stands, rather than give way
    /// to a reason the file was not read.
    #[test]
    fn a_refresh_no_thread_can_start_for_answers_nothing() {
        let dir = repository();
        let mut reader = Reader {
            spawn: |_| Err(std::io::Error::other("no threads")),
            ..Reader::at(dir.path().to_path_buf())
        };
        reader.refresh("src/lib.rs");
        reader.refresh("src/lib.rs");

        assert_eq!(reader.opened(), None);
    }
}
