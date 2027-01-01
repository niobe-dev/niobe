// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! How long the shell takes to redraw, to take a long line into the
//! composer, and to show a file written from scratch.
//!
//! This is a test binary of its own. Cargo runs test binaries one after
//! another, so no other test draws while these frames are timed; inside one
//! binary the tests run in parallel, and on a two-core CI runner the snapshot
//! tests alone made a frame take about 1.7 times as long.

#![allow(
    clippy::expect_used,
    reason = "test helpers: a failed expectation is the test failing"
)]

mod common;

use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::{
    MARKDOWN_REPLY, at_work, hunk, running_session, screen, sharp_image, sharp_picture, wide_png,
};
use niobe_core::event::Event;
use niobe_tui::app::{App, Arrival, COMPOSER_CAP, WorkingFile};
use niobe_tui::theme::{Depth, builtins};
use niobe_tui::ui;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// A frame is drawn inside a 60 Hz budget at the largest supported snapshot
/// size, so a resize redraws without a visible stutter.
///
/// The frames are timed only in an optimised build (`cargo test --release`),
/// because that is what ships. A debug build draws them five to seven times
/// slower, between about 10 and 18 ms on an M2 Pro, so there a frame test
/// passes or fails on the machine's load rather than on the drawing code;
/// the optimised build draws the same frames in 1.5 to 3 ms.
const FRAME_BUDGET: Duration = Duration::from_millis(16);

/// How many frames are timed. Odd, so the median is one of them.
const FRAMES: usize = 31;

/// Held by each test while it times, so the tests of this binary, which the
/// harness would run in parallel, time their frames one after the other and
/// never on shared cores.
static ALONE: Mutex<()> = Mutex::new(());

/// Replies in a long session's transcript, each [`MARKDOWN_REPLY`].
const LONG_SESSION_REPLIES: usize = 60;

/// A resize: every frame at a different width, so every entry is wrapped
/// again, and the frame has to come in inside the budget anyway.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_resize_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    // Warm: the first draw allocates what later draws reuse.
    let _ = screen(&mut app, 200, 60);

    let median = median_frame(&mut app, &[(200, 60), (180, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median resized frame at 200x60 took {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// How deep the quotes of [`a_reply_quoted_thousands_deep_redraws_inside_a_frame_budget`]
/// are nested, and how many lines are drawn inside them: a reply of 22 KB,
/// which a model can write.
/// The scene an empty session pane shows — each theme's own — is drawn on
/// every tick of a loop that ticks up to thirty times a second while it plays, each frame a different
/// moment of it, in every theme at the depth a truecolour terminal draws.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn the_scene_in_an_empty_session_pane_plays_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for theme in builtins() {
        let mut app = App::new(niobe_tui::app::Repo::default())
            .attached()
            .with_depth(Depth::TrueColour)
            .with_theme(theme);
        let _ = screen(&mut app, 200, 60);
        let mut frames: Vec<Duration> = (0..FRAMES)
            .map(|frame| {
                let at = std::time::UNIX_EPOCH + Duration::from_millis(46_900 + 33 * frame as u64);
                app.tick(Instant::now(), Some(niobe_tui::clock::Stamp::new(at, None)));
                frame_time(&mut app)
            })
            .collect();
        frames.sort_unstable();
        let median = frames[FRAMES / 2];

        assert!(
            median <= FRAME_BUDGET,
            "{}: the median frame of its scene at 200x60 took {median:?}, over the \
             {FRAME_BUDGET:?} budget",
            theme.name
        );
    }
}

/// A terminal dragged larger while the empty session pane shows its scene:
/// every frame is at a size not drawn before, so a scene that works out
/// something once per size — the black hole's rays — works it out on every
/// one of them, and that has to fit in a frame too.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn the_scene_in_an_empty_session_pane_resizes_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for theme in builtins() {
        let mut app = App::new(niobe_tui::app::Repo::default())
            .attached()
            .with_depth(Depth::TrueColour)
            .with_theme(theme);
        let sizes: Vec<(u16, u16)> = (0..FRAMES)
            .map(|frame| {
                let grown = u16::try_from(frame).expect("FRAMES fits a terminal");
                (170 + grown, 50 + grown / 3)
            })
            .collect();
        let median = median_frame(&mut app, &sizes);

        assert!(
            median <= FRAME_BUDGET,
            "{}: the median frame of its scene, resized each time up to 200x60, took \
             {median:?}, over the {FRAME_BUDGET:?} budget",
            theme.name
        );
    }
}

const QUOTE_DEPTH: usize = 8000;
const QUOTED_LINES: usize = 2000;

/// A resize of a reply that opens thousands of quotes inside one another and
/// draws lines inside the deepest. Every level is a block the renderer opens
/// and closes and every line sits behind all of them, and the reply is
/// rendered again on every delta while it streams, so a cost per level that
/// grows with the depth, or a cost per line that does, stalls the screen.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_reply_quoted_thousands_deep_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    app.apply(&Event::AssistantMessage {
        text: format!(
            "{}{}deep",
            "> ".repeat(QUOTE_DEPTH),
            "line\\\n".repeat(QUOTED_LINES)
        ),
        agent: None,
    });
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("deep"), "the reply is drawn: {frame}");

    let median = median_frame(&mut app, &[(200, 60), (180, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median resized frame of a reply quoted {QUOTE_DEPTH} deep took {median:?}, over \
         the {FRAME_BUDGET:?} budget"
    );
}

/// How many links the paragraph of
/// [`a_paragraph_of_thousands_of_links_redraws_inside_a_frame_budget`] holds,
/// one to a line: a reply of 120 KB, which an agent listing the files it
/// read can write.
const LINKED_LINES: usize = 4000;

/// A resize of a reply whose one paragraph is thousands of links, each
/// on a line of its own with no blank line between, so every one of them is
/// in the paragraph being gathered when it closes. Each link is drawn with
/// where it leads unless its text already says so, which is worked out as it
/// closes; a cost there that grows with the text gathered before it makes
/// the paragraph cost the square of its length, on every delta while it
/// streams.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_paragraph_of_thousands_of_links_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    let links: String = (0..LINKED_LINES)
        .map(|n| format!("[file{n}.rs](crates/niobe-tui/src/file{n}.rs)\n"))
        .collect();
    app.apply(&Event::AssistantMessage {
        text: format!("{links}last"),
        agent: None,
    });
    let frame = screen(&mut app, 200, 60);
    assert!(
        frame.contains("file3999.rs) last"),
        "the reply is drawn: {frame}"
    );

    let median = median_frame(&mut app, &[(200, 60), (180, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median resized frame of a paragraph of {LINKED_LINES} links took {median:?}, over \
         the {FRAME_BUDGET:?} budget"
    );
}

/// How deep the linked images of
/// [`a_reply_of_images_nested_thousands_deep_redraws_inside_a_frame_budget`]
/// go: a reply of 44 KB.
const IMAGE_DEPTH: usize = 4000;

/// A resize of a reply whose one paragraph is a linked image inside a linked
/// image, thousands deep. Each link and image is drawn with where it leads
/// unless its own words, past the marks of the images it opens with, already
/// say so, which is worked out as it closes; a cost there that grows with the
/// words inside it makes the reply cost the square of its depth, on every
/// delta while it streams.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_reply_of_images_nested_thousands_deep_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    app.apply(&Event::AssistantMessage {
        text: format!(
            "{}badge{} last",
            "[![".repeat(IMAGE_DEPTH),
            "](b.svg)](u)".repeat(IMAGE_DEPTH)
        ),
        agent: None,
    });
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("(u) last"), "the reply is drawn: {frame}");

    let median = median_frame(&mut app, &[(200, 60), (180, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median resized frame of images nested {IMAGE_DEPTH} deep took {median:?}, over \
         the {FRAME_BUDGET:?} budget"
    );
}

/// The redraw every tick makes, ten a second, in a long session of replies in
/// markdown. Each reply is parsed and wrapped once and drawn from what that
/// made after, so a transcript that only grows costs a frame what its visible
/// lines cost.
///
/// A resize of this session renders every reply again, once. That is timed
/// outside this test, against the release binary: in a debug build it lands
/// within a few milliseconds of the budget and would fail on a slower runner
/// for reasons that are not the drawing code's.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_long_session_of_markdown_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    for _ in 0..LONG_SESSION_REPLIES {
        app.apply(&Event::UserMessage {
            text: "What changed?".to_owned(),
        });
        app.apply(&Event::AssistantMessage {
            text: MARKDOWN_REPLY.to_owned(),
            agent: None,
        });
    }
    let _ = screen(&mut app, 200, 60);

    let median = median_frame(&mut app, &[(200, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median frame of {LONG_SESSION_REPLIES} markdown replies at 200x60 took \
         {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// Replies in the transcript a search is held open over, each
/// [`MARKDOWN_REPLY`].
const SEARCHED_REPLIES: usize = 600;

/// The redraw every tick makes with a search open over a long session, a
/// phrase of every reply found: the bar counts the matches before anything is
/// drawn, so the frame has to know them all, and an entry is searched when
/// it is drawn again rather than on every frame.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_search_open_over_a_long_session_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    for _ in 0..SEARCHED_REPLIES {
        app.apply(&Event::UserMessage {
            text: "What changed?".to_owned(),
        });
        app.apply(&Event::AssistantMessage {
            text: MARKDOWN_REPLY.to_owned(),
            agent: None,
        });
    }
    app.on_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    for c in "answered from the lru".chars() {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let frame = screen(&mut app, 200, 60);
    // The session the replies are added to says the phrase once itself.
    let found = SEARCHED_REPLIES + 1;
    assert!(
        frame.contains(&format!(" of {found} ")),
        "every reply's matches are counted, or the frame times nothing: {frame}"
    );

    let median = median_frame(&mut app, &[(200, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median frame with a search open over {SEARCHED_REPLIES} markdown replies at \
         200x60 took {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// The size of the one reply an idle session holds: an agent that printed a
/// generated file, or a log, back into the conversation.
const HUGE_REPLY_BYTES: usize = 20 * 1024 * 1024;

/// What holding a reply of [`HUGE_REPLY_BYTES`] may add to the redraw an idle
/// shell makes every tick, ten a second: 1% of one core. A fresh idle shell
/// spends about as much again, and the two together stay under 2%, which is
/// what a shell left open beside the editor may cost.
const IDLE_ALLOWANCE: Duration = Duration::from_millis(1);

/// The redraw every tick makes while nothing happens, with one reply of
/// [`HUGE_REPLY_BYTES`] in the transcript, against the same session's redraw
/// without it. The reply was laid out once when it arrived; a frame that asks
/// again whether it changed must not cost what reading all of it costs.
///
/// The two sessions' frames are timed in turn, so that what else the machine
/// is doing slows both alike.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn an_idle_session_holding_a_twenty_megabyte_reply_redraws_as_fast_as_one_without() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let idle = |reply: String| {
        let mut app = running_session();
        app.apply(&Event::UserMessage {
            text: "Print the generated catalog.".to_owned(),
        });
        app.apply(&Event::AssistantMessage {
            text: reply,
            agent: None,
        });
        app.apply(&Event::TurnEnded);
        let _ = screen(&mut app, 200, 60);
        app
    };
    let mut holding = idle(MARKDOWN_REPLY.repeat(HUGE_REPLY_BYTES / MARKDOWN_REPLY.len()));
    let mut without = idle(MARKDOWN_REPLY.to_owned());

    let mut times: Vec<(Duration, Duration)> = (0..FRAMES)
        .map(|_| (frame_time(&mut holding), frame_time(&mut without)))
        .collect();
    times.sort_unstable_by_key(|(holding, without)| holding.saturating_sub(*without));
    let (holding, without) = times[FRAMES / 2];

    assert!(
        holding.saturating_sub(without) <= IDLE_ALLOWANCE,
        "the median idle frame holding a {HUGE_REPLY_BYTES}-byte reply at 200x60 took \
         {holding:?} against {without:?} without it, over the {IDLE_ALLOWANCE:?} allowance"
    );
}

/// How long a key typed into a search over a long transcript may take to
/// land and be drawn: what the composer's longest paste is held to.
const SEARCH_KEY_BUDGET: Duration = Duration::from_millis(50);

/// A key typed into the search over a session holding a reply of
/// [`HUGE_REPLY_BYTES`]: every key changes what is looked for, so every key
/// looks through the whole transcript again. What the transcript's lines
/// read as to a search is read once, by the first key, and kept with them;
/// the keys after it, a letter typed and taken back in turn, are timed.
#[test]
#[cfg_attr(debug_assertions, ignore = "a key is timed in an optimised build")]
fn a_key_typed_into_a_search_over_a_twenty_megabyte_reply_lands_inside_a_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    app.apply(&Event::UserMessage {
        text: "Print the generated catalog.".to_owned(),
    });
    app.apply(&Event::AssistantMessage {
        text: MARKDOWN_REPLY.repeat(HUGE_REPLY_BYTES / MARKDOWN_REPLY.len()),
        agent: None,
    });
    app.apply(&Event::TurnEnded);
    app.on_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    for c in "lru".chars() {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let frame = screen(&mut app, 200, 60);
    assert!(
        frame.contains(" of "),
        "the reply's matches are counted, or the keys time nothing:\n{frame}"
    );

    let mut keys: Vec<Duration> = (0..FRAMES)
        .map(|n| {
            let key = match n % 2 {
                0 => KeyCode::Backspace,
                _ => KeyCode::Char('u'),
            };
            let started = Instant::now();
            app.on_key(KeyEvent::new(key, KeyModifiers::NONE));
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    keys.sort_unstable();
    let median = keys[FRAMES / 2];

    assert!(
        median <= SEARCH_KEY_BUDGET,
        "the median key typed into a search over a {HUGE_REPLY_BYTES}-byte reply took \
         {median:?} to land and draw, over the {SEARCH_KEY_BUDGET:?} budget"
    );
}

/// How long one frame of `app` takes to draw at 200x60.
fn frame_time(app: &mut App) -> Duration {
    let started = Instant::now();
    let _ = screen(app, 200, 60);
    started.elapsed()
}

/// File changes in a long session's transcript, each drawn as its diff.
const LONG_SESSION_DIFFS: usize = 50;

/// The redraw every tick makes in a long session of edits, each drawn under
/// its call as the lines it changed: two hunks of a realistic size, with
/// lines long enough to be cut at the pane's edge. Like a reply, a diff is
/// laid out once and drawn from that after, so the frame costs what its
/// visible rows cost.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_long_session_of_diffs_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = session_of_diffs();
    app.show_every_call();
    let _ = screen(&mut app, 200, 60);

    let median = median_frame(&mut app, &[(200, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median frame of {LONG_SESSION_DIFFS} diffs at 200x60 took {median:?}, over the \
         {FRAME_BUDGET:?} budget"
    );
}

/// The same redraw with every diff opened to all its rows: each of these is
/// two hunks one row past the cut, so every entry holds more rows, and the
/// frame still costs only what its visible rows cost.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_long_session_of_opened_diffs_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = session_of_diffs();
    app.show_every_call();
    app.open_diffs();
    let _ = screen(&mut app, 200, 60);

    let median = median_frame(&mut app, &[(200, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median frame of {LONG_SESSION_DIFFS} opened diffs at 200x60 took {median:?}, over \
         the {FRAME_BUDGET:?} budget"
    );
}

/// The same session as the transcript draws it by default, its edits summed
/// up on one line: the line is said again from every edit on each frame, so
/// it costs what the run holds, and must still fit in a frame.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_long_session_of_edits_summed_up_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = session_of_diffs();
    let frame = screen(&mut app, 200, 60);
    assert!(
        frame.contains(&format!("Edited {LONG_SESSION_DIFFS} files")),
        "{frame}"
    );

    let median = median_frame(&mut app, &[(200, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median frame of {LONG_SESSION_DIFFS} edits summed up at 200x60 took {median:?}, \
         over the {FRAME_BUDGET:?} budget"
    );
}

/// Turns in [`a_very_long_session_redraws_unchanged_in_a_fraction_of_a_frame`]:
/// a day's work, each turn a prompt, calls and a reply, thousands of entries.
const LONG_DAY_TURNS: usize = 2_000;

/// The budget of a frame in which nothing the transcript is drawn from
/// changed: an eighth of a frame, whatever the session holds. The loop draws
/// ten such frames a second while idle, and a key typed waits behind one.
const UNCHANGED_BUDGET: Duration = Duration::from_millis(2);

/// The redraw every tick makes in a very long session when nothing in it
/// changed. Walking every entry to find that out took longer than drawing
/// the screenful: 8 to 9 ms a frame in a recorded session of 15,000 events,
/// every frame, and every key typed waited behind it.
///
/// Timed on one terminal drawn again, as the loop draws: a new test terminal
/// a frame, as [`median_frame`] makes, allocates and renders three screens of
/// cells besides, which cost a third of this budget and moved by a quarter
/// with nothing but where the stack lay.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_very_long_session_redraws_unchanged_in_a_fraction_of_a_frame() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = a_long_day(running_session());
    let mut terminal =
        Terminal::new(TestBackend::new(200, 60)).expect("a test backend cannot fail");
    let mut redraw = || {
        let started = Instant::now();
        terminal
            .draw(|frame| ui::draw(frame, &mut app))
            .expect("a test backend cannot fail");
        started.elapsed()
    };
    let _ = redraw();
    let mut frames: Vec<Duration> = (0..FRAMES).map(|_| redraw()).collect();
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= UNCHANGED_BUDGET,
        "the median unchanged frame of {LONG_DAY_TURNS} turns at 200x60 took {median:?}, over \
         the {UNCHANGED_BUDGET:?} budget"
    );
}

/// `app` after [`LONG_DAY_TURNS`] turns, each a prompt, two shell calls
/// and a reply.
fn a_long_day(mut app: App) -> App {
    for turn in 0..LONG_DAY_TURNS {
        app.apply(&Event::UserMessage {
            text: format!("Look at module {turn} and fix what fails."),
        });
        for (n, command) in ["rg -n fails src", "cargo test -p niobe-tui"]
            .iter()
            .enumerate()
        {
            let id = format!("call-{turn}-{n}");
            app.apply(&Event::ToolCallStart {
                id: id.as_str().into(),
                name: "Bash".to_owned(),
                input: format!("{{\"command\":\"{command}\"}}"),
                summary: Some((*command).to_owned()),
                agent: None,
                touches: Vec::new(),
            });
            app.apply(&Event::ToolCallEnd {
                id: id.as_str().into(),
                name: "Bash".to_owned(),
                input: format!("{{\"command\":\"{command}\"}}"),
                output: "ok".to_owned(),
                bytes: 2,
                outcome: niobe_core::event::ToolOutcome::Ok,
                summary: Some((*command).to_owned()),
                exit_code: None,
                error: None,
                command: Some((*command).to_owned()),
                untrimmed: None,
                decided: None,
                images: Vec::new(),
            });
        }
        app.apply(&Event::AssistantMessage {
            text: format!("Fixed module {turn}: the test passes now."),
            agent: None,
        });
    }
    app
}

/// A user's theme whose scene is a flipbook as large as a theme file may
/// hold: 64 frames of 100 rows, 64,000 bytes between them, under the
/// 64 KiB a flipbook is held to.
fn maximal_flipbook_theme() -> niobe_tui::theme::Theme {
    let frame = format!("'''\n{}'''", "#########\n".repeat(100));
    let frames = vec![frame; 64].join(",\n");
    let text =
        format!("name = \"flipbook\"\n[scene]\ninterval_ms = 500\nframes = [\n{frames}\n]\n");
    let palettes = niobe_tui::theme::file::read(&text, "flipbook").expect("the theme file reads");
    // The binary registers the user's themes once; no other test here does.
    let _ = niobe_tui::theme::register_user(vec![palettes]);
    niobe_tui::theme::Theme::by_name("flipbook").expect("the user's theme is registered")
}

/// A reply streaming at the end of a day's work, in a theme of the user's
/// whose scene is the largest flipbook a file may hold, and in a built-in
/// theme beside it: a fragment folded before each frame works out every
/// entry's key again, and the scene is drawn in none of them, so it can
/// cost them nothing. With the whole theme hashed into each key, the frame
/// took 0.8 to 1.1 s here in that theme and 21 to 25 ms in `cyber`, on an
/// M2 Pro under a load average of 25; with its colours hashed once a frame,
/// 5 to 7 ms in either.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_reply_streaming_after_a_long_day_redraws_inside_a_frame_budget_in_a_flipbook_theme() {
    let flipbook = maximal_flipbook_theme();
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut medians = Vec::new();
    for theme in [builtins()[0], flipbook] {
        let mut app = a_long_day(
            running_session()
                .with_depth(Depth::TrueColour)
                .with_theme(theme),
        );
        app.apply(&Event::UserMessage {
            text: "And the last module?".to_owned(),
        });
        let _ = screen(&mut app, 200, 60);
        let mut frames: Vec<Duration> = (0..FRAMES)
            .map(|_| {
                app.apply(&Event::AssistantDelta {
                    text: "a word ".to_owned(),
                });
                let started = Instant::now();
                let _ = screen(&mut app, 200, 60);
                started.elapsed()
            })
            .collect();
        frames.sort_unstable();
        medians.push((theme.name, frames[FRAMES / 2]));
    }

    for (name, median) in &medians {
        assert!(
            *median <= FRAME_BUDGET,
            "{name}: the median frame of a reply streaming after {LONG_DAY_TURNS} turns, a \
             fragment folded before each, took {median:?}, over the {FRAME_BUDGET:?} budget \
             (each theme: {medians:?})"
        );
    }
}

/// A running session with [`LONG_SESSION_DIFFS`] edits in it, each drawn
/// under its call as the lines it changed where every call is drawn.
fn session_of_diffs() -> App {
    let mut app = running_session();
    for n in 0..LONG_SESSION_DIFFS {
        let id = format!("edit-{n}");
        let path = format!("crates/niobe-{}/src/module_{n:02}.rs", n % 7);
        app.apply(&Event::ToolCallStart {
            id: id.as_str().into(),
            name: "Edit".to_owned(),
            input: path.clone(),
            summary: Some(path.clone()),
            agent: None,
            touches: Vec::new(),
        });
        app.apply(&Event::ToolCallEnd {
            id: id.as_str().into(),
            name: "Edit".to_owned(),
            input: path.clone(),
            output: "updated".to_owned(),
            bytes: 64,
            outcome: niobe_core::event::ToolOutcome::Ok,
            summary: Some(path.clone()),
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        });
        app.apply(&Event::FileChange {
            path,
            added: Some(8),
            removed: Some(4),
            hunks: vec![edit_hunk(40), edit_hunk(210)],
            scope: niobe_core::event::ChangeScope::Project,
        });
    }
    app
}

/// Three lines of context each side of two removed lines and four added ones,
/// which is what the backend reports for an ordinary edit.
fn edit_hunk(start: u64) -> niobe_core::diff::Hunk {
    hunk(
        start,
        start,
        &[
            "     pub fn label_for(fold: &Fold, total: Money) -> Label {",
            "         let unsettled = fold.unsettled_count();",
            "         // Every figure the pane shows is measured or labelled, never a plausible guess.",
            "-        if unsettled > 0 { return Label::Estimate(total) }",
            "-        Label::Measured(total)",
            "+        match (unsettled, fold.unpriced_models().is_empty()) {",
            "+            (0, _) => Label::Measured(total),",
            "+            (_, true) => Label::Estimate(total),",
            "+            (_, false) => Label::Floor(total), // any unpriced model makes the figure a floor, which the pane marks",
            "         }",
            "     }",
            " ",
        ],
    )
}

/// Lines in a file written from scratch, as an agent writes a generated file
/// or a lock file: a diff of every line in it, which the transcript cuts at
/// twenty rows.
const WRITTEN_LINES: usize = 100_000;

/// How long a file of [`WRITTEN_LINES`] may take to reach the transcript and
/// be drawn there. Longer than a frame, because the change is hashed and
/// laid out once when it arrives; short enough that the shell does not stop.
const WRITE_BUDGET: Duration = Duration::from_millis(50);

/// How many times the write is applied and drawn. Odd, so the median is one
/// of them; few, because each needs a session and a file of its own.
const WRITES: usize = 7;

/// A file written from scratch reaches the transcript and is drawn there
/// without a pause the operator would notice, however many lines it has:
/// the transcript draws twenty of them, and what that costs grows with the
/// file no faster than its length.
#[test]
#[cfg_attr(debug_assertions, ignore = "a write is timed in an optimised build")]
fn a_hundred_thousand_line_write_lands_and_draws_inside_the_write_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let written = written_file();

    let mut times: Vec<Duration> = (0..WRITES)
        .map(|_| {
            let mut app = running_session();
            app.show_every_call();
            let _ = screen(&mut app, 200, 60);
            let write = write_of(&written);
            let started = Instant::now();
            for event in &write {
                app.apply(event);
            }
            let frame = screen(&mut app, 200, 60);
            let took = started.elapsed();
            assert!(
                frame.contains("… 99980 more rows"),
                "the write is drawn cut, or its time says nothing: {frame}"
            );
            took
        })
        .collect();
    times.sort_unstable();
    let median = times[WRITES / 2];

    assert!(
        median <= WRITE_BUDGET,
        "a {WRITTEN_LINES}-line write took {median:?} to apply and draw, over the \
         {WRITE_BUDGET:?} budget"
    );
}

/// A permission question for a write of [`WRITTEN_LINES`] lines is drawn with
/// every tick while it waits, and the file is in the call it draws from: the
/// frame has to cost what the twenty rows it shows do, not the file. Timed
/// cut, as it comes up, and under Ctrl+T, which lays the whole change out.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_question_for_a_hundred_thousand_line_write_redraws_inside_the_write_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let content = written_file();
    let path = "catalog/generated.ts";
    let mut app = running_session();
    app.apply(&Event::PermissionRequest {
        id: "huge".into(),
        tool: "Write".to_owned(),
        input: serde_json::json!({ "file_path": path, "content": content }).to_string(),
        target: Some(path.to_owned()),
        proposal: Some(niobe_core::Proposal::new(
            niobe_core::Action::Write {
                path: path.to_owned(),
                content: content.clone(),
                existed: Some(false),
            },
            ["file_path", "content"],
        )),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    let first = screen(&mut app, 200, 60);
    assert!(
        first.contains("more rows"),
        "the change is drawn cut, or its time says nothing: {first}"
    );

    let cut = median_frame(&mut app, &[(200, 60)]);
    assert!(
        cut <= WRITE_BUDGET,
        "the median frame of a {WRITTEN_LINES}-line write's question took {cut:?}, over \
         {WRITE_BUDGET:?}"
    );

    app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
    let _ = screen(&mut app, 200, 60);
    let open = median_frame(&mut app, &[(200, 60)]);
    assert!(
        open <= WRITE_BUDGET,
        "the median frame of the same question under Ctrl+T took {open:?}, over \
         {WRITE_BUDGET:?}"
    );
}

/// How long the one line of [`a_question_for_a_one_line_write_redraws_inside_the_write_budget`]
/// is: a minified bundle of four megabytes, which a build writes on one line.
const ONE_LINE_BYTES: usize = 4 * 1024 * 1024;

/// A permission question for a write of one very long line — a minified
/// bundle, a JSON document on one line — is drawn with every tick while it
/// waits. The twenty rows it shows are the first of that one line wrapped, so
/// the frame has to cost those rows and not the rows the rest of the line
/// would wrap to, cut or under Ctrl+T.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_question_for_a_one_line_write_redraws_inside_the_write_budget() {
    one_line_write_inside_the_budget(&"var a=1;".repeat(ONE_LINE_BYTES / 8));
}

/// The same line with one control character at its end, which a question
/// shows rather than drops: what is shown is found a character at a time,
/// and over four megabytes a walk by grapheme took a second a frame.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_question_for_a_one_line_write_holding_a_control_redraws_inside_the_write_budget() {
    one_line_write_inside_the_budget(&format!("{}\x1b", "var a=1;".repeat(ONE_LINE_BYTES / 8)));
}

/// Asks about a write of `content`, which is one very long line, and times
/// its question cut and under Ctrl+T.
fn one_line_write_inside_the_budget(content: &str) {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = "dist/bundle.min.js";
    let mut app = running_session();
    app.apply(&Event::PermissionRequest {
        id: "bundle".into(),
        tool: "Write".to_owned(),
        input: serde_json::json!({ "file_path": path, "content": content }).to_string(),
        target: Some(path.to_owned()),
        proposal: Some(niobe_core::Proposal::new(
            niobe_core::Action::Write {
                path: path.to_owned(),
                content: content.to_owned(),
                existed: Some(false),
            },
            ["file_path", "content"],
        )),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    let first = screen(&mut app, 200, 60);
    assert!(
        first.contains("more rows"),
        "the line is drawn cut, or its time says nothing: {first}"
    );

    let cut = median_frame(&mut app, &[(200, 60)]);
    assert!(
        cut <= WRITE_BUDGET,
        "the median frame of a one-line write's question took {cut:?}, over {WRITE_BUDGET:?}"
    );

    app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
    let _ = screen(&mut app, 200, 60);
    let open = median_frame(&mut app, &[(200, 60)]);
    assert!(
        open <= WRITE_BUDGET,
        "the median frame of the same question under Ctrl+T took {open:?}, over \
         {WRITE_BUDGET:?}"
    );
}

/// How long one value of [`a_question_holding_a_huge_value_redraws_inside_the_write_budget`]
/// is: far more than any model writes into one call, which only a CLI that
/// is not the official one would send, and which must still not hold the
/// shell up a frame at a time.
const HUGE_VALUE_BYTES: usize = 24 * 1024 * 1024;

/// How long laying a question out may take where it first draws, or after a
/// key that changes how it is laid out: once, not with every tick, but the
/// key the operator pressed waits on it.
const LAYOUT_BUDGET: Duration = Duration::from_millis(250);

/// A permission question is drawn with every tick while it waits, and every
/// part of it — the tool's name, the reason, the target, the arguments by
/// key or as one string, a command, an edit, a write or an edit of millions
/// of short lines, in ASCII or not — may hold a value of any size the stream
/// carried. The frame has to cost the rows it shows.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_question_holding_a_huge_value_redraws_inside_the_write_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let huge = "word ".repeat(HUGE_VALUE_BYTES / 5);
    let lines = "-- pad\n".repeat(HUGE_VALUE_BYTES / 8);
    let script = "-- рад\n".repeat(HUGE_VALUE_BYTES / 10);
    let asks: Vec<(&str, Event)> = vec![
        (
            "an argument by key",
            ask(
                "mcp__db__query",
                serde_json::json!({ "sql": huge }),
                None,
                None,
                None,
            ),
        ),
        (
            "an argument of many lines",
            ask(
                "mcp__db__query",
                serde_json::json!({ "sql": lines }),
                None,
                None,
                None,
            ),
        ),
        (
            "the reason",
            ask(
                "mcp__db__query",
                serde_json::json!({ "sql": "SELECT 1" }),
                None,
                Some(&huge),
                None,
            ),
        ),
        (
            "the tool's name",
            ask(
                &format!("mcp__{huge}"),
                serde_json::json!({ "q": 1 }),
                None,
                None,
                None,
            ),
        ),
        (
            "the target",
            ask(
                "mcp__fs__read",
                serde_json::json!({ "path": huge }),
                Some(&huge),
                None,
                None,
            ),
        ),
        (
            "a command",
            ask(
                "Bash",
                serde_json::json!({ "command": huge }),
                Some(&huge),
                None,
                Some(niobe_core::Proposal::new(
                    niobe_core::Action::Command {
                        command: huge.clone(),
                    },
                    ["command"],
                )),
            ),
        ),
        (
            "an edit",
            ask(
                "Edit",
                serde_json::json!({ "file_path": "a.rs", "old_string": "x", "new_string": huge }),
                Some("a.rs"),
                None,
                Some(niobe_core::Proposal::new(
                    niobe_core::Action::Replace {
                        path: "a.rs".to_owned(),
                        old: "x".to_owned(),
                        new: huge.clone(),
                        every: false,
                    },
                    ["file_path", "old_string", "new_string"],
                )),
            ),
        ),
        (
            "a write of many lines",
            ask(
                "Write",
                serde_json::json!({ "file_path": "a.sql", "content": lines }),
                Some("a.sql"),
                None,
                Some(niobe_core::Proposal::new(
                    niobe_core::Action::Write {
                        path: "a.sql".to_owned(),
                        content: lines.clone(),
                        existed: Some(false),
                    },
                    ["file_path", "content"],
                )),
            ),
        ),
        (
            "a write of many lines in another script",
            ask(
                "Write",
                serde_json::json!({ "file_path": "a.sql", "content": script }),
                Some("a.sql"),
                None,
                Some(niobe_core::Proposal::new(
                    niobe_core::Action::Write {
                        path: "a.sql".to_owned(),
                        content: script.clone(),
                        existed: Some(false),
                    },
                    ["file_path", "content"],
                )),
            ),
        ),
        (
            "an edit of many lines",
            ask(
                "Edit",
                serde_json::json!({ "file_path": "a.sql", "old_string": "x", "new_string": format!("x\n{lines}") }),
                Some("a.sql"),
                None,
                Some(niobe_core::Proposal::new(
                    niobe_core::Action::Replace {
                        path: "a.sql".to_owned(),
                        old: "x".to_owned(),
                        new: format!("x\n{lines}"),
                        every: false,
                    },
                    ["file_path", "old_string", "new_string"],
                )),
            ),
        ),
    ];
    for (what, event) in asks {
        let mut app = running_session();
        app.apply(&event);
        for view in ["cut", "under Ctrl+T"] {
            let laid = Instant::now();
            let _ = screen(&mut app, 120, 40);
            let first = laid.elapsed();
            let frame = median_frame(&mut app, &[(120, 40)]);
            assert!(
                frame <= WRITE_BUDGET,
                "the median frame of a question with a huge value in {what}, {view}, took \
                 {frame:?}, over {WRITE_BUDGET:?}"
            );
            assert!(
                first <= LAYOUT_BUDGET,
                "laying out a question with a huge value in {what}, {view}, took {first:?}, \
                 over {LAYOUT_BUDGET:?}"
            );
            app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
        }
    }
}

/// A permission request for `tool` with `input`, and the target, reason and
/// proposal given.
fn ask(
    tool: &str,
    input: serde_json::Value,
    target: Option<&str>,
    reason: Option<&str>,
    proposal: Option<niobe_core::Proposal>,
) -> Event {
    Event::PermissionRequest {
        id: "huge".into(),
        tool: tool.to_owned(),
        input: input.to_string(),
        target: target.map(str::to_owned),
        proposal,
        reason: reason.map(str::to_owned),
        agent: None,
        no_standing_answer: false,
    }
}

/// A permission question for a command that writes a file of
/// [`WRITTEN_LINES`] lines through a heredoc is drawn with every tick while it
/// waits, and the file is in the command it draws: the frame has to cost the
/// rows it shows, not the file, cut and under Ctrl+T, as a write's does.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_question_for_a_hundred_thousand_line_command_redraws_inside_the_write_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let command = format!("cat > catalog/generated.ts <<'EOF'\n{}EOF", written_file());
    let mut app = running_session();
    app.apply(&Event::PermissionRequest {
        id: "heredoc".into(),
        tool: "Bash".to_owned(),
        input: serde_json::json!({ "command": command }).to_string(),
        target: Some(command.clone()),
        proposal: Some(niobe_core::Proposal::new(
            niobe_core::Action::Command {
                command: command.clone(),
            },
            ["command"],
        )),
        reason: None,
        agent: None,
        no_standing_answer: false,
    });
    let first = screen(&mut app, 200, 60);
    assert!(
        first.contains("more lines"),
        "the command is drawn cut, or its time says nothing: {first}"
    );

    let cut = median_frame(&mut app, &[(200, 60)]);
    assert!(
        cut <= WRITE_BUDGET,
        "the median frame of a {WRITTEN_LINES}-line command's question took {cut:?}, over \
         {WRITE_BUDGET:?}"
    );

    app.on_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
    let _ = screen(&mut app, 200, 60);
    let open = median_frame(&mut app, &[(200, 60)]);
    assert!(
        open <= WRITE_BUDGET,
        "the median frame of the same question under Ctrl+T took {open:?}, over \
         {WRITE_BUDGET:?}"
    );
}

/// A resize with a file of [`WRITTEN_LINES`] in the transcript lays its diff
/// out again at every width, and still redraws inside a frame.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_resize_redraws_a_hundred_thousand_line_write_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    app.show_every_call();
    for event in &write_of(&written_file()) {
        app.apply(event);
    }
    let _ = screen(&mut app, 200, 60);

    let median = median_frame(&mut app, &[(200, 60), (180, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median resized frame with a {WRITTEN_LINES}-line write at 200x60 took \
         {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// A file of [`WRITTEN_LINES`] lines, each different.
fn written_file() -> String {
    (1..=WRITTEN_LINES)
        .map(|n| format!("export const entry{n:06} = \"W/{n:06}\";\n"))
        .collect()
}

/// The events of a `Write` that created a file holding `written`: the call,
/// and the change it made, as the backend reports a file it created.
fn write_of(written: &str) -> Vec<Event> {
    let path = "catalog/generated.ts".to_owned();
    vec![
        Event::ToolCallStart {
            id: "write".into(),
            name: "Write".to_owned(),
            input: path.clone(),
            summary: Some(path.clone()),
            agent: None,
            touches: Vec::new(),
        },
        Event::ToolCallEnd {
            id: "write".into(),
            name: "Write".to_owned(),
            input: path.clone(),
            output: String::new(),
            bytes: written.len() as u64,
            outcome: niobe_core::event::ToolOutcome::Ok,
            summary: Some(path.clone()),
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        },
        Event::FileChange {
            path,
            added: Some(WRITTEN_LINES as u64),
            removed: Some(0),
            hunks: vec![niobe_core::diff::Hunk::created(written).expect("lines written")],
            scope: niobe_core::event::ChangeScope::Project,
        },
    ]
}

/// The redraw every tick makes while a turn is running, in every theme: the
/// long session of markdown replies, with the spinner under it moving.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_running_turn_redraws_inside_a_frame_budget_in_every_theme() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for theme in builtins() {
        for depth in [Depth::Sixteen, Depth::TrueColour] {
            let mut app = running_session().with_depth(depth).with_theme(theme);
            for _ in 0..LONG_SESSION_REPLIES {
                app.apply(&Event::UserMessage {
                    text: "What changed?".to_owned(),
                });
                app.apply(&Event::AssistantMessage {
                    text: MARKDOWN_REPLY.to_owned(),
                    agent: None,
                });
            }
            let mut app = at_work(app, Duration::from_secs(3));
            let _ = screen(&mut app, 200, 60);

            let median = median_frame(&mut app, &[(200, 60)]);

            assert!(
                median <= FRAME_BUDGET,
                "{} at {depth:?}: the median frame of a running turn at 200x60 took \
                 {median:?}, over the {FRAME_BUDGET:?} budget",
                theme.name
            );
        }
    }
}

/// Records owed for in a session that never settles — a transcript read in
/// with no money in it, a backend that never reports any — which the shell
/// values one record at a time, as the request each was, on every frame.
const OWED_RECORDS: usize = 10_000;

/// A metered session owing for [`OWED_RECORDS`] requests over two models,
/// with the Usage pane drawing each model's valued cost and the session's.
///
/// The price sheet here stands in for the ledger's, which this crate cannot
/// name: each record is looked up by its model and priced by its own prompt
/// against a long-context threshold, which is the work the ledger does per
/// record. Timed against the bundled table itself on the machine this was
/// written on (M2 Pro, release): one valuation of all 10,000 took 365 µs and
/// the frame 1.5 ms.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_session_owing_for_many_requests_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session().with_prices(Box::new(Tiered));
    app.apply(&Event::Billing {
        billing: niobe_core::event::Billing::Metered,
    });
    for n in 0..OWED_RECORDS as u64 {
        app.apply(&Event::Usage(niobe_core::event::Usage {
            input: 100 + n,
            output: 50,
            cache_read: 1_000 * (n % 300),
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: TIERED_MODELS[(n % 2) as usize].to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        }));
    }
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("~$"), "the owed tokens are valued: {frame}");

    let median = median_frame(&mut app, &[(200, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median frame owing for {OWED_RECORDS} requests at 200x60 took {median:?}, over \
         the {FRAME_BUDGET:?} budget"
    );
}

/// The models [`Tiered`] prices.
const TIERED_MODELS: [&str; 2] = ["claude-sonnet-4-5", "claude-opus-5"];

/// Prices a request as the ledger does: its model's rates, dearer past a
/// 200K prompt.
#[derive(Debug)]
struct Tiered;

impl niobe_tui::Prices for Tiered {
    fn estimate(&self, usage: &niobe_core::event::Usage) -> Option<f64> {
        let (input, output, read) = match TIERED_MODELS.iter().position(|m| *m == usage.model)? {
            0 => (3.0, 15.0, 0.3),
            _ => (5.0, 25.0, 0.5),
        };
        let prompt = usage.input + usage.cache_read + usage.cache_write;
        let dearer = if prompt > 200_000 { 2.0 } else { 1.0 };
        Some(
            dearer
                * (usage.input as f64 * input
                    + usage.output as f64 * output
                    + usage.cache_read as f64 * read)
                / 1e6,
        )
    }
}

/// The median time to draw one frame, cycling through `sizes`. A frame the scheduler took the core away
/// from says nothing about the drawing code, and a mean lets one such frame
/// push the whole figure over the budget. The median holds until half the
/// frames are slowed, which is what a slower drawing path does.
fn median_frame(app: &mut App, sizes: &[(u16, u16)]) -> Duration {
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let (width, height) = sizes[frame % sizes.len()];
            let started = Instant::now();
            let _ = screen(app, width, height);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    frames
        .get(FRAMES / 2)
        .copied()
        .expect("FRAMES frames were timed")
}

/// A working tree far larger than the pane can show: the Changes pane lists
/// every row it holds on every frame, because that is what tells it how far it
/// can be scrolled, and lays out the ones on screen. A big refactor is the
/// case that makes that expensive, so it is the case that is timed.
const BIG_WORKING_TREE: usize = 500;

#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_large_working_tree_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    let mut repo = app.repo().clone();
    repo.working = (0..BIG_WORKING_TREE)
        .map(|n| WorkingFile {
            path: format!("crates/niobe-{}/src/module_{n:03}.rs", n % 7),
            was: None,
            added: Some(n as u64),
            removed: Some(n as u64 / 3),
            new: false,
        })
        .collect();
    app.set_repo(repo);
    let _ = screen(&mut app, 200, 60);

    let median = median_frame(&mut app, &[(200, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median frame with {BIG_WORKING_TREE} changed files at 200x60 took \
         {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// A working tree of a directory nobody ignored yet — a package manager's
/// install, a build's output — where every file is new and the pane holds far
/// more rows than a screen: what a frame costs must not grow with them.
const HUGE_WORKING_TREE: usize = 50_000;

#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_huge_working_tree_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    let mut repo = app.repo().clone();
    repo.working = (0..HUGE_WORKING_TREE)
        .map(|n| WorkingFile {
            path: format!("node_modules/pkg-{:03}/lib/file_{n:05}.js", n / 64),
            was: None,
            added: Some(n as u64 % 400),
            removed: Some(0),
            new: true,
        })
        .collect();
    app.set_repo(repo);
    let _ = screen(&mut app, 200, 60);

    let median = median_frame(&mut app, &[(200, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median frame with {HUGE_WORKING_TREE} changed files at 200x60 took \
         {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// A session busy enough that the foot of the transcript has more sub-agents
/// at work than the third of a 60-row pane it may take holds, a row each,
/// each with the calls it has made so far, counted again on every frame.
const BUSY_AGENTS: usize = 24;

/// The calls each busy agent has made.
const BUSY_CALLS: usize = 40;

#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_session_busy_with_sub_agents_redraws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();

    for n in 0..BUSY_AGENTS {
        let agent: niobe_core::AgentId = format!("busy-{n}").into();
        app.apply(&Event::AgentSpawn {
            id: agent.clone(),
            parent: None,
            kind: None,
            label: format!("explorer-{n} → crates/niobe-core/src/session.rs"),
        });
        for call in 0..BUSY_CALLS {
            app.apply(&Event::ToolCallStart {
                id: format!("busy-{n}-{call}").into(),
                name: "Read".to_owned(),
                input: "{}".to_owned(),
                summary: Some(format!("src/file{call}.rs")),
                agent: Some(agent.clone()),
                touches: Vec::new(),
            });
        }
    }
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("more at work"), "{frame}");

    let median = median_frame(&mut app, &[(200, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median frame with {BUSY_AGENTS} agents of {BUSY_CALLS} calls each at 200x60 \
         took {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// Sub-agents a session spawned in [`a_few_running_agents_among_thousands_redraw_inside_a_frame_budget`],
/// and how many of them are still running.
const SPAWNED_IN_ALL: usize = 2_050;
const STILL_RUNNING: usize = 50;

/// The calls each of them made.
const CALLS_EACH: usize = 20;

/// The foot of the transcript says what each running sub-agent is doing and
/// how many calls it has made, on every frame. Finding those by looking
/// over every sub-agent's entry for each running agent took 46 ms a frame
/// for fifty running among two thousand.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_few_running_agents_among_thousands_redraw_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    for n in 0..SPAWNED_IN_ALL {
        app.apply(&Event::AgentSpawn {
            id: format!("p{n}").into(),
            parent: None,
            kind: Some("Explore".into()),
            label: format!("task {n}"),
        });
    }
    for call in 0..CALLS_EACH {
        for n in 0..SPAWNED_IN_ALL {
            let name = ["Read", "Grep"][call % 2].to_owned();
            app.apply(&Event::ToolCallStart {
                id: format!("p{n}-{call}").into(),
                name: name.clone(),
                input: "{}".into(),
                summary: Some("src/a.rs".into()),
                agent: Some(format!("p{n}").into()),
                touches: Vec::new(),
            });
            app.apply(&Event::ToolCallEnd {
                id: format!("p{n}-{call}").into(),
                name,
                input: "{}".into(),
                output: String::new(),
                bytes: 0,
                outcome: niobe_core::ToolOutcome::Ok,
                summary: None,
                exit_code: None,
                error: None,
                command: None,
                untrimmed: None,
                decided: None,
                images: Vec::new(),
            });
        }
    }
    for n in STILL_RUNNING..SPAWNED_IN_ALL {
        app.apply(&Event::AgentExit {
            id: format!("p{n}").into(),
            outcome: niobe_core::event::AgentOutcome::Completed,
        });
    }
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("] explore1 task 0"), "{frame}");

    let median = median_frame(&mut app, &[(200, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median frame with {STILL_RUNNING} of {SPAWNED_IN_ALL} agents running, \
         {CALLS_EACH} calls each, at 200x60 took {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// How many of the operator's commands
/// [`commands_printing_as_they_run_redraw_inside_a_frame_budget`] runs at once.
const PRINTING_COMMANDS: usize = 4;

/// What a running command printed is folded in each tick and drawn under
/// its row in the foot: four kibibytes of its end, as the binary hands it
/// over, of lines a kibibyte of wide characters long, which are cut to the
/// pane by cells on every frame. A fresh end is folded in for every command
/// before each frame, as a build printing steadily hands one.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn commands_printing_as_they_run_redraw_inside_a_frame_budget() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session().runs_commands();
    let mut ids = Vec::new();
    for n in 0..PRINTING_COMMANDS {
        for c in format!("!make build-{n}").chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        ids.extend(app.take_commands().into_iter().map(|(id, _)| id));
    }
    assert_eq!(ids.len(), PRINTING_COMMANDS);
    let line = "界".repeat(1024 / 3);
    let printing = |app: &mut App, frame: usize| {
        for id in &ids {
            let output = format!("{frame}{line}\n{line}\n{line}\n{frame}{line}\n");
            app.printing(niobe_tui::shell::Printing {
                id: id.clone(),
                bytes: 1024 * 1024,
                output,
            });
        }
    };
    printing(&mut app, 0);
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("│   0界 界"), "{frame}");

    let mut frames = timed_frames(&mut app, printing);
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median frame with {PRINTING_COMMANDS} commands printing as they run, a fresh end \
         of each folded in before it, at 200x60 took {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// How many sub-agents the shorter run of
/// [`sub_agents_spawned_live_fold_in_time_linear_in_their_number`] spawns;
/// the longer spawns four times as many.
const SPAWNED: usize = 1_000;

/// A stream that spawns thousands of sub-agents folds each spawn in as it
/// arrives, on the loop's thread, and the tags their rows carry can change
/// with every spawn: an agent of a kind already running numbers the first.
/// Working every tag out again at each spawn, and renaming every row, made
/// 2,000 spawns take 2.7 s and 8,000 take 45 s. Four times the agents have
/// to take about four times as long, not sixteen.
///
/// Each agent makes a call, so its row is named, and a third of them are of
/// one kind and number one another; the fastest of eleven runs of each size
/// is compared, as for keys read together.
#[test]
#[cfg_attr(debug_assertions, ignore = "a fold is timed in an optimised build")]
fn sub_agents_spawned_live_fold_in_time_linear_in_their_number() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let (short, long) = (0..TYPINGS).fold((Duration::MAX, Duration::MAX), |(short, long), _| {
        (
            short.min(spawning(SPAWNED)),
            long.min(spawning(4 * SPAWNED)),
        )
    });

    let ratio = long.as_secs_f64() / short.as_secs_f64().max(f64::EPSILON);
    assert!(
        ratio < 8.0,
        "{SPAWNED} sub-agents spawned live took {short:?} and four times as many {long:?}: \
         {ratio:.1} times as long, where linear is 4 and quadratic 16"
    );
}

/// How long `agents` sub-agents, each spawned and making one call, take to
/// fold in live, one event at a time as the loop folds them.
fn spawning(agents: usize) -> Duration {
    let events: Vec<Event> = (0..agents)
        .flat_map(|n| {
            let id: niobe_core::AgentId = format!("agent-{n}").into();
            let kind = match n % 3 {
                0 => "explore".to_owned(),
                _ => format!("kind{n} engineer"),
            };
            [
                Event::AgentSpawn {
                    id: id.clone(),
                    parent: None,
                    kind: Some(kind),
                    label: format!("task {n}"),
                },
                Event::ToolCallStart {
                    id: format!("call-{n}").into(),
                    name: "Read".to_owned(),
                    input: "{}".to_owned(),
                    summary: Some(format!("src/file{n}.rs")),
                    agent: Some(id),
                    touches: Vec::new(),
                },
            ]
        })
        .collect();
    let mut app = App::new(niobe_tui::app::Repo::default());
    let started = Instant::now();
    for event in &events {
        app.apply(event);
    }
    let took = started.elapsed();
    assert_eq!(app.agents().len(), agents, "every agent was spawned");
    took
}

/// The length of the shorter line [`keys_read_together_type_a_long_line_in_time_linear_in_its_length`]
/// types; the longer is four times it.
const TYPED_LINE: usize = 5_000;

/// How many times each line is typed. The fastest of them is the one compared.
const TYPINGS: usize = 11;

/// Keys the terminal hands over in one read — a paste it did not bracket —
/// go into the composer as one insert. The composer's editor lays its whole
/// text out again after every edit, so the same line put in a key at a time
/// costs its length once per key: 10 000 characters took 1.4 s that way.
/// Four times the line has to take about four times as long, not sixteen.
///
/// The fastest typing of each line is compared rather than the median: load
/// on the machine only ever adds time, so the fastest is the one it touched
/// least. The two lines are typed in turn, so a burst of load falls on both.
/// With every core of an M2 Pro kept busy, the median of five put the ratio
/// anywhere up to 18; the fastest of eleven kept it between 3.9 and 6.
#[test]
fn keys_read_together_type_a_long_line_in_time_linear_in_its_length() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let (short, long) = (0..TYPINGS).fold((Duration::MAX, Duration::MAX), |(short, long), _| {
        (
            short.min(typing(TYPED_LINE)),
            long.min(typing(4 * TYPED_LINE)),
        )
    });

    let ratio = long.as_secs_f64() / short.as_secs_f64().max(f64::EPSILON);
    assert!(
        ratio < 8.0,
        "{TYPED_LINE} characters read together took {short:?} and four times as many \
         {long:?}: {ratio:.1} times as long, where linear is 4 and quadratic 16"
    );
}

/// How long a paste may take to reach the composer. Longer than a frame: the
/// composer's editor lays out the whole of what it holds after an edit, and
/// in this debug build that is about 25 ms for 100 KB of one line, where the
/// release binary takes about 4.
const PASTE_BUDGET: Duration = Duration::from_millis(50);

/// A line pasted whole reaches the composer without a pause the operator
/// would notice, as long as the composer holds.
#[test]
#[cfg_attr(debug_assertions, ignore = "a paste is timed in an optimised build")]
fn a_line_as_long_as_the_composer_holds_pasted_lands_inside_the_paste_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let text = typed_line(COMPOSER_CAP);

    let mut times: Vec<Duration> = (0..FRAMES)
        .map(|_| {
            let mut app = running_session();
            let _ = screen(&mut app, 200, 60);
            let started = Instant::now();
            app.on_paste(&text);
            let took = started.elapsed();
            assert_eq!(
                app.composer().lines()[0].len(),
                COMPOSER_CAP,
                "the paste did not land whole, so its time says nothing"
            );
            took
        })
        .collect();
    times.sort_unstable();
    let median = times[FRAMES / 2];

    assert!(
        median <= PASTE_BUDGET,
        "a {COMPOSER_CAP}-byte one-line paste took {median:?} to land, over the \
         {PASTE_BUDGET:?} budget"
    );
}

/// A key typed into a prompt as long as the composer holds lands, and the
/// frame after it is drawn, inside a frame. The composer's editor lays out
/// the whole of what it holds again after every edit, which is what
/// [`COMPOSER_CAP`] is set by: a megabyte on one line took 90 ms a key.
#[test]
#[cfg_attr(debug_assertions, ignore = "a key is timed in an optimised build")]
fn a_key_typed_into_a_prompt_at_the_composer_cap_lands_and_draws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    app.on_paste(&typed_line(COMPOSER_CAP - FRAMES));
    let _ = screen(&mut app, 200, 60);

    let mut times: Vec<Duration> = (0..FRAMES)
        .map(|_| {
            let started = Instant::now();
            app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    assert_eq!(
        app.composer().lines()[0].len(),
        COMPOSER_CAP,
        "every key landed, or their times say nothing"
    );
    times.sort_unstable();
    let median = times[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "a key typed into a {COMPOSER_CAP}-byte line took {median:?} to land and draw, over \
         the {FRAME_BUDGET:?} budget"
    );
}

/// The same with forty images attached to the prompt and one more being read,
/// whose tile moves with every frame: what is drawn above the prompt is found
/// by reading the whole of it.
#[test]
#[cfg_attr(debug_assertions, ignore = "a key is timed in an optimised build")]
fn a_key_typed_into_a_full_prompt_under_its_images_lands_and_draws_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    let at = |frame: usize| {
        let since = Duration::from_millis(1_000 + 33 * frame as u64);
        Some(niobe_tui::clock::Stamp::new(
            std::time::UNIX_EPOCH + since,
            None,
        ))
    };
    let mut app = running_session()
        .with_depth(Depth::TrueColour)
        .with_theme(niobe_tui::theme::cyber());
    app.tick(now, at(0));
    for _ in 0..40 {
        app.fetched(niobe_tui::images::Fetched {
            source: niobe_tui::images::Source::Clipboard,
            image: Ok(sharp_image()),
        });
    }
    app.on_paste("");
    let typed = app.composed().len();
    app.on_paste(&typed_line(COMPOSER_CAP - FRAMES - typed));
    let drawn = screen(&mut app, 200, 60);
    // Each of the newest is 24 columns and the tile 18, in a row of halves.
    assert!(
        drawn.contains(&format!("#40 {}      {}", "▀".repeat(24), "▀".repeat(18))),
        "the newest of them, then the tile:\n{drawn}"
    );

    let mut times: Vec<Duration> = (1..=FRAMES)
        .map(|frame| {
            let started = Instant::now();
            app.tick(now, at(frame));
            app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    assert_eq!(app.composed().len(), COMPOSER_CAP, "every key landed");
    times.sort_unstable();
    let median = times[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "a key typed into a full prompt under forty images took {median:?} to land and draw, \
         over the {FRAME_BUDGET:?} budget"
    );
}

/// How long a line of `length` characters takes to type into the composer,
/// read from the terminal all at once.
fn typing(length: usize) -> Duration {
    let keys: Vec<KeyEvent> = typed_line(length)
        .chars()
        .map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
        .collect();
    let mut app = running_session();
    // Drawn once, so the composer knows its width and wraps what is typed
    // into it, as it does in a session.
    let _ = screen(&mut app, 200, 60);
    let started = Instant::now();
    app.on_keys_read(
        &keys,
        Arrival {
            at: started,
            alone: false,
        },
    );
    let took = started.elapsed();
    assert_eq!(
        app.composer()
            .lines()
            .first()
            .map(|line| line.chars().count()),
        Some(length),
        "the line did not reach the composer whole"
    );
    took
}

/// Prose of `length` characters on one line: words of six letters.
fn typed_line(length: usize) -> String {
    (0..length)
        .map(|n| if n % 7 == 6 { ' ' } else { 'a' })
        .collect()
}

/// A repository as large as any the list under an `@` word has to rank.
const LISTED_FILES: usize = 200_000;

/// The list under an `@` word, open over a very large repository: every
/// frame draws it, so what ranking the listed files costs is what a frame
/// costs, and it is ranked once for the text typed rather than on every one.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn the_file_list_under_an_at_redraws_inside_a_frame_budget_over_a_large_repository() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    let mut repo = app.repo().clone();
    repo.files = (0..LISTED_FILES)
        .map(|n| format!("crates/part_{}/src/file{n}.rs", n % 97))
        .collect();
    app.set_repo(repo);
    app.on_paste("look @file12");
    assert!(
        !app.mention_files().0.is_empty(),
        "the list is open, or its frame would time nothing"
    );
    let _ = screen(&mut app, 200, 60);

    let median = median_frame(&mut app, &[(200, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "the median frame with the @ list open over {LISTED_FILES} files at 200x60 took \
         {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// Prompts in a repository's history that has been used for a long while.
const REMEMBERED_PROMPTS: usize = 20_000;

/// Sessions those prompts were sent in.
const REMEMBERED_SESSIONS: usize = 400;

/// A repository's history as long as [`REMEMBERED_PROMPTS`], each prompt about
/// two kilobytes and no two alike, with the history dialog open on `view`.
fn session_remembering_many_prompts(sessions_view: bool) -> App {
    use niobe_tui::history::{Past, PastPrompt, PastSession, Target};

    let mut app = running_session().remembers();
    let target = |n: usize| Target::Recorded(format!("{}", n % REMEMBERED_SESSIONS + 1));
    let body = "Refactor the catalog fetcher so a 304 answers from the cache. ".repeat(32);
    app.set_past(Past {
        prompts: (0..REMEMBERED_PROMPTS)
            .map(|n| PastPrompt {
                text: format!("Prompt {n}: {body}"),
                at: None,
                session: target(n),
            })
            .collect(),
        sessions: (0..REMEMBERED_SESSIONS)
            .map(|n| PastSession {
                target: target(n),
                last: None,
                first_prompt: None,
                title: None,
                open_elsewhere: false,
            })
            .collect(),
        unread: None,
    });
    app.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    if sessions_view {
        app.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    }
    let _ = screen(&mut app, 120, 30);
    app
}

/// The median time a key in the history dialog takes to land and the frame
/// after it to draw, over keys that filter it, unfilter it and move its
/// cursor. The filter is a letter no prompt holds, so every prompt is read
/// to the end to find that.
fn median_history_key(app: &mut App) -> Duration {
    let keys = [
        KeyCode::Char('x'),
        KeyCode::Backspace,
        KeyCode::Down,
        KeyCode::Down,
    ];
    let mut times: Vec<Duration> = (0..FRAMES)
        .map(|n| {
            let started = Instant::now();
            app.on_key(KeyEvent::new(keys[n % keys.len()], KeyModifiers::NONE));
            let _ = screen(app, 120, 30);
            started.elapsed()
        })
        .collect();
    times.sort_unstable();
    times[FRAMES / 2]
}

/// The history dialog over a history of [`REMEMBERED_PROMPTS`]: each key
/// filters or moves through every prompt there is, and has to land and be
/// drawn inside a frame.
#[test]
#[cfg_attr(debug_assertions, ignore = "a key is timed in an optimised build")]
fn a_key_in_the_history_dialog_over_twenty_thousand_prompts_lands_and_draws_inside_a_frame_budget()
{
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = session_remembering_many_prompts(false);
    let frame = screen(&mut app, 120, 30);
    assert!(
        frame.contains("Prompt 0: Refactor"),
        "the history is listed, or the keys time nothing:\n{frame}"
    );

    let median = median_history_key(&mut app);

    assert!(
        median <= FRAME_BUDGET,
        "a key in the history dialog over {REMEMBERED_PROMPTS} prompts took {median:?} to \
         land and draw, over the {FRAME_BUDGET:?} budget"
    );
}

/// The same history listed by session: each session's prompts are searched
/// by the filter, so a key has the same prompts to go through.
#[test]
#[cfg_attr(debug_assertions, ignore = "a key is timed in an optimised build")]
fn a_key_in_the_history_dialogs_sessions_over_twenty_thousand_prompts_lands_and_draws_inside_a_frame_budget()
 {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = session_remembering_many_prompts(true);
    let frame = screen(&mut app, 120, 30);
    assert!(
        frame.contains("#1 "),
        "the sessions are listed, or the keys time nothing:\n{frame}"
    );

    let median = median_history_key(&mut app);

    assert!(
        median <= FRAME_BUDGET,
        "a key in the history dialog's sessions over {REMEMBERED_PROMPTS} prompts took \
         {median:?} to land and draw, over the {FRAME_BUDGET:?} budget"
    );
}

/// How large a page the read-whole dialog is timed reading: a megabyte.
const LARGE_PAGE: usize = 1 << 20;

/// A page of a megabyte is opened in the dialog the overview and a commit
/// are read in, and paged through: what is wrapped is what is on screen, so
/// the frame costs a screenful whether the megabyte is short lines or one
/// line of minified JSON. Each frame is a key and the draw after it: opening
/// the page, or a page down through it.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_megabyte_page_opens_and_pages_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let lines = "x".repeat(99) + "\n";
    for (shape, page) in [
        ("short lines", lines.repeat(LARGE_PAGE / lines.len())),
        ("one line", "{\"k\":1},".repeat(LARGE_PAGE / 8)),
    ] {
        let mut app = running_session();
        let _ = screen(&mut app, 200, 60);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        let mut frames: Vec<Duration> = (0..FRAMES)
            .map(|frame| {
                let started = Instant::now();
                if frame % 8 == 0 {
                    app.on_key(key(KeyCode::Esc));
                    app.perform(niobe_tui::menu::Action::Overview);
                    app.set_overview(&page);
                } else {
                    app.on_key(key(KeyCode::PageDown));
                }
                let _ = screen(&mut app, 200, 60);
                started.elapsed()
            })
            .collect();
        assert!(app.detail().is_some(), "the page is open");
        frames.sort_unstable();
        let median = frames[FRAMES / 2];
        let slowest = frames[FRAMES - 1];

        assert!(
            median <= FRAME_BUDGET,
            "{shape}: the median frame reading a {LARGE_PAGE}-byte page took {median:?}, \
             over the {FRAME_BUDGET:?} budget"
        );
        assert!(
            slowest <= FRAME_BUDGET * 2,
            "{shape}: the slowest frame, opening the page, took {slowest:?}"
        );
    }
}

/// How large a prompt the history dialog is timed showing: a megabyte, as a
/// log pasted into a `claude` session read in here is.
const LARGE_PROMPT: usize = 1 << 20;

/// An earlier session asked a megabyte, and the history dialog's cursor
/// rests on it, in its prompts and in its sessions: what is wrapped of it is
/// what fits under the list, so the frame costs a screenful whether the
/// megabyte is short lines, one line of ASCII or one line of another script.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_megabyte_prompt_under_the_history_dialogs_cursor_draws_inside_a_frame_budget() {
    use niobe_tui::history::{Past, PastPrompt, PastSession, Target};

    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let lines = "error: the fetch failed at line 42 of the log\n";
    let shapes = [
        ("short lines", lines.repeat(LARGE_PROMPT / lines.len())),
        ("one line", "word ".repeat(LARGE_PROMPT / 5)),
        ("one line of Cyrillic", "журнал ".repeat(LARGE_PROMPT / 13)),
    ];
    for (shape, body) in shapes {
        for sessions_view in [false, true] {
            let mut app = running_session().remembers();
            let earlier = Target::Recorded("1".to_owned());
            app.set_past(Past {
                prompts: vec![PastPrompt {
                    text: format!("megabyte {body}"),
                    at: None,
                    session: earlier.clone(),
                }],
                sessions: vec![PastSession {
                    target: earlier,
                    last: None,
                    first_prompt: None,
                    title: None,
                    open_elsewhere: false,
                }],
                unread: None,
            });
            let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
            app.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
            if sessions_view {
                app.on_key(key(KeyCode::Tab));
            }
            for c in "megabyte".chars() {
                app.on_key(key(KeyCode::Char(c)));
            }
            let frame = screen(&mut app, 120, 30);
            assert!(
                frame.contains("megabyte"),
                "{shape}: the prompt is under the cursor, or nothing is timed:\n{frame}"
            );

            let mut frames: Vec<Duration> = (0..FRAMES)
                .map(|_| {
                    let started = Instant::now();
                    let _ = screen(&mut app, 120, 30);
                    started.elapsed()
                })
                .collect();
            frames.sort_unstable();
            let median = frames[FRAMES / 2];

            assert!(
                median <= FRAME_BUDGET,
                "{shape}, sessions {sessions_view}: the median frame with a {LARGE_PROMPT}-byte \
                 prompt under the history dialog's cursor took {median:?}, over the \
                 {FRAME_BUDGET:?} budget"
            );
        }
    }
}

/// Replies in the transcript [`an_export_of_a_long_session_lands_inside_a_frame_budget`]
/// copies, each [`MARKDOWN_REPLY`] under a prompt: a working day's session.
const EXPORTED_REPLIES: usize = 2000;

/// The transcript copied to the clipboard from a long session. It is laid
/// out already, so the copy costs a walk over its lines; it is made on the
/// draw path, between two frames, so it has to fit in one.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn an_export_of_a_long_session_lands_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    for _ in 0..EXPORTED_REPLIES {
        app.apply(&Event::UserMessage {
            text: "What changed?".to_owned(),
        });
        app.apply(&Event::AssistantMessage {
            text: MARKDOWN_REPLY.to_owned(),
            agent: None,
        });
    }
    let _ = screen(&mut app, 200, 60);

    let mut exports: Vec<Duration> = (0..FRAMES)
        .map(|_| {
            let started = Instant::now();
            app.perform(niobe_tui::menu::Action::Export);
            let handoffs = app.take_handoffs();
            let elapsed = started.elapsed();
            assert!(
                matches!(handoffs.as_slice(), [niobe_tui::desktop::Handoff::Copy(text)] if text.contains("What changed?")),
                "the transcript is copied: {handoffs:?}"
            );
            elapsed
        })
        .collect();
    exports.sort_unstable();
    let median = exports[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median export of {EXPORTED_REPLIES} markdown replies took {median:?}, over the \
         {FRAME_BUDGET:?} budget"
    );
}

/// Drag events past an edge of the transcript in
/// [`a_selection_across_a_long_session_is_copied_inside_a_frame_budget`]:
/// each scrolls the pane a line, and these are more than the transcript of
/// [`EXPORTED_REPLIES`] replies has, so the selection runs from one end of it
/// to the other.
const DRAGS_PAST_THE_EDGE: usize = 200_000;

/// A drag that selects the whole transcript of a long session, scrolling it
/// as it goes, let go: the text is copied on the draw path, between two
/// frames, so it has to fit in one.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_selection_across_a_long_session_is_copied_inside_a_frame_budget() {
    use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    for _ in 0..EXPORTED_REPLIES {
        app.apply(&Event::UserMessage {
            text: "What changed?".to_owned(),
        });
        app.apply(&Event::AssistantMessage {
            text: MARKDOWN_REPLY.to_owned(),
            agent: None,
        });
    }
    let mouse = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let mut copies: Vec<Duration> = (0..FRAMES)
        .map(|copy| {
            let frame = screen(&mut app, 200, 60);
            // From the tail up past the top, then from the top down past the
            // bottom, so each copy runs the length of the transcript.
            let upwards = copy % 2 == 0;
            let rows: Vec<(usize, &str)> = frame
                .lines()
                .enumerate()
                .filter(|(_, line)| line.contains("What changed?"))
                .collect();
            let (row, line) = match upwards {
                true => rows.last(),
                false => rows.first(),
            }
            .copied()
            .expect("a prompt is on screen");
            let byte = line
                .find("What changed?")
                .expect("the line was found by it");
            let column = u16::try_from(line[..byte].chars().count()).expect("200 wide");
            let row = u16::try_from(row).expect("60 high");
            let past = match upwards {
                true => 0,
                false => 59,
            };
            app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row));
            for _ in 0..DRAGS_PAST_THE_EDGE {
                app.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), column, past));
            }
            let started = Instant::now();
            app.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), column, past));
            let handoffs = app.take_handoffs();
            let elapsed = started.elapsed();
            assert!(
                matches!(
                    handoffs.as_slice(),
                    [niobe_tui::desktop::Handoff::Copy(text)]
                        if text.matches("What changed?").count() + 1 >= EXPORTED_REPLIES
                ),
                "the whole transcript is copied"
            );
            elapsed
        })
        .collect();
    copies.sort_unstable();
    let median = copies[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median copy of a selection across {EXPORTED_REPLIES} markdown replies took \
         {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// How large a memory file the Memory view is timed reading: the most the
/// binary reads of one, a mebibyte.
const LARGE_MEMORY: usize = 1 << 20;

/// A memory file as large as the binary reads is opened with Enter in the
/// Memory view and paged through: what is wrapped is what is on screen, so
/// the frame costs a screenful whether the mebibyte is short lines or one
/// line. Each frame is a key and the draw after it: opening the file, or a
/// page down through it.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_mebibyte_memory_file_opens_and_pages_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let lines = "- run the gate before every commit, and say what it found\n";
    let shapes = [
        ("short lines", lines.repeat(LARGE_MEMORY / lines.len())),
        ("one line", "word ".repeat(LARGE_MEMORY / 5)),
    ];
    for (shape, text) in shapes {
        let mut app = running_session();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.on_key(key(KeyCode::F(8)));
        assert!(app.take_memory_request(), "F8 asked for no read");
        app.set_memory(vec![niobe_tui::MemoryFile {
            scope: niobe_tui::memory::Scope::Project,
            path: "CLAUDE.md".to_owned(),
            named: "CLAUDE.md".to_owned(),
            depth: 0,
            bytes: Some(text.len() as u64),
            text: Some(text),
            note: None,
            editable: None,
        }]);
        app.on_key(key(KeyCode::Enter));
        let _ = screen(&mut app, 200, 60);

        let mut frames: Vec<Duration> = (0..FRAMES)
            .map(|frame| {
                let started = Instant::now();
                if frame % 8 == 0 {
                    app.on_key(key(KeyCode::Esc));
                    app.on_key(key(KeyCode::Enter));
                } else {
                    app.on_key(key(KeyCode::PageDown));
                }
                let _ = screen(&mut app, 200, 60);
                started.elapsed()
            })
            .collect();
        assert!(
            app.memory().is_some_and(|view| view.reading().is_some()),
            "{shape}: the file is open, or nothing is timed"
        );
        frames.sort_unstable();
        let median = frames[FRAMES / 2];

        assert!(
            median <= FRAME_BUDGET,
            "{shape}: the median frame reading a {LARGE_MEMORY}-byte memory file took \
             {median:?}, over the {FRAME_BUDGET:?} budget"
        );
    }
}

/// Paths a large repository lists: as many as a monorepo with a vendored
/// dependency tree holds, which the Editor's tree and quick open go through.
const EDITOR_FILES: usize = 50_000;

/// The running session with the Editor on screen over a repository listing
/// [`EDITOR_FILES`] files in nested directories, every one of them changed
/// in the working tree — the most a folded directory's mark has to look
/// through.
fn editor_over_a_large_repository() -> App {
    let mut app = running_session();
    let mut repo = app.repo().clone();
    repo.files = (0..EDITOR_FILES)
        .map(|n| {
            format!(
                "vendor/pkg-{:03}/src/part-{:02}/file_{n:05}.rs",
                n / 500,
                n / 50 % 10
            )
        })
        .collect();
    repo.working = repo
        .files
        .iter()
        .map(|path| WorkingFile {
            path: path.clone(),
            was: None,
            added: Some(1),
            removed: Some(0),
            new: true,
        })
        .collect();
    app.set_repo(repo);
    app.perform(niobe_tui::menu::Action::Screen(
        niobe_tui::screen::Screen::Editor,
    ));
    app
}

/// A search of the repository answered with the most lines it lists, a
/// thousand, each a long line of a file of the large repository, and the
/// frames after it while the cursor walks the list: the search ran off the
/// loop, and what lands is laid out only for the rows on screen.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_search_of_the_repository_answered_with_a_thousand_lines_lists_them_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    app.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
    app.on_paste("value");
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let search = app.take_searches().pop().expect("a search was asked for");
    let files: Vec<String> = app.repo().files.iter().take(1_000).cloned().collect();
    let answer = niobe_tui::Searched {
        id: search.id,
        matches: Ok(files
            .iter()
            .enumerate()
            .map(|(at, path)| niobe_tui::Match {
                path: path.clone(),
                line: at + 1,
                text: format!("let value_{at} = \"{}\"; // value", "x".repeat(2_000)),
            })
            .collect()),
        files: files.iter().map(|path| (path.clone(), None)).collect(),
        cut: true,
    };
    let _ = screen(&mut app, 200, 60);
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let started = Instant::now();
            match frame {
                0 => app.set_searched(answer.clone()),
                _ => app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            }
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("1000 lines in 1000 files"), "{frame}");
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median frame of a search answered with a thousand lines took {median:?}, over the \
         {FRAME_BUDGET:?} budget"
    );
}

/// A PHP file of lines each a brace repeated to the most the highlighter
/// reads of a line — the grammar the lexers' linear check found dearest per
/// byte — paged through a screen at a time, so every row on screen is a
/// line not highlighted before.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_page_of_the_dearest_lines_to_highlight_is_drawn_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = running_session();
    let mut repo = app.repo().clone();
    repo.files = vec!["page.php".to_owned()];
    app.set_repo(repo);
    app.perform(niobe_tui::menu::Action::Screen(
        niobe_tui::screen::Screen::Editor,
    ));
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    app.on_paste("page.php");
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let line = "{".repeat(niobe_tui::syntax::MAX_LINE_BYTES - 64);
    let source: String = (0..2_000).map(|_| format!("{line}\n")).collect();
    for asked in app.take_file_requests() {
        app.set_opened(niobe_tui::Opened {
            version: None,
            content: niobe_tui::Content::of(&asked, source.clone().into_bytes()),
            path: asked,
        });
    }
    let _ = screen(&mut app, 200, 60);
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|_| {
            let started = Instant::now();
            app.on_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("page.php"), "{frame}");
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median frame paging through lines dearest to highlight took {median:?}, over the \
         {FRAME_BUDGET:?} budget"
    );
}

/// A read of the repository whose working tree of [`EDITOR_FILES`] changed
/// files moved — one more line in one of them — handed to the shell with the
/// Editor on screen, and the frame after it: what the shell keeps of the
/// working tree built where it was read.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_working_tree_of_fifty_thousand_changed_files_that_moved_is_taken_in_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    let _ = screen(&mut app, 200, 60);
    let listed = app.repo().clone();
    let mut moved = listed.clone();
    if let Some(file) = moved.working.first_mut() {
        file.added = Some(2);
    }
    let reads = [
        niobe_tui::app::Repo::indexed(moved),
        niobe_tui::app::Repo::indexed(listed),
    ];
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let read = reads[frame % 2].clone();
            let started = Instant::now();
            app.set_repo(read);
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median frame after a working tree of fifty thousand files moved took {median:?}, \
         over the {FRAME_BUDGET:?} budget"
    );
}

/// A read of the repository whose list of [`EDITOR_FILES`] files gained or
/// lost one, handed to the shell with the Editor on screen, and the frame
/// after it: the list as the reader hands it over, its index built where
/// it was read, and the tree's cursor on the row it was on.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_list_of_fifty_thousand_files_that_changed_is_taken_in_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    app.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let before = screen(&mut app, 200, 60);
    let listed = app.repo().clone();
    let mut grown = listed.clone();
    grown.files.push("vendor/zz-new.rs".to_owned());
    let reads = [
        niobe_tui::app::Repo::indexed(grown),
        niobe_tui::app::Repo::indexed(listed),
    ];
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let read = reads[frame % 2].clone();
            let started = Instant::now();
            app.set_repo(read);
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    app.set_repo(reads[1].clone());
    let after = screen(&mut app, 200, 60);
    assert_eq!(
        after, before,
        "the tree's cursor stays on the row it was on"
    );
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median frame after a list of fifty thousand files changed took {median:?}, over \
         the {FRAME_BUDGET:?} budget"
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn the_editors_tree_of_fifty_thousand_files_redraws_and_moves_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    let _ = screen(&mut app, 200, 60);
    let folded = median_frame(&mut app, &[(200, 60)]);
    // Every directory opened: the tree's rows are every file.
    for _ in 0..2_000 {
        app.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|_| {
            let started = Instant::now();
            app.on_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    let moving = frames[FRAMES / 2];

    assert!(
        folded <= FRAME_BUDGET && moving <= FRAME_BUDGET,
        "the Editor's tree of {EDITOR_FILES} files took {folded:?} a frame folded and \
         {moving:?} a page down opened, over the {FRAME_BUDGET:?} budget"
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_key_typed_into_quick_open_over_fifty_thousand_paths_lands_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    let _ = screen(&mut app, 200, 60);
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let started = Instant::now();
            match frame % 2 {
                0 => app.on_key(KeyEvent::new(KeyCode::Char('9'), KeyModifiers::NONE)),
                _ => app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            }
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median key typed into quick open over {EDITOR_FILES} paths took {median:?}, \
         over the {FRAME_BUDGET:?} budget"
    );
}

/// Calls at work at once over [`EDITOR_FILES`]: more than any session runs,
/// each marking a file of the tree the Editor looks up for every row.
const CALLS_AT_WORK: usize = 2_000;

/// The sub-agents those calls are shared among.
const AGENTS_AT_WORK: usize = 20;

/// The sub-agents those calls are shared among where each runs one: a row
/// of the Editor's Agents pane each, every one asking the fold for its
/// newest call in flight.
const MANY_AGENTS_AT_WORK: usize = 1_999;

#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn two_thousand_calls_at_work_over_fifty_thousand_files_redraw_the_editor_inside_a_frame_budget() {
    calls_at_work_redraw_the_editor_inside_a_frame_budget(AGENTS_AT_WORK);
}

/// The same calls, nearly each a sub-agent's own: the Agents pane is built
/// again whenever where they work moves, and finding each agent's newest
/// call by looking over every call in flight took 57 ms a frame.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn two_thousand_calls_of_as_many_agents_redraw_the_editor_inside_a_frame_budget() {
    calls_at_work_redraw_the_editor_inside_a_frame_budget(MANY_AGENTS_AT_WORK);
}

/// [`CALLS_AT_WORK`] calls over [`EDITOR_FILES`] files, shared among
/// `agents` sub-agents and the session's own, redrawn in the Editor with a
/// call started or ended before each frame.
fn calls_at_work_redraw_the_editor_inside_a_frame_budget(agents: usize) {
    use niobe_core::{Touch, TouchKind};

    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    let files = app.repo().files.clone();
    app.apply(&Event::UserMessage {
        text: "go".to_owned(),
    });
    for n in 0..agents {
        app.apply(&Event::AgentSpawn {
            id: format!("worker-{n}").into(),
            parent: None,
            kind: Some(format!("worker{n}")),
            label: format!("work on part {n}"),
        });
    }
    let kinds = [TouchKind::Read, TouchKind::Search, TouchKind::Edit];
    for n in 0..CALLS_AT_WORK {
        let path = files[n * (files.len() / CALLS_AT_WORK)].clone();
        app.apply(&Event::ToolCallStart {
            id: format!("call-{n}").into(),
            name: "Read".to_owned(),
            input: "{}".to_owned(),
            summary: Some(path.clone()),
            agent: (n % (agents + 1) != 0).then(|| format!("worker-{}", n % agents).into()),
            touches: vec![Touch {
                path,
                kind: kinds[n % kinds.len()],
            }],
        });
    }
    // Every directory opened, so the rows on screen are files at work.
    for _ in 0..40 {
        app.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains(" Agents "), "{frame}");
    assert!(frame.contains('»'), "{frame}");

    // A call starts or ends before every frame, so each one builds the
    // marks again from the fold, as a busy session makes it.
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let id: niobe_core::ToolCallId = "toggled".into();
            let event = match frame % 2 {
                0 => Event::ToolCallStart {
                    id,
                    name: "Read".to_owned(),
                    input: "{}".to_owned(),
                    summary: Some(files[1].clone()),
                    agent: None,
                    touches: vec![Touch {
                        path: files[1].clone(),
                        kind: TouchKind::Read,
                    }],
                },
                _ => Event::ToolCallEnd {
                    id,
                    name: "Read".to_owned(),
                    input: String::new(),
                    output: String::new(),
                    bytes: 0,
                    outcome: niobe_core::ToolOutcome::Ok,
                    summary: None,
                    exit_code: None,
                    error: None,
                    command: None,
                    untrimmed: None,
                    decided: None,
                    images: Vec::new(),
                },
            };
            let started = Instant::now();
            app.apply(&event);
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median Editor frame with {CALLS_AT_WORK} calls of {agents} agents at work over \
         {EDITOR_FILES} files, an event folded before each, took {median:?}, over the \
         {FRAME_BUDGET:?} budget"
    );
}

/// How many directories deep a path an agent names is, in
/// [`a_call_naming_a_path_two_hundred_thousand_directories_deep_redraws_the_editor_inside_a_frame_budget`]:
/// a path no system opens, which a model can name all the same.
const DEEP_PATH_DIRECTORIES: usize = 200_000;

/// The Editor while a call naming a path [`DEEP_PATH_DIRECTORIES`] deep
/// starts or ends before every frame, a change the session made under the
/// same path folded in first: every directory above it kept apart would be
/// gigabytes, and a frame that built them would take minutes.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_call_naming_a_path_two_hundred_thousand_directories_deep_redraws_the_editor_inside_a_frame_budget()
 {
    use niobe_core::{ChangeScope, Touch, TouchKind};

    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    let deep = format!("{}deep.rs", "a/".repeat(DEEP_PATH_DIRECTORIES));
    app.apply(&Event::UserMessage {
        text: "go".to_owned(),
    });
    app.apply(&Event::FileChange {
        path: deep.clone(),
        added: Some(1),
        removed: Some(0),
        hunks: Vec::new(),
        scope: ChangeScope::Project,
    });
    let _ = screen(&mut app, 200, 60);

    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let id: niobe_core::ToolCallId = "deep".into();
            let event = match frame % 2 {
                0 => Event::ToolCallStart {
                    id,
                    name: "Edit".to_owned(),
                    input: "{}".to_owned(),
                    summary: None,
                    agent: None,
                    touches: vec![Touch {
                        path: deep.clone(),
                        kind: TouchKind::Edit,
                    }],
                },
                _ => Event::ToolCallEnd {
                    id,
                    name: "Edit".to_owned(),
                    input: String::new(),
                    output: String::new(),
                    bytes: 0,
                    outcome: niobe_core::ToolOutcome::Ok,
                    summary: None,
                    exit_code: None,
                    error: None,
                    command: None,
                    untrimmed: None,
                    decided: None,
                    images: Vec::new(),
                },
            };
            let started = Instant::now();
            app.apply(&event);
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median Editor frame with a call naming a path {DEEP_PATH_DIRECTORIES} directories \
         deep folded before each took {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// Events that move nothing the Editor marks folded between frames.
const QUIET_EVENTS: usize = 2_000;

/// The Editor of the two thousand calls at work, while the agent's words
/// stream: [`QUIET_EVENTS`] fragments of its reply folded before each frame,
/// none of which moves where a call works, so no frame builds the marks or
/// the agents at work again.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn words_streaming_under_two_thousand_calls_at_work_redraw_the_editor_inside_a_frame_budget() {
    use niobe_core::{Touch, TouchKind};

    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    let files = app.repo().files.clone();
    app.apply(&Event::UserMessage {
        text: "go".to_owned(),
    });
    for n in 0..CALLS_AT_WORK {
        let path = files[n * (files.len() / CALLS_AT_WORK)].clone();
        app.apply(&Event::ToolCallStart {
            id: format!("call-{n}").into(),
            name: "Read".to_owned(),
            input: "{}".to_owned(),
            summary: Some(path.clone()),
            agent: None,
            touches: vec![Touch {
                path,
                kind: TouchKind::Read,
            }],
        });
    }
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains(" Agents "), "{frame}");

    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|_| {
            for _ in 0..QUIET_EVENTS {
                app.apply(&Event::AssistantDelta {
                    text: "a word ".to_owned(),
                });
            }
            let started = Instant::now();
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median Editor frame with {CALLS_AT_WORK} calls at work, {QUIET_EVENTS} fragments \
         of a reply folded before each, took {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// A file as long as a generated parser, in a language the highlighter reads,
/// with a block comment opened near its top and closed near its end, so a
/// frame anywhere in it starts inside the comment.
fn hundred_thousand_line_source() -> String {
    let mut source = String::from("fn first() {}\n/*\n");
    for n in 0..100_000 {
        source.push_str(&format!(
            "let value_{n} = \"{n}\"; // a line of the file\tand a tab\n"
        ));
    }
    source.push_str("*/\nfn last() {}\n");
    source
}

#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_hundred_thousand_line_file_in_the_editor_scrolls_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    let path = app.repo().files[0].clone();
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    for asked in app.take_file_requests() {
        assert_eq!(asked, path);
        app.set_opened(niobe_tui::Opened {
            version: None,
            content: niobe_tui::Content::of(&asked, hundred_thousand_line_source().into_bytes()),
            path: asked,
        });
    }
    let _ = screen(&mut app, 200, 60);
    let keys = [
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL),
    ];
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let started = Instant::now();
            app.on_key(keys[frame % keys.len()]);
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median frame scrolling a 100,000-line file took {median:?}, over the \
         {FRAME_BUDGET:?} budget"
    );
}

/// The file of [`hundred_thousand_line_source`] with a decision on every
/// tenth line — ten thousand parts marked, the most a Logos answer lists —
/// scrolled, and then edited at its top, which carries every mark down
/// before the frame after the key.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_hundred_thousand_line_file_marked_with_decisions_scrolls_and_takes_keys_inside_a_frame_budget()
{
    use niobe_tui::logos::{Answer, Asked, FileMarks, PartMark, Standing};

    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    for asked in app.take_file_requests() {
        app.set_opened(niobe_tui::Opened {
            version: None,
            content: niobe_tui::Content::of(&asked, hundred_thousand_line_source().into_bytes()),
            path: asked,
        });
    }
    let asked: Vec<String> = app
        .take_logos_asks()
        .into_iter()
        .filter_map(|asked| match asked {
            Asked::Marks(path) => Some(path),
            Asked::Structure(_) | Asked::Level(_) | Asked::Part(_) | Asked::Withdraw(_) => None,
        })
        .collect();
    assert_eq!(
        asked.len(),
        1,
        "the file's marks are asked for once: {asked:?}"
    );
    let path = asked.first().expect("one file's marks were asked for");
    let parts = (0..10_000)
        .map(|n| PartMark {
            part: format!("cargo a . a/value_{n}."),
            first: 3 + n * 10,
            last: 3 + n * 10,
            standing: Standing {
                decisions: 1,
                rules: u64::from(n % 2 == 0),
                theirs: u64::from(n % 3 == 0),
            },
        })
        .collect();
    app.logos_answered(Answer::Marks {
        path: path.clone(),
        read: Ok(FileMarks {
            parts,
            ..FileMarks::default()
        }),
    });
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains('◆') && frame.contains('◇'), "{frame}");
    let scroll = [
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL),
    ];
    let mut scrolled = timed_frames(&mut app, |app, frame| {
        app.on_key(scroll[frame % scroll.len()]);
    });
    app.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
    let mut typed = timed_frames(&mut app, |app, frame| {
        let key = match frame % 2 {
            0 => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            _ => KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        };
        app.on_key(key);
    });

    for (frames, did) in [(&mut scrolled, "scrolled"), (&mut typed, "edited")] {
        frames.sort_unstable();
        let median = frames[FRAMES / 2];
        assert!(
            median <= FRAME_BUDGET,
            "the median frame of a 100,000-line file with 10,000 parts marked, {did}, took \
             {median:?}, over the {FRAME_BUDGET:?} budget"
        );
    }
}

/// [`FRAMES`] frames of `app` at 200 by 60, each timed from `step` handed the
/// frame's number to the frame drawn.
fn timed_frames(app: &mut App, mut step: impl FnMut(&mut App, usize)) -> Vec<Duration> {
    (0..FRAMES)
        .map(|frame| {
            let started = Instant::now();
            step(app, frame);
            let _ = screen(app, 200, 60);
            started.elapsed()
        })
        .collect()
}

/// A key typed into the middle of the file of [`hundred_thousand_line_source`],
/// over five mebibytes, and a Backspace taking it out again: each changes a
/// line among a hundred thousand, which is recorded to undo, and the frame
/// after it highlights the rows on screen from where the edit left the
/// highlighter standing, not from the top.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_key_typed_into_a_file_of_megabytes_lands_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let source = hundred_thousand_line_source();
    assert!(source.len() > 4 * 1024 * 1024, "{} bytes", source.len());
    for asked in app.take_file_requests() {
        app.set_opened(niobe_tui::Opened {
            version: None,
            content: niobe_tui::Content::of(&asked, source.clone().into_bytes()),
            path: asked,
        });
    }
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    app.on_paste(":50000");
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
    let _ = screen(&mut app, 200, 60);
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let started = Instant::now();
            match frame % 2 {
                0 => app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
                _ => app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            }
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("50000"), "the middle of the file: {frame}");
    assert!(frame.contains("unsaved") || frame.contains('●'), "{frame}");
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median frame after a key typed into a file of five mebibytes took {median:?}, \
         over the {FRAME_BUDGET:?} budget"
    );
}

/// A key typed into the file of [`hundred_thousand_line_source`] where the
/// session wrote it whole, so every line of it carries the session's mark:
/// what an edit moved is carried with it, never held against every line of
/// the file again.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_key_typed_into_a_file_the_session_wrote_whole_lands_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let source = hundred_thousand_line_source();
    for asked in app.take_file_requests() {
        app.apply(&Event::FileChange {
            path: asked.clone(),
            added: Some(source.lines().count() as u64),
            removed: Some(0),
            hunks: vec![niobe_core::diff::Hunk::created(&source).expect("lines written")],
            scope: niobe_core::event::ChangeScope::Project,
        });
        app.set_opened(niobe_tui::Opened {
            version: None,
            content: niobe_tui::Content::of(&asked, source.clone().into_bytes()),
            path: asked,
        });
    }
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    app.on_paste(":50000");
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    app.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
    let before = screen(&mut app, 200, 60);
    assert!(
        before.contains("▌ 50000"),
        "every line is the session's: {before}"
    );
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let started = Instant::now();
            match frame % 2 {
                0 => app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                _ => app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            }
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("unsaved") || frame.contains('●'), "{frame}");
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median frame after a key typed into a file of a hundred thousand lines the session \
         wrote whole took {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// A key typed into the search of the file of [`hundred_thousand_line_source`]
/// that matches nowhere in it, so each key reads every line: a line that
/// cannot hold the query is passed over by its bytes before anything of it
/// is laid out.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_key_typed_into_the_editors_search_of_a_hundred_thousand_lines_lands_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    for asked in app.take_file_requests() {
        app.set_opened(niobe_tui::Opened {
            version: None,
            content: niobe_tui::Content::of(&asked, hundred_thousand_line_source().into_bytes()),
            path: asked,
        });
    }
    app.on_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    for c in "nowhere".chars() {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("not found"), "{frame}");
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let started = Instant::now();
            match frame % 2 {
                0 => app.on_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
                _ => app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
            }
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median key typed into the search of a 100,000-line file took {median:?}, over \
         the {FRAME_BUDGET:?} budget"
    );
}

/// A file of a hundred thousand rules drawn in dashes — `// ` and 77 of
/// them, the last `tail` where one is given — and the median key typed into
/// its search after forty dashes that makes the query match nowhere: every
/// line holds the query's first forty characters at nearly every place, so
/// a search that compares the query again from each place the line could
/// hold it reads each line once for each of the query's characters.
fn a_key_typed_into_the_editors_search_of_rules_of_dashes(tail: &str) -> Duration {
    let mut app = editor_over_a_large_repository();
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let rule = format!("// {}{tail}\n", "-".repeat(77 - tail.chars().count()));
    let source = rule.repeat(100_000);
    for asked in app.take_file_requests() {
        app.set_opened(niobe_tui::Opened {
            version: None,
            content: niobe_tui::Content::of(&asked, source.clone().into_bytes()),
            path: asked,
        });
    }
    app.on_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    app.on_paste(&"-".repeat(40));
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|_| {
            let started = Instant::now();
            app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
            let _ = screen(&mut app, 200, 60);
            let took = started.elapsed();
            app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
            took
        })
        .collect();
    app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    let frame = screen(&mut app, 200, 60);
    assert!(frame.contains("not found"), "{frame}");
    frames.sort_unstable();
    frames[FRAMES / 2]
}

/// A key typed into the search of a file of rules of dashes, plain ASCII,
/// whose lines are compared by their bytes.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_key_typed_into_the_editors_search_of_lines_of_one_repeated_character_lands_inside_a_frame_budget()
 {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let median = a_key_typed_into_the_editors_search_of_rules_of_dashes("");

    assert!(
        median <= FRAME_BUDGET,
        "the median key typed into the search of 100,000 rules of dashes took {median:?}, over \
         the {FRAME_BUDGET:?} budget"
    );
}

/// The same with an `é` ending each rule, so that every line is read by its
/// characters, lowercased, rather than by its bytes.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_key_typed_into_the_editors_search_of_lines_of_one_repeated_character_and_an_accent_lands_inside_a_frame_budget()
 {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let median = a_key_typed_into_the_editors_search_of_rules_of_dashes("é");

    assert!(
        median <= FRAME_BUDGET,
        "the median key typed into the search of 100,000 rules of dashes ending in an accent \
         took {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}

/// A minified bundle: one line of four megabytes, which the Editor lays out
/// only the start of, so a key and the frame after it cost what a line of
/// that start does rather than what the whole line would.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_four_megabyte_line_in_the_editor_moves_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let line = "var a=function(b){return b*2};".repeat(140_000);
    for asked in app.take_file_requests() {
        app.set_opened(niobe_tui::Opened {
            version: None,
            content: niobe_tui::Content::of("min.js", line.clone().into_bytes()),
            path: asked,
        });
    }
    let _ = screen(&mut app, 200, 60);
    let keys = [KeyCode::Right, KeyCode::End, KeyCode::Left, KeyCode::Home];
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|frame| {
            let started = Instant::now();
            app.on_key(KeyEvent::new(keys[frame % keys.len()], KeyModifiers::NONE));
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median key on a {}-byte line took {median:?}, over the {FRAME_BUDGET:?} budget",
        line.len()
    );
}

/// The parts of the level the Logos view is timed on: as many as a crate's
/// modules or a package's files, which Logos still draws as boxes.
const LOGOS_PARTS: usize = 40;

/// A level of `parts` parts as Logos answers it: drawn as boxes eight to a
/// row, each using the one under it, or, past what Logos draws, as the matrix
/// of their uses.
fn logos_level(parts: usize, drawn: bool) -> niobe_tui::logos::Level {
    use niobe_tui::logos::{Boxes, Drawing, Level, LevelPart, Matrix, Placed, Route, Totals};
    let name = |n: usize| format!("src/module_{n:04}");
    let drawing = if drawn {
        let at = |n: usize| {
            (
                u32::try_from(n % 8).expect("eight to a row") * 18,
                u32::try_from(n / 8).expect("a few rows") * 6,
            )
        };
        Drawing::Boxes(Boxes {
            columns: 8 * 18,
            rows: u32::try_from(parts.div_ceil(8) * 6).expect("a few rows"),
            boxes: (0..parts)
                .map(|n| Placed {
                    part: name(n),
                    column: at(n).0,
                    row: at(n).1,
                    width: 16,
                    height: 3,
                })
                .collect(),
            lines: (0..parts.saturating_sub(8))
                .map(|n| {
                    let (column, row) = at(n);
                    Route {
                        rises: false,
                        cells: vec![(column + 8, row + 3), (column + 8, row + 5)],
                    }
                })
                .collect(),
        })
    } else {
        Drawing::Matrix(Matrix {
            why: "too many parts to draw".to_owned(),
            parts: (0..parts).map(name).collect(),
            uses: (0..parts)
                .map(|row| {
                    (0..parts)
                        .map(|column| u64::from(row == column + 1))
                        .collect()
                })
                .collect(),
        })
    };
    Level {
        at: "src".to_owned(),
        parts: (0..parts)
            .map(|n| LevelPart {
                part: name(n),
                name: format!("module_{n:04}"),
                kind: "file".to_owned(),
                children: 3,
                totals: Totals {
                    tokens: u64::try_from(n).expect("a small count") * 1_000,
                    cache_read: 0,
                    lines: Some(u64::try_from(n % 7).expect("a small count")),
                    fixes: Some(0),
                    decisions: u64::try_from(n % 3).expect("a small count"),
                },
            })
            .collect(),
        left_out: 0,
        drawing,
    }
}

/// A part's facets as long as Logos' answer holds them: decisions, types of
/// work and models enough to fill the panel past the screen.
fn logos_facets(part: &str) -> niobe_tui::logos::Facets {
    use niobe_tui::logos::{Decided, Edits, Facets, ModelTokens, Whose, WorkRow};
    Facets {
        part: part.to_owned(),
        kind: "file".to_owned(),
        decisions: (0..20)
            .map(|n| Decided {
                record: format!("{n:064}.md"),
                what: format!("Decision {n}: keep the parser's state apart from the drawing, so a frame lays out nothing it read before."),
                why: Some("A frame redraws on every key.".to_owned()),
                by: "an agent, claude-opus-5-6".to_owned(),
                at: "2026-12-24T23:50:05.052Z".to_owned(),
                whose: Whose::Yours,
                committed: true,
                superseded_by_others: 0,
            })
            .collect(),
        decisions_total: 40,
        work: ["feature", "fix", "refactor", "test", "docs", "chore", "unknown"]
            .iter()
            .map(|work| WorkRow {
                work: (*work).to_owned(),
                commits: 12,
                added: 340,
                removed: 120,
            })
            .collect(),
        commits_read: 200,
        commits_in_all: 5_000,
        work_unread: None,
        tokens: ["claude-opus-5-6", "claude-sonnet-5-5", "claude-haiku-5-5"]
            .iter()
            .map(|model| ModelTokens {
                model: (*model).to_owned(),
                input: 12_000,
                output: 34_000,
                cache_write: 56_000,
                cache_read: 789_000,
            })
            .collect(),
        tokens_unread: None,
        agents: Edits {
            edits: 30,
            counted: 28,
            added: 400,
            removed: 90,
        },
    }
}

/// The Logos view open over a repository listing [`EDITOR_FILES`] files, on
/// `level`, with what it asks answered at once.
fn logos_over_a_large_repository(level: niobe_tui::logos::Level) -> App {
    let mut app = editor_over_a_large_repository();
    app.perform(niobe_tui::menu::Action::Screen(
        niobe_tui::screen::Screen::Logos,
    ));
    app.logos_answered(niobe_tui::logos::Answer::Structure {
        at: Vec::new(),
        read: Err("not read here".to_owned()),
    });
    app.on_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
    let _ = app.take_logos_asks();
    app.logos_answered(niobe_tui::logos::Answer::Level {
        at: None,
        read: Ok(level),
    });
    answer_logos(&mut app);
    app
}

/// Every part the view asked for, answered.
fn answer_logos(app: &mut App) {
    for asked in app.take_logos_asks() {
        if let niobe_tui::logos::Asked::Part(part) = asked {
            app.logos_answered(niobe_tui::logos::Answer::Part {
                read: Ok(logos_facets(&part)),
                part,
            });
        }
    }
}

#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_logos_level_of_forty_parts_over_fifty_thousand_files_redraws_and_moves_inside_a_frame_budget()
{
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = logos_over_a_large_repository(logos_level(LOGOS_PARTS, true));
    let first = screen(&mut app, 200, 60);
    assert!(
        first.contains("module_0001") && first.contains("Decision 0"),
        "the level and the part's facets are what is timed:\n{first}"
    );
    let still = median_frame(&mut app, &[(200, 60), (180, 60)]);
    // Each arrow lands on a part not read yet, so each frame takes in its
    // facets too.
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|_| {
            let started = Instant::now();
            app.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
            answer_logos(&mut app);
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    let moving = frames[FRAMES / 2];

    assert!(
        still <= FRAME_BUDGET && moving <= FRAME_BUDGET,
        "a Logos level of {LOGOS_PARTS} parts over {EDITOR_FILES} files took {still:?} a \
         frame and {moving:?} a frame with an arrow, over the {FRAME_BUDGET:?} budget"
    );
}

/// A structure of as many components as Logos draws, each with what it is
/// for in its box and using every one after it, so the panel's bars are as
/// many as they can be.
fn logos_structure(components: usize) -> niobe_tui::logos::Structure {
    use niobe_tui::logos::{Boxes, Component, Drawing, Placed, Structure, Uses};
    let name = |n: usize| format!("component_{n:02}");
    let at = |n: usize| u32::try_from(n).expect("a few components");
    Structure {
        at: Vec::new(),
        said: "named in .logos/structure.toml".to_owned(),
        components: (0..components)
            .map(|n| Component {
                name: name(n),
                kind: "component".to_owned(),
                purpose: Some("Keeps one thing the others ask it for. ".repeat(4)),
                label: vec![
                    name(n),
                    "Keeps one thing the".to_owned(),
                    "others ask it for".to_owned(),
                ],
                holds: (0..50).map(|file| format!("src/{n}/{file}.rs")).collect(),
                more_held: 1_200,
                part: None,
                files: 1_250,
                opens: true,
                tokens: 1_000 * u64::from(at(n)),
                cache_read: 0,
                lines: Some(7),
            })
            .collect(),
        links: (0..components)
            .flat_map(|from| (from + 1..components).map(move |to| (from, to)))
            .map(|(from, to)| Uses {
                from: name(from),
                to: name(to),
                uses: 12,
            })
            .collect(),
        tests: 900,
        unfit: Vec::new(),
        left_out: 0,
        drawing: Drawing::Boxes(Boxes {
            columns: 8 * 26,
            rows: at(components.div_ceil(8)) * 7,
            boxes: (0..components)
                .map(|n| Placed {
                    part: name(n),
                    column: at(n % 8) * 26,
                    row: at(n / 8) * 7,
                    width: 24,
                    height: 5,
                })
                .collect(),
            lines: Vec::new(),
        }),
    }
}

#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_structure_of_forty_components_redraws_and_moves_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = editor_over_a_large_repository();
    app.perform(niobe_tui::menu::Action::Screen(
        niobe_tui::screen::Screen::Logos,
    ));
    app.logos_answered(niobe_tui::logos::Answer::Structure {
        at: Vec::new(),
        read: Ok(logos_structure(LOGOS_PARTS)),
    });
    app.on_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    let first = screen(&mut app, 200, 60);
    assert!(
        first.contains("others ask it for") && first.contains("Uses"),
        "the components and the panel are what is timed:\n{first}"
    );
    let mut frames: Vec<Duration> = (0..FRAMES)
        .map(|_| {
            let started = Instant::now();
            app.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
            let _ = screen(&mut app, 200, 60);
            started.elapsed()
        })
        .collect();
    frames.sort_unstable();
    let moving = frames[FRAMES / 2];

    assert!(
        moving <= FRAME_BUDGET,
        "a structure of {LOGOS_PARTS} components took {moving:?} a frame with an arrow, over the \
         {FRAME_BUDGET:?} budget"
    );
}

/// The parts of the largest level the view is timed on: a root Logos answers
/// at its largest budget, too many to draw, which it sends as a matrix.
const LOGOS_LISTED: usize = 2_000;

#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_logos_level_too_large_to_draw_is_listed_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut app = logos_over_a_large_repository(logos_level(LOGOS_LISTED, false));
    let first = screen(&mut app, 200, 60);
    assert!(
        first.contains("module_0000"),
        "the level listed is what is timed:\n{first}"
    );
    let median = median_frame(&mut app, &[(200, 60), (180, 60)]);

    assert!(
        median <= FRAME_BUDGET,
        "a Logos level of {LOGOS_LISTED} parts listed took {median:?} a frame, over the \
         {FRAME_BUDGET:?} budget"
    );
}

/// Pictures the agent read in a long session, each a thumbnail as large as
/// one is kept.
const PICTURES_READ: usize = 400;

/// A session that read [`PICTURES_READ`] pictures, each drawn under its call
/// in cells of its own colours, resized each frame so every picture is laid
/// out again.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_session_of_pictures_resizes_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let median = resized_pictures(largest_thumbnail(), niobe_tui::Drawing::Halves);

    assert!(
        median <= FRAME_BUDGET,
        "the median resized frame of {PICTURES_READ} pictures at 200x60 took {median:?}, over \
         the {FRAME_BUDGET:?} budget"
    );
}

/// The same session on a terminal that draws the pictures' own pixels, each
/// kept as a terminal is sent it.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_session_of_sharp_pictures_resizes_inside_a_frame_budget() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let median = resized_pictures(sharp_picture(), niobe_tui::Drawing::Pixels);

    assert!(
        median <= FRAME_BUDGET,
        "the median resized frame of {PICTURES_READ} sharp pictures at 200x60 took {median:?}, \
         over the {FRAME_BUDGET:?} budget"
    );
}

/// An image open in the Editor, filling its pane both ways a terminal draws
/// one, resized each frame so that the picture is shrunk to it again.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn an_image_open_in_the_editor_resizes_inside_a_frame_budget() {
    use niobe_tui::Drawing;

    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // The pane is 153 by 56, which 960 by 480 pixels fill to 153 by 38 in
    // halves, and to the 107 by 27 cells of nine across in their own.
    for (drawing, drawn, cells) in [
        (Drawing::Halves, '▀', 153 * 38),
        (Drawing::Pixels, '\u{10eeee}', 107 * 27),
    ] {
        let mut app = editor_over_a_large_repository()
            .with_pictures(drawing)
            .with_depth(Depth::TrueColour)
            .with_theme(niobe_tui::theme::cyber());
        app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        for asked in app.take_file_requests() {
            app.set_opened(niobe_tui::Opened {
                version: None,
                content: niobe_tui::Content::of(&asked, wide_png()),
                path: asked,
            });
        }
        let frame = screen(&mut app, 200, 60);
        assert_eq!(frame.matches(drawn).count(), cells, "{frame}");

        let median = median_frame(&mut app, &[(200, 60), (180, 60)]);

        assert!(
            median <= FRAME_BUDGET,
            "the median resized frame of an image open in the Editor at 200x60 took {median:?} \
             drawn by {drawing:?}, over the {FRAME_BUDGET:?} budget"
        );
    }
}

/// A thumbnail as large as one is kept, no two neighbours alike.
fn largest_thumbnail() -> niobe_core::thumbnail::Thumbnail {
    let side = usize::from(niobe_core::thumbnail::MAX_SIDE);
    let rgba: String = (0..side * side)
        .map(|at| format!("{:02x}{:02x}{:02x}ff", at % 251, at % 241, at % 239))
        .collect();
    serde_json::from_str(&format!(
        r#"{{"width":{side},"height":{side},"rgba":"{rgba}"}}"#
    ))
    .expect("a record of the largest thumbnail reads back")
}

/// The median frame of a session that read [`PICTURES_READ`] of `picture`,
/// resized before each.
fn resized_pictures(
    picture: niobe_core::thumbnail::Thumbnail,
    drawing: niobe_tui::Drawing,
) -> std::time::Duration {
    let mut app = running_session()
        .with_pictures(drawing)
        .with_depth(Depth::TrueColour)
        .with_theme(niobe_tui::theme::cyber());
    for at in 0..PICTURES_READ {
        let id = format!("toolu_shot{at}");
        let input = format!(r#"{{"file_path":"/repo/shots/{at}.png"}}"#);
        app.apply(&Event::ToolCallStart {
            id: id.as_str().into(),
            name: "Read".to_owned(),
            input: input.clone(),
            summary: None,
            agent: None,
            touches: Vec::new(),
        });
        app.apply(&Event::ToolCallEnd {
            id: id.as_str().into(),
            name: "Read".to_owned(),
            input,
            output: String::new(),
            bytes: 9_216,
            outcome: niobe_core::event::ToolOutcome::Ok,
            summary: None,
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: vec![picture.clone()],
        });
    }
    let _ = screen(&mut app, 200, 60);

    median_frame(&mut app, &[(200, 60), (180, 60)])
}

/// The operator's shell running a full-screen program in the Terminal view
/// at 200×60: every cell coloured and styled, a CJK character on every row,
/// and a whole new screen heard before each frame, as a program that redraws
/// on every key hands one.
#[test]
#[cfg_attr(debug_assertions, ignore = "a frame is timed in an optimised build")]
fn a_full_screen_program_in_the_terminal_view_redraws_inside_a_frame_budget() {
    use niobe_tui::console::{Cell, Colour, Screen, State};

    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let screen_at = |frame: usize| -> Screen {
        let rows = (0..59)
            .map(|row| {
                let mut cells: Vec<Cell> = (0..200)
                    .map(|column| Cell {
                        text: char::from(
                            b'!' + u8::try_from((row + column + frame) % 90).unwrap_or(0),
                        )
                        .to_string(),
                        fg: Colour::Indexed(u8::try_from((column + frame) % 256).unwrap_or(0)),
                        bg: Colour::Rgb(
                            u8::try_from(row * 4 % 256).unwrap_or(0),
                            u8::try_from(column % 256).unwrap_or(0),
                            u8::try_from(frame % 256).unwrap_or(0),
                        ),
                        bold: column % 3 == 0,
                        underline: column % 5 == 0,
                        ..Cell::default()
                    })
                    .collect();
                cells[10] = Cell {
                    text: "界".to_owned(),
                    ..Cell::default()
                };
                cells[11] = Cell::default();
                cells
            })
            .collect();
        Screen {
            rows,
            cursor: Some((3, 4)),
            title: "vim".to_owned(),
            state: State::Running,
            ..Screen::default()
        }
    };
    let mut app = running_session();
    app.perform(niobe_tui::menu::Action::Screen(
        niobe_tui::screen::Screen::Terminal,
    ));
    app.console_heard(screen_at(0));
    let _ = screen(&mut app, 200, 60);

    let mut frames = timed_frames(&mut app, |app, frame| app.console_heard(screen_at(frame)));
    frames.sort_unstable();
    let median = frames[FRAMES / 2];

    assert!(
        median <= FRAME_BUDGET,
        "the median Terminal view frame at 200x60 took {median:?}, over the {FRAME_BUDGET:?} budget"
    );
}
