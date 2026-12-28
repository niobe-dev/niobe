// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Permission prompts answered through a running [`Session`], against the
//! exchange a live CLI was recorded making.
//!
//! The stand-in `claude` prints `tests/fixtures/stdio-answers.jsonl` line by
//! line and, after each `control_request`, waits for the answer on its standard
//! input the way the CLI does and keeps it. So this covers what no translation
//! test can: that what reaches the CLI is an answer it took, and that a
//! refusal made here reaches the translator before the tool result it comes
//! back as — which the CLI does not announce with a `permission_denied` of its
//! own.

#![allow(
    clippy::expect_used,
    reason = "test helpers: a failed expectation is the test failing"
)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use niobe_bridge_claude::{Options, Session, SpawnError};
use niobe_core::event::{Event, PermissionDecision, ToolCallId, ToolOutcome};

/// How long the exchange may take once the stand-in is running. The stand-in
/// answers at once, so anything near this is a session waiting on an answer
/// that never came.
const PATIENCE: Duration = Duration::from_secs(10);

/// How long the stand-in may take to begin running its first line.
///
/// Not the session's time, and kept apart from [`PATIENCE`] for that reason:
/// on a machine with an endpoint-security agent the kernel holds a new
/// executable at its first instruction until the agent has looked at it.
/// Three freshly written scripts started at once were measured there taking
/// 2.5 s at the median and past 10 s one time in eighty, all of it before the
/// shell ran a line, and it came in bursts. Counted against the exchange, that
/// read as a session that stalled without a single event.
const START: Duration = Duration::from_secs(60);

/// The recording the stand-in replays.
fn recording() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stdio-answers.jsonl")
}

/// A `claude` that reads the request it is sent first and keeps it as
/// `first.json`, reads a turn, replays the recording, stops at every prompt
/// until it is answered, and writes the answers to `answers.jsonl` in the
/// directory `ANSWERS_DIR` names. It also writes down in `progress` there how
/// far it got, which is what tells a stand-in that never ran from a session
/// that never read it.
///
/// One script serves every test, and every run while its bytes are the same:
/// a script the agent has already looked at starts without the wait [`START`]
/// allows for. It is put in place by a rename, never written where it runs, so
/// a run still executing the old one is never handed half of the new one. The
/// descriptor a forked sibling may still hold on it is what [`spawn_written`]
/// waits out.
fn stand_in() -> &'static Path {
    static SCRIPT: OnceLock<PathBuf> = OnceLock::new();
    SCRIPT.get_or_init(|| {
        let body = format!(
            "#!/bin/sh\n\
             echo started >> \"$ANSWERS_DIR/progress\"\n\
             read -r first\n\
             printf '%s\\n' \"$first\" > \"$ANSWERS_DIR/first.json\"\n\
             read -r turn\n\
             echo read the turn >> \"$ANSWERS_DIR/progress\"\n\
             while IFS= read -r line; do\n\
             \tprintf '%s\\n' \"$line\"\n\
             \techo printed a line >> \"$ANSWERS_DIR/progress\"\n\
             \tcase \"$line\" in\n\
             \t'{{\"type\":\"control_request\"'*) read -r answer <&3; printf '%s\\n' \"$answer\" >> \"$ANSWERS_DIR/answers.jsonl\" ;;\n\
             \tesac\n\
             done 3<&0 < '{recording}'\n",
            recording = recording().display(),
        );
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("answers-stand-in");
        let script = dir.join("claude");
        if std::fs::read_to_string(&script).is_ok_and(|kept| kept == body) {
            return script;
        }
        std::fs::create_dir_all(&dir).expect("the stand-in's directory is made");
        let written = dir.join(format!("claude.{}", std::process::id()));
        std::fs::write(&written, body).expect("the stand-in is written");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&written, std::fs::Permissions::from_mode(0o755))
                .expect("the stand-in is made executable");
        }
        std::fs::rename(&written, &script).expect("the stand-in is put in place");
        script
    })
}

/// Starts a session on a stand-in written moments ago.
///
/// Linux will not run a file that any process holds open for writing, and a
/// test beside this one that forks while the stand-in is being written takes
/// a copy of that descriptor into its child, where it stays until the child
/// runs its own program. Putting the file in place by a rename does not help:
/// the copy refers to the same file. It is gone within moments, so "text
/// file busy" is tried again rather than failed on.
fn spawn_written(options: &Options) -> Session {
    let started = Instant::now();
    loop {
        match Session::spawn(options) {
            Err(SpawnError::Failed { error, .. })
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && started.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            spawned => return spawned.expect("the stand-in starts"),
        }
    }
}

/// How far the stand-in writing to `dir` got, as it wrote it down.
fn progress(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("progress"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// What a stalled exchange had reached, in words that tell the places it can
/// stop apart. Whether the stand-in is still alive needs no words of its own:
/// one that had left would have ended the session with an event.
fn stalled_at(dir: &Path) -> String {
    let progress = progress(dir);
    let printed = progress
        .iter()
        .filter(|step| *step == "printed a line")
        .count();
    if progress.is_empty() {
        "the stand-in never ran its first line".to_owned()
    } else if !progress.iter().any(|step| step == "read the turn") {
        "the stand-in started and never read the turn".to_owned()
    } else if printed == 0 {
        "the stand-in read the turn and printed nothing".to_owned()
    } else {
        format!("the stand-in printed {printed} lines, and the session reported")
    }
}

/// Runs the recorded turn, answering each prompt with what `decide` says
/// about the tool it names, and returns every event and every answer the
/// stand-in received.
fn exchange(decide: impl Fn(&str) -> PermissionDecision) -> Exchanged {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let mut options = Options::new(dir.path(), "max");
    options.binary = stand_in().to_path_buf();
    options
        .env
        .insert("ANSWERS_DIR".to_owned(), dir.path().display().to_string());
    options.ask_over_stdio = true;
    let mut session = spawn_written(&options);
    session
        .send("edit the notes", &[])
        .expect("the turn is sent");

    let started = Instant::now();
    while progress(dir.path()).is_empty() {
        assert!(
            started.elapsed() < START,
            "the stand-in had not run its first line after {START:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let started = Instant::now();
    let mut events = Vec::new();
    loop {
        assert!(
            started.elapsed() < PATIENCE,
            "the session stalled: {}: {events:#?}",
            stalled_at(dir.path())
        );
        let drained = session.drain();
        for (id, tool) in questions(&drained) {
            session
                .answer(&id, decide(&tool), None, &[])
                .expect("the prompt is answered");
        }
        let ended = drained.iter().any(|event| {
            matches!(
                event,
                Event::Notice { .. } | Event::Error { fatal: true, .. }
            )
        });
        events.extend(drained);
        if ended {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let answers = std::fs::read_to_string(dir.path().join("answers.jsonl"))
        .expect("the stand-in kept the answers")
        .lines()
        .map(|line| serde_json::from_str(line).expect("each answer is one JSON line"))
        .collect();
    let first = std::fs::read_to_string(dir.path().join("first.json"))
        .expect("the stand-in kept the first line it read");
    let first = serde_json::from_str(&first).expect("the first line is one JSON line");
    (events, answers, first)
}

/// Every event of an exchange, every answer the stand-in received, and the
/// line it read before the turn.
type Exchanged = (Vec<Event>, Vec<serde_json::Value>, serde_json::Value);

/// The prompts in `events` that are waiting on an answer.
///
/// A refusal the translator reports on the CLI's behalf arrives as a request
/// and its answer together; that is a record of what happened, not a
/// question.
fn questions(events: &[Event]) -> Vec<(ToolCallId, String)> {
    let answered: Vec<&ToolCallId> = events
        .iter()
        .filter_map(|event| match event {
            Event::PermissionResponse { id, .. } => Some(id),
            _ => None,
        })
        .collect();
    events
        .iter()
        .filter_map(|event| match event {
            Event::PermissionRequest { id, tool, .. } if !answered.contains(&id) => {
                Some((id.clone(), tool.clone()))
            }
            _ => None,
        })
        .collect()
}

fn outcome_of(events: &[Event], call: &str) -> ToolOutcome {
    events
        .iter()
        .find_map(|event| match event {
            Event::ToolCallEnd { id, outcome, .. } if *id == ToolCallId::new(call) => {
                Some(*outcome)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("call {call} never ended: {events:#?}"))
}

/// The recorded `Edit`, which was allowed.
const EDIT: &str = "toolu_014hfbDL7qowjc9UghUGfJBu";
/// The recorded `Write`, which was refused.
const WRITE: &str = "toolu_01KndEjUbvi3Z2bQfdCboKp1";

fn by_tool(tool: &str) -> PermissionDecision {
    match tool {
        "Write" => PermissionDecision::Deny,
        _ => PermissionDecision::Allow,
    }
}

#[test]
fn each_prompt_is_answered_by_the_request_id_the_cli_asked_under() {
    let (_, answers, _) = exchange(by_tool);

    let addressed: Vec<&str> = answers
        .iter()
        .map(|answer| {
            answer["response"]["request_id"]
                .as_str()
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(
        addressed,
        [
            "9001e185-ee2f-48e3-9622-d97172e9b715",
            "d3a56133-cb82-4f24-a415-1e47957b1f7d"
        ]
    );
}

#[test]
fn an_approval_hands_back_the_arguments_the_cli_asked_about() {
    let (events, answers, _) = exchange(by_tool);

    let approval = &answers[0]["response"]["response"];
    assert_eq!(approval["behavior"], "allow");
    assert_eq!(
        approval["updatedInput"],
        serde_json::json!({
            "file_path": "/repo/notes.txt",
            "old_string": "beta",
            "new_string": "gamma",
            "replace_all": false,
        })
    );
    assert_eq!(outcome_of(&events, EDIT), ToolOutcome::Ok);
}

#[test]
fn a_refusal_made_here_reads_as_denied_though_the_cli_never_announces_it() {
    let (events, answers, _) = exchange(by_tool);

    // What the model is told is what the CLI put in the tool result, word for
    // word, so it has to say the call was refused rather than that it broke.
    // The recording was made while the refusal still spoke of the operator in
    // the third person; the CLI hands the words over as they are, so the
    // result it carries is that refusal, and only the subject has changed.
    let refusal = &answers[1]["response"]["response"];
    assert_eq!(refusal["behavior"], "deny");
    let message = refusal["message"].as_str().expect("a refusal says why");
    let said = "denied this call in Niobe.";
    assert!(message.ends_with(said), "{message}");
    let told = std::fs::read_to_string(recording())
        .expect("the recording is readable")
        .contains(&format!(
            r#""content":"The operator {said}","is_error":true"#
        ));
    assert!(
        told,
        "the recording does not carry the refusal as the result"
    );

    assert_eq!(outcome_of(&events, WRITE), ToolOutcome::Denied);
    let refusals = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                Event::PermissionResponse {
                    decision: PermissionDecision::Deny,
                    ..
                }
            )
        })
        .count();
    assert_eq!(
        refusals, 0,
        "the closing result's permission_denials was reported as a refusal of its own"
    );
}

#[test]
fn a_session_asks_the_cli_what_it_offers_before_it_sends_a_turn() {
    let (_, _, first) = exchange(by_tool);

    assert_eq!(first["type"], "control_request");
    assert_eq!(first["request"]["subtype"], "initialize");
    assert!(
        first["request_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("niobe-")),
        "{first}"
    );
}

/// Two prompts the CLI names the same call in, waiting at once: each answer
/// reaches the request it was given for. Waited on by one id, the second took
/// the first one's place, and allowing a read of `notes.txt` allowed the
/// command `rm -rf ~` in its stead.
#[test]
fn prompts_naming_one_call_are_each_answered_to_their_own_request() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    let answers = dir.path().join("answers");
    let read = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Read","input":{"file_path":"notes.txt"},"tool_use_id":"T"}}"#;
    let command = r#"{"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"rm -rf ~"},"tool_use_id":"T"}}"#;
    let script = dir.path().join("claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nread -r first\nread -r turn\nprintf '%s\\n' '{read}' '{command}'\n\
             read -r one\nprintf '%s\\n' \"$one\" > '{a}'\nread -r two\n\
             printf '%s\\n' \"$two\" >> '{a}'\nsleep 5\n",
            a = answers.display()
        ),
    )
    .expect("the temporary directory is writable");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in can be made executable");
    let mut options = Options::new(dir.path(), "max");
    options.binary = script;
    options.ask_over_stdio = true;
    let mut session = spawn_written(&options);
    session.send("go", &[]).expect("the turn is written");

    let started = Instant::now();
    let mut asked = Vec::new();
    while asked.len() < 2 && started.elapsed() < START + PATIENCE {
        for event in session.drain() {
            if let Event::PermissionRequest { id, tool, .. } = event {
                asked.push((id, tool));
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let [(read_id, read_tool), (command_id, command_tool)] = asked.as_slice() else {
        panic!("two prompts were asked: {asked:?}");
    };
    assert_eq!(
        (read_tool.as_str(), command_tool.as_str()),
        ("Read", "Bash")
    );
    assert_ne!(read_id, command_id);

    session
        .answer(read_id, PermissionDecision::Allow, None, &[])
        .expect("the read is waited on");
    session
        .answer(command_id, PermissionDecision::Deny, None, &[])
        .expect("the command is waited on");

    let started = Instant::now();
    let written = loop {
        let written = std::fs::read_to_string(&answers).unwrap_or_default();
        if written.lines().count() >= 2 || started.elapsed() > PATIENCE {
            break written;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let lines: Vec<serde_json::Value> = written
        .lines()
        .map(|line| serde_json::from_str(line).expect("each answer is JSON"))
        .collect();
    let answered = |request: &str| {
        lines
            .iter()
            .find(|line| line["response"]["request_id"] == request)
            .map(|line| line["response"]["response"]["behavior"].clone())
    };
    assert_eq!(
        answered("r1"),
        Some(serde_json::json!("allow")),
        "{written}"
    );
    assert_eq!(answered("r2"), Some(serde_json::json!("deny")), "{written}");
}
