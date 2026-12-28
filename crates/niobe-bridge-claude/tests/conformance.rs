// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The shapes the recordings carry, against the shapes this bridge was
//! written for.
//!
//! The recordings in `tests/fixtures/` are the protocol as the `claude` CLI
//! actually printed it, and every other test in this crate asserts what the
//! bridge *makes* of them. This one asserts what is *in* them: every message
//! type, every `system` subtype, every content block and every stream event,
//! against a list that is checked in.
//!
//! That list is the point. A CLI release that adds a message type, or moves
//! one, changes the recordings — and a shape the bridge silently passes over
//! (a content block it has no place for, a stream event it ignores) produces
//! no warning at runtime and no failure anywhere else. Here it is a red test
//! naming the shape, which is what stops a new protocol version from being
//! read wrong in silence.

#![allow(
    clippy::expect_used,
    clippy::print_stdout,
    reason = "test helpers: a failed expectation is the test failing, and a skipped check says so"
)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use niobe_bridge_claude::conformance;

/// Every shape the recordings carry, sorted.
///
/// One entry per distinct thing the CLI can put on a line: a message `type`, a
/// `system` subtype, the body of a `stream_event`, and the kind of a content
/// block or of a delta.
///
/// Adding a shape here is a decision that the bridge handles it — reads it,
/// passes over it on purpose, or reports it. Do not add one to quiet the test.
const SHAPES: &[&str] = &[
    // What a recording deliberately holds that cannot be read at all: a line
    // that is not JSON, and a type from a later release on each carrier. The
    // first becomes a warning entry and each unknown type a notice, never the
    // end of the session, which is the behaviour the other tests in this crate
    // assert.
    "(not json)",
    "a_message_type_from_a_later_version",
    "teleport",
    // The live stream.
    "assistant",
    // A picture file the agent read, given back as base64; the call's end
    // carries a thumbnail of it, and its output holds nothing of it.
    "block/tool_result/image",
    // A tool's result given back as blocks rather than a string; its text is
    // what the call's output is read from.
    "block/tool_result/text",
    // The tools a `ToolSearch` found, each by its name. There is no text in
    // one, so the call's output holds nothing of it.
    "block/tool_result/tool_reference",
    "control_request/can_use_tool",
    "rate_limit_event",
    "result/success",
    // A turn an interrupt stopped: its `terminal_reason` says it was aborted,
    // and it ends as the operator's stop rather than as a failure.
    "result/error_during_execution",
    // The two below are in `hand-written.jsonl` rather than a recording: a
    // prompt the CLI withdraws, which becomes a withdrawal of the question,
    // and a turn stopped by the budget, which ends the turn as a failure.
    "control_cancel_request",
    "result/error_max_budget_usd",
    "stream_event/content_block_delta",
    "stream_event/message_delta",
    "stream_event/message_start",
    // The frame around a block and a message, passed over on purpose: the
    // text is on the deltas and the counts are on `message_delta`.
    "stream_event/content_block_start",
    "stream_event/content_block_stop",
    "stream_event/message_stop",
    "system/compact_boundary",
    "system/init",
    // What the CLI would show its own operator, passed on in its words.
    "system/notification",
    "system/permission_denied",
    "system/status",
    // Read where it names a sub-agent's call: the first is how a sub-agent
    // launched in the background ends, with its answer, and the second the
    // step it is on. One naming a background command is passed over.
    "system/task_notification",
    "system/task_progress",
    // Read where the task is a sub-agent's: it names the agent by the CLI's
    // own id beside the call it works under, which is how one that finished
    // and was sent a message is known to be at work again.
    "system/task_started",
    "system/thinking_tokens",
    // Sub-agent and background-task bookkeeping, recorded from Claude Code
    // 2.1.278. Each is passed over on purpose: what it says is already folded
    // from the call, the spawn and the notification. `translate.rs` gives the
    // reason for each.
    "system/background_tasks_changed",
    "system/task_updated",
    // The CLI's slash-command list: as it stood when the CLI answered the
    // `initialize` a session opens with, and whole again whenever it changes,
    // recorded from Claude Code 2.1.282. Each replaces the list before it.
    "control_response/success",
    "system/commands_changed",
    // A request of Niobe's the CLI refused, recorded from Claude Code 2.1.292
    // as the reconnect of an MCP server that cannot be started: said with the
    // server's name and the CLI's reason, as a refused change is said.
    "control_response/error",
    // A tool call still running, recorded from Claude Code 2.1.287 as a
    // heartbeat every thirty seconds. Passed over on purpose: it carries no
    // tokens, and the shell times a running call off its own clock.
    "tool_progress",
    // Where the operator's message stands (`queued`, `started`, `completed`,
    // `cancelled`), recorded from Claude Code 2.1.323 (`queued-prompts.jsonl`)
    // and read only for when the CLI takes in a message it held; and that the
    // permission classifier is checking a call, from Claude Code 2.1.292's own
    // source (`lifecycle.jsonl`), passed over on purpose, since the call is on
    // screen before its check.
    "command_lifecycle",
    "system/permission_check_status",
    // The prompt the CLI guesses the operator sends next, recorded from Claude
    // Code 2.1.333 (`prompt-suggestion.jsonl`) once `initialize` asked for
    // `promptSuggestions`: offered in an empty composer, never sent unasked.
    "prompt_suggestion",
    // `/clear`, recorded from Claude Code 2.1.282: the conversation starts
    // over and the CLI's running totals with it, which the translator reads as
    // the point the totals are measured from again.
    "conversation_reset",
    "user",
    // Content blocks and deltas, which ride on both the stream and the
    // transcript.
    "block/text",
    "block/thinking",
    "block/tool_result",
    "block/tool_use",
    "delta/text_delta",
    "delta/thinking_delta",
    // A tool call's arguments as they are typed, and a thinking block's
    // signature: passed over, because the complete call arrives on the
    // `assistant` message and a signature says nothing about the session.
    "delta/input_json_delta",
    "delta/signature_delta",
    // The transcript's own records: what the session cost, how it was gating
    // calls, what the CLI titled it, and the CLI's furniture.
    "agent-name",
    "ai-title",
    "attachment",
    "bridge-session",
    "cost-state",
    "file-history-snapshot",
    "last-prompt",
    "mode",
    "permission-mode",
    "pr-link",
    "queue-operation",
    "system/local_command",
    // A session against a stand-in for the API that fails on cue, recorded
    // from Claude Code 2.1.296 on both carriers (`api-errors.jsonl` and its
    // transcript). A retried request is `api_retry` on the live stream and
    // `api_error` in the transcript, each an error entry saying which retry
    // it is; a refusal with no model to fall back on is a warning, and the
    // CLI's banner is shown at the level it names. The stop hook the session
    // ran is written only into the transcript, and passed over there.
    "system/api_error",
    "system/api_retry",
    "system/informational",
    "system/model_refusal_no_fallback",
    "system/stop_hook_summary",
];

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Every recording in `tests/fixtures/`, live streams and transcripts alike.
fn recordings() -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut directories = vec![fixtures()];
    while let Some(directory) = directories.pop() {
        let entries = std::fs::read_dir(&directory).expect("the fixture directory is readable");
        for entry in entries {
            let path = entry.expect("a fixture directory entry").path();
            if path.is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|ext| ext == "jsonl") {
                found.push(path);
            }
        }
    }
    found.sort();
    assert!(!found.is_empty(), "there are recordings to read");
    found
}

/// The shapes one recorded line carries.
fn shapes_of(line: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return vec!["(not json)".to_owned()];
    };
    let at = |path: &[&str]| -> Option<String> {
        let mut cursor = &value;
        for key in path {
            cursor = cursor.get(key)?;
        }
        cursor.as_str().map(str::to_owned)
    };
    let kind = at(&["type"]).unwrap_or_else(|| "(untyped)".to_owned());
    let named =
        |part: Option<String>| format!("{kind}/{}", part.unwrap_or_else(|| "(none)".to_owned()));

    let mut shapes = vec![match kind.as_str() {
        "system" | "result" => named(at(&["subtype"])),
        "control_request" => named(at(&["request", "subtype"])),
        "control_response" => named(at(&["response", "subtype"])),
        "stream_event" => named(at(&["event", "type"])),
        _ => kind.clone(),
    }];
    if let Some(delta) = at(&["event", "delta", "type"]) {
        shapes.push(format!("delta/{delta}"));
    }
    if let Some(blocks) = value
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(serde_json::Value::as_array)
    {
        for block in blocks {
            let kind = block
                .get("type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("(untyped)");
            shapes.push(format!("block/{kind}"));
            // What a tool gave back is blocks of its own where it is not a
            // plain string, and a kind the bridge does not read there is one
            // it passes over as surely as one at the top.
            if let Some(nested) = block.get("content").and_then(serde_json::Value::as_array) {
                for inner in nested {
                    let inner = inner
                        .get("type")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("(untyped)");
                    shapes.push(format!("block/{kind}/{inner}"));
                }
            }
        }
    }
    shapes
}

/// The version a recorded line names, under the key its carrier writes it
/// under: `claude_code_version` on a live `system`/`init`, whose schema in the
/// shipped CLI names it that, and `version` on a transcript record.
///
/// A line is read under one key and never the other, so a recording that
/// spells the key the way the *other* carrier does fails rather than passing
/// on a field the bridge would never look at.
fn version_in(line: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(line).ok()?;
    let at = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let init = value.get("type").and_then(serde_json::Value::as_str) == Some("system")
        && value.get("subtype").and_then(serde_json::Value::as_str) == Some("init");
    match init {
        true => {
            assert!(
                at("version").is_none(),
                "a live `system`/`init` names the CLI release under `claude_code_version`, which \
                 is the key the shipped CLI's own init schema uses and the one this bridge reads. \
                 A recording that writes `version` there describes a message no CLI sends: {line}"
            );
            at("claude_code_version")
        }
        false => at("version"),
    }
}

fn lines_of(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .expect("a recording is readable")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_shape_in_the_recordings_is_one_this_bridge_was_written_for() {
    let mut found = BTreeSet::new();
    for path in recordings() {
        for line in lines_of(&path) {
            found.extend(shapes_of(&line));
        }
    }
    let expected: BTreeSet<&str> = SHAPES.iter().copied().collect();
    let found_names: BTreeSet<&str> = found.iter().map(String::as_str).collect();

    let new: Vec<&str> = found_names.difference(&expected).copied().collect();
    assert!(
        new.is_empty(),
        "the recordings carry shapes this bridge was not written for: {new:?}. Read what the CLI \
         now sends, decide what the bridge does with it — folds it, passes over it, or reports it \
         — and only then add it to SHAPES."
    );

    let gone: Vec<&str> = expected.difference(&found_names).copied().collect();
    assert!(
        gone.is_empty(),
        "SHAPES names shapes no recording carries any more: {gone:?}. A shape with no recording \
         behind it is a claim about the protocol that nothing checks."
    );
}

/// The keys a sub-agent's own figures are read from, per shape: the shape as
/// [`shapes_of`] names it, and each key as a path into the line with what it
/// must hold.
///
/// A shape can stay in the inventory above while a release stops putting one
/// of these in it, and the bridge would then report nothing about the agent —
/// an Activity row with no model or no step, and no error anywhere. Here a
/// recording that lacks one fails, naming the key.
const SUB_AGENT_KEYS: &[(&str, &[&str], Kind)] = &[
    ("system/task_started", &["task_id"], Kind::Text),
    ("system/task_started", &["task_type"], Kind::Text),
    ("system/task_progress", &["tool_use_id"], Kind::Text),
    ("system/task_progress", &["description"], Kind::Text),
    (
        "system/task_progress",
        &["usage", "total_tokens"],
        Kind::Count,
    ),
    ("system/task_notification", &["tool_use_id"], Kind::Text),
    ("system/task_notification", &["summary"], Kind::Text),
    (
        "system/task_notification",
        &["usage", "total_tokens"],
        Kind::Count,
    ),
    ("assistant", &["message", "model"], Kind::Text),
];

/// The ids of the calls in a recording that spawn a sub-agent, under either
/// name the CLI gives the tool.
fn agent_calls(lines: &[String]) -> BTreeSet<String> {
    lines
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|value| value.get("message")?.get("content")?.as_array().cloned())
        .flatten()
        .filter(|block| {
            block.get("type").and_then(serde_json::Value::as_str) == Some("tool_use")
                && matches!(
                    block.get("name").and_then(serde_json::Value::as_str),
                    Some("Agent" | "Task")
                )
        })
        .filter_map(|block| block.get("id")?.as_str().map(str::to_owned))
        .collect()
}

/// What a key has to hold for the bridge to read it.
#[derive(Debug, Clone, Copy)]
enum Kind {
    Text,
    Count,
}

#[test]
fn every_recorded_sub_agent_report_carries_the_keys_its_figures_are_read_from() {
    let mut checked = BTreeSet::new();
    for path in recordings() {
        let lines = lines_of(&path);
        let agents = agent_calls(&lines);
        for line in lines {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            // Only a sub-agent's own messages are read for its model.
            if value.get("type").and_then(serde_json::Value::as_str) == Some("assistant")
                && value
                    .get("parent_tool_use_id")
                    .is_none_or(serde_json::Value::is_null)
            {
                continue;
            }
            // A task the CLI runs for a shell command is reported in the same
            // shapes — Claude Code 2.1.287 sends a `task_notification` with no
            // `usage` for one in the foreground — and the bridge reads only
            // the ones naming a sub-agent's call.
            if value.get("type").and_then(serde_json::Value::as_str) == Some("system")
                && value
                    .get("tool_use_id")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|id| !agents.contains(id))
            {
                continue;
            }
            let shapes = shapes_of(&line);
            for (shape, key, kind) in SUB_AGENT_KEYS {
                if shapes.first().map(String::as_str) != Some(*shape) {
                    continue;
                }
                let held = key.iter().try_fold(&value, |cursor, part| cursor.get(part));
                let readable = match kind {
                    Kind::Text => held.and_then(serde_json::Value::as_str).is_some(),
                    Kind::Count => held.and_then(serde_json::Value::as_u64).is_some(),
                };
                assert!(
                    readable,
                    "{}: a `{shape}` line has no {kind:?} at `{}`, which is where the bridge reads \
                     a sub-agent's figures from: {line}",
                    path.display(),
                    key.join(".")
                );
                checked.insert((*shape, key.join(".")));
            }
        }
    }
    let unchecked: Vec<String> = SUB_AGENT_KEYS
        .iter()
        .filter(|(shape, key, _)| !checked.contains(&(*shape, key.join("."))))
        .map(|(shape, key, _)| format!("{shape} {}", key.join(".")))
        .collect();
    assert!(
        unchecked.is_empty(),
        "no recording holds a line to check these against: {unchecked:?}"
    );
}

/// A read-back sub-agent's model and answer come from its own transcript,
/// which is found by the call its `.meta.json` names in `toolUseId`, and its
/// model from `message.model` on its messages. A release that stopped writing
/// either would leave every read-back agent with label and state only, and
/// nothing failing.
#[test]
fn every_recorded_sub_agent_transcript_names_its_call_and_its_model() {
    let agents: Vec<PathBuf> = recordings()
        .into_iter()
        .filter(|path| path.parent().is_some_and(|dir| dir.ends_with("subagents")))
        .collect();
    assert!(
        !agents.is_empty(),
        "no recording holds a sub-agent's transcript"
    );
    for path in agents {
        let meta = path.with_extension("meta.json");
        let meta: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&meta).expect("a sub-agent's transcript has a description"),
        )
        .expect("the description is JSON");
        assert!(
            meta.get("toolUseId")
                .and_then(serde_json::Value::as_str)
                .is_some(),
            "{}: its description names no `toolUseId`",
            path.display()
        );
        for line in lines_of(&path) {
            let value: serde_json::Value = serde_json::from_str(&line).expect("a recorded line");
            if value.get("type").and_then(serde_json::Value::as_str) != Some("assistant") {
                continue;
            }
            assert!(
                value
                    .pointer("/message/model")
                    .and_then(serde_json::Value::as_str)
                    .is_some(),
                "{}: a message names no model: {line}",
                path.display()
            );
        }
    }
}

/// The context meter's window is the `contextWindow` of each `modelUsage`
/// entry. A release that stopped sending it would leave the meter on the
/// published table without anything failing, so every recorded entry is held
/// to carrying it.
#[test]
fn every_recorded_model_usage_entry_carries_its_context_window() {
    let mut checked = 0;
    for path in recordings() {
        for line in lines_of(&path) {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if value.get("type").and_then(serde_json::Value::as_str) != Some("result") {
                continue;
            }
            let Some(entries) = value
                .get("modelUsage")
                .and_then(serde_json::Value::as_object)
            else {
                continue;
            };
            for (model, entry) in entries {
                assert!(
                    entry
                        .get("contextWindow")
                        .and_then(serde_json::Value::as_u64)
                        .is_some(),
                    "{}: the `modelUsage` entry for {model} has no `contextWindow`: {line}",
                    path.display()
                );
                checked += 1;
            }
        }
    }
    assert!(checked > 0, "no recording holds a `modelUsage` entry");
}

/// How a recorded shell command's result says how the command exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ShellEnding {
    /// A success with the CLI's report beside it, whose `interrupted` is what
    /// the bridge reads before it calls the command's status zero.
    Reported,
    /// A failure whose result opens with `Exit code <n>`, which is where the
    /// status of a command that failed is read from.
    ExitLine,
}

/// The tool each recorded call was made with, by its id.
fn calls_in(lines: &[String]) -> std::collections::BTreeMap<String, String> {
    let mut calls = std::collections::BTreeMap::new();
    for line in lines {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        for block in blocks_of(&value) {
            if let (Some("tool_use"), Some(id), Some(name)) = (
                block.get("type").and_then(serde_json::Value::as_str),
                block.get("id").and_then(serde_json::Value::as_str),
                block.get("name").and_then(serde_json::Value::as_str),
            ) {
                calls.insert(id.to_owned(), name.to_owned());
            }
        }
    }
    calls
}

fn blocks_of(value: &serde_json::Value) -> Vec<&serde_json::Value> {
    value
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(serde_json::Value::as_array)
        .map(|blocks| blocks.iter().collect())
        .unwrap_or_default()
}

/// What a shell command's result carries that the bridge reads its exit
/// status from, or `None` where it carries neither.
///
/// A success with no report at all is left alone: the CLI writes none beside
/// a sub-agent's commands, and the bridge then names no status, which is the
/// reading `translate.rs` asserts.
fn shell_ending(value: &serde_json::Value, block: &serde_json::Value) -> Option<ShellEnding> {
    let failed = block.get("is_error").and_then(serde_json::Value::as_bool) == Some(true);
    let text = block
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let report = value
        .get("tool_use_result")
        .or_else(|| value.get("toolUseResult"))
        .filter(|report| report.is_object());
    match (failed, report) {
        (true, _) => text
            .strip_prefix("Exit code ")
            .and_then(|rest| rest.lines().next())
            .and_then(|status| status.trim().parse::<i32>().ok())
            .map(|_| ShellEnding::ExitLine),
        (false, Some(report)) => {
            assert!(
                report
                    .get("interrupted")
                    .and_then(serde_json::Value::as_bool)
                    .is_some(),
                "a shell command's report carries no boolean `interrupted`, which the bridge reads \
                 before it calls a success an exit of zero: {value}"
            );
            Some(ShellEnding::Reported)
        }
        (false, None) => None,
    }
}

#[test]
fn every_recorded_shell_result_carries_what_its_exit_status_is_read_from() {
    let mut seen = BTreeSet::new();
    for path in recordings() {
        let lines = lines_of(&path);
        let calls = calls_in(&lines);
        for line in &lines {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            for block in blocks_of(&value) {
                let shell = block
                    .get("tool_use_id")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|id| calls.get(id))
                    .is_some_and(|name| name == "Bash");
                if shell {
                    seen.extend(shell_ending(&value, block));
                }
            }
        }
    }
    assert_eq!(
        seen,
        BTreeSet::from([ShellEnding::Reported, ShellEnding::ExitLine]),
        "no recording holds a shell command that ended each way the bridge reads a status from. \
         A release that stopped writing either would leave every command's status unnamed with \
         nothing failing."
    );
}

/// The keys each model the answer to `initialize` lists is read from: the id
/// the CLI takes it by, the name it shows, and what it says it is for.
///
/// Recorded from Claude Code 2.1.288 under `models`. A release that renamed
/// one would leave the model picker offering nothing the backend listed, or
/// rows with no name, and nothing failing; here it is a recording that lacks
/// the key, by name.
const MODEL_KEYS: &[&str] = &["value", "displayName", "description"];

#[test]
fn every_recorded_initialize_answer_lists_its_models_by_the_keys_they_are_read_from() {
    let mut listed = 0;
    for path in recordings() {
        for line in lines_of(&path) {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let Some(models) = value
                .pointer("/response/response/models")
                .and_then(serde_json::Value::as_array)
            else {
                continue;
            };
            for model in models {
                for key in MODEL_KEYS {
                    assert!(
                        model.get(key).and_then(serde_json::Value::as_str).is_some(),
                        "{}: a model the answer to `initialize` lists has no `{key}`, which is \
                         where the bridge reads it from: {model}",
                        path.display()
                    );
                }
                listed += 1;
            }
        }
    }
    assert!(
        listed > 0,
        "no recording holds an answer to `initialize` that lists the models"
    );
}

#[test]
fn every_recording_says_which_cli_version_it_was_recorded_from() {
    for path in recordings() {
        let versions: BTreeSet<String> = lines_of(&path)
            .iter()
            .filter_map(|line| version_in(line))
            .collect();
        assert!(
            !versions.is_empty(),
            "{} names no CLI version. A recording whose version is not in it cannot be re-recorded \
             against the right release.",
            path.display()
        );
        for version in versions {
            assert!(
                conformance::RECORDED.contains(&version.as_str()),
                "{} was recorded from Claude Code {version}, which conformance::RECORDED does not \
                 name.",
                path.display()
            );
        }
    }
}

/// Asks the `claude` installed on this machine, which updates itself: the day
/// it moves to a series nobody recorded, this fails for a commit that changed
/// nothing. So it is run by hand, as AGENTS.md says, rather than by every
/// `cargo test`. Run where no `claude` answers with its version, it fails:
/// it is asked for only to check an installed release, and passing would say
/// one was checked.
#[test]
#[ignore = "reads the machine's own claude; run with --ignored after it updates"]
fn the_installed_cli_is_a_release_these_recordings_cover() {
    let binary = niobe_bridge_claude::BINARY;
    let output = Command::new(binary)
        .arg("--version")
        .output()
        .unwrap_or_else(|error| {
            panic!("`{binary} --version` did not run ({error}): there is no CLI here to check")
        });
    let said = String::from_utf8_lossy(&output.stdout);
    let installed = output
        .status
        .success()
        .then(|| said.split_whitespace().next())
        .flatten()
        .unwrap_or_else(|| {
            panic!(
                "`{binary} --version` said no version ({}): there is no release to check",
                output.status
            )
        });

    assert!(
        conformance::recorded(installed),
        "the installed CLI is Claude Code {installed}, and this bridge's recordings are of {:?}. \
         Record a session from {installed} into tests/fixtures/, read what changed, and name it in \
         conformance::RECORDED.",
        conformance::RECORDED
    );
}

/// The tools a recorded `init` lists that are put under no kind of work on
/// purpose, each with why.
const OTHER_ON_PURPOSE: &[&str] = &[
    // A shell: what it did is read from the command each call ran, not from
    // the tool's name, and a call with no command is put under what nothing
    // else says.
    "Bash",
    // What these do is not in their names, and no recording holds a call to
    // either to read it from: each is shown by its own name.
    "DesignSync",
    "ReportFindings",
    "SavePlugin",
];

/// Every tool the CLI says it offers is put under the kind of work its name
/// says, so that a release adding tools of its own does not leave the
/// Activity pane counting the agent's ordinary work as `Other`.
#[test]
fn every_tool_a_recorded_init_lists_is_put_under_a_kind_of_work() {
    use niobe_core::work::{Work, of_call};

    let mut listed = BTreeSet::new();
    for path in recordings() {
        for line in lines_of(&path) {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if value.get("type").and_then(serde_json::Value::as_str) != Some("system")
                || value.get("subtype").and_then(serde_json::Value::as_str) != Some("init")
            {
                continue;
            }
            let tools = value.get("tools").and_then(serde_json::Value::as_array);
            listed.extend(
                tools
                    .into_iter()
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned),
            );
        }
    }
    assert!(!listed.is_empty(), "no recorded `init` lists its tools");

    let unread: Vec<&str> = listed
        .iter()
        .map(String::as_str)
        .filter(|tool| of_call(tool, None, None, "{}").work == Work::Other)
        .filter(|tool| !OTHER_ON_PURPOSE.contains(tool))
        .collect();
    assert!(
        unread.is_empty(),
        "the CLI offers tools that read as `Other`: {unread:?}. Put each under the kind of work \
         it does in `niobe_core::work`, or list it in OTHER_ON_PURPOSE with why."
    );
}

/// The reason the CLI gives for asking, and for refusing, is read off the
/// recordings: a release that renamed the field would leave every question
/// reading as routine, and nothing else here would say so.
#[test]
fn the_recordings_still_carry_the_reason_a_call_was_asked_or_refused() {
    let mut asked = 0;
    let mut refused = 0;
    for path in recordings() {
        let text = std::fs::read_to_string(&path).expect("a recording reads");
        for line in text.lines() {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let has_reason = |at: &serde_json::Value| {
                at.get("decision_reason")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|said| !said.is_empty())
            };
            match value.get("type").and_then(serde_json::Value::as_str) {
                Some("control_request") if value.get("request").is_some_and(has_reason) => {
                    asked += 1;
                }
                Some("system")
                    if value.get("subtype").and_then(serde_json::Value::as_str)
                        == Some("permission_denied")
                        && has_reason(&value) =>
                {
                    refused += 1;
                }
                _ => {}
            }
        }
    }
    assert!(asked >= 3, "no recorded question carries a reason: {asked}");
    assert!(refused >= 1, "no recorded refusal carries one: {refused}");
}

/// Whether a plan may spend beyond its fee is read from the `overageStatus`
/// and `overageDisabledReason` of a `rate_limit_event`, against the values
/// Claude Code 2.1.309's schema lists. A recording that holds another value
/// is a release the bridge would read as saying nothing, so it fails here
/// rather than going unnoticed.
#[test]
fn every_recorded_overage_state_is_one_the_bridge_reads() {
    const STATUSES: [&str; 3] = ["allowed", "allowed_warning", "rejected"];
    const REASONS: [&str; 13] = [
        "overage_not_provisioned",
        "org_level_disabled",
        "org_level_disabled_until",
        "out_of_credits",
        "seat_tier_level_disabled",
        "member_level_disabled",
        "seat_tier_zero_credit_limit",
        "group_zero_credit_limit",
        "member_zero_credit_limit",
        "org_service_level_disabled",
        "no_limits_configured",
        "fetch_error",
        "unknown",
    ];
    let mut checked = 0;
    for path in recordings() {
        for line in lines_of(&path) {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let Some(info) = value.get("rate_limit_info") else {
                continue;
            };
            if let Some(status) = info.get("overageStatus") {
                let status = status.as_str().unwrap_or_default();
                assert!(
                    STATUSES.contains(&status),
                    "{}: an `overageStatus` the bridge does not read: {line}",
                    path.display()
                );
                checked += 1;
            }
            if let Some(reason) = info.get("overageDisabledReason") {
                let reason = reason.as_str().unwrap_or_default();
                assert!(
                    REASONS.contains(&reason),
                    "{}: an `overageDisabledReason` the bridge does not read: {line}",
                    path.display()
                );
            }
        }
    }
    assert!(checked > 0, "no recording says whether overage is allowed");
}
