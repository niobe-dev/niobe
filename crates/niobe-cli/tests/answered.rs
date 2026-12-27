// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A question the operator sent while the agent worked, drawn as the shell
//! draws it: the recording is the bridge's, the keys the operator's, so this
//! is the one place the path from the CLI's line to the transcript entry is
//! walked whole.

#![allow(clippy::expect_used)]

use niobe_bridge_claude::Translator;
use niobe_core::event::Event;
use niobe_tui::app::{App, EntryKind, Repo};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The recording, and the line before which the operator sent each prompt:
/// the first before anything, the question while the first of the four
/// shell commands ran, which is where the CLI said it queued it. See the
/// bridge's `tests/fixtures/README.md`.
const RECORDING: &str =
    include_str!("../../niobe-bridge-claude/tests/fixtures/question-answered-while-working.jsonl");
const PROMPTS: [(usize, &str); 2] = [
    (
        0,
        "Start two sub-agents in parallel, each in the background: one counts the lines of \
         every .py file here, the other lists every TODO comment. Then, while they run, run \
         these four shell commands yourself, one after another and not in the background, each \
         as its own call: python3 -c \"import time; time.sleep(12)\" four times. Only after all \
         four, give me one short summary of everything.",
    ),
    (
        98,
        "are the subagents running truly in parallel, or they're conflicting for resources?",
    ),
];
const ANSWER: &str = "Both reads ran fully in parallel and finished in about 5.7s and 4.3s; \
                      I'm continuing with the remaining three.";

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
}

/// The session run live, and every event it would keep, in order.
fn live() -> (App, Vec<Event>) {
    let mut translator = Translator::new("max");
    let mut app = App::new(Repo::default()).attached();
    let mut kept = Vec::new();
    for (n, line) in RECORDING.lines().enumerate() {
        for (_, prompt) in PROMPTS.iter().filter(|(at, _)| *at == n) {
            typed(&mut app, prompt);
            kept.extend(app.take_produced());
        }
        for event in translator.line(line) {
            app.apply(&event);
            kept.push(event);
        }
        kept.extend(app.take_produced());
    }
    (app, kept)
}

/// What the transcript draws after the question: who said each thing, and
/// what.
fn after_the_question(app: &App) -> Vec<(EntryKind, String)> {
    let entries = app.entries();
    let asked = entries
        .iter()
        .position(|entry| entry.kind == EntryKind::User && entry.body == PROMPTS[1].1)
        .expect("the question is in the transcript");
    entries[asked + 1..]
        .iter()
        .filter(|entry| entry.kind != EntryKind::Tool && !matches!(entry.kind, EntryKind::Turn(_)))
        .map(|entry| (entry.kind, entry.body.clone()))
        .collect()
}

#[test]
fn a_question_answered_in_the_agents_notes_between_calls_is_drawn_as_its_reply() {
    let (app, _) = live();

    let said = after_the_question(&app);

    assert_eq!(
        said.first(),
        Some(&(EntryKind::Agent, ANSWER.to_owned())),
        "{said:#?}"
    );
    assert!(
        !said.iter().any(|(kind, _)| *kind == EntryKind::Narration),
        "the answer is drawn once, as the reply: {said:#?}"
    );
    assert!(
        !app.entries()
            .iter()
            .any(|entry| entry.body.contains("without a reply")),
        "the turn replied"
    );
}

#[test]
fn the_answer_reads_back_as_it_was_drawn_live() {
    let (ran, kept) = live();
    let mut back = App::new(Repo::default()).attached();

    for event in &kept {
        back.apply(event);
    }

    assert_eq!(after_the_question(&back), after_the_question(&ran));
}
