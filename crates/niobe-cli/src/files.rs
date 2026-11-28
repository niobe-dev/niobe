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
//! file. The file opened must be the one the path was found to lead to — a
//! link changed between the two is refused ([`read::up_to_same`]) — and a
//! regular one, opened without waiting on it, so a FIFO or a device is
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
//! A process that can start no thread reads nothing, since reading on the
//! caller's thread would hold the frame up for as long as the disk takes:
//! every file opened is answered as unread, and a file asked for again is
//! not answered, so the Editor keeps what it showed of it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::SystemTime;

use niobe_config::read::{self, Held, Identity};
use niobe_tui::{Content, Files, Opened};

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
    /// The files asked for again and not yet answered.
    refreshing: HashSet<String>,
    /// Answers made without reading, where no thread could start to read.
    unread: VecDeque<Opened>,
    /// How the reading thread is started.
    spawn: Spawn,
}

/// What the thread is asked: a file read, or read again where it moved.
#[derive(Debug)]
enum Ask {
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
    path: PathBuf,
    metadata: std::fs::Metadata,
}

impl Reader {
    /// A reader of the repository whose root is `root`. No thread is started
    /// until a file is first asked for.
    pub fn at(root: PathBuf) -> Self {
        Self {
            root,
            asking: None,
            answers: None,
            refreshing: HashSet::new(),
            unread: VecDeque::new(),
            spawn: spawn_named,
        }
    }

    /// The thread's end of the queue, started where it is not yet.
    fn queue(&mut self) -> Option<&Sender<Ask>> {
        if self.asking.is_none() {
            let (asking, asked) = mpsc::channel::<Ask>();
            let (answered, answers) = mpsc::channel();
            let root = self.root.clone();
            let started = (self.spawn)(Box::new(move || {
                let mut seen = HashMap::new();
                for ask in asked {
                    // Nobody left to hand it to is a shell that has
                    // closed, and the thread ends with the queue.
                    if answered.send(answer(&root, ask, &mut seen)).is_err() {
                        break;
                    }
                }
            }));
            if started.is_err() {
                return None;
            }
            self.asking = Some(asking);
            self.answers = Some(answers);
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
        });
    }
}

impl Files for Reader {
    fn open(&mut self, path: &str) {
        let sent = self
            .queue()
            .is_some_and(|queue| queue.send(Ask::Open(path.to_owned())).is_ok());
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
        let sent = self
            .queue()
            .is_some_and(|queue| queue.send(Ask::Refresh(path.to_owned())).is_ok());
        if sent {
            self.refreshing.insert(path.to_owned());
        }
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
}

/// What the thread says to `ask`, against what it last read of each file:
/// a file asked for again that has not moved since is not read. A file's
/// stamp is taken before it is read, so a write while it is read moves it
/// for the next ask.
fn answer(root: &Path, ask: Ask, seen: &mut HashMap<String, Seen>) -> Reply {
    let (path, again) = match ask {
        Ask::Open(path) => (path, false),
        Ask::Refresh(path) => (path, true),
    };
    let now = seen_of(root, &path);
    if again && now.is_some() && seen.get(&path) == now.as_ref() {
        return Reply::Unmoved(path);
    }
    match now {
        Some(now) => seen.insert(path.clone(), now),
        None => seen.remove(&path),
    };
    let content = content(root, &path);
    Reply::Opened(Opened { path, content })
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

/// What the file at `path`, relative to `root`, holds for the Editor.
fn content(root: &Path, path: &str) -> Content {
    let inside = match within(root, path) {
        Ok(inside) => inside,
        Err(why) => return Content::Unreadable(why),
    };
    let found = Identity::of(&inside.metadata);
    match read::up_to_same(&inside.path, LIMIT, found) {
        Ok(Held::Bytes(bytes)) => Content::of(path, bytes),
        Ok(Held::Larger { bytes, at_least }) => Content::TooLarge {
            bytes,
            limit: LIMIT,
            at_least,
        },
        Err(error) => Content::Unreadable(error.to_string()),
    }
}

/// Where `path`, relative to `root`, really is, links followed, where that is
/// inside `root`, and what is there; otherwise why it is not read.
///
/// What is there is looked at without following a link, so a link put in
/// the canonical path's place since it was found is a file other than the
/// one opened through it. A directory along the path changed for a link in
/// the moment between finding the path and looking at it is not caught:
/// that is a narrower window than the one between finding and reading, and
/// the system offers no portable way to close it.
fn within(root: &Path, path: &str) -> Result<Inside, String> {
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
    let metadata = std::fs::symlink_metadata(&real).map_err(|error| error.to_string())?;
    Ok(Inside {
        path: real,
        metadata,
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
