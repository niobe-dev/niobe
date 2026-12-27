// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A sub-agent the agent started in the background, still at work after the
//! turn that started it ended, drawn as the shell draws it from the CLI's own
//! lines: the menu row and the foot of the transcript say it is at work until
//! it ends, rather than reading as an idle session.

#![allow(clippy::expect_used)]

use niobe_bridge_claude::Translator;
use niobe_tui::app::{App, Repo};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The recording; see the bridge's `tests/fixtures/README.md`. The first turn
/// ends at line 37 and the agent's `sleep` starts at line 39; the agent ends
/// at line 47, and the turn the CLI starts on its news ends at line 62.
const RECORDING: &str =
    include_str!("../../niobe-bridge-claude/tests/fixtures/background-agent-outlives-turn.jsonl");
const PROMPT: &str = "Start one sub-agent in the background, with run_in_background set, whose \
                      whole task is: run the shell command `sleep 25` with Bash, then reply with \
                      the single word: done. Do not wait for it. As soon as it has started, reply \
                      with the single word: started, and end your turn.";

/// The shell after the recording's first `lines` lines, the prompt typed
/// before the first.
fn shell_after(lines: usize) -> App {
    let mut translator = Translator::new("max");
    let mut app = App::new(Repo::default()).attached();
    for c in PROMPT.chars() {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.take_produced();
    for line in RECORDING.lines().take(lines) {
        for event in translator.line(line) {
            app.apply(&event);
        }
    }
    app
}

fn frame(app: &mut App) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).expect("a test backend");
    terminal
        .draw(|frame| niobe_tui::ui::draw(frame, app))
        .expect("a test backend draws");
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer.cell((x, y)).map_or(" ", |cell| cell.symbol()))
                .collect()
        })
        .collect()
}

#[test]
fn a_background_agent_at_work_after_its_turn_ended_is_shown_at_work() {
    let mut app = shell_after(39);

    let rows = frame(&mut app);

    assert!(rows[0].contains("● 1 agent at work"), "{}", rows[0]);
    let head = rows
        .iter()
        .position(|row| row.contains("⠋ 1 agent at work"))
        .unwrap_or_else(|| panic!("no head at the foot:\n{}", rows.join("\n")));
    assert!(
        rows[head + 1].contains("[•_•]") && rows[head + 1].contains("Sleep 25s"),
        "{}",
        rows.join("\n")
    );
}

#[test]
fn once_the_background_agent_has_ended_the_session_is_idle_again() {
    let mut app = shell_after(RECORDING.lines().count());

    let rows = frame(&mut app);

    assert!(rows[0].contains("○ idle"), "{}", rows[0]);
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("at work") || row.contains("[•_•]")),
        "{}",
        rows.join("\n")
    );
}
