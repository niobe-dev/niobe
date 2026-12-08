// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A thread of its own that writes what the shell hands it, one after another
//! in the order it was handed, so the loop that draws never waits on a lock, a
//! flush or a file.
//!
//! A standing answer and a choice are each written under a lock on a
//! directory that any process — the agent's shell among them — can hold, and
//! flushed to the disk. On the loop, either was a frozen screen for as long as
//! it took. Here the loop hands the work over, goes on drawing, and asks on a
//! later tick how it went.
//!
//! The thread is never joined: a process that ends while it still writes ends
//! it, and the file it was writing is replaced whole or not at all. The quit
//! waits for it a short while at most ([`Writer::finish`]).

use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Hands jobs of kind `J` to a thread that answers each with an `A`.
#[derive(Debug)]
pub struct Writer<J, A> {
    /// Where jobs go; why none can, where the thread never started or the
    /// writer is finished.
    jobs: Result<mpsc::Sender<J>, String>,
    answers: mpsc::Receiver<A>,
    /// Jobs handed over that have not been answered for yet.
    waiting: usize,
}

/// Said of a job handed to a writer whose thread is gone.
const STOPPED: &str = "the thread that writes it has stopped";

impl<J: Send + 'static, A: Send + 'static> Writer<J, A> {
    /// Starts a thread named `name` that answers each job handed over with
    /// what `write` makes of it, in the order they were handed. Where no
    /// thread can be started, every job is handed back saying so.
    pub fn start(name: &str, mut write: impl FnMut(J) -> A + Send + 'static) -> Self {
        let (jobs, handed) = mpsc::channel::<J>();
        let (answer, answers) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                for job in handed {
                    if answer.send(write(job)).is_err() {
                        return;
                    }
                }
            });
        Self {
            jobs: started
                .map(|_| jobs)
                .map_err(|error| format!("no thread could be started to write it: {error}")),
            answers,
            waiting: 0,
        }
    }

    /// Hands `job` over and returns at once; gives it back, with why, where
    /// there is no thread to take it.
    pub fn hand(&mut self, job: J) -> Result<(), (J, String)> {
        match &self.jobs {
            Ok(jobs) => match jobs.send(job) {
                Ok(()) => {
                    self.waiting = self.waiting.saturating_add(1);
                    Ok(())
                }
                Err(mpsc::SendError(job)) => Err((job, STOPPED.to_owned())),
            },
            Err(why) => Err((job, why.clone())),
        }
    }

    /// The answers the thread has given since the last call, oldest first,
    /// without waiting for any.
    pub fn answered(&mut self) -> Vec<A> {
        let answers: Vec<A> = self.answers.try_iter().collect();
        self.waiting = self.waiting.saturating_sub(answers.len());
        answers
    }

    /// Hands nothing more over and waits until every job handed is answered
    /// for, or until `deadline`, whichever is first: the answers not yet
    /// asked for, and how many jobs were still unanswered when it gave up.
    pub fn finish(mut self, deadline: Instant) -> (Vec<A>, usize) {
        // The thread ends once it has answered what it holds.
        self.jobs = Err(STOPPED.to_owned());
        let mut answers = self.answered();
        while self.waiting > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.answers.recv_timeout(left) {
                Ok(answer) => {
                    answers.push(answer);
                    self.waiting = self.waiting.saturating_sub(1);
                }
                // Out of time, or a thread that panicked and will answer for
                // nothing more: what is left is counted as unanswered.
                Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {
                    break;
                }
            }
        }
        (answers, self.waiting)
    }
}

/// How long the end of a session waits for what it handed to be written,
/// before it says what may not have been: a writer held up by a lock gives up
/// on its own after a few seconds, and a quit should not wait that long.
pub const AT_QUIT: Duration = Duration::from_secs(2);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_are_answered_in_the_order_they_were_handed_without_the_hand_waiting() {
        let (release, released) = mpsc::channel::<()>();
        let mut writer = Writer::start("test-writer", move |job: u32| {
            let _ = released.recv();
            job * 2
        });

        let started = Instant::now();
        for job in 1..=3 {
            assert!(writer.hand(job).is_ok());
        }
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(writer.answered().is_empty(), "nothing was written yet");

        for _ in 1..=3 {
            release.send(()).expect("the writer waits on it");
        }
        let (answers, unanswered) = writer.finish(Instant::now() + Duration::from_secs(30));
        assert_eq!((answers, unanswered), (vec![2, 4, 6], 0));
    }

    #[test]
    fn a_finish_past_its_deadline_counts_what_was_never_answered() {
        let (_release, released) = mpsc::channel::<()>();
        let mut writer = Writer::start("test-writer", move |job: u32| {
            let _ = released.recv();
            job
        });
        assert!(writer.hand(1).is_ok());
        assert!(writer.hand(2).is_ok());

        let started = Instant::now();
        let (answers, unanswered) = writer.finish(Instant::now() + Duration::from_millis(50));

        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!((answers, unanswered), (Vec::new(), 2));
    }

    #[test]
    fn a_writer_whose_thread_panicked_hands_each_job_back_saying_so() {
        let mut writer = Writer::start("test-writer", |job: u32| -> u32 {
            if job == 1 {
                panic!("the write failed in a way nobody handled");
            }
            job
        });
        assert!(writer.hand(1).is_ok());
        let deadline = Instant::now() + Duration::from_secs(30);
        let refused = loop {
            match writer.hand(2) {
                Err(refused) => break refused,
                Ok(()) => {
                    assert!(Instant::now() < deadline, "the thread never ended");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        };

        assert_eq!(refused, (2, STOPPED.to_owned()));
    }
}
