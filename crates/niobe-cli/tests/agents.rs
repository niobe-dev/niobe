// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A recorded session with sub-agents, folded through the bridge into the
//! shell and narrowed to one agent at a time: what the transcript then draws
//! is that agent's own messages and calls — the ones the CLI sent under its
//! `parent_tool_use_id` — and nothing of the session's or another agent's.
//!
//! This is the one place that can say so end to end: the bridge reads which
//! agent a message is from, and the shell draws by it.

#![allow(
    clippy::expect_used,
    reason = "test helpers: a failed expectation is the test failing"
)]

use niobe_bridge_claude::Translator;
use niobe_core::event::{AgentId, Event};
use niobe_tui::app::{App, Repo};
use niobe_tui::menu::Action;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const SUB_AGENTS: &str = include_str!("../../niobe-bridge-claude/tests/fixtures/sub-agents.jsonl");

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn narrowed_to_a_sub_agent_the_transcript_draws_its_messages_and_calls_alone() {
    let mut translator = Translator::new("max");
    let events: Vec<Event> = SUB_AGENTS
        .lines()
        .filter(|line| !line.trim().is_empty())
        .flat_map(|line| translator.line(line))
        .collect();
    let agents: Vec<AgentId> = events
        .iter()
        .filter_map(|event| match event {
            Event::AgentSpawn { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    let mut app = App::new(Repo::default());
    app.extend(&events);
    // Every call drawn, so each is an entry of its own to count: narrowed,
    // the calls that went as they should are otherwise summed up on a line.
    app.show_every_call();
    let everything = app.entries_shown().len();

    assert!(agents.len() >= 2, "the recording's agents: {agents:?}");
    for (at, agent) in agents.iter().enumerate() {
        let said: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::AssistantMessage {
                    text,
                    agent: Some(by),
                } if by == agent => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let calls = events
            .iter()
            .filter(|event| {
                matches!(event, Event::ToolCallStart { agent: Some(by), .. } if by == agent)
            })
            .count();

        app.perform(Action::OneAgent);
        for _ in at..agents.len() - 1 {
            app.on_key(key(KeyCode::Up));
        }
        app.on_key(key(KeyCode::Enter));
        let tag = app.only_agent_tag().expect("Enter narrows the transcript");
        let shown = app.entries_shown();

        assert!(
            shown
                .iter()
                .all(|entry| entry.agent.as_deref() == Some(&tag)),
            "{tag}: an entry of someone else's is drawn"
        );
        let drawn_said: Vec<&str> = shown
            .iter()
            .filter(|entry| entry.kind == niobe_tui::app::EntryKind::SubAgent)
            .map(|entry| entry.body.as_str())
            .collect();
        assert_eq!(drawn_said, said, "{tag}: what it said");
        let drawn_calls: usize = shown.iter().map(|entry| entry.calls.len()).sum();
        assert_eq!(drawn_calls, calls, "{tag}: its calls");
        assert!(calls + said.len() > 0, "{tag} did nothing in the recording");

        app.perform(Action::OneAgent);
        assert!(
            app.only_agent_tag().is_none(),
            "the key draws everything again"
        );
        assert_eq!(app.entries_shown().len(), everything);
    }
}

const RESUMED_AGENT: &str =
    include_str!("../../niobe-bridge-claude/tests/fixtures/resumed-agent.jsonl");

/// The screen `app` draws at 120×30, row by row.
fn screen(app: &mut App) -> String {
    screen_of(app, 30)
}

/// The screen `app` draws 120 wide and `height` high, row by row.
fn screen_of(app: &mut App, height: u16) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, height))
        .expect("a test backend cannot fail");
    terminal
        .draw(|frame| niobe_tui::ui::draw(frame, app))
        .expect("a test backend cannot fail");
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer.cell((x, y)).map_or(" ", |cell| cell.symbol()))
                .collect::<String>()
                + "\n"
        })
        .collect()
}

fn assert_snapshot(name: &str, frame: &str) {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(format!("{name}.txt"));
    if niobe_tui::snapshots::updating().unwrap_or_else(|refused| panic!("{refused}")) {
        std::fs::write(&path, frame).expect("the snapshot can be written");
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "no snapshot at {}: {error}\nrun `UPDATE_SNAPSHOTS=1 cargo test` to write one",
            path.display()
        )
    });
    assert_eq!(frame, expected, "the frame moved from {name}");
}

/// The recorded message that sets a finished agent to work again, which the
/// CLI carries as its text whole, its text cut short and its recipient
/// twice: summed up it is counted as a message sent, and drawn every call it
/// is one row naming the agent it went to, before its words, once.
#[test]
fn a_recorded_message_to_an_agent_is_counted_and_drawn_once_with_whom_it_went_to() {
    let mut translator = Translator::new("max");
    let events: Vec<Event> = RESUMED_AGENT
        .lines()
        .filter(|line| !line.trim().is_empty())
        .flat_map(|line| translator.line(line))
        .collect();
    let mut app = App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        ..Repo::default()
    });
    app.extend(&events);
    let tag = app
        .agent_tags()
        .first()
        .cloned()
        .expect("the recording spawns an agent");

    let summed = screen(&mut app);
    assert!(summed.contains("sent 1 message to an agent"), "{summed}");
    assert_snapshot("agent-messaged-120x30", &summed);

    app.show_every_call();
    let every = screen_of(&mut app, 60);
    let rows: Vec<&str> = every
        .lines()
        .filter(|line| line.contains("⚙ SendMessage"))
        .collect();
    assert_eq!(rows.len(), 1, "{every}");
    assert!(
        rows[0].contains(&format!("to {tag}: Now run the Bash command")),
        "{every}"
    );
    for repeated in ["content:", "message:", "recipient"] {
        assert!(!rows[0].contains(repeated), "{repeated} in {}", rows[0]);
    }
    assert_snapshot("agent-messaged-every-call-120x60", &every);
}
