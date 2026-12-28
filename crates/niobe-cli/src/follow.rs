// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The builds and test runs the agent's commands are running, followed in
//! the files the CLI writes their output to, so the shell can say what each
//! has printed as done while it runs.
//!
//! The CLI points a Bash tool command's standard output and error at a
//! regular file of its own and reads it back once the command ends. The
//! wrapper names that file in a [`Started`] record for a build or a test
//! run; this reads what has been added to it since the last look, never
//! more than [`LOOK_BYTES`] a look, through [`niobe_core::progress`], which
//! holds a line at most and the counts. Nothing the CLI reads is touched: the
//! file is opened to read, only where it is a regular file, and never through
//! a link. A run is forgotten at the record of its end, or once a whole
//! listing of the processes no longer holds its wrapper, so a wrapper killed
//! before it could say it ended is not followed for ever.

use crate::measure::Started;
use niobe_core::progress::{Followed, Progress};
use std::io::{Read, Seek};
use std::path::PathBuf;

/// The most of a run's output read in one look. A run that prints faster
/// than this every two seconds is read behind, and catches up as it slows.
const LOOK_BYTES: u64 = 4 * 1024 * 1024;

/// The most runs followed at once; a start past it is not followed. The
/// records file is the session's own, but a command can start any number of
/// test runs in the background.
const MOST: usize = 64;

/// One run being followed.
#[derive(Debug)]
struct Run {
    pid: u32,
    output: PathBuf,
    command: String,
    /// How far into the output has been read.
    at: u64,
    progress: Progress,
}

/// The runs being followed, the one started first first.
#[derive(Debug, Default)]
pub struct Follows {
    runs: Vec<Run>,
}

impl Follows {
    /// Follows the run `started` names, from the start of its output.
    pub fn started(&mut self, started: Started) {
        if self.runs.len() >= MOST || self.runs.iter().any(|run| run.pid == started.pid) {
            return;
        }
        self.runs.push(Run {
            pid: started.pid,
            output: started.output,
            command: started.command,
            at: 0,
            progress: Progress::new(),
        });
    }

    /// Stops following the run whose wrapper `pid` ended.
    pub fn ended(&mut self, pid: u32) {
        self.runs.retain(|run| run.pid != pid);
    }

    /// Stops following every run whose wrapper `running` says is gone.
    pub fn keep_running(&mut self, running: impl Fn(u32) -> bool) {
        self.runs.retain(|run| running(run.pid));
    }

    /// Reads what each run's output gained since the last look, and says
    /// what each has counted, those that have counted nothing left out.
    pub fn read(&mut self) -> Vec<Followed> {
        self.runs
            .iter_mut()
            .filter_map(|run| {
                run.look();
                let tally = run.progress.tally();
                (!tally.is_empty()).then(|| Followed {
                    command: run.command.clone(),
                    tally,
                })
            })
            .collect()
    }
}

impl Run {
    /// Reads what the output gained since the last look, up to
    /// [`LOOK_BYTES`]. An output that shrank was written again from its
    /// start, and is read again from there.
    fn look(&mut self) {
        let Some(mut file) = crate::sampler::open_regular(&self.output) else {
            return;
        };
        let Ok(length) = file.metadata().map(|meta| meta.len()) else {
            return;
        };
        if length < self.at {
            self.at = 0;
            self.progress = Progress::new();
        }
        if file.seek(std::io::SeekFrom::Start(self.at)).is_err() {
            return;
        }
        let mut bytes = Vec::new();
        if file.take(LOOK_BYTES).read_to_end(&mut bytes).is_err() {
            return;
        }
        self.at = self
            .at
            .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        self.progress.feed(&bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("niobe-follow-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("the temporary directory is writable");
            Self(dir)
        }

        fn started(&self, pid: u32, command: &str) -> Started {
            Started {
                pid,
                output: self.0.join(format!("{pid}.output")),
                command: command.to_owned(),
            }
        }

        fn print(&self, pid: u32, text: &str) {
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.0.join(format!("{pid}.output")))
                .expect("the output can be written");
            file.write_all(text.as_bytes())
                .expect("the output can be written");
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_run_is_counted_from_what_its_output_gained_at_each_look() {
        let scratch = Scratch::new("gained");
        let mut follows = Follows::default();
        follows.started(scratch.started(7, "cargo test"));
        assert_eq!(follows.read(), [], "nothing printed yet, nothing to show");
        scratch.print(7, "   Compiling a v0.1.0\ntest one ... ok\ntest tw");
        let [first] = follows.read().try_into().expect("one run is followed");
        assert_eq!(first.command, "cargo test");
        assert_eq!((first.tally.compiled, first.tally.passed), (1, 1));
        scratch.print(7, "o ... FAILED\n");
        let [second] = follows.read().try_into().expect("one run is followed");
        assert_eq!((second.tally.passed, second.tally.failed), (1, 1));
        assert_eq!(
            follows.read(),
            [second],
            "a look that finds nothing new counts the same"
        );
    }

    #[test]
    fn a_run_is_forgotten_at_its_end_or_once_its_wrapper_is_gone() {
        let scratch = Scratch::new("ended");
        let mut follows = Follows::default();
        for pid in [1, 2, 3] {
            follows.started(scratch.started(pid, "pytest"));
            scratch.print(pid, "tests/a.py . [100%]\n");
        }
        follows.ended(2);
        follows.keep_running(|pid| pid != 3);
        assert_eq!(follows.read().len(), 1);
        follows.ended(1);
        assert_eq!(follows.read(), []);
    }

    #[test]
    fn an_output_written_again_from_its_start_is_counted_again() {
        let scratch = Scratch::new("again");
        let mut follows = Follows::default();
        follows.started(scratch.started(4, "cargo test"));
        scratch.print(4, "test a ... ok\ntest b ... ok\n");
        assert_eq!(follows.read()[0].tally.passed, 2);
        std::fs::write(scratch.0.join("4.output"), "test c ... ok\n")
            .expect("the output can be written");
        assert_eq!(follows.read()[0].tally.passed, 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_output_that_is_a_link_or_a_fifo_is_not_read() {
        let scratch = Scratch::new("link");
        let mut follows = Follows::default();
        let real = scratch.0.join("real");
        std::fs::write(&real, "test a ... ok\n").expect("the file can be written");
        std::os::unix::fs::symlink(&real, scratch.0.join("5.output")).expect("a link can be made");
        follows.started(scratch.started(5, "cargo test"));
        let fifo = scratch.0.join("6.output");
        let made = std::process::Command::new("/usr/bin/mkfifo")
            .arg(&fifo)
            .status();
        assert!(
            made.is_ok_and(|status| status.success()),
            "mkfifo makes a FIFO"
        );
        follows.started(scratch.started(6, "cargo test"));
        assert_eq!(
            follows.read(),
            [],
            "neither is read, and the FIFO does not hold the look up"
        );
    }

    #[test]
    fn no_more_runs_are_followed_than_the_most_and_none_twice() {
        let scratch = Scratch::new("most");
        let mut follows = Follows::default();
        for pid in 0..u32::try_from(MOST + 5).expect("a small count") {
            follows.started(scratch.started(pid, "cargo test"));
            follows.started(scratch.started(pid, "cargo test"));
        }
        assert_eq!(follows.runs.len(), MOST);
    }
}
