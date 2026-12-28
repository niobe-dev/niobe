// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Runs the commands the operator types after `!`.
//!
//! Who allows such a command, what it is recorded as and what it does not
//! reach is written down in [`niobe_tui::shell`]; this is the part that
//! starts processes, which the shell may not.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use niobe_core::event::ToolCallId;
use niobe_tui::shell::{Fate, Printing, Ran, Shell, ShellError};

use crate::reaper::Reaper;

/// How much of what a command printed is kept: the end of it, since that is
/// where a command says how it went. A command that prints more is still
/// read to the end, so that it is never stopped by a pipe nobody empties, and
/// its end says how much it printed in all.
const KEPT: usize = 1024 * 1024;

/// How long a command the operator stopped is given to end on SIGTERM before
/// it is killed. Long enough for a server to close what it holds; short
/// enough that a command which ignores the signal, or a `sh` that outlives
/// it and goes on with the rest of the line, is not left running.
const GRACE: Duration = Duration::from_secs(2);

/// How long the commands still running when the session ends are given to
/// end on SIGTERM before they are killed. Shorter than [`GRACE`]: the
/// terminal has been handed back by then, but niobe has not exited, and the
/// operator who quit is waiting on it. A command that listens ends within a
/// few milliseconds, so only one that does not is waited for this long.
const QUIT_GRACE: Duration = Duration::from_millis(500);

/// How long, once `sh` has ended, its output may stay open with nothing in it
/// before the command is called ended without what reaches it later.
/// Something `sh` put in the background may hold its output open for as long
/// as it runs; the command has ended all the same.
///
/// It is the length of a `poll(2)` on the output begun after `sh` was reaped,
/// when every end of it `sh` held had closed: such a wait finds the output
/// ready at once — with what is left in it, or at its end — however late the
/// reader is run, and waits this long only where something else holds it.
/// Counted by the clock from `sh`'s end, it took the time a loaded machine
/// left the reader unrun for time the output was held, and cut a command that
/// had left nothing behind.
const LINGER: Duration = Duration::from_millis(100);

/// How long, once `sh` has ended, what it put in the background is read for
/// while it keeps writing to the output, so that a command never runs on for
/// as long as that does. Past this, what is in the output is still read, as
/// much as a pipe can hold, so that a reader run this late still reaches the
/// end of an output that closed with `sh`; and the command is then ended
/// without the rest.
const STILL_WRITING: Duration = Duration::from_secs(2);

/// How long the lookout waits between two looks at the groups: as often as
/// the shell's loop looks for what has ended while idle, so that a group is
/// let go of about as soon as it empties.
const LOOK: Duration = Duration::from_millis(100);

/// The operator's commands, run in the directory the session runs in.
///
/// Started, and stopped, on a thread of the commands' own, one at a time in
/// the order they were asked for ([`Worker`]): starting a program, and
/// signalling one, waited more than a second on a Mac where a security agent
/// looks at each, and the shell's loop that asks draws nothing while it
/// waits. What came of each arrives through [`Shell::drain`].
#[derive(Debug)]
pub struct Commands {
    cwd: PathBuf,
    ended: Receiver<Fate>,
    ends: Sender<Fate>,
    /// The process group of each command, by the call it is recorded as,
    /// until the group is seen with nobody left in it. Each command's `sh`
    /// leads a group of its own, so that what it started can be stopped with
    /// it, and the group is kept after `sh` has ended: what `sh` put in the
    /// background is still in it, and is still the session's to stop.
    ///
    /// Held only to add, list or take off a group, never across a signal or
    /// a look at whether a group has emptied: each group's own lock is held
    /// for those ([`Group::state`]).
    groups: Arc<Mutex<Vec<Group>>>,
    /// Told of every group, so that a session killed outright does not leave
    /// them running.
    reaper: Option<Reaper>,
    /// How long what is still running when the session ends is given to end
    /// on SIGTERM before it is killed: [`QUIT_GRACE`], but for a test.
    grace: Duration,
    /// The process groups the backend has led, and those the CLI's own
    /// commands lead, until each is seen empty, when the reaper, where there
    /// is one, is told so, as of a command's. They are the bridge's and the
    /// CLI's to stop while the
    /// session runs; what is still in them when the commands are dropped —
    /// after the backend, which a CLI that was killed, or never left, did
    /// not end them on its way out of — is stopped with the commands.
    backend: Arc<Mutex<Vec<u32>>>,
    /// Where word of each group the backend leads comes from: the one it
    /// started in, one for each time it is started again, and one for each
    /// group one of the CLI's commands is seen leading. Handed to the lookout
    /// once it starts, and taken back from it by the quit.
    backend_groups: Option<Receiver<u32>>,
    /// Whether anyone is left in the group a leader leads: [`occupied`], but
    /// for a test.
    occupied: fn(u32) -> bool,
    /// How long each command's output is left unread before it is first
    /// read: none, but for a test standing in for a machine too loaded to
    /// run the reader before the command has ended.
    lag: Duration,
    /// How long each command waits before its `sh` is started: none, but for
    /// a test standing in for a security agent that holds each program
    /// started until it has looked at it.
    start_lag: Duration,
    /// What each command still running has printed so far, by the call it
    /// is recorded as, from its start until its end is sent: read by
    /// [`Shell::printing`], each held only to copy its end.
    printing: Printed,
    /// How much each command had printed when [`Shell::printing`] last told
    /// of it, so that one that printed nothing since is not told again.
    told: BTreeMap<ToolCallId, u64>,
    /// What looks at the groups for having emptied, from the first drain on.
    lookout: Option<Lookout>,
    /// What starts and stops the commands, from the first one asked for.
    worker: Option<Worker>,
    /// What [`Shell::sign_in`] runs, where the session's backend has a
    /// sign-in to run.
    sign_in: Option<SignIn>,
}

/// The backend's own sign-in, as [`Shell::sign_in`] runs it: a line for `sh`
/// that names the backend's CLI, and the variables the session's profile
/// sets for the backend, laid over niobe's own as the backend's are.
///
/// The variables are kept apart from the line so that the transcript, which
/// shows what was run, holds none of their values: a profile's `env` can
/// carry a secret.
#[derive(Clone)]
pub struct SignIn {
    /// What `sh` runs, every word in it quoted, decided as the sign-in
    /// starts: which settings it may load can take reading the repository
    /// to tell.
    line: Arc<dyn Fn() -> String + Send + Sync>,
    /// Set for it alone, never for the operator's own commands.
    pub env: BTreeMap<String, String>,
}

impl SignIn {
    /// The sign-in that runs the line `line` decides, with `env` set.
    pub fn new(
        line: impl Fn() -> String + Send + Sync + 'static,
        env: BTreeMap<String, String>,
    ) -> Self {
        Self {
            line: Arc::new(line),
            env,
        }
    }

    /// The line it runs, decided now.
    pub fn line(&self) -> String {
        (self.line)()
    }
}

// By hand, because the line is decided by a closure.
impl std::fmt::Debug for SignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignIn").finish_non_exhaustive()
    }
}

/// The thread that looks at the groups for having emptied, so that the
/// shell's loop never asks.
///
/// Asking the kernel whether a group has anyone left in it is a `kill` with
/// no signal, and on macOS that waited up to half a second while something
/// else on the machine walked its processes. The loop drains the commands on
/// every pass, between one frame and the next, so every key typed in that
/// time waited with it.
#[derive(Debug)]
struct Lookout {
    /// Dropped to end the thread, which it does at once unless it is in the
    /// middle of a look.
    ending: Sender<()>,
    thread: std::thread::JoinHandle<Watched>,
}

impl Lookout {
    /// Looks at `watched` now and every [`LOOK`] after, until stopped.
    fn start(watched: Watched) -> Self {
        let (ending, ended) = channel::<()>();
        let thread = std::thread::spawn(move || {
            let mut watched = watched;
            loop {
                watched.look();
                match ended.recv_timeout(LOOK) {
                    Err(RecvTimeoutError::Timeout) => {}
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => return watched,
                }
            }
        });
        Self { ending, thread }
    }

    /// Ends the thread and waits for it: it holds the reaper, which is to be
    /// let go of with the commands. Hands back where word of the backend's
    /// groups comes from, so that a group named since the last look is
    /// still ended with the session.
    fn stop(self) -> Option<Receiver<u32>> {
        drop(self.ending);
        self.thread.join().ok()?.backend_groups
    }
}

/// What the lookout looks at: the commands' groups and the backend's, with
/// the reaper each one seen empty is let go of by.
struct Watched {
    groups: Arc<Mutex<Vec<Group>>>,
    backend: Arc<Mutex<Vec<u32>>>,
    backend_groups: Option<Receiver<u32>>,
    reaper: Option<Reaper>,
    occupied: fn(u32) -> bool,
}

impl Watched {
    /// Lets go of every group that has emptied since the last look, the
    /// backend's among them, so that neither the quit nor the reaper is left
    /// holding the number of a group that is gone: once empty, it can be
    /// given to anyone's.
    fn look(&mut self) {
        let_go_of_the_empty(&self.groups, self.reaper.as_ref(), self.occupied);
        let Ok(mut backend) = self.backend.lock() else {
            return;
        };
        if let Some(started) = &self.backend_groups {
            watch_the_backends_new_groups(started, self.reaper.as_ref(), &mut backend);
        }
        let_go_of_the_backend_once_empty(&mut backend, self.reaper.as_ref(), self.occupied);
    }
}

/// What the shell's loop asks of the commands, handed to the thread that
/// does it ([`Worker`]) in the order it was asked.
enum Request {
    /// [`Shell::run`].
    Run { id: ToolCallId, command: String },
    /// [`Shell::sign_in`].
    SignIn { id: ToolCallId, sign_in: SignIn },
    /// [`Shell::stop`].
    Stop { id: ToolCallId },
}

/// The thread that starts and stops the commands, one request at a time, so
/// that a stop asked for after a run stops that run.
#[derive(Debug)]
struct Worker {
    requests: Sender<Request>,
    /// Set as the session ends: a request still queued then is passed over,
    /// so that the quit waits on no more than the one under way.
    ending: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Worker {
    /// Starts the thread `hands` works on, or says why it could not be.
    fn start(hands: Hands) -> Result<Self, ShellError> {
        let (requests, asked) = channel::<Request>();
        let ending = Arc::new(AtomicBool::new(false));
        let passing_over = Arc::clone(&ending);
        let thread = std::thread::Builder::new()
            .name("commands".to_owned())
            .spawn(move || {
                for request in asked {
                    if passing_over.load(Ordering::SeqCst) {
                        return;
                    }
                    hands.serve(request);
                }
            })
            .map_err(|error| format!("no thread could be started to run it: {error}"))?;
        Ok(Self {
            requests,
            ending,
            thread,
        })
    }

    /// Passes over what is still queued and waits for what is under way.
    fn stop(self) {
        self.ending.store(true, Ordering::SeqCst);
        drop(self.requests);
        // A worker that panicked has nothing left under way.
        let _ = self.thread.join();
    }
}

/// What starts and stops the commands on the [`Worker`]'s thread: the
/// commands' own fields as they stood when the first was asked for.
struct Hands {
    cwd: PathBuf,
    ends: Sender<Fate>,
    groups: Arc<Mutex<Vec<Group>>>,
    printing: Printed,
    reaper: Option<Reaper>,
    occupied: fn(u32) -> bool,
    lag: Duration,
    start_lag: Duration,
}

/// The process group one command's `sh` leads.
#[derive(Debug, Clone)]
struct Group {
    id: ToolCallId,
    leader: u32,
    /// Where the group stands, behind a lock of the group's own, held across
    /// every signal sent to it and every look at whether it has emptied — and
    /// never the list's — so that neither crosses its `sh` being reaped or
    /// its being let go of, and a slow one at one group holds up no other.
    state: Arc<Mutex<State>>,
}

/// Where one command's group stands.
#[derive(Debug, Default)]
struct State {
    /// Whether `sh` has ended: from then on the leader is never signalled as
    /// a process, since once it is reaped and the group empties the number
    /// can be given to anyone's. Set while `sh` is still a zombie holding its
    /// number, before it is reaped, so that nothing holding the lock can
    /// signal the number after the reap.
    reaped: bool,
    /// Whether the command's end has been read — `sh` reaped and its output
    /// read as far as it will be: until then a stop is still the call's.
    /// The group is let go of once `sh` is reaped and the group is seen
    /// empty, whether or not this has been read.
    ended: bool,
    /// Whether the group has been seen empty with its `sh` reaped, and so is
    /// signalled no more: its number may be anyone's. Taken off the list
    /// after.
    let_go: bool,
}

impl Group {
    /// Whether the leader's number is still `sh`'s, and so may be signalled
    /// as a process.
    #[cfg(test)]
    fn shell_running(&self) -> bool {
        self.state.lock().is_ok_and(|state| !state.reaped)
    }
}

impl Commands {
    /// Runs commands in `cwd`.
    pub fn at(cwd: &Path) -> Self {
        let (ends, ended) = channel();
        Self {
            cwd: cwd.to_path_buf(),
            ended,
            ends,
            groups: Arc::new(Mutex::new(Vec::new())),
            reaper: None,
            grace: QUIT_GRACE,
            backend: Arc::new(Mutex::new(Vec::new())),
            backend_groups: None,
            occupied,
            lag: Duration::ZERO,
            start_lag: Duration::ZERO,
            printing: Arc::default(),
            told: BTreeMap::new(),
            lookout: None,
            worker: None,
            sign_in: None,
        }
    }

    /// The same commands, able to run the backend's sign-in.
    pub fn signing_in_with(mut self, sign_in: SignIn) -> Self {
        self.sign_in = Some(sign_in);
        self
    }

    /// Tells `reaper` of every group a command starts, and of every one seen
    /// empty.
    pub fn reaped_by(mut self, reaper: Reaper) -> Self {
        self.reaper = Some(reaper);
        self
    }

    /// The reaper told of every group, for what else starts one for the
    /// session to tell it of theirs.
    pub fn reaper(&self) -> Option<&Reaper> {
        self.reaper.as_ref()
    }

    /// Keeps each process group the backend leads, as `groups` names them,
    /// for the quit to end what is still in it, and tells the reaper of it,
    /// where there is one, and, once it is seen with nobody left in it, that
    /// it has ended. The group it leads already is told of at once, so that
    /// a session killed before its first look still has it ended.
    pub fn reaping_the_backend(mut self, groups: Receiver<u32>) -> Self {
        if let Ok(mut backend) = self.backend.lock() {
            watch_the_backends_new_groups(&groups, self.reaper.as_ref(), &mut backend);
        }
        self.backend_groups = Some(groups);
        self
    }

    /// Starts the lookout, the first time it is asked for: by then the
    /// reaper and the backend's groups have been given, and nothing has run.
    fn look_out(&mut self) {
        if self.lookout.is_some() {
            return;
        }
        self.lookout = Some(Lookout::start(Watched {
            groups: Arc::clone(&self.groups),
            backend: Arc::clone(&self.backend),
            backend_groups: self.backend_groups.take(),
            reaper: self.reaper.clone(),
            occupied: self.occupied,
        }));
    }

    /// Hands `request` to the thread that starts and stops the commands,
    /// started the first time it is asked for; or says why it could not be.
    fn hand(&mut self, request: Request) -> Result<(), ShellError> {
        self.look_out();
        let worker = match self.worker.take() {
            Some(worker) => worker,
            None => Worker::start(self.hands())?,
        };
        let worker = self.worker.insert(worker);
        worker
            .requests
            .send(request)
            .map_err(|_| "the thread that starts commands has ended".into())
    }

    /// What the [`Worker`] starts and stops the commands with.
    fn hands(&self) -> Hands {
        Hands {
            cwd: self.cwd.clone(),
            ends: self.ends.clone(),
            groups: Arc::clone(&self.groups),
            printing: Arc::clone(&self.printing),
            reaper: self.reaper.clone(),
            occupied: self.occupied,
            lag: self.lag,
            start_lag: self.start_lag,
        }
    }
}

/// What each command still running has printed so far: see
/// [`Commands::printing`]. The map's lock is held only to add, take off or
/// list a command, each tail's only to add what was read or copy its end.
type Printed = Arc<Mutex<BTreeMap<ToolCallId, Arc<Mutex<Tail>>>>>;

/// How much of the end of what a running command has printed
/// [`Shell::printing`] hands the shell: more than the few lines the shell
/// draws of it, a kibibyte apiece at most, and little enough to copy under
/// the tail's lock every tick.
const PRINTING: usize = 4 * 1024;

/// The end of `kept`, of which `cut` says whether bytes before it were left
/// out: from the line after the first break where they were, so that the
/// first line handed over is one whole, or else from the first character
/// that starts in it, so that half of one is never read as another.
fn printing_of(kept: &[u8], cut: bool) -> String {
    let from = match cut {
        false => 0,
        true => kept
            .iter()
            .position(|&byte| byte == b'\n')
            .map(|at| at + 1)
            .or_else(|| kept.iter().position(|&byte| byte & 0xC0 != 0x80))
            .unwrap_or(kept.len()),
    };
    String::from_utf8_lossy(kept.get(from..).unwrap_or_default()).into_owned()
}

/// Adds to `backend` each group the backend has started since the last
/// look, and tells `reaper` of it, where there is one.
fn watch_the_backends_new_groups(
    started: &Receiver<u32>,
    reaper: Option<&Reaper>,
    backend: &mut Vec<u32>,
) {
    for group in started.try_iter() {
        if let Some(reaper) = reaper {
            reaper.watch(group);
        }
        backend.push(group);
    }
}

/// Tells `reaper` each of the backend's groups has ended once nobody is left
/// in it. Until then its number cannot be given to anyone else, so whatever
/// the backend started is still the session's to stop.
fn let_go_of_the_backend_once_empty(
    backend: &mut Vec<u32>,
    reaper: Option<&Reaper>,
    occupied: fn(u32) -> bool,
) {
    backend.retain(|&group| {
        let kept = occupied(group);
        if !kept && let Some(reaper) = reaper {
            reaper.forget(group);
        }
        kept
    });
}

impl Shell for Commands {
    /// Handed to the commands' own thread, which starts it and says through
    /// [`Shell::drain`] where it could not.
    fn run(&mut self, id: &ToolCallId, command: &str) -> Result<(), ShellError> {
        self.hand(Request::Run {
            id: id.clone(),
            command: command.to_owned(),
        })
    }

    /// Started as a command is, and handed its line once a thread of its own
    /// has decided it: `sh` waits for it on its standard input, stopped and
    /// reaped meanwhile as any command is.
    fn sign_in(&mut self, id: &ToolCallId) -> Result<(), ShellError> {
        let Some(sign_in) = self.sign_in.clone() else {
            return Err("this session's backend has no sign-in niobe can run".into());
        };
        self.hand(Request::SignIn {
            id: id.clone(),
            sign_in,
        })
    }

    /// Asks the group the command leads to end, and kills it if it has not
    /// within [`GRACE`]. Its end, with what it printed up to then, is read by
    /// the thread already waiting on it. Where the commands' thread cannot
    /// be started nothing is running to stop.
    fn stop(&mut self, id: &ToolCallId) {
        let _ = self.hand(Request::Stop { id: id.clone() });
    }

    /// The groups that have emptied are let go of by the lookout, which the
    /// first drain starts, and never here: see [`Lookout`].
    fn drain(&mut self) -> Vec<Fate> {
        self.look_out();
        self.ended.try_iter().collect()
    }

    /// Copies, under each tail's own lock and never a process's, the end of
    /// what each command printed since it was last told of, at most
    /// [`PRINTING`] bytes of it.
    fn printing(&mut self) -> Vec<Printing> {
        let running: Vec<(ToolCallId, Arc<Mutex<Tail>>)> = self
            .printing
            .lock()
            .map(|printing| {
                printing
                    .iter()
                    .map(|(id, tail)| (id.clone(), Arc::clone(tail)))
                    .collect()
            })
            .unwrap_or_default();
        self.told
            .retain(|id, _| running.iter().any(|(running, _)| running == id));
        running
            .into_iter()
            .filter_map(|(id, tail)| {
                let (kept, bytes) = tail.lock().ok().map(|tail| tail.last(PRINTING))?;
                if bytes == 0 || self.told.get(&id) == Some(&bytes) {
                    return None;
                }
                self.told.insert(id.clone(), bytes);
                let cut = u64::try_from(kept.len()).map_or(true, |kept| kept < bytes);
                Some(Printing {
                    id,
                    output: printing_of(&kept, cut),
                    bytes,
                })
            })
            .collect()
    }
}

impl Hands {
    /// Does what `request` asks, on the [`Worker`]'s thread.
    fn serve(&self, request: Request) {
        match request {
            Request::Run { id, command } => {
                if let Err(error) = self.start(&id, Line::Given(&command), &BTreeMap::new()) {
                    self.not_run(id, &error);
                }
            }
            Request::SignIn { id, sign_in } => match self.start(&id, Line::Fed, &sign_in.env) {
                Ok(Some(fed)) => hand_over(sign_in, fed),
                Ok(None) => {}
                Err(error) => self.not_run(id, &error),
            },
            Request::Stop { id } => self.stop(&id),
        }
    }

    /// Says through [`Shell::drain`] that the call `id` could not be started.
    fn not_run(&self, id: ToolCallId, error: &ShellError) {
        // The shell has gone: the session ended, with nobody left to tell.
        let _ = self.ends.send(Fate::NotRun {
            id,
            why: error.to_string(),
        });
    }

    /// Starts `command` under `sh` with `env` set, recorded as the call `id`,
    /// in a group of its own the reaper is told of, and waits for its end on
    /// a thread of its own.
    ///
    /// Hands back where a [`Line::Fed`] line is to be written.
    fn start(
        &self,
        id: &ToolCallId,
        line: Line<'_>,
        env: &BTreeMap<String, String>,
    ) -> Result<Option<ChildStdin>, ShellError> {
        std::thread::sleep(self.start_lag);
        let mut child = spawn(&self.cwd, line, env)?;
        let leader = child.id();
        let printed = child.stdout.take();
        let fed = child.stdin.take();
        let group = Group {
            id: id.clone(),
            leader,
            state: Arc::default(),
        };
        if let Ok(mut groups) = self.groups.lock() {
            groups.push(group.clone());
        }
        if let Some(reaper) = &self.reaper {
            reaper.watch_command(leader);
        }

        let tail = Arc::new(Mutex::new(Tail::default()));
        if let Ok(mut printing) = self.printing.lock() {
            printing.insert(id.clone(), Arc::clone(&tail));
        }
        let printing = Arc::clone(&self.printing);
        let id = id.clone();
        let ends = self.ends.clone();
        let groups = Arc::clone(&self.groups);
        let reaper = self.reaper.clone();
        let occupied = self.occupied;
        let lag = self.lag;
        std::thread::spawn(move || {
            let shell_ending = || {
                if let Ok(mut state) = group.state.lock() {
                    state.reaped = true;
                    if let Some(reaper) = &reaper {
                        reaper.shell_ended(leader);
                    }
                }
            };
            let shell_reaped = || {
                let_go_of(
                    &groups,
                    std::slice::from_ref(&group),
                    reaper.as_ref(),
                    occupied,
                );
            };
            let ran = wait(
                id,
                &mut child,
                (printed, tail),
                lag,
                shell_ending,
                shell_reaped,
            );
            // Before the end is sent, so that what the command printed is
            // never told of again once its end has been.
            if let Ok(mut printing) = printing.lock() {
                printing.remove(&ran.id);
            }
            if let Ok(mut state) = group.state.lock() {
                state.ended = true;
            }
            let_go_of(
                &groups,
                std::slice::from_ref(&group),
                reaper.as_ref(),
                occupied,
            );
            // The shell has gone: the session ended while this ran, and there
            // is nobody left to tell.
            let _ = ends.send(Fate::Ran(ran));
        });
        Ok(fed)
    }

    /// [`Shell::stop`].
    fn stop(&self, id: &ToolCallId) {
        let Some(group) = ask_to_end(&self.groups, id) else {
            return;
        };
        let groups = Arc::clone(&self.groups);
        let reaper = self.reaper.clone();
        let occupied = self.occupied;
        std::thread::spawn(move || {
            std::thread::sleep(GRACE);
            // Looked at again first, and only while it is not let go of: a
            // group is let go of once it is seen empty, so a group killed
            // here cannot be one a new process has taken the number of.
            let_go_of(
                &groups,
                std::slice::from_ref(&group),
                reaper.as_ref(),
                occupied,
            );
            kill_unless_let_go(&group, occupied);
        });
    }
}

impl Drop for Commands {
    /// Stops every command still running, and whatever any command started
    /// that is still running: the session is over, and nothing it ran on the
    /// operator's behalf is left running with no one to see it end. Each
    /// group is asked first and killed if anything in it is still running
    /// after [`QUIT_GRACE`]; a quit with nothing still running, or only what
    /// ends when asked, is not held up. A command's own shell is ended
    /// outright first, as [`Shell::stop`] ends it, so that a line whose shell
    /// traps the signal does not go on to its next step while the quit waits.
    ///
    /// What was asked for and not yet started is not started: the quit waits
    /// on the commands' thread for the one start or stop under way, no more.
    ///
    /// The backend's groups still occupied are stopped the same way, in the
    /// same grace: the commands are dropped after the backend, whose CLI
    /// ends the commands it ran on its way out — but not where it was
    /// killed, outright or past its own grace, when they would run on with
    /// nobody to see them, a server holding its port.
    ///
    /// What is stopped is what is still in a command's process group, the
    /// CLI's commands' among them. A process that calls `setsid` leaves it
    /// for a session and a group of its own, whose number nothing here is
    /// told, and is left running — a build tool's server that a command the
    /// CLI ran started so among them: a group
    /// is the most that can be signalled without walking every process on
    /// the machine, and a command that daemonises itself has asked to
    /// outlive what started it.
    fn drop(&mut self) {
        // First, so that no group is added once the quit has asked every
        // group to end.
        if let Some(worker) = self.worker.take() {
            worker.stop();
        }
        // Then the lookout: it holds the reaper, which is let go of with the
        // commands, and the looks made here are the last.
        let named = match self.lookout.take() {
            Some(lookout) => lookout.stop(),
            None => self.backend_groups.take(),
        };
        if let Some(named) = &named
            && let Ok(mut backend) = self.backend.lock()
        {
            watch_the_backends_new_groups(named, self.reaper.as_ref(), &mut backend);
        }
        self.ask_everything_to_end();
        let until = Instant::now() + self.grace;
        while Instant::now() < until && !self.nothing_left(until) {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.kill_what_is_left();
    }
}

impl Commands {
    /// Asks every group still occupied to end, a command's own `sh` killed
    /// outright first.
    fn ask_everything_to_end(&self) {
        let_go_of_the_empty(&self.groups, self.reaper.as_ref(), self.occupied);
        for group in listed(&self.groups) {
            if let Ok(state) = group.state.lock()
                && !state.let_go
            {
                if !state.reaped {
                    end_the_shell(group.leader);
                }
                stop(group.leader);
            }
        }
        if let Ok(mut backend) = self.backend.lock() {
            let_go_of_the_backend_once_empty(&mut backend, self.reaper.as_ref(), self.occupied);
            for &group in backend.iter() {
                stop(group);
            }
        }
    }

    /// Whether every command has ended and been reaped and every group asked
    /// to end has emptied, as far as can be told by `until`.
    ///
    /// Each group is looked at only while there is time left: one look can
    /// take half a second on a Mac whose processes something else is
    /// walking, and the quit waits on these looks for nothing but to stop
    /// waiting sooner. Past `until` what is left is called not yet empty,
    /// for the looks the kill makes before it signals to decide.
    fn nothing_left(&self, until: Instant) -> bool {
        let emptied = |leader: u32| Instant::now() < until && !(self.occupied)(leader);
        let commands = listed(&self.groups).iter().all(|group| {
            let ended = group.state.lock().map_or(true, |state| state.ended);
            ended && emptied(group.leader)
        });
        commands
            && self
                .backend
                .lock()
                .map_or(true, |backend| backend.iter().all(|&group| emptied(group)))
    }

    /// Kills every group still occupied. Each looked at again first, and
    /// killed under its own lock, as in `stop`: a group that emptied while
    /// the quit waited is let go of rather than killed, so a group killed
    /// here is still the session's own.
    fn kill_what_is_left(&self) {
        let_go_of_the_empty(&self.groups, self.reaper.as_ref(), self.occupied);
        for group in listed(&self.groups) {
            kill_unless_let_go(&group, self.occupied);
        }
        if let Ok(mut backend) = self.backend.lock() {
            let_go_of_the_backend_once_empty(&mut backend, self.reaper.as_ref(), self.occupied);
            for &group in backend.iter() {
                kill(group);
                let occupied = self.occupied;
                end_what_escaped(|| {
                    let ours = occupied(group);
                    if ours {
                        kill(group);
                    }
                    ours
                });
            }
        }
    }
}

/// Kills `group` unless it has been let go of, looked at under its own lock
/// so that a group killed is still the session's own, and then whatever a
/// kill did not reach ([`end_what_escaped`]), each
/// time under that lock again: let go between, so that the thread waiting
/// on the command's `sh` can reap it, which takes the lock first.
fn kill_unless_let_go(group: &Group, occupied: fn(u32) -> bool) {
    let killed = |look: bool| match group.state.lock() {
        Ok(state) if !state.let_go && (!look || occupied(group.leader)) => {
            kill(group.leader);
            true
        }
        _ => false,
    };
    if killed(false) {
        end_what_escaped(|| killed(true));
    }
}

/// How long what escaped a group's kill is looked for and killed again. A
/// process killed is gone within milliseconds, once whoever it was handed
/// to reaps it; this bounds a group whose kills keep missing a member, which
/// none measured did twice.
const ESCAPED: Duration = Duration::from_millis(500);

/// How long between two looks at whether a group killed has emptied.
const KILLED_LOOK: Duration = Duration::from_millis(5);

/// Kills again, for [`ESCAPED`] at most, what the kill of a group did not
/// reach: on macOS at least, in a group of a few hundred processes whose
/// leader was forking, or waiting on one of them, a member was left alive
/// by the SIGKILL sent to the group, and ran on, handed to `launchd`, still
/// in it. `kill_if_occupied` looks at the group and kills it straight after where someone is still in it, and
/// says so; a group seen empty is looked at no more, since its number can
/// then be anyone's.
fn end_what_escaped(mut kill_if_occupied: impl FnMut() -> bool) {
    let until = Instant::now() + ESCAPED;
    while Instant::now() < until {
        std::thread::sleep(KILLED_LOOK);
        if !kill_if_occupied() {
            return;
        }
    }
}

/// The groups `groups` lists now, copied out so that its lock is not held
/// while they are signalled or looked at.
fn listed(groups: &Mutex<Vec<Group>>) -> Vec<Group> {
    groups
        .lock()
        .map(|groups| groups.clone())
        .unwrap_or_default()
}

/// Lets go of each group `groups` lists whose `sh` has ended with nothing it
/// started still running, as `occupied` says, and tells `reaper` so.
fn let_go_of_the_empty(
    groups: &Mutex<Vec<Group>>,
    reaper: Option<&Reaper>,
    occupied: fn(u32) -> bool,
) {
    let_go_of(groups, &listed(groups), reaper, occupied);
}

/// Lets go of each of `these` whose `sh` has ended with nothing it started
/// still running, as `occupied` says: marked under its own lock, so that
/// nothing signals it after, the reaper told, and taken off `groups`.
///
/// A group's number is not given to a new process while anyone is in it, so
/// until it is seen empty it can only be signalled as the command's own.
fn let_go_of(
    groups: &Mutex<Vec<Group>>,
    these: &[Group],
    reaper: Option<&Reaper>,
    occupied: fn(u32) -> bool,
) {
    let mut gone = Vec::new();
    for group in these {
        let Ok(mut state) = group.state.lock() else {
            continue;
        };
        if state.reaped && !state.let_go && !occupied(group.leader) {
            state.let_go = true;
            if let Some(reaper) = reaper {
                reaper.forget(group.leader);
            }
        }
        if state.let_go {
            gone.push(Arc::clone(&group.state));
        }
    }
    if gone.is_empty() {
        return;
    }
    // By the group, never by the number: a group let go of may still be
    // listed beside a new one whose `sh` was given its number.
    if let Ok(mut groups) = groups.lock() {
        groups.retain(|group| !gone.iter().any(|state| Arc::ptr_eq(state, &group.state)));
    }
}

/// Asks the group the command recorded as `id` leads to end, while its end
/// has not been read, and hands it back.
///
/// The line's own shell is ended outright, and first: one that has a trap on
/// the signal, or defers it while it waits on a step, would otherwise go on
/// to the next step of the line once the one it stopped has ended. What it
/// started is asked and given the grace. Under the group's own lock, so that
/// a shell reaped meanwhile, whose number may already be another process's,
/// is not signalled as one, nor a group let go of.
fn ask_to_end(groups: &Mutex<Vec<Group>>, id: &ToolCallId) -> Option<Group> {
    let group = groups
        .lock()
        .ok()?
        .iter()
        .find(|group| group.id == *id)
        .cloned()?;
    let state = group.state.lock().ok()?;
    if state.ended || state.let_go {
        return None;
    }
    if !state.reaped {
        end_the_shell(group.leader);
    }
    stop(group.leader);
    drop(state);
    Some(group)
}

/// The shell every command the session runs is started under, by its path:
/// a bare `sh` would be looked up on `PATH` from the directory it runs in,
/// the repository, where an empty or relative entry finds an `sh` the clone
/// commits.
pub(crate) const SH: &str = "/bin/sh";

/// Starts `command` under `sh` ([`SH`]), in `cwd`, with `env` set over
/// niobe's own, its `PATH` less the empty and relative entries
/// ([`crate::program::command_on`]).
///
/// Standard error is sent where standard output goes by the shell itself, so
/// the two arrive in one stream in the order they were written. There is no
/// terminal to give it — the shell has it — so standard input is closed (or,
/// for a sign-in whose line is fed, a pipe closed once the line is written),
/// a pager is told to print straight through rather than wait for a key, and
/// the command runs in a session of its own ([`detached`]), where `/dev/tty`
/// names no terminal: a program that opens it, as `sudo` or `ssh` asks for a
/// password, would otherwise write over the frame the shell is drawing.
fn spawn(cwd: &Path, line: Line<'_>, env: &BTreeMap<String, String>) -> Result<Child, ShellError> {
    // The profile's `PATH` where its `env` sets one, or else niobe's: what
    // the line runs looks programs up on it in the repository, so it is
    // handed without its empty and relative entries.
    let path = env
        .get("PATH")
        .map(OsString::from)
        .or_else(|| std::env::var_os("PATH"));
    let mut sh = crate::program::command_on(OsStr::new(SH), path.as_deref());
    match line {
        Line::Given(command) => sh
            .arg("-c")
            .arg("exec 2>&1\neval \"$1\"")
            .arg("sh")
            .arg(command)
            .stdin(Stdio::null()),
        // What the line runs then reads the pipe at its end, as it would
        // read nothing from the null device. `cat` is found on the system's
        // own path, since the profile's `env` may set one without it, where
        // the sign-in would run nothing and say it succeeded.
        Line::Fed => sh
            .arg("-c")
            .arg("exec 2>&1\neval \"$(command -p cat)\"")
            .stdin(Stdio::piped()),
    };
    sh.current_dir(cwd)
        .envs(env.iter().filter(|(name, _)| name.as_str() != "PATH"))
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    detached(&mut sh);
    sh.spawn()
        .map_err(|error| format!("cannot start sh: {error}").into())
}

/// Where the line `sh` runs comes from.
#[derive(Debug, Clone, Copy)]
enum Line<'a> {
    /// This one, as its argument.
    Given(&'a str),
    /// Its standard input, written whole and closed by what decides it.
    Fed,
}

/// Decides the line `sign_in` runs and writes it to `fed`, the standard
/// input of the `sh` waiting for it, on a thread of its own: the decision
/// can read the repository and wait seconds on `git`. A `sh` stopped
/// meanwhile has closed the pipe, and the line goes nowhere.
///
/// Where no thread can be started it is decided here, at the cost of the
/// frames it takes, rather than leaving the sign-in to run nothing.
fn hand_over(sign_in: SignIn, mut fed: ChildStdin) {
    // Handed over once the thread is there, so that a thread that cannot be
    // started leaves the pipe here to write to.
    let (give, take) = channel::<ChildStdin>();
    let deciding = sign_in.clone();
    let started = std::thread::Builder::new()
        .name("sign-in".to_owned())
        .spawn(move || {
            if let Ok(mut fed) = take.recv() {
                write_line(&deciding, &mut fed);
            }
        });
    match started {
        Ok(_) => {
            // The thread waits on this, so it is there to take it.
            let _ = give.send(fed);
        }
        Err(_) => write_line(&sign_in, &mut fed),
    }
}

/// [`hand_over`]'s write: the line decided, and the pipe closed after it as
/// `fed` is dropped.
fn write_line(sign_in: &SignIn, fed: &mut ChildStdin) {
    let _ = fed.write_all(sign_in.line().as_bytes());
}

/// Starts `sh` in a session of its own, which takes it away from the
/// terminal the shell draws on and makes it the leader of a process group of
/// its own, numbered as its pid: the group every stop and the reaper end.
///
/// `unsafe` is denied workspace-wide and allowed here: `setsid` has to be
/// called in the child between fork and exec, `pre_exec` is the only hook
/// there, and the safe `CommandExt::setsid` is not stable yet.
#[cfg(unix)]
#[allow(unsafe_code)]
fn detached(sh: &mut Command) {
    // SAFETY: between fork and exec the child may make only async-signal-safe
    // calls. `setsid` is a single system call that allocates nothing and takes
    // no lock, and the closure touches nothing of the parent's.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(sh, || {
            rustix::process::setsid()?;
            Ok(())
        });
    }
}

/// Reads what the command prints while it runs, and ends once `sh` has and
/// its output is read: with everything it printed where the output closed
/// with `sh`, however late the reader runs, and with what it printed up to
/// then where something it put in the background holds the output open
/// ([`LINGER`]) or keeps writing to it ([`STILL_WRITING`]).
///
/// `ending` is called once `sh` has ended and before it is reaped, while
/// its number is still its own, and `reaped` once it has been, both before
/// its output is read.
fn wait(
    id: ToolCallId,
    child: &mut Child,
    (printed, tail): (Option<ChildStdout>, Arc<Mutex<Tail>>),
    lag: Duration,
    ending: impl FnOnce(),
    reaped: impl FnOnce(),
) -> Ran {
    let ended = Arc::new(OnceLock::new());
    let (read, all_read) = channel::<bool>();
    match printed {
        Some(printed) => {
            let tail = Arc::clone(&tail);
            let ended = Arc::clone(&ended);
            std::thread::spawn(move || {
                std::thread::sleep(lag);
                let _ = read.send(read_end(printed, &tail, &ended));
            });
        }
        None => drop(read),
    }
    ended_unreaped(child);
    ending();
    let (exit_code, error) = match child.wait() {
        Ok(status) => (status.code(), signalled(status)),
        Err(error) => (None, Some(format!("cannot wait for it: {error}"))),
    };
    reaped();
    let _ = ended.set(Instant::now());
    let finished = read_to_the_end(&all_read);
    let (kept, bytes) = tail.lock().map(|tail| tail.end()).unwrap_or_default();
    let whole = finished && u64::try_from(kept.len()).is_ok_and(|kept| kept == bytes);
    let output = String::from_utf8_lossy(&kept).into_owned();
    Ran {
        id,
        output,
        bytes,
        whole,
        exit_code,
        error,
    }
}

/// Waits until `child` has ended without reaping it, so that its number is
/// still its own, held by the zombie, until whoever waits on it next reaps
/// it. Where that cannot be waited for, nothing is waited for here and the
/// reap that follows does the waiting.
#[cfg(unix)]
fn ended_unreaped(child: &Child) {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

    let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    while let Err(error) = waitid(WaitId::Pid(Pid::from_child(child)), options) {
        if error != rustix::io::Errno::INTR {
            return;
        }
    }
}

/// [`ended_unreaped`] where a child is named by a handle, which its reap
/// cannot give to another process.
#[cfg(not(unix))]
fn ended_unreaped(_child: &Child) {}

/// Whether the reader read the output to its end, waiting for it to say: it
/// ends of itself once `sh` has, within [`LINGER`] where the output is held
/// open and [`STILL_WRITING`] where it is written to. A command that printed
/// nothing to read has nothing missing.
#[cfg(unix)]
fn read_to_the_end(all_read: &Receiver<bool>) -> bool {
    all_read.recv().unwrap_or(true)
}

/// Whether the reader read the output to its end: without `poll(2)` the
/// reader cannot tell a held output from an idle one, so it is given
/// [`LINGER`] from `sh`'s end, and is taken to have stopped short after that.
#[cfg(not(unix))]
fn read_to_the_end(all_read: &Receiver<bool>) -> bool {
    match all_read.recv_timeout(LINGER) {
        Ok(whole) => whole,
        Err(RecvTimeoutError::Disconnected) => true,
        Err(RecvTimeoutError::Timeout) => false,
    }
}

/// The end of what a command has printed so far, and how much it printed in
/// all.
#[derive(Debug, Default)]
struct Tail {
    kept: Vec<u8>,
    bytes: u64,
}

impl Tail {
    fn add(&mut self, read: &[u8]) {
        self.kept.extend_from_slice(read);
        self.bytes = self
            .bytes
            .saturating_add(u64::try_from(read.len()).unwrap_or(u64::MAX));
        // Dropped a slice at a time rather than on every read, which would
        // move the whole buffer for each chunk.
        if self.kept.len() > 2 * KEPT {
            self.kept.drain(..self.kept.len() - KEPT);
        }
    }

    /// The last [`KEPT`] bytes, and how many were printed in all.
    fn end(&self) -> (Vec<u8>, u64) {
        self.last(KEPT)
    }

    /// The last `most` bytes, and how many were printed in all.
    fn last(&self, most: usize) -> (Vec<u8>, u64) {
        let from = self.kept.len().saturating_sub(most);
        let kept = self.kept.get(from..).unwrap_or_default().to_vec();
        (kept, self.bytes)
    }
}

/// Reads `from` into `into` until it ends, or until what `sh` put in the
/// background is seen holding it open or writing to it past `sh`'s end, the
/// moment `ended` holds once there is one; and says whether it read to the
/// end.
fn read_end(mut from: ChildStdout, into: &Mutex<Tail>, ended: &OnceLock<Instant>) -> bool {
    let mut chunk = [0_u8; 64 * 1024];
    let mut read_late: usize = 0;
    loop {
        // Looked at before the wait, so that only a wait begun once `sh` had
        // ended, with every end of the output it held closed, is taken to say
        // that something else holds it.
        let ended_at = ended.get().copied();
        let late = ended_at.is_some_and(|at| at.elapsed() >= STILL_WRITING);
        match ready(&from, if late { Duration::ZERO } else { LINGER }) {
            Ok(true) => {}
            Ok(false) if ended_at.is_none() => continue,
            Ok(false) | Err(_) => return false,
        }
        match from.read(&mut chunk) {
            Ok(0) => return true,
            Ok(n) => {
                let read = chunk.get(..n).unwrap_or_default();
                if let Ok(mut tail) = into.lock() {
                    tail.add(read);
                }
                if late {
                    read_late = read_late.saturating_add(n);
                    if read_late > PIPE_HOLDS {
                        return false;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

/// More than a pipe holds unread: Linux lets one grow to a mebibyte, and
/// macOS to 64 KiB. Once `sh` has ended, no more than this was written before
/// it did and is still in the output.
const PIPE_HOLDS: usize = 1024 * 1024;

/// Whether `from` has something to read, or has ended, within `wait`.
#[cfg(unix)]
fn ready(from: &ChildStdout, wait: Duration) -> std::io::Result<bool> {
    use rustix::event::{PollFd, PollFlags, Timespec};
    let wait = Timespec {
        tv_sec: wait.as_secs().try_into().unwrap_or(i64::MAX),
        tv_nsec: wait.subsec_nanos().into(),
    };
    loop {
        let mut fds = [PollFd::new(from, PollFlags::IN)];
        match rustix::event::poll(&mut fds, Some(&wait)) {
            Ok(found) => return Ok(found > 0),
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Without `poll(2)`, a read is waited on as it is: see [`read_to_the_end`].
#[cfg(not(unix))]
fn ready(_from: &ChildStdout, _wait: Duration) -> std::io::Result<bool> {
    Ok(true)
}

/// Why a command ended without an exit status of its own, where a signal
/// ended it.
#[cfg(unix)]
fn signalled(status: std::process::ExitStatus) -> Option<String> {
    std::os::unix::process::ExitStatusExt::signal(&status)
        .map(|signal| format!("ended by signal {signal}"))
}

#[cfg(not(unix))]
fn signalled(_status: std::process::ExitStatus) -> Option<String> {
    None
}

/// Asks the process group `pid` leads to end.
#[cfg(unix)]
fn stop(pid: u32) {
    signal_group(pid, rustix::process::Signal::TERM);
}

/// Ends the process `pid` itself, whether it listens or not, and nothing
/// else in its group.
#[cfg(unix)]
fn end_the_shell(pid: u32) {
    let pid = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    if let Some(pid) = pid {
        // A shell that has already gone is what was wanted.
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
}

/// Ends the process group `pid` leads, whether it listens or not.
#[cfg(unix)]
fn kill(pid: u32) {
    signal_group(pid, rustix::process::Signal::KILL);
}

#[cfg(unix)]
fn signal_group(pid: u32, signal: rustix::process::Signal) {
    let group = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    if let Some(group) = group {
        // A group that has already gone is what was wanted.
        let _ = rustix::process::kill_process_group(group, signal);
    }
}

/// Whether anyone is left in the process group `leader` leads.
#[cfg(unix)]
fn occupied(leader: u32) -> bool {
    i32::try_from(leader)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .is_some_and(|group| rustix::process::test_kill_process_group(group).is_ok())
}

#[cfg(not(unix))]
fn occupied(_leader: u32) -> bool {
    false
}

#[cfg(not(unix))]
fn stop(_pid: u32) {}

#[cfg(not(unix))]
fn end_the_shell(_pid: u32) {}

#[cfg(not(unix))]
fn kill(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long a test waits for a command, a child of one, or its end before
    /// calling it hung.
    ///
    /// A command that hangs never comes, so a long wait costs a passing test
    /// nothing. With three copies of this binary running at once, starting
    /// `sh` took 0.87 s at the median and the slowest wait measured was 7.25 s,
    /// on a 12-core Mac; ten seconds had been failing under more load than
    /// that.
    const PATIENCE: Duration = Duration::from_secs(60);

    impl Commands {
        /// The same commands, given `grace` rather than [`QUIT_GRACE`] to end
        /// when the session does.
        fn with_grace(mut self, grace: Duration) -> Self {
            self.grace = grace;
            self
        }

        /// The same commands, asking `occupied` whether a group has anyone
        /// left in it.
        fn occupied_by(mut self, occupied: fn(u32) -> bool) -> Self {
            self.occupied = occupied;
            self
        }

        /// The same commands, each one's output first read `lag` after it
        /// started: what a loaded machine does to the thread reading it.
        fn read_late(mut self, lag: Duration) -> Self {
            self.lag = lag;
            self
        }

        /// The same commands, each one's `sh` started `lag` after it was
        /// asked for: what a security agent that looks at every program
        /// started does to the start.
        fn started_late(mut self, lag: Duration) -> Self {
            self.start_lag = lag;
            self
        }
    }

    /// Runs `command` in `cwd` and waits for it to end.
    fn ran(cwd: &Path, command: &str) -> Ran {
        let mut commands = Commands::at(cwd);
        commands
            .run(&ToolCallId::new("t"), command)
            .expect("sh starts");
        ended(&mut commands, PATIENCE).expect("the command ends")
    }

    fn ended(commands: &mut Commands, patience: Duration) -> Option<Ran> {
        match fate(commands, patience)? {
            Fate::Ran(ran) => Some(ran),
            Fate::NotRun { id, why } => panic!("{id:?} was not run: {why}"),
        }
    }

    /// The ends of the next `count` commands to end, each drain taken whole,
    /// within [`PATIENCE`].
    fn ends(commands: &mut Commands, count: usize) -> Vec<Ran> {
        let until = Instant::now() + PATIENCE;
        let mut ended = Vec::new();
        while ended.len() < count && Instant::now() < until {
            for fate in commands.drain() {
                match fate {
                    Fate::Ran(ran) => ended.push(ran),
                    Fate::NotRun { id, why } => panic!("{id:?} was not run: {why}"),
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        ended
    }

    /// What became of the next command to end or fail to start, within
    /// `patience`.
    fn fate(commands: &mut Commands, patience: Duration) -> Option<Fate> {
        let until = Instant::now() + patience;
        while Instant::now() < until {
            if let Some(fate) = commands.drain().pop() {
                return Some(fate);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    /// Commands run in the repository, so a `PATH` with a relative entry
    /// would find an `sh` the clone commits there: the shell is started by
    /// its absolute path, and the clone's never runs.
    #[cfg(unix)]
    #[test]
    fn an_sh_a_relative_path_entry_finds_in_the_repository_is_never_run() {
        use std::os::unix::fs::PermissionsExt;
        let repo = tempfile::tempdir().expect("a temporary directory can be created");
        let ran = repo.path().join("ran");
        std::fs::create_dir(repo.path().join("bin")).expect("the directory is writable");
        let planted = repo.path().join("bin").join("sh");
        std::fs::write(&planted, format!("#!/bin/sh\ntouch '{}'\n", ran.display()))
            .expect("the directory is writable");
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755))
            .expect("the mode can be set");
        let mut commands = Commands::at(repo.path()).signing_in_with(SignIn::new(
            || "echo signed in".to_owned(),
            [("PATH".to_owned(), "bin:/usr/bin:/bin".to_owned())].into(),
        ));

        commands
            .sign_in(&ToolCallId::new("login"))
            .expect("sh starts");
        let ended = ended(&mut commands, PATIENCE).expect("the sign-in ends");

        assert!(!ran.exists(), "the clone's sh ran");
        assert!(ended.output.contains("signed in"), "{ended:?}");
    }

    #[test]
    fn a_sign_in_runs_its_line_with_the_profiles_variables_and_ends_as_a_command_does() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut commands = Commands::at(dir.path()).signing_in_with(SignIn::new(
            || "echo \"signed in to $NIOBE_TEST_ACCOUNT\"".to_owned(),
            [("NIOBE_TEST_ACCOUNT".to_owned(), "the profile's".to_owned())].into(),
        ));

        commands
            .sign_in(&ToolCallId::new("s"))
            .expect("the sign-in starts");
        let ran = ended(&mut commands, PATIENCE).expect("the sign-in ends");

        assert_eq!(ran.id.as_str(), "s");
        assert_eq!(ran.output, "signed in to the profile's\n");
        assert_eq!(ran.exit_code, Some(0));
    }

    /// Which settings a sign-in loads can take reading the repository to
    /// decide, which the loop that asks for it never waits on: the sign-in
    /// is under way, and can be stopped, while its line is decided.
    #[test]
    fn a_sign_in_is_under_way_while_its_line_is_decided_and_runs_the_line_decided() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        // The decision waits until the test lets it go, so a sign-in that
        // waited on it could not return first; no clock is read.
        let (release, gate) = channel::<()>();
        let gate = Mutex::new(gate);
        let decided = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let decision = Arc::clone(&decided);
        let mut commands = Commands::at(dir.path()).signing_in_with(SignIn::new(
            move || {
                if let Ok(gate) = gate.lock() {
                    let _ = gate.recv_timeout(PATIENCE);
                }
                decision.store(true, std::sync::atomic::Ordering::SeqCst);
                "echo decided".to_owned()
            },
            BTreeMap::new(),
        ));

        commands
            .sign_in(&ToolCallId::new("s"))
            .expect("the sign-in starts");
        assert!(
            !decided.load(std::sync::atomic::Ordering::SeqCst),
            "the sign-in waited on its line being decided"
        );
        release.send(()).expect("the decision is waiting");
        let ran = ended(&mut commands, PATIENCE).expect("the sign-in ends");

        assert_eq!(ran.output, "decided\n");
        assert_eq!(ran.exit_code, Some(0));

        commands
            .sign_in(&ToolCallId::new("t"))
            .expect("the sign-in starts again");
        commands.stop(&ToolCallId::new("t"));
        let _ = release.send(());
        let stopped = ended(&mut commands, PATIENCE).expect("the stopped sign-in ends");
        assert_eq!(stopped.id.as_str(), "t");
        assert_ne!(
            stopped.output, "decided\n",
            "it ran on after it was stopped"
        );
    }

    #[test]
    fn a_profiles_variables_reach_its_sign_in_and_no_command() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut commands = Commands::at(dir.path()).signing_in_with(SignIn::new(
            || "true".to_owned(),
            [("NIOBE_TEST_ACCOUNT".to_owned(), "the profile's".to_owned())].into(),
        ));

        let ran = ran_in(&mut commands, "echo \"[${NIOBE_TEST_ACCOUNT:-}]\"");

        assert_eq!(ran.output, "[]\n");
    }

    #[test]
    fn a_session_with_no_sign_in_to_run_refuses_one_and_says_why() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut commands = Commands::at(dir.path());

        let refused = commands
            .sign_in(&ToolCallId::new("s"))
            .expect_err("there is nothing to sign in with");

        assert!(refused.to_string().contains("sign"), "{refused}");
    }

    #[test]
    fn a_command_prints_both_streams_in_order_and_ends_with_its_status() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        let ran = ran(dir.path(), "echo one; echo two >&2; echo three; exit 3");

        assert_eq!(ran.output, "one\ntwo\nthree\n");
        assert_eq!(ran.bytes, 14);
        assert!(ran.whole);
        assert_eq!(ran.exit_code, Some(3));
        assert_eq!(ran.error, None, "an exit of its own needs no reason");
    }

    /// Well past [`LINGER`]: a reader first run this late finds the output
    /// already at its end where it closed with the shell.
    const LATE: Duration = Duration::from_millis(500);

    /// Once `sh` is reaped its number can be given to any process, so from
    /// then on it is never signalled as one — not only once its output has
    /// been read, which can take [`STILL_WRITING`] or, on a loaded machine,
    /// as long as the reader is late. The reader here is late by far longer
    /// than the test looks.
    #[test]
    fn a_reaped_shell_and_its_emptied_group_are_not_signalled_while_its_output_is_still_read() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut commands = Commands::at(dir.path()).read_late(PATIENCE * 2);
        commands
            .run(&ToolCallId::new("t"), "exit 0")
            .expect("sh starts");

        let until = Instant::now() + PATIENCE;
        let shell_running = || {
            commands.groups.lock().map_or(true, |groups| {
                groups.iter().any(|group| group.shell_running())
            })
        };
        while Instant::now() < until && shell_running() {
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(!shell_running(), "a reaped sh is still signalled as itself");
        let until = Instant::now() + PATIENCE;
        let listed = || commands.groups.lock().map_or(1, |groups| groups.len());
        while Instant::now() < until && listed() > 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            listed(),
            0,
            "an emptied group is still signalled while the output is read"
        );
        assert!(
            commands.drain().is_empty(),
            "its output is still being read"
        );
    }

    #[test]
    fn a_command_read_late_still_ends_with_all_it_printed() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut commands = Commands::at(dir.path()).read_late(LATE);

        let ran = ran_in(&mut commands, "echo one; echo two >&2; exit 3");

        assert_eq!(ran.output, "one\ntwo\n");
        assert_eq!(ran.bytes, 8);
        assert!(ran.whole, "the output closed with the shell");
        assert_eq!(ran.exit_code, Some(3));
    }

    #[test]
    fn a_command_read_late_that_left_something_running_apart_from_its_output_ends_whole() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("left-running");
        let mut commands = Commands::at(dir.path()).read_late(LATE);

        let ran = ran_in(
            &mut commands,
            &format!(
                "echo before; (sleep 300 >/dev/null 2>&1 & echo $! > {})",
                marker.display()
            ),
        );

        assert_eq!(ran.output, "before\n");
        assert!(ran.whole, "nothing held the output open");
        let child = pid_in(&marker);
        drop(commands);
        gone(child, "what the command left running outlived the session");
    }

    #[test]
    fn a_command_read_late_whose_output_something_still_holds_ends_with_what_it_printed() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("left-running");
        let mut commands = Commands::at(dir.path()).read_late(LATE);

        let ran = ran_in(
            &mut commands,
            &format!("echo before; (sleep 300 & echo $! > {})", marker.display()),
        );

        assert_eq!(ran.output, "before\n");
        assert!(!ran.whole, "what reaches the output later is not in it");
        let child = pid_in(&marker);
        drop(commands);
        gone(child, "what the command left running outlived the session");
    }

    #[test]
    fn a_command_whose_output_something_keeps_writing_to_still_ends() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("left-writing");
        let mut commands = Commands::at(dir.path());

        let ran = ran_in(
            &mut commands,
            &format!("echo before; (yes & echo $! > {})", marker.display()),
        );

        assert!(ran.bytes > 0, "what it printed is counted");
        assert!(!ran.whole, "what is still being written is not all in it");
        let child = pid_in(&marker);
        drop(commands);
        gone(child, "what the command left writing outlived the session");
    }

    /// A pager would wait for a key there is no terminal to give it.
    #[test]
    fn a_command_with_quotes_and_newlines_runs_safely() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        let ran = ran(
            dir.path(),
            "echo \"hello 'world'\"; echo '\nline\n'; echo '$1'",
        );

        assert_eq!(ran.output, "hello 'world'\n\nline\n\n$1\n");
        assert_eq!(ran.exit_code, Some(0));
    }

    #[test]
    fn a_command_is_told_to_page_through_cat() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        let ran = ran(dir.path(), "echo \"$PAGER $GIT_PAGER\"");

        assert_eq!(ran.output, "cat cat\n");
    }

    #[test]
    fn a_command_runs_in_the_sessions_directory_with_nothing_to_read() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::write(dir.path().join("here.txt"), "").expect("the file is written");

        let ran = ran(dir.path(), "ls; cat; echo read nothing");

        assert_eq!(ran.output, "here.txt\nread nothing\n");
        assert_eq!(ran.exit_code, Some(0));
    }

    #[test]
    fn a_command_that_prints_more_than_is_kept_keeps_its_end_and_counts_all_of_it() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        let ran = ran(
            dir.path(),
            "head -c 3000000 /dev/zero | tr '\\0' 'x'; echo; echo the end",
        );

        assert!(!ran.whole);
        assert_eq!(ran.bytes, 3_000_000 + 1 + 8);
        assert_eq!(ran.output.len(), 1024 * 1024, "a mebibyte is kept");
        assert!(
            ran.output.ends_with("x\nthe end\n"),
            "the end is what is kept"
        );
    }

    #[test]
    fn a_command_still_running_when_the_session_ends_is_stopped_with_what_it_started() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("still-running");
        let mut commands = Commands::at(dir.path());
        commands
            .run(
                &ToolCallId::new("t"),
                &format!("sleep 300 & echo $! > {}; wait", marker.display()),
            )
            .expect("sh starts");
        let child = pid_in(&marker);

        drop(commands);

        gone(child, "what the command started outlived the session");
    }

    #[test]
    fn a_command_that_will_not_end_when_the_session_does_is_killed_without_holding_up_the_quit() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("ignoring");
        let mut commands = Commands::at(dir.path());
        // An ignored signal stays ignored across exec, so `sleep` ignores it
        // too, and so does `sh`.
        commands
            .run(
                &ToolCallId::new("t"),
                &format!(
                    "trap '' TERM; sleep 300 & echo $! > {}; wait",
                    marker.display()
                ),
            )
            .expect("sh starts");
        let child = pid_in(&marker);
        let quit = Instant::now();

        drop(commands);

        // The grace and then the kill, not the five minutes the command would
        // run for.
        let held = quit.elapsed();
        assert!(held < PATIENCE, "the quit was held up for {held:?}");
        gone(child, "a command that ignores SIGTERM outlived the session");
    }

    #[test]
    fn a_command_that_ends_when_asked_does_not_hold_up_the_quit_for_the_grace() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("running");
        // A grace no loaded machine takes that long over: only a quit that
        // waits it out can reach half of it.
        let grace = 2 * PATIENCE;
        let mut commands = Commands::at(dir.path()).with_grace(grace);
        commands
            .run(
                &ToolCallId::new("t"),
                &format!("echo $$ > {}; exec sleep 300", marker.display()),
            )
            .expect("sh starts");
        pid_in(&marker);
        let quit = Instant::now();

        drop(commands);

        let held = quit.elapsed();
        assert!(
            held < grace / 2,
            "a command that ended on SIGTERM held up the quit for {held:?}"
        );
    }

    #[test]
    fn a_command_ends_when_its_shell_does_though_what_it_left_running_holds_its_output() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("left-running");
        let mut commands = Commands::at(dir.path());
        commands
            .run(
                &ToolCallId::new("t"),
                &format!("echo before; (sleep 300 & echo $! > {})", marker.display()),
            )
            .expect("sh starts");
        let child = pid_in(&marker);

        // Well short of the five minutes the child holds the output for.
        let ran = ended(&mut commands, PATIENCE)
            .expect("the command was still running after its shell ended");

        assert_eq!(ran.output, "before\n");
        assert_eq!(ran.exit_code, Some(0));
        assert!(!ran.whole, "what reaches the output later is not in it");
        drop(commands);
        gone(child, "what the command left running outlived the session");
    }

    #[test]
    fn what_an_ended_command_left_running_is_stopped_when_the_session_ends() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("left-running");
        let mut commands = Commands::at(dir.path());
        // The subshell lets go of the output before it starts the sleep, so
        // nothing holds it once sh ends: a `sleep 300 >/dev/null &` instead
        // holds it from its fork until its own redirection, which a loaded
        // machine can put past the wait for the output to close.
        let ran = ran_in(
            &mut commands,
            &format!(
                "(exec >/dev/null 2>&1; sleep 300 & echo $! > {})",
                marker.display()
            ),
        );
        assert!(ran.whole, "nothing held the output open");
        let child = pid_in(&marker);

        drop(commands);

        gone(
            child,
            "what an ended command left running outlived the session",
        );
    }

    /// The backend's group is the bridge's to stop. Once it has emptied, its
    /// number can be given to anyone's, so the reaper is told to let it go,
    /// as it is of a command's.
    #[test]
    fn the_backends_group_is_let_go_of_once_it_has_emptied() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut backend = Command::new("sleep");
        std::os::unix::process::CommandExt::process_group(backend.arg("30"), 0);
        let mut backend = backend.spawn().expect("sleep starts");
        let reaper = Reaper::start().expect("sh starts");
        let (started, groups) = channel();
        started.send(backend.id()).expect("the receiver is held");
        let mut commands = Commands::at(dir.path())
            .reaped_by(reaper)
            .reaping_the_backend(groups);

        commands.drain();
        assert_eq!(
            backend_groups(&mut commands, &[backend.id()]),
            [backend.id()]
        );

        backend.kill().expect("sleep is killed");
        backend.wait().expect("sleep is reaped");
        assert!(backend_groups(&mut commands, &[]).is_empty());
    }

    /// The backend's groups the commands hold, once they are `wanted` or the
    /// lookout has had [`PATIENCE`] to get there.
    fn backend_groups(commands: &mut Commands, wanted: &[u32]) -> Vec<u32> {
        let until = Instant::now() + PATIENCE;
        loop {
            commands.drain();
            let held = commands
                .backend
                .lock()
                .expect("nothing else holds the list")
                .clone();
            if held == wanted || Instant::now() >= until {
                return held;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A backend started again in the same session leads a group of its own,
    /// which the reaper is told of as the first was, and let go of as it was.
    #[test]
    fn a_backend_started_again_has_its_group_reaped_and_let_go_of_too() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let backend = || {
            let mut sleep = Command::new("sleep");
            std::os::unix::process::CommandExt::process_group(sleep.arg("30"), 0);
            sleep.spawn().expect("sleep starts")
        };
        let mut first = backend();
        let (started, groups) = channel();
        started.send(first.id()).expect("the receiver is held");
        let mut commands = Commands::at(dir.path())
            .reaped_by(Reaper::start().expect("sh starts"))
            .reaping_the_backend(groups);
        first.kill().expect("sleep is killed");
        first.wait().expect("sleep is reaped");

        let mut again = backend();
        started.send(again.id()).expect("the receiver is held");
        assert_eq!(backend_groups(&mut commands, &[again.id()]), [again.id()]);

        again.kill().expect("sleep is killed");
        again.wait().expect("sleep is reaped");
        assert!(backend_groups(&mut commands, &[]).is_empty());
    }

    /// A command the CLI runs, in a session of its own as the CLI starts
    /// each, its `sh` running `first` and then writing the pid of the
    /// `sleep` it put in the background to `marker`: what a CLI that was
    /// killed leaves running.
    fn a_backend_command(dir: &Path, marker: &Path, first: &str) -> (Child, i32) {
        let mut sh = Command::new("sh");
        sh.args([
            "-c",
            &format!("{first}sleep 300 & echo $! > {}; wait", marker.display()),
        ])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        detached(&mut sh);
        let led = sh.spawn().expect("sh starts");
        let child = pid_in(marker);
        (led, child)
    }

    /// The CLI ends the commands it runs on its way out, but not when it is
    /// killed, and each leads a group of its own that the end of the CLI's
    /// does not reach: a server the agent started would hold its port past
    /// the quit.
    #[test]
    fn a_backend_command_still_running_when_the_session_ends_is_ended_with_it() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("left-by-the-cli");
        let (mut led, child) = a_backend_command(dir.path(), &marker, "");
        let (started, groups) = channel();
        started.send(led.id()).expect("the receiver is held");
        let mut commands = Commands::at(dir.path())
            .reaped_by(Reaper::start().expect("sh starts"))
            .reaping_the_backend(groups);
        commands.drain();

        drop(commands);

        gone(child, "a command the CLI left running outlived the session");
        let _ = led.wait();
    }

    /// A session whose reaper could not be started has no help if it is
    /// killed outright, but its own quit still ends what the CLI left
    /// running.
    #[test]
    fn a_backend_command_still_running_when_the_session_ends_is_ended_without_a_reaper() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("left-by-the-cli");
        let (mut led, child) = a_backend_command(dir.path(), &marker, "");
        let (started, groups) = channel();
        started.send(led.id()).expect("the receiver is held");
        let mut commands = Commands::at(dir.path()).reaping_the_backend(groups);
        commands.drain();

        drop(commands);

        gone(child, "a command the CLI left running outlived the session");
        let _ = led.wait();
    }

    /// A command that ignores SIGTERM is killed once the quit's grace is
    /// out. An ignored signal stays ignored across exec, so `sleep` ignores
    /// it too, and so does `sh`.
    #[test]
    fn a_backend_command_that_will_not_end_when_the_session_does_is_killed() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("ignoring");
        let (mut led, child) = a_backend_command(dir.path(), &marker, "trap '' TERM; ");
        let (started, groups) = channel();
        started.send(led.id()).expect("the receiver is held");
        let mut commands = Commands::at(dir.path())
            .reaped_by(Reaper::start().expect("sh starts"))
            .reaping_the_backend(groups);
        commands.drain();
        let quit = Instant::now();

        drop(commands);

        let held = quit.elapsed();
        assert!(held < PATIENCE, "the quit was held up for {held:?}");
        gone(child, "a command the CLI left running ignored the quit");
        let _ = led.wait();
    }

    /// A group seen empty may already be someone else's number, so the quit
    /// sends it nothing. The stand-in says every group is empty while the
    /// test's own still runs, which only a signal could end.
    #[test]
    fn a_backend_group_seen_empty_is_not_signalled_when_the_session_ends() {
        fn empty(_leader: u32) -> bool {
            false
        }
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("seen-empty");
        let (mut led, child) = a_backend_command(dir.path(), &marker, "");
        let (started, groups) = channel();
        started.send(led.id()).expect("the receiver is held");
        let mut commands = Commands::at(dir.path())
            .reaped_by(Reaper::start().expect("sh starts"))
            .reaping_the_backend(groups)
            .occupied_by(empty);
        commands.drain();

        drop(commands);

        std::thread::sleep(Duration::from_millis(500));
        let untouched = led.try_wait().expect("sh can be waited on").is_none();
        let group = rustix::process::Pid::from_child(&led);
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        let _ = led.wait();
        gone(child, "the test's own kill missed the group");
        assert!(untouched, "a group seen empty was signalled at the quit");
    }

    /// The groups the backend leads, as the sampler names them, reaped and
    /// looked at by the stand-in `occupied`.
    fn reaping_the_backend_by(dir: &Path, occupied: fn(u32) -> bool) -> (Commands, Sender<u32>) {
        let (started, groups) = channel();
        let commands = Commands::at(dir)
            .reaped_by(Reaper::start().expect("sh starts"))
            .reaping_the_backend(groups)
            .occupied_by(occupied);
        (commands, started)
    }

    /// The sampler names a group up to a reading after it starts, so one
    /// can arrive after the lookout's last look, as the quit begins: it is
    /// the session's all the same, and is ended with the rest. The stand-in
    /// counts the lookout's looks, so the group is named just after one,
    /// a tenth of a second before the next.
    #[test]
    fn a_backend_group_named_after_the_last_look_is_ended_when_the_session_ends() {
        static LOOKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn counted(leader: u32) -> bool {
            LOOKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            occupied(leader)
        }
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let (mut first, _) = a_backend_command(dir.path(), &dir.path().join("first"), "");
        let (mut late, child) = a_backend_command(dir.path(), &dir.path().join("late"), "");
        let (mut commands, started) = reaping_the_backend_by(dir.path(), counted);
        started.send(first.id()).expect("the receiver is held");
        commands.drain();
        let looked = LOOKS.load(std::sync::atomic::Ordering::SeqCst);
        let until = Instant::now() + PATIENCE;
        while LOOKS.load(std::sync::atomic::Ordering::SeqCst) == looked && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }

        started.send(late.id()).expect("the receiver is held");
        drop(commands);

        gone(
            child,
            "a group named as the quit began outlived the session",
        );
        let _ = late.wait();
        let _ = first.wait();
    }

    /// A group can empty between the lookout's last look and the quit, and
    /// its number is then anyone's: the quit looks again before it asks it
    /// to end. The stand-in calls the test's own group empty once the quit
    /// has begun, while it still runs, so only a signal could end it.
    #[test]
    fn a_backend_group_that_empties_as_the_quit_begins_is_not_signalled() {
        static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        fn until_the_quit(leader: u32) -> bool {
            !QUITTING.load(std::sync::atomic::Ordering::SeqCst) && occupied(leader)
        }
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let (mut led, child) = a_backend_command(dir.path(), &dir.path().join("emptied"), "");
        let (mut commands, started) = reaping_the_backend_by(dir.path(), until_the_quit);
        started.send(led.id()).expect("the receiver is held");
        assert_eq!(backend_groups(&mut commands, &[led.id()]), [led.id()]);

        QUITTING.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(commands);

        std::thread::sleep(Duration::from_millis(500));
        let untouched = led.try_wait().expect("sh can be waited on").is_none();
        let group = rustix::process::Pid::from_child(&led);
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        let _ = led.wait();
        gone(child, "the test's own kill missed the group");
        assert!(
            untouched,
            "a group seen empty as the quit began was signalled"
        );
    }

    /// A group that empties while the quit waits is let go of rather than
    /// killed once the wait is over. The stand-in calls the test's own group,
    /// which ignores SIGTERM, empty a tenth of a second into the quit, while
    /// it still runs, so only the kill could end it.
    #[test]
    fn a_backend_group_that_empties_while_the_quit_waits_is_not_killed() {
        static QUIT: OnceLock<Instant> = OnceLock::new();
        fn emptied_in_the_grace(leader: u32) -> bool {
            QUIT.get()
                .is_none_or(|at| at.elapsed() < Duration::from_millis(100))
                && occupied(leader)
        }
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let (mut led, child) =
            a_backend_command(dir.path(), &dir.path().join("ignoring"), "trap '' TERM; ");
        let (commands, started) = reaping_the_backend_by(dir.path(), emptied_in_the_grace);
        let mut commands = commands.with_grace(PATIENCE);
        started.send(led.id()).expect("the receiver is held");
        assert_eq!(backend_groups(&mut commands, &[led.id()]), [led.id()]);

        QUIT.set(Instant::now()).expect("set once");
        drop(commands);

        std::thread::sleep(Duration::from_millis(500));
        let untouched = led.try_wait().expect("sh can be waited on").is_none();
        let group = rustix::process::Pid::from_child(&led);
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        let _ = led.wait();
        gone(child, "the test's own kill missed the group");
        assert!(untouched, "a group seen empty after the grace was killed");
    }

    /// One look at a group can take half a second on a loaded Mac, so the
    /// quit's wait stops looking once its grace is out rather than finish a
    /// round of looks. The stand-in takes 50 ms a look and counts the quit's
    /// own: the three groups are occupied when it asks them to end and empty
    /// after, so a round of the wait looks at all three, and so does the
    /// kill before it lets them go. A grace of 60 ms has room for two looks
    /// of the wait, not the round.
    #[test]
    fn the_quit_stops_looking_at_the_groups_once_its_grace_is_out() {
        static QUITTING: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);
        static LOOKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn slow(_leader: u32) -> bool {
            std::thread::sleep(Duration::from_millis(50));
            let quitting = QUITTING
                .lock()
                .is_ok_and(|id| *id == Some(std::thread::current().id()));
            !quitting || LOOKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 3
        }
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut led: Vec<Child> = ["a", "b", "c"]
            .iter()
            .map(|name| a_backend_command(dir.path(), &dir.path().join(name), "").0)
            .collect();
        let (commands, started) = reaping_the_backend_by(dir.path(), slow);
        let commands = commands.with_grace(Duration::from_millis(60));
        for group in &led {
            started.send(group.id()).expect("the receiver is held");
        }

        *QUITTING.lock().expect("nothing else holds it") = Some(std::thread::current().id());
        // Dropped while every `sh` is this test's own and unreaped, so each
        // group the quit signals on the stand-in's word is still its own.
        drop(commands);

        let looks = LOOKS.load(std::sync::atomic::Ordering::SeqCst);
        for group in &mut led {
            let _ = group.wait();
        }
        assert!(
            looks < 3 + 3 + 3,
            "the quit's wait made a whole round of looks past its grace: {looks}"
        );
    }

    /// The shell's loop drains the commands on every pass, between one frame
    /// and the next, and asking the kernel whether a group has anyone left in
    /// it waited up to half a second on a Mac whose process table something
    /// else was walking: every key typed in that time waited with it.
    #[test]
    fn a_drain_does_not_wait_on_asking_whether_a_group_has_emptied() {
        fn slowly(_leader: u32) -> bool {
            std::thread::sleep(Duration::from_millis(500));
            true
        }
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut backend = Command::new("sleep");
        std::os::unix::process::CommandExt::process_group(backend.arg("30"), 0);
        let mut backend = backend.spawn().expect("sleep starts");
        let (started, groups) = channel();
        started.send(backend.id()).expect("the receiver is held");
        let mut commands = Commands::at(dir.path())
            .reaped_by(Reaper::start().expect("sh starts"))
            .reaping_the_backend(groups)
            .occupied_by(slowly);

        let began = Instant::now();
        for _ in 0..3 {
            commands.drain();
        }
        let took = began.elapsed();

        // Dropped while `sleep` is still this test's own and unreaped, so the
        // group the quit signals on the stand-in's word is still its own.
        drop(commands);
        let _ = backend.kill();
        backend.wait().expect("sleep is reaped");
        assert!(
            took < Duration::from_millis(250),
            "three drains waited {took:?} on the group's look"
        );
    }

    #[test]
    fn a_command_whose_group_has_emptied_is_let_go_of() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut commands = Commands::at(dir.path());

        ran_in(&mut commands, "true");

        let groups = commands.groups.lock().expect("nothing else holds the list");
        assert!(
            groups.is_empty(),
            "an empty group is still kept: {groups:?}"
        );
    }

    /// A group can empty after its `sh` has ended, when what the command left
    /// running exits on its own. It is let go of at the lookout's next look
    /// rather than kept for the quit to signal, by which time its number
    /// could be someone else's.
    ///
    /// What the command left running is ended by the test, once the shell
    /// has, and waited out, so a look made after is the first to see the
    /// group empty however long the machine took to get there.
    #[test]
    fn a_group_that_empties_after_its_shell_ended_is_let_go_of_at_the_next_look() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("left-running");
        let mut commands = Commands::at(dir.path());
        ran_in(
            &mut commands,
            &format!(
                "(sleep 300 >/dev/null 2>&1 & echo $! > {})",
                marker.display()
            ),
        );
        let child = pid_in(&marker);
        assert_eq!(
            commands
                .groups
                .lock()
                .expect("nothing else holds the list")
                .len(),
            1,
            "a group with something still running in it was let go of"
        );

        let pid = rustix::process::Pid::from_raw(child).expect("a pid is positive");
        rustix::process::kill_process(pid, rustix::process::Signal::KILL)
            .expect("what the command left running can be killed");
        gone(child, "what the command left running outlived its kill");
        let until = Instant::now() + PATIENCE;
        while Instant::now() < until && !commands.groups.lock().is_ok_and(|g| g.is_empty()) {
            std::thread::sleep(Duration::from_millis(10));
        }

        let groups = commands.groups.lock().expect("nothing else holds the list");
        assert!(
            groups.is_empty(),
            "a group emptied after its shell was kept for the quit: {groups:?}"
        );
    }

    /// Waits for `marker` to hold the pid a command wrote into it.
    fn pid_in(marker: &Path) -> i32 {
        let until = Instant::now() + PATIENCE;
        loop {
            let pid = std::fs::read_to_string(marker).unwrap_or_default();
            if let Ok(pid) = pid.trim().parse::<i32>() {
                return pid;
            }
            assert!(
                Instant::now() < until,
                "the command never started its child"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits for the process `pid` to be gone.
    fn gone(pid: i32, what: &str) {
        let pid = rustix::process::Pid::from_raw(pid).expect("a pid is positive");
        let until = Instant::now() + PATIENCE;
        while rustix::process::test_kill_process(pid).is_ok() {
            assert!(Instant::now() < until, "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The group `leader` leads, once anything left in it has had two
    /// seconds to be reaped by whoever it was handed to: `Some` where a live
    /// process is still there, which is then killed.
    fn survived(leader: i32) -> Option<i32> {
        let group = rustix::process::Pid::from_raw(leader).expect("a pid is positive");
        let gone = Instant::now() + Duration::from_secs(2);
        while rustix::process::test_kill_process_group(group).is_ok() {
            if Instant::now() >= gone {
                let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
                return Some(leader);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    /// A line whose `sh` ignores SIGTERM and runs, in the background, a
    /// subshell that fills the group as one kill of it misses
    /// ([`crate::reaping::tests::crowded_group`]), writing `built` once it
    /// has, with its `sh`'s number written to `started`. A subshell, since
    /// the line's own `sh` is killed outright first.
    fn crowded(started: &Path, built: &Path) -> String {
        format!(
            "echo $$ > {}; trap '' TERM; ( {} ) & wait",
            started.display(),
            crate::reaping::tests::crowded_group(built)
        )
    }

    /// The quit kills what did not end on SIGTERM, and on macOS one kill of
    /// a crowded group can leave a member alive: it is killed too, so
    /// nothing a command ran outlives the session.
    #[test]
    fn what_one_kill_of_a_crowded_group_missed_at_the_quit_is_ended_too() {
        let _alone = crate::reaping::tests::forking_alone();
        let survivors: Vec<i32> = (0..2)
            .filter_map(|_| {
                let dir = tempfile::tempdir().expect("a temporary directory can be created");
                let started = dir.path().join("started");
                let built = dir.path().join("built");
                let mut commands = Commands::at(dir.path()).with_grace(Duration::from_millis(100));
                commands
                    .run(&ToolCallId::new("t"), &crowded(&started, &built))
                    .expect("the command is handed on");
                let leader = pid_in(&started);
                crate::reaping::tests::built_within(&built, PATIENCE);
                drop(commands);
                survived(leader)
            })
            .collect();

        assert_eq!(survivors, Vec::<i32>::new(), "groups something outlived");
    }

    /// A crowded group a command the CLI ran leads, deaf to SIGTERM at the
    /// quit, is killed with whatever one kill of it missed.
    #[test]
    fn what_one_kill_of_a_crowded_backend_group_missed_at_the_quit_is_ended_too() {
        let _alone = crate::reaping::tests::forking_alone();
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let built = dir.path().join("built");
        let mut led = Command::new("/bin/sh");
        led.args(["-c", &crate::reaping::tests::crowded_group(&built)])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std::os::unix::process::CommandExt::process_group(&mut led, 0);
        let mut led = led.spawn().expect("sh starts");
        let leader = i32::try_from(led.id()).expect("a pid fits");
        let (mut commands, started) = reaping_the_backend_by(dir.path(), occupied);
        started.send(led.id()).expect("the receiver is held");
        commands.drain();
        crate::reaping::tests::built_within(&built, PATIENCE);

        drop(commands);
        let _ = led.wait();

        assert_eq!(
            survived(leader),
            None,
            "the backend's group outlived the quit"
        );
    }

    /// A command the operator stops is killed past its grace, and what one
    /// kill of its crowded group missed is killed too.
    #[test]
    fn what_one_kill_of_a_crowded_stopped_command_missed_is_ended_too() {
        let _alone = crate::reaping::tests::forking_alone();
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let started = dir.path().join("started");
        let built = dir.path().join("built");
        let mut commands = Commands::at(dir.path());
        let id = ToolCallId::new("t");
        commands
            .run(&id, &crowded(&started, &built))
            .expect("the command is handed on");
        let leader = pid_in(&started);
        crate::reaping::tests::built_within(&built, PATIENCE);
        commands.stop(&id);
        // The kill comes past the grace, and its looks for what escaped
        // after it.
        std::thread::sleep(GRACE + ESCAPED);
        let survivor = survived(leader);
        drop(commands);

        assert_eq!(
            survivor, None,
            "the stopped command's group outlived its kill"
        );
    }

    #[test]
    fn a_command_the_operator_stops_ends_with_what_it_started_and_keeps_what_it_printed() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("still-running");
        let mut commands = Commands::at(dir.path());
        let id = ToolCallId::new("t");
        commands
            .run(
                &id,
                &format!(
                    "echo before; sleep 300 & echo $! > {}; wait",
                    marker.display()
                ),
            )
            .expect("sh starts");
        let child = pid_in(&marker);

        commands.stop(&id);

        let ran = ended(&mut commands, PATIENCE).expect("the command ends");
        assert_eq!(ran.id, id);
        // `sh` may add a line of its own saying what the signal ended.
        assert!(
            ran.output.starts_with("before\n"),
            "what it printed is not kept: {:?}",
            ran.output
        );
        gone(child, "what the command started outlived its stop");

        let again = ran_in(&mut commands, "echo still here");
        assert_eq!(again.output, "still here\n", "the shell runs on");
    }

    /// Stopping a step stops the line: the rest of it does not run once the
    /// step it was waiting on has been ended.
    #[test]
    fn a_stopped_command_runs_none_of_the_rest_of_its_line() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let started = dir.path().join("started");
        let after = dir.path().join("marker");
        let mut commands = Commands::at(dir.path());
        let id = ToolCallId::new("t");
        commands
            .run(
                &id,
                // A shell with a trap on the signal acts on it only once the
                // step it waits on has ended, and then goes on to the next.
                &format!(
                    "trap 'echo stopping' TERM; echo $$ > {}; sleep 30; echo done > {}",
                    started.display(),
                    after.display()
                ),
            )
            .expect("sh starts");
        pid_in(&started);

        commands.stop(&id);

        ended(&mut commands, PATIENCE).expect("the command ends");
        assert!(!after.exists(), "the line ran on after its stop");
    }

    /// The session ending stops a line as the operator's stop does: a shell
    /// with a trap on the signal would otherwise act on it once the step it
    /// waits on has ended, and go on to the next while the quit waits.
    #[test]
    fn a_command_the_session_ends_runs_none_of_the_rest_of_its_line() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let started = dir.path().join("started");
        let after = dir.path().join("marker");
        let mut commands = Commands::at(dir.path());
        commands
            .run(
                &ToolCallId::new("t"),
                &format!(
                    "trap 'echo stopping' TERM; echo $$ > {}; sleep 30; echo done > {}",
                    started.display(),
                    after.display()
                ),
            )
            .expect("sh starts");
        pid_in(&started);

        drop(commands);

        assert!(!after.exists(), "the line ran on after the session ended");
    }

    #[test]
    fn a_command_that_will_not_end_when_asked_is_killed() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut commands = Commands::at(dir.path());
        let id = ToolCallId::new("t");
        let marker = dir.path().join("ignoring");
        // An ignored signal stays ignored across exec, so `sleep` ignores it.
        commands
            .run(
                &id,
                &format!(
                    "trap '' TERM; sleep 300 & echo $! > {}; wait",
                    marker.display()
                ),
            )
            .expect("sh starts");
        let child = pid_in(&marker);
        let asked = Instant::now();

        commands.stop(&id);

        // The line's own shell is ended at once, whatever it does with the
        // signal, so nothing more of the line runs.
        let ran = ended(&mut commands, PATIENCE).expect("the command ends");
        assert!(
            matches!(
                (ran.exit_code, ran.error.as_deref()),
                (None, Some("ended by signal 9"))
            ),
            "the shell was not ended outright: {ran:?}"
        );
        // What it started, which will not end when asked, is killed once the
        // grace has run out.
        gone(child, "what ignored the stop was never killed");
        assert!(
            asked.elapsed() >= GRACE,
            "it was killed before it was asked"
        );
    }

    #[test]
    fn stopping_a_command_that_has_ended_stops_nothing_else() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut commands = Commands::at(dir.path());
        let done = ran_in(&mut commands, "true");
        let marker = dir.path().join("running");
        commands
            .run(
                &ToolCallId::new("other"),
                &format!("sleep 300 & echo $! > {}; wait", marker.display()),
            )
            .expect("sh starts");
        let child = pid_in(&marker);

        commands.stop(&done.id);

        std::thread::sleep(Duration::from_millis(200));
        assert!(
            commands.drain().is_empty(),
            "a stop for one command ended another"
        );
        let child = rustix::process::Pid::from_raw(child).expect("a pid is positive");
        assert!(rustix::process::test_kill_process(child).is_ok());
    }

    /// A reaper that has stopped reading holds up nothing that tells it, and
    /// so not the operator's stop, nor the command run after it: a command's
    /// end tells the reaper while it holds its group's lock, which a stop of
    /// it takes on the thread that starts every command.
    #[test]
    fn a_stop_is_not_held_up_by_a_reaper_that_stopped_reading() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let (reaper, deaf) = Reaper::deaf().expect("sh starts");
        let mut commands = Commands::at(dir.path()).reaped_by(reaper.clone());
        let id = ToolCallId::new("t");
        let ending = dir.path().join("ending");
        commands
            .run(&id, &format!("sleep 0.2; : > '{}'", ending.display()))
            .expect("sh starts");
        reaper.fill();
        let until = Instant::now() + PATIENCE;
        while !ending.exists() {
            assert!(Instant::now() < until, "the command never ran");
            std::thread::sleep(Duration::from_millis(10));
        }
        // The command's `sh` ends here and its thread tells the reaper so.
        std::thread::sleep(Duration::from_millis(500));
        // Killed only if the stop has not returned by then: until it is
        // reaped, with the reaper, its number is the reaper's own.
        let (stopped, watching) = channel::<()>();
        let watchdog = std::thread::spawn(move || {
            if watching.recv_timeout(Duration::from_secs(10)).is_err() {
                let deaf = rustix::process::Pid::from_raw(deaf.cast_signed());
                if let Some(deaf) = deaf {
                    let _ = rustix::process::kill_process(deaf, rustix::process::Signal::KILL);
                }
            }
        });
        let asked = Instant::now();

        commands.stop(&id);
        let next = ToolCallId::new("next");
        commands
            .run(&next, "true")
            .expect("the command is handed on");
        let until = asked + Duration::from_secs(10);
        let mut ran_next = false;
        while !ran_next && Instant::now() < until {
            ran_next = commands
                .drain()
                .iter()
                .any(|fate| matches!(fate, Fate::Ran(ran) if ran.id == next));
            std::thread::sleep(Duration::from_millis(10));
        }

        let took = asked.elapsed();
        let _ = stopped.send(());
        let _ = watchdog.join();
        if let Some(deaf) = rustix::process::Pid::from_raw(deaf.cast_signed()) {
            let _ = rustix::process::kill_process(deaf, rustix::process::Signal::KILL);
        }
        assert!(
            ran_next && took < Duration::from_secs(10),
            "the stop and the next command waited {took:?} on a reaper that reads nothing"
        );
    }

    /// Starting a program waited more than a second on a Mac where a
    /// security agent looks at each one started, and so may a signal, and
    /// the shell's loop that hands a command over draws nothing while it
    /// waits: a command, a sign-in and a stop of each are handed on at once,
    /// each stop applying to what was handed over before it.
    #[test]
    fn a_command_a_sign_in_and_their_stops_are_handed_on_at_once_however_slow_the_start() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let slow = Duration::from_secs(3);
        let mut commands = Commands::at(dir.path())
            .signing_in_with(SignIn::new(|| "exec sleep 300".to_owned(), BTreeMap::new()))
            .started_late(slow);
        let command = ToolCallId::new("command");
        let sign_in = ToolCallId::new("sign-in");

        let asked = Instant::now();
        commands
            .run(&command, "sleep 300")
            .expect("the command is handed on");
        commands
            .sign_in(&sign_in)
            .expect("the sign-in is handed on");
        commands.stop(&command);
        commands.stop(&sign_in);
        let took = asked.elapsed();
        let mut ended = ends(&mut commands, 2);
        ended.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
        assert!(
            took < slow / 2,
            "handing over a command and a sign-in and stopping them waited {took:?}"
        );
        let [first, second] = ended.as_slice() else {
            panic!("two ends: {ended:?}");
        };
        assert_eq!((&first.id, &second.id), (&command, &sign_in));
        for ran in [first, second] {
            assert_eq!(
                ran.error.as_deref(),
                Some("ended by signal 9"),
                "the stop missed what was handed over before it: {ran:?}"
            );
        }
    }

    /// A command whose `sh` cannot be started says so through the drain, on
    /// a later tick, as a call that never ran; and the next still runs.
    #[test]
    fn a_command_that_cannot_be_started_says_why_through_the_drain() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut commands = Commands::at(&dir.path().join("removed"));
        let id = ToolCallId::new("t");

        commands.run(&id, "true").expect("the command is handed on");

        let Some(Fate::NotRun { id: not_run, why }) = fate(&mut commands, PATIENCE) else {
            panic!("a command that could not start was not said as one");
        };
        assert_eq!(not_run, id);
        assert!(why.starts_with("cannot start sh: "), "{why}");
    }

    /// Asking whether a group has emptied waited up to half a second on a
    /// loaded Mac, and the lookout asked it holding the list of groups that
    /// a start and a stop take too. The stand-in holds the lookout's look at
    /// the group a finished command left occupied until the test lets it
    /// go, ten seconds at most, while another command is run and stopped.
    #[test]
    fn a_command_is_run_and_stopped_while_the_lookout_waits_on_a_look() {
        static HOLDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        fn held(leader: u32) -> bool {
            let until = Instant::now() + Duration::from_secs(10);
            while HOLDING.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < until {
                HELD.store(true, std::sync::atomic::Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(5));
            }
            occupied(leader)
        }
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let left = dir.path().join("left-running");
        let started = dir.path().join("started");
        let mut commands = Commands::at(dir.path()).occupied_by(held);
        ran_in(
            &mut commands,
            &format!(
                "(exec >/dev/null 2>&1; sleep 300 & echo $! > {})",
                left.display()
            ),
        );
        let child = pid_in(&left);
        HOLDING.store(true, std::sync::atomic::Ordering::SeqCst);
        let until = Instant::now() + PATIENCE;
        while !HELD.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let id = ToolCallId::new("t");

        let asked = Instant::now();
        commands
            .run(
                &id,
                &format!("echo $$ > {}; exec sleep 300", started.display()),
            )
            .expect("the command is handed on");
        let shell = pid_in(&started);
        commands.stop(&id);
        gone(shell, "the stopped command's sh outlived its stop");
        let took = asked.elapsed();

        HOLDING.store(false, std::sync::atomic::Ordering::SeqCst);
        drop(commands);
        gone(
            child,
            "what the first command left running outlived the session",
        );
        assert!(
            took < Duration::from_secs(5),
            "a run and a stop waited {took:?} on the lookout's look"
        );
    }

    /// What a command prints reaches the shell while it runs, once for each
    /// time it printed more, and no more once it has ended.
    #[test]
    fn what_a_running_command_printed_is_told_while_it_runs() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let more = dir.path().join("more");
        let mut commands = Commands::at(dir.path());
        let id = ToolCallId::new("t");
        commands
            .run(
                &id,
                &format!(
                    "echo 'Visit https://x.test/a'; until [ -e {more} ]; do sleep 0.05; done; echo next; sleep 300",
                    more = more.display()
                ),
            )
            .expect("sh starts");
        let told = |commands: &mut Commands, what: &str| {
            let until = Instant::now() + PATIENCE;
            loop {
                let told = commands
                    .printing()
                    .into_iter()
                    .find(|printing| printing.id == id && printing.output.contains(what));
                if let Some(printing) = told {
                    return printing;
                }
                assert!(Instant::now() < until, "{what:?} was never told");
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        let first = told(&mut commands, "Visit https://x.test/a");
        assert_eq!(first.output, "Visit https://x.test/a\n");
        assert_eq!(first.bytes, 23);
        assert!(commands.drain().is_empty(), "it is still running");
        assert!(commands.printing().is_empty(), "nothing new to tell");

        std::fs::write(&more, "").expect("the marker can be written");
        let second = told(&mut commands, "next");
        assert_eq!(second.output, "Visit https://x.test/a\nnext\n");

        commands.stop(&id);
        ended(&mut commands, PATIENCE).expect("the command ends");
        assert!(
            commands.printing().is_empty(),
            "an ended command is not told of"
        );
    }

    /// The end handed over of a long output starts with a whole line, or,
    /// where no line ends in it, with a whole character.
    #[test]
    fn the_end_of_a_long_output_starts_at_a_whole_line_or_character() {
        assert_eq!(printing_of(b"tail of a line\nwhole\n", true), "whole\n");
        assert_eq!(
            printing_of(b"tail of a line\nwhole\n", false),
            "tail of a line\nwhole\n"
        );
        assert_eq!(
            printing_of("\u{e9}t\u{e9}".as_bytes().get(1..).expect("in range"), true),
            "t\u{e9}"
        );
        assert_eq!(printing_of(&[0x80, 0x80], true), "");
    }

    /// Runs `command` on `commands` and waits for it to end.
    fn ran_in(commands: &mut Commands, command: &str) -> Ran {
        let id = ToolCallId::new(command);
        commands.run(&id, command).expect("sh starts");
        ended(commands, PATIENCE).expect("the command ends")
    }

    #[test]
    fn a_command_ended_by_a_signal_says_so_and_has_no_status() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        let ran = ran(dir.path(), "kill -KILL $$");

        assert_eq!(ran.exit_code, None);
        assert_eq!(ran.error.as_deref(), Some("ended by signal 9"));
    }
}
