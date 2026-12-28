// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A recorded `claude` stream translated and folded.
//!
//! The expected numbers are the ones written into
//! `tests/fixtures/README.md` and derivable from the fixture with `jq`, not
//! numbers this crate produced, so a bug in the translation cannot agree with
//! itself.

use niobe_bridge_claude::{Translator, transcript};
use niobe_core::event::{
    AgentId, AgentOutcome, Backend, Billing, CompactTrigger, Event, PermissionDecision,
    ToolOutcome, UsageWindow,
};
use niobe_core::session::SessionState;

/// A two-turn session as the CLI prints it.
const FIXTURE: &str = include_str!("fixtures/stream-json.jsonl");
const SUB_AGENTS: &str = include_str!("fixtures/sub-agents.jsonl");

/// Every event the fixture translates to, in order.
fn translated() -> Vec<Event> {
    let mut translator = Translator::new("max");
    FIXTURE
        .lines()
        .filter(|line| !line.trim().is_empty())
        .flat_map(|line| translator.line(line))
        .collect()
}

fn usage_records(events: &[Event]) -> Vec<&niobe_core::Usage> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Usage(usage) => Some(usage),
            _ => None,
        })
        .collect()
}

fn warnings(events: &[Event]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Error { message, fatal } => {
                assert!(
                    !fatal,
                    "a message the bridge could not read ended the session"
                );
                Some(message.as_str())
            }
            _ => None,
        })
        .collect()
}

/// The recording is of a claude.ai login: its `init` names no API key and its
/// `result`s say Anthropic's own API served every model.
#[test]
fn the_recorded_login_is_read_as_a_plan_after_its_first_turn() {
    let events = translated();
    let reports: Vec<Billing> = events
        .iter()
        .filter_map(|event| match event {
            Event::Billing { billing } => Some(*billing),
            _ => None,
        })
        .collect();
    assert_eq!(
        reports,
        [Billing::Plan],
        "reported once, when it was learnt"
    );
    assert_eq!(SessionState::replay(&events).billing(), Some(Billing::Plan));
}

#[test]
fn the_recorded_usage_windows_are_what_the_session_is_metered_against() {
    let state = SessionState::replay(&translated());
    let windows = state
        .usage_windows()
        .expect("the recording carries a rate_limit_event");

    assert_eq!(
        windows.five_hour,
        Some(UsageWindow {
            utilization: 0.68,
            resets_at: Some(1_789_689_600),
        })
    );
    assert_eq!(
        windows.seven_day,
        Some(UsageWindow {
            utilization: 0.27,
            resets_at: Some(1_790_118_000),
        })
    );
    assert!(
        !windows.using_overage,
        "the recording is of a plan inside its windows"
    );
}

#[test]
fn a_recorded_stream_folds_into_the_totals_the_cli_reported() {
    let state = SessionState::replay(&translated());
    let totals = state.totals();

    // The six message_delta records, plus the tokens `modelUsage` reported for
    // a model that never produced a message of its own.
    assert_eq!(totals.input, 9 + 900);
    assert_eq!(totals.output, 115 + 10);
    assert_eq!(totals.cache_read, 5_700);
    assert_eq!(totals.cache_write, 185);
    assert_eq!(
        totals.reasoning, 0,
        "thinking tokens are a share of the output"
    );

    // Six per-message records with no money on them, and one cost record per
    // model per turn that had something new to report.
    assert_eq!(totals.records, 9);
    assert_eq!(
        totals.records_unsettled, 0,
        "every message record's model was settled by a cost record, so the \
         CLI's figure is the session's cost and not a floor under it"
    );
    assert!(totals.unsettled.is_empty());
    assert!(
        (totals.reported_cost_usd - 0.091).abs() < 1e-9,
        "the session cost {} rather than the 0.091 the CLI reported",
        totals.reported_cost_usd
    );
}

/// While a turn is in flight the CLI has reported its tokens and none of its
/// money, and what the operator is owed is a running figure rather than
/// nothing. The fold prices none of it; it says which tokens no cost covers,
/// in the shape a price table takes.
#[test]
fn a_turn_in_flight_says_which_tokens_no_cost_covers() {
    let events = translated();
    let first_cost = events
        .iter()
        .position(|event| matches!(event, Event::Usage(usage) if usage.cost_usd.is_some()))
        .expect("the recording closes a turn with a cost");

    let mid_turn = SessionState::replay(&events[..first_cost]);
    let totals = mid_turn.totals();

    assert!(totals.records_unsettled > 0, "no cost has landed yet");
    let owed: u64 = totals
        .unsettled
        .values()
        .map(|owed| owed.total().tokens())
        .sum();
    assert_eq!(
        owed,
        totals.tokens(),
        "every token reported so far is still owed for"
    );
    assert!(
        totals
            .unsettled
            .values()
            .flat_map(|owed| owed.records())
            .all(|usage| usage.cost_usd.is_none()),
        "what is owed for carries no cost of its own"
    );
    let records: usize = totals
        .unsettled
        .values()
        .map(|owed| owed.records().len())
        .sum();
    assert_eq!(
        records as u64, totals.records_unsettled,
        "each record owed for is kept, so each can be priced as its request"
    );
}

/// Anthropic bills a cache write bought for an hour at twice the input rate
/// and one bought for five minutes at 1.25×, so which lifetime a write was
/// bought for is the difference between a bill and a guess. The CLI states it
/// per message, in `cache_creation`, and the recording carries both.
#[test]
fn each_message_says_which_lifetime_its_cache_writes_were_bought_for() {
    let events = translated();
    let split: Vec<(u64, Option<u64>)> = usage_records(&events)
        .into_iter()
        .filter(|usage| usage.cost_usd.is_none())
        .map(|usage| (usage.cache_write, usage.cache_write_1h))
        .collect();

    // `msg_2`'s 50 writes were bought for five minutes; every other message's
    // were bought for the hour. Both readings are in `stream-json.jsonl`, and
    // the table in `tests/fixtures/README.md` is where they are written down.
    assert_eq!(
        split,
        [
            (100, Some(100)),
            (50, Some(0)),
            (10, Some(10)),
            (10, Some(10)),
            (10, Some(10)),
            (5, Some(5))
        ]
    );

    let state = SessionState::replay(&events);
    let totals = state.totals();
    assert_eq!(totals.cache_write, 185);
    assert_eq!(
        totals.cache_write_1h, 135,
        "185 written, of which 50 for five minutes"
    );
}

#[test]
fn the_per_message_tokens_add_up_to_what_the_cli_reported_for_the_turn() {
    // The bridge checks this itself on every `result` and says so when it
    // fails, so the absence of that report is the assertion.
    let events = translated();
    let differs: Vec<&Event> = events
        .iter()
        .filter(|event| matches!(event, Event::TurnTotalDiffers { .. }))
        .collect();

    assert!(differs.is_empty(), "{differs:?}");
}

#[test]
fn usage_is_folded_from_the_stream_events_not_from_the_assistant_snapshot() {
    // `msg_1` carries `usage.output_tokens: 2` on its `assistant` line — the
    // count at the moment that line was written — and finished at 40. Folding
    // the snapshot is the bug this asserts against.
    let events = translated();
    let first = usage_records(&events)
        .first()
        .copied()
        .cloned()
        .expect("the first message produced a usage record");

    assert_eq!(first.output, 40);
    assert_eq!(first.input, 3);
    assert_eq!(first.cache_read, 1_000);
    assert_eq!(first.cache_write, 100);
    assert_eq!(
        first.cache_write_1h,
        Some(100),
        "the CLI bought the hour, not the five minutes"
    );
    assert_eq!(first.model, "claude-sonnet-5");
}

#[test]
fn a_cost_is_reported_once_per_model_per_turn_that_cost_something_new() {
    let events = translated();
    let priced = usage_records(&events)
        .into_iter()
        .filter(|usage| usage.cost_usd.is_some())
        .count();

    assert_eq!(priced, 3);
}

#[test]
fn a_session_cost_that_runs_on_is_reported_as_what_the_turn_added() {
    let events = translated();
    let sonnet: Vec<f64> = usage_records(&events)
        .into_iter()
        .filter(|usage| usage.model == "claude-sonnet-5")
        .filter_map(|usage| usage.cost_usd)
        .collect();

    // `modelUsage` ran 0.05 then 0.09 for the session, so the turns cost 0.05
    // and 0.04. Adding the two totals would have reported 0.14.
    assert_eq!(sonnet.len(), 2);
    assert!((sonnet[0] - 0.05).abs() < 1e-9, "{sonnet:?}");
    assert!((sonnet[1] - 0.04).abs() < 1e-9, "{sonnet:?}");
}

fn notices(events: &[Event]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Notice { message } => Some(message.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_message_type_the_bridge_does_not_know_is_a_notice_and_not_a_crash() {
    let events = translated();

    // A shape nobody read stays in front of the operator, as a notice: the
    // CLI did not say anything went wrong.
    assert!(
        notices(&events)
            .iter()
            .any(|n| n.contains("a_message_type_from_a_later_version")),
        "{events:?}"
    );
    // A line that is not JSON at all is something that could not be read.
    let complaints = warnings(&events);
    assert_eq!(complaints.len(), 1, "{complaints:?}");
    assert!(complaints[0].contains("could not read"), "{complaints:?}");
}

#[test]
fn a_session_that_opens_with_the_clis_command_list_opens_with_nothing_to_report() {
    const COMMANDS_CHANGED: &str = include_str!("fixtures/commands-changed.jsonl");
    let mut translator = Translator::new("max");
    let events: Vec<Event> = COMMANDS_CHANGED
        .lines()
        .filter(|line| !line.trim().is_empty())
        .flat_map(|line| translator.line(line))
        .collect();

    assert!(notices(&events).is_empty(), "{events:?}");
    assert!(warnings(&events).is_empty(), "{events:?}");
}

fn translate(recording: &str) -> Vec<Event> {
    let mut translator = Translator::new("max");
    recording
        .lines()
        .filter(|line| !line.trim().is_empty())
        .flat_map(|line| translator.line(line))
        .collect()
}

fn command_names(state: &SessionState) -> Vec<&str> {
    state
        .commands()
        .iter()
        .map(|command| command.name.as_str())
        .collect()
}

const SLASH_COMMAND: &str = include_str!("fixtures/slash-command.jsonl");

#[test]
fn the_command_list_comes_from_the_answer_to_initialize_and_from_every_change() {
    let events = translate(SLASH_COMMAND);
    let lists: Vec<usize> = events
        .iter()
        .filter_map(|event| match event {
            Event::Commands { commands } => Some(commands.len()),
            _ => None,
        })
        .collect();
    assert_eq!(lists, [4, 4], "the pushed change, then the answer");

    let state = SessionState::replay(&events);
    assert_eq!(
        command_names(&state),
        [
            "compact",
            "context",
            "fast",
            "code-review-graph:review_changes (MCP)"
        ]
    );
    let fast = &state.commands()[2];
    assert_eq!(fast.description, "Toggle fast mode (Opus 5.5)");
    assert_eq!(fast.argument_hint.as_deref(), Some("[on|off]"));
    assert_eq!(
        state.commands()[1].argument_hint,
        None,
        "an empty hint is a command that takes nothing"
    );
    assert!(warnings(&events).is_empty(), "{events:?}");
    assert!(notices(&events).is_empty(), "{events:?}");
}

#[test]
fn a_command_the_cli_runs_itself_answers_as_a_reply_that_cost_nothing() {
    let state = SessionState::replay(&translate(SLASH_COMMAND));
    let reply = state
        .last_assistant()
        .expect("the command's output is a reply");
    assert!(reply.starts_with("## Context Usage"), "{reply}");
    assert_eq!(state.turns().len(), 1);
    assert_eq!(state.totals().tokens(), 0);
}

#[test]
fn a_change_pushed_mid_session_replaces_the_list_the_cli_answered_with() {
    let events = translate(&format!(
        "{SLASH_COMMAND}\n{}",
        include_str!("fixtures/commands-changed.jsonl")
    ));
    let state = SessionState::replay(&events);
    assert_eq!(
        command_names(&state),
        ["deep-research", "design", "design-sync"],
        "the recorded change is the whole list, not an addition to it"
    );
}

const SKILL_MID_PROMPT: &str = include_str!("fixtures/skill-mid-prompt.jsonl");

/// Recorded: a skill and a command of the repository's own, each named in
/// the middle of a prompt, were run by the model through its `Skill` tool.
/// What the CLI marks as its own — its built-in commands and the skills it
/// bundles alike — is offered only where a prompt opens with it.
#[test]
fn what_the_cli_does_not_mark_as_its_own_is_honoured_anywhere_in_a_prompt() {
    let events = translate(SKILL_MID_PROMPT);
    let state = SessionState::replay(&events);
    let anywhere: Vec<(&str, bool)> = state
        .commands()
        .iter()
        .map(|command| (command.name.as_str(), command.mid_prompt))
        .collect();
    assert_eq!(
        anywhere,
        [
            ("shout", true),
            ("whisper", true),
            ("simplify", false),
            ("compact", false)
        ]
    );

    let skills: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolCallStart { name, input, .. } if name == "Skill" => {
                serde_json::from_str::<serde_json::Value>(input)
                    .ok()?
                    .get("skill")?
                    .as_str()
                    .map(str::to_owned)
            }
            _ => None,
        })
        .collect();
    assert_eq!(skills, ["shout", "whisper"], "{events:?}");
    assert!(warnings(&events).is_empty(), "{events:?}");
    assert!(notices(&events).is_empty(), "{events:?}");
}

/// An MCP server's prompt is not marked as the CLI's own, and runs only
/// where a prompt opens with it.
#[test]
fn a_servers_prompt_is_offered_only_where_a_prompt_opens_with_it() {
    let state = SessionState::replay(&translate(SLASH_COMMAND));
    let prompt = state
        .commands()
        .iter()
        .find(|command| command.name.ends_with(" (MCP)"))
        .expect("the recording lists one MCP prompt");
    assert!(!prompt.mid_prompt);
}

#[test]
fn what_the_session_ran_comes_from_the_cli_not_from_the_profile() {
    let events = translated();
    let Some(Event::SessionMeta(meta)) = events.first() else {
        panic!("the first event says what is running: {:?}", events.first());
    };

    assert_eq!(meta.backend, Backend::Claude);
    assert_eq!(meta.profile, "max");
    assert_eq!(meta.model.as_deref(), Some("claude-sonnet-5"));
    assert_eq!(meta.backend_session.as_deref(), Some("s-1"));
}

#[test]
fn tool_calls_and_their_results_reach_the_timeline_in_full() {
    let events = translated();
    let state = SessionState::replay(&events);
    let tools = state.tools();

    assert_eq!(tools.started, 3);
    assert_eq!(tools.finished, 3);
    assert_eq!(
        tools.denied, 1,
        "a call the CLI refused read as a tool that broke rather than one that was not allowed"
    );
    assert_eq!(tools.failed, 0);
    assert_eq!(tools.unmatched_ends, 0);
    assert_eq!(tools.by_name.get("Read"), Some(&1));
    assert_eq!(tools.by_name.get("Bash"), Some(&1));
    assert_eq!(tools.by_name.get("Task"), Some(&1));

    let read = events
        .iter()
        .find_map(|event| match event {
            Event::ToolCallEnd { name, .. } if name == "Read" => Some(event.clone()),
            _ => None,
        })
        .expect("the Read call finished");
    let Event::ToolCallEnd {
        input,
        output,
        bytes,
        outcome,
        ..
    } = read
    else {
        panic!("a tool call end");
    };
    assert_eq!(input, r#"{"file_path":"/repo/notes.txt"}"#);
    assert_eq!(output, "line one\nline two");
    assert_eq!(bytes, 17);
    assert_eq!(outcome, ToolOutcome::Ok);
}

#[test]
fn a_task_call_is_a_sub_agent_as_well_as_a_tool_call() {
    let events = translated();
    let state = SessionState::replay(&events);

    assert_eq!(state.agents_spawned(), 1);
    assert_eq!(state.agents_completed(), 1);
    assert!(state.running_agents().is_empty());
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::AgentSpawn { label, .. } if label == "check the tests"
        )),
        "the sub-agent was named by what it was asked to do"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::AgentExit { outcome, .. } if *outcome == AgentOutcome::Completed))
    );
}

#[test]
fn a_call_the_cli_refused_is_recorded_once_though_it_is_reported_twice() {
    // The CLI announces the refusal as it happens and lists it again in the
    // turn's closing `result`. Counting both would double every denial.
    let events = translated();
    let state = SessionState::replay(&events);

    assert_eq!(state.permissions_denied(), 1);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::PermissionResponse { decision, .. } if *decision == PermissionDecision::Deny
    )));
}

#[test]
fn a_prompt_the_cli_is_waiting_on_is_asked_and_kept_to_be_answered() {
    let mut translator = Translator::new("max");
    let events: Vec<Event> = FIXTURE
        .lines()
        .filter(|line| !line.trim().is_empty())
        .flat_map(|line| translator.line(line))
        .collect();

    let asked: Vec<&Event> = events
        .iter()
        .filter(|event| matches!(event, Event::PermissionRequest { .. }))
        .collect();
    let Some(Event::PermissionRequest {
        id,
        tool,
        input,
        target,
        agent,
        ..
    }) = asked.first().copied()
    else {
        panic!("the CLI asked before it read the file: {asked:?}");
    };

    assert_eq!(id.as_str(), "toolu_read");
    assert_eq!(tool, "Read");
    assert_eq!(input, r#"{"file_path":"/repo/notes.txt"}"#);
    assert_eq!(
        target.as_deref(),
        Some("/repo/notes.txt"),
        "a standing answer could not be written about this call"
    );
    assert_eq!(*agent, None, "the session's own call");

    // The event says what to show; this says what to address the answer to.
    let waiting = translator.take_asked();
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0].id.as_str(), "toolu_read");
    assert_eq!(waiting[0].request_id, "req_1");
    assert_eq!(
        waiting[0].input,
        serde_json::json!({ "file_path": "/repo/notes.txt" }),
        "an approval would have sent back arguments the operator never saw"
    );
    assert!(
        translator.take_asked().is_empty(),
        "the same prompt would be answered twice"
    );
}

#[test]
fn a_prompt_with_no_answer_in_the_recording_waits_until_its_turn_ends() {
    // The fixture is what the CLI printed; Niobe's answer goes the other way,
    // on standard input, so folding the recording alone leaves the prompt up
    // for as long as its turn runs — and no longer, because nothing waits on
    // an answer once the turn has ended.
    let events = translated();
    let asked = events
        .iter()
        .position(|event| {
            matches!(event, Event::PermissionRequest { id, .. } if id.as_str() == "toolu_read")
        })
        .expect("the recording asks about the read");
    let turn_end = asked
        + events[asked..]
            .iter()
            .position(|event| matches!(event, Event::TurnEnded))
            .expect("the turn ends after the prompt");

    let running = SessionState::replay(&events[..turn_end]);
    assert_eq!(
        running
            .pending_permissions()
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ["toolu_read"]
    );

    let state = SessionState::replay(&events);
    assert_eq!(state.permission_requests(), 2);
    assert_eq!(state.permissions_denied(), 1);
    assert!(state.pending_permissions().is_empty());
}

#[test]
fn a_compaction_the_cli_started_itself_is_reported_as_automatic() {
    let events = translated();
    let compacted: Vec<&Event> = events
        .iter()
        .filter(|event| matches!(event, Event::Compacted { .. }))
        .collect();

    assert_eq!(
        compacted,
        [&Event::Compacted {
            trigger: CompactTrigger::Auto,
            before: Some(41_000),
            after: None,
        }]
    );
}

#[test]
fn the_transcript_reads_as_the_session_happened() {
    let events = translated();
    let state = SessionState::replay(&events);

    assert_eq!(state.assistant_messages(), 3);
    assert_eq!(state.last_assistant(), Some("Done."));
    assert_eq!(
        state.errors(),
        1,
        "the line that is not JSON, and nothing else"
    );
    assert_eq!(state.fatal_error(), None);
}

/// A session that edits files, translated and folded.
///
/// The counts the fold ends with are checked against the ones
/// `git diff --numstat` printed for the same edits applied to the same files.
/// Both are in `tests/fixtures/README.md`; they were measured, not derived
/// from this crate, so a bug in the counting cannot agree with itself.
mod edits {
    use super::*;

    const EDITS: &str = include_str!("fixtures/edits.jsonl");

    fn translated() -> Vec<Event> {
        let mut translator = Translator::new("max").in_dir("/repo");
        EDITS
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .collect()
    }

    fn folded() -> SessionState {
        let events = translated();
        assert!(
            warnings(&events).is_empty(),
            "the fixture is not a stream this bridge reads: {:?}",
            warnings(&events)
        );
        SessionState::replay(&events)
    }

    /// `git diff --numstat` for the same edits: `catalog/fetch.ts` two edits
    /// deep, `catalog/conditional.ts` written new.
    #[test]
    fn the_files_a_session_edited_are_counted_the_way_git_counts_them() {
        let state = folded();
        let files = state.files();

        assert_eq!(
            files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec![
                "catalog/fetch.ts",
                "catalog/conditional.ts",
                "notes.md",
                "catalog/cache.ts",
            ],
            "the pane would list the files in an order the session did not touch them in"
        );

        // `4  2  catalog/fetch.ts` — one line replaced by three, then one by
        // one, and the path is the one `git` prints rather than the absolute
        // one the CLI sent.
        let fetch = &files[0];
        assert_eq!((fetch.added, fetch.removed), (4, 2));
        assert_eq!(fetch.changes, 2);
        assert!(fetch.added_stated() && fetch.removed_stated());

        // `3  0  catalog/conditional.ts` — a file that was not there before.
        let conditional = &files[1];
        assert_eq!((conditional.added, conditional.removed), (3, 0));
        assert!(conditional.added_stated() && conditional.removed_stated());
    }

    /// The two counts the calls' arguments cannot support, each marked rather
    /// than guessed where the CLI's report of the change is not beside the
    /// result — this fixture leaves those reports out. Both would be wrong if
    /// they were filled in, and both are under the truth rather than over it,
    /// which is what a floor means.
    #[test]
    fn a_count_the_stream_does_not_carry_is_marked_rather_than_filled_in() {
        let state = folded();

        // `1  4  notes.md`: the overwrite says what the file becomes and never
        // what it was, so the four lines it dropped are nowhere in the stream,
        // and the lines it wrote are not the lines it changed.
        let notes = &state.files()[2];
        assert_eq!((notes.added, notes.removed), (0, 0));
        assert!(
            !notes.added_stated() && !notes.removed_stated(),
            "a count the stream never carried was shown as the whole figure"
        );

        // `2  2  catalog/cache.ts`: the CLI replaced both occurrences and the
        // call describes one, so neither side is a count this can defend.
        let cache = &state.files()[3];
        assert_eq!((cache.added, cache.removed), (0, 0));
        assert_eq!(cache.changes, 1);
        assert!(!cache.added_stated() && !cache.removed_stated());
    }

    /// The CLI refuses a `Write` to a file nothing has read, and that refusal
    /// arrives as an ordinary tool result. A file the session failed to write
    /// is not a file the session changed.
    #[test]
    fn a_write_the_cli_refused_put_nothing_in_the_change_set() {
        let state = folded();

        assert_eq!(state.files().len(), 4, "{:?}", state.files());
        assert_eq!(
            state.files()[2].changes,
            1,
            "the write that failed was counted alongside the one that ran"
        );
        assert_eq!(state.tools().failed, 1);
    }

    /// Each call's start names the file it works on as `git` names it, read
    /// or edited as its tool says: the README's `jq` program over the
    /// recording's `tool_use` blocks. The refused `Write` was still asked to
    /// touch `notes.md` while it ran.
    #[test]
    fn each_recorded_call_touches_the_file_it_names_as_git_names_it() {
        use niobe_core::event::TouchKind::{Edit, Read};

        assert_eq!(
            touches(&translated()),
            [
                ("toolu_read_fetch", None, "catalog/fetch.ts", Read),
                ("toolu_edit_fetch_1", None, "catalog/fetch.ts", Edit),
                ("toolu_write_cond", None, "catalog/conditional.ts", Edit),
                ("toolu_edit_fetch_2", None, "catalog/fetch.ts", Edit),
                ("toolu_write_notes_1", None, "notes.md", Edit),
                ("toolu_read_notes", None, "notes.md", Read),
                ("toolu_write_notes_2", None, "notes.md", Edit),
                ("toolu_edit_cache", None, "catalog/cache.ts", Edit),
            ]
        );
    }

    #[test]
    fn each_file_carries_the_models_own_words_from_just_before_it_changed() {
        let state = folded();

        assert_eq!(
            state.files()[1].why.as_deref(),
            Some("A helper module for the conditional-request checks.")
        );
        assert_eq!(
            state.files()[0].why.as_deref(),
            Some("Returning the cached body on a 304."),
            "the second edit did not bring its own explanation with it"
        );
    }
}

/// A turn recorded with the CLI's own report beside each tool result, where
/// the hunks a file change carries come from.
mod reported_hunks {
    use super::*;
    use niobe_core::diff::{Hunk, Line};

    const ANSWERS: &str = include_str!("fixtures/stdio-answers.jsonl");

    /// The `Edit` the fixture's README describes: `beta` became `gamma` in a
    /// two-line file, and the CLI reported that as one hunk with `alpha` above
    /// it. The refused `Write` changed nothing and carries nothing.
    #[test]
    fn a_recorded_edit_carries_the_hunk_the_cli_reported_beside_its_result() {
        let mut translator = Translator::new("max").in_dir("/repo");
        let changes: Vec<Event> = ANSWERS
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .filter(|event| matches!(event, Event::FileChange { .. }))
            .collect();

        assert_eq!(
            changes,
            vec![Event::FileChange {
                path: "notes.txt".to_owned(),
                added: Some(1),
                removed: Some(1),
                hunks: vec![
                    Hunk::checked(
                        1,
                        2,
                        1,
                        2,
                        vec![
                            Line::Context("alpha".to_owned()),
                            Line::Removed("beta".to_owned()),
                            Line::Added("gamma".to_owned()),
                        ],
                    )
                    .expect("the recorded header counts two lines on each side"),
                ],
                scope: niobe_core::event::ChangeScope::Project,
            }]
        );
    }

    /// The same `Edit` folded: `gamma`, the line it wrote in place of
    /// `beta`, is the session's, and stands at line 2 under `alpha`, as the
    /// reported hunk numbers it.
    #[test]
    fn a_recorded_edit_marks_the_line_it_wrote_where_the_reported_hunk_puts_it() {
        use niobe_core::diff::Mark;

        let mut translator = Translator::new("max").in_dir("/repo");
        let events: Vec<Event> = ANSWERS
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .collect();
        let state = SessionState::replay(&events);

        let marks: Vec<(&str, Option<&[Mark]>)> = state
            .files()
            .iter()
            .map(|file| (file.path.as_str(), file.marks()))
            .collect();
        let gamma = Mark::Added {
            start: 2,
            lines: vec![niobe_core::diff::line_hash("gamma")],
        };
        assert_eq!(marks, [("notes.txt", Some(&[gamma][..]))]);
    }
}

/// An `Edit` with `replace_all` that matched three times, recorded from Claude
/// Code 2.1.309: the call names one occurrence, and the patch the CLI reported
/// beside its result is what says there were three. `git diff --numstat` read
/// `3 3` for the file afterwards.
#[test]
fn a_replace_all_is_counted_from_the_patch_the_cli_reported_as_git_counts_it() {
    let mut translator = Translator::new("max").in_dir("/repo");
    let counts: Vec<(String, Option<u64>, Option<u64>)> =
        include_str!("fixtures/replace-all.jsonl")
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .filter_map(|event| match event {
                Event::FileChange {
                    path,
                    added,
                    removed,
                    ..
                } => Some((path, added, removed)),
                _ => None,
            })
            .collect();

    assert_eq!(counts, [("palette.txt".to_owned(), Some(3), Some(3))]);
}

/// Calls the CLI did not run, recorded from Claude Code 2.1.309: one refused
/// over the control channel, one by a rule the CLI was started with, and one
/// a `PreToolUse` hook blocked. Nothing tells the translator about any of
/// them but the lines themselves.
mod refusals {
    use super::*;

    const REFUSALS: &str = include_str!("fixtures/refusals.jsonl");
    const ANSWERS: &str = include_str!("fixtures/stdio-answers.jsonl");

    fn endings(recording: &str) -> Vec<(String, ToolOutcome)> {
        let mut translator = Translator::new("max").in_dir("/repo");
        recording
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .filter_map(|event| match event {
                Event::ToolCallEnd { name, outcome, .. } => Some((name, outcome)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn every_call_the_cli_marks_as_not_run_by_a_permission_reads_as_refused() {
        assert_eq!(
            endings(REFUSALS),
            [
                ("Bash".to_owned(), ToolOutcome::Denied),
                ("Bash".to_owned(), ToolOutcome::Denied),
                ("Bash".to_owned(), ToolOutcome::Denied),
                ("Read".to_owned(), ToolOutcome::Failed),
            ]
        );
    }

    fn reasons(recording: &str) -> Vec<Option<String>> {
        let mut translator = Translator::new("max").in_dir("/repo");
        recording
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .filter_map(|event| match event {
                Event::ToolCallEnd {
                    outcome: ToolOutcome::Denied,
                    error,
                    ..
                } => Some(error),
                _ => None,
            })
            .collect()
    }

    /// The operator's refusal keeps the words Niobe answered it with; the
    /// CLI's rule says only that the command was refused, which the row says
    /// already, so the reason names the rule instead; the hook's names the
    /// hook and keeps what the hook printed, less the CLI's framing.
    #[test]
    fn each_refusal_says_who_refused_the_call() {
        assert_eq!(
            reasons(REFUSALS),
            [
                Some("The operator denied this call in Niobe.".to_owned()),
                Some("a permission rule the CLI was started with refused it".to_owned()),
                Some("the hook /hooks/block.sh refused it: blocked by the test hook".to_owned()),
            ]
        );
    }

    /// Recorded from Claude Code 2.1.358 in auto mode: the model ran two
    /// setup steps a README asked for and the CLI's classifier refused the
    /// third, a force push, with `decision_reason` `[Destructive or Unwanted
    /// Actions]` (see `tests/fixtures/README.md`).
    #[test]
    fn a_call_auto_mode_refused_says_its_check_refused_it_and_why() {
        let recording = include_str!("fixtures/auto-mode-refused.jsonl");
        let ends = endings(recording);
        assert_eq!(ends.len(), 5, "{ends:?}");
        assert_eq!(ends[4], ("Bash".to_owned(), ToolOutcome::Denied));
        assert!(
            ends[..4]
                .iter()
                .all(|(_, outcome)| *outcome == ToolOutcome::Ok)
        );
        assert_eq!(
            reasons(recording),
            [Some(
                "auto mode's check refused it: Destructive or Unwanted Actions".to_owned()
            )]
        );
    }

    /// The same refusal with the `permission_denied` line taken out, as a
    /// sub-agent's call or a line the stream lost leaves it: the note beside
    /// the result is what says the call was refused, and by whom.
    #[test]
    fn a_call_auto_mode_refused_reads_as_refused_from_the_note_beside_its_result_alone() {
        let recording: String = include_str!("fixtures/auto-mode-refused.jsonl")
            .lines()
            .filter(|line| !line.contains(r#""subtype":"permission_denied""#))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(
            endings(&recording)[4],
            ("Bash".to_owned(), ToolOutcome::Denied)
        );
        assert_eq!(
            reasons(&recording),
            [Some(
                "auto mode's check refused it: Destructive or Unwanted Actions".to_owned()
            )]
        );
    }

    #[test]
    fn a_call_refused_over_the_control_channel_reads_as_refused_without_the_driver_saying_so() {
        assert_eq!(
            endings(ANSWERS),
            [
                ("Edit".to_owned(), ToolOutcome::Ok),
                ("Write".to_owned(), ToolOutcome::Denied),
            ]
        );
    }
}

/// A live session on a model with its 1M-token window selected, where the
/// messages and the bill name the model differently. The numbers are the
/// recording's own `result` lines, as `tests/fixtures/README.md` sets out.
mod long_context {
    use super::*;

    const LONG_CONTEXT: &str = include_str!("fixtures/long-context.jsonl");

    fn translated() -> Vec<Event> {
        let mut translator = Translator::new("max").in_dir("/repo");
        LONG_CONTEXT
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .collect()
    }

    /// Every message names `claude-opus-5` and `modelUsage` names
    /// `claude-opus-5[1m]`. Reconciling the one against the other by id finds
    /// nothing in common and reports every token a second time: 8 in, 12 out,
    /// 43,944 cache read and 51,666 cache write.
    #[test]
    fn a_session_billed_under_another_id_than_its_messages_counts_each_token_once() {
        let events = translated();
        assert!(
            warnings(&events).is_empty(),
            "the recording folds without complaint: {:?}",
            warnings(&events)
        );
        let totals = SessionState::replay(&events).totals().clone();

        assert_eq!(totals.input, 4);
        assert_eq!(totals.output, 6);
        assert_eq!(totals.cache_read, 21_972);
        assert_eq!(totals.cache_write, 25_833);
        assert!(
            (totals.reported_cost_usd - 0.269_486).abs() < 1e-9,
            "the session cost {} rather than the 0.269486 the CLI reported",
            totals.reported_cost_usd
        );
    }

    /// The cost the CLI reported covers every token the messages carried, so
    /// nothing is left owed for and priced again on top of it, and the tokens
    /// are counted against the one id the session is billed under — one row,
    /// not the family's tokens beside the billed id's money.
    #[test]
    fn the_reported_cost_settles_every_message_of_the_session() {
        let events = translated();
        let totals = SessionState::replay(&events).totals().clone();

        assert_eq!(
            totals.records_unsettled, 0,
            "left owed for: {:?}",
            totals.unsettled
        );
        assert!(totals.cost_fully_reported());
        assert_eq!(
            totals.tokens_by_model.keys().collect::<Vec<_>>(),
            ["claude-opus-5[1m]"],
            "{:?}",
            totals.tokens_by_model
        );
        assert_eq!(totals.tokens_by_model["claude-opus-5[1m]"], totals.tokens());
    }

    /// The bill is filed under the id the CLI billed, with the money on it
    /// and no tokens: the messages already carried every one of them.
    #[test]
    fn the_cost_is_reported_under_the_id_the_cli_billed() {
        let events = translated();
        let billed: Vec<_> = usage_records(&events)
            .into_iter()
            .filter(|usage| usage.cost_usd.is_some())
            .collect();

        assert_eq!(billed.len(), 2, "one cost record a turn: {billed:?}");
        for usage in billed {
            assert_eq!(usage.model, "claude-opus-5[1m]");
            assert_eq!(
                (
                    usage.input,
                    usage.output,
                    usage.cache_read,
                    usage.cache_write
                ),
                (0, 0, 0, 0),
                "{usage:?}"
            );
        }
    }

    /// The shell names the model the CLI said the session is on, which
    /// carries the window; a message naming the family does not take it away.
    #[test]
    fn the_session_stays_on_the_model_with_its_window() {
        let events = translated();
        let models: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::SessionMeta(meta) => meta.model.as_deref(),
                _ => None,
            })
            .collect();

        assert_eq!(models, ["claude-opus-5[1m]"]);
    }

    /// Each turn's one request, as the README's table has it — 2 + 10,118 +
    /// 10,948 and 2 + 11,854 + 14,885 — first without a window and then with
    /// the 1,000,000 its `result` reports for `claude-opus-5[1m]`. The second
    /// turn already knows it, so its `result` restates nothing.
    #[test]
    fn the_context_is_each_turns_prompt_against_the_window_the_cli_reported() {
        let events = translated();
        let contexts: Vec<(u64, &str, Option<u64>)> = events
            .iter()
            .filter_map(|event| match event {
                Event::Context(context) => {
                    Some((context.tokens, context.model.as_str(), context.window))
                }
                _ => None,
            })
            .collect();

        assert_eq!(
            contexts,
            [
                (21_068, "claude-opus-5[1m]", None),
                (21_068, "claude-opus-5[1m]", Some(1_000_000)),
                (26_741, "claude-opus-5[1m]", Some(1_000_000)),
            ]
        );
    }
}

/// A session that asked for fast mode on an account with no usage credits
/// left, which the CLI served at the standard speed while its `init` and its
/// `result` both said fast mode was on. The numbers are the recording's own,
/// as `tests/fixtures/README.md` sets out.
mod fast_mode_refused {
    use super::*;

    const FAST_MODE_REFUSED: &str = include_str!("fixtures/fast-mode-refused.jsonl");

    fn translated() -> Vec<Event> {
        let mut translator = Translator::new("max").in_dir("/repo");
        FAST_MODE_REFUSED
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .collect()
    }

    /// The message's own `speed` is `standard`, and that, not the session's
    /// `fast_mode_state`, is what it is billed by: valued as fast, the
    /// running estimate would be twice the $0.1001588 the CLI reported.
    #[test]
    fn a_message_served_at_the_standard_speed_is_not_valued_as_fast() {
        let events = translated();
        let records = usage_records(&events);

        assert_eq!(records.len(), 2, "the message and the bill: {records:?}");
        assert!(records.iter().all(|usage| !usage.fast), "{records:?}");
        let message = records[0];
        assert_eq!(message.model, "claude-opus-5-5");
        assert_eq!(
            (
                message.input,
                message.output,
                message.cache_read,
                message.cache_write
            ),
            (2, 4, 10_234, 12_253)
        );
        assert_eq!(message.cache_write_1h, Some(12_253));
    }

    /// The only place the stream says fast mode was turned off is the CLI's
    /// notification, which reaches the operator in its own words.
    #[test]
    fn the_cli_saying_fast_mode_was_turned_off_reaches_the_operator() {
        let events = translated();

        assert!(warnings(&events).is_empty(), "{:?}", warnings(&events));
        assert!(
            notices(&events).contains(&"Fast mode disabled · usage credits exhausted"),
            "{:?}",
            notices(&events)
        );
    }

    #[test]
    fn the_reported_cost_settles_the_message() {
        let totals = SessionState::replay(&translated()).totals().clone();

        assert_eq!(totals.records_unsettled, 0, "{:?}", totals.unsettled);
        assert!(
            (totals.reported_cost_usd - 0.100_158_8).abs() < 1e-9,
            "{}",
            totals.reported_cost_usd
        );
    }
}

/// A turn whose one `Bash` call ran for 65 seconds, during which Claude Code
/// 2.1.287 sent a `tool_progress` heartbeat at 30 and at 60 seconds. The
/// numbers are the recording's own, as `tests/fixtures/README.md` sets out.
mod tool_progress {
    use super::*;

    const TOOL_PROGRESS: &str = include_str!("fixtures/tool-progress.jsonl");

    #[test]
    fn a_heartbeat_while_a_call_runs_reaches_the_operator_as_nothing() {
        let events = translate(TOOL_PROGRESS);

        assert!(notices(&events).is_empty(), "{:?}", notices(&events));
        assert!(warnings(&events).is_empty(), "{:?}", warnings(&events));
    }

    /// The heartbeat names the running call as its parent, which is where a
    /// sub-agent's own messages name the call that spawned them: read as one,
    /// a shell command would become a sub-agent.
    #[test]
    fn a_heartbeat_neither_ends_its_call_nor_makes_it_a_sub_agent() {
        let events = translate(TOOL_PROGRESS);
        let state = SessionState::replay(&events);
        let tools = state.tools();

        assert_eq!((tools.started, tools.finished), (1, 1));
        assert_eq!(tools.by_name.get("Bash"), Some(&1));
        assert_eq!(tools.unmatched_ends, 0);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::AgentSpawn { .. })),
            "{events:?}"
        );
    }

    #[test]
    fn the_reported_cost_settles_the_turn() {
        let totals = SessionState::replay(&translate(TOOL_PROGRESS))
            .totals()
            .clone();

        assert_eq!(totals.records_unsettled, 0, "{:?}", totals.unsettled);
        assert!(
            (totals.reported_cost_usd - 0.053_226_8).abs() < 1e-9,
            "{}",
            totals.reported_cost_usd
        );
    }
}

/// Every touch a call's start carries in `events`, with the call, the agent
/// that made it and the path and kind, in the order the calls started.
fn touches(events: &[Event]) -> Vec<(&str, Option<&str>, &str, niobe_core::event::TouchKind)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ToolCallStart {
                id, agent, touches, ..
            } => Some(touches.iter().map(move |touch| {
                (
                    id.as_str(),
                    agent.as_ref().map(|agent| agent.as_str()),
                    touch.path.as_str(),
                    touch.kind,
                )
            })),
            _ => None,
        })
        .flatten()
        .collect()
}

fn translated_sub_agents() -> Vec<Event> {
    let mut translator = Translator::new("max").in_dir("/repo");
    SUB_AGENTS
        .lines()
        .filter(|line| !line.trim().is_empty())
        .flat_map(|line| translator.line(line))
        .collect()
}

#[test]
fn a_recorded_agent_call_is_a_sub_agent_named_for_its_kind_and_its_task() {
    let events = translated_sub_agents();

    let spawned: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            Event::AgentSpawn { label, .. } => Some(label.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        spawned,
        [
            "quick-lookup: Summarize catalog/cache.py",
            "deep-reasoner: Review catalog/fetch.py for bugs",
            "deep-reasoner: Review catalog/cache.py for bugs",
        ]
    );
}

/// A message that names the call that spawned its agent is that agent's, and
/// so is every call in it. The counts are the recording's `tool_use` blocks
/// and its messages with text, grouped by `parent_tool_use_id` with `jq`.
#[test]
fn a_recorded_sub_agents_calls_and_words_carry_the_agent_that_made_them() {
    let events = translated_sub_agents();
    let mut owners: Vec<(Option<&str>, usize, usize)> = Vec::new();
    for event in &events {
        let (agent, call) = match event {
            Event::ToolCallStart { agent, .. } => (agent, true),
            Event::AssistantMessage { agent, .. } => (agent, false),
            _ => continue,
        };
        let agent = agent.as_ref().map(|agent| agent.as_str());
        match owners.iter_mut().find(|(owner, ..)| *owner == agent) {
            Some((_, calls, messages)) => match call {
                true => *calls += 1,
                false => *messages += 1,
            },
            None => owners.push((agent, usize::from(call), usize::from(!call))),
        }
    }
    owners.sort();
    assert_eq!(
        owners,
        [
            (None, 3, 4),
            (Some("toolu_018CBLWZbbx5bZCa7U5VkDVi"), 9, 4),
            (Some("toolu_018oEYQ3e89jvpp8SycSyQ75"), 6, 2),
            (Some("toolu_01Bjmsju8Kjg8jieHzs66KmX"), 1, 1),
        ]
    );
    // The session spawned all three; none was spawned by another agent.
    assert!(events.iter().all(|event| !matches!(
        event,
        Event::AgentSpawn {
            parent: Some(_),
            ..
        }
    )));
}

/// Every file a sub-agent read is touched by its call, under the agent that
/// made it; its shell calls name no path and touch nothing. The list is the
/// README's `jq` program over the recording's `tool_use` blocks.
#[test]
fn a_recorded_sub_agents_reads_touch_the_files_under_the_agent_that_read_them() {
    use niobe_core::event::TouchKind::Read;
    const SUMMARY: Option<&str> = Some("toolu_01Bjmsju8Kjg8jieHzs66KmX");
    const FETCH: Option<&str> = Some("toolu_018CBLWZbbx5bZCa7U5VkDVi");
    const CACHE: Option<&str> = Some("toolu_018oEYQ3e89jvpp8SycSyQ75");

    assert_eq!(
        touches(&translated_sub_agents()),
        [
            (
                "toolu_01Lyinktv7WZHQfiWh2ST1ti",
                SUMMARY,
                "catalog/cache.py",
                Read
            ),
            (
                "toolu_01BKWCYvHytvVeFoRUCTcy51",
                CACHE,
                "catalog/cache.py",
                Read
            ),
            (
                "toolu_0191Q9veEBieBbdQKqi9RXum",
                FETCH,
                "catalog/fetch.py",
                Read
            ),
            (
                "toolu_01FYis9ng63J2WQ9ZBsv3ybF",
                FETCH,
                "catalog/cache.py",
                Read
            ),
            (
                "toolu_01DVuk9RMowx7MfYA6LAysn9",
                CACHE,
                "catalog/fetch.py",
                Read
            ),
            (
                "toolu_01MD1PRiHtkVMCASpvk1W5xW",
                CACHE,
                "tests/test_cache.py",
                Read
            ),
            (
                "toolu_01Ws4WTioupmmkmzSFFKwMng",
                FETCH,
                "tests/test_cache.py",
                Read
            ),
        ]
    );
}

/// Every prompt in the recording is a reviewer's: the owners are the
/// `parent_tool_use_id` of the message that made each gated call, found with
/// the `jq` program in the fixtures' README.
#[test]
fn a_recorded_sub_agents_permission_prompts_name_the_agent_that_asked() {
    let events = translated_sub_agents();
    let asked: Vec<(&str, Option<&str>)> = events
        .iter()
        .filter_map(|event| match event {
            Event::PermissionRequest { id, agent, .. } => {
                Some((id.as_str(), agent.as_ref().map(|agent| agent.as_str())))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        asked,
        [
            (
                "toolu_017GvV2rk8uZrSyvepx1U3MN",
                Some("toolu_018oEYQ3e89jvpp8SycSyQ75")
            ),
            (
                "toolu_01TPuJK1d1jLwHKPPUDzmqSm",
                Some("toolu_018CBLWZbbx5bZCa7U5VkDVi")
            ),
            (
                "toolu_01EFpgkrESAVWSm71mNubREi",
                Some("toolu_018CBLWZbbx5bZCa7U5VkDVi")
            ),
        ]
    );
}

/// The first agent ends while the second prompt's turn waits on its first
/// request (lines 76–86); that request's answer calls tools, and the request
/// after their results (line 154) takes the end in, so no turn follows for
/// it. The other two end between turns (265, 428), each starting the turn
/// after it.
#[test]
fn a_recorded_end_the_next_request_takes_in_says_no_other_turn_follows() {
    let events = translated_sub_agents();

    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::TurnFollows)),
        "{events:#?}"
    );
}

#[test]
fn recorded_background_sub_agents_end_when_the_cli_says_they_stopped() {
    let events = translated_sub_agents();
    let state = SessionState::replay(&events);

    assert_eq!(state.agents_spawned(), 3);
    assert_eq!(state.agents_completed(), 3);
    assert_eq!(
        state.peak_running_agents(),
        2,
        "the parallel pair ran together"
    );
    assert!(state.running_agents().is_empty());

    // Each launch returned at once; each end came later, from its own
    // notification. The review of cache.py finished first.
    let ended: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            Event::AgentExit { id, outcome } if *outcome == AgentOutcome::Completed => {
                Some(id.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        ended,
        [
            "toolu_01Bjmsju8Kjg8jieHzs66KmX",
            "toolu_018oEYQ3e89jvpp8SycSyQ75",
            "toolu_018CBLWZbbx5bZCa7U5VkDVi",
        ]
    );
    assert!(
        warnings(&events)
            .iter()
            .all(|warning| !warning.contains("task_notification")),
        "a sub-agent's notification was reported as unreadable"
    );
}

#[test]
fn a_recorded_session_that_runs_sub_agents_carries_no_error_entry() {
    let events = translated_sub_agents();

    // The recording holds 28 lines of the CLI's background-task bookkeeping —
    // `task_started`, `task_progress`, `task_updated`,
    // `background_tasks_changed` — and nothing in it failed.
    assert_eq!(warnings(&events), Vec::<&str>::new());
}

#[test]
fn the_cli_lists_the_sub_agent_tool_under_one_name_and_the_model_calls_it_by_the_other() {
    let init = SUB_AGENTS
        .lines()
        .find(|line| line.contains(r#""subtype":"init""#))
        .expect("the recording opens its turns with init");
    let init: serde_json::Value = serde_json::from_str(init).expect("init is JSON");
    let tools: Vec<&str> = init["tools"]
        .as_array()
        .expect("init lists the tools")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        tools.contains(&"Task") && !tools.contains(&"Agent"),
        "{tools:?}"
    );

    let state = SessionState::replay(&translated_sub_agents());
    assert_eq!(state.tools().by_name.get("Agent"), Some(&3));
    assert_eq!(state.tools().by_name.get("Task"), None);
}

#[test]
fn a_message_delta_says_its_cache_writes_were_bought_for_an_hour_inside_its_iterations() {
    let events = translated_sub_agents();

    let per_message: Vec<&niobe_core::Usage> = usage_records(&events)
        .into_iter()
        .filter(|usage| usage.cost_usd.is_none() && usage.cache_write > 0)
        .collect();
    assert!(!per_message.is_empty());
    for usage in per_message {
        assert_eq!(
            usage.cache_write_1h,
            Some(usage.cache_write),
            "every write this session made was an hour's: {usage:?}"
        );
    }
}

/// What the recording's sub-agent reports said about each agent, per field,
/// in the order they said it.
fn progress_of<T>(events: &[Event], agent: &str, field: impl Fn(&Event) -> Option<T>) -> Vec<T> {
    events
        .iter()
        .filter(|event| matches!(event, Event::AgentProgress { id, .. } if id.as_str() == agent))
        .filter_map(field)
        .collect()
}

const SUMMARISER: &str = "toolu_01Bjmsju8Kjg8jieHzs66KmX";
const FETCH_REVIEWER: &str = "toolu_018CBLWZbbx5bZCa7U5VkDVi";
const CACHE_REVIEWER: &str = "toolu_018oEYQ3e89jvpp8SycSyQ75";

#[test]
fn a_recorded_sub_agents_model_is_the_one_its_own_messages_name_once() {
    let events = translated_sub_agents();
    let model = |event: &Event| match event {
        Event::AgentProgress { model, .. } => model.clone(),
        _ => None,
    };

    // `message.model` on the `assistant` lines whose `parent_tool_use_id` is
    // the agent's call — see the fixtures' README. The spawn names none.
    assert_eq!(
        progress_of(&events, SUMMARISER, model),
        ["claude-haiku-4-5-20251001"]
    );
    assert_eq!(
        progress_of(&events, FETCH_REVIEWER, model),
        ["claude-opus-5"]
    );
    assert_eq!(
        progress_of(&events, CACHE_REVIEWER, model),
        ["claude-opus-5"]
    );
}

#[test]
fn a_recorded_sub_agents_context_is_what_the_cli_counted_for_that_agent_alone() {
    let events = translated_sub_agents();
    let tokens = |event: &Event| match event {
        Event::AgentProgress { context_tokens, .. } => *context_tokens,
        _ => None,
    };

    // `usage.total_tokens` of each `task_progress` and then the
    // `task_notification` naming the agent's call, read off the recording
    // with the `jq` program in the fixtures' README.
    assert_eq!(progress_of(&events, SUMMARISER, tokens), [5967, 6566]);
    assert_eq!(
        progress_of(&events, CACHE_REVIEWER, tokens),
        [12938, 13009, 15069, 15114, 17103, 18181, 21508]
    );
    assert_eq!(
        progress_of(&events, FETCH_REVIEWER, tokens),
        [
            12980, 13023, 15088, 15136, 17455, 17567, 18457, 20235, 22634, 25861
        ]
    );
}

#[test]
fn a_recorded_sub_agents_latest_line_is_its_step_and_then_its_own_answer() {
    let events = translated_sub_agents();
    let latest = |event: &Event| match event {
        Event::AgentProgress { latest, .. } => latest.clone(),
        _ => None,
    };

    assert_eq!(
        progress_of(&events, SUMMARISER, latest),
        [
            "Reading catalog/cache.py",
            "This module implements an LRU (least-recently-used) cache with a fixed capacity \
             using OrderedDict. The `get` method retrieves values and marks them as recently \
             used, while `put` adds or updates entries and removes the least-recently-used item \
             when capacity is exceeded.",
        ]
    );
    // A long answer is drawn from its first line, not its whole text.
    assert_eq!(
        progress_of(&events, CACHE_REVIEWER, latest)
            .last()
            .map(String::as_str),
        Some("Three real bugs, ordered by severity.")
    );
}

#[test]
fn nothing_is_reported_about_a_sub_agent_after_it_has_ended() {
    let events = translated_sub_agents();

    for agent in [SUMMARISER, FETCH_REVIEWER, CACHE_REVIEWER] {
        let ended = events
            .iter()
            .position(|event| matches!(event, Event::AgentExit { id, .. } if id.as_str() == agent))
            .expect("every recorded agent ended");
        assert!(
            events[ended..].iter().all(
                |event| !matches!(event, Event::AgentProgress { id, .. } if id.as_str() == agent)
            ),
            "{agent} was reported on after its exit"
        );
    }
}

/// A live session in which a shell command ran and a second was refused, as
/// `tests/fixtures/README.md` sets out for `shell.jsonl`, and a sub-agent's
/// commands that failed.
mod shell {
    use super::*;

    const SHELL: &str = include_str!("fixtures/shell.jsonl");

    /// How each call in `recording` ended: its outcome, exit status and
    /// reason, in order.
    fn endings(recording: &str) -> Vec<(ToolOutcome, Option<i32>, Option<String>)> {
        let mut translator = Translator::new("max").in_dir("/repo");
        recording
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .filter_map(|event| match event {
                Event::ToolCallEnd {
                    outcome,
                    exit_code,
                    error,
                    ..
                } => Some((outcome, exit_code, error)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_command_the_cli_reported_a_plain_success_for_exited_zero_and_a_refusal_says_why() {
        assert_eq!(
            endings(SHELL),
            vec![
                (ToolOutcome::Ok, Some(0), None),
                // Refused over the control channel, which the CLI marks
                // beside the result as `permission-rule`: the recording says
                // it on its own, as the driver's word does live.
                (
                    ToolOutcome::Denied,
                    None,
                    Some(
                        "The operator denied this call in Niobe and answered instead: Do not \
                         create b.txt. Instead reply with exactly the word: pineapple"
                            .to_owned()
                    )
                ),
            ]
        );
    }

    #[test]
    fn a_sub_agents_failed_commands_carry_their_status_and_its_successes_name_none() {
        // The reason keeps every line the CLI wrote after the status; the
        // first is enough to tell the two apart.
        let shell: Vec<_> = endings(SUB_AGENTS)
            .into_iter()
            .filter(|(_, exit_code, _)| exit_code.is_some())
            .map(|(outcome, exit_code, error)| {
                let first = error.and_then(|error| error.lines().next().map(str::to_owned));
                (outcome, exit_code, first)
            })
            .collect();
        assert_eq!(
            shell,
            vec![
                (
                    ToolOutcome::Failed,
                    Some(1),
                    Some("(eval):1: no matches found: --include=*.py".to_owned())
                ),
                (
                    ToolOutcome::Failed,
                    Some(1),
                    Some(
                        "catalog/cache.py:1:\"\"\"A bounded least-recently-used cache.\"\"\""
                            .to_owned()
                    )
                ),
            ],
            "the CLI wrote no report beside a sub-agent's successful commands, so none of them \
             names a status"
        );
    }

    /// The recording's stream events were left out, so every token of the
    /// turn reaches the fold through the CLI's per-model bill, `modelUsage`,
    /// which counts cache writes and says nothing of how long they were bought
    /// for. The turn's own `usage` bought all 18112 for the hour
    /// (`jq 'select(.type == "result") | .usage.cache_creation' shell.jsonl`),
    /// so a record reading them as zero for the hour would state a split the
    /// bill never gave and that the CLI contradicts.
    #[test]
    fn writes_only_the_bill_counted_are_not_read_as_bought_for_five_minutes() {
        let mut translator = Translator::new("max").in_dir("/repo");
        let events: Vec<Event> = SHELL
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .collect();
        let billed: Vec<(u64, Option<u64>)> = usage_records(&events)
            .into_iter()
            .map(|usage| (usage.cache_write, usage.cache_write_1h))
            .collect();
        assert_eq!(billed, [(18_112, None)]);

        let totals = SessionState::replay(&events).totals().clone();
        assert_eq!(
            (
                totals.cache_write,
                totals.cache_write_1h,
                totals.cache_write_unsplit
            ),
            (18_112, 0, 18_112),
            "every write is one nothing split"
        );
    }
}

const CLEAR_COMMAND: &str = include_str!("fixtures/clear-command.jsonl");

/// `/clear` restarts the CLI's running totals: the `result` of the first turn
/// after it reports that turn's cost alone. Read as a running total from
/// before the clear, the new conversation would be billed only for what it
/// spent beyond the old one.
#[test]
fn a_cleared_conversation_is_billed_from_zero_again() {
    let events = translate(CLEAR_COMMAND);
    let state = SessionState::replay(&events);

    let costs: Vec<f64> = usage_records(&events)
        .iter()
        .filter_map(|usage| usage.cost_usd)
        .collect();
    assert_eq!(
        costs.len(),
        2,
        "one per turn that reached the model: {costs:?}"
    );
    assert!((costs[0] - 0.025_885).abs() < 1e-9, "{costs:?}");
    assert!((costs[1] - 0.042_380_4).abs() < 1e-9, "{costs:?}");
    // The conversation after the clear is a session of its own: the fold
    // holds what it spent, and the part before the clear holds the rest.
    assert!((state.totals().reported_cost_usd - 0.042_380_4).abs() < 1e-9);
    assert_eq!(state.totals().tokens(), 23_333);
    let cleared = events
        .iter()
        .position(|event| matches!(event, Event::Cleared))
        .expect("the reset is reported");
    let before = SessionState::replay(&events[..cleared]);
    assert!((before.totals().reported_cost_usd - 0.025_885).abs() < 1e-9);
    assert_eq!(before.totals().tokens(), 17_567);
    assert!(warnings(&events).is_empty(), "{events:?}");
    assert!(notices(&events).is_empty(), "{events:?}");
}

#[test]
fn a_cleared_conversation_is_the_one_a_resume_carries_on() {
    let events = translate(CLEAR_COMMAND);
    let cleared = events
        .iter()
        .position(|event| matches!(event, Event::Cleared))
        .expect("the reset is reported");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Cleared))
            .count(),
        1
    );

    let state = SessionState::replay(&events[..=cleared]);
    assert_eq!(
        state.context(),
        None,
        "the old conversation's prompt is gone"
    );

    let state = SessionState::replay(&events);
    assert_eq!(
        state
            .meta()
            .and_then(|meta| meta.backend_session.as_deref()),
        Some("696b8194-b78d-4f8d-9b3d-36b234a5cc51"),
        "the id the CLI's `init` gave after the clear"
    );
    assert_eq!(
        state.meta().and_then(|meta| meta.model.as_deref()),
        Some("claude-sonnet-5")
    );
    assert_eq!(
        state.context().map(|context| context.tokens),
        Some(2 + 13_412 + 9_916),
        "the new conversation's own request"
    );
}

/// The conversation after a clear is stored as a session of its own, which
/// opens on the reset: the prompt that typed `/clear` is the last of the
/// session before it. Read back from there, it must hold the turns the shell
/// showed live — the clear's own end is no turn of either — or `--resume` and
/// `niobe cost --by-turn` number its turns one off from what the operator saw.
#[test]
fn a_cleared_conversation_read_back_from_its_own_record_has_the_turns_it_had_live() {
    let events = translate(CLEAR_COMMAND);
    let cleared = events
        .iter()
        .position(|event| matches!(event, Event::Cleared))
        .expect("the reset is reported");
    // What the shell adds: the prompt of each of the three turns, each
    // before the line the CLI answered it with.
    let said = |text: &str| Event::UserMessage {
        text: text.to_owned(),
    };
    let second_turn = cleared
        + events[cleared..]
            .iter()
            .position(|event| matches!(event, Event::TurnEnded))
            .expect("the clear's turn ends")
        + 1;
    let mut live = vec![said("say apple")];
    live.extend_from_slice(&events[..cleared]);
    live.push(said("/clear"));
    let stored_from = live.len();
    live.extend_from_slice(&events[cleared..second_turn]);
    live.push(said("say none"));
    live.extend_from_slice(&events[second_turn..]);

    let shown = SessionState::replay(&live);
    let read_back = SessionState::replay(&live[stored_from..]);

    let tokens = |state: &SessionState| -> Vec<Option<u64>> {
        state.turns().iter().map(|turn| turn.tokens).collect()
    };
    // The second turn's `result`: 2 in, 3 out, 13,412 read and 9,916 written.
    assert_eq!(tokens(&shown), [Some(2 + 3 + 13_412 + 9_916)]);
    assert_eq!(tokens(&read_back), tokens(&shown));
}

/// `/fast` is listed and then refused headless: the answer to `initialize`
/// says why, and the command is not offered.
#[test]
fn a_command_the_cli_says_is_disabled_is_not_offered() {
    let state = SessionState::replay(&translate(CLEAR_COMMAND));
    assert_eq!(command_names(&state), ["clear", "compact", "model"]);
}

#[test]
fn a_model_moved_by_command_is_named_from_the_next_turn_and_billed_apart() {
    const MODEL_COMMAND: &str = include_str!("fixtures/model-command.jsonl");
    let events = translate(MODEL_COMMAND);
    let state = SessionState::replay(&events);

    assert_eq!(state.model(), Some("claude-haiku-4-5-20251001"));
    let by_model = &state.totals().reported_cost_by_model;
    assert!(
        (by_model["claude-sonnet-5"] - 0.021_822_4).abs() < 1e-9,
        "{by_model:?}"
    );
    assert!(
        (by_model["claude-haiku-4-5-20251001"] - 0.036_321).abs() < 1e-9,
        "{by_model:?}"
    );
    assert!(warnings(&events).is_empty(), "{events:?}");
    assert!(notices(&events).is_empty(), "{events:?}");
}

/// A compaction the operator asked for is a request of its own: it is billed,
/// with no message of its own to count, in a `result` of no turns.
#[test]
fn a_compaction_asked_for_by_command_is_billed_and_explained() {
    let events = translate(COMPACT_COMMAND);
    let state = SessionState::replay(&events);

    assert!((state.totals().reported_cost_usd - 0.115_232_2).abs() < 1e-9);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::Compacted { .. }))
            .collect::<Vec<_>>(),
        [&Event::Compacted {
            trigger: CompactTrigger::Manual,
            before: Some(23_193),
            after: Some(4_282),
        }],
        "{events:?}"
    );
    assert!(warnings(&events).is_empty(), "{events:?}");
    assert_eq!(
        state.user_messages(),
        0,
        "the summary it hands the model is not a prompt"
    );
    let compacted: Vec<_> = state.turns().iter().map(|turn| turn.compacted).collect();
    assert_eq!(compacted, [None, Some(CompactTrigger::Manual), None]);
}

/// The CLI says when it starts compacting and when it stops, and between the
/// two the session is compacting rather than answering. Lines 13 and 14 of
/// the recording are the two.
#[test]
fn a_compaction_asked_for_by_command_is_a_phase_between_its_two_statuses() {
    let mut translator = Translator::new("max");
    let mut state = SessionState::new();
    let mut compacting = Vec::new();
    for line in COMPACT_COMMAND
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        for event in translator.line(line) {
            state.apply(&event);
        }
        compacting.push(state.compacting());
    }

    let lines: Vec<usize> = compacting
        .iter()
        .enumerate()
        .filter(|(_, compacting)| **compacting)
        .map(|(at, _)| at + 1)
        .collect();
    assert_eq!(lines, [13]);
}

/// Once the boundary on line 16 is folded the context is what the CLI says
/// the compaction left, a floor — through the `result` that ends the turn on
/// line 19, where the session sits until the operator sends something — until
/// the next request measures 2 + 8269 + 13412.
#[test]
fn a_compacted_context_is_the_clis_floor_until_the_next_request_measures_it() {
    let mut translator = Translator::new("max");
    let mut state = SessionState::new();
    let mut contexts = Vec::new();
    for line in COMPACT_COMMAND
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        for event in translator.line(line) {
            state.apply(&event);
        }
        contexts.push((
            state.context().map(|context| context.tokens),
            state.context_is_a_floor(),
        ));
    }

    assert_eq!(contexts[14], (Some(23_189), false), "before the boundary");
    assert_eq!(contexts[15..19], [(Some(4_282), true); 4], "lines 16 to 19");
    let mut after: Vec<_> = contexts[15..].to_vec();
    after.dedup();
    assert_eq!(after, [(Some(4_282), true), (Some(21_683), false)]);
}

const COMPACT_COMMAND: &str = include_str!("fixtures/compact-command.jsonl");

/// A turn of a session resumed with `--resume`, and the transcript that
/// session had left behind when it was resumed.
const RESUMED: &str = include_str!("fixtures/resumed.jsonl");

fn resumed_transcript() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resumed-transcript.jsonl")
}

/// The CLI restores its running totals on `--resume`, so the first `result`
/// carries the whole earlier session. The resumed turn costs the difference
/// from the transcript's last `cost-state`: 0.064619 − 0.0560548 = 0.0085642,
/// and its tokens are the message's own, 2 + 3 + 30,291 + 618.
#[test]
fn a_resumed_sessions_first_turn_costs_what_it_added_to_the_restored_totals() {
    let spent = transcript::spent(&resumed_transcript()).expect("the transcript reads");
    assert_eq!(spent.cost_usd("claude-sonnet-5"), Some(0.0560548));

    let mut translator = Translator::new("max").resuming(&spent);
    let events: Vec<Event> = RESUMED
        .lines()
        .filter(|line| !line.trim().is_empty())
        .flat_map(|line| translator.line(line))
        .collect();
    let totals = SessionState::replay(&events).totals().clone();

    assert!(
        (totals.reported_cost_usd - 0.0085642).abs() < 1e-9,
        "the resumed turn cost {} rather than the 0.0085642 it added",
        totals.reported_cost_usd
    );
    assert_eq!(
        (
            totals.input,
            totals.output,
            totals.cache_read,
            totals.cache_write
        ),
        (2, 3, 30_291, 618)
    );
    assert!(warnings(&events).is_empty(), "{events:?}");
}

/// What the same turn would read as with nothing restored: the whole earlier
/// session again, which is the figure the fix exists to keep off the screen.
#[test]
fn a_resumed_turn_read_from_nothing_would_bill_the_earlier_session_again() {
    let totals = SessionState::replay(&translate(RESUMED)).totals().clone();

    assert!((totals.reported_cost_usd - 0.064619).abs() < 1e-9);
}

#[test]
fn a_transcript_with_no_cost_state_restores_nothing() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("open.jsonl");
    let text = std::fs::read_to_string(resumed_transcript()).expect("the fixture reads");
    let open: String = text
        .lines()
        .filter(|line| !line.contains("cost-state"))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&path, open).expect("the temporary directory is writable");

    assert!(
        transcript::spent(&path)
            .expect("the transcript reads")
            .is_empty()
    );
}

/// The CLI restores its last running total whatever this side can read, so an
/// older record's figure is not what the first turn reports on top of: using
/// it would count the turns in between again as measured.
#[test]
fn a_last_cost_state_that_cannot_be_read_leaves_the_earlier_spend_unknown() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("left.jsonl");
    let older = r#"{"type":"cost-state","sessionId":"s","totalCostUSD":1.0,"modelUsage":{"claude-sonnet-5":{"inputTokens":1,"outputTokens":1,"cacheReadInputTokens":0,"cacheCreationInputTokens":0,"costUSD":1.0}}}"#;
    let wrong_type = r#"{"type":"cost-state","sessionId":"s","totalCostUSD":3.0,"modelUsage":7}"#;
    let cut_off = r#"{"type":"cost-state","sessionId":"s","totalCostUSD":3.0,"modelUsa"#;
    let mentions = r#"{"type":"assistant","message":{"role":"assistant","content":"the cost-state is written on exit"}}"#;

    for last in [wrong_type, cut_off] {
        std::fs::write(&path, format!("{older}\n{last}\n"))
            .expect("the temporary directory is writable");
        let spent = transcript::spent(&path).expect("the transcript reads");
        assert!(!spent.is_known(), "{last}");
        assert_eq!(spent.cost_usd("claude-sonnet-5"), None, "{last}");
    }

    // A readable last record reads as before, and another record that merely
    // names the type does not stand in for it.
    std::fs::write(&path, format!("{older}\n{mentions}\n"))
        .expect("the temporary directory is writable");
    let spent = transcript::spent(&path).expect("the transcript reads");
    assert!(spent.is_known());
    assert_eq!(spent.cost_usd("claude-sonnet-5"), Some(1.0));
}

/// The CLI says why it is asking, and a question that left that out would
/// read as routine: three of the recorded prompts were stopped on a command
/// that could hide arguments from the CLI's own checks.
#[test]
fn a_prompt_carries_the_reason_the_cli_gave_for_asking() {
    let events = translate(SUB_AGENTS);

    let reasons: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            Event::PermissionRequest { reason, .. } => reason.as_deref(),
            _ => None,
        })
        .collect();
    assert_eq!(
        reasons,
        [
            "Newline followed by # inside a quoted argument can hide arguments from path \
             validation",
            "Contains brace with quote character (expansion obfuscation)",
            "Parser skipped input between top-level statements",
        ]
    );
}

/// A refusal the CLI announces says why, and the call's row says it: the
/// result that carries the refusal back to the model does not.
#[test]
fn a_refusal_the_cli_announced_says_why_on_the_calls_end() {
    let events = translated();

    let denied = events
        .iter()
        .find_map(|event| match event {
            Event::ToolCallEnd {
                id,
                outcome: ToolOutcome::Denied,
                error,
                ..
            } if id.as_str() == "toolu_bash" => Some(error.clone()),
            _ => None,
        })
        .expect("the recording refuses toolu_bash");
    assert_eq!(denied.as_deref(), Some("This command requires approval"));
}

/// The hand-written shapes: a prompt the CLI withdrew, and a turn the budget
/// ended. See `tests/fixtures/README.md`.
const HAND_WRITTEN: &str = include_str!("fixtures/hand-written.jsonl");

#[test]
fn a_withdrawn_prompt_and_a_budgets_end_fold_as_the_fixtures_readme_says() {
    let events = translate(HAND_WRITTEN);

    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::PermissionWithdrawn { id } if id.as_str() == "toolu_touch"
        )),
        "{events:#?}"
    );
    let state = SessionState::replay(&events);
    assert!(state.pending_permissions().is_empty());
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::Error { message, .. } if message.contains("budget")
        )),
        "the budget's end did not say what stopped the turn: {events:#?}"
    );
}

/// The two messages the CLI sends around ordinary work: where the operator's
/// message stands, and that the permission classifier is checking a call.
/// See `tests/fixtures/README.md`.
const LIFECYCLE: &str = include_str!("fixtures/lifecycle.jsonl");

#[test]
fn a_message_lifecycle_and_a_permission_check_are_read_without_a_notice_or_an_error() {
    let events = translate(LIFECYCLE);

    assert!(
        notices(&events).is_empty() && warnings(&events).is_empty(),
        "{events:#?}"
    );
    let calls = events
        .iter()
        .filter(|event| matches!(event, Event::ToolCallStart { .. }))
        .count();
    assert_eq!(
        calls, 1,
        "the call between them is still folded: {events:#?}"
    );
}

/// Four prompts recorded with where each stood, two sent while the CLI was
/// busy: one while a call ran, one while the conversation was compacted. See
/// `tests/fixtures/README.md`.
const QUEUED_PROMPTS: &str = include_str!("fixtures/queued-prompts.jsonl");

/// The CLI takes in a prompt it held at the moment it says it started it:
/// the one sent while the call ran once the call's result was in, inside the
/// same turn, and the one sent while compacting once the compaction's turn
/// had ended. The two sent while it was idle were taken at once, and say
/// nothing.
#[test]
fn a_prompt_the_cli_held_is_taken_in_where_it_says_it_started_it() {
    let events = translate(QUEUED_PROMPTS);

    assert!(
        notices(&events).is_empty() && warnings(&events).is_empty(),
        "{events:#?}"
    );
    let at = |wanted: &dyn Fn(&Event) -> bool| -> Vec<usize> {
        events
            .iter()
            .enumerate()
            .filter(|(_, event)| wanted(event))
            .map(|(at, _)| at)
            .collect()
    };
    let taken = at(&|event| matches!(event, Event::PromptTaken));
    let call_ended = at(&|event| matches!(event, Event::ToolCallEnd { .. }));
    let ends = at(&|event| matches!(event, Event::TurnEnded));
    let replied = |word: &str| {
        at(&|event| matches!(event, Event::AssistantMessage { text, .. } if text == word))
    };
    assert_eq!(taken.len(), 2, "{events:#?}");
    assert_eq!((call_ended.len(), ends.len()), (1, 3), "{events:#?}");
    assert!(
        call_ended[0] < taken[0] && taken[0] < replied("kiwi")[0] && taken[0] < ends[0],
        "the prompt sent while the call ran is taken in its turn: {events:#?}"
    );
    assert!(
        ends[1] < taken[1] && taken[1] < replied("plum")[0],
        "the prompt sent while compacting is taken after it: {events:#?}"
    );
    // The compaction's turn ends with that prompt still held, though its
    // `queued_turn_count` is 0: only that end says another turn follows it.
    let follows = at(&|event| matches!(event, Event::TurnFollows));
    assert_eq!(follows, [ends[1] - 1], "{events:#?}");
}

/// A question sent while the session's agent worked through four shell
/// commands, which the CLI took in beside the first command's result and the
/// model answered in a thinking block before its next call, with no text. See
/// `tests/fixtures/README.md`.
const QUESTION_ANSWERED_WHILE_WORKING: &str =
    include_str!("fixtures/question-answered-while-working.jsonl");

/// The words that answer a prompt taken in mid-turn are the agent's reply to
/// it, whichever block they came in: the operator asked, and this is what the
/// agent said back. Read as what it is doing, they would be drawn as an aside
/// and the question would look unanswered.
#[test]
fn a_question_taken_in_mid_turn_and_answered_in_thinking_reads_as_the_reply() {
    let events = translate(QUESTION_ANSWERED_WHILE_WORKING);

    assert!(warnings(&events).is_empty(), "{events:#?}");
    let taken = events
        .iter()
        .position(|event| matches!(event, Event::PromptTaken))
        .expect("the question is taken in");
    let answer = "Both reads ran fully in parallel and finished in about 5.7s and 4.3s; \
                  I'm continuing with the remaining three.";
    let said = events[taken..]
        .iter()
        .find_map(|event| match event {
            Event::AssistantMessage { text, agent: None } => Some(("reply", text.as_str())),
            Event::Narration { text, agent: None } => Some(("narration", text.as_str())),
            _ => None,
        })
        .expect("the agent says something after it");
    assert_eq!(said, ("reply", answer), "{events:#?}");
    assert!(
        !events[taken..]
            .iter()
            .any(|event| matches!(event, Event::Narration { agent: None, .. })),
        "the answer is said once: {events:#?}"
    );
    assert!(
        !notices(&events)
            .iter()
            .any(|notice| notice.contains("without a reply")),
        "the turn replied: {events:#?}"
    );
}

const BACKGROUND_AGENT: &str = include_str!("fixtures/background-agent-outlives-turn.jsonl");

/// A sub-agent started in the background is still at work once the turn that
/// started it has ended, as the README beside the recording lays out: it is
/// spawned in the first turn, makes its call after that turn's end, and has
/// ended before the turn the CLI starts on its news ends. The shell draws it
/// at work in between from exactly this order.
#[test]
fn a_background_agent_outlives_the_turn_that_started_it_and_ends_before_the_next() {
    let events = translate(BACKGROUND_AGENT);

    assert!(warnings(&events).is_empty(), "{events:#?}");
    let ends: Vec<usize> = events
        .iter()
        .enumerate()
        .filter_map(|(at, event)| matches!(event, Event::TurnEnded).then_some(at))
        .collect();
    assert_eq!(ends.len(), 2, "{events:#?}");
    let spawned = events
        .iter()
        .position(|event| matches!(event, Event::AgentSpawn { parent: None, .. }))
        .expect("the agent is spawned");
    let Event::AgentSpawn { id: agent, .. } = &events[spawned] else {
        unreachable!("the position found a spawn");
    };
    let exited = events
        .iter()
        .position(|event| matches!(event, Event::AgentExit { id, .. } if id == agent))
        .expect("the agent ends");
    let slept = events
        .iter()
        .position(|event| {
            matches!(event, Event::ToolCallStart { name, agent: Some(by), .. }
                if name == "Bash" && by == agent)
        })
        .expect("the agent runs its command");

    assert!(spawned < ends[0], "spawned in the first turn: {events:#?}");
    assert!(
        ends[0] < slept,
        "at work after that turn ended: {events:#?}"
    );
    assert!(slept < exited && exited < ends[1], "{events:#?}");
}

/// A wakeup the agent scheduled with the CLI's scheduler on is pending from
/// its call's end, at the minute the CLI rounded it to, and fires the turn
/// the CLI starts on its own, as the README beside the recording lays out.
#[test]
fn a_recorded_wakeup_is_pending_from_its_call_until_the_turn_it_fires() {
    let events = translate(include_str!("fixtures/wakeup-fires.jsonl"));

    assert!(warnings(&events).is_empty(), "{events:#?}");
    let at = |wanted: &Event| {
        events
            .iter()
            .position(|event| event == wanted)
            .unwrap_or_else(|| panic!("no {wanted:?} in {events:#?}"))
    };
    let ends: Vec<usize> = events
        .iter()
        .enumerate()
        .filter_map(|(at, event)| matches!(event, Event::TurnEnded).then_some(at))
        .collect();
    assert_eq!(ends.len(), 2, "{events:#?}");
    let set = at(&Event::Wakeup {
        at: Some(1_798_415_640),
    });
    let fired = at(&Event::Wakeup { at: None });

    assert!(set < ends[0], "set in the turn that called it");
    assert!(ends[0] < fired && fired < ends[1], "fired by the next turn");
}

/// With the CLI's scheduler off, as Niobe starts it unless the user's config
/// turns it on, the CLI refuses the call and says why, and the call fails
/// with its words: nothing is pending, and the screen says it will not wake.
#[test]
fn a_recorded_wakeup_the_cli_refused_fails_with_its_words_and_sets_nothing() {
    let events = translate(include_str!("fixtures/wakeup-refused.jsonl"));

    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Wakeup { .. })),
        "{events:#?}"
    );
    let failed = events
        .iter()
        .find_map(|event| match event {
            Event::ToolCallEnd {
                name,
                outcome,
                error,
                ..
            } if name == "ScheduleWakeup" => Some((*outcome, error.clone())),
            _ => None,
        })
        .expect("the call ends");
    assert_eq!(failed.0, niobe_core::ToolOutcome::Failed, "{events:#?}");
    assert!(
        failed
            .1
            .as_deref()
            .is_some_and(|error| error.contains("Scheduled tasks are turned off")),
        "{failed:?}"
    );
}

fn interrupted() -> Vec<Event> {
    translate(include_str!("fixtures/interrupted.jsonl"))
}

/// Two turns the operator stopped — one while a command ran, one while the
/// reply was being written — and a third that ran to its end, as the README
/// beside the recording lays out.
#[test]
fn a_recorded_turn_the_operator_stopped_ends_and_reads_as_stopped_rather_than_failed() {
    use niobe_core::event::ToolOutcome;

    let events = interrupted();

    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::TurnEnded))
            .count(),
        3
    );
    let outcomes: Vec<(&str, ToolOutcome)> = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolCallEnd { id, outcome, .. } => Some((id.as_str(), *outcome)),
            _ => None,
        })
        .collect();
    assert_eq!(
        outcomes,
        [("toolu_013GGPoispcXD3cJuo1J8vgh", ToolOutcome::Interrupted)]
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Error { .. })),
        "a stop the operator asked for read as a failure: {events:?}"
    );
    let stopped = notices(&events)
        .into_iter()
        .filter(|notice| notice.contains("stopped"))
        .count();
    assert_eq!(stopped, 2, "{events:?}");
}

/// The tokens are what the CLI reported in the end: its running totals after
/// the third turn. The turn stopped while the reply was written reports none
/// — its `result` carries zeros and `modelUsage` does not move.
#[test]
fn a_recorded_session_with_stopped_turns_counts_the_tokens_the_cli_reported() {
    let state = SessionState::replay(&interrupted());
    let totals = state.totals();

    assert_eq!(totals.input, 4);
    assert_eq!(totals.output, 129);
    assert_eq!(totals.cache_read, 31_168);
    assert_eq!(totals.cache_write, 11_349);
    assert!(
        (totals.reported_cost_usd - 0.052_927_6).abs() < 1e-9,
        "{}",
        totals.reported_cost_usd
    );
    assert_eq!(state.turns().len(), 3);
}

/// A reply the operator stopped as soon as it started, on a release whose
/// stream still sends the reply's `message_delta` after the interrupt, as the
/// README beside the recording lays out.
mod interrupted_at_start {
    use super::{notices, translate};
    use niobe_core::event::Event;
    use niobe_core::session::SessionState;

    fn events() -> Vec<Event> {
        translate(include_str!("fixtures/interrupted-at-start.jsonl"))
    }

    /// The CLI's `result` carries zeros, its `modelUsage` is empty and its
    /// `total_cost_usd` is 0: it counted nothing for the stopped reply, so
    /// neither does the fold, and nothing is left waiting for a cost.
    #[test]
    fn a_reply_stopped_as_it_started_counts_nothing_though_its_message_delta_arrived() {
        let events = events();
        let state = SessionState::replay(&events);
        let totals = state.totals();

        assert_eq!(totals.tokens(), 0, "{events:#?}");
        assert_eq!(totals.records_unsettled, 0, "{events:#?}");
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::TurnTotalDiffers { .. })),
            "the fold and the CLI agree on nothing: {events:#?}"
        );
        assert_eq!(state.turns().len(), 1);
    }

    #[test]
    fn a_reply_stopped_as_it_started_reads_as_stopped_and_not_as_cut_off() {
        let events = events();
        let notices = notices(&events);

        assert!(
            !notices.iter().any(|notice| notice.contains("cut off")),
            "{notices:?}"
        );
        assert_eq!(
            notices
                .iter()
                .filter(|notice| notice.contains("stopped"))
                .count(),
            1,
            "{notices:?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { .. })),
            "{events:#?}"
        );
    }
}

/// A turn one of whose replies was cut off mid-stream, before its
/// `message_delta`, after which the CLI carried the turn on by itself, as the
/// README beside the fixture lays out.
mod cut_off {
    use super::{notices, translate};
    use niobe_core::event::{Event, TokenCounts};
    use niobe_core::session::SessionState;

    const CUT_OFF: &str = include_str!("fixtures/cut-off.jsonl");

    /// What the turn's `result.usage` reports, and what the three messages'
    /// counts sum to: see the README's table.
    const REPORTED: TokenCounts = TokenCounts {
        input: 8,
        output: 9_175,
        cache_read: 352_445,
        cache_write: 7_496,
        cache_write_1h: None,
    };

    fn translated() -> Vec<Event> {
        translate(CUT_OFF)
    }

    fn per_message(events: &[Event]) -> TokenCounts {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Usage(usage) if usage.settles_model != Some(true) => Some(TokenCounts {
                    input: usage.input,
                    output: usage.output,
                    cache_read: usage.cache_read,
                    cache_write: usage.cache_write,
                    cache_write_1h: None,
                }),
                _ => None,
            })
            .fold(TokenCounts::default(), |sum, counts| sum.plus(&counts))
    }

    #[test]
    fn the_messages_add_up_to_what_the_cli_reported_for_the_turn() {
        let events = translated();

        assert_eq!(per_message(&events), REPORTED);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::TurnTotalDiffers { .. } | Event::Error { .. })),
            "{events:#?}"
        );
    }

    #[test]
    fn the_cut_off_message_is_counted_from_what_the_cli_recorded_for_it() {
        let events = translated();
        let cut = events
            .iter()
            .find_map(|event| match event {
                Event::Usage(usage) if usage.cache_read == 118_070 => Some(usage),
                _ => None,
            })
            .expect("the cut-off message was counted");

        assert_eq!(
            (cut.input, cut.output, cut.cache_write, cut.cache_write_1h),
            (2, 8, 2_811, Some(2_811))
        );
        assert_eq!(cut.model, "claude-opus-5-5");
        assert!(
            events.iter().any(|event| matches!(
                event,
                Event::Context(context) if context.tokens == 2 + 118_070 + 2_811
            )),
            "the cut-off request's prompt never reached the context meter"
        );
        let state = SessionState::replay(&events);
        assert_eq!(state.totals().tokens(), REPORTED.total());
    }

    #[test]
    fn the_cut_is_a_notice_where_it_happened_and_the_clis_own_prompt_is_not_the_operators() {
        let events = translated();
        let said = notices(&events);
        let cut: Vec<&&str> = said
            .iter()
            .filter(|line| line.contains("cut off"))
            .collect();
        assert_eq!(cut.len(), 1, "{said:?}");
        assert!(
            cut[0].contains("msg_011Cfh9DZarQmXXnvywwTKDD")
                && cut[0].contains("req_011Cfh9DZCJ19ME3Je89LBSJ"),
            "the notice does not name the message: {cut:?}"
        );

        let at = |wanted: &dyn Fn(&Event) -> bool| {
            events
                .iter()
                .position(wanted)
                .expect("the event is in the stream")
        };
        let cut_reply = at(
            &|event| matches!(event, Event::AssistantMessage { text, .. } if text == "Writing the six tasks now."),
        );
        let notice =
            at(&|event| matches!(event, Event::Notice { message } if message.contains("cut off")));
        let next_reply = at(
            &|event| matches!(event, Event::AssistantMessage { text, .. } if text == "The six pages are written."),
        );
        assert!(cut_reply < notice && notice < next_reply, "{events:#?}");
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::UserMessage { .. })),
            "the CLI's prompt to carry on read as the operator's"
        );
    }
}

/// Every call of a recorded session is counted under one kind of work: the
/// kinds' calls add up to the calls that finished, and their failures and
/// refusals to the session's.
#[test]
fn a_recorded_sessions_kinds_of_work_add_up_to_its_calls() {
    for recording in [FIXTURE, SUB_AGENTS, include_str!("fixtures/shell.jsonl")] {
        let state = SessionState::replay(&translate(recording));
        let tools = state.tools();
        let sum = |count: fn(&niobe_core::WorkTotals) -> u64| -> u64 {
            tools.by_work.values().map(count).sum()
        };
        assert!(tools.finished > 0);
        assert_eq!(
            sum(|kind| kind.calls),
            tools.finished,
            "{:?}",
            tools.by_work
        );
        assert_eq!(sum(|kind| kind.failed), tools.failed, "{:?}", tools.by_work);
        assert_eq!(sum(|kind| kind.denied), tools.denied, "{:?}", tools.by_work);
        assert_eq!(
            sum(|kind| kind.stopped),
            tools.stopped,
            "{:?}",
            tools.by_work
        );
    }
}

/// A turn on a Max login whose answer to `initialize` keeps the models the CLI
/// offers, recorded from Claude Code 2.1.288.
const MODELS_LISTED: &str = include_str!("fixtures/models-listed.jsonl");

/// The CLI says which models the signed-in account can run, Fable and dated
/// releases among them, in the answer to the `initialize` every session opens
/// with; the session holds every one, in the CLI's order, by the id the CLI
/// takes it by.
#[test]
fn the_models_the_cli_offers_come_from_the_answer_to_initialize() {
    let events = translate(MODELS_LISTED);
    let state = SessionState::replay(&events);

    let ids: Vec<&str> = state
        .models()
        .iter()
        .map(|model| model.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "default",
            "opus",
            "fable",
            "sonnet",
            "haiku",
            "claude-sonnet-5",
            "claude-opus-5",
            "claude-fable-5",
            "claude-opus-4-8",
            "claude-opus-4-7",
            "claude-opus-4-6",
            "claude-sonnet-4-6",
        ]
    );
    let fable = &state.models()[2];
    assert_eq!(fable.name.as_deref(), Some("Fable 5.1"));
    assert_eq!(
        fable.description.as_deref(),
        Some("For your toughest challenges")
    );
    assert_eq!(fable.resolves_to.as_deref(), Some("claude-fable-5-1"));
    assert!(warnings(&events).is_empty(), "{events:?}");
    assert!(notices(&events).is_empty(), "{events:?}");
}

/// The CLI marks a model that can run `auto` with `supportsAutoMode: true`
/// and leaves the key off one that cannot — Haiku, in the recording — so
/// among a list that marks any, an unmarked model is one the CLI said cannot.
/// Read as unknown, Shift+Tab would ask a Haiku session for `auto`, be
/// refused and land back on `ask` every time, and `plan` would be out of reach.
#[test]
fn a_model_the_cli_leaves_unmarked_among_marked_ones_cannot_run_auto() {
    let state = SessionState::replay(&translate(MODELS_LISTED));

    let unmarked: Vec<&str> = state
        .models()
        .iter()
        .filter(|model| model.auto_mode == Some(false))
        .map(|model| model.id.as_str())
        .collect();
    assert_eq!(unmarked, ["haiku"]);
    assert!(
        state
            .models()
            .iter()
            .filter(|model| model.id != "haiku")
            .all(|model| model.auto_mode == Some(true)),
        "{:?}",
        state.models()
    );
}

/// The CLI lists the effort levels each model takes under
/// `supportedEffortLevels`, and leaves `supportsEffort` off one that takes
/// none — Haiku, in the recording — so a Haiku session is not shown, or sent,
/// a level it does not run at, and Opus 4.6 is not offered `xhigh`.
#[test]
fn each_model_takes_the_effort_levels_the_cli_lists_and_haiku_takes_none() {
    let state = SessionState::replay(&translate(MODELS_LISTED));
    let levels = |id: &str| {
        state
            .models()
            .iter()
            .find(|model| model.id == id)
            .and_then(|model| model.effort_levels.clone())
    };

    assert_eq!(levels("haiku"), Some(Vec::new()));
    assert_eq!(
        levels("opus"),
        Some(
            ["low", "medium", "high", "xhigh", "max"]
                .map(String::from)
                .to_vec()
        )
    );
    assert_eq!(
        levels("claude-opus-4-6"),
        Some(["low", "medium", "high", "max"].map(String::from).to_vec())
    );
}

const MCP_SERVERS: &str = include_str!("fixtures/mcp-servers.jsonl");
const MCP_STATUS: &str = include_str!("fixtures/mcp-status.jsonl");

/// The recording's lines in the order given, by their place in it.
fn lines_of(recording: &str, order: &[usize]) -> String {
    let lines: Vec<&str> = recording.lines().collect();
    order
        .iter()
        .map(|at| lines[*at])
        .collect::<Vec<_>>()
        .join("\n")
}

/// The servers of the recorded `mcp_status` answer: why the two that failed
/// did, the scope each came from, how each is reached and what the one that
/// connected calls itself.
fn recorded_status() -> Vec<niobe_core::event::McpServer> {
    use niobe_core::event::{McpServer, McpStatus};

    let server = |name: &str, status: McpStatus, endpoint: &str| McpServer {
        name: name.to_owned(),
        status,
        source: Some("dynamic".to_owned()),
        tools: Vec::new(),
        scope: Some("dynamic".to_owned()),
        error: None,
        endpoint: Some(endpoint.to_owned()),
        reports_as: None,
    };
    vec![
        McpServer {
            tools: vec!["search".to_owned(), "fetch".to_owned()],
            reports_as: Some("notes 1.0.0".to_owned()),
            ..server("notes", McpStatus::Connected, "stdio · python3")
        },
        McpServer {
            error: Some("ENOENT: no such file or directory, posix_spawn 'stdio'".to_owned()),
            ..server("broken", McpStatus::Failed, "stdio · /nonexistent/server")
        },
        McpServer {
            error: Some(
                "ECONNREFUSED: Unable to connect. Is the computer able to access the url?"
                    .to_owned(),
            ),
            ..server(
                "remote docs",
                McpStatus::Failed,
                "http · http://127.0.0.1:9/…",
            )
        },
    ]
}

/// The CLI answers `mcp_status` on its control channel with each server's
/// error, scope, configuration and tools, which `init` leaves out. The
/// session holds them; a reconnect the CLI refused is said with the server's
/// name and the CLI's reason, and one it took says nothing.
#[test]
fn the_clis_mcp_status_says_why_each_server_failed_and_where_it_is_configured() {
    let mut translator = Translator::new("max");
    translator.asked_to_reconnect("niobe-3", "notes");
    translator.asked_to_reconnect("niobe-4", "broken");
    let events: Vec<Event> = MCP_STATUS
        .lines()
        .flat_map(|line| translator.line(line))
        .collect();
    let state = SessionState::replay(&events);

    assert_eq!(state.mcp_servers(), recorded_status());
    assert_eq!(
        warnings(&events),
        [
            "the MCP server `broken` could not be reconnected: ENOENT: no such file or directory, posix_spawn 'stdio'"
        ]
    );
    assert!(notices(&events).is_empty(), "{events:?}");
}

/// Every turn's `init` lists the servers again without what `mcp_status`
/// said of them, so what was said is kept for a server that stands as it
/// did: the error of one that failed and failed again is not lost to the
/// next turn.
#[test]
fn a_later_init_keeps_what_mcp_status_said_of_a_server_that_stands_as_it_did() {
    let events = translate(&lines_of(MCP_STATUS, &[1, 0]));
    let state = SessionState::replay(&events);

    // The tools are the ones `init` says the model was given, in its order.
    let mut expected = recorded_status();
    expected[0].tools = vec!["fetch".to_owned(), "search".to_owned()];
    assert_eq!(state.mcp_servers(), expected);
}

/// Every `init` the CLI sends lists the MCP servers it configured, each with
/// how it stands, and the tools the connected ones gave the model are among
/// the session's tools as `mcp__<server>__<tool>`. The session holds them all,
/// each server with its own tools, without a turn being sent to ask.
#[test]
fn the_mcp_servers_the_cli_configured_come_from_its_init() {
    use niobe_core::event::{McpServer, McpStatus};

    let events = translate(MCP_SERVERS);
    let state = SessionState::replay(&events);

    let server = |name: &str, status: McpStatus, tools: &[&str]| McpServer {
        name: name.to_owned(),
        status,
        source: Some("dynamic".to_owned()),
        tools: tools.iter().map(|tool| (*tool).to_owned()).collect(),
        scope: None,
        error: None,
        endpoint: None,
        reports_as: None,
    };
    assert_eq!(
        state.mcp_servers(),
        [
            server("notes", McpStatus::Connected, &["fetch", "search"]),
            server("broken", McpStatus::Failed, &[]),
            server("remote docs", McpStatus::Failed, &[]),
        ]
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::UserMessage { .. })),
        "{events:?}"
    );
    assert!(warnings(&events).is_empty(), "{events:?}");
}

/// A session run against a stand-in for the API that fails on cue; see
/// `tests/fixtures/README.md`.
const API_ERRORS: &str = include_str!("fixtures/api-errors.jsonl");

/// The recording ran on an API key. Under a profile that says `plan`, the
/// driver says so before the CLI does, and the CLI's `init` then names the
/// key: the session is billed by use, and only that way, since nothing was
/// spent before the key was named.
#[test]
fn a_recorded_session_on_an_api_key_is_metered_under_a_profile_that_says_plan() {
    let mut translator = Translator::new("max").billed_as(Billing::Plan);
    let mut events = vec![Event::Billing {
        billing: Billing::Plan,
    }];
    events.extend(
        API_ERRORS
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line)),
    );
    let state = SessionState::replay(&events);

    assert_eq!(state.billing(), Some(Billing::Metered));
    assert!(!state.billing_changed(), "{events:?}");
}

#[test]
fn a_recorded_retry_refusal_and_banner_are_each_read_rather_than_reported_as_unknown() {
    let events = translate(API_ERRORS);

    let unknown: Vec<&str> = notices(&events)
        .into_iter()
        .filter(|notice| notice.contains("does not know how to read"))
        .collect();
    assert!(unknown.is_empty(), "{unknown:?}");
}

#[test]
fn every_retry_of_a_recorded_failed_request_is_an_error_saying_what_failed_and_which_attempt() {
    let events = translate(API_ERRORS);

    let retries: Vec<&str> = warnings(&events)
        .into_iter()
        .filter(|warning| warning.contains("retrying"))
        .collect();
    assert_eq!(
        retries,
        [
            "a request failed (529 overloaded), and the CLI is retrying it: attempt 1 of 2, in 0.5 s",
            "a request failed (529 overloaded), and the CLI is retrying it: attempt 2 of 2, in 1.2 s",
            "a request failed (529 overloaded), and the CLI is retrying it: attempt 1 of 2, in 0.6 s",
            "a request failed (529 overloaded), and the CLI is retrying it: attempt 2 of 2, in 1.1 s",
        ]
    );
}

#[test]
fn a_recorded_refusal_with_no_model_to_fall_back_on_is_a_warning_naming_the_model() {
    let events = translate(API_ERRORS);

    let refusals: Vec<&str> = warnings(&events)
        .into_iter()
        .filter(|warning| warning.contains("declined"))
        .collect();
    assert_eq!(
        refusals,
        [
            "`claude-sonnet-5` declined to answer, and the CLI has no other model to give the \
             request to"
        ]
    );
}

#[test]
fn a_recorded_banner_at_the_notice_level_is_a_notice_in_the_clis_words() {
    let events = translate(API_ERRORS);

    assert!(
        notices(&events).contains(
            &"Sonnet 5's safeguards stopped the response above · continuing once with that noted"
        ),
        "{events:#?}"
    );
}

/// The stand-in API closes each message with a `message_delta` that counts
/// its output alone, and the CLI passes it on so: the prompt is counted only
/// in the `message_start`. The CLI's `result` still bills the prompt — 10
/// input tokens a message, by `jq` in `tests/fixtures/README.md` — and the
/// context the session's meter reads is that prompt, not nothing.
#[test]
fn a_message_delta_that_counts_only_the_output_keeps_the_prompt_its_start_counted() {
    let events = translate(API_ERRORS);

    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::TurnTotalDiffers { .. })),
        "{events:#?}"
    );
    let contexts: Vec<u64> = events
        .iter()
        .filter_map(|event| match event {
            Event::Context(context) => Some(context.tokens),
            _ => None,
        })
        .collect();
    assert!(!contexts.is_empty(), "{events:#?}");
    assert!(contexts.iter().all(|tokens| *tokens == 10), "{contexts:?}");
    let first = usage_records(&events)
        .into_iter()
        .find(|usage| usage.settles_model == Some(false))
        .expect("the recording streams a message");
    assert_eq!((first.input, first.output), (10, 5));
}

/// `background-commands.jsonl`: two shell commands the model put in the
/// background, one that exited 0 and one that exited 3, each ending in a
/// `task_notification` after the turn that started them.
mod background {
    use super::*;

    const BACKGROUND: &str = include_str!("fixtures/background-commands.jsonl");

    fn events() -> Vec<Event> {
        let mut translator = Translator::new("max").in_dir("/repo");
        BACKGROUND
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .collect()
    }

    /// How each command ended travels on its end, in no notice of its own,
    /// so the shell decides whether it is worth a row.
    #[test]
    fn each_background_commands_end_names_the_command_and_how_it_ended() {
        let events = events();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Notice { message } if message.contains("background command"))),
            "{events:?}"
        );
        let ends: Vec<String> = events
            .into_iter()
            .filter_map(|event| match event {
                Event::BackgroundCommandEnded {
                    ended: Some(ended), ..
                } => Some(ended.said()),
                _ => None,
            })
            .collect();

        assert_eq!(
            ends,
            [
                "the background command `sleep 2; echo finished-in-background` finished with \
                 exit code 0",
                "the background command `sleep 3; echo about-to-fail; exit 3` failed with exit \
                 code 3",
            ]
        );
    }

    #[test]
    fn a_background_commands_end_is_neither_an_agent_nor_an_error() {
        let events = events();

        assert!(
            !events.iter().any(|event| matches!(
                event,
                Event::AgentSpawn { .. } | Event::AgentExit { .. } | Event::Error { .. }
            )),
            "{events:#?}"
        );
    }

    /// The README's three `result`s for one prompt: the prompt's turn, then
    /// one the CLI started of itself for each command's end. Each of the two
    /// is a turn running from its reply to its `result`, so the shell shows
    /// the agent working while it answers rather than sitting idle.
    #[test]
    fn each_turn_a_background_commands_end_starts_runs_until_its_result() {
        let mut state = SessionState::new();
        state.apply(&Event::UserMessage {
            text: "run both in the background".to_owned(),
        });
        let mut began = 1;
        let mut running = true;
        for event in events() {
            state.apply(&event);
            if state.turn_running() && !running {
                began += 1;
            }
            running = state.turn_running();
        }

        assert_eq!(began, 3, "the turns seen running");
        assert_eq!(state.turns().len(), 3);
        assert!(!state.turn_running(), "the last result ended its turn");
    }

    /// The second command ends while the turn the first one's end started is
    /// waiting on its only request (lines 16–18), and that turn answers
    /// about the first alone (20–21): the CLI owes the second a turn of its
    /// own (22–24), which is said just before the turn that did not take it
    /// in ends. The first ended between turns (line 14), where the turn it
    /// starts takes it in, and the operator's turn ended with both running.
    #[test]
    fn a_turn_that_did_not_take_in_a_command_that_ended_under_it_says_another_follows() {
        let events = events();
        let ends: Vec<bool> = events
            .iter()
            .enumerate()
            .filter(|(_, event)| matches!(event, Event::TurnEnded))
            .map(|(at, _)| at > 0 && events[at - 1] == Event::TurnFollows)
            .collect();

        assert_eq!(ends, [false, true, false], "{events:#?}");
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::TurnFollows))
                .count(),
            1,
            "{events:#?}"
        );
    }

    #[test]
    fn a_command_put_in_the_background_names_no_status_on_its_call() {
        let statuses: Vec<Option<i32>> = events()
            .into_iter()
            .filter_map(|event| match event {
                Event::ToolCallEnd { exit_code, .. } => Some(exit_code),
                _ => None,
            })
            .collect();

        assert_eq!(statuses, [None, None]);
    }
}

/// Three turns on Claude Code 2.1.333 with `promptSuggestions` asked for in
/// `initialize`, after the second and third of which the CLI guessed the next
/// prompt. The figures are the recording's own, as `tests/fixtures/README.md`
/// sets out.
mod prompt_suggestion {
    use super::*;

    const PROMPT_SUGGESTION: &str = include_str!("fixtures/prompt-suggestion.jsonl");

    fn suggestions(events: &[Event]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::PromptSuggested { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn each_guess_the_cli_sent_is_a_suggestion_and_nothing_else_is_said() {
        let events = translate(PROMPT_SUGGESTION);

        assert_eq!(suggestions(&events), ["run it", "run hello.py"]);
        assert!(notices(&events).is_empty(), "{:?}", notices(&events));
        assert!(warnings(&events).is_empty(), "{:?}", warnings(&events));
    }

    /// The last guess came after the last turn, so it is the one the
    /// session still offers; the first was dropped by the turn after it.
    #[test]
    fn the_session_offers_the_guess_made_after_its_last_turn() {
        let state = SessionState::replay(&translate(PROMPT_SUGGESTION));

        assert_eq!(state.suggestion(), Some("run hello.py"));
        assert_eq!(state.turns().len(), 3);
    }

    /// The guess after the second turn was a request of its own, which no
    /// turn's `message_delta` counted: the CLI billed it into its running
    /// totals, so the third `result` reports it, and the session's totals
    /// are the CLI's last running totals whole.
    #[test]
    fn what_a_guess_cost_is_in_the_sessions_totals() {
        let totals = SessionState::replay(&translate(PROMPT_SUGGESTION))
            .totals()
            .clone();

        assert_eq!(
            (
                totals.input,
                totals.output,
                totals.cache_read,
                totals.cache_write
            ),
            (522, 575, 201_858, 20_443)
        );
        assert!(
            (totals.reported_cost_usd - 0.108_751_8).abs() < 1e-9,
            "{}",
            totals.reported_cost_usd
        );
    }
}

const RESUMED_AGENT: &str = include_str!("fixtures/resumed-agent.jsonl");

/// The sub-agents running after each line of `recording`, where that
/// changed, beside how many calls the session had made by then.
fn running_after_each_line(recording: &str) -> Vec<(usize, u64)> {
    let mut translator = Translator::new("max").in_dir("/repo");
    let mut state = SessionState::new();
    let mut seen = vec![(0, 0)];
    for line in recording.lines() {
        for event in translator.line(line) {
            state.apply(&event);
        }
        let running = state.running_agents().len();
        if seen.last().map(|(before, _)| *before) != Some(running) {
            seen.push((running, state.tools().started));
        }
    }
    seen
}

/// The agent is launched by the first call, makes two — `echo one` and the
/// call that hands its answer back — and ends. Two calls of the session's
/// own later, the second of them the message that starts it again, it is
/// running, makes two more and ends. Counted off the recording with the
/// program in `tests/fixtures/README.md`.
#[test]
fn a_finished_sub_agent_sent_another_message_is_running_until_it_ends_again() {
    assert_eq!(
        running_after_each_line(RESUMED_AGENT),
        [(0, 0), (1, 1), (0, 3), (1, 5), (0, 7)]
    );
}

#[test]
fn a_sub_agent_running_again_is_the_same_one_and_names_its_model_again() {
    let mut translator = Translator::new("max").in_dir("/repo");
    let said: Vec<String> = RESUMED_AGENT
        .lines()
        .flat_map(|line| translator.line(line))
        .filter_map(|event| match event {
            Event::AgentSpawn {
                id, kind, label, ..
            } => Some(format!("{id} spawned as {kind:?}: {label}")),
            Event::AgentProgress {
                id,
                model: Some(model),
                ..
            } => Some(format!("{id} on {model}")),
            Event::AgentProgress {
                id,
                latest: Some(latest),
                ..
            } if latest.starts_with("Running") => Some(format!("{id} {latest}")),
            Event::AgentExit { id, outcome } => Some(format!("{id} {outcome:?}")),
            _ => None,
        })
        .collect();
    let id = "toolu_01452RiiCM1aJMxeGyqPYd8K";
    let spawned = format!("{id} spawned as Some(\"general-purpose\"): general-purpose: Echo one");
    assert_eq!(
        said,
        [
            spawned.clone(),
            format!("{id} on claude-haiku-5-5"),
            format!("{id} Running Echo the word one"),
            format!("{id} Completed"),
            spawned,
            format!("{id} on claude-haiku-5-5"),
            format!("{id} Running Sleep 3 seconds then echo two"),
            format!("{id} Completed"),
        ]
    );
}

/// The same recording from the message that starts the agent again: what a
/// CLI started again on the conversation sends about an agent an earlier one
/// spawned, whose own messages name the call that spawned it.
#[test]
fn a_sub_agent_an_earlier_process_spawned_is_running_once_it_is_sent_a_message() {
    let resumed: String = RESUMED_AGENT
        .lines()
        .skip_while(|line| !line.contains("\"SendMessage\",\"input\""))
        .map(|line| format!("{line}\n"))
        .collect();
    assert!(resumed.lines().count() > 10, "the recording holds a resume");
    assert_eq!(running_after_each_line(&resumed), [(0, 0), (1, 1), (0, 3)]);
}

/// The message that sets the finished agent to work again reads as what it
/// says, once, though the CLI carries it in three arguments, and is said to
/// be addressed to the agent the first call spawned, which the CLI names by
/// a task id of its own.
#[test]
fn a_message_to_a_sub_agent_reads_as_its_words_and_names_the_agent_it_went_to() {
    let events = translate(RESUMED_AGENT);
    let at = events
        .iter()
        .position(
            |event| matches!(event, Event::ToolCallStart { name, .. } if name == "SendMessage"),
        )
        .expect("the recording sends a message");
    let Event::ToolCallStart { id, summary, .. } = &events[at] else {
        unreachable!("found as a call's start");
    };
    assert_eq!(
        summary.as_deref(),
        Some("Now run the Bash command `sleep 3; echo two`, then answer with: done two")
    );
    assert_eq!(
        events.get(at + 1),
        Some(&Event::Addressed {
            call: id.clone(),
            agent: AgentId::new("toolu_01452RiiCM1aJMxeGyqPYd8K"),
        })
    );
    let addressed = events
        .iter()
        .filter(|event| matches!(event, Event::Addressed { .. }))
        .count();
    assert_eq!(addressed, 1, "one message, said once");
}

const LOGOS_DECIDE: &str = include_str!("fixtures/logos-decide.jsonl");

/// The agent records a decision by calling Logos' `decide` on a server the
/// operator named `memory`: which server is Logos' is read from what it called
/// itself in the answer to `mcp_status`, and the call's end carries what it
/// decided, which the session keeps beside the decisions replies state.
#[test]
fn a_decision_recorded_through_logos_under_another_name_is_kept_as_the_agents_own() {
    let events = translate(LOGOS_DECIDE);

    let decided: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolCallEnd { decided, .. } => decided.as_deref(),
            _ => None,
        })
        .collect();
    assert_eq!(decided, ["Keep area a plain product of its sides."]);
    let state = SessionState::replay(&events);
    let kept: Vec<&str> = state
        .decisions()
        .iter()
        .map(|decision| decision.summary.as_str())
        .collect();
    assert_eq!(kept, ["Keep area a plain product of its sides."]);
}

/// An image file the agent read, recorded from Claude Code 2.1.358: the
/// `Read` returns the file as an image block of base64 PNG, which the call's
/// end carries as a thumbnail of the picture (see `tests/fixtures/README.md`).
mod image_read {
    use super::*;

    const IMAGE_READ: &str = include_str!("fixtures/image-read.jsonl");

    #[test]
    fn an_image_the_agent_read_ends_its_call_with_a_thumbnail_of_the_picture() {
        let mut translator = Translator::new("max").in_dir("/repo");
        let ends: Vec<(String, Vec<niobe_core::thumbnail::Thumbnail>)> = IMAGE_READ
            .lines()
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| translator.line(line))
            .filter_map(|event| match event {
                Event::ToolCallEnd { name, images, .. } => Some((name, images)),
                _ => None,
            })
            .collect();

        assert_eq!(ends.len(), 1, "{ends:?}");
        let (name, images) = &ends[0];
        assert_eq!(name, "Read");
        assert_eq!(images.len(), 1, "{images:?}");
        let picture = &images[0];
        assert_eq!((picture.width(), picture.height()), (8, 6));
        assert_eq!(picture.pixel(0, 0), [200, 30, 30, 255]);
        assert_eq!(picture.pixel(1, 0), [30, 30, 200, 255]);
    }
}
