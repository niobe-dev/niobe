// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Logos, driven as `logos serve`: each answer the operator gives a question
//! the agent put to them is handed to it as a decision the operator made.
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

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use niobe_core::event::Event;
use niobe_core::{Action, Answered, Question, ToolCallId};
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
     installed on PATH, so the operator's answers to the agent's questions are not recorded as \
     decisions. Logos is installed from https://github.com/niobe-dev/logos.";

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
    /// The thread that owns `logos serve`; `None` where none could be started,
    /// and nothing is told.
    to: Option<Sender<Decision>>,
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
                if let Some(to) = &self.to {
                    // A thread that has gone has said why already.
                    let _ = to.send(decision);
                }
            }
        } else if let Event::PermissionWithdrawn { id } = event {
            self.asked.remove(id);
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
    }

    fn settled(&mut self) -> Vec<Result<(), JournalError>> {
        self.journal.settled()
    }

    fn recorded_as(&self) -> Option<String> {
        self.journal.recorded_as()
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
/// there once there is something to tell it, its group told to `reaper`.
pub(crate) fn start(root: &Path, reaper: Option<&Reaper>) -> (Teller, Heard) {
    serving(
        Serving {
            root: root.to_owned(),
            program: crate::program::found("logos"),
            reaper: reaper.cloned(),
            deadline: DEADLINE,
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
}

/// [`start`], with `command` making the command that starts a program by
/// its path.
fn serving(
    serving: Serving,
    command: impl Fn(&Path) -> Command + Send + 'static,
) -> (Teller, Heard) {
    let (to, told) = mpsc::channel();
    let (say, heard) = mpsc::channel();
    let to = std::thread::Builder::new()
        .name("logos".to_owned())
        .spawn(move || Server::new(serving, say).serve(&told, &command))
        .ok()
        .map(|_| to);
    (
        Teller {
            asked: HashMap::new(),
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
}

impl Server {
    fn new(serving: Serving, say: Sender<String>) -> Self {
        Self {
            serving,
            say,
            running: None,
            absent_said: false,
        }
    }

    /// Tells Logos each decision `told` brings, until the session lets go of
    /// it, then ends `logos serve`.
    fn serve(mut self, told: &Receiver<Decision>, command: &dyn Fn(&Path) -> Command) {
        while let Ok(decision) = told.recv() {
            self.tell(&decision, command);
        }
        self.stop();
    }

    fn tell(&mut self, decision: &Decision, command: &dyn Fn(&Path) -> Command) {
        if !keeps_records(&self.serving.root) {
            return;
        }
        if self.running.is_none() {
            match self.started(command) {
                Ok(Some(running)) => self.running = Some(running),
                Ok(None) => return,
                Err(why) => {
                    self.said(format!(
                        "Logos could not be started, so the operator's answer was not \
                         recorded as a decision: {why}"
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
        let line = request(id, decision);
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
                    self.said(format!(
                        "Logos did not record the operator's answer as a decision: {refused}"
                    ));
                }
            }
            Outcome::Stopped => {
                self.stop();
                self.said(
                    "Logos stopped before it recorded the operator's answer as a decision; \
                     it is started again for the next answer."
                        .to_owned(),
                );
            }
            Outcome::Hung => {
                self.stop();
                self.said(format!(
                    "Logos did not answer within {} seconds and was stopped, so the \
                     operator's answer was not recorded as a decision; it is started again \
                     for the next answer.",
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

/// The `decide` request numbered `id` for `decision`, made by a person.
fn request(id: u64, decision: &Decision) -> String {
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
    serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": "decide", "params": params })
        .to_string()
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
        assert!(request(1, &made[0]).len() < 1 << 20);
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

    fn teller() -> (Teller, Receiver<Decision>) {
        let (to, told) = mpsc::channel();
        (
            Teller {
                asked: HashMap::new(),
                to: Some(to),
            },
            told,
        )
    }

    #[test]
    fn the_teller_tells_an_answer_with_what_its_question_offered() {
        let (mut teller, told) = teller();
        teller.hear(&requested(
            "c1",
            vec![question("Which key?", &["F4", "F5"], false)],
        ));
        teller.hear(&responded("c1", vec![answered("Which key?", "F5", None)]));
        let decision = told.try_recv().expect("the answer is told");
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
            .send(decision(what))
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
}
