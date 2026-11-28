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
//! file. The file must be a regular one, and is opened without waiting on it,
//! so a FIFO or a device is refused rather than read; it is read no further
//! than [`LIMIT`], past which its size is shown instead.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use niobe_config::read::{self, Held};
use niobe_tui::{Content, Files, Opened};

/// The most the Editor opens of a file, in bytes: well past any source file
/// a person reads, and small enough that a file's lines and its
/// highlighting's checkpoints are laid out in a moment.
pub const LIMIT: u64 = 16 * 1024 * 1024;

/// Reads the files of the repository at a root, for the Editor.
#[derive(Debug)]
pub struct Reader {
    root: PathBuf,
    asking: Option<Sender<String>>,
    answers: Option<Receiver<Opened>>,
}

impl Reader {
    /// A reader of the repository whose root is `root`. No thread is started
    /// until a file is first asked for.
    pub fn at(root: PathBuf) -> Self {
        Self {
            root,
            asking: None,
            answers: None,
        }
    }

    /// The thread's end of the queue, started where it is not yet.
    fn queue(&mut self) -> Option<&Sender<String>> {
        if self.asking.is_none() {
            let (asking, asked) = mpsc::channel::<String>();
            let (answered, answers) = mpsc::channel();
            let root = self.root.clone();
            let started = std::thread::Builder::new()
                .name("files".to_owned())
                .spawn(move || {
                    for path in asked {
                        let content = content(&root, &path);
                        // Nobody left to hand it to is a shell that has
                        // closed, and the thread ends with the queue.
                        if answered.send(Opened { path, content }).is_err() {
                            break;
                        }
                    }
                });
            if started.is_err() {
                return None;
            }
            self.asking = Some(asking);
            self.answers = Some(answers);
        }
        self.asking.as_ref()
    }
}

impl Files for Reader {
    fn open(&mut self, path: &str) {
        let sent = self
            .queue()
            .is_some_and(|queue| queue.send(path.to_owned()).is_ok());
        if !sent {
            // A process that can start no thread still opens the file: read
            // here, at the cost of the frames it takes.
            let (answered, answers) = mpsc::channel();
            let _ = answered.send(Opened {
                path: path.to_owned(),
                content: content(&self.root, path),
            });
            self.asking = None;
            self.answers = Some(answers);
        }
    }

    fn opened(&mut self) -> Option<Opened> {
        self.answers.as_ref()?.try_recv().ok()
    }
}

/// What the file at `path`, relative to `root`, holds for the Editor.
fn content(root: &Path, path: &str) -> Content {
    let inside = match within(root, path) {
        Ok(inside) => inside,
        Err(why) => return Content::Unreadable(why),
    };
    match read::up_to(&inside, LIMIT) {
        Ok(Held::Bytes(bytes)) => Content::of(path, bytes),
        Ok(Held::Larger(bytes)) => Content::TooLarge {
            bytes,
            limit: LIMIT,
        },
        Err(error) => Content::Unreadable(error.to_string()),
    }
}

/// Where `path`, relative to `root`, really is, links followed, where that is
/// inside `root`; otherwise why it is not read.
fn within(root: &Path, path: &str) -> Result<PathBuf, String> {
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
    match real.starts_with(&root) {
        true => Ok(real),
        false => Err("it leads outside the repository".to_owned()),
    }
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
                limit: LIMIT
            }
        );
        assert_eq!(read(dir.path(), "image.png"), Content::Binary { bytes: 4 });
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
}
