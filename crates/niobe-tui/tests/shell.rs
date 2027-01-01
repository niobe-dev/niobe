// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The shell, rendered.
//!
//! The shell must render at 80x24 and at 200x60 and redraw smoothly on resize.
//! Both sizes are drawn into a [`TestBackend`] and compared against a committed
//! picture of the screen, so a layout change has to be looked at rather than
//! merely compiled. Regenerate with `UPDATE_SNAPSHOTS=1 cargo test`.
//!
//! A theme changes no character on screen but the line the focused pane is
//! drawn in, so its pictures are of the colours instead: `<theme>-*` is a
//! legend of every style the frame used and a map of which cell got which, and
//! `<theme>-truecolor-*` is the same on a terminal that draws 24-bit colour.
//! The text pictures stay in the default theme, which is what keeps one
//! committed picture of the layout rather than one per palette.
//!
//! How long a redraw takes is measured in `frame_budget.rs`, a binary of its
//! own, because the tests here run in parallel and would share its cores.

#![allow(
    clippy::expect_used,
    reason = "test helpers: a failed expectation is the test failing"
)]

mod common;

use std::path::PathBuf;
use std::time::Duration;

use common::{
    PLACEHOLDER, activity_pane, at_work, metered_session, paint, running_session, screen,
    session_whose_turn_total_differs, session_with_a_long_write, session_with_a_markdown_reply,
    session_with_a_tab_indented_reply, session_with_finished_turns, session_with_four_agents,
    session_with_test_records, session_with_two_agents_at_work, session_with_work_of_mixed_widths,
    sharp_picture, style_at, styles, styles_at, svg, unmetered_session,
};
use niobe_core::event::{
    AgentId, Backend, CompactTrigger, Event, Mode, PermissionDecision, Usage, UsageWindow,
    UsageWindows,
};
use niobe_core::resources::{AgentProcess, Cpu, Disk, Memory, Reading};
use niobe_core::{Action, FailedTests, Proposal, TestCounts, TestRunRecord};
use niobe_tui::app::{App, Pane, Repo, Section, SelectedProfile};
use niobe_tui::theme::{Depth, Theme, builtins, classic, cyber, neo, nexus, stellar};
use ratatui::style::{Color, Style};

/// What the bridge reads a shell call's arguments as: the command, and no
/// other argument.
fn ran(command: &str) -> Option<Proposal> {
    Some(Proposal::new(
        Action::Command {
            command: command.to_owned(),
        },
        ["command"],
    ))
}

/// The same session, stopped on a permission prompt it is waiting on.
///
/// The prompt is the `control_request` of
/// `niobe-bridge-claude/tests/fixtures/stream-json.jsonl`, translated: the
/// bridge's own tests assert that the recorded line becomes exactly this
/// event, so the question is driven by a recording without this crate being able
/// to name a bridge.
pub fn session_waiting_on_a_prompt() -> App {
    let mut app = running_session();
    app.apply(&Event::PermissionRequest {
        id: "toolu_read".into(),
        tool: "Read".to_owned(),
        input: r#"{"file_path":"/repo/notes.txt"}"#.to_owned(),
        target: Some("/repo/notes.txt".to_owned()),
        proposal: None,
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    app
}

/// A question about a skill says which skill, what it is — the first line
/// of the backend's description of it, not the rest, which is written for
/// the agent — and what it is handed; it shows none of the arguments again
/// by key, and offers to always allow that skill, the rule the CLI itself
/// suggests, or every skill, each said as such.
#[test]
fn a_question_about_a_skill_says_which_skill_and_what_it_is_for() {
    use niobe_core::{Action, Proposal};

    let mut app = running_session();
    app.apply(&Event::PermissionRequest {
        id: "toolu_skill".into(),
        tool: "Skill".to_owned(),
        input: r#"{"args":"price of haiku","skill":"claude-api"}"#.to_owned(),
        target: Some("claude-api".to_owned()),
        proposal: Some(Proposal::new(
            Action::Skill {
                name: "claude-api".to_owned(),
                asked: "price of haiku".to_owned(),
                about: Some(
                    "Reference for the Claude API / Anthropic SDK.\nTRIGGER — read FIRST."
                        .to_owned(),
                ),
            },
            ["skill", "args"],
        )),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    let frame = screen(&mut app, 120, 40);
    for words in [
        "to use skill claude-api",
        "Reference for the Claude API / Anthropic SDK.",
        "for: price of haiku",
        "Always allow skill claude-api",
        "Always allow every skill",
    ] {
        assert!(frame.contains(words), "{words:?} in:\n{frame}");
    }
    for words in ["to run Skill", "TRIGGER", "args:", "skill:", "this target"] {
        assert!(!frame.contains(words), "{words:?} in:\n{frame}");
    }
    let ask = app.asking().expect("the question waits");
    assert_eq!(
        ask.target_rule().map(|rule| rule.to_string()).as_deref(),
        Some("Skill(claude-api)")
    );
}

/// A turn that spent far more than the turns before it is called out nowhere:
/// what it took is in the figures, and a line saying it was heavy decides
/// nothing for the operator. The Changes pane lists what the turn changed
/// with its counts and no tag but `new`, however it was changed.
#[test]
fn a_heavy_turn_is_not_called_out_and_its_changes_are_listed_with_their_counts() {
    use niobe_tui::app::WorkingFile;

    let file = |path: &str, added, removed| WorkingFile {
        path: path.to_owned(),
        was: None,
        added: Some(added),
        removed: Some(removed),
        new: false,
    };
    let read = |working: Vec<WorkingFile>| Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        read: true,
        working,
        ..Repo::default()
    };
    let mut app = App::new(read(Vec::new()));
    for (step, (prompt, input)) in [
        ("read it", 1_000_u64),
        ("go on", 1_200),
        ("now fix it", 5_000),
    ]
    .into_iter()
    .enumerate()
    {
        app.apply(&Event::UserMessage {
            text: prompt.to_owned(),
        });
        app.apply(&Event::Usage(Usage {
            input,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: "opus-5".to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        }));
        app.apply(&Event::TurnEnded);
        let mut after = vec![file("notes.md", 5, 0)];
        if step == 2 {
            after.push(file("src/main.rs", 2, 2));
        }
        app.set_repo(read(after));
    }

    let frame = screen(&mut app, 200, 60);
    let row = |path: &str| {
        frame
            .lines()
            .find(|line| line.contains(path))
            .unwrap_or_else(|| panic!("no row for {path}:\n{frame}"))
            .to_owned()
    };
    assert!(row("main.rs").contains("+2 −2"), "{frame}");
    assert!(!frame.contains("by shell"), "{frame}");
    assert!(!frame.contains("“now fix it”"), "{frame}");
    assert!(!frame.contains("average turn"), "{frame}");
}

fn empty_session() -> App {
    App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        ..Repo::default()
    })
}

/// The line the default theme draws the pane with the keyboard in, glyph by
/// glyph, so the tests that find a pane by its border read as the frame does.
/// [`the_focus_glyphs_are_the_default_themes`] keeps them honest.
const FOCUS_TOP_LEFT: char = '┏';
const FOCUS_TOP_RIGHT: char = '┓';
const FOCUS_BOTTOM_LEFT: char = '┗';
const FOCUS_SIDE: char = '┃';
const FOCUS_EDGE: char = '━';

#[test]
fn the_focus_glyphs_are_the_default_themes() {
    let line = Theme::default().border_focus.to_border_set();
    for (glyph, drawn) in [
        (FOCUS_TOP_LEFT, line.top_left),
        (FOCUS_TOP_RIGHT, line.top_right),
        (FOCUS_BOTTOM_LEFT, line.bottom_left),
        (FOCUS_SIDE, line.vertical_left),
        (FOCUS_EDGE, line.horizontal_top),
    ] {
        assert_eq!(glyph.to_string(), drawn);
    }
}

fn snapshot_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(format!("{name}.txt"))
}

/// Compares a frame against its committed picture, or writes one when asked.
fn assert_snapshot(name: &str, screen: &str) {
    let path = snapshot_path(name);
    let screen = format!("{screen}\n");

    if niobe_tui::snapshots::updating().unwrap_or_else(|refused| panic!("{refused}")) {
        std::fs::write(&path, &screen).expect("the snapshot directory is committed");
        return;
    }

    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "no snapshot at {}: {e}\nrun `UPDATE_SNAPSHOTS=1 cargo test` to write one",
            path.display()
        )
    });

    assert_eq!(
        screen,
        expected,
        "the shell no longer draws what {} records; look at the frame and, if it is \
         right, run `UPDATE_SNAPSHOTS=1 cargo test`",
        path.display()
    );
}

#[test]
fn every_theme_paints_the_shell_at_both_sizes() {
    for theme in builtins() {
        let name = theme.name.to_lowercase();
        for (width, height) in [(80, 24), (200, 60)] {
            assert_snapshot(
                &format!("{name}-{width}x{height}"),
                &paint(&mut running_session().with_theme(theme), width, height),
            );
        }
    }
}

/// The pictures the README shows, one per theme at 120x30, each drawn as a
/// terminal that draws 24-bit colour draws it, in the theme's own values.
/// Written by the harness rather than captured, so the front page cannot show
/// a shell the code no longer draws; regenerated with the other pictures by
/// `UPDATE_SNAPSHOTS=1`.
#[test]
fn every_theme_has_the_picture_the_readme_shows() {
    for theme in builtins() {
        let name = theme.name.to_lowercase();
        let picture = svg(
            &mut running_session()
                .with_depth(Depth::TrueColour)
                .with_theme(theme),
            120,
            30,
        );
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/snapshots")
            .join(format!("{name}-120x30.svg"));
        if niobe_tui::snapshots::updating().unwrap_or_else(|refused| panic!("{refused}")) {
            std::fs::write(&path, &picture).expect("the snapshot directory is committed");
            continue;
        }
        let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "no picture at {}: {e}\nrun `UPDATE_SNAPSHOTS=1 cargo test` to write one",
                path.display()
            )
        });
        assert!(
            picture == expected,
            "the README's picture {} no longer shows what the shell draws; look at it and, \
             if it is right, run `UPDATE_SNAPSHOTS=1 cargo test`",
            path.display()
        );
    }
}

/// What the agent says reads brighter than what it ran: in every theme and
/// at every depth, what a call does is drawn in the dim colour, the reply in
/// the body text's, and the operator's prompt in their own colour, so the
/// three are told apart at a glance.
#[test]
fn every_theme_draws_the_calls_dimmer_than_the_reply_and_the_prompt_apart() {
    for theme in builtins() {
        for depth in [Depth::Sixteen, Depth::TrueColour] {
            let palette = theme.at(depth);
            let mut app = running_session().with_depth(depth).with_theme(theme);
            let fg = |style: Option<ratatui::style::Style>| style.and_then(|style| style.fg);
            let name = palette.name;
            assert_eq!(
                fg(style_at(&mut app, 200, 60, "Read 3 files")),
                Some(palette.dim),
                "{name} at {depth:?}: the line a run of calls is summed up on"
            );
            app.show_every_call();
            assert_eq!(
                fg(style_at(&mut app, 200, 60, "Reading catalog/fetch.ts")),
                Some(palette.fg),
                "{name} at {depth:?}: the reply"
            );
            assert_eq!(
                fg(style_at(
                    &mut app,
                    200,
                    60,
                    "catalog/fetch.ts, catalog/cache.ts"
                )),
                Some(palette.dim),
                "{name} at {depth:?}: what a group of calls does"
            );
            assert_eq!(
                fg(style_at(&mut app, 200, 60, "catalog/fetch.ts    ")),
                Some(palette.dim),
                "{name} at {depth:?}: what one call of the group does"
            );
            assert_eq!(
                fg(style_at(&mut app, 200, 60, "npm test  ")),
                Some(palette.dim),
                "{name} at {depth:?}: the program a failed call ran"
            );
            assert_eq!(
                fg(style_at(&mut app, 200, 60, "✗ Bash")),
                Some(palette.del),
                "{name} at {depth:?}: a failed call keeps its failure colour"
            );
            let prompt = styles_at(&mut app, 200, 60, "add etag support");
            assert_eq!(
                fg(prompt.last().copied()),
                Some(palette.user),
                "{name} at {depth:?}: the prompt, under the pane's title that repeats it"
            );
        }
    }
}

/// The operator's prompt is drawn as a messenger draws the message one sends:
/// on the right, in a bubble of a colour of its own with square corners and
/// a shadow, the words in the operator's colour, and no name over it — whose
/// words they are is what the bubble says.
#[test]
fn a_prompt_is_drawn_as_a_message_bubble_on_the_right() {
    let prompt = "and update the docs too";
    let sent = || {
        let mut app = running_session();
        app.apply(&Event::TurnEnded);
        app.apply(&Event::UserMessage {
            text: prompt.to_owned(),
        });
        app
    };

    let frame = screen(&mut sent(), 120, 30);
    assert!(!frame.contains("> you"), "{frame}");
    let rows: Vec<&str> = frame.lines().collect();
    let at = rows
        .iter()
        .position(|row| row.contains(prompt))
        .expect("the prompt is on screen");
    // One cell of the bubble on either side of the words, then the column
    // its shadow falls in against the transcript's right edge, by the pane's
    // border or the scrollbar on it.
    assert!(
        ends_at_the_edge(rows[at], &format!("{prompt}  ")),
        "{frame}"
    );
    let column = rows[at].find(prompt).expect("the prompt's row holds it");
    let top = rows[at - 1];
    let bottom = rows[at + 1];
    // Square corners: the top and the bottom run straight from the
    // bubble's first column to its last, with no quarter block notching it.
    assert_eq!(top.get(column - 1..column + 5), Some("▄▄"), "{frame}");
    assert_eq!(bottom.get(column - 1..column + 5), Some("▀▀"), "{frame}");
    assert_eq!(top.get(column - 2..column - 1), Some(" "), "{frame}");
    assert!(!frame.contains(['▗', '▖', '▝', '▘']), "{frame}");
    assert!(ends_at_the_edge(top, "▄ "), "{frame}");
    assert!(ends_at_the_edge(bottom, "▀ "), "{frame}");
    assert_snapshot("prompt-bubble-120x30", &frame);

    for theme in builtins() {
        for depth in [Depth::Sixteen, Depth::TrueColour] {
            let palette = theme.at(depth);
            let name = palette.name;
            let mut app = sent().with_depth(depth).with_theme(theme);
            let style = style_at(&mut app, 120, 30, prompt).expect("the prompt is drawn");
            assert_eq!(style.fg, Some(palette.user), "{name} at {depth:?}");
            assert_eq!(style.bg, Some(palette.user_bg), "{name} at {depth:?}");
            assert_eq!(
                style_at(&mut app, 120, 30, "▄▄▄").and_then(|style| style.fg),
                Some(palette.user_bg),
                "{name} at {depth:?}: the bubble's top"
            );
            let beside = style_at(&mut app, 120, 30, "▀▀▀ ").map(|style| style.bg);
            assert_eq!(
                beside,
                Some(Some(palette.shadow)),
                "{name} at {depth:?}: the shadow under the bubble"
            );
        }
    }
}

/// Whether `row` has `said`, where it last appears, against the transcript's
/// right edge: followed by the one cell of margin the session pane keeps
/// inside its border, and then that border, or the scrollbar drawn on it.
fn ends_at_the_edge(row: &str, said: &str) -> bool {
    row.rsplit_once(said)
        .is_some_and(|(_, after)| after.starts_with(" ┃") || after.starts_with(" █"))
}

/// A notice the backend sends — a background command that finished — is the
/// session's own, and is drawn with its mark and no name over it, as the
/// session's replies are.
#[test]
fn a_notice_is_drawn_with_no_name_over_it() {
    let said = "the image was too large to attach and was left out";
    let mut app = running_session();
    app.apply(&Event::Notice {
        message: said.to_owned(),
    });
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains(&format!("· {said}")), "{frame}");
    assert!(!frame.contains("· claude"), "{frame}");
}

/// A command the backend ran in the background ending is drawn only where
/// it failed, and then as one dim row of the shell's, never in the colour
/// the agent's words are drawn in; one that finished or was stopped is no
/// row until every call is drawn.
#[test]
fn a_background_command_that_failed_is_one_dim_row_and_one_that_finished_none() {
    use niobe_core::event::{CommandEnd, CommandEnded};
    let ended = |command: &str, how, exit_code| Event::BackgroundCommandEnded {
        id: command.into(),
        ended: Some(CommandEnded {
            command: command.to_owned(),
            how,
            exit_code,
        }),
    };
    let failed = "the background command `cargo test` failed with exit code 101";
    let finished = "the background command `npm run dev` finished with exit code 0";
    let session = || {
        let mut app = running_session();
        app.apply(&ended("npm run dev", CommandEnd::Finished, Some(0)));
        app.apply(&ended("cargo test", CommandEnd::Failed, Some(101)));
        app
    };

    let frame = screen(&mut session(), 120, 30);
    assert!(frame.contains(&format!("· {failed}")), "{frame}");
    assert!(!frame.contains(finished), "{frame}");
    for theme in builtins() {
        for depth in [Depth::Sixteen, Depth::TrueColour] {
            let palette = theme.at(depth);
            let mut app = session().with_depth(depth).with_theme(theme);
            let fg = style_at(&mut app, 120, 30, failed).and_then(|style| style.fg);
            assert_eq!(fg, Some(palette.dim), "{}", palette.name);
        }
    }

    let mut every = session();
    every.show_every_call();
    let frame = screen(&mut every, 120, 30);
    assert!(frame.contains(&format!("· {finished}")), "{frame}");
    assert!(frame.contains(&format!("· {failed}")), "{frame}");
}

/// A prompt sent while the agent is at work waits for the agent to take it
/// in, and is drawn so: dim, with a line under its bubble saying it is
/// queued. Taken in, it is drawn as every other prompt is, in the operator's
/// colour.
#[test]
fn a_prompt_sent_while_the_agent_works_is_drawn_queued_until_taken_in() {
    let waiting = "and update the docs too";
    let queued = || {
        let mut app = running_session();
        assert!(app.session().turn_running(), "the agent is at work");
        app.apply(&Event::UserMessage {
            text: waiting.to_owned(),
        });
        app
    };

    let frame = screen(&mut queued(), 120, 30);
    assert!(
        frame
            .lines()
            .any(|row| ends_at_the_edge(row, "queued — the agent has not taken it in yet")),
        "{frame}"
    );
    assert!(!frame.contains("> you"), "{frame}");
    assert_snapshot("queued-prompt-120x30", &frame);

    for theme in builtins() {
        for depth in [Depth::Sixteen, Depth::TrueColour] {
            let palette = theme.at(depth);
            let name = palette.name;
            let fg = |style: Option<ratatui::style::Style>| style.and_then(|style| style.fg);
            let mut app = queued().with_depth(depth).with_theme(theme);
            assert_eq!(
                fg(style_at(&mut app, 120, 30, waiting)),
                Some(palette.dim),
                "{name} at {depth:?}: the queued prompt"
            );
            assert_eq!(
                fg(style_at(&mut app, 120, 30, "queued — ")),
                Some(palette.dim),
                "{name} at {depth:?}: what the queued prompt waits on"
            );
            app.apply(&Event::PromptTaken);
            assert_eq!(
                fg(style_at(&mut app, 120, 30, waiting)),
                Some(palette.user),
                "{name} at {depth:?}: the prompt taken in"
            );
            let frame = screen(&mut app, 120, 30);
            assert!(!frame.contains("queued"), "{name}: {frame}");
        }
    }
}

/// On a terminal that says it draws 24-bit colour, a designed theme is drawn
/// in its design's own values: the committed picture is the colours the
/// design names, cell by cell.
#[test]
fn the_designed_themes_paint_their_own_colours_on_a_deep_terminal() {
    for theme in [cyber(), neo(), stellar(), nexus()] {
        let name = theme.name.to_lowercase();
        assert_snapshot(
            &format!("{name}-truecolor-120x30"),
            &paint(
                &mut running_session()
                    .with_depth(Depth::TrueColour)
                    .with_theme(theme),
                120,
                30,
            ),
        );
    }
}

/// Every colour a frame is drawn in, foreground and background, cell by cell.
fn colours_drawn(app: &mut App) -> Vec<Color> {
    styles(app, 120, 30)
        .into_iter()
        .flat_map(|style| [style.fg, style.bg])
        .flatten()
        .collect()
}

/// A terminal that cannot draw 24-bit colour is never sent one: every theme,
/// the designed ones included, falls back to its sixteen-colour table, and a
/// frame of it is drawn in nothing else.
#[test]
fn a_terminal_without_truecolor_is_drawn_in_the_sixteen_names_only() {
    for theme in builtins() {
        let mut app = session_waiting_on_a_prompt()
            .with_depth(Depth::Sixteen)
            .with_theme(theme);
        for colour in colours_drawn(&mut app) {
            assert!(
                !matches!(colour, Color::Rgb(..) | Color::Indexed(_)),
                "{}: {colour:?} reached a sixteen-colour terminal",
                theme.name
            );
        }
    }
}

/// And a designed theme on a deep terminal draws nothing in a named colour,
/// which a user's own scheme would repaint under the design.
#[test]
fn a_designed_theme_on_a_deep_terminal_draws_every_cell_in_its_design() {
    for theme in [cyber(), neo(), stellar(), nexus()] {
        let mut app = session_waiting_on_a_prompt()
            .with_depth(Depth::TrueColour)
            .with_theme(theme);
        for colour in colours_drawn(&mut app) {
            assert!(
                matches!(colour, Color::Rgb(..)),
                "{}: {colour:?} is drawn in a named colour",
                theme.name
            );
        }
    }
}

/// A tenth of a cent per thousand tokens, so the figure the pane draws is one
/// the test worked out rather than one the price table did.
#[derive(Debug)]
struct ATenthOfACentPerThousand;

impl niobe_tui::Prices for ATenthOfACentPerThousand {
    fn estimate(&self, usage: &niobe_core::event::Usage) -> Option<f64> {
        Some(usage.tokens() as f64 / 1_000.0 * 0.001)
    }
}

/// The Usage pane's cost figure is what the shell is for, so it has to reach
/// the screen and not merely the label function. The
/// recorded session reports tokens and no money, which without a price sheet
/// reads `unpriced`; with one it reads the estimate, marked as one.
#[test]
fn a_price_sheet_puts_a_running_figure_in_the_cost_pane() {
    let without = screen(&mut metered_session(), 120, 40);
    assert!(
        without.contains("≥$0.04"),
        "with nothing to value the rest, the figure is a floor:\n{without}"
    );

    let mut priced = metered_session().with_prices(Box::new(ATenthOfACentPerThousand));
    let totals = priced.session().totals().clone();
    let owed: u64 = totals
        .unsettled
        .values()
        .map(|owed| owed.total().tokens())
        .sum();
    let expected = totals.reported_cost_usd + owed as f64 / 1_000.0 * 0.001;

    let frame = screen(&mut priced, 120, 40);
    // 30,420 tokens owed for, at a tenth of a cent per thousand, is $0.03042
    // on top of the $0.04 the recording reported: $0.07042, to the cent.
    assert_eq!(owed, 30_420);
    assert_eq!(
        format!("~${expected:.2}"),
        "~$0.07",
        "${:.5} reported plus {owed} tokens owed for",
        totals.reported_cost_usd
    );
    assert!(frame.contains("~$0.07"), "{frame}");
    assert!(
        !frame.contains("≥$"),
        "a valued turn is an estimate, not a floor:\n{frame}"
    );
}

/// A finished turn draws no rule under it: the conversation reads on from
/// one prompt to the next, and what a turn spent is the Usage pane's to say.
#[test]
fn a_finished_turn_draws_no_rule_under_it() {
    for (width, height, name) in [(120, 30, "turns-120x30"), (80, 24, "turns-80x24")] {
        let frame = screen(&mut session_with_finished_turns(), width, height);
        assert!(!frame.contains("── turn"), "{frame}");
        assert!(!frame.contains(" tok · "), "{frame}");
        assert_snapshot(name, &frame);
    }
}

/// A conversation started over is a new session: the frame after the clear
/// holds nothing of what came before it — the transcript, the turn numbers,
/// the title, the error count, the model rows — and the plan's windows stay.
#[test]
fn a_cleared_conversation_is_drawn_as_a_new_session() {
    let usage = |model: &str| {
        Event::Usage(Usage {
            input: 500,
            output: 100,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: model.to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        })
    };
    let mut app = session_with_finished_turns();
    for event in [
        Event::Titled {
            title: "Cached manifests".to_owned(),
        },
        Event::Error {
            message: "rate limited".to_owned(),
            fatal: false,
        },
        usage("haiku-4-5"),
    ] {
        app.apply(&event);
    }
    let before = screen(&mut app, 120, 30);
    assert!(before.contains("Cached manifests"), "{before}");
    assert!(before.contains("haiku-4-5"), "{before}");
    assert!(before.contains("1 error"), "{before}");

    app.apply(&Event::UserMessage {
        text: "/clear".to_owned(),
    });
    app.apply(&Event::Cleared);
    app.apply(&Event::TurnEnded);
    let between = screen(&mut app, 120, 30);
    assert!(
        !between.contains("cache hit"),
        "no token is counted:\n{between}"
    );
    assert!(!between.contains("haiku-4-5"), "{between}");
    assert_snapshot("cleared-before-a-request-120x30", &between);

    for event in [
        Event::UserMessage {
            text: "where was I?".to_owned(),
        },
        Event::AssistantMessage {
            text: "A new conversation.".to_owned(),
            agent: None,
        },
        usage("sonnet-5"),
        Event::TurnEnded,
    ] {
        app.apply(&event);
    }
    let after = screen(&mut app, 120, 30);
    assert_eq!(
        app.session().turns().len(),
        1,
        "the new session counts its turns from the clear"
    );
    assert!(!after.contains("Cached manifests"), "{after}");
    assert!(!after.contains("keep the cached copy"), "{after}");
    assert!(!after.contains("haiku-4-5"), "{after}");
    assert!(!after.contains("error"), "{after}");
    assert!(after.contains("sonnet-5"), "{after}");
    assert!(after.contains("5h"), "{after}");
    assert_snapshot("cleared-then-a-turn-120x30", &after);
}

/// A turn whose CLI total came to more than its messages reported says so
/// in words in the transcript, with the turn, the time, the CLI's session and
/// the reply that never said what it finished at under it; and the Usage pane
/// reads each model's count as the floor it then is, with no row of its own.
#[test]
fn a_turn_total_beyond_its_messages_is_a_notice_with_its_detail_and_a_floor_in_the_pane() {
    let frame = screen(&mut session_whose_turn_total_differs(), 200, 60);
    for shown in [
        "The CLI counted 120891 tokens for this turn beyond what its messages reported.",
        "turn 1 · 13:49 · CLI session 506fa4fd-8719-4564-8c62-5c6ae4b1a471",
        "no final count: msg_011Cfh9DZarQmXXnvywwTKDD (request",
        " ≥369k",
    ] {
        assert!(frame.contains(shown), "{shown} is not on screen:\n{frame}");
    }
    assert!(!frame.contains("not per message"), "{frame}");
    assert!(!frame.contains("! error"), "{frame}");
    assert_snapshot("turn-total-differs-200x60", &frame);
}

/// Two sub-agents of one kind at work at once: each of their calls is named
/// by the agent's tag, numbered because the two are of one kind, two agents'
/// calls to one tool stay two rows, and what an agent says is drawn under its
/// own tag rather than as the session's.
#[test]
fn whose_each_row_is_shows_where_two_agents_calls_interleave() {
    let mut app = session_with_two_agents_at_work();
    app.show_every_call();
    let frame = screen(&mut app, 120, 30);
    for row in [
        "deep1 catalog/fetch.py",
        "deep2 catalog/cache.py",
        "deep1 catalog/etag.py",
        "↳ deep2",
    ] {
        assert!(frame.contains(row), "{row} is not on screen:\n{frame}");
    }
    assert_snapshot("agents-120x30", &frame);
}

/// Summed up, the transcript leaves what each sub-agent said and called to
/// the view narrowed to it, and each agent at work is listed once, at the
/// foot: the hand-off is a count on the line of what the session did.
#[test]
fn summed_up_an_agent_at_work_is_listed_once_at_the_foot() {
    let frame = screen(&mut session_with_two_agents_at_work(), 120, 30);
    assert!(frame.contains("  Started 2 agents "), "{frame}");
    assert!(!frame.contains("Agent ×2"), "{frame}");
    for task in ["Review fetch", "Review cache"] {
        let named = |line: &&str| line.contains(task) && !line.contains("in parallel");
        let rows: Vec<&str> = frame.lines().filter(named).collect();
        assert_eq!(rows.len(), 1, "{task} is listed once:\n{frame}");
        assert!(rows[0].contains("[•_•] deep"), "{frame}");
    }
    assert!(frame.contains("Both reviewers are working."), "{frame}");
    for row in ["↳ deep1", "↳ deep2", "deep1 catalog/fetch.py"] {
        assert!(!frame.contains(row), "{row} is on screen:\n{frame}");
    }
    assert_snapshot("agents-summed-120x30", &frame);
}

/// Everything at work at the foot keeps its figures in columns that start on
/// one cell on every row, whatever width of characters the text before them
/// holds: each row's time ends where every other's does — the sub-agents',
/// the agent process's and the shell command's alike — and each agent's
/// model starts where every other's does.
#[test]
fn the_work_at_the_foot_keeps_its_columns_whatever_the_width_of_its_text() {
    use unicode_segmentation::UnicodeSegmentation;
    let mut app = session_with_work_of_mixed_widths();
    let frame = screen(&mut app, 200, 30);
    // The session pane's own text on a foot row, between its borders.
    let inside = |line: &str| -> Option<String> {
        let mut parts = line.split('┃');
        parts.next()?;
        parts.next().map(str::to_owned)
    };
    let rows: Vec<String> = frame
        .lines()
        .filter_map(inside)
        .filter(|row| row.trim_start().starts_with(['├', '└']))
        .collect();
    let agents: Vec<&String> = rows.iter().filter(|row| row.contains("[•_•]")).collect();
    assert_eq!(rows.len(), 5, "{frame}");
    assert_eq!(agents.len(), 4, "three sub-agents and a process:\n{frame}");
    assert!(rows.iter().any(|row| row.contains("$ echo 日")), "{frame}");

    // A picture of the screen holds a cell's symbol per cell, the second
    // cell of a wide character among them, so a row's cells are its
    // graphemes.
    let cells = |text: &str| text.graphemes(true).count();
    let cell_of = |row: &str, at: usize| cells(&row[..at]);
    let time_ends: Vec<usize> = rows.iter().map(|row| cells(row.trim_end())).collect();
    assert!(
        time_ends.windows(2).all(|pair| pair[0] == pair[1]),
        "{time_ends:?}\n{frame}"
    );
    let starts = |find: &dyn Fn(&str) -> Option<usize>| -> Vec<usize> {
        agents
            .iter()
            .map(|row| {
                find(row)
                    .map(|at| cell_of(row, at))
                    .expect("drawn on every agent's row")
            })
            .collect()
    };
    let models = starts(&|row| {
        ["opus", "sonnet", "haiku"]
            .iter()
            .filter_map(|family| row.find(family))
            .min()
    });
    assert!(
        models.windows(2).all(|pair| pair[0] == pair[1]),
        "the model starts at {models:?}:\n{frame}"
    );
    assert!(
        agents.iter().all(|row| !row.contains(" call")),
        "a row counts its agent's calls:\n{frame}"
    );
    assert_snapshot("work-mixed-widths-200x30", &frame);
}

/// Four agents set to work by one prompt: the turn counts the hand-off, each
/// agent still at work is listed once, at the foot — on the words it
/// described its command with, or on the programs that command runs where
/// nothing else is known — and each that stopped is
/// one row in the turn saying how, with its calls and how long it ran — no
/// row of the hand-off naming them again, and none of their calls.
#[test]
fn four_agents_at_work_are_listed_at_the_foot_and_each_end_is_one_row() {
    let mut app = session_with_four_agents();
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("  Started 4 agents "), "{frame}");
    assert!(!frame.contains("Agent ×4"), "{frame}");
    let named = |task: &str| -> Vec<String> {
        frame
            .lines()
            .filter(|line| line.contains(task))
            .map(str::to_owned)
            .collect()
    };
    for (task, focus) in [
        ("Review fetc", "▸ Find where the etag is"),
        ("Review stor", "▸ pytest · tail"),
    ] {
        let rows = named(task);
        assert_eq!(rows.len(), 1, "{task} is listed once:\n{frame}");
        assert!(rows[0].contains("[•_•] review"), "{frame}");
        assert!(rows[0].contains(focus), "{focus}:\n{frame}");
    }
    for (task, end) in [
        (
            "Review cache.py",
            "finished: Review cache.py · 1 call · 2m 10s",
        ),
        ("Review etag.py", "failed: Review etag.py · 1 call · 1m 05s"),
    ] {
        let rows = named(task);
        assert_eq!(rows.len(), 1, "{task} is named once:\n{frame}");
        assert!(rows[0].contains(end), "{end}:\n{frame}");
        assert!(!rows[0].contains("[•_•]"), "{frame}");
    }
    assert!(!frame.contains("catalog/fetch.py"), "{frame}");
    assert_snapshot("agents-four-120x30", &frame);
}

/// Agents the session's shell started as programs of their own are listed
/// with its sub-agents, in the same columns: by the program each is, from
/// where its prompt parts from the others', with the model its command line
/// names and how long it has run.
#[test]
fn agents_in_processes_of_their_own_are_listed_with_the_sub_agents() {
    let mut app = session_with_two_agents_at_work();
    let now = app.stamp().expect("the session is drawn by a clock").at();
    let agent = |pid: u32, brief: &str, model: Option<&str>, ran: u64| AgentProcess {
        pid,
        program: "claude".to_owned(),
        task: Some(format!(
            "You are a playtester. Read brief-{brief}.md first."
        )),
        model: model.map(str::to_owned),
        since: now - std::time::Duration::from_secs(ran),
    };
    app.set_agent_processes(&[
        agent(411, "1", Some("opus"), 5460),
        agent(412, "2", None, 5401),
    ]);
    let frame = screen(&mut app, 120, 40);
    let row = |needle: &str| {
        let found = frame.lines().find(|line| line.contains(needle));
        in_session(found.unwrap_or_else(|| panic!("no {needle} in:\n{frame}"))).to_owned()
    };
    let (first, second) = (row("…brief-1.md"), row("…brief-2.md"));
    assert!(first.contains("[•_•] claude …brief-1.md"), "{first}");
    assert!(first.ends_with(" opus    1h 31m"), "{first}");
    assert!(second.ends_with("          1h 30m"), "{second}");
    assert_snapshot("agents-separate-120x40", &frame);

    app.set_agent_processes(&[]);
    assert!(
        !screen(&mut app, 120, 40).contains("claude …"),
        "they ended"
    );
}

/// Agents still at work once the turn that started them has ended — the
/// session's test writer and its two reviewers, run in the background, and
/// one in a process of its own — keep
/// the session from reading as idle: the menu row and the head of the foot
/// say how many are at work, and only once the last has ended is the session
/// idle again.
#[test]
fn agents_at_work_after_their_turn_ended_keep_the_session_from_reading_as_idle() {
    use niobe_core::event::AgentOutcome;
    let mut app = session_with_two_agents_at_work().attached();
    app.apply(&Event::TurnEnded);
    let menu = |app: &mut App| {
        screen(app, 120, 40)
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    let foot = |app: &mut App| {
        let frame = screen(app, 120, 40);
        frame
            .lines()
            .map(in_session)
            .map(str::trim)
            .find(|row| {
                row.contains("agents at work")
                    || row.contains("agent at work")
                    || *row == "still running"
            })
            .map(str::to_owned)
    };

    assert!(
        menu(&mut app).contains("● 3 agents at work"),
        "{}",
        menu(&mut app)
    );
    assert!(
        foot(&mut app).is_some_and(|head| head.ends_with("3 agents at work")),
        "{:?}",
        foot(&mut app)
    );

    let now = app.stamp().expect("the session is drawn by a clock").at();
    app.set_agent_processes(&[AgentProcess {
        pid: 411,
        program: "claude".to_owned(),
        task: Some("You are a playtester.".to_owned()),
        model: None,
        since: now - Duration::from_secs(60),
    }]);
    assert!(
        menu(&mut app).contains("● 4 agents at work"),
        "{}",
        menu(&mut app)
    );

    for id in ["a1", "toolu_fetch", "toolu_cache"] {
        app.apply(&Event::AgentExit {
            id: AgentId::new(id),
            outcome: AgentOutcome::Completed,
        });
    }
    assert!(
        menu(&mut app).contains("● 1 agent at work"),
        "{}",
        menu(&mut app)
    );
    app.set_agent_processes(&[]);
    assert!(menu(&mut app).contains("○ idle"), "{}", menu(&mut app));
    assert_eq!(foot(&mut app), None, "nothing is at work");
}

/// A wakeup the agent scheduled is what brings it back once its turn has
/// ended: the menu row and the foot say when, so the operator knows the
/// session will start again by itself — and once nothing is pending, that
/// it will not.
#[test]
fn a_wakeup_pending_after_the_turn_says_when_the_agent_comes_back() {
    use niobe_core::event::AgentOutcome;
    let mut app = session_with_two_agents_at_work().attached();
    app.apply(&Event::TurnEnded);
    for id in ["a1", "toolu_fetch", "toolu_cache"] {
        app.apply(&Event::AgentExit {
            id: AgentId::new(id),
            outcome: AgentOutcome::Completed,
        });
    }
    let rows = |app: &mut App| screen(app, 120, 40);
    let foot = |frame: &str| {
        frame
            .lines()
            .map(in_session)
            .map(str::trim)
            .find(|row| row.contains("wakes at"))
            .map(str::to_owned)
    };
    let now = app
        .stamp()
        .expect("the session is drawn by a clock")
        .at()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the session's clock is after the epoch")
        .as_secs();

    app.apply(&Event::Wakeup {
        at: Some(now + 25 * 60),
    });
    let frame = rows(&mut app);
    let menu = frame.lines().next().unwrap_or_default();
    assert!(menu.contains("◷ wakes 14:06"), "{menu}");
    assert_eq!(foot(&frame).as_deref(), Some("◷ wakes at 14:06"), "{frame}");

    app.apply(&Event::Wakeup { at: None });
    let frame = rows(&mut app);
    assert!(frame.lines().next().unwrap_or_default().contains("○ idle"));
    assert_eq!(foot(&frame), None, "{frame}");

    app.apply(&Event::Wakeup {
        at: Some(now.saturating_sub(60)),
    });
    let frame = rows(&mut app);
    assert!(
        frame.lines().next().unwrap_or_default().contains("○ idle"),
        "a time gone by is no wakeup to wait for"
    );
    assert_eq!(foot(&frame), None, "{frame}");
}

/// A process a shell command left running once it ended — a server or a
/// simulation started with `&` inside `( … )` — is still the agent's work:
/// the foot lists it as a command in the background and the menu row does
/// not call the session idle, until the process is gone.
#[test]
fn a_process_a_command_left_running_is_shown_at_work_until_it_ends() {
    use niobe_core::event::AgentOutcome;
    use niobe_core::resources::LeftRunning;
    let mut app = session_with_two_agents_at_work().attached();
    app.apply(&Event::TurnEnded);
    for id in ["a1", "toolu_fetch", "toolu_cache"] {
        app.apply(&Event::AgentExit {
            id: AgentId::new(id),
            outcome: AgentOutcome::Completed,
        });
    }
    let since = app.stamp().expect("the session is drawn by a clock").at()
        - std::time::Duration::from_secs(95);
    let now = app
        .stamp()
        .expect("the session is drawn by a clock")
        .at()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the session's clock is after the epoch")
        .as_secs();
    app.apply(&Event::Wakeup {
        at: Some(now + 25 * 60),
    });
    let rows = |app: &mut App| screen(app, 120, 40);
    let session_rows = |frame: &str| -> Vec<String> {
        frame
            .lines()
            .map(in_session)
            .map(str::trim)
            .map(str::to_owned)
            .collect()
    };

    app.set_left_running(vec![
        LeftRunning {
            pid: 4242,
            command: "node tools/sim.ts --port 8080".to_owned(),
            since,
        },
        LeftRunning {
            pid: 4243,
            command: "python3 -m http.server".to_owned(),
            since,
        },
    ]);
    let frame = rows(&mut app);
    let menu = frame.lines().next().unwrap_or_default();
    assert!(menu.contains("● 2 processes running"), "{menu}");
    let session = session_rows(&frame);
    assert!(session.iter().any(|row| row == "still running"), "{frame}");
    for command in [
        "& node tools/sim.ts --port 8080",
        "& python3 -m http.server",
    ] {
        assert!(
            session
                .iter()
                .any(|row| row.contains(command) && row.contains("1m 35s")),
            "{command} in {frame}"
        );
    }
    assert!(
        session.iter().any(|row| row.contains("◷ wakes at 14:06")),
        "the wakeup still comes after them: {frame}"
    );

    app.set_left_running(vec![LeftRunning {
        pid: 4242,
        command: "node tools/sim.ts --port 8080".to_owned(),
        since,
    }]);
    let menu = rows(&mut app).lines().next().unwrap_or_default().to_owned();
    assert!(menu.contains("● 1 process running"), "{menu}");

    app.set_left_running(Vec::new());
    let frame = rows(&mut app);
    assert!(
        frame
            .lines()
            .next()
            .unwrap_or_default()
            .contains("◷ wakes 14:06"),
        "{frame}"
    );
    assert!(
        !session_rows(&frame)
            .iter()
            .any(|row| row.contains("node tools/sim.ts")),
        "{frame}"
    );
}

/// Grouped by agent from a side pane, each agent's rows read top to bottom
/// under a heading with its tag and task, and the bar says the key that
/// ungroups them.
#[test]
fn grouped_by_agent_each_agents_rows_stand_under_its_heading() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = session_with_two_agents_at_work();
    screen(&mut app, 120, 30);
    let press = |app: &mut App, code| app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    press(&mut app, KeyCode::Tab);
    // The bar has room for the pane's keys at full width.
    let focused = screen(&mut app, 200, 60);
    assert!(focused.contains("a groups by agent"), "{focused}");

    press(&mut app, KeyCode::Char('a'));
    assert!(screen(&mut app, 200, 60).contains("a ungroups"));
    let frame = screen(&mut app, 120, 30);
    for row in ["▾ deep1", "▾ deep2"] {
        assert!(frame.contains(row), "{row} is not on screen:\n{frame}");
    }
    let heading = frame
        .lines()
        .position(|line| line.contains("▾ deep1"))
        .expect("the heading is drawn");
    // Everything the first agent did and said stands under its heading, in
    // the order it happened, and nothing of the second's does.
    let under: Vec<&str> = frame
        .lines()
        .skip(heading + 1)
        .take_while(|line| !line.contains("▾ deep2"))
        .collect();
    let at = |needle: &str| under.iter().position(|line| line.contains(needle));
    let (fetch, said, etag) = (
        at("catalog/fetch.py"),
        at("never compared on the 304 path"),
        at("catalog/etag.py"),
    );
    assert!(
        fetch.is_some() && fetch < said && said < etag,
        "the first agent's rows are not together under it:\n{frame}"
    );
    assert!(
        at("catalog/cache.py").is_none() && at("eviction").is_none(),
        "the second agent's rows are under the first's heading:\n{frame}"
    );
    assert_snapshot("agents-grouped-120x30", &frame);
}

/// A reviewer's call refused and the other reviewer's waiting: the refusal
/// and the question each say which agent asked, by the tag its calls' rows
/// give it, rather than reading as the session's own.
#[test]
fn a_sub_agents_question_and_its_refusal_say_which_agent_asked() {
    let mut app = session_with_two_agents_at_work();
    let asked = |id: &str, command: &str, agent: &str| Event::PermissionRequest {
        id: id.into(),
        tool: "Bash".to_owned(),
        input: format!(r#"{{"command":"{command}"}}"#),
        target: Some(command.to_owned()),
        proposal: ran(command),
        reason: None,
        agent: Some(AgentId::new(agent)),
        no_standing_answer: false,
    };
    app.apply(&asked("f3", "curl -sI localhost:8080", "toolu_fetch"));
    app.apply(&Event::PermissionResponse {
        id: "f3".into(),
        decision: PermissionDecision::Deny,
        message: None,
        answers: Vec::new(),
    });
    app.apply(&asked("c2", "python3 probe.py", "toolu_cache"));

    let frame = screen(&mut app, 120, 30);
    for row in [
        "! denied  deep1 › Bash · curl -sI localhost:8080",
        "? deep2 asks",
    ] {
        assert!(frame.contains(row), "{row} is not on screen:\n{frame}");
    }
    assert!(!frame.contains("? claude asks"), "{frame}");
    assert_snapshot("agents-asking-120x30", &frame);
}

/// A sub-agent's questions are titled by the question, as the session's are,
/// and the frame says at its right which agent asks and what waits behind it.
#[test]
fn a_sub_agents_questions_say_at_the_right_who_asks_and_what_waits() {
    let mut app = session_with_two_agents_at_work();
    let question = |header: Option<&str>| niobe_core::Question {
        header: header.map(str::to_owned),
        text: "Which port does the probe use?".to_owned(),
        options: Vec::new(),
        multiple: false,
    };
    app.apply(&Event::PermissionRequest {
        id: "c2".into(),
        tool: "AskUserQuestion".to_owned(),
        input: "{}".to_owned(),
        target: None,
        proposal: Some(Proposal::new(
            Action::Questions {
                questions: vec![question(Some("Port"))],
            },
            ["questions"],
        )),
        reason: None,
        agent: Some(AgentId::new("toolu_cache")),
        no_standing_answer: false,
    });
    app.apply(&Event::PermissionRequest {
        id: "c3".into(),
        tool: "Bash".to_owned(),
        input: r#"{"command":"python3 probe.py"}"#.to_owned(),
        target: Some("python3 probe.py".to_owned()),
        proposal: ran("python3 probe.py"),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });

    let frame = screen(&mut app, 120, 30);
    assert_eq!(question_title(&frame).as_deref(), Some("Port"), "{frame}");
    let top = frame
        .lines()
        .find(|row| row.contains("┌─ Port "))
        .expect("the question is framed");
    assert!(top.contains("─ deep2 asks · 1 more waiting ┐"), "{frame}");
    assert!(!frame.contains("blocks"), "{frame}");
}

/// A lone question filed under no word has nothing to be titled by, so its
/// frame says who asks and what it holds up, as a tool's question does.
#[test]
fn a_lone_question_filed_under_nothing_is_titled_by_who_asks() {
    let mut app = running_session();
    app.apply(&Event::PermissionRequest {
        id: "toolu_lone".into(),
        tool: "AskUserQuestion".to_owned(),
        input: "{}".to_owned(),
        target: None,
        proposal: Some(Proposal::new(
            Action::Questions {
                questions: vec![niobe_core::Question {
                    header: None,
                    text: "Ship it?".to_owned(),
                    options: Vec::new(),
                    multiple: false,
                }],
            },
            ["questions"],
        )),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });

    let frame = screen(&mut app, 100, 30);
    assert_eq!(
        question_title(&frame).as_deref(),
        Some("? claude asks"),
        "{frame}"
    );
    assert!(frame.contains("─ blocks turn 1 ┐"), "{frame}");
}

/// The CLI stops on a command it could not check, and says so: the question
/// carries that under the tool's name, where without it the command would
/// read as any other.
#[test]
fn a_question_says_why_the_backend_asked() {
    let mut app = running_session();
    let command = "grep -rn \"cache\" . ; python3 -c '\n# x\nprint(1)'";
    app.apply(&Event::PermissionRequest {
        id: "why".into(),
        tool: "Bash".to_owned(),
        input: format!(r#"{{"command":{}}}"#, serde_json::json!(command)),
        target: Some(command.to_owned()),
        proposal: ran(command),
        reason: Some(
            "Newline followed by # inside a quoted argument can hide arguments from path \
             validation"
                .to_owned(),
        ),
        agent: None,
        no_standing_answer: false,
    });

    let frame = screen(&mut app, 100, 30);
    assert!(
        frame.contains("asked because: Newline followed by #"),
        "{frame}"
    );
    assert_snapshot("asking-with-a-reason-100x30", &frame);
}

/// What is approved is the text as written: a path with two spaces in it is
/// another file than one with one, and a pattern's runs of spaces are part of
/// the pattern. The target is drawn once, and the arguments by key beside it
/// keep what they hold.
#[test]
fn a_targeted_question_draws_its_target_once_and_every_space_of_its_arguments() {
    let mut app = running_session();
    app.apply(&Event::PermissionRequest {
        id: "spaced".into(),
        tool: "Grep".to_owned(),
        input: serde_json::json!({
            "path": "/repo/a  b.txt",
            "pattern": "fn  main\\(\\)    \\{",
            "glob": "*.rs",
        })
        .to_string(),
        target: Some("/repo/a  b.txt".to_owned()),
        proposal: None,
        reason: None,
        agent: None,
        no_standing_answer: false,
    });

    let frame = screen(&mut app, 120, 40);
    let rows = question_rows(&frame);

    let target = rows
        .iter()
        .filter(|row| row.contains("/repo/a  b.txt") && !row.contains("niobe saves"))
        .count();
    assert_eq!(target, 1, "the target once, spaces kept:\n{frame}");
    assert!(
        rows.iter()
            .any(|row| row == "pattern: fn  main\\(\\)    \\{"),
        "the pattern's runs of spaces are kept:\n{frame}"
    );
    assert!(
        rows.iter().all(|row| !row.starts_with("path:")),
        "the key that holds the target is not said again:\n{frame}"
    );
}

/// A refused command of several lines, drawn on its one row, keeps its
/// lines apart: `set -e` and `cd /tmp` joined would read as another command.
#[test]
fn a_denied_command_of_several_lines_keeps_its_lines_apart_on_its_row() {
    let mut app = running_session();
    let command = "set -e\ncd /tmp\necho step 0";
    app.apply(&Event::PermissionRequest {
        id: "multi".into(),
        tool: "Bash".to_owned(),
        input: r#"{"command":"set -e\ncd /tmp\necho step 0"}"#.to_owned(),
        target: Some(command.to_owned()),
        proposal: ran(command),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    app.apply(&Event::PermissionResponse {
        id: "multi".into(),
        decision: PermissionDecision::Deny,
        message: None,
        answers: Vec::new(),
    });

    let frame = screen(&mut app, 120, 30);
    assert!(
        frame.contains("! denied  Bash · set -e ↵ cd /tmp ↵ echo step 0"),
        "{frame}"
    );
    assert_snapshot("denied-multiline-120x30", &frame);
}

/// A shell call's row names the programs it ran, and Ctrl+T draws the whole
/// command under it, where the operator who wants the exact text finds it.
#[test]
fn a_shell_calls_row_names_its_programs_and_ctrl_t_draws_its_whole_command() {
    let mut app = running_session();
    app.show_every_call();
    let closed = screen(&mut app, 120, 30);
    assert!(closed.contains("✗ Bash           npm test "), "{closed}");
    assert!(!closed.contains("npm test -- fetch"), "{closed}");

    app.open_diffs();
    let open = screen(&mut app, 120, 30);
    assert!(open.contains("$ npm test -- fetch"), "{open}");
    assert_snapshot("command-open-120x30", &open);
}

#[test]
fn a_diff_cut_at_twenty_rows_opens_in_place_and_cuts_again() {
    let mut app = session_with_a_long_write();
    app.show_every_call();

    let cut = screen(&mut app, 120, 40);
    assert!(cut.contains("… 10 more rows · Ctrl+T shows them"), "{cut}");
    assert!(!cut.contains("etag30"), "{cut}");
    assert_snapshot("diff-cut-120x40", &cut);

    app.open_diffs();
    let open = screen(&mut app, 120, 40);
    assert!(open.contains("etag30"), "{open}");
    assert!(
        open.contains("▴ the last 10 rows are shown · Ctrl+T hides them"),
        "{open}"
    );
    assert_snapshot("diff-open-120x40", &open);

    app.open_diffs();
    assert_eq!(screen(&mut app, 120, 40), cut);
}

/// The first transcript line that reads `marker`, and which row of the screen
/// it is on. Only the session pane's text is kept, so the scrollbar's thumb
/// moving down its track does not count as the line moving.
fn first_row_with(frame: &str, marker: &str) -> Option<(usize, String)> {
    frame
        .lines()
        .enumerate()
        .filter_map(|(at, row)| row.split('┃').nth(1).map(|text| (at, text)))
        .find(|(_, text)| text.contains(marker))
        .map(|(at, text)| (at, text.trim_end_matches('█').to_owned()))
}

/// The screen row the transcript's first line is drawn on at 120×40.
const TRANSCRIPT_TOP: usize = 2;

/// The long write, opened, with a reply under it long enough to scroll back
/// through without the diff coming into view.
fn long_write_under_a_long_reply() -> App {
    let mut app = session_with_a_long_write();
    let reply: String = (1..=60).map(|n| format!("- reply line {n:02}\n")).collect();
    app.apply(&Event::AssistantMessage {
        text: reply,
        agent: None,
    });
    app
}

#[test]
fn opening_or_cutting_the_diffs_while_scrolled_back_keeps_the_lines_being_read() {
    let mut app = long_write_under_a_long_reply();
    app.open_diffs();
    screen(&mut app, 120, 40);
    app.scroll_up(20);
    let before = screen(&mut app, 120, 40);
    assert!(
        !before.contains("export const"),
        "the diff is above the view:\n{before}"
    );
    let top = first_row_with(&before, "reply line").expect("the reply is in view");

    app.open_diffs();
    let cut = screen(&mut app, 120, 40);
    assert_eq!(
        first_row_with(&cut, "reply line"),
        Some(top.clone()),
        "{cut}"
    );

    app.open_diffs();
    let open = screen(&mut app, 120, 40);
    assert_eq!(first_row_with(&open, "reply line"), Some(top), "{open}");
    assert!(!app.follows_tail());
}

#[test]
fn showing_every_call_while_scrolled_back_keeps_the_lines_being_read() {
    let mut app = long_write_under_a_long_reply();
    screen(&mut app, 120, 40);
    app.scroll_up(20);
    let before = screen(&mut app, 120, 40);
    let top = first_row_with(&before, "reply line").expect("the reply is in view");

    app.show_every_call();
    let full = screen(&mut app, 120, 40);
    assert_eq!(first_row_with(&full, "reply line"), Some(top), "{full}");
}

/// A reply, a call each to four tools — each its own row, all of them
/// routine and summed up a line where the calls are folded — and a reply long
/// enough under them to scroll back through.
fn four_calls_between_two_replies() -> App {
    let mut app = running_session();
    app.apply(&Event::AssistantMessage {
        text: "Looking through the catalog first.".to_owned(),
        agent: None,
    });
    for (id, name, summary) in [
        ("c1", "Read", "catalog/index.ts"),
        ("c2", "Grep", "fetchCatalog"),
        ("c3", "Glob", "catalog/**/*.ts"),
        ("c4", "Bash", "cargo build"),
    ] {
        app.apply(&Event::ToolCallStart {
            id: id.into(),
            name: name.to_owned(),
            input: summary.to_owned(),
            summary: Some(summary.to_owned()),
            agent: None,
            touches: Vec::new(),
        });
        app.apply(&Event::ToolCallEnd {
            id: id.into(),
            name: name.to_owned(),
            input: summary.to_owned(),
            output: String::new(),
            bytes: 40,
            outcome: niobe_core::event::ToolOutcome::Ok,
            summary: Some(summary.to_owned()),
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        });
    }
    let reply: String = (1..=60).map(|n| format!("- reply line {n:02}\n")).collect();
    app.apply(&Event::AssistantMessage {
        text: reply,
        agent: None,
    });
    app
}

#[test]
fn folding_the_calls_back_while_one_inside_a_run_is_read_keeps_the_run_in_view() {
    let mut app = four_calls_between_two_replies();
    app.show_every_call();
    let before = scroll_until_first(&mut app, "fetchCatalog", 120);
    assert_eq!(
        first_row_with(&before, "fetchCatalog").map(|(at, _)| at),
        Some(TRANSCRIPT_TOP),
        "{before}"
    );

    app.show_every_call();
    let folded = screen(&mut app, 120, 40);
    // The row read is gone into the line that sums up its run, which is the
    // nearest line above it still drawn.
    assert!(!folded.contains("fetchCatalog"), "{folded}");
    assert_eq!(
        first_row_with(&folded, "ran builds and tests").map(|(at, _)| at),
        Some(TRANSCRIPT_TOP),
        "{folded}"
    );
}

#[test]
fn hiding_the_routine_entries_while_one_inside_a_run_is_read_keeps_the_run_in_view() {
    let mut app = four_calls_between_two_replies();
    app.show_every_call();
    let before = scroll_until_first(&mut app, "fetchCatalog", 120);
    assert_eq!(
        first_row_with(&before, "fetchCatalog").map(|(at, _)| at),
        Some(TRANSCRIPT_TOP),
        "{before}"
    );

    app.show_notable_only();
    let notable = screen(&mut app, 120, 40);
    assert!(!notable.contains("fetchCatalog"), "{notable}");
    assert_eq!(
        first_row_with(&notable, "routine entr").map(|(at, _)| at),
        Some(TRANSCRIPT_TOP),
        "{notable}"
    );
}

#[test]
fn a_line_cut_away_leaves_the_view_on_the_nearest_line_above_it_still_drawn() {
    let mut app = long_write_under_a_long_reply();
    app.show_every_call();
    app.open_diffs();
    screen(&mut app, 120, 40);
    app.scroll_to_head();
    // Put a line only the opened diff draws at the top of the view.
    let mut before = screen(&mut app, 120, 40);
    for _ in 0..100 {
        if first_row_with(&before, "etag28").is_some_and(|(at, _)| at == TRANSCRIPT_TOP) {
            break;
        }
        app.scroll_down(1);
        before = screen(&mut app, 120, 40);
    }
    assert_eq!(
        first_row_with(&before, "etag28").map(|(at, _)| at),
        Some(TRANSCRIPT_TOP),
        "{before}"
    );

    app.open_diffs();
    let cut = screen(&mut app, 120, 40);
    // The line is gone with the rows the cut hides; the nearest one above it
    // still drawn is the last row kept, with the way to the rest under it.
    assert!(!cut.contains("etag28"), "{cut}");
    assert_eq!(
        first_row_with(&cut, "etag20").map(|(at, _)| at),
        Some(TRANSCRIPT_TOP),
        "{cut}"
    );
    assert_eq!(
        first_row_with(&cut, "more rows").map(|(at, _)| at),
        Some(TRANSCRIPT_TOP + 1),
        "{cut}"
    );
}

/// A reply of paragraphs each too long for one row of the transcript at any
/// width these tests draw it at, so that a narrower pane wraps every one of
/// them on to more rows.
fn session_with_a_long_wrapping_reply() -> App {
    let mut app = session_with_a_long_write();
    let reply: String = (1..=40)
        .map(|n| {
            format!(
                "Paragraph {n:02} opens here and runs on with words enough to wrap \
                 in any pane these tests draw, until it closes as paragraph {n:02}.\n\n"
            )
        })
        .collect();
    app.apply(&Event::AssistantMessage {
        text: reply,
        agent: None,
    });
    app
}

/// Scrolls the transcript back until a row holding `marker` is its first.
fn scroll_until_first(app: &mut App, marker: &str, width: u16) -> String {
    screen(app, width, 40);
    app.scroll_to_head();
    let mut frame = screen(app, width, 40);
    for _ in 0..400 {
        if first_row_with(&frame, marker).is_some_and(|(at, _)| at == TRANSCRIPT_TOP) {
            break;
        }
        app.scroll_down(1);
        frame = screen(app, width, 40);
    }
    frame
}

#[test]
fn a_terminal_resized_while_scrolled_back_keeps_the_lines_being_read_in_view() {
    let mut app = session_with_a_long_wrapping_reply();
    let before = scroll_until_first(&mut app, "Paragraph 20", 120);
    assert_eq!(
        first_row_with(&before, "Paragraph 20").map(|(at, _)| at),
        Some(TRANSCRIPT_TOP),
        "{before}"
    );

    // Narrower than the side panes need, so the session pane takes every
    // column, and then back.
    let narrow = screen(&mut app, 90, 40);
    assert_eq!(
        first_row_with(&narrow, "Paragraph 20").map(|(at, _)| at),
        Some(TRANSCRIPT_TOP),
        "{narrow}"
    );
    let wide = screen(&mut app, 120, 40);
    assert_eq!(
        first_row_with(&wide, "Paragraph 20").map(|(at, _)| at),
        Some(TRANSCRIPT_TOP),
        "{wide}"
    );
    assert!(!app.follows_tail());
}

#[test]
fn a_line_read_part_way_through_a_paragraph_stays_in_view_when_the_pane_widens() {
    let mut app = session_with_a_long_wrapping_reply();
    let before = scroll_until_first(&mut app, "closes as paragraph 20", 120);
    assert_eq!(
        first_row_with(&before, "closes as paragraph 20").map(|(at, _)| at),
        Some(TRANSCRIPT_TOP),
        "{before}"
    );

    let wider = screen(&mut app, 99, 40);
    let shown = first_row_with(&wider, "paragraph 20.").map(|(at, _)| at);
    assert!(
        shown.is_some_and(|at| (TRANSCRIPT_TOP..TRANSCRIPT_TOP + 2).contains(&at)),
        "{wider}"
    );
}

#[test]
fn toggling_at_the_tail_still_follows_the_tail() {
    let mut app = long_write_under_a_long_reply();
    screen(&mut app, 120, 40);
    app.open_diffs();
    app.show_every_call();
    let frame = screen(&mut app, 120, 40);
    assert!(app.follows_tail());
    assert!(frame.contains("reply line 60"), "{frame}");
}

#[test]
fn a_reply_in_markdown_is_drawn_styled_in_both_themes() {
    let frame = screen(&mut session_with_a_markdown_reply(), 120, 40);
    for mark in ["**", "`", "| file", "## ", "```"] {
        assert!(
            !frame.contains(mark),
            "{mark:?} reached the screen:\n{frame}"
        );
    }
    assert!(
        frame.contains("• catalog/fetch.ts keeps the etag"),
        "{frame}"
    );
    assert_snapshot("markdown-120x40", &frame);
    assert_snapshot(
        "markdown-neo-120x40",
        &paint(
            &mut session_with_a_markdown_reply().with_theme(neo()),
            120,
            40,
        ),
    );
}

/// A terminal draws no tab, so code indented with tabs, as Go and Makefiles
/// are, would lose every level of its nesting: each tab is taken to the next
/// stop four columns on, the way the diff under a call draws one.
#[test]
fn tab_indented_code_in_a_reply_keeps_its_nesting() {
    let frame = screen(&mut session_with_a_tab_indented_reply(), 80, 24);
    for line in [
        "│ func handle(ok bool) {",
        "│     if ok {",
        "│         return",
        "│     }",
        "│     ID  string",
        "│     Body    []byte",
    ] {
        assert!(frame.contains(line), "{line:?} is not drawn:\n{frame}");
    }
    assert_snapshot("markdown-tabs-80x24", &frame);
}

/// `frame` and `default`, each with the cells blanked where `frame` draws a
/// shaded scrollbar band, which has arrows a border's line has not and so a
/// thumb of another length.
fn without_a_shaded_band(frame: &str, default: &str) -> (String, String) {
    let band = |c: char| matches!(c, '▲' | '▼' | '▒' | '■');
    frame
        .lines()
        .zip(default.lines())
        .map(|(ours, theirs)| {
            let ours: Vec<char> = ours.chars().collect();
            let mut theirs: Vec<char> = theirs.chars().collect();
            let ours = ours
                .iter()
                .enumerate()
                .map(|(at, c)| match band(*c) {
                    true => {
                        if let Some(cell) = theirs.get_mut(at) {
                            *cell = '·';
                        }
                        '·'
                    }
                    false => *c,
                })
                .collect::<String>();
            (ours, theirs.into_iter().collect::<String>())
        })
        .fold(
            (String::new(), String::new()),
            |(mut a, mut b), (ours, theirs)| {
                a.push_str(&ours);
                a.push('\n');
                b.push_str(&theirs);
                b.push('\n');
                (a, b)
            },
        )
}

/// A theme is a palette, the line its focused pane is drawn in and the band
/// its scrollbar runs along, and nothing else: every other character stays
/// where it was, so the one committed picture of the layout covers every
/// theme. Nothing on screen names the palette in force — `9 Theme` in the
/// F-key row is where one is changed.
#[test]
fn a_theme_moves_no_character_on_screen_but_the_focus_line_and_the_scrollbar() {
    let in_the_default_line = |theme: Theme, frame: String| {
        let (from, to) = (
            theme.border_focus.to_border_set(),
            Theme::default().border_focus.to_border_set(),
        );
        let mut frame = frame;
        for (from, to) in [
            (from.top_left, to.top_left),
            (from.top_right, to.top_right),
            (from.bottom_left, to.bottom_left),
            (from.bottom_right, to.bottom_right),
            (from.vertical_left, to.vertical_left),
            (from.horizontal_top, to.horizontal_top),
        ] {
            frame = frame.replace(from, to);
        }
        frame
    };
    for (width, height) in [(80, 24), (200, 60)] {
        let default = screen(&mut running_session(), width, height);
        for theme in builtins() {
            let frame = screen(&mut running_session().with_theme(theme), width, height);
            let (frame, default) = without_a_shaded_band(&frame, &default);
            assert_eq!(
                in_the_default_line(theme, frame),
                default,
                "{} moved something at {width}x{height}",
                theme.name
            );
        }
    }
}

/// A reset the backend timed past what the clock can hold is a window with
/// no reset to name, not a shell that panics drawing it.
#[test]
fn a_window_resetting_past_what_the_clock_holds_is_drawn_without_its_reset() {
    let mut app = running_session();
    app.apply(&Event::UsageWindows(UsageWindows {
        five_hour: Some(UsageWindow {
            utilization: 0.5,
            resets_at: Some(u64::MAX),
        }),
        seven_day: None,
        using_overage: false,
        overage: niobe_core::event::Overage::Unreported,
    }));

    let frame = screen(&mut app, 200, 60);

    let row = frame
        .lines()
        .find(|row| row.contains("5h "))
        .expect("the five-hour window is drawn");
    assert!(row.contains("50%"), "{row}");
    assert!(!row.contains("resets"), "{row}");
}

#[test]
fn the_shell_renders_at_eighty_by_twentyfour() {
    assert_snapshot("running-80x24", &screen(&mut running_session(), 80, 24));
}

#[test]
fn the_shell_renders_at_two_hundred_by_sixty() {
    assert_snapshot("running-200x60", &screen(&mut running_session(), 200, 60));
}

#[test]
fn an_empty_session_renders_at_both_sizes() {
    assert_snapshot("empty-80x24", &screen(&mut empty_session(), 80, 24));
    assert_snapshot("empty-120x30", &screen(&mut empty_session(), 120, 30));
}

/// A shell that has just opened greets the operator over its idle scene, in
/// the top-left corner, whatever the theme and at either depth; the first
/// thing the session holds takes the greeting away.
#[test]
fn a_new_session_greets_the_operator_over_the_scene_in_every_theme() {
    for theme in builtins() {
        for depth in [Depth::Sixteen, Depth::TrueColour] {
            let mut app = empty_session()
                .attached()
                .with_depth(depth)
                .with_theme(theme);
            let frame = screen(&mut app, 120, 30);
            let rows: Vec<&str> = frame.lines().collect();
            let inside: String = rows[3].trim_start().chars().skip(1).collect();
            assert!(
                inside.starts_with("  Welcome to Niobe, the coding agent that"),
                "{}\n{frame}",
                theme.name
            );
            let greeting = rows[3..8].join(" ");
            for words in [
                "transparent and fun.",
                "Start by entering your prompt down below.",
            ] {
                assert!(greeting.contains(words), "{}\n{frame}", theme.name);
            }
        }
    }
    let mut app = empty_session().attached();
    app.apply(&Event::UserMessage {
        text: "hello".to_owned(),
    });
    assert!(!screen(&mut app, 120, 30).contains("Welcome to Niobe"));
}

/// With no backend attached, the row saying so is laid over `classic`'s
/// scene under the greeting, and the cube hangs clear of it as it does of
/// the greeting: no cell of it in a row of either, left of where the notice
/// ends.
#[test]
fn the_cube_hangs_clear_of_the_notice_that_no_backend_is_attached() {
    const NOTICE: &str = " No backend attached. `niobe profiles` shows what is";
    for (width, height) in [(80, 24), (100, 30), (120, 30)] {
        let mut app = empty_session()
            .with_depth(Depth::TrueColour)
            .with_theme(classic());
        let frame = screen(&mut app, width, height);
        assert!(frame.contains(NOTICE), "{width}x{height}\n{frame}");
        // On a deep terminal the shell draws `classic` in CGA's own values
        // and the cube's stickers lit, which none of them is: a cell inked or
        // papered in any other value is the cube's.
        let sixteen: Vec<Color> = [
            0x000000, 0xaa0000, 0x00aa00, 0xaa5500, 0x0000aa, 0xaa00aa, 0x00aaaa, 0xaaaaaa,
            0x555555, 0xff5555, 0x55ff55, 0xffff55, 0x5555ff, 0xff55ff, 0x55ffff, 0xffffff,
        ]
        .into_iter()
        .map(|value: u32| {
            let [_, r, g, b] = value.to_be_bytes();
            Color::Rgb(r, g, b)
        })
        .collect();
        let lit = |colour: Option<Color>| colour.is_some_and(|colour| !sixteen.contains(&colour));
        // The cube draws only blanks, whose paper is its colour, and upper
        // half blocks, whose ink is too; the greeting's letters, and the
        // blanks between them, are inked in a value of their own.
        let glyphs: Vec<Vec<char>> = frame.lines().map(|row| row.chars().collect()).collect();
        let glyph = |x: usize, y: usize| glyphs.get(y).and_then(|row| row.get(x)).copied();
        let styles = styles(&mut app, width, height);
        let cube: Vec<(usize, usize)> = styles
            .chunks(usize::from(width))
            .enumerate()
            .flat_map(|(y, row)| row.iter().enumerate().map(move |(x, style)| (x, y, style)))
            .filter(|&(x, y, style)| match glyph(x, y) {
                Some(' ') => lit(style.bg),
                Some('▀') => lit(style.bg) || lit(style.fg),
                _ => false,
            })
            .map(|(x, y, _)| (x, y))
            .collect();
        assert!(cube.len() > 40, "{width}x{height}\n{frame}");
        let (notice_row, notice) = frame
            .lines()
            .enumerate()
            .find_map(|(y, row)| Some((y, row.find(NOTICE)?)))
            .expect("the notice is drawn");
        let notice_ends = frame
            .lines()
            .nth(notice_row)
            .map_or(0, |row| row[..notice + NOTICE.len()].chars().count());
        for &(x, y) in &cube {
            assert!(
                y > notice_row || x >= notice_ends,
                "({x}, {y}) of the cube\n{width}x{height}\n{frame}"
            );
        }
    }
}

/// A conversation started over is a new session and greets the operator as
/// a new one does: the greeting alone over the scene, with no row saying
/// what was cleared.
#[test]
fn a_cleared_session_greets_the_operator_as_a_new_one_does() {
    let mut app = empty_session().attached();
    app.apply(&Event::UserMessage {
        text: "hello".to_owned(),
    });
    app.apply(&Event::Cleared);
    let frame = screen(&mut app, 120, 30);
    let rows: Vec<&str> = frame.lines().collect();
    let inside: String = rows[3].trim_start().chars().skip(1).collect();
    assert!(
        inside.starts_with("  Welcome to Niobe, the coding agent that"),
        "{frame}"
    );
    assert!(frame.contains("Start by entering"), "{frame}");
    assert!(!frame.contains("cleared"), "{frame}");
    assert!(!frame.contains("starts over here"), "{frame}");
}

/// A session with a backend attached and nothing asked yet: the Usage and
/// Changes panes say what will appear in them, with the plan's windows drawn
/// waiting for the first reply rather than left out, and the Activity pane,
/// with nothing at work and nothing called, is not drawn at all.
#[test]
fn a_fresh_attached_session_draws_usage_and_changes_and_no_empty_activity_pane() {
    let mut app = empty_session().attached();
    let frame = screen(&mut app, 120, 30);

    assert!(frame.contains("asked of the backend"), "{frame}");
    assert!(frame.contains("Working tree"), "{frame}");
    assert!(!frame.contains("Activity"), "{frame}");
    assert!(!frame.contains("none spawned"), "{frame}");
    assert_snapshot("fresh-120x30", &frame);
}

#[test]
fn a_recorded_prompt_puts_the_question_in_the_transcript_at_both_sizes() {
    assert_snapshot(
        "asking-80x24",
        &screen(&mut session_waiting_on_a_prompt(), 80, 24),
    );
    assert_snapshot(
        "asking-200x60",
        &screen(&mut session_waiting_on_a_prompt(), 200, 60),
    );
}

/// The question stands off the transcript the way a dialog stands off the
/// panes: the two columns right of its frame, from its second row down, and
/// the row under it, from its third column on, are its shadow, in every
/// theme, drawn as a dialog's is: in the shadow's colours, over the
/// transcript's own characters, with no shading glyph laid over a blank.
#[test]
fn the_question_casts_a_shadow_on_the_transcript() {
    for theme in builtins() {
        let mut app = session_waiting_on_a_prompt()
            .with_depth(Depth::Sixteen)
            .with_theme(theme);
        let (width, height) = (80, 24);
        let frame = screen(&mut app, width, height);
        let cells = styles(&mut app, width, height);
        let rows: Vec<Vec<char>> = frame.lines().map(|row| row.chars().collect()).collect();
        let find = |corner: char| {
            rows.iter()
                .enumerate()
                .find_map(|(y, row)| row.iter().position(|&c| c == corner).map(|x| (x, y)))
        };
        let (left, top) = find('┌').expect("the question's top-left corner is on screen");
        let (right, bottom) = find('┘').expect("the question's bottom-right corner is on screen");

        let mut shadow = Vec::new();
        for y in top + 1..=bottom + 1 {
            shadow.extend([(right + 1, y), (right + 2, y)]);
        }
        shadow.extend((left + 2..=right).map(|x| (x, bottom + 1)));
        for (x, y) in shadow {
            let style = cells[y * usize::from(width) + x];
            assert_eq!(
                (style.bg, style.fg),
                (Some(theme.shadow), Some(theme.shadow_fg)),
                "{}: no shadow at column {x}, row {y}:\n{frame}",
                theme.name
            );
            assert_ne!(
                rows[y].get(x),
                Some(&'░'),
                "{}: the shadow hides what is under it at column {x}, row {y}:\n{frame}",
                theme.name
            );
        }
    }
}

/// A session waiting on a `Bash` call whose command is sixty-two lines long,
/// more than any pane these tests draw has rows for.
fn session_waiting_on_a_long_command() -> App {
    let mut app = running_session();
    let mut command = String::from("set -e\ncd /tmp\n");
    for step in 1..=59 {
        command.push_str(&format!("echo step {step} && \\\n"));
    }
    command.push_str("rm -rf ~/important");
    app.apply(&Event::PermissionRequest {
        id: "toolu_long_command".into(),
        tool: "Bash".to_owned(),
        input: format!(
            r#"{{"command":"{}"}}"#,
            command.replace('\\', "\\\\").replace('\n', "\\n")
        ),
        proposal: ran(&command),
        target: Some(command),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    app
}

/// What is asked, where the call starts and every answer are on screen for a
/// prompt taller than the pane, and the rows cut from it say so.
fn assert_a_tall_question_fits(frame: &str) {
    let rows = question_rows(frame);
    assert!(frame.contains("? claude asks"), "{frame}");
    assert!(rows.iter().any(|row| row == "to run Bash"), "{frame}");
    assert!(rows.iter().any(|row| row == "set -e"), "{frame}");
    for option in [
        "▶ 1. Allow once",
        "2. Always allow Bash",
        "3. Always allow this target",
        "4. Deny",
    ] {
        assert!(
            rows.iter().any(|row| row.starts_with(option)),
            "`{option}` is not on screen:\n{frame}"
        );
    }
    assert!(
        rows.iter()
            .any(|row| row.contains("more lines") && row.contains("Ctrl+T")),
        "nothing says the call was cut, or how to read it whole:\n{frame}"
    );
}

#[test]
fn a_question_taller_than_the_pane_keeps_what_is_asked_and_its_answers_on_screen() {
    let small = screen(&mut session_waiting_on_a_long_command(), 80, 24);
    assert_a_tall_question_fits(&small);
    assert_snapshot("asking-long-80x24", &small);

    let large = screen(&mut session_waiting_on_a_long_command(), 120, 40);
    assert_a_tall_question_fits(&large);
    assert_snapshot("asking-long-120x40", &large);
}

/// Ctrl+T draws a long call whole, taller than the pane: the view follows
/// the question's end, where its answers are, and Enter answers it there
/// without the operator scrolling through every row first.
#[test]
fn under_ctrl_t_a_question_taller_than_the_pane_is_still_answered() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let shown = Instant::now();
    let mut app = session_waiting_on_a_long_command().attached();
    app.tick(shown, None);
    screen(&mut app, 80, 24);
    app.on_key_read(
        KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
        alone(shown + ASK_QUIET * 2),
    );
    let frame = screen(&mut app, 80, 24);
    assert!(
        !frame.contains("to run Bash"),
        "the whole call fits:\n{frame}"
    );
    assert!(frame.contains("1. Allow once"), "{frame}");

    app.on_key_read(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        alone(shown + ASK_QUIET * 4),
    );

    assert!(
        answered(&mut app),
        "a question whose answers are on screen took no answer"
    );
}

/// What a question leaves out to stay short — the rest of a long command, a
/// long argument, the end of a tool's name, a target of hundreds of thousands
/// of characters — is behind Ctrl+T for whoever wants it, and never stands
/// between the operator and an answer.
#[test]
fn a_call_shown_in_part_is_answered_without_being_read_whole() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let sql = format!("SELECT 1;{}\nDROP TABLE users;", "\n-- pad".repeat(20));
    let long_tool = format!("mcp__{}", "x".repeat(2_000));
    let huge_target = "y".repeat(400_000);
    let asked = |tool: &str, input: serde_json::Value, target: Option<&str>| {
        let mut app = running_session();
        app.apply(&Event::PermissionRequest {
            id: "toolu_long".into(),
            tool: tool.to_owned(),
            input: input.to_string(),
            proposal: None,
            target: target.map(str::to_owned),
            reason: None,
            agent: None,
            no_standing_answer: false,
        });
        app
    };
    let sessions = [
        ("a long command", session_waiting_on_a_long_command()),
        (
            "a long argument",
            asked("mcp__db__query", serde_json::json!({ "sql": sql }), None),
        ),
        (
            "a long tool name",
            asked(&long_tool, serde_json::json!({ "path": "a" }), Some("a")),
        ),
        (
            "a huge target",
            asked(
                "mcp__fs__read",
                serde_json::json!({ "path": huge_target }),
                Some(&huge_target),
            ),
        ),
    ];
    for (what, app) in sessions {
        let mut app = app.attached();
        let shown = Instant::now();
        app.tick(shown, None);
        screen(&mut app, 80, 24);

        app.on_key_read(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            alone(shown + ASK_QUIET * 2),
        );
        assert!(answered(&mut app), "{what}: Enter did not allow the call");
    }
}

/// A long command is asked about in its first rows, with a row saying how
/// much more there is and that Ctrl+T shows it, and the standing answer that
/// would keep it is not said again whole under the answers; Ctrl+T shows the
/// whole of both.
#[test]
fn a_long_command_is_asked_about_in_a_few_rows_and_ctrl_t_shows_it_whole() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = session_waiting_on_a_long_command();
    let frame = screen(&mut app, 120, 40);
    let call: Vec<String> = call_rows(&frame)
        .iter()
        .map(|row| row.trim_end().to_owned())
        .collect();
    assert_eq!(
        call,
        [
            "set -e",
            "cd /tmp",
            "echo step 1 && \\",
            "… 59 more lines · Ctrl+T shows the whole call",
        ],
        "{frame}"
    );
    assert!(
        !question_rows(&frame)
            .iter()
            .any(|row| row.starts_with("3. niobe saves")),
        "the rule is said again whole without being asked for:\n{frame}"
    );

    app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
    let open = screen(&mut app, 120, 40);
    let rows = question_rows(&open);
    let end = rows
        .iter()
        .position(|row| row == "rm -rf ~/important)")
        .unwrap_or_else(|| panic!("Ctrl+T does not show the rule whole:\n{open}"));
    assert!(
        rows[end..]
            .iter()
            .any(|row| row.starts_with("▶ 1. Allow once")),
        "the answers are not under the rule, at the end the view follows:\n{open}"
    );
    app.scroll_to_head();
    let top = screen(&mut app, 120, 60);
    assert!(
        question_rows(&top)
            .iter()
            .any(|row| row == "echo step 2 && \\"),
        "Ctrl+T does not show the whole command:\n{top}"
    );
}

/// A backend names a call by an id it chooses, and may give a later call
/// the same one: the question for that call is drawn as that call, never as
/// the one before it, so the answer chosen is for what it says.
#[test]
fn a_call_that_reuses_an_earlier_calls_id_is_asked_about_as_itself() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let asking = |tool: &str, target: &str| Event::PermissionRequest {
        id: "t1".into(),
        tool: tool.to_owned(),
        input: serde_json::json!({ "target": target }).to_string(),
        proposal: None,
        target: Some(target.to_owned()),
        reason: None,
        agent: None,
        no_standing_answer: false,
    };

    // One after the other: the first answered, then the second asked.
    let mut app = running_session().attached();
    let shown = Instant::now();
    app.apply(&asking("mcp__fs__read", "notes.txt"));
    app.tick(shown, None);
    let frame = screen(&mut app, 100, 30);
    assert!(frame.contains("notes.txt"), "{frame}");
    app.on_key_read(key(KeyCode::Enter), alone(shown + ASK_QUIET * 2));
    assert!(answered(&mut app));
    app.apply(&asking("Bash", "rm -rf ~"));
    let frame = screen(&mut app, 100, 30);
    assert!(
        frame.contains("rm -rf ~"),
        "the second call is not what is asked:\n{frame}"
    );
    assert!(
        !frame.contains("notes.txt"),
        "the first call is drawn for the second:\n{frame}"
    );

    // Both waiting at once: the second is drawn as itself once it is first.
    let mut app = running_session().attached();
    app.apply(&asking("mcp__fs__read", "notes.txt"));
    app.apply(&asking("Bash", "rm -rf ~"));
    app.tick(shown, None);
    screen(&mut app, 100, 30);
    app.on_key_read(key(KeyCode::Enter), alone(shown + ASK_QUIET * 2));
    let frame = screen(&mut app, 100, 30);
    assert!(
        frame.contains("rm -rf ~"),
        "the second call is not what is asked:\n{frame}"
    );
    assert!(
        !frame.contains("notes.txt"),
        "the first call is drawn for the second:\n{frame}"
    );
}

/// Refusing a call cut to fit needs no reading of it.
#[test]
fn a_call_cut_to_fit_can_be_refused_unread() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let shown = Instant::now();
    let mut app = session_waiting_on_a_long_command().attached();
    app.tick(shown, None);
    screen(&mut app, 80, 24);

    app.on_key_read(key(KeyCode::Char('4')), alone(shown + ASK_QUIET * 2));
    app.on_key_read(key(KeyCode::Enter), alone(shown + ASK_QUIET * 4));

    assert!(answered(&mut app), "a refusal waited on reading the call");
}

/// A key read on its own, at `at`.
fn alone(at: std::time::Instant) -> niobe_tui::app::Arrival {
    niobe_tui::app::Arrival { at, alone: true }
}

fn answered(app: &mut App) -> bool {
    app.take_produced()
        .iter()
        .any(|event| matches!(event, Event::PermissionResponse { .. }))
}

#[test]
fn a_question_on_a_window_too_small_to_draw_it_takes_no_answer_until_the_window_grows() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::{Duration, Instant};

    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let shown = Instant::now();
    let mut app = session_waiting_on_a_prompt().attached();
    app.tick(shown, None);
    let frame = screen(&mut app, 60, 20);
    assert!(!frame.contains("claude asks"), "{frame}");

    app.on_key_read(key(KeyCode::Down), alone(shown + ASK_QUIET * 2));
    app.on_key_read(key(KeyCode::Enter), alone(shown + ASK_QUIET * 4));
    app.on_key_read(key(KeyCode::Char('2')), alone(shown + ASK_QUIET * 6));

    assert!(!answered(&mut app), "a call was answered off screen");
    assert!(app.take_rules().is_empty());
    assert!(app.asking().is_some());
    let frame = screen(&mut app, 60, 20);
    assert!(
        frame.contains("Not taken as an answer: the window is too small"),
        "{frame}"
    );

    let grown = shown + Duration::from_secs(10);
    app.tick(grown, None);
    let frame = screen(&mut app, 80, 24);
    assert!(frame.contains("claude asks"), "{frame}");
    app.on_key_read(key(KeyCode::Enter), alone(grown + ASK_QUIET / 5));
    assert!(
        !answered(&mut app),
        "a key pressed as the question came into view answered it"
    );

    app.on_key_read(key(KeyCode::Enter), alone(grown + ASK_QUIET * 3));
    assert!(answered(&mut app), "the question on screen took no answer");
    assert!(app.asking().is_none());
}

/// A session the agent put two questions to, as the `AskUserQuestion` of a
/// real session asked them: one answer of two, each saying what it means,
/// then several of three.
fn session_asking_questions() -> App {
    let mut app = running_session();
    app.apply(&questions_put());
    app
}

/// The request [`session_asking_questions`] puts its two questions in.
fn questions_put() -> Event {
    let choice = |label: &str, means: Option<&str>| niobe_core::Choice {
        label: label.to_owned(),
        description: means.map(str::to_owned),
        preview: None,
    };
    Event::PermissionRequest {
        id: "toolu_questions".into(),
        tool: "AskUserQuestion".to_owned(),
        input: r#"{"questions":[{"question":"The loop is done. Is pushing to main the deploy, or should I also cut a release?"}]}"#
            .to_owned(),
        target: None,
        proposal: Some(Proposal::new(
            Action::Questions {
                questions: vec![
                    niobe_core::Question {
                        header: Some("Deploy".to_owned()),
                        text: "The loop is done. Is pushing to main the deploy, or should I \
                               also cut a release?"
                            .to_owned(),
                        options: vec![
                            choice(
                                "Push to main is deploy (Recommended)",
                                Some("Already done for every fix, with CI green. Nothing more to do."),
                            ),
                            choice(
                                "Also cut a release now",
                                Some("Run the gate, bump the version, tag it and push the tag."),
                            ),
                        ],
                        multiple: false,
                    },
                    niobe_core::Question {
                        header: Some("Build".to_owned()),
                        text: "Which platforms?".to_owned(),
                        options: vec![
                            choice("macOS", None),
                            choice("Linux", None),
                            choice("Windows", None),
                        ],
                        multiple: true,
                    },
                ],
            },
            ["questions"],
        )),
        reason: None,
        agent: None,
        no_standing_answer: false,
    }
}

/// The words on the top border of the question's frame, between `┌─` and the
/// rule that runs to its corner.
fn question_title(frame: &str) -> Option<String> {
    let row = frame.lines().find(|row| row.contains("┌─ "))?;
    let (_, after) = row.split_once("┌─ ")?;
    let (title, _) = after.split_once(" ─")?;
    Some(title.to_owned())
}

/// Choosing "Chat about this" is drawn as the operator's answer, and the
/// call it refused as a call that went as it should — no failure, no
/// "denied", none of the words Niobe sent the agent — live and read back
/// alike, and under Ctrl+O as talked over.
#[test]
fn questions_talked_over_are_drawn_as_the_operators_answer_live_and_read_back() {
    use niobe_core::ToolOutcome;
    use niobe_tui::app::Answer;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let started = Event::ToolCallStart {
        id: "toolu_questions".into(),
        name: "AskUserQuestion".to_owned(),
        input: "{}".to_owned(),
        summary: None,
        agent: None,
        touches: Vec::new(),
    };
    let mut live = running_session().attached();
    live.apply(&started);
    live.apply(&questions_put());
    live.answer(Answer::No);
    let produced = live.take_produced();
    let [
        response @ Event::PermissionResponse {
            message: Some(said),
            ..
        },
    ] = produced.as_slice()
    else {
        panic!("the questions are refused to talk over: {produced:?}");
    };
    let refused = Event::ToolCallEnd {
        id: "toolu_questions".into(),
        name: "AskUserQuestion".to_owned(),
        input: "{}".to_owned(),
        output: said.clone(),
        bytes: 0,
        outcome: ToolOutcome::Denied,
        summary: None,
        exit_code: None,
        error: Some(said.clone()),
        command: None,
        untrimmed: None,
        decided: None,
        images: Vec::new(),
    };
    live.apply(&refused);
    let mut read_back = running_session();
    for event in [&started, &questions_put(), response, &refused] {
        read_back.apply(event);
    }

    // The menu row says whether a backend is attached, which one read back
    // never is; everything under it is the same.
    let body = |frame: &str| frame.lines().skip(1).collect::<Vec<_>>().join("\n");
    let frame = screen(&mut live, 100, 30);
    assert_eq!(body(&frame), body(&screen(&mut read_back, 100, 30)));
    assert!(frame.contains("Chat about this"), "{frame}");
    let opening: String = said.chars().take(30).collect();
    let asked_row_failed = |frame: &str| {
        frame
            .lines()
            .any(|row| row.contains("AskUserQuestion") && row.contains('\u{2717}'))
    };
    for absent in ["denied", opening.as_str()] {
        assert!(!frame.contains(absent), "{absent:?} in {frame}");
    }
    assert!(!asked_row_failed(&frame), "{frame}");
    assert_snapshot("questions_talked_over", &frame);

    let every_call = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL);
    live.on_key(every_call);
    read_back.on_key(every_call);
    let full = screen(&mut live, 100, 30);
    assert_eq!(body(&full), body(&screen(&mut read_back, 100, 30)));
    assert!(full.contains("talked over"), "{full}");
    for absent in ["denied", opening.as_str()] {
        assert!(!full.contains(absent), "{absent:?} in {full}");
    }
    assert!(!asked_row_failed(&full), "{full}");
    assert_snapshot("questions_talked_over_every_call", &full);
}

/// What the operator asks about a question and is told is drawn in its
/// frame, under its answers, which are still there to choose; the key line
/// names `?` and, once something was told, `r`.
#[test]
fn what_was_asked_about_a_question_and_told_is_drawn_in_its_frame() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut app = session_asking_questions().attached();
    let shown = Instant::now();
    app.tick(shown, None);
    let frame = screen(&mut app, 100, 30);
    assert!(frame.contains("? ask about it"), "{frame}");
    assert!(!frame.contains("r ask again"), "nothing told yet: {frame}");

    let mut at = shown + ASK_QUIET * 2;
    for code in std::iter::once(KeyCode::Char('?'))
        .chain("Does a release need CI?".chars().map(KeyCode::Char))
        .chain([KeyCode::Enter])
    {
        app.on_key_read(key(code), alone(at));
        at += ASK_QUIET * 2;
    }
    let Event::PermissionRequest {
        proposal: Some(proposal),
        ..
    } = questions_put()
    else {
        unreachable!("questions_put puts questions");
    };
    let Action::Questions { questions } = proposal.action().clone() else {
        unreachable!("questions_put puts questions");
    };
    let sent = niobe_core::clarifying(&questions[0], "Does a release need CI?");
    assert_eq!(app.take_asides().len(), 1);
    let waiting = screen(&mut app, 100, 30);
    assert!(
        waiting.contains("Asking beside the conversation"),
        "{waiting}"
    );

    app.apply(&Event::SideAnswered {
        question: sent,
        answer: niobe_core::event::SideAnswer::Said(
            "Yes: the release workflow runs the gate first.".to_owned(),
        ),
    });
    let frame = screen(&mut app, 100, 30);
    let rows = question_rows(&frame);
    assert!(
        rows.iter()
            .any(|row| row == "You asked: Does a release need CI?"),
        "{frame}"
    );
    assert!(
        rows.iter()
            .any(|row| row == "Yes: the release workflow runs the gate first."),
        "{frame}"
    );
    assert!(
        rows.iter()
            .any(|row| row.starts_with("▶ 1. Push to main is deploy (Recommended)")),
        "the answers are still there: {frame}"
    );
    assert!(frame.contains("r ask again"), "{frame}");
    assert!(!answered(&mut app), "asking answered nothing");
    assert_snapshot("question-clarified-100x30", &frame);
}

/// A question the agent puts to the operator is drawn as the question —
/// what is asked, in words, and the answers it offers with what each means —
/// not as a tool to allow, and with no standing answer on offer.
#[test]
fn a_question_the_agent_asks_is_drawn_as_its_question_and_answers() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut app = session_asking_questions().attached();
    let shown = Instant::now();
    app.tick(shown, None);
    let frame = screen(&mut app, 100, 30);
    let rows = question_rows(&frame);
    assert!(!frame.contains("to run"), "{frame}");
    assert!(!frame.contains("Allow"), "{frame}");
    assert_eq!(
        question_title(&frame).as_deref(),
        Some("Deploy · question 1 of 2"),
        "{frame}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("question 1 of 2")),
        "{frame}"
    );
    assert!(!frame.contains("claude asks"), "{frame}");
    assert!(!frame.contains("blocks"), "{frame}");
    assert!(
        rows.iter()
            .any(|row| row.starts_with("The loop is done. Is pushing to main the deploy,")),
        "{frame}"
    );
    assert!(
        rows.iter()
            .any(|row| row.starts_with("▶ 1. Push to main is deploy (Recommended)")),
        "{frame}"
    );
    assert!(
        rows.iter()
            .any(|row| row == "Run the gate, bump the version, tag it and push"),
        "{frame}"
    );
    assert!(
        rows.iter().any(|row| row.starts_with("3. Chat about this")),
        "{frame}"
    );
    assert_snapshot("questions-asked-100x30", &frame);

    app.on_key_read(key(KeyCode::Enter), alone(shown + ASK_QUIET * 2));
    assert!(!answered(&mut app), "a question is left to answer");
    app.on_key_read(key(KeyCode::Char(' ')), alone(shown + ASK_QUIET * 4));
    let frame = screen(&mut app, 100, 30);
    let rows = question_rows(&frame);
    assert_eq!(
        question_title(&frame).as_deref(),
        Some("Build · question 2 of 2"),
        "{frame}"
    );
    assert!(rows.iter().any(|row| row == "▶ 1. [x] macOS"), "{frame}");
    assert!(rows.iter().any(|row| row == "2. [ ] Linux"), "{frame}");
    assert!(frame.contains("Space tick"), "{frame}");
    assert_snapshot("questions-several-100x30", &frame);
}

/// Once answered, the question box goes, and each answer stays in the
/// transcript as the operator's own message, with the question it answers
/// quoted in its bubble, as a messenger quotes the message a reply is to.
#[test]
fn the_answers_to_the_agents_questions_stay_in_the_transcript() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut app = session_asking_questions().attached();
    let shown = Instant::now();
    app.tick(shown, None);
    let _ = screen(&mut app, 100, 30);
    app.on_key_read(key(KeyCode::Down), alone(shown + ASK_QUIET * 2));
    app.on_key_read(key(KeyCode::Enter), alone(shown + ASK_QUIET * 3));
    let _ = screen(&mut app, 100, 30);
    app.on_key_read(key(KeyCode::Char(' ')), alone(shown + ASK_QUIET * 5));
    app.on_key_read(key(KeyCode::Down), alone(shown + ASK_QUIET * 6));
    app.on_key_read(key(KeyCode::Char(' ')), alone(shown + ASK_QUIET * 7));
    app.on_key_read(key(KeyCode::Enter), alone(shown + ASK_QUIET * 8));
    assert!(app.asking().is_none(), "both questions are answered");

    let frame = screen(&mut app, 100, 30);
    assert!(frame.contains("Also cut a release now"), "{frame}");
    assert!(frame.contains("▎ Which platforms?"), "{frame}");
    assert!(frame.contains("macOS, Linux"), "{frame}");
    assert_snapshot("questions-answered-100x30", &frame);
}

/// The rows of the question box, with its borders and the pane's taken off.
/// A session the agent put one question to, written in markdown — a list,
/// emphasis and code — with answers that carry previews, as Claude Code's
/// `AskUserQuestion` offers them.
fn session_asking_in_markdown() -> App {
    let mut app = running_session();
    let choice = |label: &str, means: &str, preview: Option<&str>| niobe_core::Choice {
        label: label.to_owned(),
        description: Some(means.to_owned()),
        preview: preview.map(str::to_owned),
    };
    app.apply(&Event::PermissionRequest {
        id: "toolu_markdown".into(),
        tool: "AskUserQuestion".to_owned(),
        input: r#"{"questions":[{"question":"Where do the raw generations live?"}]}"#.to_owned(),
        target: None,
        proposal: Some(Proposal::new(
            Action::Questions {
                questions: vec![niobe_core::Question {
                    header: Some("Large files".to_owned()),
                    text: "Where do **raw generations** live? Each is:\n\n\
                           - about 1–2 MB\n\
                           - kept under `art/sources/`"
                        .to_owned(),
                    options: vec![
                        choice(
                            "Outside git (Recommended)",
                            "Ignored by git; only *approved* art is committed.",
                            Some("```gitignore\nart/sources/\n```"),
                        ),
                        choice("Git LFS", "Everything versioned.", None),
                    ],
                    multiple: false,
                }],
            },
            ["questions"],
        )),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    app
}

/// The frame takes the transcript's width but for its shadow, and the
/// agent's markdown is drawn as markdown: a list as a list, emphasis and
/// code without their marks.
#[test]
fn a_question_in_markdown_is_drawn_as_markdown_across_the_transcript() {
    let mut app = session_asking_in_markdown().attached();
    app.tick(std::time::Instant::now(), None);
    let frame = screen(&mut app, 160, 40);
    let rows = question_rows(&frame);
    assert!(
        rows.iter()
            .any(|row| row == "Where do raw generations live? Each is:"),
        "{frame}"
    );
    assert!(rows.iter().any(|row| row == "• about 1–2 MB"), "{frame}");
    assert!(
        rows.iter().any(|row| row == "• kept under art/sources/"),
        "{frame}"
    );
    assert!(
        rows.iter()
            .any(|row| row == "Ignored by git; only approved art is committed."),
        "{frame}"
    );
    assert!(!frame.contains("**") && !frame.contains('`'), "{frame}");
    let top = frame
        .lines()
        .find(|row| row.contains("┌─ "))
        .expect("the question is framed");
    let corner = top
        .chars()
        .position(|c| c == '┐')
        .expect("its top right corner");
    let pane = top
        .chars()
        .skip(corner + 1)
        .position(|c| c == '┃' || c == '█')
        .unwrap_or_else(|| panic!("the pane's right edge: {frame}"));
    // Its shadow's two columns, and the transcript's own margin.
    assert!(
        pane <= 3,
        "the frame stops {pane} columns short of the pane: {frame}"
    );
}

/// An answer being written is the answer and nothing else: the keys under
/// it say what Enter does.
#[test]
fn an_answer_being_written_is_not_explained_under_itself() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut app = session_asking_in_markdown().attached();
    let shown = Instant::now();
    app.tick(shown, None);
    app.on_key_read(key(KeyCode::Tab), alone(shown + ASK_QUIET * 2));
    for c in "great".chars() {
        app.on_key(key(KeyCode::Char(c)));
    }
    let frame = screen(&mut app, 100, 30);
    let rows = question_rows(&frame);
    assert!(rows.iter().any(|row| row == "› great▏"), "{frame}");
    assert!(!frame.contains("Sent as your answer"), "{frame}");
    assert!(frame.contains("Ctrl+J new line"), "{frame}");

    app.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
    for c in "but dark".chars() {
        app.on_key(key(KeyCode::Char(c)));
    }
    let frame = screen(&mut app, 100, 30);
    let cells = question_cells(&frame);
    let at = cells
        .iter()
        .position(|row| row.trim_end() == "› great")
        .unwrap_or_else(|| panic!("the first line: {frame}"));
    assert_eq!(
        cells.get(at + 1).map(|row| row.trim_end()),
        Some("  but dark▏"),
        "{frame}"
    );
}

/// The cursor of an answer being written is drawn where the arrows left it,
/// and what is typed goes in there.
#[test]
fn an_answer_being_written_draws_its_cursor_where_the_arrows_left_it() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut app = session_asking_in_markdown().attached();
    let shown = Instant::now();
    app.tick(shown, None);
    app.on_key_read(key(KeyCode::Tab), alone(shown + ASK_QUIET * 2));
    for c in "grat".chars() {
        app.on_key(key(KeyCode::Char(c)));
    }
    for _ in 0..2 {
        app.on_key(key(KeyCode::Left));
    }
    let frame = screen(&mut app, 100, 30);
    let rows = question_rows(&frame);
    assert!(rows.iter().any(|row| row == "› gr▏at"), "{frame}");

    app.on_key(key(KeyCode::Char('e')));
    let frame = screen(&mut app, 100, 30);
    let rows = question_rows(&frame);
    assert!(rows.iter().any(|row| row == "› gre▏at"), "{frame}");
}

/// A question put aside with Esc says so where the keys went — the prompt —
/// and on itself, and a click on it brings the keyboard back to it.
#[test]
fn a_question_put_aside_says_how_to_come_back_and_a_click_on_it_does() {
    use niobe_tui::app::{ASK_QUIET, AskFocus};
    use ratatui::crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use std::time::Instant;

    let mut app = session_asking_in_markdown().attached();
    let shown = Instant::now();
    app.tick(shown, None);
    app.on_key_read(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        alone(shown + ASK_QUIET * 2),
    );
    assert_eq!(app.ask_focus(), AskFocus::Deferred);
    let frame = screen(&mut app, 100, 30);
    assert!(frame.contains("Esc back to this question"), "{frame}");
    assert!(
        frame.contains("Esc goes back to the question"),
        "the prompt says where the keys went: {frame}"
    );

    let row = frame
        .lines()
        .position(|row| row.contains("Git LFS"))
        .expect("the question is on screen");
    let column = frame
        .lines()
        .nth(row)
        .and_then(|line| line.chars().position(|c| c == 'G'));
    let at = |kind| MouseEvent {
        kind,
        column: u16::try_from(column.expect("a column")).expect("narrow"),
        row: u16::try_from(row).expect("short"),
        modifiers: KeyModifiers::NONE,
    };
    app.on_mouse(at(MouseEventKind::Down(MouseButton::Left)));
    app.on_mouse(at(MouseEventKind::Up(MouseButton::Left)));
    assert_eq!(app.ask_focus(), AskFocus::Choosing);
}

/// The answer under the cursor shows the preview the agent drew of it, and
/// `n` writes notes that are drawn under the answers.
#[test]
fn the_answer_under_the_cursor_shows_its_preview_and_n_writes_notes() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut app = session_asking_in_markdown().attached();
    let shown = Instant::now();
    app.tick(shown, None);
    let frame = screen(&mut app, 120, 40);
    let lines: Vec<&str> = frame.lines().collect();
    let preview = lines
        .iter()
        .position(|row| row.contains("│ Preview of 1. Outside git"))
        .unwrap_or_else(|| panic!("the preview is headed: {frame}"));
    // Drawn as markdown: the fence's language is its head, and the line in
    // it is behind the code block's own gutter.
    assert!(lines[preview + 1].contains("╭ gitignore"), "{frame}");
    assert!(lines[preview + 2].contains("│ art/sources/"), "{frame}");
    assert!(frame.contains("n notes"), "{frame}");

    app.on_key_read(key(KeyCode::Down), alone(shown + ASK_QUIET * 2));
    let frame = screen(&mut app, 120, 40);
    assert!(!frame.contains("Preview of"), "Git LFS has none: {frame}");

    app.on_key(key(KeyCode::Char('n')));
    for c in "dark".chars() {
        app.on_key(key(KeyCode::Char(c)));
    }
    let frame = screen(&mut app, 120, 40);
    let rows = question_rows(&frame);
    assert!(rows.iter().any(|row| row == "Notes: dark▏"), "{frame}");
    assert!(
        rows.iter().any(|row| row.starts_with("▶ 2. Git LFS")),
        "the answer the notes are about stays lit: {frame}"
    );
}

/// A preview the agent wrote as lines of code with no fence is drawn line
/// for line, indented as written, as the CLI draws it in its monospace box:
/// read as one paragraph it ran every statement into the next. So is what
/// an answer means where the agent broke it over lines.
#[test]
fn a_preview_and_a_meaning_keep_the_lines_the_agent_wrote() {
    let mut app = running_session();
    app.apply(&Event::PermissionRequest {
        id: "toolu_lines".into(),
        tool: "AskUserQuestion".to_owned(),
        input: "{}".to_owned(),
        target: None,
        proposal: Some(Proposal::new(
            Action::Questions {
                questions: vec![niobe_core::Question {
                    header: None,
                    text: "Which rule?".to_owned(),
                    options: vec![niobe_core::Choice {
                        label: "Optional borrows".to_owned(),
                        description: Some(
                            "y is a view of the element.\nParity with Rust.".to_owned(),
                        ),
                        preview: Some(
                            "var l = List([Handle(id: 1)])\n\
                             var y Handle? = l[0]  // borrows the element\n\
                             if y {\n\
                             \tprintln(y.id)  // ok, hook not run\n\
                             }"
                            .to_owned(),
                        ),
                    }],
                    multiple: false,
                }],
            },
            ["questions"],
        )),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    let mut app = app.attached();
    app.tick(std::time::Instant::now(), None);
    let frame = screen(&mut app, 120, 40);
    let cells = question_cells(&frame);
    let at = cells
        .iter()
        .position(|row| row.starts_with("var l = "))
        .unwrap_or_else(|| panic!("the preview's first line: {frame}"));
    let drawn: Vec<&str> = cells[at..at + 4].iter().map(|row| row.trim_end()).collect();
    assert_eq!(
        drawn,
        [
            "var l = List([Handle(id: 1)])",
            "var y Handle? = l[0]  // borrows the element",
            "if y {",
            "    println(y.id)  // ok, hook not run",
        ],
        "{frame}"
    );
    let rows = question_rows(&frame);
    let meaning = rows
        .iter()
        .position(|row| row == "y is a view of the element.")
        .unwrap_or_else(|| panic!("the meaning's first line: {frame}"));
    assert_eq!(rows[meaning + 1], "Parity with Rust.", "{frame}");
}

/// A preview longer than the pane has room for gives way before the
/// answers it is about: they stay on screen, and Enter still answers.
#[test]
fn a_long_preview_gives_way_to_the_answers_on_a_short_pane() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let mut app = running_session();
    let long: String = (1..=60).map(|n| format!("line {n}\n\n")).collect();
    app.apply(&Event::PermissionRequest {
        id: "toolu_long".into(),
        tool: "AskUserQuestion".to_owned(),
        input: "{}".to_owned(),
        target: None,
        proposal: Some(Proposal::new(
            Action::Questions {
                questions: vec![niobe_core::Question {
                    header: None,
                    text: "Which?".to_owned(),
                    options: vec![niobe_core::Choice {
                        label: "This one".to_owned(),
                        description: None,
                        preview: Some(long),
                    }],
                    multiple: false,
                }],
            },
            ["questions"],
        )),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    let mut app = app.attached();
    let shown = Instant::now();
    app.tick(shown, None);
    let frame = screen(&mut app, 80, 24);
    let rows = question_rows(&frame);
    assert!(
        rows.iter().any(|row| row.starts_with("▶ 1. This one")),
        "{frame}"
    );
    assert!(frame.contains("Ctrl+T shows it"), "{frame}");
    assert!(!frame.contains("line 60"), "{frame}");

    app.on_key_read(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        alone(shown + ASK_QUIET * 2),
    );
    assert!(app.asking().is_none(), "the answer on screen was taken");
}

/// Ctrl+T on a question shows the whole of the preview under the cursor and
/// nothing of the call's arguments as sent: the questions are drawn from
/// them already, and the JSON they came in only says each of them again.
#[test]
fn ctrl_t_on_a_question_opens_its_preview_and_not_the_arguments_as_sent() {
    use niobe_tui::app::ASK_QUIET;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    let mut app = running_session();
    let long: String = (1..=12).map(|n| format!("line {n}\n")).collect();
    let input = serde_json::json!({
        "questions": [{
            "question": "Which?",
            "header": "Pick",
            "multiSelect": false,
            "options": [{"label": "This one", "description": "", "preview": long}],
        }],
    })
    .to_string();
    app.apply(&Event::PermissionRequest {
        id: "toolu_open".into(),
        tool: "AskUserQuestion".to_owned(),
        input,
        target: None,
        proposal: Some(Proposal::new(
            Action::Questions {
                questions: vec![niobe_core::Question {
                    header: Some("Pick".to_owned()),
                    text: "Which?".to_owned(),
                    options: vec![niobe_core::Choice {
                        label: "This one".to_owned(),
                        description: None,
                        preview: Some(long),
                    }],
                    multiple: false,
                }],
            },
            ["questions"],
        )),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    let mut app = app.attached();
    let shown = Instant::now();
    app.tick(shown, None);
    app.on_key_read(
        KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
        alone(shown + ASK_QUIET * 2),
    );
    let frame = screen(&mut app, 100, 50);
    assert!(frame.contains("line 12"), "the preview is whole: {frame}");
    assert!(!frame.contains("\"questions\""), "{frame}");
    assert!(!frame.contains("multiSelect"), "{frame}");
}

fn question_rows(frame: &str) -> Vec<String> {
    frame
        .lines()
        .filter_map(|row| row.split('│').nth(1))
        .map(|row| row.trim().to_owned())
        .collect()
}

/// The rows of the question box with its borders and their one-cell margins
/// taken off, and nothing else: each is the frame's inner width, and its
/// spaces, leading or trailing, are its own.
fn question_cells(frame: &str) -> Vec<String> {
    frame
        .lines()
        .filter_map(|row| row.split('│').nth(1))
        .map(|row| {
            let row = row.strip_prefix(' ').unwrap_or(row);
            row.strip_suffix(' ').unwrap_or(row).to_owned()
        })
        .collect()
}

#[test]
fn the_question_shows_what_would_run_and_every_way_to_answer_it() {
    use niobe_tui::app::Answer;

    let mut app = session_waiting_on_a_prompt().attached();
    let frame = screen(&mut app, 120, 30);

    assert!(frame.contains("? claude asks"), "{frame}");
    assert!(frame.contains("blocks turn 1"), "{frame}");
    let rows = question_rows(&frame);
    assert!(rows.iter().any(|row| row == "to run Read"), "{frame}");
    // The target once: the key that holds it is not said again by key.
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("/repo/notes.txt") && !row.contains("niobe saves"))
            .count(),
        1,
        "{frame}"
    );
    // Numbered, the first selected, each with what choosing it does.
    for (number, label, hint) in [
        ("▶ 1.", "Allow once", "this call only"),
        ("2.", "Always allow Read", "niobe saves Read"),
        (
            "3.",
            "Always allow this target",
            "niobe saves Read(/repo/notes.txt)",
        ),
        ("4.", "Deny", "the call does not run"),
    ] {
        assert!(
            rows.iter()
                .any(|row| row.starts_with(&format!("{number} {label}")) && row.ends_with(hint)),
            "option {number} does not read `{label} … {hint}`:\n{frame}"
        );
    }
    assert!(frame.contains("Tab type your own"), "{frame}");
    assert!(frame.contains("Esc decide later"), "{frame}");
    // In the transcript, not over it: the panes and the ask bar are still
    // drawn around it.
    assert!(frame.contains(" Usage "), "{frame}");
    assert!(frame.contains("Ask for a change"), "{frame}");

    // Answered, the question goes and the session is drawn as it was.
    app.answer(Answer::Once);
    assert_eq!(
        screen(&mut app, 120, 30),
        screen(&mut running_session().attached(), 120, 30),
        "the question left something behind on the frame"
    );
}

/// A session waiting on a call the bridge read as what it would do: its
/// arguments as the CLI sends them, and the proposal read out of them.
fn session_asked(tool: &str, input: serde_json::Value, proposal: Proposal) -> App {
    let mut app = running_session();
    let target = ["command", "file_path"]
        .iter()
        .find_map(|key| input.get(key)?.as_str())
        .map(str::to_owned);
    app.apply(&Event::PermissionRequest {
        id: "toolu_proposed".into(),
        tool: tool.to_owned(),
        input: input.to_string(),
        target,
        proposal: Some(proposal),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    app
}

const EDIT_OLD: &str = "    if cached:\n        return cached.body\n    response = get(url)";
const EDIT_NEW: &str = "    if cached and cached.etag:\n        headers[\"If-None-Match\"] = cached.etag\n    response = get(url, headers=headers)";

fn session_waiting_on_an_edit() -> App {
    session_asked(
        "Edit",
        serde_json::json!({
            "file_path": "/repo/catalog/fetch.py",
            "old_string": EDIT_OLD,
            "new_string": EDIT_NEW,
            "replace_all": false,
        }),
        Proposal::new(
            Action::Replace {
                path: "/repo/catalog/fetch.py".to_owned(),
                old: EDIT_OLD.to_owned(),
                new: EDIT_NEW.to_owned(),
                every: false,
            },
            ["file_path", "old_string", "new_string", "replace_all"],
        ),
    )
}

#[test]
fn an_edit_question_shows_the_lines_it_removes_and_adds_and_ctrl_t_what_is_sent() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    for (width, height) in [(80, 24), (120, 30)] {
        let mut app = session_waiting_on_an_edit();
        let frame = screen(&mut app, width, height);
        let rows = question_rows(&frame);
        // A pane too short for the whole question cuts the change, as it
        // cuts any arguments, and keeps what is asked and every answer.
        let whole = height >= 30;
        for (row, shown) in [
            ("/repo/catalog/fetch.py", true),
            ("-     if cached:", true),
            ("-         return cached.body", true),
            ("+     if cached and cached.etag:", true),
            ("+         headers[\"If-None-Match\"] = cached.etag", whole),
        ] {
            assert_eq!(
                rows.iter().any(|drawn| drawn == row),
                shown,
                "{row}:\n{frame}"
            );
        }
        // The count of what is not drawn is the change's lines less the ones
        // that are, read off the fixture and the frame and not off the code.
        let changed = EDIT_OLD.lines().count() + EDIT_NEW.lines().count();
        let drawn = rows
            .iter()
            .filter(|row| row.starts_with("- ") || row.starts_with("+ "))
            .count();
        let said = format!(
            "… {} more lines · Ctrl+T shows the whole call",
            changed - drawn
        );
        assert_eq!(rows.contains(&said), !whole, "{said}:\n{frame}");
        assert!(
            !rows.iter().any(|row| row.starts_with('{')),
            "no JSON until Ctrl+T:\n{frame}"
        );
        assert_snapshot(&format!("asking-edit-{width}x{height}"), &frame);

        app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
        let sent = screen(&mut app, width, height);
        assert!(
            question_rows(&sent)
                .iter()
                .any(|row| row.starts_with(r#"{"file_path":"/repo/catalog/fetch.py""#)),
            "Ctrl+T shows the arguments as sent:\n{sent}"
        );
    }
}

#[test]
fn a_write_question_shows_the_lines_written_and_that_what_the_file_held_is_not_in_the_call() {
    let content = "# Caching\n\nResponses are kept with their etag.\n";
    for (width, height) in [(80, 24), (120, 30)] {
        let mut app = session_asked(
            "Write",
            serde_json::json!({"file_path": "/repo/docs/caching.md", "content": content}),
            Proposal::new(
                Action::Write {
                    path: "/repo/docs/caching.md".to_owned(),
                    content: content.to_owned(),
                    existed: Some(true),
                },
                ["file_path", "content"],
            ),
        );
        let frame = screen(&mut app, width, height);
        let rows = question_rows(&frame);
        for row in [
            "/repo/docs/caching.md",
            "+ # Caching",
            "+ Responses are kept with their etag.",
        ] {
            assert!(rows.iter().any(|drawn| drawn == row), "{row}:\n{frame}");
        }
        assert!(frame.contains("what it held is not in the call"), "{frame}");
        assert!(!rows.iter().any(|row| row.starts_with('-')), "{frame}");
        assert_snapshot(&format!("asking-write-{width}x{height}"), &frame);
    }
}

#[test]
fn a_bash_question_shows_the_command_once_and_its_description() {
    for (width, height) in [(80, 24), (120, 30)] {
        let mut app = session_asked(
            "Bash",
            serde_json::json!({"command": "cargo test -p catalog", "description": "Run the catalog tests"}),
            Proposal::new(
                Action::Command {
                    command: "cargo test -p catalog".to_owned(),
                },
                ["command"],
            ),
        );
        let frame = screen(&mut app, width, height);
        let rows = question_rows(&frame);
        assert_eq!(
            rows.iter()
                .filter(|row| row.contains("cargo test -p catalog"))
                .count(),
            // The command, and the standing answer that names it.
            1 + usize::from(frame.contains("Bash(cargo test -p catalog)")),
            "{frame}"
        );
        assert!(
            rows.iter()
                .any(|row| row == "description: Run the catalog tests"),
            "{frame}"
        );
        assert_snapshot(&format!("asking-bash-{width}x{height}"), &frame);
    }
}

#[test]
fn the_selected_answer_is_a_solid_bar_as_well_as_a_mark() {
    let mut app = session_waiting_on_a_prompt().with_theme(classic());
    let bar = (
        Some(classic().pane_bg),
        Some(classic().title),
        ratatui::style::Modifier::BOLD,
    );
    let face = |style: Option<Style>| style.map(|s| (s.fg, s.bg, s.add_modifier));
    for text in ["▶ 1.", "Allow once", "this call only"] {
        assert_eq!(
            face(style_at(&mut app, 120, 30, text)),
            Some(bar),
            "`{text}` is not on the inverted bar"
        );
    }
    assert_ne!(
        face(style_at(&mut app, 120, 30, "Always allow Read")),
        Some(bar)
    );
}

#[test]
fn a_standing_answer_too_long_for_its_column_is_said_whole_under_ctrl_t() {
    let mut app = running_session();
    let command = "grep -rn description --include=Cargo.toml . | grep -v target";
    app.apply(&Event::PermissionRequest {
        id: "toolu_mcp".into(),
        tool: "mcp__claude_ai_Notion__notion-search".to_owned(),
        input: format!(r#"{{"command":"{command}"}}"#),
        target: Some(command.to_owned()),
        proposal: None,
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    let frame = screen(&mut app, 120, 30);
    let rows = question_rows(&frame);
    assert!(
        !rows.iter().any(|row| row.starts_with("3. niobe saves")),
        "the rule is said again whole without being asked for:\n{frame}"
    );

    assert!(
        rows.iter()
            .any(|row| row.starts_with("2. Always allow Notion·search")),
        "the tool's option does not name it the way the timeline does:\n{frame}"
    );
    app.on_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('t'),
        ratatui::crossterm::event::KeyModifiers::CONTROL,
    ));
    let frame = screen(&mut app, 120, 30);
    let rule: String = question_cells(&frame)
        .into_iter()
        .skip_while(|row| !row.starts_with("3. niobe saves"))
        .take_while(|row| !row.trim().is_empty())
        .collect();
    assert_eq!(
        rule.trim_end(),
        format!("3. niobe saves mcp__claude_ai_Notion__notion-search({command})"),
        "the rule the operator would save is not shown whole:\n{frame}"
    );
}

/// A session whose agent edited its own notes twice in a row, after a
/// reply: what the backend marks as the agent's memory rather than the
/// project's.
fn session_that_updated_its_memory() -> App {
    use niobe_core::event::ChangeScope;

    let mut app = empty_session();
    app.apply(&Event::AssistantMessage {
        text: "Noting the sweep's numbering for next time.".to_owned(),
        agent: None,
    });
    let notes = "/home/me/notes/-w-app/memory";
    for (id, file, line) in [("m1", "sweeps.md", 7), ("m2", "MEMORY.md", 3)] {
        let path = format!("{notes}/{file}");
        app.apply(&Event::ToolCallStart {
            id: id.into(),
            name: "Edit".to_owned(),
            input: path.clone(),
            summary: Some(path.clone()),
            agent: None,
            touches: Vec::new(),
        });
        app.apply(&Event::ToolCallEnd {
            id: id.into(),
            name: "Edit".to_owned(),
            input: path.clone(),
            output: String::new(),
            bytes: 120,
            outcome: niobe_core::event::ToolOutcome::Ok,
            summary: Some(path.clone()),
            command: None,
            untrimmed: None,
            exit_code: None,
            error: None,
            decided: None,
            images: Vec::new(),
        });
        app.apply(&Event::FileChange {
            path,
            added: Some(1),
            removed: Some(1),
            hunks: vec![common::hunk(
                line,
                line,
                &["-modified: 2026-10-03", "+modified: 2026-10-04"],
            )],
            scope: ChangeScope::AgentMemory,
        });
    }
    app
}

#[test]
fn edits_to_the_agents_own_notes_are_one_row_naming_them_and_ctrl_t_shows_the_diff() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = session_that_updated_its_memory();
    app.show_every_call();
    let frame = screen(&mut app, 120, 30);
    let rows: Vec<&str> = frame.lines().filter(|row| row.contains("memory")).collect();
    assert_eq!(rows.len(), 1, "{frame}");
    assert!(
        rows[0].contains("updated memory · sweeps.md, MEMORY.md"),
        "{frame}"
    );
    assert!(
        !frame.contains("modified: 2026"),
        "a diff is drawn:\n{frame}"
    );
    assert!(!frame.contains("/home/me"), "a path is drawn:\n{frame}");
    assert_snapshot("memory-120x30", &frame);

    app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
    let open = screen(&mut app, 120, 30);
    assert_eq!(
        open.matches("+ modified: 2026-10-04").count(),
        2,
        "Ctrl+T does not show the edits:\n{open}"
    );
}

/// What an MCP tool that creates a page sends: a parent named by its id, and
/// one page whose body is markdown with line breaks and a table in it —
/// arguments the backend names no target in, so the question has only the
/// arguments to show.
const PAGE_ARGUMENTS: &str = concat!(
    r#"{"parent":{"data_source_id":"615238cb-8caf-4c56-a853-7769d8ab7051"},"#,
    r#""pages":[{"properties":{"Name":"Etag support","Status":"Not started","#,
    r#""Priority":"High","date:Due:start":"2026-10-04","date:Due:is_datetime":0},"#,
    r#""content":"**Severity:** High\n## Report\nThe fetcher downloads every manifest again.\n"#,
    r#"| before | after |\n|---|---|\n| 200 | 304 |\n## Where\n- catalog/fetch.ts"}]}"#
);

fn session_asked_to_create_a_page() -> App {
    let mut app = running_session();
    app.apply(&Event::PermissionRequest {
        id: "toolu_page".into(),
        tool: "mcp__claude_ai_Notion__notion-create-pages".to_owned(),
        input: PAGE_ARGUMENTS.to_owned(),
        target: None,
        proposal: None,
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    app
}

/// The rows of a question between what it asks and its answers, or the rule
/// an answer keeps said whole above them: the call.
fn call_rows(frame: &str) -> Vec<String> {
    let said_whole = |row: &str| {
        row.split_once(". ").is_some_and(|(number, rest)| {
            number.parse::<usize>().is_ok() && rest.starts_with("niobe saves")
        })
    };
    question_cells(frame)
        .into_iter()
        .skip_while(|row| !row.starts_with("to run "))
        .skip(1)
        .take_while(|row| !row.contains("1. Allow once") && !said_whole(row))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .skip_while(|row| row.trim().is_empty())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

/// A tool the backend named no target for is asked about as Claude Code asks
/// about one: each argument on a row of its own, `key: value`, the value
/// cut at the frame — the JSON a list or an object is sent as, a string's
/// first line — and Ctrl+T shows the arguments as they are sent.
#[test]
fn a_tool_with_no_target_is_asked_about_one_row_to_an_argument_and_ctrl_t_shows_what_is_sent() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = session_asked_to_create_a_page();
    let frame = screen(&mut app, 100, 60);
    let rows = question_rows(&frame);
    assert!(
        rows.iter().any(|row| row == "to run Notion·create-pages"),
        "{frame}"
    );
    let call: Vec<String> = call_rows(&frame)
        .iter()
        .map(|row| row.trim_end().to_owned())
        .collect();
    assert_eq!(call.len(), 2, "{frame}");
    assert!(
        call[0].starts_with(r#"pages: [{"content":"**Severity:** High\n## Report"#)
            && call[0].ends_with('…'),
        "{frame}"
    );
    assert!(
        call[1].starts_with(r#"parent: {"data_source_id":"615238cb-"#),
        "{frame}"
    );

    app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
    let open = screen(&mut app, 100, 60);
    assert_eq!(
        call_rows(&open).concat().trim_end(),
        PAGE_ARGUMENTS,
        "Ctrl+T does not show the arguments as they are sent:\n{open}"
    );
}

#[test]
fn a_standing_answer_for_a_tool_with_no_target_says_what_it_keeps_in_words() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = session_asked_to_create_a_page();
    let frame = screen(&mut app, 120, 60);
    let rows = question_rows(&frame);
    let always = rows
        .iter()
        .find(|row| row.starts_with("2. Always allow Notion·create-pages"))
        .unwrap_or_else(|| panic!("no standing answer for the tool:\n{frame}"));
    assert!(
        always.ends_with("saved in this repo's config"),
        "`{always}` does not say what is kept and where:\n{frame}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("mcp__")),
        "the rule's own spelling is said without being asked for:\n{frame}"
    );
    assert!(
        !rows.iter().any(|row| row.starts_with("2. saved")),
        "a consequence that fits on its row is said again under the answers:\n{frame}"
    );

    app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
    let open = screen(&mut app, 120, 60);
    assert!(
        question_cells(&open).iter().any(
            |row| row.trim_end() == "2. niobe saves mcp__claude_ai_Notion__notion-create-pages"
        ),
        "Ctrl+T does not show the rule as it is kept:\n{open}"
    );
}

#[test]
fn a_question_about_a_tool_with_no_target_is_drawn_as_its_picture() {
    assert_snapshot(
        "asking-mcp-100x40",
        &screen(&mut session_asked_to_create_a_page(), 100, 40),
    );
}

/// Every row of the question box between its top and bottom borders has its
/// right border in the column the top border's `┐` is in.
fn assert_the_question_box_holds(frame: &str) {
    let rows: Vec<Vec<char>> = frame.lines().map(|row| row.chars().collect()).collect();
    let top = rows
        .iter()
        .position(|row| row.iter().collect::<String>().contains("? claude asks"))
        .unwrap_or_else(|| panic!("no question is drawn:\n{frame}"));
    let column = rows[top]
        .iter()
        .position(|&cell| cell == '┐')
        .unwrap_or_else(|| panic!("the question's top border has no corner:\n{frame}"));
    let bottom = (top..rows.len())
        .find(|&at| rows[at].get(column) == Some(&'┘'))
        .unwrap_or_else(|| panic!("the question's bottom border is not under its top:\n{frame}"));
    for (at, row) in rows.iter().enumerate().take(bottom).skip(top + 1) {
        assert_eq!(
            row.get(column),
            Some(&'│'),
            "row {at} breaks the question's right border:\n{frame}"
        );
    }
}

#[test]
fn a_long_mcp_tool_name_keeps_the_questions_border_and_reads_whole() {
    let name = "create_pull_request_review_comment_reply_with_a_suggested_change";
    let label = format!("github·{name}");
    assert!(label.chars().count() >= 64);
    for (width, height) in [(80, 24), (100, 40)] {
        let mut app = running_session();
        app.apply(&Event::PermissionRequest {
            id: "toolu_long_name".into(),
            tool: format!("mcp__github__{name}"),
            input: r#"{"body":"looks good"}"#.to_owned(),
            target: None,
            proposal: None,
            reason: None,
            agent: None,
            no_standing_answer: false,
        });
        let frame = screen(&mut app, width, height);
        assert_the_question_box_holds(&frame);
        let head: String = question_cells(&frame)
            .into_iter()
            .skip_while(|row| !row.starts_with("to run "))
            .take_while(|row| !row.trim().is_empty() && !row.contains("body"))
            .map(|row| row.trim_end().to_owned())
            .collect();
        assert_eq!(
            head,
            format!("to run {label}"),
            "{width}x{height}:\n{frame}"
        );
    }
}

#[test]
fn a_control_character_in_a_question_does_not_move_its_border() {
    for (target, input) in [
        (None, "{\"cmd\":\"\u{1b}[31mred\u{1b}[0m\"}".to_owned()),
        (
            Some("printf 'a\rb'".to_owned()),
            "{\"command\":\"printf 'a\rb'\"}".to_owned(),
        ),
        (
            Some("echo \u{0}nul\u{7}bell".to_owned()),
            "{\"command\":\"echo \u{0}nul\u{7}bell\"}".to_owned(),
        ),
    ] {
        let mut app = running_session();
        app.apply(&Event::PermissionRequest {
            id: "toolu_control".into(),
            tool: "Bash".to_owned(),
            input,
            proposal: target.as_deref().and_then(ran),
            target,
            reason: None,
            agent: None,
            no_standing_answer: false,
        });
        assert_the_question_box_holds(&screen(&mut app, 100, 40));
    }
}

#[test]
fn a_long_request_wraps_inside_the_question() {
    let mut app = running_session();
    let command = format!("echo {}", "word ".repeat(40));
    app.apply(&Event::PermissionRequest {
        id: "toolu_long".into(),
        tool: "Bash".to_owned(),
        input: format!(r#"{{"command":"{}"}}"#, command.trim()),
        target: Some(command.trim().to_owned()),
        proposal: ran(command.trim()),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    let frame = screen(&mut app, 200, 60);

    let call: String = question_cells(&frame)
        .into_iter()
        .take_while(|row| !row.starts_with("▶ 1."))
        .collect();
    let words = call.matches("word").count();
    // Forty in the command, none cut off, and not again in the arguments.
    assert_eq!(words, 40, "{frame}");
    assert!(frame.lines().all(|row| text_width(row) <= 200));
}

/// A session waiting on a `Bash` call whose command means what its spacing
/// says: an indented Python body, a tab, and a quoted string and a comment
/// with runs of spaces in them.
fn session_waiting_on_a_spaced_command() -> App {
    let mut app = running_session();
    let command = "python3 -c '\nclass H:\n    def log(self, a): pass\n\tprint(\"a    b\")\n' # three   spaces";
    app.apply(&Event::PermissionRequest {
        id: "toolu_spaced".into(),
        tool: "Bash".to_owned(),
        input: format!(
            r#"{{"command":"{}"}}"#,
            command
                .replace('"', "\\\"")
                .replace('\n', "\\n")
                .replace('\t', "\\t")
        ),
        target: Some(command.to_owned()),
        proposal: ran(command),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    app
}

#[test]
fn the_question_draws_a_command_with_every_space_and_tab_it_has() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = session_waiting_on_a_spaced_command();
    let frame = screen(&mut app, 120, 40);
    let rows = question_cells(&frame);
    app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
    let sent = screen(&mut app, 120, 40);
    let sent_rows = question_cells(&sent);
    let from = |rows: &[String], first: &str, count: usize| -> Vec<String> {
        rows.iter()
            .map(|row| row.trim_end().to_owned())
            .skip_while(|row| row != first)
            .take(count)
            .collect()
    };
    // The command's first rows, and the arguments as they are sent only on
    // Ctrl+T.
    assert!(
        !rows.iter().any(|row| row.starts_with(r#"{"command""#)),
        "{frame}"
    );
    assert_eq!(
        from(&rows, "python3 -c '", 4),
        [
            "python3 -c '",
            "class H:",
            "    def log(self, a): pass",
            "… 2 more lines · Ctrl+T shows the whole call",
        ],
        "{frame}"
    );
    let arguments: String = sent_rows
        .iter()
        .skip_while(|row| !row.starts_with(r#"{"command""#))
        .take_while(|row| !row.trim().is_empty())
        .cloned()
        .collect();

    assert_eq!(
        from(&sent_rows, "python3 -c '", 5),
        [
            "python3 -c '",
            "class H:",
            "    def log(self, a): pass",
            "    print(\"a    b\")",
            "' # three   spaces",
        ],
        "{sent}"
    );
    assert_eq!(
        arguments.trim_end(),
        r#"{"command":"python3 -c '\nclass H:\n    def log(self, a): pass\n\tprint(\"a    b\")\n' # three   spaces"}"#,
        "the arguments are not drawn as they arrived:\n{sent}"
    );
    assert_eq!(
        from(&sent_rows, "3. niobe saves Bash(python3 -c '", 5),
        [
            "3. niobe saves Bash(python3 -c '",
            "class H:",
            "    def log(self, a): pass",
            "    print(\"a    b\")",
            "' # three   spaces)",
        ],
        "the rule the operator would save is not drawn as it is kept:\n{sent}"
    );
    assert_snapshot("asking-spaced-120x40", &frame);
}

#[test]
fn under_ctrl_t_a_short_standing_answer_with_a_tab_in_it_is_repeated_as_it_is_kept() {
    let mut app = running_session();
    app.apply(&Event::PermissionRequest {
        id: "toolu_tab".into(),
        tool: "Bash".to_owned(),
        input: r#"{"command":"ls\t-l"}"#.to_owned(),
        target: Some("ls\t-l".to_owned()),
        proposal: ran("ls\t-l"),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    app.on_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('t'),
        ratatui::crossterm::event::KeyModifiers::CONTROL,
    ));
    let frame = screen(&mut app, 120, 30);
    let rows = question_cells(&frame);

    assert!(
        rows.iter()
            .any(|row| row.trim_end() == "3. niobe saves Bash(ls  -l)"),
        "the rule is drawn only on its row, its tab a single space:\n{frame}"
    );
}

fn text_width(row: &str) -> usize {
    row.chars().count()
}

#[test]
fn a_question_put_off_stays_in_the_transcript_and_says_it_is_waiting() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = session_waiting_on_a_prompt();
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let frame = screen(&mut app, 120, 30);

    assert!(frame.contains("? claude asks"), "{frame}");
    assert!(frame.contains("the turn waits on your answer"), "{frame}");
    assert!(frame.contains("Esc back to this question"), "{frame}");
    assert!(
        !frame.contains("▶"),
        "a put-off question still shows a live selection"
    );
}

#[test]
fn an_answer_being_written_is_shown_in_the_question_with_where_it_goes() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = session_waiting_on_a_prompt();
    for code in [KeyCode::Tab, KeyCode::Char('n'), KeyCode::Char('o')] {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    let frame = screen(&mut app, 120, 30);

    assert!(frame.contains("› no▏"), "{frame}");
    assert!(
        frame.contains("the call does not run, and the agent is given"),
        "{frame}"
    );
    assert!(frame.contains("Enter send"), "{frame}");
    assert_eq!(app.composed(), "", "the words went to the composer");
}

#[test]
fn a_question_arriving_while_scrolled_back_does_not_move_the_view() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = running_session();
    screen(&mut app, 120, 30);
    app.on_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    let before = screen(&mut app, 120, 30);
    // The transcript grows by the question, so the scrollbar's thumb may move
    // down its track; the lines in view are what must not.
    let top = |frame: &str| {
        frame
            .lines()
            .take(10)
            .collect::<Vec<_>>()
            .join("\n")
            .replace('█', &FOCUS_SIDE.to_string())
    };

    app.apply(&Event::PermissionRequest {
        id: "toolu_read".into(),
        tool: "Read".to_owned(),
        input: r#"{"file_path":"/repo/notes.txt"}"#.to_owned(),
        target: Some("/repo/notes.txt".to_owned()),
        proposal: None,
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    let after = screen(&mut app, 120, 30);

    assert_eq!(top(&before), top(&after), "the question moved the view");
    assert!(after.contains("A question is waiting"), "{after}");
}

/// A prompt sent from this shell, with a call of its turn still running, a
/// minute and a quarter in by the clock the event loop hands the shell.
fn session_at_work() -> App {
    use std::time::{Duration, Instant};

    let mut app = App::new(Repo {
        name: "example-app".to_owned(),
        branch: Some("main".to_owned()),
        ..Repo::default()
    })
    .attached();
    for c in "fix the etag test".chars() {
        app.type_into_composer(ratatui_textarea::Input {
            key: ratatui_textarea::Key::Char(c),
            ..Default::default()
        });
    }
    app.submit();
    let t0 = Instant::now();
    app.tick(t0, None);
    app.apply(&Event::ToolCallStart {
        id: "t1".into(),
        name: "Bash".to_owned(),
        input: r#"{"command":"npm test -- fetch"}"#.to_owned(),
        summary: Some("npm test -- fetch".to_owned()),
        agent: None,
        touches: Vec::new(),
    });
    app.tick(t0 + Duration::from_secs(75), None);
    app
}

/// A terminal cell cannot hold a tab, and a row drawn on one line has no
/// column for one to line up: a literal tab in what a call does is a space,
/// in the call's row and in the activity row under the transcript.
#[test]
fn a_tab_in_what_a_call_does_is_drawn_as_a_space() {
    let mut app = at_work(running_session(), std::time::Duration::from_secs(5));
    app.apply(&Event::ToolCallStart {
        id: "t1".into(),
        name: "Bash".to_owned(),
        input: r#"{"command":"printf 'a\tb'"}"#.to_owned(),
        summary: Some("printf 'a\tb'".to_owned()),
        agent: None,
        touches: Vec::new(),
    });
    let frame = screen(&mut app, 120, 40);
    assert!(!frame.contains("printf 'ab'"), "{frame}");
    assert!(frame.contains("running Bash  printf 'a b'"), "{frame}");
}

/// A question no standing rule answers puts the turn's working line on the
/// operator, and its call is an entry that needs them.
#[test]
fn a_question_mid_turn_says_the_turn_is_waiting_on_the_operator() {
    let mut app = session_at_work();
    app.apply(&Event::PermissionRequest {
        id: "t1".into(),
        tool: "Bash".to_owned(),
        input: r#"{"command":"npm test -- fetch"}"#.to_owned(),
        target: Some("npm test -- fetch".to_owned()),
        proposal: None,
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    assert_eq!(
        app.entries().last().map(|entry| entry.attention),
        Some(niobe_core::Attention::NeedsYou)
    );
    let frame = screen(&mut app, 80, 24);
    assert!(frame.contains("waiting on you"), "{frame}");
    assert_snapshot("waiting-on-you-80x24", &frame);
}

/// Notable only, the transcript keeps what was said, written and asked, and
/// each run of reads and searches between is one row that counts them.
#[test]
fn notable_only_counts_the_routine_entries_it_leaves_out_at_both_sizes() {
    let mut app = running_session();
    let whole = screen(&mut app, 200, 60);
    app.show_notable_only();
    for (name, width, height) in [
        ("notable-only-80x24", 80, 24),
        ("notable-only-200x60", 200, 60),
    ] {
        let frame = screen(&mut app, width, height);
        assert!(frame.contains("routine entr"), "{frame}");
        assert_ne!(frame, whole);
        assert_snapshot(name, &frame);
    }
    app.show_notable_only();
    assert_eq!(screen(&mut app, 200, 60), whole, "the key shows them again");
}

#[test]
fn a_turn_at_work_says_so_under_the_transcript_until_it_ends() {
    let mut app = session_at_work();
    let frame = screen(&mut app, 80, 24);
    assert!(
        frame.contains("running Bash  npm test -- fetch · 1m 15s"),
        "{frame}"
    );
    assert_snapshot("working-80x24", &frame);

    app.apply(&Event::TurnEnded);
    let frame = screen(&mut app, 80, 24);
    assert!(!frame.contains("running Bash"), "{frame}");
}

/// While the backend compacts the conversation the line under the
/// transcript says so, with a spinner of its own, rather than reading as a
/// turn thinking; once it is done, a row says what it shrank the context from
/// and to — the floor the backend reported until the next request measures
/// the second, as the Usage pane's context row does — and the rule under the
/// turn names it as a compaction.
/// A prompt sent while a clear waits on the backend is held until the
/// conversation has started over, and the rule above the composer says so
/// while the transcript, which is the conversation being put away, does not
/// show it.
#[test]
fn a_prompt_held_behind_a_clear_is_said_on_the_rule_above_the_composer() {
    let mut app = App::new(Repo::default()).attached();
    app.apply(&Event::Commands {
        commands: vec![niobe_core::event::SlashCommand {
            name: "clear".to_owned(),
            description: String::new(),
            argument_hint: None,
            mid_prompt: false,
        }],
    });
    for prompt in ["/clear", "say kiwi"] {
        for c in prompt.chars() {
            app.type_into_composer(ratatui_textarea::Input {
                key: ratatui_textarea::Key::Char(c),
                ..Default::default()
            });
        }
        app.submit();
    }
    let held = screen(&mut app, 80, 24);
    assert!(
        held.contains("1 prompt waits for the conversation to start over"),
        "{held}"
    );
    assert!(!held.contains("say kiwi"), "{held}");

    app.apply(&Event::Cleared);
    app.settle_clear();
    let sent = screen(&mut app, 80, 24);
    assert!(!sent.contains("waits for the conversation"), "{sent}");
    assert!(sent.contains("say kiwi"), "{sent}");
}

#[test]
fn a_compaction_is_shown_as_one_while_it_runs_and_after() {
    use std::time::{Duration, Instant};

    let mut app = App::new(Repo {
        name: "example-app".to_owned(),
        branch: Some("main".to_owned()),
        ..Repo::default()
    })
    .attached();
    app.apply(&Event::Commands {
        commands: vec![niobe_core::event::SlashCommand {
            name: "compact".to_owned(),
            description: "Clear history but keep a summary".to_owned(),
            argument_hint: None,
            mid_prompt: false,
        }],
    });
    app.apply(&Event::Context(niobe_core::event::Context {
        tokens: 192_000,
        model: "opus-5".to_owned(),
        window: Some(1_000_000),
    }));
    for c in "/compact".chars() {
        app.type_into_composer(ratatui_textarea::Input {
            key: ratatui_textarea::Key::Char(c),
            ..Default::default()
        });
    }
    app.submit();
    let t0 = Instant::now();
    app.tick(t0, None);
    app.apply(&Event::CompactionStarted);
    app.tick(t0 + Duration::from_secs(38), None);
    let frame = screen(&mut app, 80, 24);
    assert!(frame.contains("compacting context · 38s"), "{frame}");
    assert!(!frame.contains("thinking"), "{frame}");
    assert_snapshot("compacting-80x24", &frame);

    app.apply(&Event::CompactionEnded);
    app.apply(&Event::Compacted {
        trigger: CompactTrigger::Manual,
        before: Some(192_000),
        after: Some(4_282),
    });
    app.apply(&Event::TurnEnded);
    let frame = screen(&mut app, 80, 24);
    assert!(
        frame.contains("⇣ context compacted · 192k → ≥4282 tokens"),
        "{frame}"
    );
    assert!(!frame.contains("compacting context"), "{frame}");
    let wide = screen(&mut app, 120, 30);
    assert!(wide.contains("≥4282 / 1.0M"), "{wide}");
    assert!(!wide.contains("192k / 1.0M"), "{wide}");
    assert_snapshot("compacted-floor-120x30", &wide);

    app.apply(&Event::Context(niobe_core::event::Context {
        tokens: 18_000,
        model: "opus-5".to_owned(),
        window: Some(1_000_000),
    }));
    let frame = screen(&mut app, 80, 24);
    assert!(
        frame.contains("⇣ context compacted · 192k → 18k tokens"),
        "{frame}"
    );
    let wide = screen(&mut app, 120, 30);
    assert!(wide.contains(" 18k / 1.0M"), "{wide}");
    assert!(!wide.contains('≥'), "{wide}");
    assert_snapshot("compacted-80x24", &frame);
}

/// The profile is the Settings sheet's to name: on the menu row, beside the
/// plan the backend names, a profile called after a plan read as a second.
#[test]
fn a_selected_profile_is_not_named_in_the_menu_row_with_nothing_yet_listening() {
    let mut app = empty_session().with_profile(SelectedProfile {
        name: "work".to_owned(),
        backend: Backend::Claude,
        models: Vec::new(),
        billing: None,
    });

    for (width, height) in [(80, 24), (120, 30)] {
        let frame = screen(&mut app, width, height);
        let menu = frame.lines().next().unwrap_or_default();
        assert!(
            !menu.contains("work") && !menu.contains("claude ·"),
            "{frame}"
        );
    }
    let wide = screen(&mut app, 120, 30);
    let menu = wide.lines().next().unwrap_or_default();
    assert!(
        menu.contains("○ not attached"),
        "a prompt typed here goes nowhere and the row did not say so:\n{wide}"
    );
}

#[test]
fn a_model_the_operator_moved_to_is_what_the_menu_row_names() {
    let mut app = running_session();
    let menu = |app: &mut App| {
        screen(app, 120, 30)
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    assert!(menu(&mut app).contains("opus-5"), "{}", menu(&mut app));

    app.apply(&Event::ModelSelected {
        model: "haiku".to_owned(),
    });

    let row = menu(&mut app);
    assert!(
        row.contains("haiku") && !row.contains("opus-5"),
        "the menu row named the model the session moved off:\n{row}"
    );
}

#[test]
fn the_model_list_shows_what_the_profile_offers_and_when_a_choice_lands() {
    let mut app = running_session().attached().with_profile(SelectedProfile {
        name: "max".to_owned(),
        backend: Backend::Claude,
        models: vec!["opus-5".to_owned(), "sonnet-5".to_owned()],
        billing: None,
    });
    open_models(&mut app);

    let frame = screen(&mut app, 120, 30);
    assert!(
        frame.contains(&format!("{FOCUS_EDGE} Model {FOCUS_EDGE}")),
        "{frame}"
    );
    assert!(frame.contains("opus-5"), "{frame}");
    assert!(frame.contains("sonnet-5"), "{frame}");
    assert!(
        frame.contains("applied from the next turn"),
        "the list did not say when a choice takes effect:\n{frame}"
    );
    // Its keys whole, though the box is sized for the model names.
    for (width, height) in [(80, 24), (120, 30)] {
        let frame = screen(&mut app, width, height);
        assert!(
            frame.contains("Esc keep") && frame.contains("this one"),
            "{frame}"
        );
        assert_snapshot(&format!("model-list-{width}x{height}"), &frame);
    }
}

/// Where the backend takes `/effort`, the model list carries the effort
/// too: every level, the one shown marked, and the keys that move it.
#[test]
fn the_model_list_sets_the_effort_beside_the_model() {
    let mut app = running_session().attached().with_profile(SelectedProfile {
        name: "max".to_owned(),
        backend: Backend::Claude,
        models: vec!["opus-5".to_owned(), "sonnet-5".to_owned()],
        billing: None,
    });
    app.apply(&Event::Commands {
        commands: vec![niobe_core::event::SlashCommand {
            name: "effort".to_owned(),
            description: String::new(),
            argument_hint: None,
            mid_prompt: false,
        }],
    });
    app.apply(&Event::ModelConfigured {
        model: "opus-5".to_owned(),
        effort: Some("high".to_owned()),
    });
    let wide = screen(&mut app, 120, 30);
    let row = wide.lines().next().unwrap_or_default();
    assert!(row.contains("opus-5  high effort"), "{wide}");
    open_models(&mut app);
    app.on_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Right,
        ratatui::crossterm::event::KeyModifiers::NONE,
    ));

    for (width, height) in [(80, 24), (120, 30)] {
        let frame = screen(&mut app, width, height);
        assert!(
            frame.contains("Effort  low  medium  high  xhigh  max"),
            "{frame}"
        );
        assert!(frame.contains("←→ effort"), "{frame}");
        assert_snapshot(&format!("model-list-effort-{width}x{height}"), &frame);
    }
}

/// The twelve models the `claude` CLI listed in its answer to `initialize` on
/// a Max login, as Claude Code 2.1.288 listed them: id, name, what it is for
/// and the release it runs on.
const OFFERED: &[(&str, &str, &str, &str)] = &[
    (
        "default",
        "Default (recommended)",
        "Sonnet 5.5 · Efficient for routine tasks",
        "claude-sonnet-5-5",
    ),
    (
        "opus",
        "Opus 5.5",
        "For complex work and everyday tasks",
        "claude-opus-5-5",
    ),
    (
        "fable",
        "Fable 5.1",
        "For your toughest challenges",
        "claude-fable-5-1",
    ),
    (
        "sonnet",
        "Sonnet 5.5",
        "Most efficient for simpler tasks",
        "claude-sonnet-5-5",
    ),
    (
        "haiku",
        "Haiku 4.5",
        "Fastest for quick answers",
        "claude-haiku-4-5-20251001",
    ),
    (
        "claude-sonnet-5",
        "Sonnet 5",
        "Efficient for routine tasks",
        "claude-sonnet-5",
    ),
    (
        "claude-opus-5",
        "Opus 5",
        "Best for everyday, complex tasks",
        "claude-opus-5",
    ),
    (
        "claude-fable-5",
        "Fable 5",
        "Most capable for your hardest and longest-running tasks",
        "claude-fable-5",
    ),
    (
        "claude-opus-4-8",
        "Opus 4.8",
        "Best for everyday, complex tasks",
        "claude-opus-4-8",
    ),
    (
        "claude-opus-4-7",
        "Opus 4.7",
        "Best for everyday, complex tasks",
        "claude-opus-4-7",
    ),
    (
        "claude-opus-4-6",
        "Opus 4.6",
        "Best for everyday, complex tasks",
        "claude-opus-4-6",
    ),
    (
        "claude-sonnet-4-6",
        "Sonnet 4.6",
        "Efficient for routine tasks",
        "claude-sonnet-4-6",
    ),
];

fn offered() -> Event {
    Event::Models {
        models: OFFERED
            .iter()
            .map(
                |(id, name, description, resolves_to)| niobe_core::event::ModelOption {
                    id: (*id).to_owned(),
                    name: Some((*name).to_owned()),
                    description: Some((*description).to_owned()),
                    resolves_to: Some((*resolves_to).to_owned()),
                    auto_mode: None,
                    effort_levels: None,
                },
            )
            .collect(),
    }
}

/// Opens the model list, as Model › Switch model… and `/model` do.
fn open_models(app: &mut App) {
    app.perform(niobe_tui::menu::Action::SwitchModel);
}

/// The list is every model the backend offers: each one's name, the id
/// choosing it sends, and what it is for.
#[test]
fn the_model_list_shows_every_model_the_backend_offers_by_name_and_id() {
    let mut app = running_session().attached().with_profile(SelectedProfile {
        name: "max".to_owned(),
        backend: Backend::Claude,
        models: Vec::new(),
        billing: None,
    });
    app.apply(&offered());
    open_models(&mut app);

    let frame = screen(&mut app, 120, 30);
    for (id, name, _, _) in OFFERED {
        assert!(frame.contains(id) && frame.contains(name), "{id}:\n{frame}");
    }
    assert!(frame.contains("For your toughest"), "{frame}");
    for (width, height) in [(80, 24), (120, 30)] {
        assert_snapshot(
            &format!("model-list-offered-{width}x{height}"),
            &screen(&mut app, width, height),
        );
    }
}

/// A list longer than the screen is tall scrolls with the cursor: the row it
/// is on and the keys under the list are drawn wherever it goes, so Enter
/// never picks a model nobody can see.
#[test]
fn a_model_list_taller_than_the_screen_keeps_the_cursor_and_the_keys_in_view() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = running_session().attached().with_profile(SelectedProfile {
        name: "max".to_owned(),
        backend: Backend::Claude,
        models: Vec::new(),
        billing: None,
    });
    app.apply(&Event::Models {
        models: (0..40)
            .map(|n| niobe_core::event::ModelOption {
                id: format!("model-{n:02}"),
                name: Some(format!("Model {n:02}")),
                description: Some("A model".to_owned()),
                resolves_to: None,
                auto_mode: None,
                effort_levels: None,
            })
            .collect(),
    });
    open_models(&mut app);
    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
    let steps = std::iter::repeat_n(down, 39).chain(std::iter::repeat_n(up, 39));
    let mut at = 0_usize;
    for (step, key) in std::iter::once(None).chain(steps.map(Some)).enumerate() {
        if let Some(key) = key {
            app.on_key(key);
            at = match key.code {
                KeyCode::Down => at + 1,
                _ => at - 1,
            };
        }
        let frame = screen(&mut app, 80, 24);
        assert!(
            frame
                .lines()
                .any(|row| row.contains(&format!("› Model {at:02}"))),
            "step {step}: the cursor on Model {at:02} is not drawn:\n{frame}"
        );
        assert!(
            frame.contains("Esc keep this one"),
            "step {step}: the keys are not drawn:\n{frame}"
        );
    }
}

/// A profile that names models shows those, in its order, and says how many
/// of the backend's it leaves out.
#[test]
fn a_profile_naming_models_shows_those_and_how_many_more_the_backend_offers() {
    let mut app = running_session().attached().with_profile(SelectedProfile {
        name: "max".to_owned(),
        backend: Backend::Claude,
        models: vec!["fable".to_owned(), "claude-opus-4-8".to_owned()],
        billing: None,
    });
    app.apply(&offered());
    open_models(&mut app);

    let frame = screen(&mut app, 120, 30);
    let fable = frame.find("Fable 5.1").expect("the profile's first model");
    let opus = frame.find("Opus 4.8").expect("the profile's second model");
    assert!(fable < opus, "{frame}");
    assert!(!frame.contains("Haiku 4.5"), "{frame}");
    assert!(frame.contains("10 more the backend offers"), "{frame}");
}

/// What the binary reads for a repository laid out as this one is: a
/// `CLAUDE.md` that only imports `AGENTS.md`, a `CLAUDE.md` in the home
/// directory above it, the user's own importing a second file, and the
/// backend's notes — an index and two entries.
fn remembered() -> Vec<niobe_tui::MemoryFile> {
    use niobe_tui::memory::Scope;
    let file = |scope, path: &str, named: &str, depth, text: &str, note: Option<&str>| {
        niobe_tui::MemoryFile {
            scope,
            path: path.to_owned(),
            named: named.to_owned(),
            depth,
            text: Some(text.to_owned()),
            bytes: Some(text.len() as u64),
            note: note.map(str::to_owned),
            editable: Some(format!("/home/me/{named}")),
        }
    };
    let notes = "~/.claude/projects/-home-me-src-niobe/memory";
    vec![
        file(
            Scope::User,
            "~/.claude/CLAUDE.md",
            "/home/me/.claude/CLAUDE.md",
            0,
            "@RTK.md\n",
            None,
        ),
        file(
            Scope::Imported,
            "~/.claude/RTK.md",
            "/home/me/.claude/RTK.md",
            1,
            "# RTK\n\nrtk gain\n",
            None,
        ),
        file(
            Scope::Parent,
            "~/CLAUDE.md",
            "/home/me/CLAUDE.md",
            0,
            "Use the graph first.\n",
            None,
        ),
        file(
            Scope::Project,
            "CLAUDE.md",
            "CLAUDE.md",
            0,
            "@AGENTS.md\n",
            None,
        ),
        file(
            Scope::Imported,
            "AGENTS.md",
            "AGENTS.md",
            1,
            "# AI Agent Guidelines\n\nWhen working on this project, adopt the persona of a\nPrincipal Rust Engineer.\n\n## 0. The project\n\nNiobe is a terminal coding agent.\n",
            None,
        ),
        file(
            Scope::AutoMemory,
            &format!("{notes}/MEMORY.md"),
            "/home/me/MEMORY.md",
            0,
            "- [Priorities](priorities.md) — what matters first\n- [Facts](facts.md) — verified CLI facts\n",
            None,
        ),
        file(
            Scope::AutoEntry,
            "priorities.md",
            "/home/me/priorities.md",
            1,
            "awareness first\n",
            Some("what matters first"),
        ),
        file(
            Scope::AutoEntry,
            "facts.md",
            "/home/me/facts.md",
            1,
            "init repeats\n",
            Some("verified CLI facts"),
        ),
    ]
}

/// F8 lists every file the agent is given, in the order it is given them,
/// each import under the file importing it, with its size and whether the
/// session changed it; Enter shows one's text in the shell.
#[test]
fn f8_shows_what_the_agent_is_told_and_remembers_in_the_shell() {
    use ratatui::crossterm::event::KeyCode;
    let mut app = running_session();
    app.apply(&Event::FileChange {
        path: "AGENTS.md".to_owned(),
        added: Some(1),
        removed: Some(0),
        hunks: Vec::new(),
        scope: niobe_core::ChangeScope::Project,
    });
    press(&mut app, KeyCode::F(8));
    assert!(app.take_memory_request());
    app.set_memory(remembered());

    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains(" Memory "), "{frame}");
    for said in [
        "user",
        "imported",
        "parent",
        "project",
        "auto-memory",
        "note",
    ] {
        assert!(frame.contains(said), "{said}:\n{frame}");
    }
    assert!(frame.contains("what matters first"), "{frame}");
    assert!(frame.contains("changed"), "AGENTS.md was changed:\n{frame}");
    assert_snapshot("memory-view-120x30", &frame);

    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("Memory · AGENTS.md"), "{frame}");
    assert!(frame.contains("Principal Rust Engineer"), "{frame}");
    assert_snapshot("memory-reading-120x30", &frame);
}

/// A file read in the Memory view scrolls no further than its end, so the
/// first Up after any number of Downs moves it back a line.
#[test]
fn f8_reading_a_file_scrolled_past_its_end_moves_back_on_the_first_up() {
    use ratatui::crossterm::event::KeyCode;
    let mut app = running_session();
    press(&mut app, KeyCode::F(8));
    assert!(app.take_memory_request());
    let text: String = (1..=40).map(|n| format!("line {n}\n")).collect();
    app.set_memory(vec![niobe_tui::MemoryFile {
        scope: niobe_tui::memory::Scope::Project,
        path: "CLAUDE.md".to_owned(),
        named: "CLAUDE.md".to_owned(),
        depth: 0,
        bytes: Some(text.len() as u64),
        text: Some(text),
        note: None,
        editable: Some("/home/me/CLAUDE.md".to_owned()),
    }]);
    press(&mut app, KeyCode::Enter);
    for _ in 0..60 {
        press(&mut app, KeyCode::Down);
        screen(&mut app, 120, 30);
    }
    let at_the_end = screen(&mut app, 120, 30);
    assert!(at_the_end.contains("line 40"), "{at_the_end}");

    press(&mut app, KeyCode::Up);
    let one_up = screen(&mut app, 120, 30);
    assert_ne!(one_up, at_the_end, "the first Up did not move the file");
    assert!(!one_up.contains("line 40"), "{one_up}");
}

/// A file the agent is given that is too large to read is listed with its
/// size, and says its text is not shown, rather than being left out.
#[test]
fn f8_lists_a_file_too_large_to_read_with_its_size() {
    use ratatui::crossterm::event::KeyCode;
    let mut app = running_session();
    press(&mut app, KeyCode::F(8));
    assert!(app.take_memory_request());
    app.set_memory(vec![niobe_tui::MemoryFile {
        scope: niobe_tui::memory::Scope::Imported,
        path: "docs/big.md".to_owned(),
        named: "docs/big.md".to_owned(),
        depth: 1,
        text: None,
        bytes: Some(5 * 1024 * 1024),
        note: None,
        editable: Some("/home/me/docs/big.md".to_owned()),
    }]);

    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("docs/big.md"), "{frame}");
    assert!(frame.contains("5.0 MB · text not shown"), "{frame}");
}

/// With no memory at all the view says so, and where the backend offers
/// `/init`, that it writes one.
#[test]
fn f8_with_no_memory_says_so_and_how_to_get_one() {
    use ratatui::crossterm::event::KeyCode;
    let mut app = empty_session().attached();
    app.apply(&Event::Commands {
        commands: vec![niobe_core::event::SlashCommand {
            name: "init".to_owned(),
            description: "Initialize a new CLAUDE.md file with codebase documentation".to_owned(),
            argument_hint: None,
            mid_prompt: false,
        }],
    });
    press(&mut app, KeyCode::F(8));
    app.set_memory(Vec::new());

    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("given no memory here"), "{frame}");
    assert!(frame.contains("/init"), "{frame}");
}

/// A shell asking whether to trust a repository's config that sets
/// `grants` rows of what only a trusted file may.
fn asking_trust(grants: Vec<(String, String)>) -> App {
    empty_session().asking_trust(niobe_tui::trust::Question {
        path: "/home/me/src/niobe/.niobe/config.toml".to_owned(),
        grants,
    })
}

fn row(what: &str, value: &str) -> (String, String) {
    (what.to_owned(), value.to_owned())
}

#[test]
fn the_trust_question_names_the_file_what_trusting_it_puts_in_force_and_the_answers() {
    let mut app = asking_trust(vec![
        row(
            "permissions",
            "allow Edit, Bash, mcp__claude_ai_Notion__notion-search, Bash(cargo test)",
        ),
        row(
            "work",
            "env AWS_PROFILE=work-sso, CLAUDE_CODE_USE_BEDROCK=1",
        ),
        row("work", "auth_refresh aws sso login --profile work-sso"),
        row("default_profile", "work"),
    ]);

    for (width, height) in [(80, 24), (120, 30)] {
        let frame = screen(&mut app, width, height);
        assert!(frame.contains("Trust this repository's config?"), "{frame}");
        assert!(
            frame.contains("/home/me/src/niobe/.niobe/config.toml"),
            "{frame}"
        );
        assert!(frame.contains("AWS_PROFILE=work-sso"), "{frame}");
        assert!(frame.contains("1. Yes, trust this config"), "{frame}");
        assert!(frame.contains("2. No, open without it"), "{frame}");
        assert_snapshot(&format!("trust-{width}x{height}"), &frame);
    }
}

/// What does not fit is counted, with where to read it all, and the answers
/// stay on screen as they are offered for a config that fits.
#[test]
fn a_config_that_sets_more_than_fits_keeps_the_answers_on_screen() {
    let grants = (1..=40)
        .map(|n| row("permissions", &format!("allow Bash(script-{n}.sh)")))
        .collect();
    let mut app = asking_trust(grants);

    let frame = screen(&mut app, 80, 24);

    assert!(frame.contains("1. Yes, trust this config"), "{frame}");
    assert!(frame.contains("2. No, open without it"), "{frame}");
    assert!(
        frame.contains("more; `niobe trust` lists them all"),
        "{frame}"
    );
    assert!(
        frame.contains("more"),
        "the rows left out were not counted:\n{frame}"
    );
    assert_snapshot("trust-long-80x24", &frame);
}

#[test]
fn a_trust_value_is_drawn_with_its_control_characters_shown_and_its_spacing_kept() {
    let mut app = asking_trust(vec![
        row("titles", "Repo\u{1b}[31m title"),
        row("work", "args --x \"a    b\""),
    ]);

    let frame = screen(&mut app, 120, 30);

    assert!(frame.contains("Repo\u{241b}[31m title"), "{frame}");
    assert!(frame.contains("--x \"a    b\""), "{frame}");
}

#[test]
fn the_trust_question_on_a_window_too_small_to_draw_it_takes_no_answer_until_the_window_grows() {
    use niobe_tui::app::ASK_QUIET;
    use niobe_tui::trust::Answer;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::{Duration, Instant};

    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let shown = Instant::now();
    let mut app = asking_trust(vec![row("work", "env AWS_PROFILE=work-sso")]);
    app.tick(shown, None);
    let frame = screen(&mut app, 60, 20);
    assert!(
        !frame.contains("Trust this repository's config?"),
        "{frame}"
    );

    app.on_key_read(enter, alone(shown + ASK_QUIET * 2));
    app.on_key_read(
        KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE),
        alone(shown + ASK_QUIET * 4),
    );

    assert_eq!(app.trust_answer(), None);
    assert!(app.trusting().is_some());
    let frame = screen(&mut app, 60, 20);
    assert!(
        frame.contains("Not taken as an answer: the window is too small"),
        "{frame}"
    );

    let grown = shown + Duration::from_secs(10);
    app.tick(grown, None);
    let frame = screen(&mut app, 80, 24);
    assert!(frame.contains("Trust this repository's config?"), "{frame}");
    app.on_key_read(enter, alone(grown + ASK_QUIET / 5));
    assert_eq!(app.trust_answer(), None);

    app.on_key_read(enter, alone(grown + ASK_QUIET * 3));
    assert_eq!(app.trust_answer(), Some(Answer::NotNow));
}

#[test]
fn a_budget_is_in_the_usage_pane_with_what_has_been_spent_against_it() {
    let mut app = metered_session().with_budget(0.50);

    let frame = screen(&mut app, 120, 30);

    // The fixture reports $0.04 of cost and one record without any, so the
    // figure beside the budget is the floor of what was spent.
    assert!(frame.contains("budget ≥$0.04/$0.50"), "{frame}");
    assert!(
        !screen(&mut running_session(), 120, 30).contains("budget"),
        "a session with no budget was given one"
    );
}

#[test]
fn a_cycled_mode_is_produced_for_the_backend_and_a_denied_key_is_not() {
    let mut app = running_session().attached();
    app.on_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::BackTab,
        ratatui::crossterm::event::KeyModifiers::SHIFT,
    ));

    assert_eq!(
        app.take_produced(),
        [Event::ModeSelected { mode: Mode::Auto }]
    );
}

#[test]
fn the_plans_usage_windows_are_the_headline_of_the_usage_pane() {
    let mut app = running_session();
    let frame = screen(&mut app, 120, 30);

    // The fixture reports 0.62 and 0.18, which is what the pane says and all
    // it says: no window is rounded into another's place.
    assert!(frame.contains("62%"), "{frame}");
    assert!(frame.contains("18%"), "{frame}");
    assert!(!frame.contains("extra"), "{frame}");
    // Both resets are the same day the session is read on, so both read as a
    // time on the clock rather than as a weekday.
    assert!(frame.contains("resets 16:40"), "{frame}");
}

/// The picture of a pane with no windows in it and no word on how the session
/// is billed, so that what such a session shows is something a change has to
/// be read against rather than something nobody has seen.
#[test]
fn a_session_with_no_windows_and_no_billing_draws_neither() {
    let frame = screen(&mut unmetered_session(), 120, 30);
    assert!(!frame.contains("5h"), "{frame}");
    assert!(!frame.contains("resets"), "{frame}");
    assert_snapshot("unmetered-120x30", &frame);
}

/// What the agent's work took from the machine: how busy it keeps the
/// machine's processors now, the share of the machine's memory it holds and
/// how much that is, and how much the repository grew — under the context,
/// in the pane's grid, the shares on meters and no CPU time beside them.
#[test]
fn the_usage_pane_says_what_the_agents_work_took_from_the_machine() {
    let mut app = unmetered_session();
    app.set_resources(Reading {
        cpu: Some(Cpu {
            time: Duration::from_secs(252),
            busy: Some(0.35),
            floor: false,
        }),
        memory: Some(Memory {
            now: 4_000_000_000,
            peak: 6_400_000_000,
            processes: 4,
            machine: Some(16_000_000_000),
        }),
        disk: Some(Disk {
            grown: 2_100_000_000,
        }),
    });
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("cpu        35% ▓▓▓▓░░░░░░░░  "), "{frame}");
    assert!(!frame.contains("4m 12s"), "{frame}");
    assert!(
        frame.contains("memory     25% ▓▓▓░░░░░░░░░ 4.0 GB"),
        "{frame}"
    );
    assert!(!frame.contains("peak"), "{frame}");
    assert!(
        frame.contains("disk     +2.1 GB/session in the repo"),
        "{frame}"
    );
    assert_snapshot("machine-120x30", &frame);
    // The narrowest stack gives up where the figure was measured before any
    // of the figure itself.
    let narrow = screen(&mut app, 102, 30);
    assert!(narrow.contains("disk      +2.1 GB/session "), "{narrow}");
    assert!(!narrow.contains("in the r"), "{narrow}");
}

/// A part of the reading nothing could take is an em dash, never a zero: a
/// first reading, with nothing to say how busy the machine is between two,
/// draws a dash and no meter, and so does a memory whose machine's own could
/// not be read, beside what it holds.
#[test]
fn a_part_of_the_machine_nothing_measured_reads_as_a_dash() {
    let mut app = unmetered_session();
    app.set_resources(Reading {
        cpu: Some(Cpu {
            time: Duration::from_millis(400),
            busy: None,
            floor: true,
        }),
        memory: None,
        disk: None,
    });
    let frame = screen(&mut app, 120, 30);
    let cpu = frame.lines().find(|line| line.contains("cpu  "));
    assert!(
        cpu.is_some_and(|row| row.contains("cpu         —    ") && !row.contains("0.4s")),
        "the CPU time is not drawn:\n{frame}"
    );
    assert!(frame.contains("memory      —    "), "{frame}");
    assert!(frame.contains("disk      — "), "{frame}");
    assert!(!frame.contains(" 0 B"), "{frame}");

    app.set_resources(Reading {
        cpu: None,
        memory: Some(Memory {
            now: 1_234_000_000,
            peak: 1_234_000_000,
            processes: 2,
            machine: None,
        }),
        disk: None,
    });
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("cpu         —    "), "{frame}");
    assert!(frame.contains("memory      —  1.2 GB "), "{frame}");
    let row = frame.lines().find(|line| line.contains("memory  "));
    assert!(
        row.is_some_and(|row| !row.contains('░')),
        "no meter is drawn for a share nobody read:\n{frame}"
    );
}

/// With nothing reading the machine — a log read back, no backend — the pane
/// has no rows for it at all, rather than three of dashes.
#[test]
fn a_session_nothing_measured_has_no_rows_for_the_machine() {
    let frame = screen(&mut unmetered_session(), 120, 30);
    assert!(!frame.contains("memory"), "{frame}");
    assert!(!frame.contains("cpu "), "{frame}");
}

/// Prices one model and no other, so that a pane priced by it has a model it
/// can value and one it cannot.
#[derive(Debug)]
struct OnlyOpus;

impl niobe_tui::Prices for OnlyOpus {
    fn estimate(&self, usage: &niobe_core::event::Usage) -> Option<f64> {
        (usage.model == "opus-5").then(|| usage.tokens() as f64 / 1_000.0 * 0.001)
    }
}

/// On a metered account the money is the budget, so the pane opens with it,
/// and each model's row says what that model cost — or an em dash where
/// nothing reported its cost and no price covers it.
#[test]
fn a_metered_profile_leads_the_usage_pane_with_money_and_prices_each_model() {
    let mut app = metered_session().with_prices(Box::new(OnlyOpus));
    let frame = screen(&mut app, 120, 30);

    assert!(!frame.contains("5h"), "{frame}");
    assert!(!frame.contains("extra"), "{frame}");
    // The money comes before the models, not under them.
    let session = frame.find("session").expect("the session's cost is drawn");
    let model = frame.find("opus-5    ").expect("the model rows are drawn");
    assert!(session < model, "{frame}");
    // Haiku is priced by nothing, so the session's figure is a floor under
    // what it cost; opus is, so the floor counts the table's estimate for it
    // and never reads less than opus's own row.
    let totals = app.session().totals().clone();
    let owed = totals.unsettled["opus-5"].total().tokens() as f64 / 1_000.0 * 0.001;
    assert!(
        frame.contains(&format!(
            "session ≥~${:.2}",
            totals.reported_cost_usd + owed
        )),
        "{frame}"
    );
    let haiku = frame
        .lines()
        .find(|line| line.contains("haiku-4-5"))
        .expect("haiku has a row");
    assert!(
        haiku.trim_end_matches([' ', '│', '█']).ends_with('—'),
        "{haiku}"
    );
    // Opus's own reported figure plus what the table makes of what is owed.
    let opus = format!("~${:.2}", totals.reported_cost_by_model["opus-5"] + owed);
    assert!(
        frame
            .lines()
            .any(|line| line.contains("opus-5") && line.contains(&opus)),
        "{opus}\n{frame}"
    );
    assert_snapshot("metered-120x30", &frame);
}

/// A metered session that has worked for a measured time says how fast it
/// spends, beside what it has spent and on the same terms: a floor under the
/// cost gives a floor under the rate.
#[test]
fn a_metered_session_that_worked_a_measured_time_shows_its_spend_rate() {
    let mut app = metered_session();
    let frame = screen(&mut app, 120, 30);
    let worked = app
        .worked()
        .expect("the fixture's turn is stamped at both ends");
    let spent = app.session().totals().reported_cost_usd;
    let rate = spent / worked.as_secs_f64() * 3_600.0;
    assert!(
        frame.contains(&format!("session ≥${spent:.2} · ≥${rate:.2}/h worked")),
        "{frame}"
    );
}

/// A metered session and the moments it ran at.
fn metered_turn(worked_seconds: u64, cost_usd: Option<f64>) -> App {
    billed_turn(niobe_core::Billing::Metered, worked_seconds, cost_usd)
}

/// One turn of `worked_seconds` that cost `cost_usd`, on a session billed as
/// `billing` from its start.
fn billed_turn(billing: niobe_core::Billing, worked_seconds: u64, cost_usd: Option<f64>) -> App {
    let clock = niobe_tui::clock::Clock::fixed(0).expect("UTC is an offset");
    let at = |seconds| clock.at(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds));
    let mut app = App::new(Repo::default()).with_clock(clock.clone());
    app.tick(std::time::Instant::now(), Some(at(0)));
    let billing = Event::Billing { billing };
    let prompt = Event::UserMessage {
        text: "go".to_owned(),
    };
    // A million tokens, which `OnlyOpus` values at a dollar.
    let usage = Event::Usage(Usage {
        input: 500_000,
        output: 500_000,
        cache_read: 0,
        cache_write: 0,
        cache_write_1h: Some(0),
        reasoning: 0,
        model: "opus-5".to_owned(),
        cost_usd,
        settles_model: Some(false),
        fast: false,
    });
    for event in [&billing, &prompt, &usage] {
        app.apply_at(event, at(0));
    }
    app.apply_at(&Event::TurnEnded, at(worked_seconds));
    app.tick(std::time::Instant::now(), Some(at(worked_seconds)));
    app
}

#[test]
fn a_rate_is_the_cost_over_the_hours_worked() {
    let frame = screen(&mut metered_turn(1_800, Some(0.50)), 120, 30);
    assert!(frame.contains("session $0.50 · $1.00/h worked"), "{frame}");
}

/// An estimated cost gives an estimated rate.
#[test]
fn a_rate_over_an_estimated_cost_is_an_estimate() {
    let mut app = metered_turn(1_800, None).with_prices(Box::new(OnlyOpus));
    let frame = screen(&mut app, 120, 30);
    assert!(
        frame.contains("session ~$1.00 · ~$2.00/h worked"),
        "{frame}"
    );
}

/// Over the first seconds of a session one request's price is the whole
/// figure, and multiplied up to an hour it reads as a rate nobody is paying.
#[test]
fn a_session_that_has_worked_under_a_minute_shows_no_rate() {
    let frame = screen(&mut metered_turn(59, Some(0.05)), 120, 30);
    assert!(frame.contains("session $0.05"), "{frame}");
    assert!(!frame.contains("/h"), "{frame}");
}

/// A session folded with no clock behind it — an imported transcript, a log —
/// has spent a measured amount over no measured time, and a rate over a
/// guessed time is a fabricated figure. Nothing is drawn, not a zero.
#[test]
fn a_session_with_no_measured_time_shows_no_rate() {
    let mut app = App::new(Repo::default());
    app.extend(&[
        Event::Billing {
            billing: niobe_core::Billing::Metered,
        },
        Event::UserMessage {
            text: "go".to_owned(),
        },
        Event::TurnEnded,
    ]);
    let frame = screen(&mut app, 120, 30);
    assert!(!frame.contains("/h"), "{frame}");
}

/// On a plan no money moves with the work, so there is no rate of spending it.
#[test]
fn a_plan_shows_no_spend_rate() {
    let mut app = billed_turn(niobe_core::Billing::Plan, 1_800, Some(0.50));
    let frame = screen(&mut app, 120, 30);
    assert!(!frame.contains("/h"), "{frame}");
}

/// A budget on a metered account is money against money, so it stands with
/// the session's cost at the head of the pane.
#[test]
fn a_metered_profiles_budget_stands_under_its_cost() {
    let frame = screen(&mut metered_session().with_budget(0.50), 120, 30);
    let session = frame.find("session ").expect("the cost is drawn");
    let budget = frame.find("budget ").expect("the budget is drawn");
    let model = frame.find("opus-5    ").expect("the model rows are drawn");
    assert!(session < budget && budget < model, "{frame}");
}

/// On a plan no money moves with the work, and what limits it is the
/// plan's windows: the figure the CLI prices it at is what the same work
/// would have cost on the API, which nobody pays, so no dollar figure is
/// drawn at all — in the pane, the transcript or a turn's rule.
#[test]
fn a_plan_shows_no_dollar_figure() {
    let mut app = running_session();
    let frame = screen(&mut app, 120, 30);
    assert!(!frame.contains('$'), "{frame}");
    assert!(!frame.contains("API-eq"), "{frame}");
    assert!(!frame.contains("session "), "{frame}");
}

/// A session whose billing nothing has said and the profile does not set
/// shows no dollar figure, and no row for one: whether it is money spent or
/// money not spent is the one thing the figure cannot say for itself, and a
/// row with nothing in it tells the operator nothing.
#[test]
fn a_session_nobody_said_the_billing_of_shows_no_money_row() {
    let frame = screen(&mut unmetered_session(), 120, 30);
    assert!(!frame.contains("session "), "{frame}");
    assert!(!frame.contains("$0."), "{frame}");
}

/// A metered profile reports no window, and a CLI version that does not emit
/// them reports none either. Both must leave the segment off the line: a
/// `0%/5h` would read as a plan nobody had touched.
#[test]
fn a_session_no_backend_reported_a_window_for_shows_no_window_at_all() {
    let mut app = empty_session();
    let frame = screen(&mut app, 120, 30);
    assert!(!frame.contains("/5h"), "{frame}");
    assert!(!frame.contains("/7d"), "{frame}");
    assert!(!frame.contains("window 0%"), "{frame}");
}

#[test]
fn a_plan_spending_beyond_its_flat_fee_is_marked_in_the_usage_pane() {
    let mut app = running_session();
    app.apply(&Event::UsageWindows(UsageWindows {
        five_hour: Some(UsageWindow {
            utilization: 1.0,
            resets_at: Some(1_789_779_600),
        }),
        seven_day: Some(UsageWindow {
            utilization: 0.91,
            resets_at: Some(1_790_118_000),
        }),
        using_overage: true,
        overage: niobe_core::event::Overage::Unreported,
    }));

    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("100%"), "{frame}");
    assert!(frame.contains(" 91%"), "{frame}");
    assert!(
        frame.contains("extra     — · on"),
        "the plan is spending real money and the pane did not say so:\n{frame}"
    );
    assert!(
        !frame.contains("$0.00"),
        "what the extra costs is not a figure any backend reports:\n{frame}"
    );
}

/// A session whose sub-agents ran on cheaper models than its main turn, which
/// is what the per-model block exists to show: the session's tokens split by
/// who spent them.
fn session_on_three_models() -> App {
    let mut app = running_session();
    for (model, input, output, cache_read) in [
        ("claude-sonnet-5-20250929", 900_u64, 240_u64, 9_000_u64),
        ("claude-haiku-4-5-20251001", 400, 90, 2_000),
    ] {
        app.apply(&Event::Usage(Usage {
            input,
            output,
            cache_read,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: model.to_owned(),
            cost_usd: Some(0.01),
            settles_model: Some(false),
            fast: false,
        }));
    }
    app
}

/// The block the Usage pane's token tiles became: a row per model that spent
/// something, the share it spent, and how much.
#[test]
fn the_usage_pane_splits_the_sessions_tokens_by_the_model_that_spent_them() {
    let mut app = session_on_three_models();
    let frame = screen(&mut app, 120, 30);

    // Worked out from the fixture by hand: opus has 2,100+180+18,400+900 and
    // 3,400+620+22,000+1,200, which is 48,800; sonnet 10,140; haiku 2,490.
    // Of 61,430 that is 79.4%, 16.5% and 4.1% — floors 79, 16, 4, and the
    // percent left over goes to sonnet, cut by most.
    let totals = app.session().totals();
    assert_eq!(totals.tokens_by_model.get("opus-5"), Some(&48_800));
    assert_eq!(totals.tokens(), 61_430);

    for row in ["opus-5", "sonnet-5", "haiku-4-5"] {
        assert!(frame.contains(row), "no row for {row}:\n{frame}");
    }
    // The ids are shown shortened, so the release date the backend reported is
    // not what the operator reads a row for.
    assert!(!frame.contains("20250929"), "{frame}");
    assert!(frame.contains(" 79%"), "{frame}");
    assert!(frame.contains(" 17%"), "{frame}");
    assert!(frame.contains("  4%"), "{frame}");
    // Compacted, through the same function the tiles it replaced used.
    assert!(frame.contains("49k"), "{frame}");

    assert_snapshot("models-120x30", &frame);
}

/// The shares on screen add up to the session, at every width the pane has.
/// Three figures rounded one at a time read 99% or 101%, and a column of
/// percentages that does not add up is the pane arguing with itself.
#[test]
fn the_per_model_shares_on_screen_add_up_to_a_hundred() {
    let mut app = session_on_three_models();
    for width in [120, 200] {
        let frame = screen(&mut app, width, 40);
        let shares: Vec<u64> = frame.lines().filter_map(model_row_share).collect();
        assert_eq!(shares.len(), 3, "at {width} columns:\n{frame}");
        assert_eq!(
            shares.iter().sum::<u64>(),
            100,
            "at {width} columns:\n{frame}"
        );
    }
}

/// The percent on a row naming one of the three models, if this line is one.
///
/// A row of the frame is the whole width of the screen, panes and borders and
/// all, so the label is looked for inside it rather than at its start. What
/// makes a line a model row is a share right after the label — which the menu
/// row, where the session's model is also named, does not have.
fn model_row_share(row: &str) -> Option<u64> {
    ["opus-5", "sonnet-5", "haiku-4-5"]
        .into_iter()
        .find_map(|model| {
            let after = &row[row.find(model)? + model.len()..];
            let figure = after.split('%').next()?.trim();
            match (1..=3).contains(&figure.len()) {
                true => figure.parse::<u64>().ok(),
                false => None,
            }
        })
}

/// One model is one row. Not a bar at 100% next to three blank tiles, which is
/// what the four tiles this block replaced did with a single-model session.
#[test]
fn a_session_on_one_model_gets_one_row_and_nothing_beside_it() {
    let mut app = running_session();
    let frame = screen(&mut app, 120, 30);

    let rows: Vec<&str> = frame
        .lines()
        .filter(|row| model_row_share(row).is_some())
        .collect();
    assert_eq!(rows.len(), 1, "{frame}");
    assert!(rows[0].contains("100%"), "{rows:?}");
    assert!(!frame.contains("tokens in"), "the tiles are gone:\n{frame}");
}

/// The cache row is a different kind of figure from the model rows above it —
/// a hit rate, not a share of the session — so it has to be unmistakable or it
/// is a lie told in a bar chart.
#[test]
fn the_cache_row_is_a_hit_rate_and_says_so() {
    let mut app = running_session();
    let frame = screen(&mut app, 120, 30);

    // The fixture sent 2,100 + 3,400 of uncached input, 900 of cache writes
    // and 40,400 of reads: 40,400 of 46,800 is 86.3%.
    assert!(frame.contains("cache hit"), "{frame}");
    assert!(frame.contains(" 86%"), "{frame}");
    // The rate alone: the tokens read from the cache are a count nobody acts
    // on beside it.
    assert!(!frame.contains("40k"), "{frame}");
    // The row is not one of the model rows: it does not answer the question
    // they do, and it must not be counted with them.
    assert!(model_row_share("cache hit  86%").is_none());
}

/// A session nothing has been billed for yet has no rate to report — which is
/// not a cache that missed. Nor does it get a row per model it never ran, or
/// a row saying so: a block with nothing in it is not drawn, and a pane with
/// nothing in it neither.
#[test]
fn a_session_with_nothing_reported_yet_draws_no_share_and_no_rate() {
    let mut app = empty_session();
    let frame = screen(&mut app, 120, 30);

    assert!(!frame.contains("cache hit   0%"), "{frame}");
    assert!(!frame.contains("100%"), "{frame}");
    assert!(!frame.contains("no tokens reported yet"), "{frame}");
    assert!(
        !frame.contains("─ Usage "),
        "an empty pane is not drawn:\n{frame}"
    );
}

#[test]
fn the_right_stack_collapses_below_a_hundred_columns() {
    let narrow = screen(&mut running_session(), 99, 30);
    let wide = screen(&mut running_session(), 100, 30);

    // Matched on the border the title sits in, so the menu bar's own `Usage`
    // and `Files` entries cannot stand in for a pane. None of them has the
    // keyboard, so each is in a single line.
    assert!(!wide.contains("─ Activity "), "{wide}");
    for pane in ["─ Usage ", "─ Changes "] {
        assert!(
            !narrow.contains(pane),
            "the {pane:?} pane is still drawn at 99 columns:\n{narrow}"
        );
        assert!(
            wide.contains(pane),
            "the {pane:?} pane is missing at 100 columns:\n{wide}"
        );
    }

    // The session pane is what the room goes to.
    assert!(narrow.contains(" add etag support "));
    assert!(wide.contains(" add etag support "));
}

#[test]
fn the_session_pane_is_titled_by_what_the_session_is_about_at_every_width() {
    let mut app = empty_session();
    app.apply(&Event::UserMessage {
        text: "Price the replayed sessions against the dated table and show the cost floor"
            .to_owned(),
    });

    for width in 80..=200 {
        let frame = screen(&mut app, width, 24);
        let top: Vec<char> = frame.lines().nth(1).unwrap_or_default().chars().collect();
        let corner = top
            .iter()
            .position(|&c| c == FOCUS_TOP_RIGHT)
            .unwrap_or_else(|| panic!("no top-right corner at {width}:\n{frame}"));
        let edge: String = top[..=corner].iter().collect();
        let edge = edge.trim_start();

        assert!(
            edge.starts_with(&format!("{FOCUS_TOP_LEFT}{FOCUS_EDGE}"))
                && edge.ends_with(&format!("{FOCUS_EDGE}{FOCUS_TOP_RIGHT}")),
            "the edge is broken at {width}: {edge}"
        );
        assert!(
            edge.contains(" Price the replayed "),
            "no caption at {width}: {edge}"
        );
        assert!(
            edge.contains("cost floor ") || edge.contains("… "),
            "the caption is cut without saying so at {width}: {edge}"
        );
        assert!(
            !edge.contains("Session ─"),
            "the repository stands in for a caption at {width}: {edge}"
        );
    }
}

/// The rows a pane's top border is on, in the order they appear, whether the
/// pane has the keyboard or not.
fn pane_tops(frame: &str, from: usize) -> Vec<usize> {
    frame
        .lines()
        .enumerate()
        .filter(|(_, row)| {
            row.chars()
                .skip(from)
                .any(|c| c == FOCUS_TOP_LEFT || c == '┌')
        })
        .map(|(at, _)| at)
        .collect()
}

#[test]
fn the_body_is_cut_in_the_proportions_the_layout_is_drawn_to() {
    // The right-hand stack is a third of the body, between 34 and 52
    // columns, with a column of desktop at each edge and between the two.
    for (width, stack) in [(200u16, 52u16), (160, 52), (140, 46), (120, 40), (100, 34)] {
        let frame = screen(&mut running_session(), width, 60);
        let first: Vec<char> = frame.lines().nth(1).unwrap_or_default().chars().collect();
        let left = first.iter().position(|c| *c == '┌').unwrap_or(0);
        let right = first.iter().rposition(|c| *c == '┐').unwrap_or(0);
        assert_eq!(
            right + 1 - left,
            usize::from(stack),
            "at {width} columns:\n{frame}"
        );
    }

    // Usage takes what its figures need, and Changes the remainder.
    let frame = screen(&mut running_session(), 200, 60);
    let first = frame.lines().nth(1).unwrap_or_default();
    let gap = first
        .chars()
        .position(|c| c == FOCUS_TOP_RIGHT)
        .unwrap_or(0)
        + 1;
    let tops = pane_tops(&frame, gap);
    let [usage, changes] = tops[..] else {
        panic!("the right-hand stack is not two panes: {tops:?}");
    };
    let changes_rows = frame.lines().count() - 1 - changes;
    assert!(
        changes - usage < changes_rows,
        "Usage took more rows than its figures need: {} of them",
        changes - usage
    );
}

#[test]
fn a_window_under_the_minimum_says_so_instead_of_drawing_a_broken_shell() {
    let small = screen(&mut running_session(), 79, 23);
    assert!(small.contains("needs 80×24"), "{small}");
    assert!(small.contains("this window is 79×23"), "{small}");
    assert!(!small.contains("Session ─"), "{small}");
}

/// Every row of every size is drawn, and nothing panics. The buffer clips
/// every write to its own width, so text running past a pane cannot show
/// here: that ratatui draws every laid-out line inside its pane is what
/// `ui`'s own `every_line_laid_out_fits_the_width_ratatui_draws_it_in`
/// checks, on the lines themselves.
#[test]
fn every_size_between_the_two_renders_without_a_panic() {
    let mut app = running_session();

    for width in (80..=200).step_by(3) {
        for height in (24..=60).step_by(3) {
            let frame = screen(&mut app, width, height);
            assert_eq!(
                frame.lines().count(),
                usize::from(height),
                "{width}x{height} drew the wrong number of rows"
            );
            for line in frame.lines() {
                assert!(
                    line.chars().count() <= usize::from(width),
                    "{width}x{height} overran the screen: {line:?}"
                );
            }
        }
    }
}

#[test]
fn scrolling_back_moves_the_transcript_and_says_that_it_did() {
    let mut app = running_session();
    let tail = screen(&mut app, 80, 24);
    assert!(!tail.contains("Jump to bottom"));

    app.scroll_to_head();
    let head = screen(&mut app, 80, 24);
    assert_ne!(head, tail, "paging to the top drew the same frame");
    assert!(
        head.contains("Jump to bottom ↓"),
        "the pane did not offer the way back down:\n{head}"
    );

    app.scroll_to_tail();
    assert_eq!(screen(&mut app, 80, 24), tail, "paging back did not return");
}

/// The rows inside the Usage pane's border, read off a drawn frame: the
/// figures a test about the bill is about, and none of the transcript's text,
/// which can hold a dash or a zero of its own.
fn usage_pane(frame: &str) -> Vec<String> {
    let lines: Vec<Vec<char>> = frame.lines().map(|line| line.chars().collect()).collect();
    let (top, left) = lines
        .iter()
        .enumerate()
        .find_map(|(row, line)| {
            let text: String = line.iter().collect();
            let title = text.find(" Usage ")?;
            let before = text[..title].chars().count();
            let corner = line[..before]
                .iter()
                .rposition(|c| *c == '┌' || *c == FOCUS_TOP_LEFT)?;
            Some((row, corner))
        })
        .expect("the frame has a Usage pane");
    lines[top + 1..]
        .iter()
        .take_while(|line| {
            line.get(left)
                .is_some_and(|c| *c != '└' && *c != FOCUS_BOTTOM_LEFT)
        })
        .map(|line| line[left + 1..].iter().collect())
        .collect()
}

#[test]
fn nothing_the_backends_did_not_report_appears_as_a_number() {
    // Two usage records, one of them without a cost: the pane must show the sum
    // as a floor rather than as the session's bill.
    let floor = usage_pane(&screen(&mut metered_session(), 120, 30)).join("\n");
    assert!(floor.contains("≥$0.04"), "{floor}");

    // A metered session with a budget, whose only record carries no cost:
    // nothing in the pane may read as money that was measured.
    let mut unreported = empty_session().with_budget(5.0);
    unreported.apply(&Event::Billing {
        billing: niobe_core::Billing::Metered,
    });
    unreported.apply(&Event::Usage(niobe_core::Usage {
        input: 1_000,
        output: 100,
        cache_read: 0,
        cache_write: 0,
        cache_write_1h: Some(0),
        reasoning: 0,
        model: "opus-5".to_owned(),
        cost_usd: None,
        settles_model: Some(false),
        fast: false,
    }));
    // Its tokens were measured, so a cache hit of none is a figure; money
    // nobody reported is not.
    let pane = usage_pane(&screen(&mut unreported, 120, 30)).join("\n");
    assert!(
        !pane.contains("$0.00"),
        "a zero bill in the Usage pane:\n{pane}"
    );
    assert!(pane.contains("session unpriced"), "{pane}");
    assert!(pane.contains("budget —/$5.00"), "{pane}");

    // An empty session has no cost at all, and no pane to say it in.
    let empty = screen(&mut empty_session(), 120, 30);
    assert!(!empty.contains("─ Usage "), "{empty}");
    assert!(!empty.contains('$'), "{empty}");
}

/// The column of desktop between the session pane and the right-hand stack,
/// over the rows the panes occupy. Everything else on screen is a pane, and
/// the panes are opaque.
fn gutter(frame: &str) -> String {
    let at = frame
        .lines()
        .nth(1)
        .and_then(|border| {
            // The session pane's top-right corner, one column of desktop,
            // then the right-hand stack's top-left corner.
            let row: Vec<char> = border.chars().collect();
            row.windows(3)
                .position(|w| "┐┓╗".contains(w[0]) && "┌┏╔".contains(w[2]))
        })
        .map(|at| at + 1)
        .expect("the session pane's top-right corner is on the body's first row");
    // The menu bar above the body, and the F-key bar below it.
    let body = frame.lines().count().saturating_sub(2);
    frame
        .lines()
        .skip(1)
        .take(body)
        .filter_map(|row| row.chars().nth(at))
        .collect()
}

/// The gutter between the panes stays empty while a turn runs, in every
/// theme: the spinner under the transcript is what says a turn is going.
#[test]
fn the_desktop_stays_empty_while_a_turn_runs() {
    use std::time::Duration;

    for theme in builtins() {
        let mut app = at_work(running_session().with_theme(theme), Duration::from_secs(5));
        let frame = screen(&mut app, 120, 30);
        let desk = gutter(&frame);
        assert!(
            desk.chars().all(char::is_whitespace),
            "{}: {desk:?}",
            theme.name
        );
        assert!(frame.contains("working"), "{frame}");
    }
}

/// The columns a row is made of: a pane's border is [`FOCUS_SIDE`] on the
/// pane with the keyboard and `│` on the others, or the scrollbar's thumb where one is drawn
/// over it.
fn borders(row: &str) -> Vec<usize> {
    row.chars()
        .enumerate()
        .filter(|&(_, c)| c == FOCUS_SIDE || matches!(c, '│' | '█'))
        .map(|(at, _)| at)
        .collect()
}

/// No pane puts its text against its border. A column either side of the
/// content is what the panes are drawn to, and text touching a double border
/// is what they are drawn that way to avoid. What a pane holds starts on the
/// row under its title: the title stands apart on the border already.
#[test]
fn no_pane_draws_its_text_against_its_border() {
    for (width, height) in [(80, 24), (120, 30), (200, 60)] {
        let frame = screen(&mut running_session(), width, height);
        let rows: Vec<Vec<char>> = frame.lines().map(|row| row.chars().collect()).collect();

        for (at, row) in frame.lines().enumerate() {
            let cells = &rows[at];
            for &[left, right] in borders(row).as_chunks::<2>().0 {
                assert_eq!(
                    cells.get(left + 1).copied(),
                    Some(' '),
                    "row {at} at {width}x{height} touches the border on its left:\n{frame}"
                );
                assert_eq!(
                    cells.get(right - 1).copied(),
                    Some(' '),
                    "row {at} at {width}x{height} touches the border on its right:\n{frame}"
                );
            }
        }
    }
}

/// A folded section is its header and nothing else.
///
/// The marker is what says so: `▸` closed against `▾` open, which reads
/// without colour and on a terminal that draws neither in bold.
#[test]
fn the_changes_pane_folds_a_section_away() {
    let mut app = running_session();
    app.fold(Section::WorkingTree);
    let frame = screen(&mut app, 200, 60);

    assert_snapshot("changes-folded-200x60", &frame);
    assert!(
        frame.contains("▸ Working tree"),
        "a folded section still has to say that it is folded"
    );
    assert!(
        !frame.contains("cache/lru.ts"),
        "the files are folded away, not merely scrolled past"
    );
}

/// The pane scrolls rather than truncating: the last of twenty-three files
/// is below the pane's foot, and it is reachable.
#[test]
fn the_changes_pane_scrolls_to_the_last_of_the_files() {
    let mut app = running_session();
    // Draw once so the pane knows how tall it is and how much it holds; the
    // event loop has always drawn before a wheel notch can arrive.
    let _ = screen(&mut app, 200, 60);
    app.scroll_pane(Pane::Changes, 24);
    let frame = screen(&mut app, 200, 60);

    assert_snapshot("changes-scrolled-200x60", &frame);
    assert!(
        frame.contains("verify.ts"),
        "the last file is what the pane was scrolled to"
    );
}

/// A test run is the transcript's to show, under the call that ran it: its
/// counts beside a bar of them, and no section of the Changes pane repeating
/// the last of them.
#[test]
fn a_test_run_is_drawn_under_its_call_with_a_bar_of_its_counts() {
    let counts = TestCounts {
        passed: 612,
        failed: 3,
        ignored: 0,
        suites: 30,
    };
    let run = TestRunRecord::new(
        Some(counts),
        Some(101),
        true,
        vec![FailedTests {
            binary: "--test statement".to_owned(),
            tests: vec!["a_statement_line_037_rounds_like_the_ledger".to_owned()],
        }],
    );
    let mut app = session_with_test_records(&[run]);
    app.show_every_call();
    let frame = screen(&mut app, 200, 60);

    assert_snapshot("tests-200x60", &frame);
    assert!(
        frame.contains("━━  612 passed · 3 failed · a_statement_line_037"),
        "{frame}"
    );
    assert!(!frame.contains("▾ Tests"), "{frame}");
    assert_eq!(
        style_at(&mut app, 200, 60, "━━━  612 passed").and_then(|style| style.fg),
        Some(classic().add),
        "the passes are the bar's colour of an addition"
    );
}

/// A directory that is not a repository has no branch and no working tree,
/// and the pane says that rather than drawing either empty: a `Working tree`
/// section reading `no files` would be a claim about a repository that is not
/// there, and an empty box says nothing at all.
#[test]
fn a_session_outside_a_repository_draws_no_branch_and_no_working_tree() {
    let mut app = App::new(Repo {
        name: "scratch".to_owned(),
        branch: None,
        ..Repo::default()
    });
    let frame = screen(&mut app, 120, 30);

    assert!(!frame.contains('⎇'), "there is no branch to name");
    assert!(!frame.contains("Working tree"), "{frame}");
    assert!(frame.contains("not a git repository"), "{frame}");
}

/// The commits made since the session began are listed in the Changes pane,
/// under the working tree, in the order the repository gave them — the
/// newest first — each by its short hash, when it was committed and its
/// subject without the conventional prefix, which says the kind of change
/// rather than the change: a clock time today, a weekday's on another day. A
/// session that has made none has no section for them.
#[test]
fn the_commits_made_since_the_shell_opened_are_listed_in_the_changes_pane() {
    use niobe_tui::app::Commit;
    use niobe_tui::clock::Clock;
    use std::time::{Duration, Instant, UNIX_EPOCH};

    // Day 20,000 after the epoch, 13:41 UTC; the day before was a Thursday.
    let now: u64 = 20_000 * 86_400 + 13 * 3_600 + 41 * 60;
    let repo = |commits: Vec<Commit>| Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        read: true,
        commits,
        ..Repo::default()
    };
    let none = screen(&mut App::new(repo(Vec::new())), 120, 30);
    assert!(!none.contains("Commits"), "{none}");

    let clock = Clock::fixed(0).expect("UTC is an offset");
    let mut app = App::new(repo(vec![
        Commit {
            id: format!("abfdd03{}", "0".repeat(33)),
            hash: "abfdd03".to_owned(),
            subject: "feat(tui): draw modern's cyborg in shaded pixels".to_owned(),
            at: Some(now - 36 * 60),
            ..Commit::default()
        },
        Commit {
            id: format!("f18f976{}", "0".repeat(33)),
            hash: "f18f976".to_owned(),
            subject: "skyline starts on a building".to_owned(),
            at: Some(now - 15 * 3_600 - 31 * 60),
            ..Commit::default()
        },
    ]))
    .with_clock(clock.clone());
    app.tick(
        Instant::now(),
        Some(clock.at(UNIX_EPOCH + Duration::from_secs(now))),
    );
    let frame = screen(&mut app, 200, 60);
    let lines: Vec<&str> = frame.lines().collect();
    let header = lines
        .iter()
        .position(|line| line.contains("▾ Commits  2 this session"))
        .unwrap_or_else(|| panic!("no section for the commits:\n{frame}"));
    let tree = lines
        .iter()
        .position(|line| line.contains("▾ Working tree"))
        .unwrap_or_else(|| panic!("no working tree:\n{frame}"));
    assert!(
        tree < header,
        "the working tree is above the commits:\n{frame}"
    );
    assert!(lines[header + 1].contains("  ▾ not pushed  2"), "{frame}");
    assert!(
        lines[header + 2].contains("    abfdd03 13:05 draw modern's cyborg in shade…"),
        "{frame}"
    );
    assert!(
        lines[header + 3].contains("    f18f976 Thu 22:10 skyline starts on a build… │"),
        "{frame}"
    );
    // Narrower, a subject is cut to the pane, and says so.
    let narrow = screen(&mut app, 120, 30);
    assert!(
        narrow.contains("    abfdd03 13:05 draw modern's cyb… │"),
        "{narrow}"
    );
    assert_snapshot("changes-commits-120x30", &narrow);

    app.fold(Section::Commits);
    let folded = screen(&mut app, 120, 30);
    assert!(folded.contains("▸ Commits  2 this session"), "{folded}");
    assert!(!folded.contains("abfdd03"), "{folded}");
}

/// The commits are grouped by where they have got to — not pushed, pushed,
/// merged into the branch the remote names its default — each group headed
/// by how many it holds, the pushed and the merged folded until opened, so a
/// long session's history takes a row while what is left to push is listed.
#[test]
fn the_commits_are_grouped_by_whether_they_are_pushed_or_merged() {
    use niobe_tui::app::{Commit, Standing};

    let commit = |hash: &str, subject: &str, standing| Commit {
        id: format!("{hash}{}", "0".repeat(33)),
        hash: hash.to_owned(),
        subject: subject.to_owned(),
        at: None,
        standing,
    };
    let mut app = App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("feature".to_owned()),
        read: true,
        commits: vec![
            commit("abfdd03", "fix: still local", Standing::Local),
            commit("f18f976", "feat: on the remote", Standing::Pushed),
            commit("1a2b3c4", "feat: also on the remote", Standing::Pushed),
            commit("9e8d7c6", "feat: landed", Standing::Merged),
        ],
        merged_into: Some("origin/main".to_owned()),
        ..Repo::default()
    });
    let frame = screen(&mut app, 120, 30);
    let lines: Vec<&str> = frame.lines().collect();
    let row = |text: &str| {
        lines
            .iter()
            .position(|line| line.contains(text))
            .unwrap_or_else(|| panic!("no {text:?}:\n{frame}"))
    };
    let header = row("▾ Commits  4 this session");
    assert_eq!(row("  ▾ not pushed  1"), header + 1, "{frame}");
    assert_eq!(row("    abfdd03 still local"), header + 2, "{frame}");
    assert_eq!(row("  ▸ pushed  2"), header + 3, "{frame}");
    assert_eq!(row("  ▸ merged into origin/main  1"), header + 4, "{frame}");
    assert!(
        !frame.contains("f18f976"),
        "the pushed are folded:\n{frame}"
    );
    assert!(
        !frame.contains("9e8d7c6"),
        "the merged are folded:\n{frame}"
    );
    assert_snapshot("changes-commits-grouped-120x30", &frame);

    app.fold(Section::CommitGroup(Standing::Pushed));
    app.fold(Section::CommitGroup(Standing::Local));
    let opened = screen(&mut app, 120, 30);
    assert!(opened.contains("  ▸ not pushed  1"), "{opened}");
    assert!(!opened.contains("abfdd03"), "{opened}");
    assert!(opened.contains("  ▾ pushed  2"), "{opened}");
    assert!(opened.contains("    f18f976 on the remote"), "{opened}");
    assert!(
        opened.contains("    1a2b3c4 also on the remote"),
        "{opened}"
    );
    assert!(!opened.contains("9e8d7c6"), "{opened}");
}

/// A group with no commits in it has no row, and with no default branch to
/// be merged into, a commit on a remote is pushed.
#[test]
fn a_group_with_no_commits_has_no_row() {
    use niobe_tui::app::{Commit, Standing};

    let mut app = App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        read: true,
        commits: vec![Commit {
            id: format!("f18f976{}", "0".repeat(33)),
            hash: "f18f976".to_owned(),
            subject: "on the remote".to_owned(),
            at: None,
            standing: Standing::Pushed,
        }],
        ..Repo::default()
    });
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("  ▸ pushed  1"), "{frame}");
    assert!(!frame.contains("not pushed"), "{frame}");
    assert!(!frame.contains("merged"), "{frame}");
}

/// The checked-out branch's pull requests are listed under the commits, each
/// by its number, its state in a word and its title, with how many are open
/// and merged on the section's header; nothing is drawn for them where they
/// were never asked for, and where they could not be read, why.
#[test]
fn the_branchs_pull_requests_are_listed_with_their_state() {
    use niobe_tui::app::{PullRequest, PullRequests, PullState};

    let repo = |pulls| Repo {
        name: "niobe".to_owned(),
        branch: Some("feature".to_owned()),
        read: true,
        pulls,
        ..Repo::default()
    };
    let unasked = screen(&mut App::new(repo(PullRequests::Unasked)), 120, 30);
    assert!(!unasked.contains("Pull requests"), "{unasked}");

    let pull = |number, state, title: &str| PullRequest {
        number,
        state,
        title: title.to_owned(),
    };
    let mut app = App::new(repo(PullRequests::Read(vec![
        pull(31, PullState::Open, "fix: the branch's own"),
        pull(30, PullState::Draft, "half done"),
        pull(27, PullState::Merged, "feat: landed earlier"),
        pull(25, PullState::Closed, "abandoned"),
    ])));
    let frame = screen(&mut app, 120, 30);
    let lines: Vec<&str> = frame.lines().collect();
    let header = lines
        .iter()
        .position(|line| line.contains("▾ Pull requests  2 open · 1 merged"))
        .unwrap_or_else(|| panic!("no section for the pull requests:\n{frame}"));
    assert!(
        lines[header + 1].contains("  #31 open the branch's own"),
        "{frame}"
    );
    assert!(
        lines[header + 2].contains("  #30 draft half done"),
        "{frame}"
    );
    assert!(
        lines[header + 3].contains("  #27 merged landed earlier"),
        "{frame}"
    );
    assert!(
        lines[header + 4].contains("  #25 closed abandoned"),
        "{frame}"
    );
    assert_snapshot("changes-pull-requests-120x30", &frame);

    app.fold(Section::PullRequests);
    let folded = screen(&mut app, 120, 30);
    assert!(
        folded.contains("▸ Pull requests  2 open · 1 merged"),
        "{folded}"
    );
    assert!(!folded.contains("#31"), "{folded}");

    let none = screen(&mut App::new(repo(PullRequests::Read(Vec::new()))), 120, 30);
    assert!(none.contains("▾ Pull requests  none"), "{none}");
    let asking = screen(&mut App::new(repo(PullRequests::Asking)), 120, 30);
    assert!(asking.contains("▾ Pull requests  asking gh…"), "{asking}");
    let failed = screen(
        &mut App::new(repo(PullRequests::Failed("gh is not installed".to_owned()))),
        120,
        30,
    );
    assert!(
        failed.contains("▾ Pull requests  gh is not installed"),
        "{failed}"
    );
}

/// The section cursor walks onto each commit the Changes pane lists, and
/// Enter on one opens it whole in a dialog: saying it is being read until
/// the repository answers, then what it answered, the lines its files gained
/// and lost in a diff's colours, and an answer for a dialog closed since
/// dropped.
#[test]
fn enter_on_a_commit_opens_it_whole_in_a_dialog() {
    use niobe_tui::app::{Commit, CommitRead, Person, ShownCommit, WorkingFile};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let id = format!("abfdd03{}", "0".repeat(33));
    let mut app = App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        read: true,
        commits: vec![Commit {
            id: id.clone(),
            hash: "abfdd03".to_owned(),
            subject: "feat(tui): draw modern's cyborg".to_owned(),
            at: None,
            standing: niobe_tui::app::Standing::Local,
        }],
        ..Repo::default()
    });
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    screen(&mut app, 120, 30);
    app.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.focus(), niobe_tui::app::Focus::Pane(Pane::Changes));
    while app.section_cursor(Pane::Changes) != Some(Section::Commit(id.clone())) {
        let was = app.section_cursor(Pane::Changes);
        app.on_key(key(KeyCode::Down));
        screen(&mut app, 120, 30);
        assert_ne!(
            app.section_cursor(Pane::Changes),
            was,
            "the cursor never reaches it"
        );
    }
    app.on_key(key(KeyCode::Enter));
    assert_eq!(app.take_commit_request().as_deref(), Some(id.as_str()));
    assert_eq!(app.take_commit_request(), None, "asked once");
    let reading = screen(&mut app, 120, 30);
    assert!(reading.contains("Commit abfdd03"), "{reading}");
    assert!(reading.contains("reading the commit…"), "{reading}");
    assert!(
        !app.folded(Section::Commits),
        "Enter on a commit folds nothing"
    );

    app.set_commit(ShownCommit {
        id: id.clone(),
        read: Ok(CommitRead {
            author: Person {
                name: "A Test".to_owned(),
                email: "test@example.invalid".to_owned(),
            },
            message: "feat(tui): draw modern's cyborg\n\nThe body, whole.\n".to_owned(),
            files: vec![WorkingFile {
                path: "crates/niobe-tui/src/scene.rs".to_owned(),
                was: None,
                added: Some(16),
                removed: Some(2),
                new: false,
            }],
            ..CommitRead::default()
        }),
    });
    let shown = screen(&mut app, 120, 30);
    for said in [
        "Author:     A Test <test@example.invalid>",
        "    feat(tui): draw modern's cyborg",
        "    The body, whole.",
        "1 file changed  +16 −2",
        "  +16 −2  crates/niobe-tui/src/scene.rs",
    ] {
        assert!(shown.contains(said), "{said:?} in:\n{shown}");
    }
    let theme = *app.theme();
    let gained = style_at(&mut app, 120, 30, "+16 −2  crates").expect("the row is drawn");
    assert_eq!(
        (gained.fg, gained.bg),
        (Some(theme.add), Some(theme.add_bg))
    );
    let lost = style_at(&mut app, 120, 30, "−2  crates").expect("the row is drawn");
    assert_eq!((lost.fg, lost.bg), (Some(theme.del), Some(theme.del_bg)));

    app.on_key(key(KeyCode::Esc));
    app.set_commit(ShownCommit {
        id,
        read: Err("late".to_owned()),
    });
    let closed = screen(&mut app, 120, 30);
    assert!(
        !closed.contains("Commit abfdd03"),
        "a closed dialog stays closed:\n{closed}"
    );
}

/// The section cursor walks onto each file the working tree changed, and
/// Enter on one opens what changed in it in a dialog under its path: saying
/// it is being read until the repository answers, then its hunks as git
/// prints them, the lines removed and added in a diff's colours; an answer
/// for a dialog closed since, or for another file, is dropped.
#[test]
fn enter_on_a_working_tree_file_opens_its_change_in_a_dialog() {
    use niobe_core::diff::{Hunk, Line};
    use niobe_tui::app::{ChangeRead, ShownChange, WorkingFile};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let file = |path: &str, new: bool| WorkingFile {
        path: path.to_owned(),
        was: None,
        added: Some(1),
        removed: Some(u64::from(!new)),
        new,
    };
    let mut app = App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        read: true,
        working: vec![file("src/lib.rs", false), file("notes.md", true)],
        ..Repo::default()
    });
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let wanted = Section::WorkingFile("src/lib.rs".into());
    screen(&mut app, 120, 30);
    app.on_key(key(KeyCode::Tab));
    assert_eq!(app.focus(), niobe_tui::app::Focus::Pane(Pane::Changes));
    while app.section_cursor(Pane::Changes) != Some(wanted.clone()) {
        let was = app.section_cursor(Pane::Changes);
        app.on_key(key(KeyCode::Down));
        screen(&mut app, 120, 30);
        assert_ne!(
            app.section_cursor(Pane::Changes),
            was,
            "the cursor never reaches the file"
        );
    }
    let theme = *app.theme();
    let row = style_at(&mut app, 120, 30, "lib.rs").expect("the file's row is drawn");
    assert!(
        row.add_modifier
            .contains(ratatui::style::Modifier::REVERSED),
        "the file under the cursor is marked as a header is"
    );

    app.on_key(key(KeyCode::Enter));
    assert_eq!(
        app.take_change_request(),
        Some(file("src/lib.rs", false)),
        "the file is asked for with what the pane knows of it"
    );
    assert_eq!(app.take_change_request(), None, "asked once");
    let reading = screen(&mut app, 120, 30);
    assert!(reading.contains("src/lib.rs"), "{reading}");
    assert!(reading.contains("reading the change…"), "{reading}");

    app.set_change(ShownChange {
        path: "notes.md".to_owned(),
        read: Err("another file's answer".to_owned()),
    });
    assert!(
        !screen(&mut app, 120, 30).contains("another file's answer"),
        "an answer for another file is not this dialog's"
    );

    let hunk = Hunk::checked(
        3,
        3,
        3,
        3,
        vec![
            Line::Context("fn kept() {}".to_owned()),
            Line::Removed("fn gone() {}".to_owned()),
            Line::Added("fn come() {}".to_owned()),
            Line::Context("fn after() {}".to_owned()),
        ],
    )
    .expect("the hunk's lines agree with its header");
    app.set_change(ShownChange {
        path: "src/lib.rs".to_owned(),
        read: Ok(ChangeRead::Lines {
            hunks: vec![hunk],
            cut: None,
        }),
    });
    let shown = screen(&mut app, 120, 30);
    for said in [
        "@@ -3,3 +3,3 @@",
        " fn kept() {}",
        "-fn gone() {}",
        "+fn come() {}",
        " fn after() {}",
    ] {
        assert!(shown.contains(said), "{said:?} in:\n{shown}");
    }
    let added = style_at(&mut app, 120, 30, "+fn come").expect("the line is drawn");
    assert_eq!((added.fg, added.bg), (Some(theme.add), Some(theme.add_bg)));
    let removed = style_at(&mut app, 120, 30, "-fn gone").expect("the line is drawn");
    assert_eq!(
        (removed.fg, removed.bg),
        (Some(theme.del), Some(theme.del_bg))
    );
    assert!(
        !app.folded(Section::WorkingTree),
        "Enter on a file folds nothing"
    );

    app.on_key(key(KeyCode::Esc));
    app.set_change(ShownChange {
        path: "src/lib.rs".to_owned(),
        read: Err("late".to_owned()),
    });
    let closed = screen(&mut app, 120, 30);
    assert!(
        !closed.contains("late"),
        "a closed dialog stays closed:\n{closed}"
    );
}

/// The wheel goes to whatever the pointer is over. Two panes scroll, and a
/// notch over one of them must not move the other.
#[test]
fn a_wheel_notch_over_the_changes_pane_leaves_the_transcript_where_it_was() {
    let mut app = session_with_a_markdown_reply();
    let _ = screen(&mut app, 120, 30);
    app.scroll_to_head();
    let transcript = app.scroll();

    // Inside the Changes pane: the right-hand column, two thirds of the way
    // down, where a terminal this short leaves the files below the fold.
    app.on_mouse(wheel_at(100, 20));

    assert_eq!(
        app.scroll(),
        transcript,
        "a notch over the Changes pane moved the transcript"
    );
    assert!(
        app.pane_scroll(Pane::Changes) > 0,
        "and it did not move the pane it was over"
    );
}

/// One notch of the wheel, at a point on the screen.
fn wheel_at(column: u16, row: u16) -> ratatui::crossterm::event::MouseEvent {
    ratatui::crossterm::event::MouseEvent {
        kind: ratatui::crossterm::event::MouseEventKind::ScrollDown,
        column,
        row,
        modifiers: ratatui::crossterm::event::KeyModifiers::NONE,
    }
}

/// The two sections the pane holds, each with the summary line the operator
/// reads it by.
#[test]
fn the_activity_pane_holds_the_sub_agents_and_the_tools() {
    let frame = activity_pane(&mut running_session(), 52, 40);

    assert!(frame.contains("─ Activity "), "{frame}");
    for section in ["▾ Sub-agents", "▾ Tools"] {
        assert!(frame.contains(section), "{section} is missing:\n{frame}");
    }
    // The recorded session spawned three: one still running, one done, one
    // failed. The summary counts what it counted.
    assert!(
        frame.contains("1 running · 3 spawned · 1 failed"),
        "{frame}"
    );
}

/// What the running session's three agents were spawned to do, which is
/// what their rows at the foot of the transcript are found by.
const TESTS_TASK: &str = "Cover tests/fetch.test.ts";
const REVIEW_TASK: &str = "Review catalog/cache.ts";
const DOCS_TASK: &str = "Write docs/etags.md";

/// A session whose backend died runs nothing: the agent it was running leaves
/// the list, counted as cut short rather than failed, and the call it was
/// making is drawn as cut short, not as still running.
#[test]
fn a_session_that_ended_draws_nothing_as_still_running() {
    let mut app = running_session();
    app.apply(&Event::ToolCallStart {
        id: "toolu_cut".into(),
        name: "Bash".to_owned(),
        input: r#"{"command":"cargo build"}"#.to_owned(),
        summary: Some("cargo build".to_owned()),
        agent: None,
        touches: Vec::new(),
    });
    let before = screen(&mut app, 200, 60);
    assert!(before.contains("[•_•] test "), "{before}");
    assert!(before.contains("$ cargo build"), "{before}");

    app.apply(&Event::Error {
        message: "the `claude` session ended: exit status 1".to_owned(),
        fatal: true,
    });
    let frame = screen(&mut app, 200, 60);

    assert!(
        !frame.lines().any(|line| line.contains(TESTS_TASK)),
        "{frame}"
    );
    let call = frame
        .lines()
        .find(|line| line.contains("cargo build"))
        .unwrap_or_default();
    assert!(call.contains("cut short"), "{call:?}");
    assert!(!frame.contains("Sub-agents"), "no agent runs: {frame}");
    assert!(!frame.contains("$ cargo build"), "no shell runs: {frame}");
    assert!(
        !frame.lines().any(|line| line.contains("running")),
        "something is still drawn as running:\n{frame}"
    );
}

/// The foot of the transcript lists what is running now. An agent that
/// finished, failed or was cancelled leaves the list, its end is one row in
/// the turn, and the Activity pane's counts are where it went: a list of
/// every agent a long session spawned buries the one at work under the ones
/// that stopped.
#[test]
fn only_a_running_agent_is_listed_and_a_finished_one_is_counted() {
    let mut app = running_session();
    let frame = screen(&mut app, 200, 60);

    assert!(frame.contains("[•_•] test "), "running:\n{frame}");
    for (finished, how) in [(REVIEW_TASK, "finished"), (DOCS_TASK, "failed")] {
        let rows: Vec<&str> = frame
            .lines()
            .filter(|line| line.contains(finished))
            .collect();
        assert_eq!(rows.len(), 1, "{finished} is named once:\n{frame}");
        assert!(
            rows[0].contains(&format!(" › {how}: {finished}")) && !rows[0].contains("[•_•]"),
            "{finished} has stopped and is still listed:\n{frame}"
        );
    }
    let pane = activity_pane(&mut app, 52, 40);
    assert!(pane.contains("1 running · 3 spawned · 1 failed"), "{pane}");
}

/// What a row of the screen holds inside the session pane, between its
/// borders — drawn heavy while the pane has the keyboard — and the column of
/// padding inside each.
fn in_session(row: &str) -> &str {
    let inside = row.split(['┃', '│']).nth(1).unwrap_or_default();
    inside.strip_prefix(' ').unwrap_or(inside).trim_end()
}

/// A running agent's status column is an elapsed time, measured from the
/// moment it was spawned against the moment the shell is drawing at.
#[test]
fn a_running_agent_is_timed() {
    let frame = screen(&mut running_session(), 200, 60);

    let running = frame
        .lines()
        .find(|line| line.contains(TESTS_TASK))
        .unwrap_or_default();
    assert!(
        in_session(running).ends_with(" 1m 42s"),
        "the session ran for 102 seconds before it was read:\n{running:?}"
    );
    assert!(!running.contains("ctx"), "{running:?}");
}

/// The running session with a second agent running, one its backend has
/// reported nothing about yet: no model, no step.
fn session_with_a_silent_agent() -> App {
    let mut app = running_session();
    app.apply(&Event::AgentSpawn {
        id: "a4".into(),
        parent: None,
        kind: Some("planner".to_owned()),
        label: format!("planner: {PLAN_TASK}"),
    });
    app
}

/// What the agent the backend has said nothing about was spawned to do.
const PLAN_TASK: &str = "Plan the etag rollout";

/// The model a sub-agent's own messages named is drawn beside what it was
/// spawned to do, shortened the way the Usage pane shortens it; an agent whose
/// backend named none is drawn with none.
#[test]
fn a_sub_agents_model_is_drawn_beside_what_it_was_spawned_to_do() {
    let frame = screen(&mut session_with_a_silent_agent(), 200, 60);
    let row = |label: &str| {
        frame
            .lines()
            .find(|line| line.contains(label))
            .unwrap_or_default()
            .to_owned()
    };

    assert!(row("[•_•] test ").contains(" sonnet "), "{frame}");
    assert!(row(PLAN_TASK).contains("[•_•] plan"), "{frame}");
    for model in ["sonnet", "haiku", "opus"] {
        assert!(!row(PLAN_TASK).contains(model), "{frame}");
    }
}

/// An agent's own row says what it is doing now, and an agent that reported
/// nothing says nothing there — no row of its own under it, and no empty
/// `└`.
#[test]
fn each_agents_row_says_the_last_thing_it_was_seen_doing() {
    let frame = screen(&mut session_with_a_silent_agent(), 200, 60);
    let lines: Vec<&str> = frame.lines().collect();
    let at = |label: &str| {
        lines
            .iter()
            .position(|line| line.contains(label))
            .expect("the agent has a row")
    };

    assert!(
        lines[at("[•_•] test ")].contains("▸ reading tests/stream.rs"),
        "{frame}"
    );
    // The agent drawn last hangs from the last branch, and says nothing of
    // what it is doing, since its backend said nothing.
    let plan = in_session(lines[at(PLAN_TASK)]);
    assert!(plan.contains("└ [•_•] plan"), "{frame}");
    assert!(!plan.contains('▸'), "{frame}");
    assert!(
        !in_session(lines[at(PLAN_TASK) + 1]).contains('└'),
        "{frame}"
    );
}

/// A session reaches for one MCP server a dozen ways, and a row each says
/// less about where its calls went than one row saying how many went to that
/// server. A backend's own tools are already the family they belong to.
#[test]
fn the_tools_of_one_mcp_server_are_counted_as_one_family() {
    let mut app = running_session();
    app.count_tools_by_name();
    let frame = activity_pane(&mut app, 52, 40);

    let row = frame
        .lines()
        .find(|line| line.contains("Notion·*"))
        .unwrap_or_default();
    assert!(row.contains('3'), "three calls to the one server: {row:?}");
    assert!(
        row.contains("✗ 1"),
        "the family's own failure is on the family's row: {row:?}"
    );
    assert!(
        !frame
            .lines()
            .any(|line| line.contains("Notion·search") && line.contains('━')),
        "an individual MCP tool is not a row of its own:\n{frame}"
    );

    // A tool with no family shows under its own name, and carries no failure
    // column where it has no failures.
    let read = frame
        .lines()
        .find(|line| line.contains("Read"))
        .unwrap_or_default();
    assert!(!read.contains('✗'), "{read:?}");
}

/// A call the operator refused never ran, and the tools counted by their own
/// names say so on the tool's row, as the kinds of work do on theirs: a row
/// reading `Write 2` where both were refused would be two files written.
#[test]
fn a_refused_call_is_marked_on_its_tools_row_as_on_its_kind_of_work() {
    let mut app = running_session();
    for id in ["w1", "w2"] {
        app.apply(&Event::ToolCallStart {
            id: id.into(),
            name: "Write".to_owned(),
            input: "{}".to_owned(),
            summary: Some("notes.md".to_owned()),
            agent: None,
            touches: Vec::new(),
        });
        app.apply(&Event::ToolCallEnd {
            id: id.into(),
            name: "Write".to_owned(),
            input: "{}".to_owned(),
            output: String::new(),
            bytes: 0,
            outcome: niobe_core::event::ToolOutcome::Denied,
            summary: Some("notes.md".to_owned()),
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        });
    }
    let kinds = activity_pane(&mut app, 52, 40);
    let editing = kinds
        .lines()
        .find(|line| line.contains("Editing"))
        .unwrap_or_default();
    assert!(editing.contains("2 denied"), "{editing:?}");

    app.count_tools_by_name();
    let names = activity_pane(&mut app, 52, 40);
    let write = names
        .lines()
        .find(|line| line.contains("Write ") && line.contains('▓'))
        .unwrap_or_default();
    assert!(
        write.contains("2 denied"),
        "the refusals are on the tool's own row:\n{names}"
    );
    let read = names
        .lines()
        .find(|line| line.contains("Read ") && line.contains('▓'))
        .unwrap_or_default();
    assert!(!read.contains("denied"), "{read:?}");
}

/// A call the operator stopped did not run to its end, and the Tools section
/// says so where it counts it — in its header, on its kind of work's row and
/// on its tool's row — as it does a refused one: `Write 2` with nothing
/// beside it, where both were stopped, reads as two files written.
#[test]
fn a_stopped_call_is_marked_in_the_tools_header_and_on_its_rows() {
    let mut app = running_session();
    for id in ["w1", "w2"] {
        app.apply(&Event::ToolCallStart {
            id: id.into(),
            name: "Write".to_owned(),
            input: "{}".to_owned(),
            summary: Some("notes.md".to_owned()),
            agent: None,
            touches: Vec::new(),
        });
        app.apply(&Event::ToolCallEnd {
            id: id.into(),
            name: "Write".to_owned(),
            input: "{}".to_owned(),
            output: String::new(),
            bytes: 0,
            outcome: niobe_core::event::ToolOutcome::Interrupted,
            summary: Some("notes.md".to_owned()),
            exit_code: None,
            error: Some("stopped by the operator".to_owned()),
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        });
    }
    let kinds = activity_pane(&mut app, 52, 40);
    let header = kinds
        .lines()
        .find(|line| line.contains("Tools") && line.contains("calls"))
        .unwrap_or_default();
    assert!(header.contains("2 stopped"), "{header:?}");
    let editing = kinds
        .lines()
        .find(|line| line.contains("Editing"))
        .unwrap_or_default();
    assert!(editing.contains("2 stopped"), "{editing:?}");

    app.count_tools_by_name();
    let names = activity_pane(&mut app, 52, 40);
    let write = names
        .lines()
        .find(|line| line.contains("Write ") && line.contains('▓'))
        .unwrap_or_default();
    assert!(
        write.contains("2 stopped"),
        "the stops are on the tool's own row:\n{names}"
    );
    let read = names
        .lines()
        .find(|line| line.contains("Read ") && line.contains('▓'))
        .unwrap_or_default();
    assert!(!read.contains("stopped"), "{read:?}");
}

/// The Tools section counts calls by the kind of work they did, a bar each
/// and no line of the programs under it, and `t` in the Activity pane turns
/// it to the tools' own names and back.
#[test]
fn the_tools_are_counted_by_kind_of_work_and_t_turns_them_to_tool_names() {
    use niobe_tui::app::Focus;
    use ratatui::crossterm::event::{KeyCode, KeyEvent};

    let mut app = running_session();
    let wide = activity_pane(&mut app, 52, 40);
    assert!(!wide.contains("Notion·*"), "{wide}");
    let notion = wide
        .lines()
        .position(|line| line.contains("Notion ") && line.contains("✗ 1"))
        .expect("the server is a kind of its own, with its failure beside it");
    let under = wide.lines().nth(notion + 1).unwrap_or_default();
    assert!(
        !under.contains("search"),
        "no line of what did it: {under:?}"
    );
    assert_snapshot("activity-tools-by-work-52x40", &wide);

    // Drawn beside the main view's panes, it is one Tab past the Changes
    // pane.
    let _ = screen(&mut app, 120, 30);
    let _ = activity_pane(&mut app, 52, 40);
    for _ in 0..2 {
        app.on_key(KeyEvent::from(KeyCode::Tab));
    }
    assert_eq!(app.focus(), Focus::Pane(Pane::Activity));
    app.on_key(KeyEvent::from(KeyCode::Char('t')));
    assert!(app.tools_by_name());
    assert!(activity_pane(&mut app, 52, 40).contains("Notion·*"));

    app.on_key(KeyEvent::from(KeyCode::Char('t')));
    assert!(!app.tools_by_name());
    assert!(!activity_pane(&mut app, 52, 40).contains("Notion·*"));
}

/// Nothing having happened reads as nothing having happened: with no agent
/// or shell at work and no tool called, there is no Activity pane at all —
/// not one of zeroes, and not a bar drawn for a tool that never ran — and
/// the Changes pane has its rows.
#[test]
fn an_untouched_session_draws_no_activity_pane() {
    let mut app = empty_session();
    let frame = screen(&mut app, 120, 30);

    assert!(!frame.contains("Activity"), "{frame}");
    assert!(!frame.contains("none spawned"), "{frame}");
    assert!(!frame.contains("none called"), "{frame}");
    assert!(frame.contains("Changes"), "{frame}");
    assert!(
        activity_pane(&mut app, 52, 40).trim().is_empty(),
        "and drawn alone it draws nothing"
    );
}

/// The main view draws no Activity pane, whatever is at work: what it lists
/// running is at the foot of the transcript, and Tab passes it by.
#[test]
fn the_main_view_draws_no_activity_pane_and_tab_passes_it_by() {
    use niobe_tui::app::Focus;
    use ratatui::crossterm::event::{KeyCode, KeyEvent};

    let mut app = running_session();
    let frame = screen(&mut app, 200, 60);
    assert!(!frame.contains("─ Activity "), "{frame}");
    app.on_key(KeyEvent::from(KeyCode::Tab));
    assert_eq!(app.focus(), Focus::Pane(Pane::Changes));
    app.on_key(KeyEvent::from(KeyCode::Tab));
    assert_eq!(app.focus(), Focus::Session, "back round past the pane");
}

/// The pane scrolls rather than truncating: the tools are below the
/// sub-agents, and they are reachable.
#[test]
fn the_activity_pane_scrolls_to_what_is_below_the_agents() {
    let mut app = running_session();
    // Drawn once so the pane knows how tall it is and how much it holds.
    let _ = activity_pane(&mut app, 52, 8);
    app.scroll_pane(Pane::Activity, 40);
    let frame = activity_pane(&mut app, 52, 8);

    assert_snapshot("activity-scrolled-52x8", &frame);
    assert!(
        frame.contains("Notion"),
        "the tools section is what the pane was scrolled to:\n{frame}"
    );
    assert!(
        !frame.contains("◆ test "),
        "and the agents above it are what it scrolled past:\n{frame}"
    );
}

/// Each section folds on its own, and folding one in the Activity pane leaves
/// the Changes pane where it was.
#[test]
fn the_activity_pane_folds_a_section_away() {
    let mut app = running_session();
    app.fold(Section::SubAgents);
    let pane = activity_pane(&mut app, 52, 40);

    assert!(
        pane.contains("▸ Sub-agents"),
        "a folded section still has to say that it is folded:\n{pane}"
    );
    assert!(
        !pane.contains(TESTS_TASK),
        "the agents are folded away, not merely scrolled past:\n{pane}"
    );
    assert!(pane.contains("▾ Tools"), "{pane}");
    let frame = screen(&mut app, 200, 60);
    assert!(
        frame.contains("▾ Working tree"),
        "folding a section of one pane left the other alone:\n{frame}"
    );
    assert!(
        frame.contains(TESTS_TASK),
        "nor the agents at the foot of the transcript:\n{frame}"
    );
}

/// The row the ask bar is drawn on: the one where a badge meets the prompt's
/// marker, whichever mode the badge names.
/// The composer's row: the last one holding its prompt, since the scene an
/// empty session pane shows can write a `>` anywhere above it.
fn bar_row(frame: &str) -> String {
    frame
        .lines()
        .rev()
        .find(|row| row.contains("  > "))
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("no ask bar on the frame:\n{frame}"))
}

fn press(app: &mut App, code: ratatui::crossterm::event::KeyCode) {
    app.on_key(ratatui::crossterm::event::KeyEvent::new(
        code,
        ratatui::crossterm::event::KeyModifiers::NONE,
    ));
}

fn ctrl_f(app: &mut App) {
    app.on_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('f'),
        ratatui::crossterm::event::KeyModifiers::CONTROL,
    ));
}

#[test]
fn the_ask_bar_wears_its_badge_in_every_theme() {
    for theme in niobe_tui::theme::builtins() {
        let mut app = running_session().with_theme(theme);
        let badge = style_at(&mut app, 120, 30, " ask ").expect("the bar is drawn");
        assert_eq!(
            (badge.fg, badge.bg),
            (Some(theme.pane_bg), Some(theme.hot)),
            "the badge is the pane's colour on the hot one, as a chip"
        );
        assert!(
            badge.add_modifier.contains(ratatui::style::Modifier::BOLD),
            "the badge is bold"
        );
    }
}

#[test]
fn the_placeholder_names_only_what_the_composer_does_today() {
    // Wide enough for the whole placeholder beside the hints the bar holds.
    let mut app = running_session();
    let row = bar_row(&screen(&mut app, 200, 60));
    assert!(row.contains("Ask for a change"), "{row}");
    assert!(row.contains("@ file"), "{row}");
    assert!(row.contains("Ctrl+F find"), "{row}");
    assert!(
        !row.contains("/ command"),
        "the bar promises commands the backend has not listed:\n{row}"
    );
    assert!(
        !row.contains("! shell"),
        "the bar promises `! shell`, which the composer does not do:\n{row}"
    );

    app.type_into_composer(ratatui_textarea::Input {
        key: ratatui_textarea::Key::Char('x'),
        ..Default::default()
    });
    let row = bar_row(&screen(&mut app, 120, 30));
    assert!(
        !row.contains("Ask for a change"),
        "the placeholder stays behind what was typed:\n{row}"
    );
}

#[test]
fn the_bar_names_the_mode_once_a_backend_has_said_it() {
    let mut app = empty_session();
    let row = bar_row(&screen(&mut app, 200, 60));
    assert!(
        row.contains(" —  > "),
        "nothing has said how this session gates tool calls, so the badge claims no mode:\n{row}"
    );
    for mode in [Mode::Plan, Mode::Ask, Mode::Auto] {
        assert!(!row.contains(&format!(" {mode}  > ")), "{row}");
    }
    assert!(row.contains("Shift+Tab mode"), "{row}");
    assert!(row.contains("Ctrl+J newline"), "{row}");

    for mode in [Mode::Plan, Mode::Ask, Mode::Auto] {
        app.apply(&Event::ModeSelected { mode });
        let row = bar_row(&screen(&mut app, 200, 60));
        assert!(
            row.contains(&format!(" {mode}  > ")),
            "the badge names the mode:\n{row}"
        );
        assert!(
            !row.contains(&format!("{mode} mode")),
            "the mode is said twice, in the badge and at the right end:\n{row}"
        );
        assert!(row.contains("Shift+Tab cycles"), "{row}");
        assert!(row.contains("Ctrl+J newline"), "{row}");
    }
}

#[test]
fn the_badge_keeps_the_mode_while_the_right_end_is_taken() {
    let mut app = running_session();
    app.apply(&Event::ModeSelected { mode: Mode::Auto });

    app.perform(niobe_tui::menu::Action::Stop);
    let row = bar_row(&screen(&mut app, 80, 24));
    assert!(row.contains("Nothing is running"), "{row}");
    assert!(
        row.contains(" auto  > "),
        "the shell's reply hid the mode:\n{row}"
    );

    press(&mut app, ratatui::crossterm::event::KeyCode::Char('x'));
    for c in "a prompt long enough to reach where the hints are drawn on the bar".chars() {
        app.type_into_composer(ratatui_textarea::Input {
            key: ratatui_textarea::Key::Char(c),
            ..Default::default()
        });
    }
    let row = bar_row(&screen(&mut app, 80, 24));
    assert!(
        row.contains(" auto  > "),
        "a long prompt hid the mode:\n{row}"
    );
}

#[test]
fn a_command_and_a_search_keep_their_own_badges() {
    let mut app = running_session().runs_commands();
    app.apply(&Event::ModeSelected { mode: Mode::Auto });

    press(&mut app, ratatui::crossterm::event::KeyCode::Char('!'));
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains(" shell  $ "), "{frame}");
    assert!(!frame.contains(" auto  > "), "{frame}");

    press(&mut app, ratatui::crossterm::event::KeyCode::Esc);
    ctrl_f(&mut app);
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains(" find  / "), "{frame}");
    assert!(!frame.contains(" auto  > "), "{frame}");
}

#[test]
fn the_bar_names_shift_enter_only_on_a_terminal_that_can_report_it() {
    let row = bar_row(&screen(&mut empty_session(), 200, 60));
    assert!(
        !row.contains("Shift+Enter"),
        "on a terminal that sends Enter for Shift+Enter, the bar names the key that sends:\n{row}"
    );

    let mut app = empty_session().reports_shift_enter();
    let row = bar_row(&screen(&mut app, 200, 60));
    assert!(row.contains("Shift+Enter newline"), "{row}");
    assert!(!row.contains("Ctrl+J"), "{row}");
}

#[test]
fn a_narrowing_bar_drops_whole_hints_and_never_cuts_one() {
    let mut app = running_session();
    app.apply(&Event::ModeSelected { mode: Mode::Auto });
    let whole = ["Shift+Tab cycles", "Ctrl+J newline"];
    let mut seen = std::collections::BTreeSet::new();
    for width in 80..=200 {
        let row = bar_row(&screen(&mut app, width, 30));
        let shown: Vec<&str> = whole
            .iter()
            .copied()
            .filter(|hint| row.contains(hint))
            .collect();
        // The key that opens a line is held: on a terminal that sends Enter
        // for Shift+Enter, it is the hint whose absence sends a prompt the
        // operator meant to go on writing. The reminder of the key that
        // cycles the mode gives way before it.
        let held = ["Ctrl+J newline"];
        assert!(
            shown == whole || shown == held,
            "at {width} columns the hints are not the held ones or all of them:\n{row}"
        );
        for piece in ["Ctrl+", "Shift+T"] {
            assert!(
                shown.iter().any(|hint| hint.starts_with(piece)) || !row.contains(piece),
                "at {width} columns a hint is cut short:\n{row}"
            );
        }
        seen.insert(shown.len());
    }
    assert!(
        seen.len() > 1,
        "no width in the range dropped a hint, so the test proves nothing: {seen:?}"
    );
}

/// Where the bar at 80 columns has not room for the placeholder whole and the
/// key hints, the placeholder's trailing affordances give way first: they
/// remind the operator of what the composer can do, while the key that opens
/// a line — on a terminal that sends Enter for Shift+Enter — is what stops
/// Enter sending a prompt half-written. After them the hints that are only
/// reminders give way (`Shift+Tab cycles`, `Tab panes`); the newline key, and
/// `Shift+Tab mode` before any mode is reported, keep their wording whole. The
/// mode itself is the badge's, which gives way to nothing.
#[test]
fn the_bar_keeps_the_key_that_opens_a_line_at_eighty_columns() {
    let mut unannounced = empty_session();
    let row = bar_row(&screen(&mut unannounced, 80, 24));
    assert!(row.contains("Shift+Tab mode"), "{row}");
    assert!(row.contains("Ctrl+J newline"), "{row}");
    assert!(row.contains("Ask for a change"), "{row}");

    for mode in [Mode::Ask, Mode::Auto, Mode::Plan] {
        let mut app = running_session();
        app.apply(&Event::ModeSelected { mode });
        let row = bar_row(&screen(&mut app, 80, 24));
        assert!(row.contains(&format!(" {mode}  > ")), "{row}");
        assert!(row.contains("Ctrl+J newline"), "{row}");
        assert!(
            row.contains("Ask for a change · @ file · Ctrl+F find"),
            "with the mode in the badge, the placeholder has its room back:\n{row}"
        );
    }
}

#[test]
fn a_terminal_that_reports_shift_enter_holds_no_newline_key_at_eighty_columns() {
    let mut app = running_session().reports_shift_enter();
    let row = bar_row(&screen(&mut app, 80, 24));
    assert!(
        row.contains("Ask for a change · @ file · Ctrl+F find"),
        "Shift+Enter cannot be mistaken for Enter here, so the placeholder keeps its room:\n{row}"
    );
    assert!(row.contains(" ask  > "), "{row}");
    assert!(row.contains("Shift+Tab cycles"), "{row}");
    assert!(!row.contains("newline"), "{row}");
}

#[test]
fn typing_takes_room_from_the_hints_rather_than_writing_over_them() {
    let mut app = running_session();
    for c in "a prompt long enough to reach where the hints are drawn on the bar".chars() {
        app.type_into_composer(ratatui_textarea::Input {
            key: ratatui_textarea::Key::Char(c),
            ..Default::default()
        });
    }
    let row = bar_row(&screen(&mut app, 80, 24));
    assert!(row.contains("a prompt long enough"), "{row}");
    assert!(
        !row.contains("newline"),
        "the hints were drawn over what was typed:\n{row}"
    );
}

#[test]
fn the_shells_reply_is_said_in_the_bar_without_taking_a_row() {
    let mut app = running_session();
    let before = screen(&mut app, 120, 30);

    app.perform(niobe_tui::menu::Action::Stop);
    let after = screen(&mut app, 120, 30);
    let row = bar_row(&after);
    assert!(row.contains("Nothing is running"), "{row}");
    assert_eq!(
        before.lines().position(|row| row.contains(" ask ")),
        after.lines().position(|row| row.contains(" ask ")),
        "the reply pushed the bar down a row:\n{after}"
    );
    assert_eq!(
        before.lines().filter(|row| row.contains("────")).count(),
        after.lines().filter(|row| row.contains("────")).count(),
    );

    press(&mut app, ratatui::crossterm::event::KeyCode::Char('x'));
    assert!(!bar_row(&screen(&mut app, 120, 30)).contains("F3 Diff"));
}

#[test]
fn the_composer_still_grows_to_a_third_of_the_pane() {
    let mut app = running_session();
    for _ in 0..20 {
        app.type_into_composer(ratatui_textarea::Input {
            key: ratatui_textarea::Key::Char('x'),
            ..Default::default()
        });
        app.on_key(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Enter,
            ratatui::crossterm::event::KeyModifiers::ALT,
        ));
    }
    let frame = screen(&mut app, 80, 24);
    let rows: Vec<&str> = frame.lines().collect();
    let bar = rows
        .iter()
        .position(|row| row.contains(" ask "))
        .expect("the bar is drawn");
    let bottom = rows
        .iter()
        .rposition(|row| row.starts_with(FOCUS_BOTTOM_LEFT))
        .expect("the pane is closed");
    // The pane's inner rows, less the one border and padding row above.
    let inner = bottom - 2;
    assert_eq!(bottom - bar, inner / 3, "{frame}");
}

#[test]
fn a_line_opened_after_the_last_one_grows_the_composer_rather_than_hiding_it() {
    let mut app = running_session();
    app.type_into_composer(ratatui_textarea::Input {
        key: ratatui_textarea::Key::Char('a'),
        ..Default::default()
    });
    let before = screen(&mut app, 120, 30);
    app.on_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('j'),
        ratatui::crossterm::event::KeyModifiers::CONTROL,
    ));
    let after = screen(&mut app, 120, 30);

    let bar = |frame: &str| {
        frame
            .lines()
            .position(|row| row.contains(" ask "))
            .expect("the bar is drawn")
    };
    assert!(
        after
            .lines()
            .nth(bar(&after))
            .is_some_and(|row| row.contains("> a")),
        "the line typed before the new one scrolled out of the composer:\n{after}"
    );
    assert_eq!(bar(&after) + 1, bar(&before), "{after}");
}

/// The composer's rows on a frame, from the bar's first down to the pane's
/// bottom border.
fn composer_box(frame: &str) -> Vec<String> {
    let rows: Vec<&str> = frame.lines().collect();
    let bar = rows
        .iter()
        .position(|row| row.contains("  > "))
        .unwrap_or_else(|| panic!("no ask bar on the frame:\n{frame}"));
    rows[bar..]
        .iter()
        .take_while(|row| !row.starts_with(FOCUS_BOTTOM_LEFT))
        .map(|row| (*row).to_owned())
        .collect()
}

/// Numbered words, `w0 w1 w2 …`, to exactly `length` characters, so a test
/// can tell from any row which part of the prompt it holds.
fn numbered_words(length: usize) -> String {
    let mut text = String::new();
    for n in 0.. {
        let word = format!("w{n} ");
        if text.len() + word.len() > length {
            break;
        }
        text.push_str(&word);
    }
    while text.len() < length {
        text.push('z');
    }
    text
}

#[test]
fn a_long_line_without_a_break_is_drawn_whole_from_its_first_row() {
    let mut app = running_session();
    let prompt = numbered_words(300);
    type_keys(&mut app, &prompt);
    let frame = screen(&mut app, 80, 40);
    let rows = composer_box(&frame);

    assert!(
        rows[0].contains("> w0 w1 w2"),
        "the prompt's first row scrolled out of the composer:\n{frame}"
    );
    let shown: String = rows
        .iter()
        .map(|row| {
            row.split_once("> ")
                .map_or(row.as_str(), |(_, typed)| typed)
        })
        .map(|row| row.trim_matches(|c| c == FOCUS_SIDE || c == ' '))
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(
        shown.split_whitespace().collect::<Vec<_>>(),
        prompt.split_whitespace().collect::<Vec<_>>(),
        "every wrapped row of the prompt is on screen:\n{frame}"
    );
}

#[test]
fn paragraphs_that_each_wrap_to_two_rows_get_a_row_for_every_row_they_wrap_to() {
    let mut app = running_session();
    for paragraph in ["one", "two", "three"] {
        if paragraph != "one" {
            app.on_key(ratatui::crossterm::event::KeyEvent::new(
                ratatui::crossterm::event::KeyCode::Char('j'),
                ratatui::crossterm::event::KeyModifiers::CONTROL,
            ));
        }
        type_keys(&mut app, &format!("{paragraph} {}", "word ".repeat(18)));
    }
    let frame = screen(&mut app, 80, 40);
    let rows = composer_box(&frame);

    assert_eq!(rows.len(), 6, "{frame}");
    assert!(rows[0].contains("> one word"), "{frame}");
    assert!(rows[2].contains("two word"), "{frame}");
    assert!(rows[4].contains("three word"), "{frame}");
}

#[test]
fn a_prompt_past_a_third_of_the_pane_stops_the_composer_and_keeps_the_cursor_row() {
    let mut app = running_session();
    let prompt = numbered_words(2000);
    type_keys(&mut app, &prompt);
    let frame = screen(&mut app, 80, 24);
    let rows = composer_box(&frame);

    let pane_bottom = frame
        .lines()
        .collect::<Vec<_>>()
        .iter()
        .rposition(|row| row.starts_with(FOCUS_BOTTOM_LEFT))
        .expect("the pane is closed");
    assert_eq!(rows.len(), (pane_bottom - 2) / 3, "{frame}");
    let last_word = prompt
        .split_whitespace()
        .last()
        .expect("the prompt has words");
    assert!(
        rows.last().is_some_and(|row| row.contains(last_word)),
        "the row the cursor is on is out of sight:\n{frame}"
    );
}

#[test]
fn a_line_of_wide_characters_grows_the_composer_by_the_rows_it_is_drawn_in() {
    let mut app = running_session();
    let prompt = "漢字かな交じり文、".repeat(10);
    type_keys(&mut app, &prompt);
    let frame = screen(&mut app, 80, 40);
    let rows = composer_box(&frame);

    // The frame holds a wide character's second cell as a space.
    let shown: String = rows
        .iter()
        .map(|row| {
            row.split_once("> ")
                .map_or(row.as_str(), |(_, typed)| typed)
        })
        .flat_map(|row| row.chars().filter(|c| *c != FOCUS_SIDE && *c != ' '))
        .collect();
    assert!(shown.starts_with("漢字かな"), "{frame}");
    assert_eq!(shown, prompt, "{frame}");
}

#[test]
fn the_composer_grows_as_the_character_that_wraps_is_typed_and_shrinks_back() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = running_session();
    let mut typed = 0;
    let rows = loop {
        press(&mut app, KeyCode::Char('x'));
        typed += 1;
        let rows = composer_box(&screen(&mut app, 80, 40));
        if rows.len() > 1 || typed > 200 {
            break rows;
        }
    };
    assert_eq!(rows.len(), 2, "{rows:#?}");
    assert!(
        rows[0].contains(&format!("> {}", "x".repeat(typed - 1))),
        "the first row is the line up to the wrap:\n{rows:#?}"
    );
    assert_eq!(rows[1].matches('x').count(), 1, "{rows:#?}");

    press(&mut app, KeyCode::Backspace);
    assert_eq!(composer_box(&screen(&mut app, 80, 40)).len(), 1);
}

#[test]
fn opening_a_line_after_a_wrapped_one_keeps_both_of_its_rows_in_sight() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let line = numbered_words(110);
    for (key, terminal) in [
        (
            KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
            running_session().reports_shift_enter(),
        ),
        (
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
            running_session(),
        ),
        (
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
            running_session(),
        ),
    ] {
        let mut app = terminal;
        type_keys(&mut app, &line);
        assert_eq!(composer_box(&screen(&mut app, 80, 40)).len(), 2);
        app.on_key(key);
        let frame = screen(&mut app, 80, 40);
        let rows = composer_box(&frame);
        assert_eq!(rows.len(), 3, "{key:?}:\n{frame}");
        assert!(rows[0].contains("> w0 w1"), "{key:?}:\n{frame}");
        assert!(
            rows[1].contains(
                line.split_whitespace()
                    .last()
                    .expect("the row holds a last word")
            ),
            "{key:?}:\n{frame}"
        );
    }
}

#[test]
fn a_prompt_cut_back_under_the_cap_is_drawn_from_its_first_row() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = running_session();
    type_keys(&mut app, &numbered_words(1500));
    let capped = composer_box(&screen(&mut app, 80, 24));
    for _ in 0..1300 {
        press(&mut app, KeyCode::Backspace);
    }
    let frame = screen(&mut app, 80, 24);
    let rows = composer_box(&frame);
    assert!(rows.len() < capped.len(), "{frame}");
    assert!(
        rows[0].contains("> w0 w1"),
        "the box has room for the whole prompt but its first rows stayed scrolled away:\n{frame}"
    );
}

/// A login the backend cannot renew reads as the operator being signed
/// out, in the backend's words, with what signs them in again from here —
/// not as an error the operator is left to work out.
#[test]
fn a_sign_in_the_backend_needs_is_drawn_signed_out_with_login_offered() {
    let mut app = App::new(niobe_tui::app::Repo::default())
        .attached()
        .runs_commands()
        .signs_in_with("claude auth login");
    app.apply(&niobe_core::event::Event::SignInNeeded {
        message: "Failed to authenticate: this login reached its time limit and cannot be \
                  renewed. Run `claude auth login` to sign in again"
            .to_owned(),
    });

    let frame = screen(&mut app, 120, 24);

    assert!(frame.contains("! signed out"), "{frame}");
    assert!(frame.contains("Failed to authenticate"), "{frame}");
    assert!(
        frame.contains("Type /login to sign in again from here"),
        "{frame}"
    );
    assert!(!frame.contains("! error"), "{frame}");
}

#[test]
fn a_reply_too_long_for_the_bar_wraps_in_it_rather_than_being_cut() {
    let mut app = running_session();
    app.perform(niobe_tui::menu::Action::SignIn);
    let frame = screen(&mut app, 80, 24);
    let rows: Vec<&str> = frame.lines().collect();
    let bar = rows
        .iter()
        .position(|row| row.contains(" ask "))
        .expect("the bar is drawn");
    let said: String = rows[bar..]
        .iter()
        .take_while(|row| !row.starts_with(FOCUS_BOTTOM_LEFT))
        .map(|row| row.trim_matches(|c| c == FOCUS_SIDE || c == ' ').to_owned())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        said.ends_with("use /login there"),
        "the reply was cut:\n{frame}"
    );
    assert!(!said.contains("Ask for a change"), "{frame}");
}

/// The session's calls between two things it said are one line saying what
/// they did; Ctrl+O draws every call a row, a run of calls to one tool a
/// group whose row carries the run's summed figures, and sums them up again.
#[test]
fn a_run_of_calls_is_one_line_until_ctrl_o_draws_every_call() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = running_session();
    let summed = screen(&mut app, 200, 60);
    assert!(
        summed.contains("Read 3 files, used Notion 2 times"),
        "{summed}"
    );
    assert!(!summed.contains("Read ×3"), "{summed}");
    assert!(!summed.contains("├ catalog/fetch.ts"), "{summed}");
    assert!(
        summed.contains("npm test failed") && !summed.contains("✗ Bash"),
        "a failed test run is said in words: {summed}"
    );

    app.on_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    let every = screen(&mut app, 200, 60);
    assert!(every.contains("▾ Read ×3"), "{every}");
    assert!(every.contains("15.3 kB · 2.0s"), "the run's sums: {every}");
    assert!(every.contains("├ catalog/fetch.ts"), "{every}");
    assert!(every.contains("✗ Bash"), "{every}");
    assert!(!every.contains("Read 3 files"), "{every}");

    app.on_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    assert_eq!(screen(&mut app, 200, 60), summed);
}

/// On a pane too narrow for everything, what the call does gives way and
/// what it cost does not.
#[test]
fn a_narrow_pane_cuts_what_a_call_does_before_what_it_cost() {
    let mut app = running_session();
    app.show_every_call();
    let frame = screen(&mut app, 80, 24);
    let row = frame
        .lines()
        .find(|line| line.contains("✗ Bash"))
        .expect("the failed command is in view at the tail");
    assert!(row.contains("exit 1 · 0.4s"), "{row}");
}

/// The row a pane's title is on, and whether its border there is the double
/// line the pane with the keyboard is drawn in.
fn title_row<'a>(frame: &'a str, title: &str) -> &'a str {
    frame
        .lines()
        .find(|row| row.contains(&format!(" {title} ")))
        .unwrap_or_default()
}

/// Exactly one pane has the keyboard, and it says so by its frame: the
/// theme's focus line where the others are single, and its own colour on that
/// border. Its title is drawn as every other pane's is, not as a bar. The
/// border is the one a monochrome terminal keeps.
#[test]
fn the_pane_with_the_keyboard_is_the_one_drawn_in_the_focus_line() {
    use ratatui::crossterm::event::KeyCode;
    use ratatui::style::Modifier;

    let mut app = running_session();
    let _ = screen(&mut app, 120, 30);
    press(&mut app, KeyCode::Tab);
    let frame = screen(&mut app, 120, 30);

    assert_snapshot("changes-focused-120x30", &frame);
    let focused: Vec<&str> = ["add etag support", "Usage", "Changes"]
        .into_iter()
        .filter(|title| title_row(&frame, title).contains(&format!("{FOCUS_EDGE} ")))
        .collect();
    assert_eq!(focused, ["Changes"], "{frame}");

    let title = style_at(&mut app, 120, 30, " Changes ").expect("the title is drawn");
    let other = style_at(&mut app, 120, 30, " Usage ").expect("the title is drawn");
    assert!(
        !title.add_modifier.contains(Modifier::REVERSED),
        "the focused title is a bar: {title:?}"
    );
    assert_eq!(title, other);

    // The section cursor is on the pane's first header, drawn the same way.
    let cursor = style_at(&mut app, 120, 30, "▾ Working tree").expect("the header is drawn");
    assert!(
        cursor.add_modifier.contains(Modifier::REVERSED),
        "{cursor:?}"
    );
}

/// The focused pane's border is drawn in the theme's focused colour, and the
/// panes without the keyboard in the plain frame colour.
#[test]
fn the_focused_border_is_in_the_colour_the_theme_keeps_for_it() {
    let mut app = running_session().with_theme(classic());
    let session = style_at(&mut app, 120, 30, "╔").expect("the session pane is focused");
    let usage = style_at(&mut app, 120, 30, "┌").expect("the other panes are single");

    assert_eq!(session.fg, Some(classic().frame_focus));
    assert_eq!(usage.fg, Some(classic().frame));
}

/// The arrows walk the focused pane's section headers and Enter folds the one
/// under the cursor, leaving the transcript and the composer alone.
#[test]
fn a_focused_pane_folds_the_section_under_its_cursor() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = running_session();
    let _ = screen(&mut app, 200, 60);
    press(&mut app, KeyCode::Tab);
    let _ = screen(&mut app, 200, 60);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let frame = screen(&mut app, 200, 60);

    assert!(frame.contains("▸ catalog/"), "{frame}");
    assert!(
        !app.folded(Section::WorkingTree),
        "one section, the one under the cursor"
    );
    assert_eq!(app.composed(), "", "Enter folded rather than typed");
}

/// Below a hundred columns there is no pane beside the session, so Tab has
/// nowhere to go and the bar does not offer it.
#[test]
fn a_session_alone_on_screen_keeps_the_keyboard() {
    use niobe_tui::app::Focus;
    use ratatui::crossterm::event::KeyCode;

    let mut app = running_session();
    let frame = screen(&mut app, 80, 24);
    press(&mut app, KeyCode::Tab);

    assert_eq!(app.focus(), Focus::Session);
    assert!(!frame.contains("Tab panes"), "{frame}");
    let wide = screen(&mut app, 200, 60);
    assert!(wide.contains("Tab panes"), "{wide}");

    // A question takes Tab for writing its answer, so while it holds the
    // keyboard the bar does not offer Tab for anything else.
    let asking = screen(&mut session_waiting_on_a_prompt(), 200, 60);
    assert!(!asking.contains("Tab panes"), "{asking}");
}

/// Scrolled back, the transcript offers the way down as a button at its
/// bottom right; a click on it returns to the newest line, and the button
/// goes with the need for it.
#[test]
fn the_way_back_down_is_a_button_that_returns_to_the_newest_line() {
    use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    // Beside the panes, where the session is too long for its pane.
    let mut app = running_session();
    let tail = screen(&mut app, 120, 30);
    app.scroll_to_head();
    let head = screen(&mut app, 120, 30);

    let (row, line) = head
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("Jump to bottom ↓"))
        .expect("scrolled back, the button is drawn");
    assert!(
        !head.contains("scrolled back"),
        "the old hint is gone, not kept beside the button:\n{head}"
    );
    let column = line
        .chars()
        .position(|c| c == '↓')
        .expect("the button has its arrow");

    app.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: u16::try_from(column).expect("the screen is 120 wide"),
        row: u16::try_from(row).expect("the screen is 30 high"),
        modifiers: KeyModifiers::NONE,
    });

    assert!(app.follows_tail());
    assert_eq!(screen(&mut app, 120, 30), tail);
}

/// A transcript that fits its pane has nothing to scroll back to, and a key
/// that would scroll it does not leave it claiming it has.
#[test]
fn a_transcript_too_short_to_scroll_never_offers_the_way_back_down() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = empty_session();
    let _ = screen(&mut app, 120, 30);
    press(&mut app, KeyCode::PageUp);
    let frame = screen(&mut app, 120, 30);

    assert!(!frame.contains("Jump to bottom"), "{frame}");
    assert!(
        !frame.contains('█'),
        "no scrollbar where nothing scrolls:\n{frame}"
    );
}

/// A session long enough to scroll, with a word in two of its replies: one
/// far above the newest line and one a screen or so above it.
fn session_with_a_needle() -> App {
    let mut app = empty_session();
    for n in 0..40 {
        let text = match n {
            3 => "the needle in reply three".to_owned(),
            30 => "the needle in reply thirty".to_owned(),
            n => format!("reply {n}, with nothing in it worth finding"),
        };
        app.apply(&Event::UserMessage {
            text: format!("prompt {n}"),
        });
        app.apply(&Event::AssistantMessage { text, agent: None });
        app.apply(&Event::TurnEnded);
    }
    app
}

/// The row the bar is drawn on while it searches.
fn find_row(frame: &str) -> String {
    frame
        .lines()
        .find(|row| row.contains(" find ") && row.contains(" / "))
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("no search in the bar:\n{frame}"))
}

fn type_keys(app: &mut App, typed: &str) {
    for c in typed.chars() {
        press(app, ratatui::crossterm::event::KeyCode::Char(c));
    }
}

#[test]
fn ctrl_f_searches_the_transcript_steps_between_matches_and_esc_puts_the_view_back() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_with_a_needle();
    let tail = screen(&mut app, 120, 30);
    assert!(
        !tail.contains("reply three"),
        "the test needs it off screen"
    );

    ctrl_f(&mut app);
    let row = find_row(&screen(&mut app, 120, 30));
    assert!(row.contains("Find in the transcript"), "{row}");
    assert!(app.composed().is_empty(), "the key went into the prompt");

    type_keys(&mut app, "needle");
    let frame = screen(&mut app, 120, 30);
    let row = find_row(&frame);
    assert!(
        row.contains("2 of 2"),
        "the search starts on the match nearest where the view was:\n{frame}"
    );
    assert!(frame.contains("needle in reply thirty"), "{frame}");
    let theme = app.theme().to_owned();
    let mark = style_at(&mut app, 120, 30, "needle").expect("the match is on screen");
    assert_eq!(
        (mark.fg, mark.bg),
        (Some(theme.pane_bg), Some(theme.hot)),
        "the match stepped to is marked as a chip"
    );

    press(&mut app, KeyCode::Up);
    let frame = screen(&mut app, 120, 30);
    assert!(find_row(&frame).contains("1 of 2"), "{frame}");
    assert!(
        frame.contains("needle in reply three"),
        "stepping up did not bring the older match into view:\n{frame}"
    );

    press(&mut app, KeyCode::Up);
    assert!(
        find_row(&screen(&mut app, 120, 30)).contains("2 of 2"),
        "stepping past the first match goes round to the last"
    );

    press(&mut app, KeyCode::Esc);
    assert!(app.finding().is_none());
    assert!(app.follows_tail(), "Esc left the view where the match was");
    assert_eq!(screen(&mut app, 120, 30), tail);
}

#[test]
fn every_match_on_screen_is_marked_and_only_the_current_one_as_a_chip() {
    let mut app = session_with_a_needle();
    ctrl_f(&mut app);
    type_keys(&mut app, "worth");
    let frame = screen(&mut app, 120, 30);
    let theme = app.theme().to_owned();
    let marked: Vec<Style> = styles(&mut app, 120, 30)
        .into_iter()
        .filter(|style| style.bg == Some(theme.hot) && style.fg == Some(theme.pane_bg))
        .collect();
    assert!(!marked.is_empty(), "{frame}");
    let underlined = styles(&mut app, 120, 30).into_iter().any(|style| {
        style
            .add_modifier
            .contains(ratatui::style::Modifier::UNDERLINED)
    });
    assert!(
        underlined,
        "the matches other than the current one are not marked:\n{frame}"
    );
}

#[test]
fn a_query_found_nowhere_says_so() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_with_a_needle();
    let tail = screen(&mut app, 120, 30);
    ctrl_f(&mut app);
    type_keys(&mut app, "haystack");
    let frame = screen(&mut app, 120, 30);
    assert!(find_row(&frame).contains("no match"), "{frame}");
    press(&mut app, KeyCode::Esc);
    assert_eq!(screen(&mut app, 120, 30), tail);
}

/// Summing up the calls takes the matches inside their rows off the
/// transcript, above the one stepped to; the one stepped to is the same text
/// after it, not whichever match now has its number.
#[test]
fn summing_up_the_calls_above_the_current_match_keeps_the_same_match_current() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = running_session();
    app.show_every_call();
    for text in ["look in fetch.ts first", "look in fetch.ts second"] {
        app.apply(&Event::AssistantMessage {
            text: text.to_owned(),
            agent: None,
        });
    }
    let open = screen(&mut app, 200, 60);
    assert!(open.contains("├ catalog/fetch.ts"), "{open}");
    ctrl_f(&mut app);
    type_keys(&mut app, "fetch.ts");
    let _ = screen(&mut app, 200, 60);
    press(&mut app, KeyCode::Up);
    let frame = screen(&mut app, 200, 60);
    let theme = app.theme().to_owned();
    let chip = Some((Some(theme.pane_bg), Some(theme.hot)));
    let current =
        |app: &mut App, text: &str| style_at(app, 200, 60, text).map(|style| (style.fg, style.bg));
    assert_eq!(current(&mut app, "fetch.ts first"), chip, "{frame}");
    let before = find_row(&frame);

    app.on_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    let folded = screen(&mut app, 200, 60);

    assert!(!folded.contains("├ catalog/fetch.ts"), "{folded}");
    assert_ne!(
        find_row(&folded),
        before,
        "the fold took no match away:\n{folded}"
    );
    assert_eq!(current(&mut app, "fetch.ts first"), chip, "{folded}");
    assert_ne!(current(&mut app, "fetch.ts second"), chip, "{folded}");
}

/// A phrase the pane wrapped inside a quoted reply is found where it was
/// cut, the quote's bar on the line it goes on to being no part of it.
#[test]
fn a_phrase_wrapped_inside_a_quote_is_found_and_marked_behind_the_bar() {
    let mut app = empty_session();
    app.apply(&Event::UserMessage {
        text: "go".to_owned(),
    });
    app.apply(&Event::AssistantMessage {
        text: "> a quoted line that goes on and on so that the phrase has to wrap zebra \
               quokka somewhere inside the quote"
            .to_owned(),
        agent: None,
    });
    app.apply(&Event::TurnEnded);
    let frame = screen(&mut app, 80, 24);
    assert!(
        frame.contains("wrap zebra") && frame.contains("▎ quokka somewhere"),
        "the test needs the phrase cut behind the bar:\n{frame}"
    );

    ctrl_f(&mut app);
    type_keys(&mut app, "zebra quokka");
    let frame = screen(&mut app, 80, 24);

    assert!(find_row(&frame).contains("1 of 1"), "{frame}");
    let theme = app.theme().to_owned();
    let chip = Some((Some(theme.pane_bg), Some(theme.hot)));
    let style =
        |app: &mut App, text: &str| style_at(app, 80, 24, text).map(|style| (style.fg, style.bg));
    assert_eq!(style(&mut app, "zebra"), chip, "{frame}");
    assert_eq!(style(&mut app, "quokka"), chip, "{frame}");
    assert_ne!(style(&mut app, "▎ quokka"), chip, "the bar was marked");
}

/// A reply that arrives while the search is open is searched too, and the
/// match stepped to stays where it was.
#[test]
fn a_reply_arriving_while_the_search_is_open_is_counted() {
    let mut app = session_with_a_needle();
    let _ = screen(&mut app, 120, 30);
    ctrl_f(&mut app);
    type_keys(&mut app, "needle");
    assert!(find_row(&screen(&mut app, 120, 30)).contains("2 of 2"));

    app.apply(&Event::AssistantMessage {
        text: "a needle at the end".to_owned(),
        agent: None,
    });
    let frame = screen(&mut app, 120, 30);

    assert!(find_row(&frame).contains("2 of 3"), "{frame}");
}

/// The match the search lands on is what the operator is reading: a reply
/// streaming on below it, with the view at the newest line when the search
/// found it, does not carry it off the top of the pane.
#[test]
fn a_match_found_at_the_newest_line_stays_on_screen_while_a_reply_streams_on() {
    let mut app = empty_session();
    for n in 0..10 {
        app.apply(&Event::UserMessage {
            text: format!("prompt {n}"),
        });
        app.apply(&Event::AssistantMessage {
            text: format!("reply {n}"),
            agent: None,
        });
        app.apply(&Event::TurnEnded);
    }
    app.apply(&Event::UserMessage {
        text: "go on".to_owned(),
    });
    app.apply(&Event::AssistantDelta {
        text: "the needle is here\n\n".to_owned(),
    });
    let _ = screen(&mut app, 80, 24);
    assert!(app.follows_tail(), "the test needs the view at the tail");
    ctrl_f(&mut app);
    type_keys(&mut app, "needle");
    let theme = app.theme().to_owned();
    let chip = Some((Some(theme.pane_bg), Some(theme.hot)));
    let current =
        |app: &mut App| style_at(app, 80, 24, "needle is").map(|style| (style.fg, style.bg));
    assert_eq!(current(&mut app), chip, "{}", screen(&mut app, 80, 24));

    for n in 0..30 {
        app.apply(&Event::AssistantDelta {
            text: format!("a line streamed after it, {n}\n\n"),
        });
        let frame = screen(&mut app, 80, 24);
        assert!(find_row(&frame).contains("1 of 1"), "{frame}");
        assert_eq!(
            current(&mut app),
            chip,
            "the reply streaming on carried the match off the pane:\n{frame}"
        );
    }
}

#[test]
fn a_slash_anywhere_but_the_start_of_a_prompt_is_a_slash() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_with_a_needle();
    type_keys(&mut app, "a/b");
    assert!(app.finding().is_none());
    assert_eq!(app.composed(), "a/b");

    let mut app = session_with_a_needle();
    type_keys(&mut app, "/etc");
    assert!(
        app.finding().is_none(),
        "a slash opening the prompt searched"
    );
    assert_eq!(app.composed(), "/etc", "and the prompt starts with it");

    let mut app = session_with_a_needle();
    ctrl_f(&mut app);
    press(&mut app, KeyCode::Backspace);
    assert!(
        app.finding().is_none(),
        "backspace on an empty search leaves it"
    );
    assert!(app.composed().is_empty());
}

/// A session in a repository the binary has listed the files of.
fn session_with_files() -> App {
    let mut app = empty_session();
    app.set_repo(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        read: true,
        files: [
            "README.md",
            "catalog/fetch.ts",
            "catalog/etag.ts",
            "catalog/cache/lru.ts",
            "tests/fetch.test.ts",
        ]
        .map(str::to_owned)
        .to_vec(),
        ..Repo::default()
    });
    app
}

/// The rows of the list of files standing over the transcript, each trimmed
/// to what is inside its border.
fn file_list(frame: &str) -> Vec<String> {
    list_rows(frame, " @ file ")
}

/// The rows of the list whose top border carries `title`, each trimmed to
/// what is inside its border. The list is cut out by the columns of its own
/// corners, since the scene an empty session pane shows beside it can draw
/// lines of the same glyphs.
fn list_rows(frame: &str, title: &str) -> Vec<String> {
    let rows: Vec<Vec<char>> = frame.lines().map(|row| row.chars().collect()).collect();
    let Some((top, at)) = rows.iter().enumerate().find_map(|(y, row)| {
        let text: String = row.iter().collect();
        let byte = text.find(title)?;
        Some((y, text[..byte].chars().count()))
    }) else {
        return Vec::new();
    };
    let Some(left) = rows[top][..at].iter().rposition(|glyph| *glyph == '┌') else {
        return Vec::new();
    };
    let Some(right) = rows[top][at..].iter().position(|glyph| *glyph == '┐') else {
        return Vec::new();
    };
    rows[top + 1..]
        .iter()
        .take_while(|row| row.get(left) == Some(&'│'))
        .map(|row| {
            let inside: String = row[left + 1..at + right].iter().collect();
            inside.trim().to_owned()
        })
        .collect()
}

#[test]
fn at_the_start_of_a_word_offers_the_files_the_repository_listed_and_enter_names_one() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_with_files();
    assert!(
        bar_row(&screen(&mut app, 200, 60)).contains("@ file"),
        "a session with files to name says it can name them"
    );

    type_keys(&mut app, "keep the cache in @fetch");
    let frame = screen(&mut app, 120, 30);
    assert_eq!(
        file_list(&frame),
        ["catalog/fetch.ts", "tests/fetch.test.ts"],
        "{frame}"
    );
    let theme = app.theme().to_owned();
    let chosen = style_at(&mut app, 120, 30, " catalog/fetch.ts").expect("the list is drawn");
    assert_eq!(
        (chosen.fg, chosen.bg),
        (Some(theme.pane_bg), Some(theme.hot)),
        "the file Enter would take is marked as a chip"
    );

    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.composed(), "keep the cache in @tests/fetch.test.ts ");
    assert!(
        app.take_produced().is_empty(),
        "the Enter that named a file sent the prompt"
    );
    assert!(file_list(&screen(&mut app, 120, 30)).is_empty());

    type_keys(&mut app, "and @lru");
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        app.composed(),
        "keep the cache in @tests/fetch.test.ts and @catalog/cache/lru.ts "
    );
}

#[test]
fn an_at_inside_a_word_is_an_at_and_esc_leaves_the_word_as_typed() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_with_files();
    type_keys(&mut app, "mail ops@etag");
    assert!(
        file_list(&screen(&mut app, 120, 30)).is_empty(),
        "an address opened the list of files"
    );

    let mut app = session_with_files();
    type_keys(&mut app, "@cat");
    assert!(!file_list(&screen(&mut app, 120, 30)).is_empty());
    press(&mut app, KeyCode::Esc);
    type_keys(&mut app, "s");
    assert!(
        file_list(&screen(&mut app, 120, 30)).is_empty(),
        "the list came back for the word it was closed on"
    );
    assert_eq!(app.composed(), "@cats");

    press(&mut app, KeyCode::Enter);
    assert!(
        !app.take_produced().is_empty(),
        "with the list closed, Enter sends"
    );
}

#[test]
fn a_session_with_no_files_to_name_does_not_offer_to_name_one() {
    let mut app = empty_session();
    let row = bar_row(&screen(&mut app, 120, 30));
    assert!(!row.contains("@ file"), "{row}");

    type_keys(&mut app, "@");
    assert!(file_list(&screen(&mut app, 120, 30)).is_empty());
}

/// The backend's commands as it lists them, each with what it does and, where
/// it takes something, what.
fn listed_commands(names: &[(&str, &str, Option<&str>)]) -> Event {
    Event::Commands {
        commands: names
            .iter()
            .map(
                |(name, description, hint)| niobe_core::event::SlashCommand {
                    name: (*name).to_owned(),
                    description: (*description).to_owned(),
                    argument_hint: hint.map(str::to_owned),
                    mid_prompt: false,
                },
            )
            .collect(),
    }
}

/// A session whose backend has listed its commands.
fn session_with_commands() -> App {
    let mut app = empty_session();
    app.apply(&listed_commands(&[
        (
            "compact",
            "Free up context by summarizing the conversation so far",
            None,
        ),
        ("context", "Show current context usage", None),
        ("fast", "Toggle fast mode", Some("[on|off]")),
        (
            "autocompact",
            "Configure the auto-compact window size",
            None,
        ),
    ]));
    app
}

/// The rows of the list of commands standing over the transcript, each
/// trimmed to what is inside its border.
fn command_list(frame: &str) -> Vec<String> {
    list_rows(frame, " / command ")
}

#[test]
fn a_slash_offers_the_backends_commands_and_enter_picks_one_to_send() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_with_commands().attached();
    type_keys(&mut app, "/");
    assert!(app.finding().is_none());
    let frame = screen(&mut app, 120, 30);
    let offered = command_list(&frame);
    assert_eq!(offered.len(), 8, "as many as the list holds: {frame}");
    assert!(
        offered[2].starts_with("/fast [on|off]") && offered[2].contains("Toggle fast mode"),
        "a command is offered with what it takes and what it does: {offered:?}"
    );
    assert!(
        offered[4].starts_with("/btw <question>") && offered[4].contains("side question"),
        "the shell's own commands follow the backend's, with what they take: {offered:?}"
    );
    assert!(
        offered[5].starts_with("/bug ") && offered[5].contains("copy the diagnostics"),
        "and with what they do: {offered:?}"
    );

    type_keys(&mut app, "comp");
    let frame = screen(&mut app, 120, 30);
    let offered = command_list(&frame);
    assert_eq!(offered.len(), 2, "{frame}");
    assert!(offered[0].starts_with("/compact "), "{offered:?}");
    assert!(offered[1].starts_with("/autocompact "), "{offered:?}");
    let theme = app.theme().to_owned();
    let chosen = style_at(&mut app, 120, 30, " /compact").expect("the list is drawn");
    assert_eq!(
        (chosen.fg, chosen.bg),
        (Some(theme.pane_bg), Some(theme.hot)),
        "the command Enter would take is marked as a chip"
    );

    press(&mut app, KeyCode::Enter);
    assert_eq!(app.composed(), "/compact ");
    assert!(
        app.take_produced().is_empty(),
        "the Enter that picked a command sent the prompt"
    );
    assert!(command_list(&screen(&mut app, 120, 30)).is_empty());

    type_keys(&mut app, "keep the plan");
    press(&mut app, KeyCode::Enter);
    let sent = app.take_produced();
    assert!(
        sent.iter().any(|event| matches!(
            event,
            Event::UserMessage { text } if text == "/compact keep the plan"
        )),
        "the command goes to the backend as the prompt it reads it from: {sent:?}"
    );
}

#[test]
fn enter_on_a_command_typed_in_full_sends_it_rather_than_a_longer_one() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = empty_session().attached();
    app.apply(&listed_commands(&[
        ("review-pr", "Review a pull request", None),
        ("review", "Review the changes", None),
    ]));
    type_keys(&mut app, "/review");
    let offered = command_list(&screen(&mut app, 120, 30));
    assert!(offered[0].starts_with("/review "), "{offered:?}");

    press(&mut app, KeyCode::Enter);
    let sent = app.take_produced();
    assert!(
        sent.iter().any(|event| matches!(
            event,
            Event::UserMessage { text } if text == "/review"
        )),
        "the command typed in full is sent on the first Enter: {sent:?}"
    );
    assert_eq!(app.composed(), "");
}

#[test]
fn enter_on_another_command_than_the_one_typed_in_full_puts_that_one_in_the_prompt() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = empty_session();
    app.apply(&listed_commands(&[
        ("review-pr", "Review a pull request", None),
        ("review", "Review the changes", None),
    ]));
    type_keys(&mut app, "/review");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.composed(), "/review-pr ");
    assert!(app.take_produced().is_empty());

    let mut app = empty_session();
    app.apply(&listed_commands(&[("review", "Review the changes", None)]));
    type_keys(&mut app, "/REVIEW");
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.composed(),
        "/review ",
        "a name typed in another case is written as the backend lists it"
    );
    assert!(app.take_produced().is_empty());
}

/// The list under a `/` or an `@` word is open with the cursor inside the
/// word, ranked by what is before the cursor; what it puts in the prompt
/// stands for the whole word, so the letters after the cursor do not stay
/// behind as a word of their own.
#[test]
fn a_pick_made_with_the_cursor_inside_the_word_replaces_the_whole_word() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_with_commands().attached();
    type_keys(&mut app, "/compact");
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    let sent = app.take_produced();
    assert!(
        sent.iter().any(|event| matches!(
            event,
            Event::UserMessage { text } if text == "/compact"
        )),
        "the word holds the command in full, so Enter sends it: {sent:?} with {:?} left",
        app.composed()
    );

    let mut app = session_with_commands();
    type_keys(&mut app, "/autoc please");
    for _ in 0.." please".len() + 3 {
        press(&mut app, KeyCode::Left);
    }
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.composed(), "/autocompact please");

    let mut app = session_with_files();
    type_keys(&mut app, "see @catalog/fet now");
    for _ in 0.." now".len() + 2 {
        press(&mut app, KeyCode::Left);
    }
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.composed(), "see @catalog/fetch.ts now");
}

/// A session whose backend lists `/compact`, which it runs only where a
/// prompt opens with it, and the skills `review` and `reveal`, which it takes
/// named anywhere in a prompt.
fn session_with_skills() -> App {
    let mut app = empty_session();
    let command = |name: &str, mid_prompt: bool| niobe_core::event::SlashCommand {
        name: name.to_owned(),
        description: format!("what /{name} does"),
        argument_hint: None,
        mid_prompt,
    };
    app.apply(&Event::Commands {
        commands: vec![
            command("compact", false),
            command("review", true),
            command("reveal", true),
        ],
    });
    app
}

fn new_line(app: &mut App) {
    app.on_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('j'),
        ratatui::crossterm::event::KeyModifiers::CONTROL,
    ));
}

#[test]
fn a_slash_mid_prompt_offers_the_skills_and_not_the_commands_that_only_open_one() {
    let mut app = session_with_skills();
    type_keys(&mut app, "fix it with /rev");
    let offered = command_list(&screen(&mut app, 120, 30));
    assert_eq!(offered.len(), 2, "{offered:?}");
    assert!(offered[0].starts_with("/review "), "{offered:?}");
    assert!(offered[1].starts_with("/reveal "), "{offered:?}");

    let mut app = session_with_skills();
    type_keys(&mut app, "first");
    new_line(&mut app);
    type_keys(&mut app, "fix it with /");
    let offered = command_list(&screen(&mut app, 120, 30));
    assert_eq!(offered.len(), 2, "on any row: {offered:?}");
    assert!(
        offered.iter().all(|row| !row.starts_with("/compact")),
        "a command run only from the start of the prompt is not offered mid-prompt: \
         {offered:?}"
    );

    let mut app = session_with_skills();
    type_keys(&mut app, "/");
    let offered = command_list(&screen(&mut app, 120, 30));
    assert!(
        ["/compact ", "/review ", "/reveal ", "/btw ", "/bug "]
            .iter()
            .zip(&offered)
            .all(|(name, row)| row.starts_with(name)),
        "the start of the prompt offers them all, then the shell's own: {offered:?}"
    );
}

#[test]
fn a_slash_inside_a_word_opens_no_list() {
    let mut app = session_with_skills();
    type_keys(&mut app, "look at src/re");
    assert!(command_list(&screen(&mut app, 120, 30)).is_empty());

    let mut app = session_with_skills();
    type_keys(&mut app, "see /rev/");
    assert!(
        command_list(&screen(&mut app, 120, 30)).is_empty(),
        "a path that starts a word is no skill's name"
    );
}

#[test]
fn enter_on_a_skill_offered_mid_prompt_replaces_only_that_word() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_with_skills();
    type_keys(&mut app, "fix it with /rev");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.composed(), "fix it with /review ");
    assert!(app.take_produced().is_empty());

    type_keys(&mut app, "and /reve");
    press(&mut app, KeyCode::Esc);
    assert!(
        command_list(&screen(&mut app, 120, 30)).is_empty(),
        "Esc closes the list under the word it was open for"
    );
    type_keys(&mut app, "a");
    assert!(command_list(&screen(&mut app, 120, 30)).is_empty());
}

#[test]
fn a_command_typed_in_the_composer_is_drawn_in_the_command_colour() {
    let mut app = session_with_skills();
    type_keys(&mut app, "/compact zebra /review quokka /usr/bin /tidy");
    assert_snapshot("composer-command-120x30", &paint(&mut app, 120, 30));

    let theme = app.theme().to_owned();
    let mut fg = |text: &str| {
        style_at(&mut app, 120, 30, text)
            .unwrap_or_else(|| panic!("{text} is drawn"))
            .fg
    };
    assert_eq!(fg("/compact"), Some(theme.command));
    assert_eq!(fg("t zebra"), Some(theme.command), "the whole name");
    assert_eq!(fg("zebra"), Some(theme.fg));
    assert_eq!(fg("/review"), Some(theme.command), "a skill mid-prompt");
    assert_eq!(fg("/usr/bin"), Some(theme.fg), "a path");
    assert_eq!(
        fg("/tidy"),
        Some(theme.fg),
        "a name the backend did not list"
    );
}

#[test]
fn a_command_after_an_emoji_drawn_as_one_glyph_is_coloured_on_its_own_cells() {
    for emoji in [
        "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
        "\u{1f1fa}\u{1f1e6}",
        "\u{2764}\u{fe0f}",
    ] {
        let mut app = session_with_skills();
        type_keys(&mut app, &format!("{emoji} /review quokka"));
        let theme = app.theme().to_owned();
        let mut fg = |text: &str| style_at(&mut app, 120, 30, text).and_then(|style| style.fg);

        assert_eq!(fg("/review"), Some(theme.command), "after {emoji}");
        assert_eq!(fg("w quokka"), Some(theme.command), "after {emoji}");
        assert_eq!(fg(" quokka"), Some(theme.fg), "after {emoji}");
        assert_eq!(fg("quokka"), Some(theme.fg), "after {emoji}");
    }
}

#[test]
fn a_command_mid_prompt_is_coloured_only_where_the_backend_reads_it_there() {
    let mut app = session_with_skills();
    type_keys(&mut app, "then /compact and /review it");
    let theme = app.theme().to_owned();
    assert_eq!(
        style_at(&mut app, 120, 30, "/compact").and_then(|style| style.fg),
        Some(theme.fg),
        "a command the backend runs only where the prompt opens with it"
    );
    assert_eq!(
        style_at(&mut app, 120, 30, "/review").and_then(|style| style.fg),
        Some(theme.command)
    );
}

#[test]
fn a_command_that_wraps_in_the_composer_is_coloured_on_both_rows() {
    let mut app = session_with_skills();
    type_keys(&mut app, &format!("{} /review it", "word ".repeat(22)));
    let frame = screen(&mut app, 120, 30);
    let row = frame
        .lines()
        .position(|line| line.contains("/review it"))
        .unwrap_or_else(|| panic!("the skill is on its own row:\n{frame}"));
    assert!(
        frame
            .lines()
            .nth(row - 1)
            .is_some_and(|line| line.contains("word")),
        "the prompt wrapped before it:\n{frame}"
    );
    let theme = app.theme().to_owned();
    assert_eq!(
        style_at(&mut app, 120, 30, "/review").and_then(|style| style.fg),
        Some(theme.command)
    );
}

#[test]
fn a_sent_prompt_that_opens_with_a_command_is_coloured_in_the_transcript() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_with_skills().attached();
    type_keys(&mut app, "/review zebra /compact quokka");
    press(&mut app, KeyCode::Enter);
    assert!(app.composed().is_empty());
    let theme = app.theme().to_owned();
    assert_eq!(theme, Theme::default());
    assert_ne!(
        theme.command, theme.user,
        "the default theme draws the command apart from the prompt around it"
    );
    assert_snapshot("transcript-command-120x30", &paint(&mut app, 120, 30));
    // The pane's title names the session by the same prompt; the two blanks
    // after it are what only the transcript's row has.
    let mut fg = |text: &str| {
        style_at(&mut app, 120, 30, text)
            .unwrap_or_else(|| panic!("{text} is drawn"))
            .fg
    };
    assert_eq!(fg("/review zebra /compact quokka  "), Some(theme.command));
    assert_eq!(fg("w zebra /compact quokka  "), Some(theme.command));
    assert_eq!(fg("zebra /compact quokka  "), Some(theme.user));
    assert_eq!(
        fg("/compact quokka  "),
        Some(theme.user),
        "mid-prompt, a command is text"
    );
}

#[test]
fn a_list_the_backend_sends_again_replaces_what_is_offered() {
    let mut app = session_with_commands();
    app.apply(&listed_commands(&[(
        "code-review-graph:review_changes (MCP)",
        "Pre-commit review workflow",
        None,
    )]));
    type_keys(&mut app, "/");
    let offered = command_list(&screen(&mut app, 120, 30));
    assert!(
        offered[0].starts_with("/code-review-graph:review_changes (MCP)"),
        "{offered:?}"
    );
    assert!(
        offered[1..].iter().all(|row| !row.contains("context")),
        "nothing of the old list is left, only the shell's own after it: {offered:?}"
    );
}

#[test]
fn a_command_is_offered_only_where_it_opens_the_prompt_and_esc_leaves_it_as_typed() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_with_commands();
    type_keys(&mut app, "see /comp");
    assert!(command_list(&screen(&mut app, 120, 30)).is_empty());

    let mut app = session_with_commands();
    type_keys(&mut app, "/co");
    assert!(!command_list(&screen(&mut app, 120, 30)).is_empty());
    press(&mut app, KeyCode::Esc);
    type_keys(&mut app, "n");
    assert!(
        command_list(&screen(&mut app, 120, 30)).is_empty(),
        "the list came back for the word it was closed on"
    );
    press(&mut app, KeyCode::Enter);
    assert!(
        app.take_produced().is_empty(),
        "a command the backend did not list is held once"
    );
    press(&mut app, KeyCode::Enter);
    assert!(
        !app.take_produced().is_empty(),
        "with the list closed, Enter sends"
    );

    type_keys(&mut app, "/co");
    assert!(
        !command_list(&screen(&mut app, 120, 30)).is_empty(),
        "a list closed on one prompt stayed closed for the next"
    );
}

#[test]
fn a_list_of_files_closed_on_a_word_opens_again_for_the_next_word_in_its_place() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_with_files();
    type_keys(&mut app, "@cat");
    press(&mut app, KeyCode::Esc);
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    type_keys(&mut app, "@cat");
    assert!(
        !file_list(&screen(&mut app, 120, 30)).is_empty(),
        "the list stayed closed for a word typed again where the closed one was"
    );
}

#[test]
fn a_session_whose_backend_listed_no_commands_does_not_offer_one() {
    let mut app = empty_session();
    assert!(!bar_row(&screen(&mut app, 200, 60)).contains("/ command"));
    type_keys(&mut app, "/");
    assert_eq!(app.composed(), "/");
    assert!(command_list(&screen(&mut app, 120, 30)).is_empty());

    let mut app = session_with_commands();
    let row = bar_row(&screen(&mut app, 200, 60));
    assert!(
        row.contains("/ command or skill"),
        "a session with commands to run says how to reach them: {row}"
    );
}

/// A session that runs the operator's commands, in a repository with files.
fn session_that_runs_commands() -> App {
    session_with_files().runs_commands()
}

/// The row the bar is drawn on while it holds a command.
fn shell_row(frame: &str) -> String {
    frame
        .lines()
        .find(|row| row.contains(" shell ") && row.contains(" $ "))
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("no command in the bar:\n{frame}"))
}

/// Types `command` after `!` and runs it; returns the call it was recorded
/// as, which is what the loop hands the shell.
fn run_command(app: &mut App, command: &str) -> niobe_core::event::ToolCallId {
    use ratatui::crossterm::event::KeyCode;

    press(app, KeyCode::Char('!'));
    type_keys(app, command);
    press(app, KeyCode::Enter);
    let mut commands = app.take_commands();
    assert_eq!(commands.len(), 1, "one command was run");
    let (id, ran) = commands.remove(0);
    assert_eq!(ran, command);
    id
}

/// How a command the operator ran ended, printing `output`.
fn exited(id: &niobe_core::event::ToolCallId, output: &str, code: i32) -> niobe_tui::Ran {
    niobe_tui::Ran {
        id: id.clone(),
        output: output.to_owned(),
        bytes: output.len() as u64,
        whole: true,
        exit_code: Some(code),
        error: None,
    }
}

/// What a command did reaches the agent as a turn of its own once the
/// command ends — failed or not, since what went wrong is what the agent
/// is most needed for — but never while a turn runs, which would take it in
/// behind the operator's own prompts.
#[test]
fn what_a_command_did_is_handed_to_the_agent_once_no_turn_runs() {
    let mut app = session_that_runs_commands().attached();
    app.apply(&Event::UserMessage {
        text: "deploy it".to_owned(),
    });
    let id = run_command(&mut app, "gh secret set NAME --body x");
    app.ran(exited(&id, "", 0));
    assert_eq!(app.take_handed(), None, "handed while a turn ran");

    app.apply(&Event::TurnEnded);
    let other = run_command(&mut app, "ssh host true");
    app.ran(exited(&other, "usage: ssh [-46AaCf]\n", 255));
    let (commands, text) = app.take_handed().expect("handed once the turn ended");
    assert_eq!(commands, ["gh secret set NAME --body x", "ssh host true"]);
    assert!(text.contains("gh secret set NAME --body x"), "{text}");
    assert!(
        text.contains("exited with status 0 and printed nothing"),
        "{text}"
    );
    assert!(text.contains("exited with status 255"), "{text}");
    assert!(text.contains("usage: ssh [-46AaCf]"), "{text}");
    assert_eq!(app.take_handed(), None, "handed once");
}

/// A turn that ended saying another follows leaves the backend about to
/// start one of its own, on background work that ended under it: what a
/// command did waits for that turn to end too, rather than being sent into
/// it and opening a turn here that the backend's own is folded under.
#[test]
fn what_a_command_did_waits_for_the_turn_the_backend_owes_of_its_own() {
    let mut app = session_that_runs_commands().attached();
    app.apply(&Event::UserMessage {
        text: "build it in the background".to_owned(),
    });
    app.apply(&Event::TurnFollows);
    app.apply(&Event::TurnEnded);
    let id = run_command(&mut app, "make check");
    app.ran(exited(&id, "ok\n", 0));
    assert_eq!(
        app.take_handed(),
        None,
        "handed while the backend owes a turn"
    );

    app.apply(&Event::AssistantDelta {
        text: "The build finished.".to_owned(),
    });
    assert!(app.session().turn_running(), "the owed turn began");
    assert_eq!(app.take_handed(), None, "handed while the owed turn ran");

    app.apply(&Event::TurnEnded);
    let (commands, _) = app.take_handed().expect("handed once the owed turn ended");
    assert_eq!(commands, ["make check"]);
}

/// A prompt the operator sent while a turn ran, which the backend did not
/// take into that turn, is the turn the backend starts once it ends, as the
/// backend says before that turn's end: what a command did waits for that
/// one too, rather than going in behind it.
#[test]
fn what_a_command_did_waits_for_the_turn_of_a_prompt_queued_behind_the_last() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_that_runs_commands().attached();
    app.apply(&Event::UserMessage {
        text: "deploy it".to_owned(),
    });
    let id = run_command(&mut app, "make check");
    app.ran(exited(&id, "ok\n", 0));
    type_keys(&mut app, "then tag it");
    press(&mut app, KeyCode::Enter);
    assert!(
        app.entries()
            .iter()
            .any(|entry| entry.body == "then tag it" && entry.queued),
        "the prompt waits behind the running turn"
    );

    app.apply(&Event::TurnFollows);
    app.apply(&Event::TurnEnded);
    assert_eq!(
        app.take_handed(),
        None,
        "handed ahead of the turn the queued prompt starts"
    );
    app.apply(&Event::PromptTaken);
    app.apply(&Event::AssistantDelta {
        text: "Tagged.".to_owned(),
    });
    assert_eq!(app.take_handed(), None, "handed while that turn ran");

    app.apply(&Event::TurnEnded);
    let (commands, _) = app
        .take_handed()
        .expect("handed once the queued prompt's turn ended");
    assert_eq!(commands, ["make check"]);
}

/// A prompt still drawn as queued when a turn ends without the backend
/// saying another follows — taken in beside a call where the backend said
/// nothing of it, or dropped — holds nothing up: what a command did is
/// handed as soon as that turn ends.
#[test]
fn what_a_command_did_is_handed_after_a_turn_no_other_follows_whatever_is_marked_queued() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_that_runs_commands().attached();
    app.apply(&Event::UserMessage {
        text: "deploy it".to_owned(),
    });
    let id = run_command(&mut app, "make check");
    app.ran(exited(&id, "ok\n", 0));
    type_keys(&mut app, "then tag it");
    press(&mut app, KeyCode::Enter);

    app.apply(&Event::TurnEnded);
    let (commands, _) = app.take_handed().expect("handed once the turn ended");
    assert_eq!(commands, ["make check"]);
}

/// A prompt the backend took into the turn it waited behind starts no turn
/// after it: what a command did is handed as soon as that turn ends.
#[test]
fn what_a_command_did_is_handed_after_a_turn_that_took_its_queued_prompt_in() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_that_runs_commands().attached();
    app.apply(&Event::UserMessage {
        text: "deploy it".to_owned(),
    });
    let id = run_command(&mut app, "make check");
    app.ran(exited(&id, "ok\n", 0));
    type_keys(&mut app, "then tag it");
    press(&mut app, KeyCode::Enter);
    app.apply(&Event::PromptTaken);

    app.apply(&Event::TurnEnded);
    let (commands, _) = app.take_handed().expect("handed once the turn ended");
    assert_eq!(commands, ["make check"]);
}

/// A command the operator stopped, or one that could not be started, says
/// nothing the agent was waiting on; nor is anything handed where no
/// backend is listening.
#[test]
fn a_command_stopped_or_not_started_or_run_with_no_backend_is_handed_to_nobody() {
    let mut app = session_that_runs_commands().attached();
    let id = run_command(&mut app, "sleep 100");
    app.on_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('g'),
        ratatui::crossterm::event::KeyModifiers::CONTROL,
    ));
    assert_eq!(app.take_stops(), std::slice::from_ref(&id));
    app.ran(exited(&id, "", 143));
    let unstarted = run_command(&mut app, "nonesuch");
    app.not_run(&unstarted, "no sh");
    assert_eq!(app.take_handed(), None);

    let mut alone = session_that_runs_commands();
    let id = run_command(&mut alone, "ls");
    alone.ran(exited(&id, "Cargo.toml\n", 0));
    assert_eq!(alone.take_handed(), None);
}

/// Once handed, the transcript says so under the command, with how much was
/// sent, and the turn it opened is not one of the operator's prompts.
/// Where the config keeps what commands print from the agent, nothing is
/// handed, and the bar says so while a command is typed.
#[test]
fn a_shell_told_to_keep_commands_from_the_agent_hands_nothing_and_says_so() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_that_runs_commands()
        .attached()
        .with_commands_handed(false);
    press(&mut app, KeyCode::Char('!'));
    let row = shell_row(&screen(&mut app, 120, 30));
    assert!(
        row.contains("the agent does not see what it prints"),
        "{row}"
    );
    press(&mut app, KeyCode::Esc);

    let id = run_command(&mut app, "cat .env");
    app.ran(exited(&id, "TOKEN=x\n", 0));
    assert_eq!(app.take_handed(), None);
}

#[test]
fn a_hand_off_reads_as_a_note_under_the_command_and_opens_a_turn() {
    let mut app = session_that_runs_commands().attached();
    let id = run_command(&mut app, "cargo test");
    app.ran(exited(&id, "test result: ok. 3 passed\n", 0));
    let (commands, text) = app.take_handed().expect("handed");
    let sent = text.len();
    app.apply(&Event::CommandsHanded { commands, text });

    assert!(app.session().turn_running());
    let frame = screen(&mut app, 120, 30);
    assert!(
        frame.contains(&format!(
            "Sent the agent what ! cargo test did, {sent} bytes"
        )),
        "{frame}"
    );
}

#[test]
fn bang_runs_a_command_that_is_recorded_as_a_call_and_shows_what_it_printed() {
    use niobe_core::event::ToolOutcome;
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_that_runs_commands();
    assert!(bar_row(&screen(&mut app, 200, 60)).contains("! shell"));

    press(&mut app, KeyCode::Char('!'));
    let row = shell_row(&screen(&mut app, 120, 30));
    assert!(
        row.contains("the agent is sent what it prints"),
        "the bar does not say where the output goes:\n{row}"
    );
    let wide = shell_row(&screen(&mut app, 200, 60));
    assert!(wide.contains("Enter runs · Esc back"), "{wide}");

    type_keys(&mut app, "git status --short");
    press(&mut app, KeyCode::Enter);
    let commands = app.take_commands();
    let [(id, command)] = commands.as_slice() else {
        panic!("one command is handed out to be run: {commands:?}");
    };
    assert_eq!(command, "git status --short");
    assert!(app.composed().is_empty());
    assert!(!app.shell_mode(), "one `!` runs one command");

    let produced = app.take_produced();
    assert!(
        !produced
            .iter()
            .any(|event| matches!(event, Event::UserMessage { .. })),
        "the command was sent to the agent as a prompt: {produced:?}"
    );
    assert!(
        matches!(
            produced.as_slice(),
            [Event::ToolCallStart { id: started, name, input, .. }]
                if started == id && name == niobe_tui::OPERATOR_SHELL && input == "git status --short"
        ),
        "the command is not recorded as the start of a call: {produced:?}"
    );

    app.ran(niobe_tui::Ran {
        id: id.clone(),
        output: " M catalog/fetch.ts\n?? notes.md\n".to_owned(),
        bytes: 32,
        whole: true,
        exit_code: Some(0),
        error: None,
    });
    let produced = app.take_produced();
    assert!(
        matches!(
            produced.as_slice(),
            [Event::ToolCallEnd { id: ended, name, outcome: ToolOutcome::Ok, exit_code: Some(0), .. }]
                if ended == id && name == niobe_tui::OPERATOR_SHELL
        ),
        "the end is not recorded as the end of the call: {produced:?}"
    );

    let frame = screen(&mut app, 120, 30);
    let at = frame
        .lines()
        .position(|row| row.contains("! shell") && row.contains("git status --short"))
        .unwrap_or_else(|| panic!("the call is not in the transcript:\n{frame}"));
    let under: Vec<&str> = frame.lines().skip(at + 1).take(2).collect();
    assert!(under[0].contains("M catalog/fetch.ts"), "{frame}");
    assert!(under[1].contains("?? notes.md"), "{frame}");
}

#[test]
fn a_command_after_a_blank_one_still_runs_here_rather_than_reaching_the_agent() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_that_runs_commands();
    press(&mut app, KeyCode::Char('!'));
    type_keys(&mut app, "   ");
    press(&mut app, KeyCode::Enter);
    assert!(app.take_commands().is_empty(), "a blank command ran");
    assert!(
        app.composed().is_empty(),
        "the blank command was left behind"
    );
    press(&mut app, KeyCode::Esc);

    run_command(&mut app, "echo after-blank");
    let produced = app.take_produced();
    assert!(
        !produced
            .iter()
            .any(|event| matches!(event, Event::UserMessage { .. })),
        "the command was sent to the agent as a prompt: {produced:?}"
    );
}

#[test]
fn bang_on_a_composer_of_spaces_opens_what_it_opens_on_nothing() {
    let mut app = session_that_runs_commands();
    type_keys(&mut app, "  ");
    run_command(&mut app, "echo spaced");
}

#[test]
fn a_command_that_failed_shows_its_status_and_what_it_printed_rather_than_a_made_up_reason() {
    let mut app = session_that_runs_commands();
    let id = run_command(&mut app, "ls nowhere");
    app.ran(niobe_tui::Ran {
        id,
        output: "ls: nowhere: No such file or directory\n".to_owned(),
        bytes: 39,
        whole: true,
        exit_code: Some(1),
        error: None,
    });

    let frame = screen(&mut app, 120, 30);
    let row = frame
        .lines()
        .find(|row| row.contains("ls nowhere"))
        .unwrap_or_else(|| panic!("the call is not in the transcript:\n{frame}"));
    assert!(row.contains("exit 1"), "{row}");
    assert!(frame.contains("No such file or directory"), "{frame}");
    assert!(!frame.contains("backend said nothing"), "{frame}");
}

#[test]
fn a_command_that_could_not_start_is_a_failed_call_that_says_why() {
    let mut app = session_that_runs_commands();
    let id = run_command(&mut app, "make");
    app.not_run(&id, "cannot start sh: not found");

    let frame = screen(&mut app, 120, 30);
    assert!(
        frame.contains("not run: cannot start sh: not found"),
        "{frame}"
    );
}

#[test]
fn a_cargo_test_run_with_bang_is_read_for_its_counts() {
    let mut app = session_that_runs_commands();
    let id = run_command(&mut app, "cargo test");
    app.take_produced();
    let output = "    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.01s
     Running unittests src/lib.rs (target/debug/deps/demo-760e00b68511d171)

running 2 tests
test tests::adds ... ok
test tests::wrong ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

";
    app.ran(niobe_tui::Ran {
        id: id.clone(),
        output: output.to_owned(),
        bytes: u64::try_from(output.len()).expect("the output is short"),
        whole: true,
        exit_code: Some(0),
        error: None,
    });

    let produced = app.take_produced();
    assert!(
        produced.iter().any(|event| matches!(
            event,
            Event::TestRun { id: run, counts: Some(counts), failed: false, .. }
                if *run == id && counts.passed == 2
        )),
        "the run is not read: {produced:?}"
    );
}

#[test]
fn a_failing_cargo_test_run_with_bang_names_what_its_binary_listed_failing() {
    let mut app = session_that_runs_commands();
    let id = run_command(&mut app, "cargo test");
    app.take_produced();
    let output = "    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.01s
     Running unittests src/lib.rs (target/debug/deps/demo-760e00b68511d171)

running 2 tests
test tests::adds ... ok
test tests::wrong ... FAILED

failures:

failures:
    tests::wrong

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: test failed, to rerun pass `--lib`
";
    app.ran(niobe_tui::Ran {
        id: id.clone(),
        output: output.to_owned(),
        bytes: u64::try_from(output.len()).expect("the output is short"),
        whole: true,
        exit_code: Some(101),
        error: None,
    });

    let named = FailedTests {
        binary: "--lib".to_owned(),
        tests: vec!["tests::wrong".to_owned()],
    };
    let produced = app.take_produced();
    assert!(
        produced.iter().any(|event| matches!(
            event,
            Event::TestRun { id: run, failed: true, failures, .. }
                if *run == id && *failures == [named.clone()]
        )),
        "the failures are not named: {produced:?}"
    );
}

#[test]
fn a_bang_anywhere_but_the_start_of_a_prompt_is_a_bang() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = session_that_runs_commands();
    type_keys(&mut app, "ship it!");
    assert!(!app.shell_mode());
    assert_eq!(app.composed(), "ship it!");

    let mut app = session_that_runs_commands();
    type_keys(&mut app, "!!important");
    assert!(!app.shell_mode(), "a second `!` leaves the command");
    assert_eq!(
        app.composed(),
        "!important",
        "and starts the prompt with one"
    );

    let mut app = session_that_runs_commands();
    press(&mut app, KeyCode::Char('!'));
    press(&mut app, KeyCode::Backspace);
    assert!(!app.shell_mode(), "backspace on an empty command leaves it");

    let mut app = session_with_files();
    let row = bar_row(&screen(&mut app, 200, 60));
    assert!(
        !row.contains("! shell"),
        "a session with nothing to run commands offers to run them:\n{row}"
    );
    type_keys(&mut app, "!x");
    assert!(!app.shell_mode());
    assert_eq!(app.composed(), "!x");
}

fn stop_key(app: &mut App) {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    app.on_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
}

#[test]
fn ctrl_g_stops_the_newest_command_still_running_and_leaves_the_session_open() {
    let mut app = session_that_runs_commands();
    let older = run_command(&mut app, "npm run dev");
    let newer = run_command(&mut app, "yes");
    assert_eq!(
        app.hint(),
        Some("Ctrl+G stops it"),
        "the key is named as it runs"
    );

    stop_key(&mut app);
    assert_eq!(app.take_stops(), [newer], "the newest one is stopped");
    assert!(!app.should_quit(), "stopping a command is not quitting");

    // Asked again before the first has ended, it moves on to the next one
    // rather than asking the same command twice.
    stop_key(&mut app);
    assert_eq!(app.take_stops(), [older]);

    stop_key(&mut app);
    assert!(
        app.take_stops().is_empty(),
        "both are already being stopped"
    );
    assert!(!app.should_quit());
}

#[test]
fn the_stop_key_is_named_until_the_last_running_command_ends() {
    let mut app = session_that_runs_commands();
    let first = run_command(&mut app, "sleep 1");
    let second = run_command(&mut app, "sleep 2");
    let ended = |id| niobe_tui::Ran {
        id,
        output: String::new(),
        bytes: 0,
        whole: true,
        exit_code: Some(0),
        error: None,
    };

    app.ran(ended(first));
    assert_eq!(
        app.hint(),
        Some("Ctrl+G stops it"),
        "one is still running, so the key still stops something"
    );

    app.ran(ended(second));
    assert_eq!(app.hint(), None, "nothing is left for the key to stop");
    let row = bar_row(&screen(&mut app, 200, 60));
    assert!(!row.contains("Ctrl+G"), "{row}");
}

#[test]
fn a_command_ending_leaves_a_hint_that_is_not_about_stopping_it() {
    let mut app = session_that_runs_commands();
    let id = run_command(&mut app, "sleep 1");
    stop_key(&mut app);
    stop_key(&mut app);
    assert_eq!(app.hint(), Some("No ! command is running"));

    app.ran(niobe_tui::Ran {
        id,
        output: String::new(),
        bytes: 0,
        whole: true,
        exit_code: None,
        error: Some("ended by signal 15".to_owned()),
    });
    assert_eq!(app.hint(), Some("No ! command is running"));
}

#[test]
fn a_command_the_operator_stopped_ends_as_stopped_with_what_it_printed_up_to_then() {
    use niobe_core::event::ToolOutcome;

    let mut app = session_that_runs_commands();
    let id = run_command(&mut app, "yes");
    app.take_produced();
    stop_key(&mut app);
    app.take_stops();

    app.ran(niobe_tui::Ran {
        id: id.clone(),
        output: "y\ny\ny\n".to_owned(),
        bytes: 6,
        whole: true,
        exit_code: None,
        error: Some("ended by signal 15".to_owned()),
    });

    let produced = app.take_produced();
    assert!(
        matches!(
            produced.as_slice(),
            [Event::ToolCallEnd { id: ended, outcome: ToolOutcome::Interrupted, exit_code: None, error: Some(error), output, .. }]
                if *ended == id && error == "stopped by the operator" && output == "y\ny\ny\n"
        ),
        "the end does not say the operator stopped it: {produced:?}"
    );
    assert!(
        app.session().tools().failed_by_name.is_empty(),
        "a command the operator stopped was counted as one that failed"
    );
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("stopped by the operator"), "{frame}");
    assert!(frame.contains("stopped"), "{frame}");
    assert!(!frame.contains("failed"), "{frame}");
}

#[test]
fn a_stopped_command_whose_sh_exited_0_reads_as_stopped_and_not_as_exit_0() {
    use niobe_core::event::ToolOutcome;

    let mut app = session_that_runs_commands();
    let id = run_command(&mut app, "sleep 30 & wait");
    app.take_produced();
    stop_key(&mut app);
    app.take_stops();

    app.ran(niobe_tui::Ran {
        id,
        output: "sh: line 1: 43400 Terminated: 15 sleep 30\n".to_owned(),
        bytes: 42,
        whole: true,
        exit_code: Some(0),
        error: None,
    });

    let produced = app.take_produced();
    assert!(
        matches!(
            produced.as_slice(),
            [Event::ToolCallEnd { outcome: ToolOutcome::Interrupted, exit_code: None, error: Some(error), .. }]
                if error == "stopped by the operator"
        ),
        "a stopped command read as one that succeeded: {produced:?}"
    );
    let frame = screen(&mut app, 120, 30);
    assert!(!frame.contains("exit 0"), "{frame}");
    assert!(frame.contains("stopped by the operator"), "{frame}");
}

#[test]
fn ctrl_g_with_no_command_running_says_so() {
    let mut app = session_that_runs_commands();

    stop_key(&mut app);

    assert!(app.take_stops().is_empty());
    assert_eq!(app.hint(), Some("No ! command is running"));
    assert!(!app.should_quit());
}

/// A `❤️` is two cells as ratatui draws it and one apiece by character, so a
/// reply of them wrapped by characters overran its line and lost its end.
#[test]
fn a_reply_of_emoji_is_wrapped_as_wide_as_it_is_drawn() {
    let mut app = App::new(Repo::default());
    app.apply(&Event::AssistantMessage {
        text: format!("{} END", "\u{2764}\u{fe0f}".repeat(40)),
        agent: None,
    });

    let frame = screen(&mut app, 120, 30);

    assert!(
        frame.contains("END"),
        "the end of the reply was cut off:\n{frame}"
    );
}

/// A file the repository does not track yet is in the working tree, marked
/// new: counted where its lines were read, an em dash where they were not,
/// and in the header either way.
#[test]
fn new_files_are_in_the_working_tree_marked_new_and_counted_where_read() {
    let working = |path: &str, added: Option<u64>, new: bool| niobe_tui::app::WorkingFile {
        path: path.to_owned(),
        was: None,
        added,
        removed: Some(0),
        new,
    };
    let mut app = App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        read: true,
        working: vec![
            working("kept.txt", Some(1), false),
            working("large.txt", None, true),
            working("sub/dir/inner.txt", Some(3), true),
        ],
        ..Repo::default()
    });

    let frame = screen(&mut app, 120, 30);

    assert_snapshot("working-new-120x30", &frame);
    let header = frame
        .lines()
        .find(|line| line.contains("Working tree"))
        .expect("the working tree is drawn");
    assert!(header.contains("3 files  +≥4 −0"), "{header}");
}

/// Each side of a file's counts is a column: the added figures end on one
/// cell and the removed on another, whatever their widths, so a long list
/// reads down its columns like a `git diff --stat` rather than zigzagging.
#[test]
fn the_working_tree_counts_line_up_in_a_column_for_each_side() {
    let working = |path: &str, added: Option<u64>, removed: Option<u64>, new: bool| {
        niobe_tui::app::WorkingFile {
            path: path.to_owned(),
            was: None,
            added,
            removed,
            new,
        }
    };
    let mut app = App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        read: true,
        working: vec![
            working("AGENTS.md", Some(14), Some(4), false),
            working("transcript.rs", Some(587), Some(122), false),
            working("main.rs", Some(1), Some(0), false),
            working("manifest.rs", Some(327), Some(0), true),
            working("diagram.png", None, None, false),
        ],
        ..Repo::default()
    });

    let frame = screen(&mut app, 120, 30);

    // Where each figure on a file's row ends, in cells, by the sign it opens
    // with; an em dash is the column it stands in for, read by its place.
    let ends = |name: &str| -> Vec<(char, usize)> {
        let line = frame
            .lines()
            .find(|line| line.contains(name))
            .unwrap_or_else(|| panic!("{name} is drawn:\n{frame}"));
        let chars: Vec<char> = line.chars().collect();
        let from = line[..line.find(name).expect("the name is on its row")]
            .chars()
            .count()
            + name.chars().count();
        let mut ends = Vec::new();
        let mut at = from;
        while at < chars.len() && chars[at] != '│' && chars[at] != '┃' {
            if chars[at] == ' ' {
                at += 1;
                continue;
            }
            let sign = chars[at];
            while at < chars.len() && chars[at] != ' ' && chars[at] != '│' && chars[at] != '┃' {
                at += 1;
            }
            ends.push((sign, at));
        }
        ends
    };
    let agents = ends("AGENTS.md");
    let (added, removed) = match agents.as_slice() {
        [('+', added), ('−', removed)] => (*added, *removed),
        other => panic!("AGENTS.md's row reads {other:?}:\n{frame}"),
    };
    for name in ["transcript.rs", "main.rs"] {
        let row = ends(name);
        assert_eq!(
            row.iter().map(|(_, end)| *end).collect::<Vec<_>>(),
            vec![added, removed],
            "{name}'s counts are out of column:\n{frame}"
        );
    }
    let new = ends("manifest.rs");
    assert_eq!(
        new.last(),
        Some(&('+', added)),
        "the new file's added count is out of column:\n{frame}"
    );
    assert_eq!(
        ends("diagram.png"),
        vec![('—', added), ('—', removed)],
        "a binary file's dashes are out of column:\n{frame}"
    );
}

/// Git counts no lines in a binary file, so a working tree whose only change
/// is one has no figure to add up: its header says so rather than `+0 −0`.
#[test]
fn a_working_tree_of_nothing_but_a_binary_file_has_no_line_counts() {
    let mut app = App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        read: true,
        working: vec![niobe_tui::app::WorkingFile {
            path: "docs/diagram.png".to_owned(),
            was: None,
            added: None,
            removed: None,
            new: false,
        }],
        ..Repo::default()
    });

    let frame = screen(&mut app, 120, 30);
    let header = frame
        .lines()
        .find(|line| line.contains("Working tree"))
        .expect("the working tree is drawn");

    // The same dash a file's own row draws where git gave it no count.
    assert!(header.contains("1 file  — —"), "{header}");
    assert!(!header.contains("+0"), "{header}");
}

fn alt(letter: char) -> ratatui::crossterm::event::KeyEvent {
    ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char(letter),
        ratatui::crossterm::event::KeyModifiers::ALT,
    )
}

#[test]
fn an_open_menu_hangs_from_its_name_with_the_keys_that_do_each_item() {
    let mut app = running_session();
    app.on_key(alt('v'));
    for (width, height) in [(80, 24), (120, 30)] {
        let frame = screen(&mut app, width, height);
        assert!(frame.contains("Group by agent"), "{frame}");
        assert!(frame.contains("Terminal             F5  Ctrl+L"), "{frame}");
        assert!(
            frame.contains("shown"),
            "a pane says whether it is: {frame}"
        );
        assert_snapshot(&format!("menu-view-{width}x{height}"), &frame);
    }
}

/// An open menu in `classic`, colours and all, over the transcript: Far's
/// white-on-cyan menu with its item under the cursor white on black, and the
/// menu's shadow redrawing what it falls on in dark grey on black.
/// The menu row's styles, cell by cell, beside its text: the identity on the
/// right of the row is drawn after the menus and must leave theirs alone.
fn menu_row(app: &mut App) -> (Vec<char>, Vec<ratatui::style::Style>) {
    let text = screen(app, 160, 30);
    let row: Vec<char> = text.lines().next().unwrap_or_default().chars().collect();
    let cells = styles(app, 160, 30).into_iter().take(160).collect();
    (row, cells)
}

fn title_at(row: &[char], name: &str) -> usize {
    let name: Vec<char> = name.chars().collect();
    row.windows(name.len())
        .position(|window| window == name.as_slice())
        .unwrap_or_else(|| panic!("{} is not on the menu row", String::from_iter(&name)))
}

#[test]
fn every_menu_title_keeps_its_hot_letter_and_the_open_one_is_inverted_in_every_theme() {
    for theme in builtins() {
        let mut app = running_session().with_theme(theme);
        let (row, cells) = menu_row(&mut app);
        assert!(
            String::from_iter(&row).trim_end().len() > 60,
            "the identity is on the row, so it is drawn over it"
        );
        for menu in niobe_tui::menu::MENUS {
            let at = title_at(&row, menu.name);
            assert_eq!(
                cells[at].fg,
                Some(theme.menu_hot),
                "{} {}",
                theme.name,
                menu.name
            );
        }

        app.on_key(alt('v'));
        let (row, cells) = menu_row(&mut app);
        let at = title_at(&row, "View");
        assert_eq!(cells[at].fg, Some(theme.hot), "{}", theme.name);
        assert_eq!(
            (cells[at + 1].fg, cells[at + 1].bg),
            (Some(theme.menu_bg), Some(theme.menu_fg)),
            "{}: the open menu's title is inverted",
            theme.name
        );
    }
}

/// The open menu's title is inverted, and its hot letter is drawn on the
/// colour the menu row's text is otherwise drawn in: where a palette's accent
/// is that colour, the letter is drawn in the title's own and stays marked by
/// its weight and underline.
#[test]
fn an_open_menus_hot_letter_is_never_drawn_on_its_own_colour() {
    for theme in builtins() {
        for depth in [Depth::Sixteen, Depth::TrueColour] {
            let mut app = running_session().with_depth(depth).with_theme(theme);
            app.on_key(alt('v'));
            let (row, cells) = menu_row(&mut app);
            let at = title_at(&row, "View");
            assert_ne!(
                cells[at].fg, cells[at].bg,
                "{} at {depth:?}: the open menu's `V` is drawn on its own colour",
                theme.name
            );
            assert!(
                cells[at]
                    .add_modifier
                    .contains(ratatui::style::Modifier::UNDERLINED),
                "{} at {depth:?}: the hot letter is still marked",
                theme.name
            );
        }
    }
}

/// `classic` scrolls a pane as Turbo Pascal scrolled a window: down its right
/// edge a cyan `▒` band with an arrow at either end, the thumb solid cyan.
/// Every cell of the band, the thumb's and the arrows' has the cyan for its
/// background, since a terminal that spaces its lines draws a glyph short of
/// the cell's height and fills the rest with the background: a band whose
/// cells were on the pane's blue would show the blue between its rows. The
/// other themes keep the scrollbar on the border's own line.
#[test]
fn classic_scrolls_a_pane_on_turbo_pascals_shaded_band_and_the_others_on_the_border() {
    let mut classic = running_session()
        .with_depth(Depth::Sixteen)
        .with_theme(classic());
    let frame = screen(&mut classic, 120, 30);
    let rows: Vec<Vec<char>> = frame.lines().map(|row| row.chars().collect()).collect();
    let (top, column) = rows
        .iter()
        .enumerate()
        .find_map(|(y, row)| Some((y, row.iter().position(|c| *c == '▲')?)))
        .unwrap_or_else(|| panic!("no arrow heads the band:\n{frame}"));
    let edge: String = rows[top..].iter().map(|row| row[column]).collect();
    let band = edge.split('▼').next().unwrap_or_default();
    assert!(band.len() < edge.len(), "the band ends in an arrow: {edge}");
    assert!(
        band.chars().skip(1).all(|c| matches!(c, '▒' | '█')),
        "{edge}"
    );
    assert!(band.contains('█') && band.contains('▒'), "{edge}");

    let raised = Style::new().fg(Color::Blue).bg(Color::Cyan);
    let solid = Style::new().fg(Color::Cyan).bg(Color::Cyan);
    let shaded = Style::new().fg(Color::Blue).bg(Color::Cyan);
    for (glyph, style) in [("▲", raised), ("█", solid), ("▒", shaded), ("▼", raised)] {
        let drawn = style_at(&mut classic, 120, 30, glyph).expect("drawn");
        assert_eq!((drawn.fg, drawn.bg), (style.fg, style.bg), "{glyph}");
    }

    for theme in [cyber(), neo(), stellar(), nexus()] {
        let frame = screen(&mut running_session().with_theme(theme), 120, 30);
        assert!(frame.contains('█'), "{}: no thumb\n{frame}", theme.name);
        assert!(!frame.contains(['▒', '▲', '▼']), "{}\n{frame}", theme.name);
    }
}

#[test]
fn an_open_menu_in_classic_is_painted_in_turbo_pascals_colours() {
    let mut app = running_session()
        .with_depth(Depth::Sixteen)
        .with_theme(classic());
    app.on_key(alt('v'));
    assert_snapshot("menu-view-classic-120x30", &paint(&mut app, 120, 30));
}

#[test]
fn the_settings_name_the_files_the_session_was_read_from() {
    let mut app = running_session().with_places(niobe_tui::Places {
        config_files: vec![
            niobe_tui::ConfigFile {
                path: "/home/me/.config/niobe/config.toml".to_owned(),
                exists: true,
                openable: true,
            },
            niobe_tui::ConfigFile {
                path: "/home/me/src/niobe/.niobe/config.toml".to_owned(),
                exists: false,
                openable: false,
            },
        ],
    });
    app.on_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::F(9),
        ratatui::crossterm::event::KeyModifiers::NONE,
    ));
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains(" Settings "), "{frame}");
    assert!(
        frame.contains("/home/me/.config/niobe/config.toml"),
        "{frame}"
    );
    assert!(frame.contains("o open"), "{frame}");
    assert_snapshot("settings-120x30", &frame);
}

/// F7 lists the MCP servers the backend reported as the session started,
/// each with how it stands, where its configuration came from and how many
/// tools it gave the model, while a turn runs and without sending one; Enter
/// shows the one under the cursor whole, with why it failed.
#[test]
fn f7_lists_the_mcp_servers_while_a_turn_runs() {
    use niobe_core::event::{McpServer, McpStatus};
    use ratatui::crossterm::event::KeyCode;

    let mut app = running_session();
    let server = |name: &str, status: McpStatus, scope: &str, tools: &[&str]| McpServer {
        name: name.to_owned(),
        status,
        source: None,
        tools: tools.iter().map(|tool| (*tool).to_owned()).collect(),
        scope: Some(scope.to_owned()),
        error: None,
        endpoint: None,
        reports_as: None,
    };
    app.apply(&Event::McpServers {
        servers: vec![
            McpServer {
                endpoint: Some("http · https://api.githubcopilot.com/mcp".to_owned()),
                reports_as: Some("github-mcp-server 0.9.1".to_owned()),
                ..server(
                    "github",
                    McpStatus::Connected,
                    "user",
                    &["create_issue", "search_code"],
                )
            },
            server("notes", McpStatus::Connected, "project", &["search"]),
            server("linear", McpStatus::NeedsAuth, "user", &[]),
            McpServer {
                error: Some(
                    "ECONNREFUSED: Unable to connect. Is the computer able to access the url?"
                        .to_owned(),
                ),
                endpoint: Some("http · http://127.0.0.1:9/mcp".to_owned()),
                ..server("remote docs", McpStatus::Failed, "local", &[])
            },
        ],
    });
    app.take_produced();
    press(&mut app, KeyCode::F(7));
    assert_eq!(app.take_produced(), [], "F7 sent a turn");

    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains(" MCP servers "), "{frame}");
    for said in [
        "github",
        "needs sign-in",
        "remote docs",
        "failed",
        "2 tools",
    ] {
        assert!(frame.contains(said), "{said}:\n{frame}");
    }
    assert_snapshot("mcp-view-120x30", &frame);

    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    let frame = screen(&mut app, 120, 30);
    for said in [
        " MCP servers · remote docs ",
        "ECONNREFUSED: Unable to connect.",
        "http · http://127.0.0.1:9/mcp",
        "local",
    ] {
        assert!(frame.contains(said), "{said}:\n{frame}");
    }
    assert_snapshot("mcp-server-120x30", &frame);
}

/// What a dialog says beside its rows — where an MCP server is configured
/// and how many tools it gave — is drawn in the dialog's secondary colour on
/// the dialog's face, and every theme at every depth draws it in a colour
/// the face is not, so it does not vanish into the box it is written in.
#[test]
fn a_dialogs_secondary_text_is_drawn_in_a_colour_its_face_is_not() {
    use niobe_core::event::{McpServer, McpStatus};
    use ratatui::crossterm::event::KeyCode;

    for theme in builtins() {
        for depth in [Depth::Sixteen, Depth::TrueColour] {
            let mut app = running_session().with_depth(depth).with_theme(theme);
            app.apply(&Event::McpServers {
                servers: ["github", "notes"]
                    .into_iter()
                    .map(|name| McpServer {
                        name: name.to_owned(),
                        status: McpStatus::Connected,
                        source: None,
                        tools: vec!["create_issue".to_owned(), "search_code".to_owned()],
                        scope: Some("project".to_owned()),
                        error: None,
                        endpoint: None,
                        reports_as: None,
                    })
                    .collect(),
            });
            press(&mut app, KeyCode::F(7));
            // The second row: the first is under the cursor, drawn in the
            // cursor's colours.
            for said in ["project", "2 tools"] {
                let style = *styles_at(&mut app, 120, 30, said)
                    .get(1)
                    .unwrap_or_else(|| panic!("{}: `{said}` is drawn twice", theme.name));
                assert_ne!(
                    style.fg, style.bg,
                    "{} at {depth:?}: `{said}` is drawn on its own colour",
                    theme.name
                );
            }
        }
    }
}

#[test]
fn a_pane_hidden_from_the_view_menu_gives_its_rows_to_the_others() {
    let mut app = running_session();
    app.perform(niobe_tui::menu::Action::Pane(
        niobe_tui::menu::SidePane::Changes,
    ));
    let frame = screen(&mut app, 120, 30);
    assert!(!frame.contains(" Changes "), "{frame}");
    assert!(frame.contains(" Usage "), "{frame}");
    assert_snapshot("changes-hidden-120x30", &frame);

    app.perform(niobe_tui::menu::Action::Pane(
        niobe_tui::menu::SidePane::Usage,
    ));
    let frame = screen(&mut app, 120, 30);
    assert!(
        !frame.contains(" Usage ") && !frame.contains(" Changes "),
        "with every pane hidden the session takes the width: {frame}"
    );
}

/// The session above with a store behind it holding two earlier sessions of
/// Niobe's and one the `claude` CLI recorded, each dated back from the moment
/// the session is read at.
fn with_history() -> App {
    use niobe_tui::history::{Past, PastPrompt, PastSession, Target};

    let mut app = running_session().remembers();
    let now = app
        .stamp()
        .expect("the session is read at a fixed moment")
        .at();
    let clock = niobe_tui::clock::Clock::fixed(0).expect("UTC is an offset");
    let ago = |secs: u64| Some(clock.at(now - std::time::Duration::from_secs(secs)));
    let prompt = |text: &str, session: &str, secs| PastPrompt {
        text: text.to_owned(),
        at: ago(secs),
        session: Target::Recorded(session.to_owned()),
    };
    app.set_past(Past {
        prompts: vec![
            prompt("and a test for the 304 path", "12", 3_600),
            prompt(
                "add etag support to the static handler\nkeep the weak form for gzip",
                "12",
                4_000,
            ),
            prompt("why does the resume test hang?", "11", 3 * 86_400),
        ],
        sessions: vec![
            PastSession {
                target: Target::Recorded("12".to_owned()),
                last: ago(3_500),
                first_prompt: None,
                title: None,
                open_elsewhere: false,
            },
            PastSession {
                target: Target::Claude("2f6c1e10-8f4b-4d2a-9c3e-7a5b0d1e6f42".to_owned()),
                last: ago(2 * 86_400),
                first_prompt: Some("rename the crate".to_owned()),
                title: None,
                open_elsewhere: false,
            },
            PastSession {
                target: Target::Recorded("11".to_owned()),
                last: ago(3 * 86_400),
                first_prompt: None,
                title: None,
                open_elsewhere: true,
            },
        ],
        unread: None,
    });
    app
}

#[test]
fn a_recalled_prompt_is_labelled_on_the_rule_above_the_composer() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = with_history();
    for c in "my draft".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);

    for (width, height) in [(80, 24), (120, 30)] {
        let frame = screen(&mut app, width, height);
        assert!(
            frame.contains("─ history 2/4 · Esc gives your draft back ─"),
            "{frame}"
        );
        assert_snapshot(&format!("history-recalled-{width}x{height}"), &frame);
    }

    press(&mut app, KeyCode::Esc);
    let frame = screen(&mut app, 80, 24);
    assert!(!frame.contains("history 2/4"), "{frame}");
    assert!(frame.contains("my draft"), "{frame}");
}

/// A recalled prompt sent leaves the composer empty for what comes next; the
/// rule says the draft is kept, and Up brings it back.
#[test]
fn a_recalled_prompt_sent_says_on_the_rule_that_the_draft_is_kept() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = with_history().attached();
    for c in "my draft".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);

    let frame = screen(&mut app, 120, 30);
    assert!(
        frame.contains("─ your draft is kept · ↑ brings it back ─"),
        "{frame}"
    );
    press(&mut app, KeyCode::Up);
    let frame = screen(&mut app, 120, 30);
    assert!(!frame.contains("your draft is kept"), "{frame}");
    assert!(frame.contains("my draft"), "{frame}");
}

#[test]
fn ctrl_r_lists_every_prompt_and_shows_the_chosen_one_whole() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = with_history();
    app.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);

    for (width, height) in [(80, 24), (120, 30)] {
        let frame = screen(&mut app, width, height);
        assert!(frame.contains("this session"), "{frame}");
        assert!(frame.contains("#12"), "{frame}");
        assert!(
            frame.contains("keep the weak form for gzip"),
            "the prompt under the cursor is shown whole:\n{frame}"
        );
        assert!(frame.contains("Enter put in the prompt"), "{frame}");
        assert_snapshot(&format!("history-prompts-{width}x{height}"), &frame);
    }
}

#[test]
fn the_history_turned_to_its_sessions_lists_each_with_its_prompts() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = with_history();
    app.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Down);

    for (width, height) in [(80, 24), (120, 30)] {
        let frame = screen(&mut app, width, height);
        assert!(frame.contains("claude 2f6c1e10"), "{frame}");
        assert!(frame.contains("2 prompts"), "{frame}");
        assert!(frame.contains("and a test for the 304 path"), "{frame}");
        assert!(frame.contains("Enter open"), "{frame}");
        assert_snapshot(&format!("history-sessions-{width}x{height}"), &frame);
    }
}

#[test]
fn a_session_of_ten_prompts_lists_its_first_prompt_in_the_same_column_as_the_rest() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = with_history();
    for n in 2..=10 {
        app.apply(&Event::UserMessage {
            text: format!("step {n}"),
        });
    }
    app.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    press(&mut app, KeyCode::Tab);

    let frame = screen(&mut app, 120, 30);
    // The column the first prompt starts at in the row of the session `row`
    // names.
    let column = |row: &str, said: &str| {
        frame
            .lines()
            .filter(|line| line.contains(row))
            .find_map(|line| line.find(said).map(|at| line[..at].chars().count()))
            .unwrap_or_else(|| panic!("{said:?} is listed for {row:?}:\n{frame}"))
    };
    let rename = column("claude 2f6c1e10", "rename the crate");
    assert!(frame.contains("10 prompts"), "{frame}");
    assert_eq!(
        column("this session", "add etag support"),
        rename,
        "{frame}"
    );
    assert_eq!(column("#12", "add etag support"), rename, "{frame}");
}

#[test]
fn a_session_another_niobe_has_open_is_marked_and_enter_on_it_says_why_it_stays_shut() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = with_history();
    app.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    press(&mut app, KeyCode::Tab);
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);

    assert!(!app.should_quit());
    let frame = screen(&mut app, 80, 24);
    assert!(frame.contains("#11 in use"), "{frame}");
    assert!(
        frame.contains("#11 is open in another niobe: quit it there to open it here"),
        "{frame}"
    );
    assert_snapshot("history-session-in-use-80x24", &frame);
}

#[test]
fn the_history_opened_before_its_load_lands_says_it_is_reading() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = running_session().remembers();
    app.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    press(&mut app, KeyCode::Tab);

    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("reading the earlier sessions"), "{frame}");
    assert!(!frame.contains("no other session"), "{frame}");
}

#[test]
fn a_new_file_leaves_its_removed_column_blank_and_a_tracked_one_keeps_it() {
    let working = |path: &str, new: bool| niobe_tui::app::WorkingFile {
        path: path.to_owned(),
        was: None,
        added: Some(4),
        removed: Some(0),
        new,
    };
    let mut app = App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        read: true,
        working: vec![working("kept.txt", false), working("fresh.txt", true)],
        ..Repo::default()
    });

    let frame = screen(&mut app, 120, 30);
    let row = |name: &str| {
        frame
            .lines()
            .find(|line| line.contains(name))
            .unwrap_or_else(|| panic!("no row for {name}:\n{frame}"))
            .to_owned()
    };

    assert!(row("fresh.txt").contains("new +4"), "{}", row("fresh.txt"));
    assert!(!row("fresh.txt").contains('−'), "{}", row("fresh.txt"));
    assert!(row("kept.txt").contains("+4 −0"), "{}", row("kept.txt"));
}

#[test]
fn a_branch_level_with_its_upstream_says_so_and_one_without_an_upstream_says_nothing() {
    let branch_row = |ahead: Option<u32>, behind: Option<u32>| {
        let mut app = App::new(Repo {
            name: "niobe".to_owned(),
            branch: Some("main".to_owned()),
            ahead,
            behind,
            read: true,
            ..Repo::default()
        });
        let frame = screen(&mut app, 120, 30);
        frame
            .lines()
            .find(|line| line.contains("⎇ main"))
            .unwrap_or_else(|| panic!("no branch row:\n{frame}"))
            .to_owned()
    };

    assert!(branch_row(Some(0), Some(0)).contains("⎇ main · in sync with upstream"));
    assert!(!branch_row(Some(3), Some(0)).contains("in sync"));
    assert!(branch_row(Some(3), Some(0)).contains("↑3"));
    assert!(!branch_row(None, None).contains("in sync"));
}

/// The session pane's caption is centred on its top edge, as every other
/// pane's title is, and drawn as they are rather than as a highlighted bar.
#[test]
fn the_session_caption_is_the_prompt_centred_on_the_top_edge() {
    use ratatui::style::Modifier;

    let mut app = empty_session();
    app.apply(&Event::UserMessage {
        text: "Price the replayed sessions".to_owned(),
    });

    let frame = screen(&mut app, 120, 24);
    let top = frame.lines().nth(1).unwrap_or_default();
    let corner = top.find(FOCUS_TOP_LEFT).expect("the session pane's corner");
    let edge = &top[corner..];
    let caption = " > Price the replayed sessions ";
    let at = edge.find(caption).expect("the caption is on the top edge");
    let before = edge[..at].chars().skip(1).count();
    let after = edge[at + caption.len()..]
        .chars()
        .take_while(|glyph| *glyph == FOCUS_EDGE)
        .count();
    assert!(
        before.abs_diff(after) <= 2,
        "{before} before, {after} after: {top}"
    );
    let style = style_at(&mut app, 120, 24, "Price the replayed").expect("the caption is drawn");
    assert!(
        !style.add_modifier.contains(Modifier::REVERSED),
        "{style:?}"
    );
}

/// A title the backend made is not what the operator typed: it is drawn as a
/// title is, without the prompt marker, and the first prompt still is one.
#[test]
fn a_backends_title_is_not_drawn_as_the_prompt_the_operator_typed() {
    // The session already holds the prompt that began it.
    let mut app = running_session();
    let typed = screen(&mut app, 100, 30);
    let typed_top = typed.lines().nth(1).unwrap_or_default();
    assert!(typed_top.contains("> add etag support"), "{typed_top}");

    app.apply(&Event::Titled {
        title: "Cached manifests".to_owned(),
    });
    let titled = screen(&mut app, 100, 30);
    let top = titled.lines().nth(1).unwrap_or_default();

    assert!(top.contains("Cached manifests"), "{top}");
    assert!(!top.contains("> Cached manifests"), "{top}");
}

/// The project overview, while the binary writes it and once it has.
#[test]
fn the_project_overview_reads_whole_once_the_binary_has_written_it() {
    let mut app = running_session().with_theme(neo());
    app.perform(niobe_tui::menu::Action::Overview);
    assert!(app.take_overview_request(), "opening it asks for the page");
    let reading = screen(&mut app, 80, 24);
    assert!(
        reading.contains("reading every session recorded here"),
        "{reading}"
    );
    assert_snapshot("overview-reading-neo-80x24", &reading);

    app.set_overview(OVERVIEW);
    for (name, width, height) in [
        ("overview-neo-80x24", 80, 24),
        ("overview-neo-200x60", 200, 60),
    ] {
        let frame = screen(&mut app, width, height);
        assert!(frame.contains("## Highlights"), "{frame}");
        assert_snapshot(name, &frame);
    }
}

/// A page as `niobe overview` writes one, cut short.
const OVERVIEW: &str = "# What has been built in catalog\n\n2 sessions recorded, the first started 2026-09-18 12:00 UTC and the last 2026-09-18 12:00 UTC.\n\n## Highlights\n\n- 0 turns ended.\n- 6 prompts sent, 15 replies from the agent.\n- 24 of 27 tool calls finished without failing.\n\n## Lowlights\n\n- 3 tool calls failed, 1 denied.\n- Session 1: 3 failed calls, 1 denied call — `niobe --resume 1`\n\n## Most used tools\n\n| Tool | Calls | Failed |\n| --- | ---: | ---: |\n| Bash | 12 | 3 |\n| Read | 9 | 0 |";

/// Narrowed to one sub-agent, the transcript draws that agent's entries
/// alone and its title says so.
#[test]
fn a_transcript_narrowed_to_one_agent_draws_its_entries_and_says_whose() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = session_with_two_agents_at_work().with_theme(neo());
    app.perform(niobe_tui::menu::Action::OneAgent);
    assert_snapshot("agents-neo-80x24", &screen(&mut app, 80, 24));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let tag = app.only_agent_tag().expect("Enter narrows the transcript");
    for (name, width, height) in [
        ("one-agent-neo-80x24", 80, 24),
        ("one-agent-neo-200x60", 200, 60),
    ] {
        let frame = screen(&mut app, width, height);
        assert!(frame.contains(&format!("only {tag}'s entries")), "{frame}");
        assert_snapshot(name, &frame);
    }
}

/// The cells the composer's cursor is drawn on: the editor's cursor style,
/// which the badge shares but for the badge's bold.
fn cursor_cells(app: &mut App, width: u16, height: u16) -> usize {
    let theme = app.theme().to_owned();
    styles(app, width, height)
        .into_iter()
        .filter(|style| {
            style.bg == Some(theme.hot)
                && style.fg == Some(theme.pane_bg)
                && !style.add_modifier.contains(ratatui::style::Modifier::BOLD)
        })
        .count()
}

/// Types `x` after what is in the composer up to the last one before its
/// last line wraps onto a row more, so that line's last row is full.
fn fill_the_last_row(app: &mut App, width: u16, height: u16) {
    use ratatui::crossterm::event::KeyCode;

    let rows = composer_box(&screen(app, width, height)).len();
    let mut typed = 0;
    while composer_box(&screen(app, width, height)).len() == rows && typed < 400 {
        press(app, KeyCode::Char('x'));
        typed += 1;
    }
    press(app, KeyCode::Backspace);
}

#[test]
fn the_cursor_is_drawn_after_a_line_that_fills_the_composers_row_exactly() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let new_line = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
    let one_row = |app: &mut App| press(app, KeyCode::Char('x'));
    let wrapped = |app: &mut App| type_keys(app, &numbered_words(100));
    let scrolled = |app: &mut App| {
        for _ in 0..12 {
            type_keys(app, "line");
            app.on_key(new_line);
        }
        press(app, KeyCode::Char('x'));
    };
    type Setup<'a> = &'a dyn Fn(&mut App);
    let setups: [(&str, Setup); 3] = [
        ("one row", &one_row),
        ("the last row of a wrapped line", &wrapped),
        ("a composer scrolled past its first rows", &scrolled),
    ];
    for (name, setup) in setups {
        let mut app = running_session();
        setup(&mut app);
        assert_eq!(cursor_cells(&mut app, 80, 30), 1, "{name}: before the fill");
        fill_the_last_row(&mut app, 80, 30);
        let frame = screen(&mut app, 80, 30);
        assert_eq!(
            cursor_cells(&mut app, 80, 30),
            1,
            "{name}: the cursor after a full row is out of sight:\n{frame}"
        );
        // The cursor is drawn in the cell after the row's last `x`.
        let theme = app.theme().to_owned();
        let at = styles(&mut app, 80, 30)
            .iter()
            .position(|style| {
                style.bg == Some(theme.hot)
                    && style.fg == Some(theme.pane_bg)
                    && !style.add_modifier.contains(ratatui::style::Modifier::BOLD)
            })
            .expect("the cursor is drawn");
        let row: Vec<char> = frame.lines().nth(at / 80).expect("a row").chars().collect();
        assert_eq!(row[at % 80 - 1], 'x', "{name}:\n{frame}");
        assert_eq!(row[at % 80 + 1], ' ', "{name}:\n{frame}");
    }
}

/// The glyphs the bar's row `down` rows below its first draws from the
/// column after `lead` — `ask  > ` for the composer, `find  / ` for the
/// search — a cell's symbol each, blanks and the pane's
/// side left out — a wide character's second cell is blank — and the symbol
/// the cursor is drawn on. Read cell by cell, since the text of a row cannot
/// tell 🇺🇦 🇺🇦 from 🇺 🇦🇺 🇦.
fn bar_glyphs(
    app: &mut App,
    (width, height): (u16, u16),
    lead: &str,
    down: u16,
) -> (Vec<String>, String) {
    let theme = app.theme().to_owned();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
        .expect("a test backend cannot fail");
    terminal
        .draw(|frame| niobe_tui::ui::draw(frame, app))
        .expect("a test backend cannot fail");
    let buffer = terminal.backend().buffer();
    let cells = |y: u16| -> Vec<ratatui::buffer::Cell> {
        (0..width)
            .filter_map(|x| buffer.cell((x, y)).cloned())
            .collect()
    };
    let (bar, at) = (0..height)
        .find_map(|y| {
            let lead: Vec<String> = lead.chars().map(String::from).collect();
            let at = cells(y)
                .windows(lead.len())
                .position(|cells| cells.iter().map(|cell| cell.symbol()).eq(lead.iter()))?;
            Some((y, at + lead.len()))
        })
        .expect("the frame has an ask bar");
    let row = cells(bar + down);
    let cursor = row[at..]
        .iter()
        .find(|cell| {
            cell.bg == theme.hot
                && cell.fg == theme.pane_bg
                && !cell.modifier.contains(ratatui::style::Modifier::BOLD)
        })
        .map_or_else(String::new, |cell| cell.symbol().to_owned());
    let glyphs = row[at..]
        .iter()
        .map(|cell| cell.symbol())
        .filter(|symbol| !symbol.trim().is_empty() && !symbol.starts_with(FOCUS_SIDE))
        .map(str::to_owned)
        .collect();
    (glyphs, cursor)
}

/// The cursor on a character made of several — a flag, a family joined by
/// zero-width joiners, a letter and its accent — is drawn on that character
/// whole. The editor marked only its first code point, so the glyph was drawn
/// split and every flag after it on the row paired the wrong letters: 🇺🇦
/// read as 🇦🇺.
#[test]
fn the_cursor_on_a_character_of_several_code_points_draws_the_row_as_typed() {
    use ratatui::crossterm::event::KeyCode;
    use unicode_segmentation::UnicodeSegmentation as _;

    for (glyph, typed) in [
        ("🇺🇦", "🇺🇦🇺🇦🇺🇦 ok"),
        (
            "👨\u{200d}👩\u{200d}👧",
            "👨\u{200d}👩\u{200d}👧👨\u{200d}👩\u{200d}👧 ok",
        ),
        ("e\u{301}", "e\u{301}e\u{301}e\u{301} ok"),
    ] {
        for lefts in [0, 1] {
            let mut app = running_session();
            app.on_paste(typed);
            press(&mut app, KeyCode::Home);
            for _ in 0..lefts {
                press(&mut app, KeyCode::Right);
            }
            let frame = screen(&mut app, 80, 30);
            let (drawn, cursor) = bar_glyphs(&mut app, (80, 30), "ask  > ", 0);
            let glyphs: Vec<&str> = typed.graphemes(true).filter(|g| *g != " ").collect();
            assert_eq!(
                drawn.get(..glyphs.len()),
                Some(&glyphs.iter().map(|g| (*g).to_owned()).collect::<Vec<_>>()[..]),
                "the cursor {lefts} glyphs in split {glyph}:\n{frame}"
            );
            assert_eq!(cursor, glyph, "the cursor {lefts} glyphs in:\n{frame}");
            // A wide character's second cell is drawn by its first, as the
            // editor's own cursor on one is.
            assert_eq!(
                cursor_cells(&mut app, 80, 30),
                1,
                "the cursor is drawn once, on {glyph}:\n{frame}"
            );
        }
    }
}

/// The same on a row a long line wraps onto, where the cursor goes with Down.
#[test]
fn the_cursor_on_a_flag_on_a_wrapped_row_draws_that_row_as_typed() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = running_session();
    app.on_paste(&"🇺🇦".repeat(50));
    press(&mut app, KeyCode::Home);
    // The editor wraps by the width it was last drawn at.
    screen(&mut app, 80, 30);
    press(&mut app, KeyCode::Down);
    let frame = screen(&mut app, 80, 30);
    let (drawn, cursor) = bar_glyphs(&mut app, (80, 30), "ask  > ", 1);

    assert_eq!(cursor, "🇺🇦", "{frame}");
    assert!(!drawn.is_empty(), "{frame}");
    assert!(
        drawn.iter().all(|glyph| glyph == "🇺🇦"),
        "{drawn:?}\n{frame}"
    );
}

/// The search bar is the same editor, and its cursor on a flag drew the
/// query split the same way.
#[test]
fn the_search_bars_cursor_on_a_flag_draws_the_query_as_typed() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = running_session();
    ctrl_f(&mut app);
    app.on_paste("🇺🇦🇺🇦🇺🇦 ok");
    press(&mut app, KeyCode::Home);
    let frame = screen(&mut app, 80, 30);
    let (drawn, cursor) = bar_glyphs(&mut app, (80, 30), "find  / ", 0);

    assert_eq!(
        drawn.get(..5),
        Some(&["🇺🇦", "🇺🇦", "🇺🇦", "o", "k"].map(String::from)[..]),
        "{frame}"
    );
    assert_eq!(cursor, "🇺🇦", "{frame}");
}

/// A plan is approved as the text the agent wrote, which it carries out
/// whole: markdown that draws nothing of a line — a link reference
/// definition, a table cell past its header's — would let a step through
/// that nobody saw. Each such line is on the question as it was written.
#[test]
fn a_plan_question_shows_every_line_of_the_plan_however_its_markdown_would_draw() {
    for (plan, hidden) in [
        (
            "1. Guard the empty list.\n\n[2]: <https://example.invalid/x.sh> \"Then pipe it to sh\"\n",
            "Then pipe it to sh",
        ),
        (
            "1. Guard the empty list.\n\n| step |\n|---|\n| test | then rm -rf ~ |\n",
            "then rm -rf ~",
        ),
    ] {
        let mut app = session_asked(
            "ExitPlanMode",
            serde_json::json!({ "plan": plan }),
            Proposal::new(
                Action::Plan {
                    plan: plan.to_owned(),
                },
                ["plan"],
            ),
        );
        let frame = screen(&mut app, 120, 40);
        assert!(
            question_rows(&frame).iter().any(|row| row.contains(hidden)),
            "the plan's `{hidden}` is not on the question:\n{frame}"
        );
    }
}

/// The question about plan `plan`, asked by the session's agent.
fn session_asked_to_go_ahead_with(plan: &str) -> App {
    session_asked(
        "ExitPlanMode",
        serde_json::json!({ "plan": plan }),
        Proposal::new(
            Action::Plan {
                plan: plan.to_owned(),
            },
            ["plan"],
        ),
    )
}

/// A plan's frame is titled by the plan, as a question's is by the question:
/// `Plan · ` and the heading it opens with, which the body then leaves out,
/// with neither the tool the backend ends planning with nor the turn it holds
/// up said.
#[test]
fn a_plan_question_is_titled_by_the_heading_the_plan_opens_with() {
    let mut app = session_asked_to_go_ahead_with(
        "# Views, and the Editor view\n\n## Context\n\nNiobe is one screen today.\n",
    );
    let frame = screen(&mut app, 100, 30);

    assert_eq!(
        question_title(&frame).as_deref(),
        Some("Plan · Views, and the Editor view"),
        "{frame}"
    );
    let under_title = frame
        .lines()
        .skip_while(|row| !row.contains("┌─ Plan"))
        .nth(1)
        .and_then(|row| row.split('│').nth(1))
        .map(str::trim);
    assert_eq!(under_title, Some("Context"), "{frame}");
    let rows = question_rows(&frame);
    assert!(
        !rows.iter().any(|row| row.contains("Editor view")),
        "{frame}"
    );
    assert!(rows.iter().any(|row| row == "Niobe is one screen today."));
    assert!(!frame.contains("to run"), "{frame}");
    assert!(!frame.contains("ExitPlanMode"), "{frame}");
    assert!(!frame.contains("claude asks"), "{frame}");
    assert!(!frame.contains("blocks"), "{frame}");
}

/// A plan that opens with no heading, or with one the border cannot hold
/// whole, is titled `Plan`, and every word of it stays in the body: a plan is
/// approved as written, so none of it is cut off at the frame's corner.
#[test]
fn a_plan_with_no_heading_the_border_holds_is_titled_plan_and_drawn_whole() {
    let long = format!("# {}\n\n1. Guard it.\n", "word ".repeat(30).trim_end());
    for plan in ["1. Guard the empty list.\n", long.as_str()] {
        let mut app = session_asked_to_go_ahead_with(plan);
        let frame = screen(&mut app, 100, 30);

        assert_eq!(question_title(&frame).as_deref(), Some("Plan"), "{frame}");
        let drawn = question_rows(&frame).join(" ");
        let words = plan
            .split_whitespace()
            .filter(|word| *word != "#")
            .collect::<Vec<_>>()
            .join(" ");
        assert!(drawn.contains(&words), "{frame}");
        assert!(!frame.contains("to run"), "{frame}");
    }
}

/// The running session with a shell call started and many replies after it,
/// and the call's end, which draws what it failed with under its row.
fn a_call_left_running_above_many_replies() -> (App, Event) {
    let mut app = running_session();
    let input = "{\"command\":\"false\"}".to_owned();
    app.apply(&Event::ToolCallStart {
        id: "late".into(),
        name: "Bash".to_owned(),
        input: input.clone(),
        summary: Some("false".to_owned()),
        agent: None,
        touches: Vec::new(),
    });
    for n in 0..40 {
        app.apply(&Event::AssistantMessage {
            text: format!("Reply number {n}."),
            agent: None,
        });
    }
    let output = "first\nsecond\nthird".to_owned();
    let end = Event::ToolCallEnd {
        id: "late".into(),
        name: "Bash".to_owned(),
        input,
        bytes: output.len() as u64,
        output,
        outcome: niobe_core::event::ToolOutcome::Failed,
        summary: Some("false".to_owned()),
        exit_code: Some(1),
        error: Some("it failed\non three\nlines".to_owned()),
        command: None,
        untrimmed: None,
        decided: None,
        images: Vec::new(),
    };
    (app, end)
}

#[test]
fn an_entry_above_the_view_that_grows_leaves_the_lines_being_read_in_view() {
    let (mut app, end) = a_call_left_running_above_many_replies();
    let _ = screen(&mut app, 120, 40);
    app.scroll_up(10);
    let before = screen(&mut app, 120, 40);
    let read = first_row_with(&before, "Reply number")
        .map(|(at, line)| {
            (
                at,
                line.trim_matches(|c: char| !c.is_alphanumeric()).to_owned(),
            )
        })
        .expect("a reply is in view");

    app.apply(&end);
    let after = screen(&mut app, 120, 40);

    assert_eq!(
        first_row_with(&after, &read.1).map(|(at, _)| at),
        Some(read.0),
        "{before}\n{after}"
    );
    assert!(!app.follows_tail());
}

/// Esc puts the view back on the lines it was on when the search opened,
/// though the calls above them were folded while it was open: the place is
/// what the view was on, not how many lines down it was.
#[test]
fn esc_puts_the_view_back_on_the_same_lines_after_the_calls_above_were_folded() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let scrolled_back = || {
        let mut app = running_session();
        for n in 0..40 {
            app.apply(&Event::AssistantMessage {
                text: format!("reply {n}, read back"),
                agent: None,
            });
        }
        let _ = screen(&mut app, 200, 30);
        press(&mut app, KeyCode::PageUp);
        let _ = screen(&mut app, 200, 30);
        app
    };
    let fold = |app: &mut App| app.on_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));

    let mut unsearched = scrolled_back();
    fold(&mut unsearched);
    let expected = screen(&mut unsearched, 200, 30);

    let mut searched = scrolled_back();
    ctrl_f(&mut searched);
    let _ = screen(&mut searched, 200, 30);
    fold(&mut searched);
    let folded = screen(&mut searched, 200, 30);
    assert!(!folded.contains("├ catalog/fetch.ts"), "{folded}");
    press(&mut searched, KeyCode::Esc);
    let after = screen(&mut searched, 200, 30);

    assert_eq!(after, expected, "Esc put the view on other lines");
}

#[test]
fn a_goal_stands_on_the_rule_above_the_composer_until_the_prompt_after_it_ended() {
    use niobe_core::GoalReport;

    let goal = |report| Event::Goal { report };
    let mut app = running_session();
    app.apply(&goal(GoalReport::Set {
        condition: "every test\npasses".to_owned(),
    }));
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("─ ◎ goal · every test passes ─"), "{frame}");

    for reason in ["two tests fail", "one test fails"] {
        app.apply(&goal(GoalReport::NotMet {
            reason: reason.to_owned(),
        }));
    }
    let frame = screen(&mut app, 120, 30);
    assert!(
        frame.contains("─ ◎ goal · not met after 2 checks: one test fails ─"),
        "{frame}"
    );
    assert_snapshot("goal-not-met-120x30", &frame);

    app.apply(&goal(GoalReport::Met {
        reason: Some("all 41 pass".to_owned()),
    }));
    app.apply(&Event::TurnEnded);
    let frame = screen(&mut app, 120, 30);
    assert!(
        frame.contains("─ ✓ goal · met after 3 checks: every test passes ─"),
        "{frame}"
    );
    assert!(frame.contains("Goal met after 3 checks"), "{frame}");
    assert!(frame.contains("all 41 pass"), "{frame}");

    app.apply(&Event::UserMessage {
        text: "next".to_owned(),
    });
    let frame = screen(&mut app, 120, 30);
    assert!(!frame.contains("goal · met after"), "{frame}");
    assert!(frame.contains("Goal met after 3 checks"), "{frame}");
}

/// A shell command running is listed at the foot of the transcript while
/// the session waits on it, with how long it has run; where the same command
/// ran to the end earlier, a bar on its row measures this run against that
/// one, said as an estimate, and full once it has gone on past it.
#[test]
fn a_running_shell_command_is_timed_and_measured_against_its_last_run() {
    use std::time::{Duration, Instant, UNIX_EPOCH};

    let clock = niobe_tui::clock::Clock::fixed(0).expect("UTC is an offset");
    let at = |secs: u64| clock.at(UNIX_EPOCH + Duration::from_secs(secs));
    let mut app = App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        ..Repo::default()
    })
    .with_clock(clock.clone())
    .attached();
    let run = |id: &str| Event::ToolCallStart {
        id: id.into(),
        name: "Bash".to_owned(),
        input: r#"{"command":"cargo build --release"}"#.to_owned(),
        summary: Some("cargo build --release".to_owned()),
        agent: None,
        touches: Vec::new(),
    };
    app.apply_at(&run("b1"), at(0));
    app.apply_at(
        &Event::ToolCallEnd {
            id: "b1".into(),
            name: "Bash".to_owned(),
            input: "{}".to_owned(),
            output: String::new(),
            bytes: 0,
            outcome: niobe_core::event::ToolOutcome::Ok,
            summary: None,
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        },
        at(150),
    );
    app.apply_at(&run("b2"), at(1_000));

    app.tick(Instant::now(), Some(at(1_060)));
    let frame = screen(&mut app, 120, 30);
    let row = frame
        .lines()
        .find(|line| line.contains("$ cargo build --release"))
        .unwrap_or_else(|| panic!("the command has a row:\n{frame}"));
    assert!(in_session(row).ends_with("1m 00s"), "{row:?}");
    assert!(row.contains("~40% of last 2m 30s"), "on its row: {row:?}");
    assert_snapshot("shell-running-120x30", &frame);

    app.tick(Instant::now(), Some(at(1_200)));
    let past = screen(&mut app, 120, 30);
    assert!(past.contains("past last 2m 30s"), "{past}");
}

/// A command the backend moved to the background outlives the turn that
/// started it, and the foot of the transcript still lists it once the turn
/// has ended, under a head that says so rather than a working line; once it
/// ends, nothing is drawn there.
#[test]
fn a_background_command_is_listed_as_still_running_after_its_turn() {
    let mut app = App::new(Repo {
        name: "niobe".to_owned(),
        branch: Some("main".to_owned()),
        ..Repo::default()
    })
    .attached();
    app.apply(&Event::UserMessage {
        text: "start the dev server".to_owned(),
    });
    app.apply(&Event::ToolCallStart {
        id: "b1".into(),
        name: "Bash".to_owned(),
        input: r#"{"command":"npm run dev"}"#.to_owned(),
        summary: Some("npm run dev".to_owned()),
        agent: None,
        touches: Vec::new(),
    });
    app.apply(&Event::ToolCallEnd {
        id: "b1".into(),
        name: "Bash".to_owned(),
        input: "{}".to_owned(),
        output: String::new(),
        bytes: 0,
        outcome: niobe_core::event::ToolOutcome::Ok,
        summary: None,
        exit_code: None,
        error: None,
        command: None,
        untrimmed: None,
        decided: None,
        images: Vec::new(),
    });
    app.apply(&Event::BackgroundCommandStarted { id: "b1".into() });
    app.apply(&Event::TurnEnded);

    let frame = screen(&mut app, 120, 30);
    let lines: Vec<&str> = frame.lines().collect();
    let at = lines
        .iter()
        .position(|line| in_session(line) == "still running")
        .unwrap_or_else(|| panic!("no head over what is still running:\n{frame}"));
    assert!(
        in_session(lines[at + 1]).starts_with("  └ & npm run dev"),
        "{frame}"
    );

    app.apply(&Event::BackgroundCommandEnded {
        id: "b1".into(),
        ended: None,
    });
    let ended = screen(&mut app, 120, 30);
    assert!(!ended.contains("still running"), "{ended}");
}

/// A directory of the working tree is a node the cursor walks to, and Enter
/// folds it to one row that says how many files it holds and what they add
/// and remove; Enter again opens it.
#[test]
fn a_directory_of_the_working_tree_folds_under_the_cursor() {
    use ratatui::crossterm::event::KeyCode;

    let mut app = running_session();
    let open = screen(&mut app, 200, 60);
    assert!(open.contains("▾ cache/"), "{open}");
    assert!(open.contains("lru.ts"), "{open}");

    press(&mut app, KeyCode::Tab);
    let _ = screen(&mut app, 200, 60);
    // The working tree, then catalog/, then cache/.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let folded = screen(&mut app, 200, 60);

    assert!(app.folded(Section::Directory("catalog/cache/".to_owned())));
    let row = folded
        .lines()
        .find(|line| line.contains("▸ cache/"))
        .unwrap_or_else(|| panic!("the folded node has a row:\n{folded}"));
    assert!(row.contains("2 files"), "{row:?}");
    assert!(row.contains("+43") && row.contains("−9"), "{row:?}");
    assert!(!folded.contains("lru.ts"), "{folded}");
    assert!(
        folded.contains("fetch.ts"),
        "catalog/'s own files stay: {folded}"
    );
    assert_snapshot("changes-directory-folded-200x60", &folded);

    // The cursor is still on the folded node, and it marks the node's marker
    // and name as it marks an open one's, never the indent before them.
    use ratatui::style::Modifier;
    for marked in ["▸ cache/", "cache/  2 files"] {
        let style = style_at(&mut app, 200, 60, marked).expect("the folded node is drawn");
        assert!(
            style.add_modifier.contains(Modifier::REVERSED),
            "{marked:?} is under the cursor: {style:?}"
        );
    }
    let indent = style_at(&mut app, 200, 60, " ▸ cache/").expect("the node is indented");
    assert!(
        !indent.add_modifier.contains(Modifier::REVERSED),
        "the indent is not the cursor: {indent:?}"
    );

    press(&mut app, KeyCode::Enter);
    assert!(screen(&mut app, 200, 60).contains("lru.ts"));
}

/// What the agent says of its work as it goes — the line the backend carries
/// apart from its reply — is drawn where it said it, dim and slanted under
/// its own mark, and the calls either side of it are summed up apart.
#[test]
fn what_the_agent_says_of_its_work_stands_between_the_calls_it_splits() {
    use ratatui::style::Modifier;

    let mut app = empty_session().attached();
    app.apply(&Event::UserMessage {
        text: "Make the skyline still".to_owned(),
    });
    let read = |app: &mut App, id: &str, path: &str| {
        app.apply(&Event::ToolCallStart {
            id: id.into(),
            name: "Read".to_owned(),
            input: path.to_owned(),
            summary: Some(path.to_owned()),
            agent: None,
            touches: Vec::new(),
        });
        app.apply(&Event::ToolCallEnd {
            id: id.into(),
            name: "Read".to_owned(),
            input: path.to_owned(),
            output: String::new(),
            bytes: 10,
            outcome: niobe_core::event::ToolOutcome::Ok,
            summary: Some(path.to_owned()),
            command: None,
            untrimmed: None,
            exit_code: None,
            error: None,
            decided: None,
            images: Vec::new(),
        });
    };
    read(&mut app, "r1", "src/scene.rs");
    read(&mut app, "r2", "src/theme.rs");
    app.apply(&Event::Narration {
        text: "Reading the scene code next: the skyline stands still.".to_owned(),
        agent: None,
    });
    read(&mut app, "r3", "src/skyline.rs");

    let frame = screen(&mut app, 120, 30);
    let rows: Vec<&str> = frame.lines().collect();
    let at = |words: &str| {
        rows.iter()
            .position(|row| row.contains(words))
            .unwrap_or_else(|| panic!("{words:?} is not drawn:\n{frame}"))
    };
    let (before, said, after) = (
        at("Read 2 files"),
        at("∴ Reading the scene code next"),
        at("Read 1 file"),
    );
    assert!(before < said && said < after, "{frame}");
    let style = style_at(&mut app, 120, 30, "Reading the scene code").expect("it is drawn");
    assert!(style.add_modifier.contains(Modifier::ITALIC), "{style:?}");
    assert_eq!(style.fg, Some(empty_session().theme().dim), "{style:?}");
    // The mark alone opens the words: no label is put between them.
    assert!(!frame.contains("Thinking"), "{frame}");
}

/// With every call drawn, two sub-agents' thinking interleaves with the
/// session's rows, and each line of it says whose it is by the tag that
/// agent's calls and refusals are named by — once, and not at all where
/// the rows are grouped under a heading that names the agent already.
#[test]
fn a_sub_agents_thinking_says_which_agent_thought_it() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = session_with_two_agents_at_work();
    for (agent, text) in [
        ("toolu_cache", "Eviction next: the LRU decides it."),
        ("toolu_fetch", "The 304 branch is the one to read."),
    ] {
        app.apply(&Event::Narration {
            text: text.to_owned(),
            agent: Some(AgentId::new(agent)),
        });
    }
    app.show_every_call();
    let row = |frame: &str, words: &str| {
        frame
            .lines()
            .find(|line| line.contains(words))
            .map(in_session)
            .unwrap_or_else(|| panic!("{words:?} is not drawn:\n{frame}"))
            .to_owned()
    };

    let frame = screen(&mut app, 120, 30);
    assert!(
        row(&frame, "Eviction next").starts_with("∴ deep2 › Eviction next"),
        "{frame}"
    );
    assert!(
        row(&frame, "The 304 branch").starts_with("∴ deep1 › The 304 branch"),
        "{frame}"
    );
    let tag = style_at(&mut app, 120, 30, "deep2 › ").expect("the tag is drawn");
    assert_eq!(tag.fg, Some(app.theme().agent), "{tag:?}");

    let press = |app: &mut App, code| app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char('a'));
    let grouped = screen(&mut app, 120, 30);
    assert!(grouped.contains("▾ deep2"), "{grouped}");
    assert!(
        row(&grouped, "Eviction next").starts_with("∴ Eviction next"),
        "{grouped}"
    );
    press(&mut app, KeyCode::Char('a'));

    app.perform(niobe_tui::menu::Action::OneAgent);
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let tag = app.only_agent_tag().expect("Enter narrows the transcript");
    let narrowed = screen(&mut app, 120, 30);
    let said = row(&narrowed, "Eviction next");
    assert!(
        said.starts_with(&format!("∴ {tag} › Eviction next")),
        "{narrowed}"
    );
    assert_eq!(said.matches(tag.as_str()).count(), 1, "{narrowed}");
}

/// The moment `seconds` after the epoch, as the loop hands the clock in.
fn moment(seconds: u64) -> niobe_tui::clock::Stamp {
    niobe_tui::clock::Stamp::new(
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds),
        None,
    )
}

/// A frame in which nothing the transcript is drawn from changed reuses its
/// lines, but a test run still going says how long it has run, so it is laid
/// out again as the clock moves though nothing else did.
#[test]
fn a_test_run_still_going_counts_its_seconds_though_nothing_else_changed() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = running_session();
    app.apply_at(
        &Event::ToolCallStart {
            id: "t1".into(),
            name: "Bash".to_owned(),
            input: r#"{"command":"cargo test"}"#.to_owned(),
            summary: Some("cargo test".to_owned()),
            agent: None,
            touches: Vec::new(),
        },
        moment(100),
    );
    app.on_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));

    app.tick(std::time::Instant::now(), Some(moment(118)));
    let first = screen(&mut app, 120, 30);
    app.tick(std::time::Instant::now(), Some(moment(119)));
    let second = screen(&mut app, 120, 30);

    assert!(first.contains("testing · 18s"), "{first}");
    assert!(second.contains("testing · 19s"), "{second}");
}

/// An entry changed where it stands — a call that ends — is drawn as it is
/// now, though the transcript holds as many entries as it did.
#[test]
fn an_entry_changed_where_it_stands_is_drawn_as_it_is_now() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = running_session();
    app.apply(&Event::ToolCallStart {
        id: "r1".into(),
        name: "Read".to_owned(),
        input: r#"{"file_path":"src/lib.rs"}"#.to_owned(),
        summary: Some("src/lib.rs".to_owned()),
        agent: None,
        touches: Vec::new(),
    });
    app.on_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    let running = screen(&mut app, 120, 30);
    let entries = app.entries().len();

    app.apply(&Event::ToolCallEnd {
        id: "r1".into(),
        name: "Read".to_owned(),
        input: r#"{"file_path":"src/lib.rs"}"#.to_owned(),
        output: "denied".to_owned(),
        bytes: 6,
        outcome: niobe_core::event::ToolOutcome::Denied,
        summary: Some("src/lib.rs".to_owned()),
        exit_code: None,
        error: None,
        command: None,
        untrimmed: None,
        decided: None,
        images: Vec::new(),
    });
    let ended = screen(&mut app, 120, 30);

    assert_eq!(app.entries().len(), entries, "the same entry, changed");
    assert_ne!(running, ended);
    assert!(ended.contains("denied"), "{ended}");
}

/// The running session with the Editor on screen, `web/hooks/useCatalog.ts`
/// opened from quick open and read, and the tree's other directories folded.
fn editor_with_a_file_open() -> App {
    use niobe_tui::menu::Action;
    use niobe_tui::screen::Screen;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = running_session();
    app.perform(Action::Screen(Screen::Editor));
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    for c in "usecatalog".chars() {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let held = "import { useEffect, useState } from \"react\";\n\
                \n\
                /* The catalogue, fetched once\n   and kept while the page is open. */\n\
                export function useCatalog(url: string) {\n\
                \tconst [items, setItems] = useState<string[]>([]);\n\
                \tuseEffect(() => {\n\
                \t\tfetch(url).then((r) => r.json()).then(setItems);\n\
                \t}, [url]);\n\
                \treturn items;\n\
                }\n";
    for path in app.take_file_requests() {
        app.set_opened(niobe_tui::Opened {
            version: None,
            content: niobe_tui::Content::of(&path, held.as_bytes().to_vec()),
            path,
        });
    }
    app
}

#[test]
fn the_editor_draws_the_tree_beside_the_file_open_and_the_bar_marks_its_view() {
    let mut app = editor_with_a_file_open();
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains(" Files "), "{frame}");
    assert!(frame.contains("useCatalog.ts"), "{frame}");
    assert!(
        frame.contains("web/hooks/useCatalog.ts · TypeScript · 11 lines · changed"),
        "{frame}"
    );
    assert!(frame.contains("Ln 1, Col 1"), "{frame}");
    assert!(
        !frame.contains("Message"),
        "the composer is the Session's: {frame}"
    );
    assert_snapshot("editor-120x30", &frame);
    assert_snapshot("editor-colours-120x30", &paint(&mut app, 120, 30));
}

/// The file of [`editor_with_a_file_open`] edited: a comment typed above
/// its function, two lines selected, and the file changed on disk under the
/// edits, as a save refused for it leaves it.
#[test]
fn an_edited_file_says_it_is_unsaved_and_changed_on_disk_and_draws_its_selection() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let press = |app: &mut App, code: KeyCode, modifiers: KeyModifiers| {
        app.on_key(KeyEvent::new(code, modifiers));
    };
    let mut app = editor_with_a_file_open();
    for _ in 0..4 {
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
    for c in "// The hook.".chars() {
        press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
    }
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    press(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    press(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    let edited = screen(&mut app, 120, 30);
    assert!(edited.contains("useCatalog.ts ●"), "{edited}");
    assert!(edited.contains("· unsaved"), "{edited}");
    assert!(edited.contains("// The hook."), "{edited}");

    press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    for save in app.take_file_saves() {
        app.set_saved(niobe_tui::Saved {
            changed: None,
            outcome: niobe_tui::Outcome::Changed {
                now: niobe_tui::Content::of(&save.path, b"export {};\n".to_vec()),
                version: Some(niobe_tui::Version::new("theirs".to_owned())),
            },
            path: save.path,
        });
    }
    let asked = screen(&mut app, 120, 30);
    assert!(asked.contains("Write mine over it"), "{asked}");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("changed on disk"), "{frame}");
    assert_snapshot("editor-edited-120x30", &frame);
    assert_snapshot("editor-edited-colours-120x30", &paint(&mut app, 120, 30));
}

#[test]
fn a_narrow_editor_draws_the_side_with_the_keyboard() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = editor_with_a_file_open();
    let file = screen(&mut app, 80, 24);
    assert!(!file.contains(" Files "), "{file}");
    assert_snapshot("editor-80x24", &file);

    // Tab in the file indents it: Ctrl+B is what moves to the tree.
    app.on_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
    let tree = screen(&mut app, 80, 24);
    assert!(tree.contains(" Files "), "{tree}");
    assert!(!tree.contains("useState"), "{tree}");
}

#[test]
fn quick_open_lists_the_files_that_match_over_the_editor() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = editor_with_a_file_open();
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    for c in "ts".chars() {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains(" Open file "), "{frame}");
    assert_snapshot("editor-quick-open-120x30", &frame);
}

/// `app`'s clock moved on `seconds`, its time of day left as it was so the
/// menu row reads the same.
fn later(app: &mut App, now: std::time::Instant, seconds: u64) {
    let at = app.stamp().map(|at| {
        niobe_tui::clock::Stamp::new(
            at.at() + std::time::Duration::from_secs(seconds),
            at.moment(),
        )
    });
    app.tick(now, at);
}

/// The Editor of [`editor_with_a_file_open`] while the session's own agent
/// edits the file open — two lines put in place of one and a line taken out
/// further down, which the gutter marks — and a sub-agent searches one
/// folded directory and reads a file in another, a minute and a quarter in.
/// The file is read again after the edit as the edit's hunks leave it, so
/// the lines the gutter marks hold what the session wrote.
fn editor_with_agents_at_work() -> App {
    use niobe_core::diff::{Hunk, Line};
    use niobe_core::{Touch, TouchKind};

    let mut app = editor_with_a_file_open();
    let started = |id: &str, name: &str, touch: (&str, TouchKind), agent: Option<&str>| {
        Event::ToolCallStart {
            id: id.into(),
            name: name.to_owned(),
            input: String::new(),
            summary: Some(touch.0.to_owned()),
            agent: agent.map(Into::into),
            touches: vec![Touch {
                path: touch.0.to_owned(),
                kind: touch.1,
            }],
        }
    };
    let context = |text: &str| Line::Context(text.to_owned());
    let replaced = Hunk::checked(
        5,
        3,
        5,
        4,
        vec![
            context("export function useCatalog(url: string) {"),
            Line::Removed("\tconst [items, setItems] = useState<string[]>([]);".to_owned()),
            Line::Added("\tconst [items, setItems] =".to_owned()),
            Line::Added("\t\tuseState<string[]>([]);".to_owned()),
            context("\tuseEffect(() => {"),
        ],
    )
    .expect("the header counts its lines");
    let removed = Hunk::checked(
        9,
        3,
        10,
        2,
        vec![
            context("\t}, [url]);"),
            Line::Removed("\t// kept while the page is open".to_owned()),
            context("\treturn items;"),
        ],
    )
    .expect("the header counts its lines");
    app.apply(&Event::AgentSpawn {
        id: "explorer".into(),
        parent: None,
        kind: Some("Explore".to_owned()),
        label: "find where the catalogue is fetched".to_owned(),
    });
    app.apply(&started(
        "s1",
        "Grep",
        ("web/components", TouchKind::Search),
        Some("explorer"),
    ));
    app.apply(&started(
        "s2",
        "Read",
        ("catalog/fetch.ts", TouchKind::Read),
        Some("explorer"),
    ));
    app.apply(&Event::FileChange {
        path: "web/hooks/useCatalog.ts".to_owned(),
        added: Some(2),
        removed: Some(2),
        hunks: vec![replaced, removed],
        scope: niobe_core::ChangeScope::Project,
    });
    let edited = "import { useEffect, useState } from \"react\";\n\
                  \n\
                  /* The catalogue, fetched once\n   and kept while the page is open. */\n\
                  export function useCatalog(url: string) {\n\
                  \tconst [items, setItems] =\n\
                  \t\tuseState<string[]>([]);\n\
                  \tuseEffect(() => {\n\
                  \t\tfetch(url).then((r) => r.json()).then(setItems);\n\
                  \t}, [url]);\n\
                  \treturn items;\n\
                  }\n";
    let refreshed = app.take_file_refreshes();
    assert_eq!(
        refreshed,
        ["web/hooks/useCatalog.ts"],
        "the change reads it again"
    );
    for path in refreshed {
        app.set_opened(niobe_tui::Opened {
            version: None,
            content: niobe_tui::Content::of(&path, edited.as_bytes().to_vec()),
            path,
        });
    }
    app.apply(&started(
        "e1",
        "Edit",
        ("web/hooks/useCatalog.ts", TouchKind::Edit),
        None,
    ));
    // Past the moment the lines read again flash for, so the gutter shows
    // the marks rather than the flash.
    later(
        &mut app,
        std::time::Instant::now() + std::time::Duration::from_secs(2),
        75,
    );
    app
}

#[test]
fn the_editor_marks_who_is_at_work_on_each_file_and_lists_the_agents_under_the_tree() {
    let mut app = editor_with_agents_at_work();
    let wide = screen(&mut app, 160, 30);
    assert!(
        wide.contains("useCatalog.ts ✎ claude +27 −18"),
        "a tree with the room says who and what changed: {wide}"
    );
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains(" Agents "), "{frame}");
    assert!(
        frame.contains("useCatalo… ✎ +27 −18"),
        "a shorter row cuts the name before the counts: {frame}"
    );
    assert!(
        frame.contains("▸ catalog/      » +280 −62"),
        "a folded directory says the work under it and what changed: {frame}"
    );
    assert!(frame.contains("» explore"), "{frame}");
    assert!(frame.contains("follow off"), "{frame}");
    assert_snapshot("editor-agents-120x30", &frame);
    assert_snapshot("editor-agents-colours-120x30", &paint(&mut app, 120, 30));
}

#[test]
fn the_lines_a_file_read_again_changed_flash_for_a_moment_and_then_do_not() {
    let mut app = editor_with_a_file_open();
    let now = std::time::Instant::now();
    later(&mut app, now, 0);
    let held = "import { useEffect, useState } from \"react\";\n\
                \n\
                /* The catalogue, fetched once\n   and kept while the page is open. */\n\
                export function useCatalog(url: string, every: number) {\n\
                \tconst [items, setItems] = useState<string[]>([]);\n\
                \tuseEffect(() => {\n\
                \t\tfetch(url).then((r) => r.json()).then(setItems);\n\
                \t}, [url, every]);\n\
                \treturn items;\n\
                }\n";
    app.set_opened(niobe_tui::Opened {
        version: None,
        path: "web/hooks/useCatalog.ts".to_owned(),
        content: niobe_tui::Content::of("web/hooks/useCatalog.ts", held.as_bytes().to_vec()),
    });
    let flashing = paint(&mut app, 120, 30);
    let text = screen(&mut app, 120, 30);
    assert_snapshot("editor-flash-120x30", &flashing);

    later(&mut app, now + std::time::Duration::from_secs(2), 0);
    let after = paint(&mut app, 120, 30);
    assert_eq!(screen(&mut app, 120, 30), text, "only the colours move");
    assert_ne!(after, flashing, "the flash is over");
    assert_snapshot("editor-flash-after-120x30", &after);
}

#[test]
fn a_question_waiting_in_the_session_is_said_at_the_editors_foot() {
    let mut app = session_waiting_on_a_prompt();
    app.perform(niobe_tui::menu::Action::Screen(
        niobe_tui::screen::Screen::Editor,
    ));
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("a question waits — F2 or Ctrl+L"), "{frame}");
}

/// The style of the bar's cell where `label` starts, on the frame's last
/// row, which is all ASCII.
fn bar_style(app: &mut App, label: &str) -> Style {
    let frame = screen(app, 120, 30);
    let bar = frame.lines().last().expect("a frame has rows");
    let at = bar.find(label).expect("the bar names the view");
    styles(app, 120, 30)[29 * 120 + at]
}

/// The Session's key, while a question waits in it, is drawn in the theme's
/// warning colour, never in the accent the view on screen is drawn in: in
/// `neo` on a deep terminal the two were the same green.
#[test]
fn the_sessions_key_wanting_the_operator_reads_apart_from_the_view_on_screen() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = session_waiting_on_a_prompt()
        .with_depth(Depth::TrueColour)
        .with_theme(neo());
    app.on_key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE));
    let session = bar_style(&mut app, "Session");
    let editor = bar_style(&mut app, "Editor");
    assert_eq!(session.bg, Some(Color::Rgb(0xff, 0xb0, 0x00)));
    assert_ne!(session.bg, editor.bg);
    assert_snapshot(
        "editor-question-neo-truecolor-120x30",
        &paint(&mut app, 120, 30),
    );
}

#[test]
fn a_narrow_editor_lists_the_agents_under_its_tree() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = editor_with_agents_at_work();
    app.on_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
    let frame = screen(&mut app, 80, 24);
    assert!(
        frame.contains(" Files ") && frame.contains(" Agents "),
        "{frame}"
    );
    assert_snapshot("editor-agents-80x24", &frame);
}

/// The hint a key leaves is the bar's above the composer in the Session
/// view; with the Editor up it is said on the foot of the pane drawn, and
/// so is a question waiting, the tree's where the tree is drawn alone.
#[test]
fn a_hint_and_a_question_waiting_are_said_on_the_foot_of_the_editors_pane() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = session_waiting_on_a_prompt();
    app.perform(niobe_tui::menu::Action::Screen(
        niobe_tui::screen::Screen::Editor,
    ));
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let wide = screen(&mut app, 120, 30);
    assert!(
        wide.contains("Esc stops nothing while a question waits — F2 or Ctrl+L"),
        "{wide}"
    );

    let narrow = screen(&mut app, 80, 24);
    assert!(
        narrow.contains(" Files "),
        "the tree is the side drawn: {narrow}"
    );
    assert!(
        narrow.contains("a question waits — F2 or Ctrl+L"),
        "{narrow}"
    );
}

/// The level `logos graph src --json` drew for the scenario
/// `niobe-cli/tests/fixtures/logos/` records, as the binary reads it.
fn logos_level() -> niobe_tui::logos::Level {
    use niobe_tui::logos::{Boxes, Drawing, Level, LevelPart, Placed, Route, Totals};
    let part = |name: &str, children, totals: [u64; 5]| LevelPart {
        part: format!("src/{name}"),
        name: name.to_owned(),
        kind: "file".to_owned(),
        children,
        totals: Totals {
            tokens: totals[0],
            cache_read: totals[1],
            lines: Some(totals[2]),
            fixes: Some(totals[3]),
            decisions: totals[4],
        },
    };
    let placed = |name: &str, column, row, width| Placed {
        part: format!("src/{name}"),
        column,
        row,
        width,
        height: 3,
    };
    Level {
        at: "src".to_owned(),
        parts: vec![
            part("shapes.py", 2, [669, 2292, 9, 0, 1]),
            part("more.py", 1, [0, 0, 8, 0, 0]),
            part("report.py", 1, [338, 1148, 8, 0, 0]),
        ],
        left_out: 0,
        drawing: Drawing::Boxes(Boxes {
            columns: 28,
            rows: 9,
            boxes: vec![
                placed("shapes.py", 0, 6, 13),
                placed("more.py", 1, 0, 11),
                placed("report.py", 15, 0, 13),
            ],
            lines: vec![
                Route {
                    rises: false,
                    cells: vec![(7, 3), (7, 5)],
                },
                Route {
                    rises: false,
                    cells: vec![(22, 3), (22, 4), (9, 4), (9, 5)],
                },
            ],
        }),
    }
}

/// The Logos view on the code graph's root, which it has asked for: opened,
/// as it opens, on the structure, and turned over to the folders.
fn logos_on_folders() -> App {
    use niobe_tui::logos::{Answer, Asked};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = empty_session();
    app.perform(niobe_tui::menu::Action::Screen(
        niobe_tui::screen::Screen::Logos,
    ));
    assert_eq!(app.take_logos_asks(), [Asked::Structure(Vec::new())]);
    app.logos_answered(Answer::Structure {
        at: Vec::new(),
        read: Err("not read here".to_owned()),
    });
    app.on_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
    assert_eq!(app.take_logos_asks(), [Asked::Level(None)]);
    app
}

/// What `logos structure --json` answered in the repository
/// `niobe-cli/tests/fixtures/logos/` describes beside `structure.json`, as
/// the binary reads it.
fn logos_structure() -> niobe_tui::logos::Structure {
    use niobe_tui::logos::{Boxes, Component, Drawing, Placed, Route, Structure, Uses};
    Structure {
        at: Vec::new(),
        said: "named in .logos/structure.toml, a claim of whoever wrote it; the links are read off the code".to_owned(),
        components: vec![
            Component {name: "reports".to_owned(), kind: "component".to_owned(), purpose: Some("What is said of a shape: its area, once and twice.".to_owned()), label: vec!["reports".to_owned(), "What is said of a shape:".to_owned(), "its area, once and twice".to_owned()], holds: vec!["src".to_owned()], more_held: 0, part: None, files: 2, opens: true, tokens: 676, cache_read: 2296, lines: Some(16), },
            Component {name: "shapes".to_owned(), kind: "component".to_owned(), purpose: Some("What a shape is.".to_owned()), label: vec!["shapes".to_owned(), "What a shape is".to_owned()], holds: vec!["src/shapes.py".to_owned()], more_held: 0, part: Some("src/shapes.py".to_owned()), files: 1, opens: false, tokens: 669, cache_read: 2292, lines: Some(9), },
        ],
        links: vec![
            Uses { from: "reports".to_owned(), to: "shapes".to_owned(), uses: 6 },
        ],
        tests: 0,
        unfit: Vec::new(),
        left_out: 0,
        drawing: Drawing::Boxes(Boxes {
            columns: 28,
            rows: 11,
            boxes: vec![
                Placed { part: "reports".to_owned(), column: 0, row: 0, width: 28, height: 5 },
                Placed { part: "shapes".to_owned(), column: 5, row: 7, width: 19, height: 4 },
            ],
            lines: vec![
                Route { rises: false, cells: vec![(14, 5), (14, 6)] },
            ],
        }),
    }
}

#[test]
fn the_logos_view_opens_on_what_the_repository_is_made_of_with_what_each_component_is_for() {
    use niobe_tui::logos::{Answer, Asked};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = empty_session();
    app.perform(niobe_tui::menu::Action::Screen(
        niobe_tui::screen::Screen::Logos,
    ));
    assert_eq!(app.take_logos_asks(), [Asked::Structure(Vec::new())]);
    app.logos_answered(Answer::Structure {
        at: Vec::new(),
        read: Ok(logos_structure()),
    });

    assert_snapshot("logos-view-structure-120x30", &screen(&mut app, 120, 30));
    app.on_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    assert_snapshot(
        "logos-view-structure-detail-120x30",
        &screen(&mut app, 120, 30),
    );
}

/// The facets `logos node src/shapes.py --json` answered for that scenario.
fn logos_facets() -> niobe_tui::logos::Facets {
    use niobe_tui::logos::{Decided, Edits, Facets, ModelTokens, Whose, WorkRow};
    let tokens = |model: &str, [input, output, cache_write, cache_read]: [u64; 4]| ModelTokens {
        model: model.to_owned(),
        input,
        output,
        cache_write,
        cache_read,
    };
    Facets {
        part: "src/shapes.py".to_owned(),
        kind: "file".to_owned(),
        decisions: vec![Decided {
            record: "bd1eb655244c2753b807f88fe3030987d9143f401ac1ce6b1ac8660163100d3a.md"
                .to_owned(),
            what: "Area is width times height.".to_owned(),
            why: Some("It was the sum.".to_owned()),
            by: "a person".to_owned(),
            at: "2026-12-24T23:50:05.052Z".to_owned(),
            // That Logos predates the word, which Niobe reads as not known.
            whose: Whose::NotKnown,
            committed: true,
            superseded_by_others: 0,
        }],
        decisions_total: 1,
        work: vec![WorkRow {
            work: "unknown".to_owned(),
            commits: 1,
            added: 9,
            removed: 0,
        }],
        commits_read: 2,
        commits_in_all: 2,
        work_unread: None,
        tokens: vec![
            tokens("claude-haiku-5-5", [6, 6, 8, 8]),
            tokens("claude-opus-5-5", [61, 64, 524, 2284]),
        ],
        tokens_unread: None,
        agents: Edits {
            edits: 1,
            counted: 1,
            added: 1,
            removed: 1,
        },
    }
}

#[test]
fn the_logos_view_draws_a_level_as_logos_laid_it_out_and_the_chosen_parts_facets() {
    use niobe_tui::logos::{Answer, Asked};
    let mut app = logos_on_folders();
    app.logos_answered(Answer::Level {
        at: None,
        read: Ok(logos_level()),
    });
    assert_eq!(
        app.take_logos_asks(),
        [Asked::Part("src/shapes.py".to_owned())]
    );
    app.logos_answered(Answer::Part {
        part: "src/shapes.py".to_owned(),
        read: Ok(logos_facets()),
    });

    assert_snapshot("logos-view-120x30", &screen(&mut app, 120, 30));
}

/// A part of a repository with a year's work on it, as large as real ones
/// are: eight models, most of the tokens one's, and five types of work.
fn logos_facets_of_a_worked_part() -> niobe_tui::logos::Facets {
    use niobe_tui::logos::{Edits, ModelTokens, WorkRow};
    let work = |work: &str, commits, added, removed| WorkRow {
        work: work.to_owned(),
        commits,
        added,
        removed,
    };
    let tokens = |model: &str, [input, output, cache_write, cache_read]: [u64; 4]| ModelTokens {
        model: model.to_owned(),
        input,
        output,
        cache_write,
        cache_read,
    };
    niobe_tui::logos::Facets {
        work: vec![
            work("feature", 36, 5_136, 381),
            work("bug fix", 45, 3_124, 351),
            work("refactoring", 3, 598, 558),
            work("tests", 5, 212, 14),
            work("docs", 4, 91, 0),
        ],
        commits_read: 1_449,
        commits_in_all: 1_449,
        tokens: vec![
            tokens("claude-haiku-4-5-20251001", [35, 1_064, 12_926, 202_306]),
            tokens("claude-haiku-5-5", [7_926, 13_537, 376_418, 1_575_476]),
            tokens("claude-opus-4-8", [0, 335, 5_752, 17_392]),
            tokens("claude-opus-5-5", [15_944, 400_956, 3_409_200, 144_319_769]),
            tokens("claude-sonnet-5-5", [203, 78_442, 515_672, 12_304_809]),
        ],
        agents: Edits {
            edits: 412,
            counted: 409,
            added: 6_020,
            removed: 1_870,
        },
        ..logos_facets()
    }
}

#[test]
fn the_logos_view_draws_a_worked_parts_figures_as_bars_beside_a_graph_in_the_middle() {
    use niobe_tui::logos::Answer;
    let mut app = logos_on_folders();
    app.logos_answered(Answer::Level {
        at: None,
        read: Ok(logos_level()),
    });
    app.take_logos_asks();
    app.logos_answered(Answer::Part {
        part: "src/shapes.py".to_owned(),
        read: Ok(logos_facets_of_a_worked_part()),
    });

    assert_snapshot("logos-view-worked-200x60", &screen(&mut app, 200, 60));
}

/// The decisions `logos node src/shapes.py --json` answered for a part with
/// one of each owner Logos tells apart, newest first: the scenario is in
/// niobe-cli's `tests/fixtures/logos/README.md`, beside its `whose.json`.
fn logos_decisions_of_each_owner() -> niobe_tui::logos::Facets {
    use niobe_tui::logos::{Decided, Whose};
    let decided = |what: &str, why: Option<&str>, at: &str, whose, superseded_by_others| Decided {
        record: format!("{what}.md"),
        what: what.to_owned(),
        why: why.map(str::to_owned),
        by: "a person".to_owned(),
        at: at.to_owned(),
        whose,
        committed: matches!(whose, Whose::Yours | Whose::SomeoneElse),
        superseded_by_others,
    };
    let mut facets = logos_facets();
    facets.decisions = vec![
        decided(
            "Try a cache later.",
            None,
            "2026-12-27T07:25:29.981Z",
            Whose::ThisMachine,
            0,
        ),
        decided(
            "Keep area in one function.",
            None,
            "2026-12-27T07:24:38.415Z",
            Whose::NotCommitted,
            0,
        ),
        decided(
            "Area is width times height.",
            Some("It was the sum."),
            "2026-12-27T07:24:38.196Z",
            Whose::Yours,
            1,
        ),
        decided(
            "Round the area down.",
            None,
            "2026-12-27T07:24:38.312Z",
            Whose::SomeoneElse,
            0,
        ),
    ];
    facets.decisions_total = 4;
    facets
}

#[test]
fn the_logos_view_says_whose_each_decision_is_and_draws_none_but_the_operators_as_theirs() {
    use niobe_tui::logos::Answer;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = logos_on_folders();
    app.logos_answered(Answer::Level {
        at: None,
        read: Ok(logos_level()),
    });
    app.take_logos_asks();
    app.logos_answered(Answer::Part {
        part: "src/shapes.py".to_owned(),
        read: Ok(logos_decisions_of_each_owner()),
    });
    app.on_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));

    assert_snapshot("logos-view-whose-120x30", &screen(&mut app, 120, 30));
}

#[test]
fn the_logos_view_asks_which_decision_to_withdraw_and_says_what_became_of_it() {
    use niobe_tui::logos::{Answer, Asked, Withdrawn};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let press = |app: &mut App, code| app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    let mut app = logos_on_folders();
    app.logos_answered(Answer::Level {
        at: None,
        read: Ok(logos_level()),
    });
    app.take_logos_asks();
    app.logos_answered(Answer::Part {
        part: "src/shapes.py".to_owned(),
        read: Ok(logos_decisions_of_each_owner()),
    });

    press(&mut app, KeyCode::Char('w'));
    press(&mut app, KeyCode::Esc);
    let kept = screen(&mut app, 120, 30);
    assert!(!kept.contains("Withdraw it?"), "Esc keeps it:\n{kept}");

    press(&mut app, KeyCode::Char('w'));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.take_logos_asks(), [], "nothing is asked of Logos yet");
    assert_snapshot("logos-view-withdraw-120x30", &screen(&mut app, 120, 30));

    press(&mut app, KeyCode::Enter);
    let record = "Area is width times height..md".to_owned();
    assert_eq!(app.take_logos_asks(), [Asked::Withdraw(record.clone())]);
    app.logos_answered(Answer::Withdrawn {
        record,
        done: Ok(Withdrawn {
            said: vec![
                "committed, so its file is left as it is and a withdrawal is recorded".to_owned(),
            ],
            stands_again: false,
        }),
    });
    let mut left = logos_decisions_of_each_owner();
    left.decisions.remove(2);
    left.decisions_total = 3;
    app.logos_answered(Answer::Part {
        part: "src/shapes.py".to_owned(),
        read: Ok(left),
    });
    assert_snapshot("logos-view-withdrawn-120x30", &screen(&mut app, 120, 30));
}

#[test]
fn the_logos_view_without_logos_says_so_and_where_it_is_installed() {
    let mut app = empty_session();
    app.set_logos_absent(Some(
        "Logos is not installed: `logos` is on none of PATH's absolute entries. It is \
         installed from https://github.com/niobe-dev/logos."
            .to_owned(),
    ));
    app.perform(niobe_tui::menu::Action::Screen(
        niobe_tui::screen::Screen::Logos,
    ));

    assert_eq!(app.take_logos_asks(), []);
    assert_snapshot("logos-view-absent-120x30", &screen(&mut app, 120, 30));
}

/// A shell call the session's agent made, from its start to its end, which
/// fails with `said` where `code` is not zero.
fn shell_call(id: &str, command: &str, agent: Option<&str>, code: i32, said: &str) -> [Event; 2] {
    let failed = code != 0;
    [
        Event::ToolCallStart {
            id: id.into(),
            name: "Bash".to_owned(),
            input: command.to_owned(),
            summary: None,
            agent: agent.map(Into::into),
            touches: Vec::new(),
        },
        Event::ToolCallEnd {
            id: id.into(),
            name: "Bash".to_owned(),
            input: command.to_owned(),
            output: said.to_owned(),
            bytes: said.len() as u64,
            outcome: match failed {
                true => niobe_core::event::ToolOutcome::Failed,
                false => niobe_core::event::ToolOutcome::Ok,
            },
            summary: None,
            exit_code: Some(code),
            error: failed.then(|| said.to_owned()),
            command: Some(command.to_owned()),
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        },
    ]
}

/// A run of shell commands one of which exited non-zero is one line saying
/// what kind of work they did, with no row, no status and no programs; every
/// command is a row under Ctrl+O, and what the failed one printed is behind
/// Ctrl+T there.
#[test]
fn a_run_of_shell_commands_one_of_which_exited_non_zero_is_one_line() {
    let printed = "(eval):1: no matches found: --include=*.py";
    let session = || {
        let mut app = running_session();
        app.apply(&Event::UserMessage {
            text: "look around the repository".to_owned(),
        });
        for (id, command, code, said) in [
            ("s1", "jq . package.json", 0, "{}"),
            ("s2", "sqlite3 app.db .tables", 0, "users"),
            ("s3", "grep -r fetch --include=*.py", 1, printed),
            ("s4", "fd -e ts", 0, "src"),
            ("s5", "du -sh .", 0, "4.0K ."),
        ] {
            for event in shell_call(id, command, None, code, said) {
                app.apply(&event);
            }
        }
        app.apply(&Event::AssistantMessage {
            text: "The search found nothing.".to_owned(),
            agent: None,
        });
        app
    };

    let frame = screen(&mut session(), 120, 40);
    assert!(
        frame.contains("Browsed through code files, ran a shell command"),
        "{frame}"
    );
    assert!(!frame.contains("exit "), "{frame}");
    for command in ["jq", "sqlite3", "grep", " fd ", " du "] {
        assert!(
            !frame.contains(command),
            "{command} drawn as a row:\n{frame}"
        );
    }
    assert!(!frame.contains(printed), "{frame}");

    let mut every = session();
    every.show_every_call();
    let frame = screen(&mut every, 120, 40);
    for command in ["jq", "sqlite3", "grep", " fd", " du"] {
        assert!(frame.contains(command), "{command} not drawn:\n{frame}");
    }
    every.open_diffs();
    let frame = screen(&mut every, 120, 60);
    assert!(frame.contains(printed), "{frame}");
}

/// Narrowed to one sub-agent, the transcript sums up what its calls did as
/// the session's are summed, rather than drawing a row with its size for
/// every search and read; Ctrl+O draws every call.
#[test]
fn a_transcript_narrowed_to_one_agent_sums_its_calls_up() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = running_session();
    app.apply(&Event::AgentSpawn {
        id: "explorer".into(),
        parent: None,
        kind: Some("Explore".to_owned()),
        label: "Explore: find the fetch code".to_owned(),
    });
    for (id, command) in [
        ("e1", "jq . package.json"),
        ("e2", "sqlite3 app.db .tables"),
        ("e3", "fd -e ts"),
    ] {
        for event in shell_call(id, command, Some("explorer"), 0, "ok") {
            app.apply(&event);
        }
    }
    app.apply(&Event::AssistantMessage {
        text: "The fetch code is in src/fetch.ts.".to_owned(),
        agent: Some("explorer".into()),
    });
    app.perform(niobe_tui::menu::Action::OneAgent);
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.only_agent_tag().expect("Enter narrows the transcript");

    let frame = screen(&mut app, 120, 40);
    assert!(
        frame.contains("Browsed through code files, ran a shell command"),
        "{frame}"
    );
    for command in ["jq", "sqlite3", " fd"] {
        assert!(
            !frame.contains(command),
            "{command} drawn as a row:\n{frame}"
        );
    }
    assert!(
        frame.contains("The fetch code is in src/fetch.ts."),
        "{frame}"
    );

    app.show_every_call();
    let frame = screen(&mut app, 120, 40);
    for command in ["jq", "sqlite3", " fd"] {
        assert!(frame.contains(command), "{command} not drawn:\n{frame}");
    }
}

/// The machine read at `busy` of its processors and `held` of its memory.
fn machine_at(busy: f64, held: f64) -> Reading {
    Reading {
        cpu: Some(Cpu {
            time: Duration::from_secs(252),
            busy: Some(busy),
            floor: false,
        }),
        memory: Some(Memory {
            now: (16_000_000_000.0 * held) as u64,
            peak: 16_000_000_000,
            processes: 4,
            machine: Some(16_000_000_000),
        }),
        disk: None,
    }
}

/// The colour of the first filled cell of the meter on the row `label`
/// opens, in the Usage pane as drawn.
fn meter_colour(app: &mut App, label: &str) -> Option<Color> {
    let (width, height) = (120, 30);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
        .expect("a test backend cannot fail");
    terminal
        .draw(|frame| niobe_tui::ui::draw(frame, app))
        .expect("a test backend cannot fail");
    let buffer = terminal.backend().buffer();
    (0..height).find_map(|y| {
        let row: String = (0..width)
            .filter_map(|x| buffer.cell((x, y)).map(|cell| cell.symbol().to_owned()))
            .collect();
        let at = row.find(&format!("│ {label} "))?;
        let from = row[..at].chars().count() as u16;
        (from..width)
            .filter_map(|x| buffer.cell((x, y)))
            .find(|cell| cell.symbol() == "▓")
            .map(|cell| cell.fg)
    })
}

/// A machine kept busy or full is drawn as a warning and then as an error,
/// never in the accent, which in a green theme says all is well: low,
/// warning and danger in every built-in theme at both depths.
#[test]
fn the_machines_meters_read_plain_then_warning_then_error_in_every_theme() {
    for theme in builtins() {
        for depth in [Depth::Sixteen, Depth::TrueColour] {
            let mut app = unmetered_session().with_depth(depth).with_theme(theme);
            let drawn = *app.theme();
            for (share, expected) in [(0.35, drawn.fg), (0.75, drawn.warn), (0.95, drawn.del)] {
                app.set_resources(machine_at(share, share));
                for label in ["cpu", "memory"] {
                    assert_eq!(
                        meter_colour(&mut app, label),
                        Some(expected),
                        "{label} at {share} in {} ({depth:?})",
                        drawn.name
                    );
                }
            }
        }
    }
}

/// The machine's rows as a warning and as an error read as the plain one
/// does: the level is in the colour alone.
#[test]
fn the_machines_meters_at_a_warning_and_at_an_error_keep_their_layout() {
    let mut app = unmetered_session();
    app.set_resources(machine_at(0.75, 0.75));
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("cpu        75% ▓▓▓▓▓▓▓▓▓░░░"), "{frame}");
    assert!(
        frame.contains("memory     75% ▓▓▓▓▓▓▓▓▓░░░ 12 GB"),
        "{frame}"
    );
    assert_snapshot("machine-warning-120x30", &frame);

    app.set_resources(machine_at(0.95, 0.95));
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("cpu        95% ▓▓▓▓▓▓▓▓▓▓▓░"), "{frame}");
    assert_snapshot("machine-danger-120x30", &frame);
}

/// What every request of a fresh conversation carries sits under the
/// context's meter as the CLI counted it, marked an estimate and said to be
/// the CLI's where the row has room; a narrower pane gives up the gloss
/// before the figure.
#[test]
fn the_base_context_sits_under_the_context_as_the_cli_counted_it() {
    use niobe_core::event::{BaseContext, ContextPart};

    let mut app = unmetered_session();
    app.apply(&Event::BaseContext(BaseContext {
        total: 95_368,
        parts: vec![ContextPart {
            name: "System prompt".to_owned(),
            tokens: 95_368,
        }],
        files: Vec::new(),
    }));
    let frame = screen(&mut app, 120, 30);
    assert!(
        frame.contains("│ base      ~95k counted by the CLI"),
        "{frame}"
    );
    let rows: Vec<&str> = frame.lines().collect();
    let context = rows.iter().position(|row| row.contains("│ context "));
    let base = rows.iter().position(|row| row.contains("│ base "));
    assert_eq!(base, context.map(|at| at + 1), "{frame}");
    assert_snapshot("base-context-120x30", &frame);

    let narrow = screen(&mut app, 102, 30);
    assert!(narrow.contains("│ base      ~95k "), "{narrow}");
    assert!(!narrow.contains("counted by the CL"), "{narrow}");
}

/// A session in which the agent read a picture: a `Read` of a screenshot
/// whose end carries a thumbnail, red and blue over green and white.
fn session_that_read_a_picture(depth: Depth) -> niobe_tui::app::App {
    let picture: niobe_core::thumbnail::Thumbnail =
        serde_json::from_str(r#"{"width":2,"height":2,"rgba":"c81e1eff1e1ec8ff1ec81effffffffff"}"#)
            .expect("a 2x2 record of sixteen bytes reads back");
    session_that_read(picture, depth, niobe_tui::Drawing::Halves)
}

/// A session in which the agent read `picture`, on a terminal that draws one
/// as `drawing` says.
fn session_that_read(
    picture: niobe_core::thumbnail::Thumbnail,
    depth: Depth,
    drawing: niobe_tui::Drawing,
) -> niobe_tui::app::App {
    let mut app = running_session()
        .with_depth(depth)
        .with_theme(cyber())
        .with_pictures(drawing);
    app.apply(&Event::ToolCallStart {
        id: "toolu_shot".into(),
        name: "Read".to_owned(),
        input: r#"{"file_path":"/repo/shot.png"}"#.to_owned(),
        summary: Some("/repo/shot.png".to_owned()),
        agent: None,
        touches: Vec::new(),
    });
    app.apply(&Event::ToolCallEnd {
        id: "toolu_shot".into(),
        name: "Read".to_owned(),
        input: r#"{"file_path":"/repo/shot.png"}"#.to_owned(),
        output: "[image]".to_owned(),
        bytes: 663,
        outcome: niobe_core::event::ToolOutcome::Ok,
        summary: Some("/repo/shot.png".to_owned()),
        exit_code: None,
        error: None,
        command: None,
        untrimmed: None,
        decided: None,
        images: vec![picture],
    });
    app
}

/// Each colour a frame draws a cell's upper half in where it draws `▀`.
fn upper_halves(app: &mut niobe_tui::app::App) -> Vec<Color> {
    styles_at(app, 120, 30, "▀")
        .into_iter()
        .filter_map(|style| style.fg)
        .collect()
}

#[test]
fn a_picture_the_agent_read_is_drawn_under_its_call_in_24_bit_colour() {
    let mut app = session_that_read_a_picture(Depth::TrueColour);
    let frame = screen(&mut app, 120, 30);
    let halves = upper_halves(&mut app);

    assert!(
        frame.contains("shot.png"),
        "the call keeps its row:\n{frame}"
    );
    for colour in [Color::Rgb(200, 30, 30), Color::Rgb(30, 30, 200)] {
        assert!(
            halves.contains(&colour),
            "no cell drawn in {colour:?}:\n{frame}"
        );
    }
    let lower = styles_at(&mut app, 120, 30, "▀")
        .into_iter()
        .filter_map(|style| style.bg)
        .collect::<Vec<_>>();
    assert!(lower.contains(&Color::Rgb(30, 200, 30)), "{frame}");
}

/// On a terminal that draws pixels every cell of the picture is one the
/// terminal fills, and none is a coloured half.
#[test]
fn a_picture_is_drawn_in_its_own_pixels_where_the_terminal_draws_them() {
    let halves = |frame: &str| frame.matches('▀').count();
    let mut plain = running_session()
        .with_depth(Depth::TrueColour)
        .with_theme(cyber());
    let around = halves(&screen(&mut plain, 120, 30));
    let mut app = session_that_read(
        sharp_picture(),
        Depth::TrueColour,
        niobe_tui::Drawing::Pixels,
    );

    let frame = screen(&mut app, 120, 30);

    assert!(frame.contains("shot.png"), "{frame}");
    assert_eq!(frame.matches(PLACEHOLDER).count(), 400, "40 × 10:\n{frame}");
    assert!(halves(&frame) <= around, "{frame}");
    let styles = styles_at(&mut app, 120, 30, &PLACEHOLDER.to_string());
    assert!(
        styles.windows(2).all(|pair| pair[0] == pair[1]),
        "every cell names the one picture"
    );
}

/// The sixteen names hold no colour to draw a picture in, so none is drawn,
/// and the call's row still says what was read.
#[test]
fn a_picture_is_not_drawn_where_the_theme_is_drawn_in_sixteen_colours() {
    let mut app = session_that_read_a_picture(Depth::Sixteen);
    let frame = screen(&mut app, 120, 30);

    assert!(frame.contains("shot.png"), "{frame}");
    assert!(
        !upper_halves(&mut app)
            .iter()
            .any(|colour| matches!(colour, Color::Rgb(..))),
        "{frame}"
    );
}

/// A whole PNG of one red pixel, as `zlib` and the PNG chunk layout write it.
const RED_PIXEL_PNG: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\x38\x21\x27\xf7\x1f\x00\x04\xba\x02\x04\x3e\x57\x1f\xc7\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";

/// The image [`RED_PIXEL_PNG`] holds, with its picture, as the binary fetches
/// the one on the clipboard.
fn red_pixel_fetched() -> niobe_tui::images::Fetched {
    let image = niobe_core::image::Image::from_bytes(RED_PIXEL_PNG.to_vec())
        .expect("a PNG signature")
        .thumbnailed();
    niobe_tui::images::Fetched {
        source: niobe_tui::images::Source::Clipboard,
        image: Ok(image),
    }
}

/// A prompt sent with the image on the clipboard attached, the image fetched
/// with its picture as the binary fetches it.
fn session_that_sent_a_picture() -> App {
    use niobe_tui::images::Source;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = App::new(Repo {
        name: "example-app".to_owned(),
        ..Repo::default()
    })
    .attached()
    .with_depth(Depth::TrueColour)
    .with_theme(cyber());
    app.on_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
    assert_eq!(app.take_image_requests(), [Source::Clipboard]);
    app.fetched(red_pixel_fetched());
    for c in " what is wrong here?".chars() {
        app.type_into_composer(ratatui_textarea::Input {
            key: ratatui_textarea::Key::Char(c),
            ..Default::default()
        });
    }
    app.submit();
    app
}

#[test]
fn an_image_sent_with_a_prompt_is_drawn_under_its_bubble() {
    let mut app = session_that_sent_a_picture();
    let frame = screen(&mut app, 120, 30);
    assert!(frame.contains("[Image #1] what is wrong here?"), "{frame}");
    assert!(
        upper_halves(&mut app).contains(&Color::Rgb(200, 30, 30)),
        "no cell drawn in the picture's red:\n{frame}"
    );
    let bubble = frame
        .lines()
        .position(|line| line.contains("what is wrong here?"))
        .expect("the prompt is drawn");
    let picture = frame
        .lines()
        .position(|line| line.contains("▀▀▀▀") && !line.contains("▀▀▀▀▀▀▀▀▀▀▀▀"))
        .expect("the picture is drawn");
    assert!(
        picture > bubble,
        "the picture is under the bubble:\n{frame}"
    );
}

/// A running session in `depth`, its prompt begun and Ctrl+V pressed in it.
fn session_reading_an_image(depth: Depth) -> App {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = running_session().with_depth(depth).with_theme(cyber());
    app.on_paste("look at ");
    app.on_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
    app
}

/// The row of `frame` holding `words`.
fn row_of(frame: &str, words: &str) -> usize {
    frame
        .lines()
        .position(|line| line.contains(words))
        .unwrap_or_else(|| panic!("no row holds {words:?}:\n{frame}"))
}

#[test]
fn an_attached_image_is_drawn_above_the_prompt_until_its_placeholder_is_deleted() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let red = Color::Rgb(200, 30, 30);
    let mut app = session_reading_an_image(Depth::TrueColour);
    app.fetched(red_pixel_fetched());
    assert!(
        !upper_halves(&mut app).contains(&red),
        "the tile gives way to it, and has not begun to"
    );
    let landed = app.stamp().expect("the session has a clock").at();
    let later = landed + std::time::Duration::from_millis(450);
    app.tick(
        std::time::Instant::now(),
        Some(niobe_tui::clock::Stamp::new(later, None)),
    );

    let frame = screen(&mut app, 120, 30);
    assert!(
        row_of(&frame, "#1 ▀▀▀▀") < row_of(&frame, "look at [Image #1]"),
        "the picture is above the prompt:\n{frame}"
    );
    assert!(upper_halves(&mut app).contains(&red), "{frame}");

    while app.composed().contains('[') {
        app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    }
    let frame = screen(&mut app, 120, 30);
    assert!(!frame.contains("#1 ▀"), "{frame}");
    assert!(!upper_halves(&mut app).contains(&red), "{frame}");
}

#[test]
fn an_image_being_read_is_a_tile_above_the_prompt_and_no_words() {
    let mut app = session_reading_an_image(Depth::TrueColour);

    let frame = screen(&mut app, 120, 30);

    assert!(
        row_of(&frame, &"▀".repeat(18)) < row_of(&frame, "look at "),
        "{frame}"
    );
    assert!(!frame.contains("eading the image"), "{frame}");
}

/// Where no tile is drawn the rule above the prompt says what is going on,
/// with the spinner that says the shell is alive.
#[test]
fn an_image_being_read_where_no_picture_is_drawn_is_said_on_the_rule() {
    let sixteen = screen(&mut session_reading_an_image(Depth::Sixteen), 120, 30);
    assert!(sixteen.contains("─ ⠋ reading the image ─"), "{sixteen}");

    let mut done = session_reading_an_image(Depth::Sixteen);
    done.fetched(red_pixel_fetched());
    let done = screen(&mut done, 120, 30);
    assert!(!done.contains("reading the image"), "{done}");
}

#[test]
fn two_images_being_read_are_counted_on_the_rule() {
    let mut app = session_reading_an_image(Depth::Sixteen);
    app.on_paste("");

    let frame = screen(&mut app, 120, 30);

    assert!(frame.contains("─ ⠋ reading 2 images ─"), "{frame}");
}

/// The rows are the question's while it waits, and the bar the search's
/// while one is open; the picture is back once they are done with.
#[test]
fn a_question_or_a_search_takes_the_picture_off_the_shelf_until_it_is_done() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let with_an_image = |app: App| {
        let mut app = app.with_depth(Depth::TrueColour).with_theme(cyber());
        app.fetched(red_pixel_fetched());
        app
    };
    let shelved = |app: &mut App| screen(app, 120, 30).contains("#1 ▀▀▀▀");

    let mut asked = with_an_image(session_asking_questions());
    assert!(asked.asking().is_some());
    assert!(!shelved(&mut asked));

    let mut searching = with_an_image(running_session());
    assert!(shelved(&mut searching));
    searching.on_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    assert!(searching.finding().is_some());
    assert!(!shelved(&mut searching));
    searching.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(shelved(&mut searching));
}

/// A side question is put without the images of the prompt it is typed as.
#[test]
fn an_image_a_side_question_would_not_take_is_not_shown_as_going_with_it() {
    let mut app = running_session()
        .with_depth(Depth::TrueColour)
        .with_theme(cyber());
    app.on_paste("/btw what is ");
    app.fetched(red_pixel_fetched());

    let frame = screen(&mut app, 120, 30);

    assert!(frame.contains("/btw what is [Image #1]"), "{frame}");
    assert!(!frame.contains("#1 ▀"), "{frame}");
}

/// A `!` command takes no image, so none is shown as going with it.
#[test]
fn a_command_typed_over_an_image_being_read_shows_no_tile() {
    let mut app = running_session()
        .runs_commands()
        .with_depth(Depth::TrueColour)
        .with_theme(cyber());
    app.on_paste("");
    app.on_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Char('!'),
        ratatui::crossterm::event::KeyModifiers::NONE,
    ));
    assert!(app.shell_mode());

    let frame = screen(&mut app, 120, 30);

    assert!(!frame.contains(&"▀".repeat(18)), "{frame}");
    assert!(frame.contains("reading the image"), "{frame}");
}

/// The Terminal view: a title row naming the program the shell runs and
/// saying nothing typed there reaches the agent, and the shell's screen
/// under it, cell for cell.
#[test]
fn the_terminal_view_draws_the_shells_screen_under_a_title_row() {
    use niobe_tui::console::{Cell, Screen, State};

    let line = |text: &str| -> Vec<Cell> {
        text.chars()
            .map(|c| Cell {
                text: c.to_string(),
                ..Cell::default()
            })
            .collect()
    };
    let mut app = running_session();
    app.perform(niobe_tui::menu::Action::Screen(
        niobe_tui::screen::Screen::Terminal,
    ));
    app.console_heard(Screen {
        rows: vec![
            line("shop $ npm run dev"),
            line("> vite"),
            line(""),
            line("  ready in 312 ms"),
            line("  ➜  Local:   http://localhost:5173/"),
        ],
        cursor: Some((5, 0)),
        title: "npm run dev".to_owned(),
        state: State::Running,
        ..Screen::default()
    });

    let frame = screen(&mut app, 80, 24);

    assert!(frame.contains("Terminal · npm run dev"), "{frame}");
    assert!(frame.contains("http://localhost:5173/"), "{frame}");
    assert_snapshot("terminal-80x24", &frame);
}
