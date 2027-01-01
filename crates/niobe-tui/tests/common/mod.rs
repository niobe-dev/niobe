// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The session the shell tests draw, and the helper that draws it.
//!
//! Shared by the snapshot tests and the frame-budget test. They are separate
//! test binaries so that no frame is timed while the snapshot tests draw
//! hundreds of frames on the same cores.
//!
//! The events are written here rather than taken from a recording: these tests
//! are about where things land on screen, and a fixture that drifts would make
//! the pictures drift with it.

// Each of the two binaries that include this module compiles its own copy and
// uses the part of it that it needs: the frame-budget test times frames and
// never asks what colour they came out.
#![allow(
    dead_code,
    reason = "shared by two test binaries, neither of which uses all of it"
)]

use niobe_core::TestRunRecord;
use niobe_core::diff::{Hunk, Line as DiffLine};
use niobe_core::event::{
    AgentId, AgentOutcome, Backend, Billing, Context, Event, Mode, PermissionDecision, SessionMeta,
    TokenCounts, ToolOutcome, Usage, UsageWindow, UsageWindows,
};
use std::time::{Duration, Instant, UNIX_EPOCH};

use niobe_tui::app::{App, Repo, WorkingFile};
use niobe_tui::clock::Clock;
use niobe_tui::ui;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::style::{Color, Style};

/// One finished MCP call, which is all the tools section reads: an end with a
/// name, a size and an outcome.
fn mcp_call(name: &str, bytes: u64, outcome: ToolOutcome) -> Event {
    Event::ToolCallEnd {
        id: name.into(),
        name: name.to_owned(),
        input: "{}".to_owned(),
        output: String::new(),
        bytes,
        outcome,
        summary: None,
        exit_code: None,
        error: None,
        command: None,
        untrimmed: None,
        decided: None,
        images: Vec::new(),
    }
}

/// A `Read` of `path` that started, for a run of them to end together.
fn read_started(id: &str, path: &str) -> Event {
    Event::ToolCallStart {
        id: id.into(),
        name: "Read".to_owned(),
        input: path.to_owned(),
        summary: Some(path.to_owned()),
        agent: None,
        touches: Vec::new(),
    }
}

/// The end of a `Read` of `path` that returned `bytes`.
fn read_ended(id: &str, path: &str, bytes: u64) -> Event {
    Event::ToolCallEnd {
        id: id.into(),
        name: "Read".to_owned(),
        input: path.to_owned(),
        output: String::new(),
        bytes,
        outcome: ToolOutcome::Ok,
        summary: Some(path.to_owned()),
        exit_code: None,
        error: None,
        command: None,
        untrimmed: None,
        decided: None,
        images: Vec::new(),
    }
}

fn session_events() -> Vec<Event> {
    vec![
        Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "default".to_owned(),
            model: Some("opus-5".to_owned()),
            backend_session: None,
        }),
        // A plan, as the Claude bridge reports a claude.ai login once a turn
        // has said which API served it.
        Event::Billing {
            billing: Billing::Plan,
        },
        Event::ModeSelected { mode: Mode::Ask },
        Event::UserMessage {
            text: "add etag support to the catalog fetcher so we stop re-downloading \
                   unchanged manifests"
                .to_owned(),
        },
        Event::AssistantMessage {
            text: "Reading catalog/fetch.ts and its callers first. Two call sites, one \
                   test file."
                .to_owned(),
            agent: None,
        },
        // Three reads started together, as a model asks for them in one
        // message: the run the transcript folds into one group.
        read_started("t1", "catalog/fetch.ts"),
        read_started("t1b", "catalog/cache.ts"),
        read_started("t1c", "tests/fetch.test.ts"),
        read_ended("t1", "catalog/fetch.ts", 7_412),
        read_ended("t1b", "catalog/cache.ts", 3_210),
        read_ended("t1c", "tests/fetch.test.ts", 5_020),
        Event::Usage(Usage {
            input: 2_100,
            output: 180,
            cache_read: 18_400,
            cache_write: 900,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: "opus-5".to_owned(),
            cost_usd: Some(0.04),
            settles_model: Some(false),
            fast: false,
        }),
        // The prompt that request sent: its input, reads and writes.
        Event::Context(Context {
            tokens: 2_100 + 18_400 + 900,
            model: "opus-5".to_owned(),
            window: Some(200_000),
        }),
        // A plan profile: the windows are what this session is metered
        // against, so they are in the Usage pane where a budget would be.
        // Both resets are a fixed distance ahead of [`READ_AT`], the moment
        // the shell reads this recording at, so the times the pane draws are
        // the same on every machine and in every month.
        Event::UsageWindows(UsageWindows {
            five_hour: Some(UsageWindow {
                utilization: 0.62,
                resets_at: Some(READ_AT + 2 * 3_600 + 59 * 60),
            }),
            seven_day: Some(UsageWindow {
                utilization: 0.18,
                resets_at: Some(READ_AT + 4 * 86_400 + 79 * 60),
            }),
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        }),
        Event::AgentSpawn {
            id: "a1".into(),
            parent: None,
            kind: Some("test-writer".to_owned()),
            label: "test-writer: Cover tests/fetch.test.ts".to_owned(),
        },
        Event::AgentSpawn {
            id: "a2".into(),
            parent: None,
            kind: Some("reviewer".to_owned()),
            label: "reviewer: Review catalog/cache.ts".to_owned(),
        },
        // What each agent reported about itself, each leaving something out,
        // so the pictures carry an agent with no step and one with no model
        // as well as one with everything.
        Event::AgentProgress {
            id: "a1".into(),
            model: Some("claude-sonnet-5".to_owned()),
            context_tokens: Some(18_300),
            latest: Some("Reading tests/stream.rs".to_owned()),
        },
        Event::AgentProgress {
            id: "a2".into(),
            model: Some("claude-haiku-4-5-20251001".to_owned()),
            context_tokens: Some(4_100),
            latest: None,
        },
        Event::AgentExit {
            id: "a2".into(),
            outcome: AgentOutcome::Completed,
        },
        // A third agent, so the pane's pictures carry all three states an
        // agent can be drawn in rather than only the two that went well.
        Event::AgentSpawn {
            id: "a3".into(),
            parent: None,
            kind: Some("doc-writer".to_owned()),
            label: "doc-writer: Write docs/etags.md".to_owned(),
        },
        Event::AgentProgress {
            id: "a3".into(),
            model: None,
            context_tokens: None,
            latest: Some("Notion 404, gave up after 2 retries".to_owned()),
        },
        Event::AgentExit {
            id: "a3".into(),
            outcome: AgentOutcome::Failed,
        },
        // Three calls to one MCP server, one of which failed: what the tools
        // section has to collapse into a single family row carrying its own
        // failure count.
        mcp_call(
            "mcp__claude_ai_Notion__notion-search",
            1_100,
            ToolOutcome::Ok,
        ),
        mcp_call(
            "mcp__claude_ai_Notion__notion-fetch",
            2_600,
            ToolOutcome::Ok,
        ),
        Event::ToolCallEnd {
            id: "mcp__claude_ai_Notion__notion-update-page".into(),
            name: "mcp__claude_ai_Notion__notion-update-page".to_owned(),
            input: "{}".to_owned(),
            output: "404 object_not_found — the page is not shared with the integration".to_owned(),
            bytes: 96,
            outcome: ToolOutcome::Failed,
            summary: None,
            exit_code: None,
            error: Some(
                "404 object_not_found — the page is not shared with the integration".to_owned(),
            ),
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        },
        Event::AssistantMessage {
            text: "Caching the etag beside the body so a 304 can be answered from the LRU."
                .to_owned(),
            agent: None,
        },
        Event::ToolCallStart {
            id: "t2".into(),
            name: "Edit".to_owned(),
            input: "catalog/fetch.ts".to_owned(),
            summary: None,
            agent: None,
            touches: Vec::new(),
        },
        Event::PermissionRequest {
            id: "t2".into(),
            tool: "Edit".to_owned(),
            input: r#"{"file_path":"catalog/fetch.ts"}"#.to_owned(),
            target: Some("catalog/fetch.ts".to_owned()),
            proposal: None,
            reason: None,
            agent: None,
            no_standing_answer: false,
        },
        Event::PermissionResponse {
            id: "t2".into(),
            decision: PermissionDecision::Allow,
            message: None,
            answers: Vec::new(),
        },
        Event::ToolCallEnd {
            id: "t2".into(),
            name: "Edit".to_owned(),
            input: "catalog/fetch.ts".to_owned(),
            output: "+6 −2".to_owned(),
            bytes: 640,
            outcome: ToolOutcome::Ok,
            summary: None,
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        },
        // Two hunks, as the backend reports a change: what the transcript
        // draws under the call, numbered on each side, with the lines between
        // the hunks elided.
        Event::FileChange {
            path: "catalog/fetch.ts".to_owned(),
            added: Some(6),
            removed: Some(2),
            hunks: vec![
                hunk(
                    40,
                    40,
                    &[
                        " export async function fetchCached(url: string, init: RequestInit) {",
                        "   const cached = cache.get(url);",
                        "   const headers = new Headers(init.headers);",
                        "-  if (cached) headers.set(\"If-None-Match\", cached.etag);",
                        "-  const res = await fetch(url, init);",
                        "+  if (cached?.etag) {",
                        "+    headers.set(\"If-None-Match\", cached.etag);",
                        "+  }",
                        "+  const res = await fetch(url, { ...init, headers });",
                        "+  if (res.status === 304 && cached) return cached.body;",
                        "   return res;",
                    ],
                ),
                hunk(
                    112,
                    115,
                    &[
                        "   cache.set(url, {",
                        "+    etag: res.headers.get(\"ETag\"),",
                        "     body,",
                    ],
                ),
            ],
            scope: niobe_core::event::ChangeScope::Project,
        },
        // The two readings a count can have besides a figure: a rewrite whose
        // previous contents the backend never showed, and a change it stated
        // no size for at all.
        Event::AssistantMessage {
            text: "Rewriting the 304 test around the cached body.".to_owned(),
            agent: None,
        },
        Event::FileChange {
            path: "catalog/etag.test.ts".to_owned(),
            added: Some(24),
            removed: None,
            hunks: Vec::new(),
            scope: niobe_core::event::ChangeScope::Project,
        },
        Event::AssistantMessage {
            text: "The notebook that demonstrates the fetcher needs the new call shape.".to_owned(),
            agent: None,
        },
        Event::FileChange {
            path: "docs/notebooks/catalog.ipynb".to_owned(),
            added: None,
            removed: None,
            hunks: Vec::new(),
            scope: niobe_core::event::ChangeScope::Project,
        },
        Event::ToolCallStart {
            id: "t3".into(),
            name: "Bash".to_owned(),
            input: "npm test -- fetch".to_owned(),
            summary: None,
            agent: None,
            touches: Vec::new(),
        },
        Event::ToolCallEnd {
            id: "t3".into(),
            name: "Bash".to_owned(),
            input: "npm test -- fetch".to_owned(),
            output: "Exit code 1\n1 failing: fetch returns the cached body on a 304".to_owned(),
            bytes: 2_048,
            outcome: ToolOutcome::Failed,
            summary: None,
            exit_code: Some(1),
            error: Some("1 failing: fetch returns the cached body on a 304".to_owned()),
            command: Some("npm test -- fetch".to_owned()),
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        },
        Event::Usage(Usage {
            input: 3_400,
            output: 620,
            cache_read: 22_000,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 1_200,
            model: "opus-5".to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        }),
        // The later, larger prompt is the one the pane shows: 25,400 of
        // 200,000 is 12.7%, drawn as 13%.
        Event::Context(Context {
            tokens: 3_400 + 22_000,
            model: "opus-5".to_owned(),
            window: Some(200_000),
        }),
        Event::AssistantMessage {
            text: "Etags cached in the LRU; 304s short-circuit. One test still red — the \
                   304 path asserts a body that is no longer sent."
                .to_owned(),
            agent: None,
        },
    ]
}

/// When the shell reads the session below: 13:41 on a Friday twenty thousand
/// days after the epoch.
///
/// A fixed moment, in a clock that never moves for daylight saving, because
/// the pane draws when a window comes back and a picture of the screen cannot
/// depend on the day the test ran or the machine it ran on.
const READ_AT: u64 = 20_000 * 86_400 + 13 * 3_600 + 41 * 60;

/// How long before it is read the session's events happened: `1m 42s`, which
/// is what the sub-agent still running has been running for.
const RAN_FOR: u64 = 102;

/// The twenty-three files a read of the repository reported, written out so
/// that the pictures cover what the pane has to get right: several
/// directories, a file at the repository root, a file git counts no lines in,
/// a file that changed by no lines at all, a rename, and a path far longer
/// than the column it has to fit in.
fn working_tree() -> Vec<WorkingFile> {
    let counted = |path: &str, added: u64, removed: u64| WorkingFile {
        path: path.to_owned(),
        was: None,
        added: Some(added),
        removed: Some(removed),
        new: false,
    };
    vec![
        WorkingFile {
            path: "CHANGELOG.md".to_owned(),
            was: None,
            added: Some(0),
            removed: Some(0),
            new: false,
        },
        counted("catalog/fetch.ts", 149, 12),
        counted("catalog/etag.ts", 88, 41),
        counted("catalog/cache/lru.ts", 31, 9),
        counted("catalog/cache/index.ts", 12, 0),
        counted("docs/caching.md", 64, 22),
        counted("docs/adr/0004-etags.md", 34, 1),
        WorkingFile {
            path: "docs/diagrams/cache.png".to_owned(),
            was: None,
            added: None,
            removed: None,
            new: false,
        },
        counted("server/handlers/manifest.ts", 97, 4),
        counted("server/handlers/health.ts", 3, 19),
        counted("server/middleware/etag.ts", 41, 37),
        counted("server/index.ts", 8, 6),
        counted("tests/etag.test.ts", 122, 8),
        counted("tests/fetch.test.ts", 76, 14),
        counted("tests/helpers.ts", 5, 2),
        counted(
            "tests/fixtures/recorded_catalog_2026-09-18_manifest_not_modified.json",
            97,
            0,
        ),
        WorkingFile {
            was: Some("tests/fixtures/manifest.json".to_owned()),
            ..counted("tests/fixtures/manifest.v2.json", 6, 3)
        },
        counted("web/components/Catalog.tsx", 54, 31),
        counted("web/components/Manifest.tsx", 18, 7),
        counted("web/hooks/useCatalog.ts", 27, 18),
        counted("web/styles/catalog.css", 14, 9),
        counted("scripts/seed.ts", 22, 5),
        counted("scripts/verify.ts", 9, 11),
    ]
}

/// What a read of the repository hands the shell part-way through a task: a
/// branch that is ahead of its upstream, a working tree with more files in it
/// than the pane can show.
fn read_repository() -> Repo {
    Repo {
        listing: None,
        worked: None,
        name: "example-app".to_owned(),
        branch: Some("main".to_owned()),
        read: true,
        ahead: Some(3),
        behind: Some(0),
        working: working_tree(),
        // The files a read lists for `@` include every one the working tree
        // changed, which is all a picture of the screen needs of them.
        files: working_tree()
            .into_iter()
            .filter(|file| file.was.is_none())
            .map(|file| file.path)
            .collect(),
        head: None,
        commits: Vec::new(),
        merged_into: None,
        pulls: niobe_tui::app::PullRequests::Unasked,
    }
}

/// A hunk written the way a unified diff prints one, each line behind its
/// ` `, `-` or `+`.
pub fn hunk(old_start: u64, new_start: u64, lines: &[&str]) -> Hunk {
    let lines: Vec<DiffLine> = lines
        .iter()
        .map(|line| match line.split_at(1) {
            ("-", text) => DiffLine::Removed(text.to_owned()),
            ("+", text) => DiffLine::Added(text.to_owned()),
            (_, text) => DiffLine::Context(text.to_owned()),
        })
        .collect();
    let old = lines
        .iter()
        .filter(|l| !matches!(l, DiffLine::Added(_)))
        .count() as u64;
    let new = lines
        .iter()
        .filter(|l| !matches!(l, DiffLine::Removed(_)))
        .count() as u64;
    Hunk::checked(old_start, old, new_start, new, lines).expect("written to agree with itself")
}

pub fn running_session() -> App {
    session_read_at_a_fixed_moment(&session_events())
}

/// The same session with `cargo test` run once more at its end for each of
/// `runs`, each reporting what its record holds, the tests it named included.
pub fn session_with_test_records(runs: &[TestRunRecord]) -> App {
    let mut events = session_events();
    for (n, run) in (0..).zip(runs) {
        let TestRunRecord {
            counts,
            exit_code,
            failed,
            failures,
        } = run;
        let id = format!("cargo-test-{n}");
        let outcome = match exit_code {
            Some(0) => ToolOutcome::Ok,
            _ => ToolOutcome::Failed,
        };
        events.extend([
            Event::ToolCallStart {
                id: id.as_str().into(),
                name: "Bash".to_owned(),
                input: "cargo test".to_owned(),
                summary: Some("cargo test".to_owned()),
                agent: None,
                touches: Vec::new(),
            },
            Event::ToolCallEnd {
                id: id.as_str().into(),
                name: "Bash".to_owned(),
                input: "cargo test".to_owned(),
                output: String::new(),
                bytes: 61_440,
                outcome,
                summary: Some("cargo test".to_owned()),
                exit_code: *exit_code,
                error: None,
                command: None,
                untrimmed: None,
                decided: None,
                images: Vec::new(),
            },
            Event::TestRun {
                id: id.as_str().into(),
                counts: *counts,
                exit_code: *exit_code,
                failed: *failed,
                failures: failures.clone(),
            },
        ]);
    }
    session_read_at_a_fixed_moment(&events)
}

/// How far apart a tool call's start and end land for each event between
/// them, so that every row in the transcript has a duration to draw.
/// The question that gates a call steps with it, because an answer starts
/// the call's clock again.
const CALL_STEP_MS: u64 = 400;

/// The session folded at a fixed moment and read at a fixed moment.
///
/// The events land a hundred and two seconds before the shell reads them, so
/// the figures measured between the two — how long the agent still running has been running — are real durations in
/// the pictures rather than zeroes. A tool call's start and end, and the
/// question between them, are the exception: each lands [`CALL_STEP_MS`]
/// later for every event folded in before it, so how long a call ran is a
/// real duration too, while every figure the panes read stays at the one
/// moment.
fn session_read_at_a_fixed_moment(events: &[Event]) -> App {
    let clock = Clock::fixed(0).expect("UTC is an offset");
    let mut app = App::new(read_repository()).with_clock(clock.clone());
    let moment = |millis| clock.at(UNIX_EPOCH + Duration::from_millis(millis));
    let folded = (READ_AT - RAN_FOR) * 1_000;
    app.tick(Instant::now(), Some(moment(folded)));
    for (step, event) in (0..).zip(events) {
        let at = match event {
            Event::ToolCallStart { .. }
            | Event::ToolCallEnd { .. }
            | Event::PermissionRequest { .. }
            | Event::PermissionResponse { .. } => folded + step * CALL_STEP_MS,
            _ => folded,
        };
        app.apply_at(event, moment(at));
    }
    app.tick(Instant::now(), Some(moment(READ_AT * 1_000)));
    app
}

/// The same session with nothing said about how it is billed: every event
/// above except the one that reports the plan's windows and the one that says
/// it is a plan.
///
/// A backend that cannot tell, on a profile that does not say, reports
/// neither. What the pane must not do is stand a `0%` in for a window, or a
/// dollar figure it cannot say is money spent.
pub fn unmetered_session() -> App {
    let events: Vec<Event> = session_events()
        .into_iter()
        .filter(|event| !matches!(event, Event::UsageWindows(_) | Event::Billing { .. }))
        .collect();
    session_read_at_a_fixed_moment(&events)
}

/// The same session on a metered account: no windows, the backend having said
/// the account is billed by use, and a second model — the small one a CLI
/// summarises with — whose tokens no reported cost covers. Its turn ends at
/// the moment it is read, so the session has worked a measured [`RAN_FOR`]
/// and the pane has a time to divide its spending by.
pub fn metered_session() -> App {
    let mut events: Vec<Event> = session_events()
        .into_iter()
        .filter(|event| !matches!(event, Event::UsageWindows(_) | Event::Billing { .. }))
        .collect();
    events.insert(
        1,
        Event::Billing {
            billing: Billing::Metered,
        },
    );
    events.push(Event::Usage(Usage {
        input: 3_000,
        output: 200,
        cache_read: 0,
        cache_write: 0,
        cache_write_1h: Some(0),
        reasoning: 0,
        model: "haiku-4-5".to_owned(),
        cost_usd: None,
        settles_model: Some(false),
        fast: false,
    }));
    let mut app = session_read_at_a_fixed_moment(&events);
    app.apply(&Event::TurnEnded);
    app
}

/// A reply written the way the assistant writes one: a heading, emphasis,
/// code spans, a nested list, a table and a fenced code block.
pub const MARKDOWN_REPLY: &str = "## What changed

**How it works:** the fetcher keeps the `etag` beside the body, so a *304* is \
answered from the LRU without reading the body again.

- `catalog/fetch.ts` keeps the etag
  - and sends `If-None-Match`
- `etag.test.ts` asserts the cached body

| file | lines |
|---|---:|
| fetch.ts | +38 |
| etag.test.ts | +24 |

```ts
if (res.status === 304) return cached.body;
```
";

/// The running session with a file of thirty lines written at its end: a
/// diff longer than the transcript draws unopened.
pub fn session_with_a_long_write() -> App {
    let mut app = running_session();
    let path = "catalog/fixtures.ts".to_owned();
    app.apply(&Event::ToolCallStart {
        id: "w1".into(),
        name: "Write".to_owned(),
        input: path.clone(),
        summary: Some(path.clone()),
        agent: None,
        touches: Vec::new(),
    });
    app.apply(&Event::ToolCallEnd {
        id: "w1".into(),
        name: "Write".to_owned(),
        input: path.clone(),
        output: String::new(),
        bytes: 900,
        outcome: ToolOutcome::Ok,
        summary: Some(path.clone()),
        exit_code: None,
        error: None,
        command: None,
        untrimmed: None,
        decided: None,
        images: Vec::new(),
    });
    let written: String = (1..=30)
        .map(|n| format!("export const etag{n:02} = \"W/\\\"{n:04}\\\"\";\n"))
        .collect();
    app.apply(&Event::FileChange {
        path,
        added: Some(30),
        removed: Some(0),
        hunks: vec![Hunk::created(&written).expect("thirty lines")],
        scope: niobe_core::event::ChangeScope::Project,
    });
    app
}

/// A reply with Go in it, indented with tabs the way `gofmt` writes it, and a
/// struct whose field types a tab lines up.
pub const TAB_INDENTED_REPLY: &str = "The handler returns early:

```go
func handle(ok bool) {
\tif ok {
\t\treturn
\t}
}

type Entry struct {
\tID\tstring
\tBody\t[]byte
}
```
";

/// The running session after one more prompt, answered in
/// [`TAB_INDENTED_REPLY`].
pub fn session_with_a_tab_indented_reply() -> App {
    let mut app = running_session();
    app.apply(&Event::UserMessage {
        text: "How does it return?".to_owned(),
    });
    // Sent while the first turn still runs, and taken into it.
    app.apply(&Event::PromptTaken);
    app.apply(&Event::AssistantMessage {
        text: TAB_INDENTED_REPLY.to_owned(),
        agent: None,
    });
    app
}

/// The running session after one more prompt, answered in [`MARKDOWN_REPLY`].
pub fn session_with_a_markdown_reply() -> App {
    let mut app = running_session();
    app.apply(&Event::UserMessage {
        text: "What changed?".to_owned(),
    });
    // Sent while the first turn still runs, and taken into it.
    app.apply(&Event::PromptTaken);
    app.apply(&Event::AssistantMessage {
        text: MARKDOWN_REPLY.to_owned(),
        agent: None,
    });
    app
}

/// The running session after it spawned two reviewers that work at once:
/// their calls interleave with each other and with what one of them says,
/// and the session speaks again while both are still running.
pub fn session_with_two_agents_at_work() -> App {
    let mut app = running_session();
    let agent = |id: &str| Some(AgentId::new(id));
    let call = |id: &str, name: &str, what: &str, by: Option<AgentId>| Event::ToolCallStart {
        id: id.into(),
        name: name.to_owned(),
        input: what.to_owned(),
        summary: Some(what.to_owned()),
        agent: by,
        touches: Vec::new(),
    };
    let done = |id: &str, name: &str, what: &str, bytes| Event::ToolCallEnd {
        id: id.into(),
        name: name.to_owned(),
        input: what.to_owned(),
        output: String::new(),
        bytes,
        outcome: ToolOutcome::Ok,
        summary: Some(what.to_owned()),
        exit_code: None,
        error: None,
        command: None,
        untrimmed: None,
        decided: None,
        images: Vec::new(),
    };
    // Sent while the first turn still runs, and taken into it.
    let mut events = vec![
        Event::UserMessage {
            text: "Review fetch.py and cache.py in parallel.".to_owned(),
        },
        Event::PromptTaken,
    ];
    for (id, label) in [
        ("toolu_fetch", "deep-reasoner: Review fetch.py"),
        ("toolu_cache", "deep-reasoner: Review cache.py"),
    ] {
        events.push(Event::AgentSpawn {
            id: AgentId::new(id),
            parent: None,
            kind: Some("deep-reasoner".to_owned()),
            label: label.to_owned(),
        });
        events.push(call(id, "Agent", label, None));
        events.push(done(id, "Agent", label, 120));
    }
    events.extend([
        call("f1", "Read", "catalog/fetch.py", agent("toolu_fetch")),
        Event::AssistantMessage {
            text: "Let me check how eviction is triggered.".to_owned(),
            agent: agent("toolu_cache"),
        },
        call("c1", "Read", "catalog/cache.py", agent("toolu_cache")),
        done("f1", "Read", "catalog/fetch.py", 4_100),
        Event::AssistantMessage {
            text: "The etag is stored but never compared on the 304 path.".to_owned(),
            agent: agent("toolu_fetch"),
        },
        call("f2", "Read", "catalog/etag.py", agent("toolu_fetch")),
        done("c1", "Read", "catalog/cache.py", 2_900),
        done("f2", "Read", "catalog/etag.py", 1_300),
        Event::AssistantMessage {
            text: "Both reviewers are working.".to_owned(),
            agent: None,
        },
    ]);
    for event in &events {
        app.apply(event);
    }
    app
}

/// Four reviewers set to work at once by one prompt, on a clock that does
/// not move: each reads a file, `cache` finishes after 2m 10s and `etag`
/// fails after 1m 5s, and the other two are still at work when the pane is
/// read, 3m after they were spawned, each running a command — `fetch` one its
/// backend reports by the words it described it with, `store` one nothing
/// more is known of.
pub fn session_with_four_agents() -> App {
    let clock = Clock::fixed(0).expect("UTC is an offset");
    let mut app = App::new(read_repository()).with_clock(clock.clone());
    let moment = |seconds| clock.at(UNIX_EPOCH + Duration::from_secs(seconds));
    let began = READ_AT - 3 * 60;
    let call = |id: &str, name: &str, what: &str, by: Option<AgentId>| Event::ToolCallStart {
        id: id.into(),
        name: name.to_owned(),
        input: what.to_owned(),
        summary: Some(what.to_owned()),
        agent: by,
        touches: Vec::new(),
    };
    let done = |id: &str, name: &str, what: &str| Event::ToolCallEnd {
        id: id.into(),
        name: name.to_owned(),
        input: what.to_owned(),
        output: String::new(),
        bytes: 1_000,
        outcome: ToolOutcome::Ok,
        summary: Some(what.to_owned()),
        exit_code: None,
        error: None,
        command: None,
        untrimmed: None,
        decided: None,
        images: Vec::new(),
    };
    let reviewers = [
        ("fetch", "Review fetch.py"),
        ("cache", "Review cache.py"),
        ("etag", "Review etag.py"),
        ("store", "Review store.py"),
    ];
    let mut events = vec![
        (
            0,
            Event::SessionMeta(SessionMeta {
                backend: Backend::Claude,
                profile: "default".to_owned(),
                model: Some("opus-5".to_owned()),
                backend_session: None,
            }),
        ),
        (
            0,
            Event::UserMessage {
                text: "Review the four catalog modules in parallel.".to_owned(),
            },
        ),
    ];
    for (id, task) in reviewers {
        let label = format!("reviewer: {task}");
        events.push((
            1,
            Event::AgentSpawn {
                id: AgentId::new(id),
                parent: None,
                kind: Some("reviewer".to_owned()),
                label: label.clone(),
            },
        ));
        events.push((1, call(id, "Agent", &label, None)));
        events.push((1, done(id, "Agent", &label)));
    }
    for (id, _) in reviewers {
        let file = format!("catalog/{id}.py");
        let read = format!("read-{id}");
        events.push((10, call(&read, "Read", &file, Some(AgentId::new(id)))));
        events.push((11, done(&read, "Read", &file)));
    }
    events.extend([
        (
            12,
            Event::AssistantMessage {
                text: "All four reviewers are working.".to_owned(),
                agent: None,
            },
        ),
        (
            66,
            Event::AgentExit {
                id: AgentId::new("etag"),
                outcome: AgentOutcome::Failed,
            },
        ),
        (
            131,
            Event::AgentExit {
                id: AgentId::new("cache"),
                outcome: AgentOutcome::Completed,
            },
        ),
        (
            140,
            call(
                "grep-fetch",
                "Bash",
                "grep -n etag catalog/fetch.py",
                Some(AgentId::new("fetch")),
            ),
        ),
        (
            140,
            Event::AgentProgress {
                id: AgentId::new("fetch"),
                model: None,
                context_tokens: None,
                latest: Some("Running Find where the etag is compared".to_owned()),
            },
        ),
        (
            150,
            call(
                "test-store",
                "Bash",
                "pytest -q tests/test_store.py | tail -5",
                Some(AgentId::new("store")),
            ),
        ),
    ]);
    for (after, event) in &events {
        app.apply_at(event, moment(began + after));
    }
    app.tick(Instant::now(), Some(moment(READ_AT)));
    app
}

/// Everything the foot lists at work at once, its text of every width: three
/// sub-agents whose tasks and words hold characters two cells wide, an emoji
/// and letters with a combining accent, under tags of different lengths and
/// models of three families, an agent at work in a process of its own, and a
/// shell command printing wide characters, read 3m 20s after the agents were
/// spawned on a clock that does not move.
pub fn session_with_work_of_mixed_widths() -> App {
    let clock = Clock::fixed(0).expect("UTC is an offset");
    let mut app = App::new(read_repository()).with_clock(clock.clone());
    let moment = |seconds| clock.at(UNIX_EPOCH + Duration::from_secs(seconds));
    let began = READ_AT - 200;
    let agents = [
        (
            "wide",
            Some("reviewer"),
            "Review 日本語のファイル.py",
            "claude-opus-5-5",
            "キャッシュの鍵を見ています",
        ),
        (
            "crab",
            Some("integration-test-runner"),
            "Fix 🦀 handling in the parser",
            "claude-sonnet-5-5",
            "The 🦀 token is read twice.",
        ),
        (
            "accent",
            None,
            "Check cafe\u{301} and re\u{301}sume\u{301}",
            "claude-haiku-5-5",
            "Both spellings are kept.",
        ),
    ];
    let mut events = vec![(
        0,
        Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "default".to_owned(),
            model: Some("opus-5".to_owned()),
            backend_session: None,
        }),
    )];
    for (seat, (id, kind, task, model, said)) in (0..).zip(agents) {
        let agent = AgentId::new(id);
        events.extend([
            (
                seat,
                Event::AgentSpawn {
                    id: agent.clone(),
                    parent: None,
                    kind: kind.map(str::to_owned),
                    label: task.to_owned(),
                },
            ),
            (
                seat + 10,
                Event::ToolCallStart {
                    id: format!("read-{id}").as_str().into(),
                    name: "Read".to_owned(),
                    input: "{}".to_owned(),
                    summary: Some(format!("src/{id}.rs")),
                    agent: Some(agent.clone()),
                    touches: Vec::new(),
                },
            ),
            (
                seat + 10,
                Event::AgentProgress {
                    id: agent.clone(),
                    model: Some(model.to_owned()),
                    context_tokens: None,
                    latest: None,
                },
            ),
            (
                seat + 20,
                Event::Narration {
                    text: said.to_owned(),
                    agent: Some(agent),
                },
            ),
        ]);
    }
    events.push((
        150,
        Event::ToolCallStart {
            id: "echo".into(),
            name: "Bash".to_owned(),
            input: "{}".to_owned(),
            summary: Some("echo 日本語 && sleep 600".to_owned()),
            agent: None,
            touches: Vec::new(),
        },
    ));
    for (after, event) in &events {
        app.apply_at(event, moment(began + after));
    }
    app.set_agent_processes(&[niobe_core::resources::AgentProcess {
        pid: 411,
        program: "claude".to_owned(),
        task: Some("Translate 説明書 into English".to_owned()),
        model: Some("claude-opus-5-5".to_owned()),
        since: UNIX_EPOCH + Duration::from_secs(began + 100),
    }]);
    app.tick(Instant::now(), Some(moment(READ_AT)));
    app
}

/// Two turns that have both ended, on a plan whose five-hour window each of
/// them reported: the first spent 1 200 + 300 + 4 900 = 6 400 tokens in 22
/// seconds, the second 2 100 + 180 + 18 400 + 900 = 21 580 in 38, and moved
/// the window from 14 % to 15 %. The first has no share: nothing was reported
/// before it.
pub fn session_with_finished_turns() -> App {
    let clock = Clock::fixed(0).expect("UTC is an offset");
    let mut app = App::new(read_repository()).with_clock(clock.clone());
    let moment = |seconds| clock.at(UNIX_EPOCH + Duration::from_secs(seconds));
    let began = READ_AT - 5 * 60;
    let window = |used| {
        Event::UsageWindows(UsageWindows {
            five_hour: Some(UsageWindow {
                utilization: used,
                resets_at: Some(READ_AT + 2 * 3_600 + 59 * 60),
            }),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        })
    };
    let spent = |input, output, cache_read, cache_write| {
        Event::Usage(Usage {
            input,
            output,
            cache_read,
            cache_write,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: "opus-5".to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        })
    };
    let turns = [
        (
            0,
            Event::SessionMeta(SessionMeta {
                backend: Backend::Claude,
                profile: "default".to_owned(),
                model: Some("opus-5".to_owned()),
                backend_session: None,
            }),
        ),
        (
            0,
            Event::Billing {
                billing: Billing::Plan,
            },
        ),
        (
            0,
            Event::UserMessage {
                text: "what does the fetcher do with a 304?".to_owned(),
            },
        ),
        (
            20,
            Event::AssistantMessage {
                text: "It treats it as an error and downloads the manifest again.".to_owned(),
                agent: None,
            },
        ),
        (20, spent(1_200, 300, 4_900, 0)),
        (20, window(0.14)),
        (22, Event::TurnEnded),
        (
            60,
            Event::UserMessage {
                text: "keep the cached copy on a 304 instead".to_owned(),
            },
        ),
        (
            96,
            Event::AssistantMessage {
                text: "Done: a 304 now returns the cached manifest.".to_owned(),
                agent: None,
            },
        ),
        (96, spent(2_100, 180, 18_400, 900)),
        (96, window(0.15)),
        (98, Event::TurnEnded),
    ];
    for (after, event) in &turns {
        app.apply_at(event, moment(began + after));
    }
    app.tick(Instant::now(), Some(moment(READ_AT)));
    app
}

/// A turn whose CLI total came to more than its messages reported, as the
/// Claude bridge says so: a reply whose stream was cut off with no count the
/// CLI recorded, the notice saying so, and the turn's total beside what its
/// messages added up to, naming the conversation and the reply.
pub fn session_whose_turn_total_differs() -> App {
    let clock = Clock::fixed(0).expect("UTC is an offset");
    let mut app = App::new(read_repository()).with_clock(clock.clone());
    let moment = |seconds| clock.at(UNIX_EPOCH + Duration::from_secs(seconds));
    let began = READ_AT - 5 * 60;
    let counts = |input, output, cache_read, cache_write| TokenCounts {
        input,
        output,
        cache_read,
        cache_write,
        cache_write_1h: None,
    };
    let events = [
        (
            0,
            Event::SessionMeta(SessionMeta {
                backend: Backend::Claude,
                profile: "default".to_owned(),
                model: Some("opus-5".to_owned()),
                backend_session: Some("506fa4fd-8719-4564-8c62-5c6ae4b1a471".to_owned()),
            }),
        ),
        (
            0,
            Event::Billing {
                billing: Billing::Plan,
            },
        ),
        (
            0,
            Event::UserMessage {
                text: "write the six pages".to_owned(),
            },
        ),
        (
            20,
            Event::AssistantMessage {
                text: "Writing the six tasks now.".to_owned(),
                agent: None,
            },
        ),
        (
            760,
            Event::Notice {
                message: "The reply above was cut off before the CLI said it was finished, and \
                          the CLI is carrying the turn on from where it stopped. The CLI \
                          recorded no count for it, so its tokens are not counted. Message \
                          msg_011Cfh9DZarQmXXnvywwTKDD (request req_011Cfh9DZCJ19ME3Je89LBSJ)."
                    .to_owned(),
            },
        ),
        (
            790,
            Event::AssistantMessage {
                text: "The six pages are written.".to_owned(),
                agent: None,
            },
        ),
        (
            790,
            Event::Usage(Usage {
                input: 6,
                output: 9_167,
                cache_read: 234_375,
                cache_write: 4_685,
                cache_write_1h: Some(0),
                reasoning: 0,
                model: "opus-5".to_owned(),
                cost_usd: None,
                settles_model: Some(false),
                fast: false,
            }),
        ),
        (
            792,
            Event::TurnTotalDiffers {
                per_message: counts(6, 9_167, 234_375, 4_685),
                reported: counts(8, 9_175, 352_445, 7_496),
                backend_session: Some("506fa4fd-8719-4564-8c62-5c6ae4b1a471".to_owned()),
                unfinished: vec![
                    "msg_011Cfh9DZarQmXXnvywwTKDD (request req_011Cfh9DZCJ19ME3Je89LBSJ)"
                        .to_owned(),
                ],
            },
        ),
        (
            792,
            Event::Usage(Usage {
                input: 2,
                output: 8,
                cache_read: 118_070,
                cache_write: 2_811,
                cache_write_1h: Some(0),
                reasoning: 0,
                model: "opus-5".to_owned(),
                cost_usd: Some(0.31),
                settles_model: Some(true),
                fast: false,
            }),
        ),
        (792, Event::TurnEnded),
    ];
    for (after, event) in &events {
        app.apply_at(event, moment(began + after));
    }
    app.tick(Instant::now(), Some(moment(READ_AT + 600)));
    app
}

/// Draws one frame and returns the screen as text, one line per row.
pub fn screen(app: &mut App, width: u16, height: u16) -> String {
    render(drawn(app, width, height).backend().buffer())
}

/// Draws one frame and returns the colour of every cell.
///
/// A theme changes no character on screen, so a picture of the text says
/// nothing about one. This is the picture that does: a legend of every style
/// the frame used, and one character per cell naming which. A palette that
/// moved shows up as a legend line that changed; a colour that reached the
/// wrong half of the screen shows up as a map that did.
pub fn paint(app: &mut App, width: u16, height: u16) -> String {
    let terminal = drawn(app, width, height);
    let buffer = terminal.backend().buffer();

    let mut legend: Vec<Style> = Vec::new();
    let mut rows = Vec::with_capacity(usize::from(buffer.area.height));
    for y in 0..buffer.area.height {
        let mut row = String::with_capacity(usize::from(buffer.area.width));
        for x in 0..buffer.area.width {
            let style = buffer.cell((x, y)).map_or_else(Style::new, Cell::style);
            let at = legend.iter().position(|seen| *seen == style);
            let at = at.unwrap_or_else(|| {
                legend.push(style);
                legend.len() - 1
            });
            row.push(mark(at));
        }
        rows.push(row);
    }

    let legend: Vec<String> = legend
        .iter()
        .enumerate()
        .map(|(at, style)| format!("  {}  {}", mark(at), described(style)))
        .collect();
    format!("{}\n\n{}", legend.join("\n"), rows.join("\n"))
}

/// The character a style is drawn as in a paint map.
///
/// Sixty-two of them, which is far more than a palette of sixteen colours can
/// make out of the handful of modifiers the shell uses. Running out would make
/// two styles read as one, so it panics rather than drawing a map that lies.
fn mark(at: usize) -> char {
    const MARKS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    char::from(
        *MARKS
            .get(at)
            .expect("a frame uses fewer styles than there are marks for them"),
    )
}

/// One style, as a legend line reads it.
fn described(style: &Style) -> String {
    let colour = |colour: Option<Color>| match colour {
        Some(colour) => format!("{colour:?}"),
        // The cell a double-width glyph spills into is left as the terminal's
        // own: nothing is drawn there, so there is no colour to name.
        None => "unset".to_owned(),
    };
    let mut described = format!("{} on {}", colour(style.fg), colour(style.bg));
    if !style.add_modifier.is_empty() {
        described.push_str(&format!(", {:?}", style.add_modifier).to_lowercase());
    }
    described
}

/// Draws one frame and returns the style of every cell, row by row.
pub fn styles(app: &mut App, width: u16, height: u16) -> Vec<Style> {
    let terminal = drawn(app, width, height);
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(Cell::style)
        .collect()
}

/// Draws one frame and returns the style of the first cell of the first place
/// `text` appears on it, reading row by row.
pub fn style_at(app: &mut App, width: u16, height: u16, text: &str) -> Option<Style> {
    let terminal = drawn(app, width, height);
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height).find_map(|y| {
        let row: Vec<&Cell> = (0..buffer.area.width)
            .filter_map(|x| buffer.cell((x, y)))
            .collect();
        let symbols: Vec<&str> = row.iter().map(|cell| cell.symbol()).collect();
        (0..row.len()).find_map(|x| {
            symbols[x..]
                .concat()
                .starts_with(text)
                .then(|| row[x].style())
        })
    })
}

/// Draws one frame and returns the style of the first cell of every place
/// `text` appears on it, reading row by row: where [`style_at`] finds a
/// pane's title, this also finds the line under it that says the same.
pub fn styles_at(app: &mut App, width: u16, height: u16, text: &str) -> Vec<Style> {
    let terminal = drawn(app, width, height);
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .flat_map(|y| {
            let row: Vec<&Cell> = (0..buffer.area.width)
                .filter_map(|x| buffer.cell((x, y)))
                .collect();
            let symbols: Vec<&str> = row.iter().map(|cell| cell.symbol()).collect();
            (0..row.len())
                .filter(|&x| symbols[x..].concat().starts_with(text))
                .map(|x| row[x].style())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn drawn(app: &mut App, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal =
        Terminal::new(TestBackend::new(width, height)).expect("a test backend cannot fail");
    terminal
        .draw(|frame| ui::draw(frame, app))
        .expect("a test backend cannot fail");
    terminal
}

/// The Activity pane alone, `width` by `height`, in the session's theme, as
/// a view that holds it draws it: the main view does not.
pub fn activity_pane(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal =
        Terminal::new(TestBackend::new(width, height)).expect("a test backend cannot fail");
    let theme = *app.theme();
    terminal
        .draw(|frame| ui::draw_activity(frame, frame.area(), app, &theme))
        .expect("a test backend cannot fail");
    render(terminal.backend().buffer())
}

fn render(buffer: &Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer.cell((x, y)).map_or(" ", |cell| cell.symbol()))
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `app` with a prompt sent from the shell and its turn still running,
/// `elapsed` into it by the clock the event loop hands in.
pub fn at_work(app: App, elapsed: Duration) -> App {
    let mut app = app.attached();
    for c in "fix the etag test".chars() {
        app.type_into_composer(ratatui_textarea::Input {
            key: ratatui_textarea::Key::Char(c),
            ..Default::default()
        });
    }
    app.submit();
    let started = Instant::now();
    app.tick(started, None);
    app.tick(started + elapsed, None);
    app
}

/// The width of a cell in a picture, in its own units.
const CELL_WIDTH: u16 = 9;

/// The height of a cell in a picture: about twice its width, as a terminal
/// font's cell is.
const CELL_HEIGHT: u16 = 18;

/// What a cell with no colour of its own is drawn in: the terminal's own
/// foreground and background, which a picture has to pick for it.
const PICTURE_FG: &str = "#d0d0d0";
const PICTURE_BG: &str = "#121212";

/// The sixteen ANSI names, in the values xterm gives them. A terminal draws
/// them in its own scheme, so a picture of a theme that uses them is one
/// terminal's reading of it, and these are the values that reading is in.
fn ansi(colour: Color) -> Option<&'static str> {
    Some(match colour {
        Color::Black => "#000000",
        Color::Red => "#cd0000",
        Color::Green => "#00cd00",
        Color::Yellow => "#cdcd00",
        Color::Blue => "#4682ee",
        Color::Magenta => "#cd00cd",
        Color::Cyan => "#00cdcd",
        Color::Gray => "#e5e5e5",
        Color::DarkGray => "#7f7f7f",
        Color::LightRed => "#ff0000",
        Color::LightGreen => "#00ff00",
        Color::LightYellow => "#ffff00",
        Color::LightBlue => "#5c5cff",
        Color::LightMagenta => "#ff00ff",
        Color::LightCyan => "#00ffff",
        Color::White => "#ffffff",
        _ => return None,
    })
}

/// A colour as a picture writes it, or `None` for the terminal's own.
fn hex(colour: Option<Color>) -> Option<String> {
    match colour? {
        Color::Reset => None,
        Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
        named => ansi(named).map(str::to_owned),
    }
}

/// A cell's text escaped for SVG.
fn escaped(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '&' => "&amp;".to_owned(),
            '<' => "&lt;".to_owned(),
            '>' => "&gt;".to_owned(),
            '"' => "&quot;".to_owned(),
            c => c.to_string(),
        })
        .collect()
}

/// How one run of cells is drawn: its colours, after reversal, and its weight.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Look {
    fg: String,
    bg: Option<String>,
    bold: bool,
    dim: bool,
    italic: bool,
    underlined: bool,
}

fn look(style: Style) -> Look {
    use ratatui::style::Modifier;
    let fg = hex(style.fg);
    let bg = hex(style.bg);
    let (fg, bg) = match style.add_modifier.contains(Modifier::REVERSED) {
        true => (
            bg.or_else(|| Some(PICTURE_BG.to_owned())),
            fg.or_else(|| Some(PICTURE_FG.to_owned())),
        ),
        false => (fg, bg),
    };
    Look {
        fg: fg.unwrap_or_else(|| PICTURE_FG.to_owned()),
        bg,
        bold: style.add_modifier.contains(Modifier::BOLD),
        dim: style.add_modifier.contains(Modifier::DIM),
        italic: style.add_modifier.contains(Modifier::ITALIC),
        underlined: style.add_modifier.contains(Modifier::UNDERLINED),
    }
}

/// Draws one frame and returns it as an SVG picture: every cell's character
/// in its colours, the sixteen names in xterm's values.
///
/// For the README, and drawn by the snapshot harness so that the pictures a
/// stranger is shown are the shell as it draws today, not a screenshot that
/// drifted from it.
pub fn svg(app: &mut App, width: u16, height: u16) -> String {
    let terminal = drawn(app, width, height);
    let buffer = terminal.backend().buffer();
    let (w, h) = (width * CELL_WIDTH, height * CELL_HEIGHT);
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" \
         viewBox=\"0 0 {w} {h}\" font-family=\"Menlo, 'DejaVu Sans Mono', Consolas, monospace\" \
         font-size=\"15\">\n<rect width=\"{w}\" height=\"{h}\" fill=\"{PICTURE_BG}\"/>\n"
    );
    for y in 0..height {
        let mut x = 0;
        while x < width {
            let start = x;
            let first = look(buffer.cell((x, y)).map_or_else(Style::new, Cell::style));
            let mut text = String::new();
            while x < width {
                let cell = buffer.cell((x, y));
                let style = cell.map_or_else(Style::new, Cell::style);
                if look(style) != first {
                    break;
                }
                text.push_str(cell.map_or(" ", Cell::symbol));
                x += 1;
            }
            let cells = x - start;
            let (left, top) = (start * CELL_WIDTH, y * CELL_HEIGHT);
            if let Some(bg) = &first.bg {
                out.push_str(&format!(
                    "<rect x=\"{left}\" y=\"{top}\" width=\"{}\" height=\"{CELL_HEIGHT}\" fill=\"{bg}\"/>\n",
                    cells * CELL_WIDTH
                ));
            }
            if text.trim().is_empty() {
                continue;
            }
            let mut attributes = format!("fill=\"{}\"", first.fg);
            for (on, attribute) in [
                (first.bold, " font-weight=\"bold\""),
                (first.dim, " opacity=\"0.6\""),
                (first.italic, " font-style=\"italic\""),
                (first.underlined, " text-decoration=\"underline\""),
            ] {
                if on {
                    attributes.push_str(attribute);
                }
            }
            out.push_str(&format!(
                "<text x=\"{left}\" y=\"{}\" textLength=\"{}\" lengthAdjust=\"spacingAndGlyphs\" \
                 xml:space=\"preserve\" {attributes}>{}</text>\n",
                top + CELL_HEIGHT - 5,
                cells * CELL_WIDTH,
                escaped(&text)
            ));
        }
    }
    out.push_str("</svg>\n");
    out
}

/// A picture of 960 × 480 pixels, red on its left and blue on its right, as a
/// bridge makes one of an image a tool returned: larger than a thumbnail, so
/// one a terminal that draws pixels is sent.
pub fn sharp_picture() -> niobe_core::thumbnail::Thumbnail {
    niobe_core::thumbnail::Thumbnail::of(&wide_png()).expect("a PNG decodes")
}

/// The image [`sharp_picture`] is a picture of, as one attached to a prompt.
pub fn sharp_image() -> niobe_core::image::Image {
    niobe_core::image::Image::from_bytes(wide_png())
        .expect("a PNG signature")
        .thumbnailed()
}

/// A PNG of 960 × 480 pixels, its left half red and its right half blue.
pub fn wide_png() -> Vec<u8> {
    let row: Vec<u8> = (0..960)
        .flat_map(|x| match x < 480 {
            true => [200, 30, 30],
            false => [30, 30, 200],
        })
        .collect();
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 960, 480);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("sides above zero");
    writer
        .write_image_data(&row.repeat(480))
        .expect("as many pixels as the sides say");
    writer.finish().expect("an image written whole");
    bytes
}

/// The character a terminal fills with a part of a picture, by the kitty
/// graphics protocol.
pub const PLACEHOLDER: char = '\u{10eeee}';
