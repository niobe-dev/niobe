// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Logos, driven as `logos serve`: each answer the operator gives a question
//! the agent put to them is handed to it as a decision the operator made, and
//! each commit made in the session as the session's.
//!
//! The session's events are heard as they are kept ([`Telling`]), so the
//! shell names no process; the question a call asked is remembered from its
//! permission request, so that the answers on offer and not chosen are
//! recorded as turned down. `logos serve` is started once there is something
//! to tell it, on a thread of its own that owns it, since starting a program
//! or waiting on one can hold a thread for a second where a security agent
//! looks at each, and the loop never waits on that thread. It runs at the
//! head of a process group of its own that the session's reaper is told of.
//!
//! Only where the repository keeps Logos' records — a `.logos/records`
//! directory, which `logos init` lays out, reached through no link — is
//! anything told: `logos serve` writes a decision there, and one written into
//! a repository that never asked for it would be an untracked file nobody
//! chose. Where it does and `logos` is not installed, that is said once.
//!
//! A decision the agent records itself goes through Logos' MCP server, which
//! the `claude` CLI runs and Niobe does not speak to. Where `logos` is
//! installed, Niobe keeps a file for that server instead ([`SessionFile`]),
//! named to it by [`SESSION_FILE_VAR`] in the CLI's environment, which the
//! servers it starts inherit: who the agent deciding is — Niobe's session and
//! the model its turns report — and whether the session asks for decisions at
//! all. It is in the session's own directory under the system's temporary
//! directory, kept again by the thread that owns `logos serve` whenever either
//! moves, never on the loop's thread.
//!
//! Each commit that appears on the branch while the session runs is told to
//! `logos serve` as made in the session ([`Commits`]), from the reads of the
//! repository the Changes pane is drawn from, so that Logos can count code
//! changes by the session that made them.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use niobe_core::event::Event;
use niobe_core::{Action, Answered, Question, ToolCallId};
use niobe_tui::app::{Repo, ShownChange, ShownCommit, WorkingFile};
use niobe_tui::watch::Watch;
use niobe_tui::{Journal, JournalError};

use crate::reaper::Reaper;
use crate::reaping;

/// How long `logos serve` has to answer one request before it is taken to
/// hang and is stopped. A decision with no part named is placed by the
/// change in the working tree, which `git` is asked for; seconds on a large
/// repository, never this long.
const DEADLINE: Duration = Duration::from_secs(30);

/// The longest answer line read from `logos serve`. Its answers to `decide`
/// are a few hundred bytes; a longer line is not one of them.
const ANSWER_BYTES: u64 = 1 << 20;

/// The most of anything Logos said that a notice carries, in characters.
const SAID_CHARS: usize = 1_000;

/// The most of the decision's own words handed to Logos, in characters: a
/// question the agent wrote can be megabytes, and `logos serve` refuses a
/// request line past a mebibyte.
const WHAT_CHARS: usize = 4_000;

/// The most of the operator's notes on an answer handed on as its reason.
const WHY_CHARS: usize = 4_000;

/// The most of each answer turned down handed on, in characters, and the
/// most answers turned down handed on.
const TURNED_DOWN_CHARS: usize = 500;
const TURNED_DOWN: usize = 16;

/// The most calls whose questions are remembered while they wait on the
/// operator: a backend that asked and never said what became of it cannot
/// grow the map past this.
const ASKED_HELD: usize = 64;

/// What is said where the repository keeps Logos' records and `logos` is not
/// installed.
const ABSENT: &str = "This repository keeps its decisions with Logos, but `logos` is not \
     installed on PATH, so neither the operator's answers to the agent's questions nor the \
     session's commits are recorded with it. Logos is installed from \
     https://github.com/niobe-dev/logos.";

/// The variable that names, to Logos' MCP server, the file Niobe keeps for it.
pub(crate) const SESSION_FILE_VAR: &str = "LOGOS_SESSION_FILE";

/// That file's name in the session's own directory.
const SESSION_FILE: &str = "logos-session.json";

/// The most of a model's name the file carries, in characters: a CLI's report
/// is what it is, and Logos refuses a name that is no id of a model anyway.
const MODEL_CHARS: usize = 256;

/// Who the agent deciding in a session is, as Logos' MCP server reads it from
/// the file Niobe keeps for it, and whether the session asks for decisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Who {
    /// The store's id of the session, once it has recorded one; a cleared
    /// conversation is a session of its own.
    session: Option<String>,
    /// The model the session's turns last reported running on.
    model: Option<String>,
    /// Whether the session asks the agent to state its decisions: where it
    /// does not, Logos' instructions ask for none either.
    decisions: bool,
}

impl Who {
    /// The file's text: `{"session":"niobe:7","model":"…","decisions":true}`,
    /// a part not known yet `null`.
    fn json(&self) -> String {
        serde_json::json!({
            "session": self.session.as_deref().map(named),
            "model": self.model,
            "decisions": self.decisions,
        })
        .to_string()
    }
}

/// A session as Logos is told it: the store's id after `niobe:`, so that a
/// session of another harness is never read as one of Niobe's.
fn named(session: &str) -> String {
    format!("niobe:{session}")
}

/// The file Niobe keeps for Logos' MCP server, and what it first said.
#[derive(Debug, Clone)]
pub(crate) struct SessionFile {
    path: PathBuf,
    first: Who,
}

impl SessionFile {
    /// Where it is, which the CLI is handed in [`SESSION_FILE_VAR`].
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// The file kept for Logos' MCP server in the session's own directory of
/// `launch`, written before any CLI starts, saying whether the session asks
/// for `decisions`; `None` where `logos` is not installed, so no server can
/// be Logos, or the file cannot be written, where Logos records the agent's
/// decisions with who made them unknown, as it does outside Niobe.
pub(crate) fn session_file(
    launch: &crate::settings::Launch,
    decisions: bool,
) -> Option<SessionFile> {
    crate::program::found("logos")?;
    session_file_in(launch.copies.dir(), decisions)
}

fn session_file_in(dir: &Path, decisions: bool) -> Option<SessionFile> {
    let first = Who {
        session: None,
        model: None,
        decisions,
    };
    let path = dir.join(SESSION_FILE);
    crate::settings::write_private(&path, first.json().as_bytes()).ok()?;
    Some(SessionFile { path, first })
}

/// What the thread that owns `logos serve` is handed.
#[derive(Debug)]
enum Told {
    /// A decision the operator made, to record.
    Decision(Decision),
    /// Who the agent deciding is now, to keep in the session file.
    Who(Who),
    /// The session as Logos is told it, now that the store has named it or
    /// named another.
    Session(String),
    /// A commit that appeared in the session, by its full name: told to
    /// Logos as made in the session last named before it.
    Commit(String),
}

/// A decision the operator made by answering one of the agent's questions,
/// as `logos serve decide` takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decision {
    /// What was decided: the question and the answer.
    what: String,
    /// The notes the operator added to the answer, where they added any.
    why: Option<String>,
    /// The answers on offer that were not chosen.
    turned_down: Vec<String>,
}

/// The decisions the operator made by answering `answers`, one an answered
/// question, the answers on offer and not chosen taken from `asked`, the
/// questions the call put, where it is known.
pub(crate) fn decisions(asked: Option<&[Question]>, answers: &[Answered]) -> Vec<Decision> {
    answers
        .iter()
        .filter(|answered| !answered.answer.trim().is_empty())
        .map(|answered| {
            let question = asked.and_then(|asked| {
                asked
                    .iter()
                    .find(|question| question.text == answered.question)
            });
            Decision {
                what: cut(&worded(&answered.question, &answered.answer), WHAT_CHARS),
                why: answered
                    .notes
                    .as_deref()
                    .map(str::trim)
                    .filter(|notes| !notes.is_empty())
                    .map(|notes| cut(notes, WHY_CHARS)),
                turned_down: question
                    .map(|question| turned_down(question, &answered.answer))
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// The question and its answer as one sentence: `Which key? F4`, or `Key:
/// F4` where the question ends in neither a question mark nor a colon.
fn worded(question: &str, answer: &str) -> String {
    let question = question.trim();
    let answer = answer.trim();
    if question.ends_with(['?', ':']) {
        format!("{question} {answer}")
    } else {
        format!("{question}: {answer}")
    }
}

/// The labels of `question`'s answers that `answer` did not choose: one label,
/// or, where several may be chosen, several joined by `, `; words of the
/// operator's own choose none.
fn turned_down(question: &Question, answer: &str) -> Vec<String> {
    let answer = answer.trim();
    let chosen = |label: &str| {
        answer == label || (question.multiple && answer.split(", ").any(|part| part == label))
    };
    question
        .options
        .iter()
        .map(|choice| choice.label.trim())
        .filter(|label| !label.is_empty() && !chosen(label))
        .take(TURNED_DOWN)
        .map(|label| cut(label, TURNED_DOWN_CHARS))
        .collect()
}

/// `text` held to `chars` characters, with an ellipsis where it was cut.
fn cut(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// What hears the session's events and tells Logos the decisions in them.
#[derive(Debug)]
pub(crate) struct Teller {
    /// The questions each call waiting on the operator put, by its id.
    asked: HashMap<ToolCallId, Vec<Question>>,
    /// Who the agent deciding is, as the session file last said; `None`
    /// where no file is kept.
    who: Option<Who>,
    /// The store's id of the session, once it has recorded one.
    session: Option<String>,
    /// The thread that owns `logos serve`; `None` where none could be started,
    /// and nothing is told.
    to: Option<Sender<Told>>,
}

impl Teller {
    /// Hears `event`, kept in the session: a call's questions are
    /// remembered, and the operator's answers to them are told to Logos.
    pub(crate) fn hear(&mut self, event: &Event) {
        // Three kinds of event matter here, and every other passes by; a
        // `match` would name each of the rest.
        if let Event::PermissionRequest {
            id,
            proposal: Some(proposal),
            ..
        } = event
            && let Action::Questions { questions } = proposal.action()
        {
            if self.asked.len() >= ASKED_HELD {
                self.asked.clear();
            }
            self.asked.insert(id.clone(), questions.clone());
        } else if let Event::PermissionResponse { id, answers, .. } = event {
            let asked = self.asked.remove(id);
            for decision in decisions(asked.as_deref(), answers) {
                self.told(Told::Decision(decision));
            }
        } else if let Event::PermissionWithdrawn { id } = event {
            self.asked.remove(id);
        } else if let Event::SessionMeta(meta) = event
            && let Some(model) = &meta.model
            && let Some(who) = &mut self.who
        {
            // The model a turn reports, and not one the operator picked and
            // no turn has run on yet: a decision is the turn's. Every turn
            // reports it; only a change is kept.
            let model = Some(cut(model, MODEL_CHARS));
            if who.model != model {
                who.model = model;
                let now = who.clone();
                self.told(Told::Who(now));
            }
        }
    }

    /// Hears the store's id of the session, once it has recorded one. Asked
    /// at every event kept, so nothing is made unless the id moved.
    pub(crate) fn recorded(&mut self, session: Option<String>) {
        if session.is_none() || self.session == session {
            return;
        }
        self.session = session;
        if let Some(session) = self.session.as_deref().map(named) {
            self.told(Told::Session(session));
        }
        if let Some(who) = &mut self.who {
            who.session = self.session.clone();
            let now = who.clone();
            self.told(Told::Who(now));
        }
    }

    /// What sees the repository's reads for this teller, telling Logos of
    /// the commits that appear in them.
    pub(crate) fn commits(&self) -> Commits {
        Commits {
            to: self.to.clone(),
            known: None,
        }
    }

    fn told(&self, told: Told) {
        if let Some(to) = &self.to {
            // A thread that has gone has said why already.
            let _ = to.send(told);
        }
    }
}

/// A journal whose every event is also heard by a [`Teller`] as it is kept.
pub(crate) struct Telling<'a> {
    journal: &'a mut dyn Journal,
    teller: &'a mut Teller,
}

impl<'a> Telling<'a> {
    /// `journal`, its events heard by `teller`.
    pub(crate) fn new(journal: &'a mut dyn Journal, teller: &'a mut Teller) -> Self {
        Self { journal, teller }
    }
}

impl Journal for Telling<'_> {
    fn append(&mut self, event: &Event) {
        self.teller.hear(event);
        self.journal.append(event);
        self.teller.recorded(self.journal.recorded_as());
    }

    // The store names the session once it has written its first event, which
    // the journal hears of here, between events.
    fn settled(&mut self) -> Vec<Result<(), JournalError>> {
        let settled = self.journal.settled();
        self.teller.recorded(self.journal.recorded_as());
        settled
    }

    fn recorded_as(&self) -> Option<String> {
        self.journal.recorded_as()
    }
}

/// What sees the repository's reads and tells Logos of each commit that
/// appears on the branch, on the channel the [`Teller`] tells the session on,
/// so that a commit is told after the session it appeared in.
#[derive(Debug)]
pub(crate) struct Commits {
    to: Option<Sender<Told>>,
    /// The commits the repository has listed since the session began: those
    /// its first read listed and each that appeared after; `None` until a
    /// read has finished.
    known: Option<HashSet<String>>,
}

impl Commits {
    /// Sees a read of the repository: each commit on the branch that was not
    /// there before is told to Logos as made in the session. The first read
    /// is where the session stood as this sitting began — a session taken up
    /// again lists the commits of the sittings before, told as they appeared
    /// then — and tells nothing. A commit is the session's however it was
    /// made, the agent's shell or the operator's, since the repository does
    /// not say who made it; one made in another terminal while the session
    /// runs is counted as the session's too.
    pub(crate) fn saw(&mut self, repo: &Repo) {
        if !repo.read {
            return;
        }
        let Some(known) = &mut self.known else {
            self.known = Some(
                repo.commits
                    .iter()
                    .map(|commit| commit.id.clone())
                    .collect(),
            );
            return;
        };
        // Oldest first, as they were made: a read lists the newest first.
        for commit in repo.commits.iter().rev() {
            if known.insert(commit.id.clone())
                && let Some(to) = &self.to
            {
                // A thread that has gone has said why already.
                let _ = to.send(Told::Commit(commit.id.clone()));
            }
        }
    }
}

/// A watch of the repository whose every read is also seen by [`Commits`].
pub(crate) struct Noticing<'a> {
    watch: &'a mut dyn Watch,
    commits: &'a mut Commits,
}

impl<'a> Noticing<'a> {
    /// `watch`, its reads seen by `commits`.
    pub(crate) fn new(watch: &'a mut dyn Watch, commits: &'a mut Commits) -> Self {
        Self { watch, commits }
    }
}

impl Watch for Noticing<'_> {
    fn look(&mut self) -> Option<Repo> {
        let repo = self.watch.look()?;
        self.commits.saw(&repo);
        Some(repo)
    }

    fn changed(&mut self) {
        self.watch.changed();
    }

    fn show(&mut self, id: &str) {
        self.watch.show(id);
    }

    fn shown(&mut self) -> Option<ShownCommit> {
        self.watch.shown()
    }

    fn compare(&mut self, file: &WorkingFile) {
        self.watch.compare(file);
    }

    fn compared(&mut self) -> Option<ShownChange> {
        self.watch.compared()
    }
}

/// What the shell hears of Logos: what the thread that owns it said.
#[derive(Debug)]
pub(crate) struct Heard(Receiver<String>);

impl niobe_tui::Logos for Heard {
    fn said(&mut self) -> Option<String> {
        self.0.try_recv().ok()
    }
}

/// Starts the thread that tells Logos what the session hears, for the
/// repository at `root`, the `logos` on `PATH`'s absolute entries started
/// there once there is something to tell it, its group told to `reaper`, and
/// who the agent deciding is kept in `session_file`, where one is.
pub(crate) fn start(
    root: &Path,
    reaper: Option<&Reaper>,
    session_file: Option<SessionFile>,
) -> (Teller, Heard) {
    serving(
        Serving {
            root: root.to_owned(),
            program: crate::program::found("logos"),
            reaper: reaper.cloned(),
            deadline: DEADLINE,
            session_file,
        },
        |command| crate::program::command(command),
    )
}

/// Where and how `logos serve` is run.
struct Serving {
    root: PathBuf,
    /// The `logos` found, or `None` where none is installed.
    program: Option<PathBuf>,
    reaper: Option<Reaper>,
    deadline: Duration,
    /// The file kept for Logos' MCP server, where one is.
    session_file: Option<SessionFile>,
}

/// [`start`], with `command` making the command that starts a program by
/// its path.
fn serving(
    serving: Serving,
    command: impl Fn(&Path) -> Command + Send + 'static,
) -> (Teller, Heard) {
    let (to, told) = mpsc::channel();
    let (say, heard) = mpsc::channel();
    let who = serving.session_file.as_ref().map(|file| file.first.clone());
    let to = std::thread::Builder::new()
        .name("logos".to_owned())
        .spawn(move || Server::new(serving, say).serve(&told, &command))
        .ok()
        .map(|_| to);
    (
        Teller {
            asked: HashMap::new(),
            who,
            session: None,
            to,
        },
        Heard(heard),
    )
}

/// Whether the repository at `root` keeps Logos' records: `.logos/records`
/// a directory, neither it nor `.logos` a link.
fn keeps_records(root: &Path) -> bool {
    let real_directory = |path: &Path| {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
    };
    let logos = root.join(".logos");
    real_directory(&logos) && real_directory(&logos.join("records"))
}

/// `logos serve` running: its input, and the lines it answers with, read on a
/// thread of its own, `None` once it closed its output or answered with a
/// line too long to be an answer.
struct Running {
    child: Child,
    input: ChildStdin,
    answers: Receiver<Option<String>>,
    next: u64,
}

/// The thread's side: `logos serve` while it runs, and what was said.
struct Server {
    serving: Serving,
    say: Sender<String>,
    running: Option<Running>,
    absent_said: bool,
    /// The session as Logos is told it, once the store has named it.
    session: Option<String>,
}

impl Server {
    fn new(serving: Serving, say: Sender<String>) -> Self {
        Self {
            serving,
            say,
            running: None,
            absent_said: false,
            session: None,
        }
    }

    /// Tells Logos each decision `told` brings, and keeps who decides in the
    /// session file, until the session lets go of it, then ends `logos serve`.
    fn serve(mut self, told: &Receiver<Told>, command: &dyn Fn(&Path) -> Command) {
        while let Ok(told) = told.recv() {
            match told {
                Told::Decision(decision) => self.tell(&Request::decision(&decision), command),
                Told::Session(session) => self.session = Some(session),
                Told::Commit(commit) => {
                    // The store names the session as it keeps its first event,
                    // long before anything is committed.
                    if let Some(session) = self.session.clone() {
                        self.tell(&Request::commit(&commit, &session), command);
                    }
                }
                Told::Who(who) => self.keep(&who),
            }
        }
        self.stop();
    }

    /// `who` kept in the session file, replaced whole so that the server never
    /// reads half of it. One that cannot be written — the session's own
    /// directory gone — leaves what it last said, and Logos records the next
    /// decision with that.
    fn keep(&self, who: &Who) {
        if let Some(file) = &self.serving.session_file {
            let _ = crate::settings::write_private(&file.path, who.json().as_bytes());
        }
    }

    /// Asks `logos serve` to record `request`, saying where it did not.
    fn tell(&mut self, request: &Request, command: &dyn Fn(&Path) -> Command) {
        if !keeps_records(&self.serving.root) {
            return;
        }
        let what = &request.what;
        if self.running.is_none() {
            match self.started(command) {
                Ok(Some(running)) => self.running = Some(running),
                Ok(None) => return,
                Err(why) => {
                    self.said(format!(
                        "Logos could not be started, so it did not record {what}: {why}"
                    ));
                    return;
                }
            }
        }
        let Some(running) = self.running.as_mut() else {
            return;
        };
        let id = running.next;
        running.next = running.next.saturating_add(1);
        let line = request.line(id);
        let written = writeln!(running.input, "{line}").and_then(|()| running.input.flush());
        let outcome = match written {
            Ok(()) => match running.answers.recv_timeout(self.serving.deadline) {
                Ok(Some(answer)) => Outcome::Answered(answer),
                Ok(None) | Err(RecvTimeoutError::Disconnected) => Outcome::Stopped,
                Err(RecvTimeoutError::Timeout) => Outcome::Hung,
            },
            Err(_) => Outcome::Stopped,
        };
        match outcome {
            Outcome::Answered(answer) => {
                if let Some(refused) = refusal(&answer, id) {
                    self.said(format!("Logos did not record {what}: {refused}"));
                }
            }
            Outcome::Stopped => {
                self.stop();
                self.said(format!(
                    "Logos stopped before it recorded {what}; it is started again for the next \
                     thing to record."
                ));
            }
            Outcome::Hung => {
                self.stop();
                self.said(format!(
                    "Logos did not answer within {} seconds and was stopped, so it did not \
                     record {what}; it is started again for the next thing to record.",
                    self.serving.deadline.as_secs()
                ));
            }
        }
    }

    /// `logos serve` started in the repository, at the head of a group of its
    /// own told to the reaper; `None` where no `logos` is installed, said once.
    fn started(&mut self, command: &dyn Fn(&Path) -> Command) -> Result<Option<Running>, String> {
        let Some(program) = self.serving.program.clone() else {
            if !std::mem::replace(&mut self.absent_said, true) {
                self.said(ABSENT.to_owned());
            }
            return Ok(None);
        };
        let mut serve = command(&program);
        serve
            .arg("serve")
            .current_dir(&self.serving.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        reaping::own_group(&mut serve);
        let mut child = serve.spawn().map_err(|error| error.to_string())?;
        if let Some(reaper) = &self.serving.reaper {
            reaper.watch(child.id());
        }
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            self.reap(&mut child);
            return Err("its input and output could not be taken".to_owned());
        };
        let (answer, answers) = mpsc::channel();
        let read = std::thread::Builder::new()
            .name("logos-answers".to_owned())
            .spawn(move || read_answers(output, &answer));
        if let Err(error) = read {
            self.reap(&mut child);
            return Err(error.to_string());
        }
        Ok(Some(Running {
            child,
            input,
            answers,
            next: 1,
        }))
    }

    /// Ends `logos serve` where it runs: its input closed, which ends it, and
    /// whatever is left of its group ended before it is reaped.
    fn stop(&mut self) {
        if let Some(Running {
            mut child, input, ..
        }) = self.running.take()
        {
            drop(input);
            for _ in 0..50 {
                if reaping::has_ended(&mut child).unwrap_or(true) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            self.reap(&mut child);
        }
    }

    fn reap(&self, child: &mut Child) {
        let group = child.id();
        let _ = reaping::end_and_reap(child);
        if let Some(reaper) = &self.serving.reaper {
            reaper.forget(group);
        }
    }

    fn said(&self, message: String) {
        // A session that let go of what it hears has nobody left to tell.
        let _ = self.say.send(cut(&message, SAID_CHARS));
    }
}

/// How one request to `logos serve` went.
enum Outcome {
    Answered(String),
    Stopped,
    Hung,
}

/// Each line `output` carries, sent to `answers`, then `None` once it closes
/// or carries a line longer than [`ANSWER_BYTES`].
fn read_answers(output: impl Read, answers: &Sender<Option<String>>) {
    let mut output = BufReader::new(output);
    loop {
        let mut line = Vec::new();
        let read = (&mut output)
            .take(ANSWER_BYTES.saturating_add(1))
            .read_until(b'\n', &mut line);
        let whole = matches!(read, Ok(n) if n > 0) && line.len() as u64 <= ANSWER_BYTES;
        if !whole {
            let _ = answers.send(None);
            return;
        }
        if answers
            .send(Some(String::from_utf8_lossy(&line).into_owned()))
            .is_err()
        {
            return;
        }
    }
}

/// A request to `logos serve`: its method and parameters, and what it
/// records in the words a notice says it with.
struct Request {
    method: &'static str,
    params: serde_json::Value,
    what: String,
}

impl Request {
    /// `decide` for `decision`, made by a person.
    fn decision(decision: &Decision) -> Self {
        let mut params = serde_json::json!({
            "what": decision.what,
            "by": { "kind": "person" },
        });
        if let Some(why) = &decision.why {
            params["why"] = serde_json::Value::from(why.as_str());
        }
        if !decision.turned_down.is_empty() {
            params["turned_down"] = serde_json::Value::from(decision.turned_down.clone());
        }
        Self {
            method: "decide",
            params,
            what: "the operator's answer as a decision".to_owned(),
        }
    }

    /// `committed` for `commit`, made in `session`.
    fn commit(commit: &str, session: &str) -> Self {
        Self {
            method: "committed",
            params: serde_json::json!({ "commit": commit, "session": session }),
            what: format!(
                "the session commit {} was made in",
                commit.get(..12).unwrap_or(commit)
            ),
        }
    }

    /// The request's line, numbered `id`.
    fn line(&self, id: u64) -> String {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": self.method,
            "params": self.params,
        })
        .to_string()
    }
}

/// Why `logos serve` refused the request numbered `id`, from its `answer`
/// line, or `None` where it recorded the decision.
fn refusal(answer: &str, id: u64) -> Option<String> {
    let Ok(answer) = serde_json::from_str::<serde_json::Value>(answer) else {
        return Some("it answered something unreadable".to_owned());
    };
    if answer["id"].as_u64() != Some(id) {
        return Some("it answered another request".to_owned());
    }
    if answer.get("result").is_some() {
        return None;
    }
    Some(
        answer["error"]["message"]
            .as_str()
            .map_or_else(|| "it gave no reason".to_owned(), str::to_owned),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use niobe_core::{Choice, PermissionDecision, Proposal};
    use std::time::Instant;

    fn choice(label: &str) -> Choice {
        Choice {
            label: label.to_owned(),
            description: None,
            preview: None,
        }
    }

    fn question(text: &str, labels: &[&str], multiple: bool) -> Question {
        Question {
            header: None,
            text: text.to_owned(),
            options: labels.iter().map(|label| choice(label)).collect(),
            multiple,
        }
    }

    fn answered(question: &str, answer: &str, notes: Option<&str>) -> Answered {
        Answered {
            question: question.to_owned(),
            answer: answer.to_owned(),
            notes: notes.map(str::to_owned),
        }
    }

    #[test]
    fn an_answer_is_a_decision_with_its_notes_as_why_and_the_rest_turned_down() {
        let asked = [question("Which key opens it?", &["F4", "F5", "F11"], false)];
        let made = decisions(
            Some(&asked),
            &[answered(
                "Which key opens it?",
                "F4",
                Some("  F5 is a duplicate  "),
            )],
        );
        assert_eq!(
            made,
            [Decision {
                what: "Which key opens it? F4".to_owned(),
                why: Some("F5 is a duplicate".to_owned()),
                turned_down: vec!["F5".to_owned(), "F11".to_owned()],
            }]
        );
    }

    #[test]
    fn several_answers_chosen_turn_down_only_the_others() {
        let asked = [question("Which shells", &["bash", "zsh", "fish"], true)];
        let made = decisions(
            Some(&asked),
            &[answered("Which shells", "bash, fish", None)],
        );
        assert_eq!(made[0].what, "Which shells: bash, fish");
        assert_eq!(made[0].turned_down, ["zsh"]);
        assert_eq!(made[0].why, None);
    }

    #[test]
    fn words_of_the_operators_own_turn_down_every_answer_on_offer() {
        let asked = [question("Which key?", &["F4", "F5"], false)];
        let made = decisions(
            Some(&asked),
            &[answered("Which key?", "none, a menu", None)],
        );
        assert_eq!(made[0].turned_down, ["F4", "F5"]);
    }

    #[test]
    fn an_answer_to_a_question_not_heard_asked_is_a_decision_turning_nothing_down() {
        let made = decisions(None, &[answered("Which key?", "F4", None)]);
        assert_eq!(made[0].what, "Which key? F4");
        assert!(made[0].turned_down.is_empty());
    }

    #[test]
    fn a_blank_answer_and_a_refusal_with_no_answers_are_no_decision() {
        assert!(decisions(None, &[answered("Which key?", "  ", None)]).is_empty());
        assert!(decisions(None, &[]).is_empty());
    }

    #[test]
    fn a_question_of_megabytes_is_cut_to_what_logos_takes() {
        let long = "é".repeat(1 << 20);
        let made = decisions(None, &[answered(&long, "yes", Some(&long))]);
        assert_eq!(made[0].what.chars().count(), WHAT_CHARS + 1);
        assert!(made[0].what.ends_with('…'));
        assert_eq!(
            made[0].why.as_deref().map(|why| why.chars().count()),
            Some(WHY_CHARS + 1)
        );
        assert!(Request::decision(&made[0]).line(1).len() < 1 << 20);
    }

    fn requested(id: &str, questions: Vec<Question>) -> Event {
        Event::PermissionRequest {
            id: ToolCallId::new(id),
            tool: "AskUserQuestion".to_owned(),
            input: "{}".to_owned(),
            target: None,
            proposal: Some(Proposal::new(
                Action::Questions { questions },
                ["questions"],
            )),
            reason: None,
            agent: None,
            no_standing_answer: false,
        }
    }

    fn responded(id: &str, answers: Vec<Answered>) -> Event {
        Event::PermissionResponse {
            id: ToolCallId::new(id),
            decision: PermissionDecision::Allow,
            message: None,
            answers,
        }
    }

    fn teller() -> (Teller, Receiver<Told>) {
        let (to, told) = mpsc::channel();
        (
            Teller {
                asked: HashMap::new(),
                who: None,
                session: None,
                to: Some(to),
            },
            told,
        )
    }

    /// The decision `told` brings next, where it brings one.
    fn decided(told: &Receiver<Told>) -> Option<Decision> {
        match told.try_recv().ok()? {
            Told::Decision(decision) => Some(decision),
            Told::Who(_) | Told::Session(_) | Told::Commit(_) => None,
        }
    }

    #[test]
    fn the_teller_tells_an_answer_with_what_its_question_offered() {
        let (mut teller, told) = teller();
        teller.hear(&requested(
            "c1",
            vec![question("Which key?", &["F4", "F5"], false)],
        ));
        teller.hear(&responded("c1", vec![answered("Which key?", "F5", None)]));
        let decision = decided(&told).expect("the answer is told");
        assert_eq!(decision.turned_down, ["F4"]);
        assert!(told.try_recv().is_err(), "one answer, one decision");
        assert!(
            teller.asked.is_empty(),
            "the question is let go once answered"
        );
    }

    #[test]
    fn a_withdrawn_question_is_forgotten_and_a_leave_granted_tells_nothing() {
        let (mut teller, told) = teller();
        teller.hear(&requested(
            "c1",
            vec![question("Which key?", &["F4"], false)],
        ));
        teller.hear(&Event::PermissionWithdrawn {
            id: ToolCallId::new("c1"),
        });
        assert!(teller.asked.is_empty());
        teller.hear(&responded("c2", Vec::new()));
        assert!(told.try_recv().is_err());
    }

    #[test]
    fn a_backend_that_never_says_what_became_of_its_questions_holds_a_bounded_map() {
        let (mut teller, _told) = teller();
        for n in 0..1_000 {
            teller.hear(&requested(
                &format!("c{n}"),
                vec![question("q?", &["a"], false)],
            ));
        }
        assert!(teller.asked.len() <= ASKED_HELD);
    }

    /// A repository that keeps Logos' records, or not.
    fn repository(keeps: bool) -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("a temporary directory can be created");
        if keeps {
            std::fs::create_dir_all(root.path().join(".logos/records"))
                .expect("the directory is writable");
        }
        root
    }

    /// A stand-in `logos` in `dir` that runs `body` as `sh` for each request
    /// line it reads, the line in `$line` and its id in `$id`, having left
    /// the line in `told.txt` beside it. Written by a `sh` of its own, so
    /// that no file this process holds open for writing is inherited by a
    /// child another test forks meanwhile, which would leave the script
    /// busy to `exec`.
    fn stand_in(dir: &Path, body: &str) -> PathBuf {
        let script = dir.join("logos");
        let told = dir.join("told.txt");
        let text = format!(
            "#!/bin/sh\n[ \"$1\" = serve ] || exit 9\n\
             while IFS= read -r line; do\n\
             printf '%s\\n' \"$line\" >> '{}'\n\
             id=$(printf '%s' \"$line\" | sed 's/.*\"id\":\\([0-9]*\\).*/\\1/')\n\
             {body}\n\
             done\n",
            told.display()
        );
        let mut sh = Command::new("/bin/sh")
            .arg("-c")
            .arg("cat > \"$1\" && chmod 755 \"$1\"")
            .arg("sh")
            .arg(&script)
            .stdin(Stdio::piped())
            .spawn()
            .expect("sh starts");
        sh.stdin
            .take()
            .expect("its input is piped")
            .write_all(text.as_bytes())
            .expect("the script is handed over");
        assert!(
            sh.wait().expect("sh ends").success(),
            "the script is written"
        );
        script
    }

    const ANSWERS: &str =
        r#"printf '{"jsonrpc":"2.0","id":%s,"result":{"record":"r.md"}}\n' "$id""#;

    fn served(root: &Path, program: Option<PathBuf>, deadline: Duration) -> (Teller, Heard) {
        serving(
            Serving {
                root: root.to_owned(),
                program,
                reaper: None,
                deadline,
                session_file: None,
            },
            |program| Command::new(program),
        )
    }

    fn decision(what: &str) -> Decision {
        Decision {
            what: what.to_owned(),
            why: None,
            turned_down: vec!["F5".to_owned()],
        }
    }

    fn tell(teller: &Teller, what: &str) {
        teller
            .to
            .as_ref()
            .expect("the thread started")
            .send(Told::Decision(decision(what)))
            .expect("the thread is listening");
    }

    /// What `heard` says within `within`, waited for.
    fn said_within(heard: &mut Heard, within: Duration) -> Option<String> {
        heard.0.recv_timeout(within).ok()
    }

    /// The lines the stand-in in `dir` was told, once there are `count`.
    fn told_lines(dir: &Path, count: usize) -> Vec<String> {
        let started = Instant::now();
        loop {
            let lines: Vec<String> = std::fs::read_to_string(dir.join("told.txt"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect();
            if lines.len() >= count || started.elapsed() > Duration::from_secs(30) {
                return lines;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn an_answer_reaches_logos_serve_as_a_decide_made_by_a_person() {
        let root = repository(true);
        let bin = tempfile::tempdir().expect("a temporary directory can be created");
        let logos = stand_in(bin.path(), ANSWERS);
        let (teller, mut heard) = served(root.path(), Some(logos), DEADLINE);

        tell(&teller, "Which key? F4");
        tell(&teller, "Which theme? neo");
        let lines = told_lines(bin.path(), 2);

        let read: Vec<serde_json::Value> = lines
            .iter()
            .map(|line| serde_json::from_str(line).expect("each request is JSON"))
            .collect();
        assert_eq!(read.len(), 2, "{lines:?}");
        assert_eq!(read[0]["method"], "decide");
        assert_eq!(read[0]["params"]["what"], "Which key? F4");
        assert_eq!(
            read[0]["params"]["by"],
            serde_json::json!({ "kind": "person" })
        );
        assert_eq!(read[0]["params"]["turned_down"], serde_json::json!(["F5"]));
        assert_ne!(
            read[0]["id"], read[1]["id"],
            "each request has an id of its own"
        );
        assert_eq!(
            said_within(&mut heard, Duration::from_millis(300)),
            None,
            "a decision recorded is not said"
        );
    }

    #[test]
    fn a_repository_that_keeps_no_records_is_told_nothing_and_nothing_is_said() {
        let root = repository(false);
        let bin = tempfile::tempdir().expect("a temporary directory can be created");
        let logos = stand_in(bin.path(), ANSWERS);
        let (teller, heard) = served(root.path(), Some(logos), DEADLINE);

        tell(&teller, "Which key? F4");
        drop(teller);

        assert_eq!(
            heard.0.recv_timeout(Duration::from_secs(60)),
            Err(RecvTimeoutError::Disconnected),
            "the thread ends having said nothing"
        );
        assert!(
            !bin.path().join("told.txt").exists(),
            "logos was never started"
        );
        assert!(
            !root.path().join(".logos").exists(),
            "nothing was written there"
        );
    }

    #[test]
    fn a_records_directory_reached_through_a_link_is_not_the_repositorys() {
        let root = repository(false);
        let elsewhere = repository(true);
        std::os::unix::fs::symlink(elsewhere.path().join(".logos"), root.path().join(".logos"))
            .expect("a link can be made");
        assert!(!keeps_records(root.path()));
        assert!(keeps_records(elsewhere.path()));
    }

    #[test]
    fn with_no_logos_installed_that_is_said_once_however_many_answers_come() {
        let root = repository(true);
        let (teller, mut heard) = served(root.path(), None, DEADLINE);

        tell(&teller, "one");
        tell(&teller, "two");
        drop(teller);

        let said = said_within(&mut heard, Duration::from_secs(10)).expect("it is said");
        assert!(said.contains("not installed"), "{said}");
        assert!(
            said.contains("https://github.com/niobe-dev/logos"),
            "{said}"
        );
        assert_eq!(said_within(&mut heard, Duration::from_millis(500)), None);
    }

    #[test]
    fn a_decision_logos_refuses_is_said_with_its_reason() {
        let root = repository(true);
        let bin = tempfile::tempdir().expect("a temporary directory can be created");
        let logos = stand_in(
            bin.path(),
            r#"printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32602,"message":"no part is named \\u001b[31mmain"}}\n' "$id""#,
        );
        let (teller, mut heard) = served(root.path(), Some(logos), DEADLINE);

        tell(&teller, "Which key? F4");

        let said = said_within(&mut heard, Duration::from_secs(30)).expect("the refusal is said");
        assert!(said.contains("did not record"), "{said}");
        assert!(said.contains("no part is named"), "{said}");
    }

    #[test]
    fn a_logos_that_stops_is_said_to_have_and_is_started_again_for_the_next_answer() {
        let root = repository(true);
        let bin = tempfile::tempdir().expect("a temporary directory can be created");
        let logos = stand_in(bin.path(), "exit 0");
        let (teller, mut heard) = served(root.path(), Some(logos), DEADLINE);

        tell(&teller, "one");
        let said = said_within(&mut heard, Duration::from_secs(30)).expect("the stop is said");
        assert!(said.contains("stopped"), "{said}");
        tell(&teller, "two");
        let said = said_within(&mut heard, Duration::from_secs(30)).expect("it stops again");
        assert!(said.contains("stopped"), "{said}");
        assert_eq!(told_lines(bin.path(), 2).len(), 2, "it was started again");
    }

    #[test]
    fn a_logos_that_hangs_holds_up_no_caller_and_is_stopped_at_its_deadline() {
        let root = repository(true);
        let bin = tempfile::tempdir().expect("a temporary directory can be created");
        let logos = stand_in(bin.path(), "exec /bin/sleep 60");
        let (mut teller, mut heard) = served(root.path(), Some(logos), Duration::from_millis(500));

        let asked = Instant::now();
        teller.hear(&requested(
            "c1",
            vec![question("Which key?", &["F4"], false)],
        ));
        teller.hear(&responded("c1", vec![answered("Which key?", "F4", None)]));
        assert!(
            asked.elapsed() < Duration::from_millis(100),
            "hearing an answer waits on nothing: {:?}",
            asked.elapsed()
        );

        let said = said_within(&mut heard, Duration::from_secs(30)).expect("the hang is said");
        assert!(said.contains("did not answer within"), "{said}");
    }

    /// A journal the store has named `recorded` once it has kept an event.
    struct Named {
        recorded: &'static str,
        kept: usize,
    }

    impl Journal for Named {
        fn append(&mut self, _event: &Event) {
            self.kept = self.kept.saturating_add(1);
        }

        fn settled(&mut self) -> Vec<Result<(), JournalError>> {
            Vec::new()
        }

        fn recorded_as(&self) -> Option<String> {
            (self.kept > 0).then(|| self.recorded.to_owned())
        }
    }

    /// What the session file at `path` says, once it says `expected`: the
    /// thread keeps each step on the way there, a model before a session.
    fn file_saying(path: &Path, expected: &serde_json::Value) -> serde_json::Value {
        let started = Instant::now();
        loop {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let said = serde_json::from_str(&text).unwrap_or_default();
            if said == *expected || started.elapsed() > Duration::from_secs(30) {
                return said;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn kept_for(dir: &Path, decisions: bool) -> SessionFile {
        session_file_in(dir, decisions).expect("the session's directory is writable")
    }

    fn served_with(root: &Path, file: SessionFile) -> (Teller, Heard) {
        serving(
            Serving {
                root: root.to_owned(),
                program: None,
                reaper: None,
                deadline: DEADLINE,
                session_file: Some(file),
            },
            |program| Command::new(program),
        )
    }

    #[test]
    fn the_session_file_says_before_any_cli_starts_whether_decisions_are_asked() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        for decisions in [true, false] {
            let file = kept_for(dir.path(), decisions);
            let said: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(file.path()).expect("the file is written at once"),
            )
            .expect("the file is JSON");
            assert_eq!(
                said,
                serde_json::json!({ "session": null, "model": null, "decisions": decisions })
            );
        }
    }

    #[test]
    fn the_session_file_names_the_session_and_the_model_a_recorded_stream_reports() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let root = repository(false);
        let file = kept_for(dir.path(), true);
        let path = file.path().to_owned();
        let (mut teller, _heard) = served_with(root.path(), file);
        let mut journal = Named {
            recorded: "7",
            kept: 0,
        };
        let recording = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../niobe-bridge-claude/tests/fixtures/stdio-answers.jsonl");
        let text = std::fs::read_to_string(recording).expect("the bridge's recording is there");
        let mut translator = niobe_bridge_claude::Translator::new("max");
        let mut telling = Telling::new(&mut journal, &mut teller);
        for line in text.lines() {
            for event in translator.line(line) {
                telling.append(&event);
            }
        }
        let expected = serde_json::json!({
            "session": "niobe:7",
            "model": "claude-opus-5",
            "decisions": true,
        });
        assert_eq!(file_saying(&path, &expected), expected);
    }

    #[test]
    fn who_decides_is_told_only_when_it_moves() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let (mut teller, told) = teller();
        teller.who = Some(kept_for(dir.path(), true).first);
        let meta = |model: Option<&str>| {
            Event::SessionMeta(niobe_core::event::SessionMeta {
                backend: niobe_core::event::Backend::Claude,
                profile: "max".to_owned(),
                model: model.map(str::to_owned),
                backend_session: None,
            })
        };
        teller.hear(&meta(Some("claude-opus-5")));
        teller.hear(&meta(Some("claude-opus-5")));
        teller.hear(&meta(None));
        teller.recorded(Some("7".to_owned()));
        teller.recorded(None);
        teller.recorded(Some("7".to_owned()));
        teller.recorded(Some("8".to_owned()));
        assert_eq!(
            heard(&told),
            [
                "who None claude-opus-5",
                "session niobe:7",
                "who 7 claude-opus-5",
                "session niobe:8",
                "who 8 claude-opus-5",
            ]
        );
    }

    /// What `told` brought, each in a few words.
    fn heard(told: &Receiver<Told>) -> Vec<String> {
        told.try_iter()
            .map(|told| match told {
                Told::Who(who) => format!(
                    "who {} {}",
                    who.session.as_deref().unwrap_or("None"),
                    who.model.as_deref().unwrap_or("None")
                ),
                Told::Session(session) => format!("session {session}"),
                Told::Commit(commit) => format!("commit {commit}"),
                Told::Decision(decision) => format!("decision {}", decision.what),
            })
            .collect()
    }

    #[test]
    fn with_no_session_file_the_session_is_told_and_nothing_of_who_decides() {
        let (mut teller, told) = teller();
        teller.recorded(Some("7".to_owned()));
        assert_eq!(heard(&told), ["session niobe:7"]);
    }

    /// A read of the repository listing `commits`, the newest first.
    fn read_listing(commits: &[&str]) -> Repo {
        Repo {
            read: true,
            commits: commits
                .iter()
                .map(|id| niobe_tui::app::Commit {
                    id: (*id).to_owned(),
                    ..niobe_tui::app::Commit::default()
                })
                .collect(),
            ..Repo::default()
        }
    }

    #[test]
    fn a_commit_that_appears_after_the_first_read_is_told_and_once() {
        let (teller, told) = teller();
        let mut commits = teller.commits();
        commits.saw(&Repo::default());
        commits.saw(&read_listing(&["earlier"]));
        assert_eq!(
            heard(&told),
            Vec::<String>::new(),
            "an unfinished read and the first one are where the sitting began"
        );
        commits.saw(&read_listing(&["third", "second", "earlier"]));
        commits.saw(&read_listing(&["third", "second", "earlier"]));
        commits.saw(&read_listing(&["fourth", "third", "second", "earlier"]));
        assert_eq!(
            heard(&told),
            ["commit second", "commit third", "commit fourth"],
            "oldest first, each once"
        );
    }

    #[test]
    fn a_commit_reaches_logos_serve_as_made_in_the_session_named_before_it() {
        let root = repository(true);
        let script = stand_in(root.path(), ANSWERS);
        let (mut teller, mut heard) = served(root.path(), Some(script), DEADLINE);
        let mut commits = teller.commits();
        commits.saw(&read_listing(&[]));
        commits.saw(&read_listing(&["a".repeat(40).as_str()]));
        teller.recorded(Some("7".to_owned()));
        commits.saw(&read_listing(&[
            "b".repeat(40).as_str(),
            "a".repeat(40).as_str(),
        ]));
        let lines = told_lines(root.path(), 1);
        assert_eq!(
            lines.len(),
            1,
            "a commit before the session was named is not told: {lines:?}"
        );
        let request: serde_json::Value =
            serde_json::from_str(&lines[0]).expect("the request is JSON");
        assert_eq!(request["method"], "committed");
        assert_eq!(
            request["params"],
            serde_json::json!({ "commit": "b".repeat(40), "session": "niobe:7" })
        );
        assert_eq!(said_within(&mut heard, Duration::from_millis(200)), None);
    }

    #[test]
    fn a_commit_logos_refuses_is_said_with_the_commit_it_was() {
        let root = repository(true);
        let script = stand_in(
            root.path(),
            r#"printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"no data directory"}}\n' "$id""#,
        );
        let (mut teller, mut heard) = served(root.path(), Some(script), DEADLINE);
        let mut commits = teller.commits();
        teller.recorded(Some("7".to_owned()));
        commits.saw(&read_listing(&[]));
        commits.saw(&read_listing(&["c".repeat(40).as_str()]));
        let said = said_within(&mut heard, Duration::from_secs(30)).expect("the refusal is said");
        assert!(said.contains(&"c".repeat(12)), "{said}");
        assert!(said.contains("no data directory"), "{said}");
    }
}
