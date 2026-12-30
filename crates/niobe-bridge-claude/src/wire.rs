// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The `claude` CLI's stream-json protocol, as Rust types.
//!
//! Everything here is vendor shape and stays inside this crate: nothing in
//! this module is public, so no field of the CLI's protocol can reach the TUI
//! or the ledger (`cargo xtask layering` enforces the crate half of that; this
//! module's privacy enforces the rest).
//!
//! Every type ignores fields it does not name, and every field the CLI may
//! omit is optional or defaulted. That is deliberate: the CLI ships new keys
//! with new versions, and a bridge that refuses a message because it grew a
//! field is a bridge that stops working on the next release. A message shape
//! that changed so far that it no longer parses becomes a warning entry rather
//! than a failure — see [`crate::translate`].

use serde::Deserialize;

/// One line of the CLI's standard output.
///
/// [`Message::Unknown`] is the whole point of the enum: an unrecognised `type`
/// is a value, not a parse error, so the translator can report it and carry on.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Message {
    /// The CLI talking about the session rather than about the conversation.
    /// Boxed because it holds a field for every subtype read, which makes it
    /// twice the size of any other message.
    System(Box<System>),
    /// A message from the model, complete.
    Assistant(Envelope),
    /// A turn from the operator, or a tool result the CLI is feeding back.
    User(Envelope),
    /// A fragment of a message, from `--include-partial-messages`.
    StreamEvent(StreamEvent),
    /// The CLI asking Niobe something over the stdio control channel.
    ControlRequest(ControlRequest),
    /// The CLI answering something Niobe asked it. Boxed because an answer
    /// holds a field for every request answered, which makes it the largest
    /// message.
    ControlResponse(Box<ControlResponse>),
    /// The CLI withdrawing a question it asked, as it does when the turn
    /// waiting on the answer is interrupted.
    ControlCancelRequest(CancelRequest),
    /// How much of the plan's usage windows is gone.
    RateLimitEvent(RateLimit),
    /// The conversation started over, as `/clear` starts it.
    ConversationReset(Reset),
    /// A tool call still running, or a sub-agent's request being retried.
    ToolProgress(Progress),
    /// Where a message the operator sent stands: queued, started, completed
    /// or cancelled.
    CommandLifecycle(Lifecycle),
    /// The prompt the CLI's model guesses the operator sends next, sent once
    /// a turn has ended where `initialize` asked for `promptSuggestions`.
    PromptSuggestion(Suggestion),
    /// The end of a turn, with the turn's totals.
    Result(Outcome),
    /// A `type` this bridge does not know.
    #[serde(other)]
    Unknown,
}

/// The `type` of a line, read on its own so that an unrecognised or unparsable
/// message can be named in the warning it becomes.
#[derive(Debug, Deserialize)]
pub(crate) struct Tag {
    #[serde(rename = "type")]
    pub(crate) kind: Option<String>,
}

/// `system`, of whichever `subtype`.
#[derive(Debug, Deserialize)]
pub(crate) struct System {
    pub(crate) subtype: Option<String>,
    pub(crate) model: Option<String>,
    /// On `init`: which release of the CLI is on the other end. Optional
    /// because a release that stopped naming itself is a release Niobe can say
    /// nothing about, not one to refuse.
    pub(crate) claude_code_version: Option<String>,
    /// On `init`: how the CLI is gating tool calls, in its own spelling.
    #[serde(rename = "permissionMode")]
    pub(crate) permission_mode: Option<String>,
    /// On `init`: where the credential the requests go out with came from —
    /// `ANTHROPIC_API_KEY`, `apiKeyHelper`, `/login managed key`, or `none`
    /// for a claude.ai login, a bearer token or a cloud provider.
    #[serde(rename = "apiKeySource")]
    pub(crate) api_key_source: Option<String>,
    pub(crate) session_id: Option<String>,
    pub(crate) compact_metadata: Option<CompactMetadata>,
    /// On `permission_denied`: the call that was refused. On
    /// `task_notification`: the call that started the task, where a call did.
    pub(crate) tool_name: Option<String>,
    pub(crate) tool_use_id: Option<String>,
    /// On `task_started`: the CLI's own id for the task, and what kind of
    /// task it is: `local_agent` for a sub-agent, `local_bash` for a command.
    pub(crate) task_id: Option<String>,
    pub(crate) task_type: Option<String>,
    /// On `task_started`: the kind of agent a sub-agent is.
    pub(crate) subagent_type: Option<String>,
    /// On `permission_denied`: why the call was refused, in the CLI's words.
    pub(crate) decision_reason: Option<String>,
    /// On `permission_denied`: who refused it — `classifier` for the
    /// auto-mode check, `rule`, `hook`, or `other`.
    pub(crate) decision_reason_type: Option<String>,
    /// On `task_notification`: how the task stopped — `completed`, `failed` or
    /// `stopped` in the CLI's own schema. On `status`, the CLI's request state,
    /// which is read only for whether it is `compacting`.
    pub(crate) status: Option<String>,
    /// On `task_progress`: the step the task is on, worded by the CLI from
    /// the tool call it last made — `Reading catalog/cache.py`. On
    /// `task_started`: what the task is for.
    pub(crate) description: Option<String>,
    /// On `task_notification`: what a sub-agent answered, in full.
    pub(crate) summary: Option<String>,
    /// On `task_progress` and `task_notification`: what the task has used.
    pub(crate) usage: Option<TaskUsage>,
    /// On `commands_changed`: every slash command the CLI now runs.
    pub(crate) commands: Option<Vec<Command>>,
    /// On `notification`: what the CLI tells its own operator, in its words —
    /// `Fast mode disabled · usage credits exhausted`.
    pub(crate) text: Option<String>,
    /// On `init`: every tool the model is given, an MCP server's as
    /// `mcp__<server>__<tool>`.
    pub(crate) tools: Option<Vec<String>>,
    /// On `init`: every MCP server the CLI configured for the session.
    pub(crate) mcp_servers: Option<Vec<McpServer>>,
    /// On `api_retry`: the kind of failure in the CLI's own words
    /// (`overloaded`, `rate_limit`, `server_error`, …). Held as any value
    /// because another subtype may one day carry an `error` of another
    /// shape, and that must not cost the whole line.
    pub(crate) error: Option<serde_json::Value>,
    /// On `api_retry`: the HTTP status the request failed with, absent for a
    /// failure that had no response, such as a dropped connection.
    pub(crate) error_status: Option<u64>,
    /// On `api_retry`: which retry this is, of how many the CLI will make,
    /// and how long it waits before making it.
    pub(crate) attempt: Option<u64>,
    pub(crate) max_retries: Option<u64>,
    pub(crate) retry_delay_ms: Option<u64>,
    /// On `informational`: the line the CLI shows, and the level it shows it
    /// at — `notice`, `warning` — as recorded from Claude Code 2.1.296.
    pub(crate) content: Option<serde_json::Value>,
    pub(crate) level: Option<String>,
    /// On `model_refusal_no_fallback`: the model that declined, and the
    /// API's category and words for why, where it gave them.
    pub(crate) original_model: Option<String>,
    pub(crate) api_refusal_category: Option<String>,
    pub(crate) api_refusal_explanation: Option<String>,
}

/// One MCP server, as `init` lists it.
///
/// Why a server failed and where it is configured are not in `init`: the
/// CLI says those only when asked, with `mcp_status` (see
/// [`McpServerStatus`]).
#[derive(Debug, Deserialize)]
pub(crate) struct McpServer {
    pub(crate) name: String,
    /// `connected`, `pending`, `needs-auth`, `failed` or `disabled`, as
    /// Claude Code 2.1.292 spells them. Empty where the entry has none or
    /// not a string: one server's field is not worth the whole `init`.
    #[serde(default, deserialize_with = "lenient_text")]
    pub(crate) status: String,
    /// Where the CLI found the server's configuration: `user`, `project`,
    /// `local`, or `dynamic` for one handed to it with `--mcp-config`.
    pub(crate) source: Option<String>,
}

/// One MCP server, as the answer to `mcp_status` has it.
///
/// Recorded from Claude Code 2.1.292: `{name, status, error, config, scope,
/// source, serverInfo, tools}`, `error` only on one that failed and
/// `serverInfo` and `tools` only on one that connected.
#[derive(Debug, Deserialize)]
pub(crate) struct McpServerStatus {
    pub(crate) name: String,
    /// As on `init`.
    #[serde(default, deserialize_with = "lenient_text")]
    pub(crate) status: String,
    /// Why the CLI could not connect to it, in its words: `ECONNREFUSED:
    /// Unable to connect. …` for an address nothing listens on.
    pub(crate) error: Option<String>,
    /// `user`, `project`, `local`, or `dynamic` for one handed to the CLI
    /// with `--mcp-config`.
    pub(crate) scope: Option<String>,
    /// As on `init`.
    pub(crate) source: Option<String>,
    pub(crate) config: Option<McpConfig>,
    #[serde(rename = "serverInfo")]
    pub(crate) server_info: Option<McpServerInfo>,
    pub(crate) tools: Option<Vec<McpTool>>,
}

/// How a server is reached, as its configuration says.
///
/// Only what says where: a program's `args` and `env` and an address's
/// `headers` are not read, being where a configuration keeps its secrets.
#[derive(Debug, Deserialize)]
pub(crate) struct McpConfig {
    /// `stdio`, `http` or `sse`.
    #[serde(rename = "type")]
    pub(crate) transport: Option<String>,
    /// The program a `stdio` server is.
    pub(crate) command: Option<String>,
    /// The address of an `http` or `sse` one.
    pub(crate) url: Option<String>,
}

/// What a connected server calls itself.
#[derive(Debug, Deserialize)]
pub(crate) struct McpServerInfo {
    pub(crate) name: Option<String>,
    pub(crate) version: Option<String>,
}

/// One tool a connected server offers, by its own name for it.
#[derive(Debug, Deserialize)]
pub(crate) struct McpTool {
    pub(crate) name: String,
}

/// One slash command, as the CLI lists it in its answer to `initialize` and in
/// `commands_changed`.
///
/// The CLI also says what else a command answers to (`aliases`), which is not
/// read: an alias runs what the name already offers.
#[derive(Debug, Deserialize)]
pub(crate) struct Command {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) description: String,
    /// What the command takes after its name. The CLI writes `""` for a
    /// command that takes nothing.
    #[serde(rename = "argumentHint")]
    pub(crate) argument_hint: Option<String>,
    /// `true` on what the CLI ships itself: its own commands and the skills
    /// it bundles alike. Absent on a skill or command of the repository's or
    /// the user's own, and on an MCP server's prompt.
    #[serde(default)]
    pub(crate) builtin: bool,
}

/// One model the answer to `initialize` lists.
///
/// Each also says which effort levels and modes it supports; whether it runs
/// `auto`, which is what a mode change is refused on, and the effort levels
/// it takes, which are all the shell is offered and shown, are read.
#[derive(Debug, Deserialize)]
pub(crate) struct Model {
    /// What the CLI takes it by, on `--model` and `set_model` alike.
    pub(crate) value: String,
    /// What the CLI's picker calls it.
    #[serde(rename = "displayName")]
    pub(crate) display_name: Option<String>,
    pub(crate) description: Option<String>,
    /// The exact model the value runs on today.
    #[serde(rename = "resolvedModel")]
    pub(crate) resolved_model: Option<String>,
    /// Whether the model can run in `auto` mode. The CLI writes it only as
    /// `true` and leaves it off a model that cannot, which only the rest of
    /// the list can tell from a CLI that does not say.
    #[serde(rename = "supportsAutoMode")]
    pub(crate) supports_auto_mode: Option<bool>,
    /// Whether the model takes an effort level at all. Like
    /// `supportsAutoMode`, the CLI writes it only as `true`.
    #[serde(rename = "supportsEffort")]
    pub(crate) supports_effort: Option<bool>,
    /// The effort levels the model takes, in the CLI's order.
    #[serde(rename = "supportedEffortLevels")]
    pub(crate) supported_effort_levels: Option<Vec<String>>,
}

/// What a background task has used, as the CLI counts it for the task alone.
#[derive(Debug, Deserialize)]
pub(crate) struct TaskUsage {
    /// The tokens in a sub-agent's conversation at its latest message: input,
    /// cache and output as one number. Measured against the recording in
    /// `tests/fixtures/sub-agents.jsonl`, it follows the latest message's
    /// size rather than summing the messages, so it is not what was billed.
    pub(crate) total_tokens: Option<u64>,
}

/// What the CLI says about a context compaction: on the live stream in
/// `snake_case`, and in the transcript it keeps for itself in `camelCase`.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct CompactMetadata {
    pub(crate) trigger: Option<String>,
    #[serde(alias = "preTokens")]
    pub(crate) pre_tokens: Option<u64>,
    /// What the CLI says the conversation holds after it: the summary and
    /// what was kept, without the system prompt and tools the next request
    /// sends beside them.
    #[serde(alias = "postTokens")]
    pub(crate) post_tokens: Option<u64>,
}

/// An `assistant` or `user` line.
///
/// A complete message is folded in the same way whichever agent wrote it;
/// only the fragments of one need to be told apart — see [`StreamEvent`].
#[derive(Debug, Deserialize)]
pub(crate) struct Envelope {
    pub(crate) message: ApiMessage,
    /// The sub-agent call whose agent produced the message, where a sub-agent
    /// did. Read for what the message says about that agent — the model it
    /// answers with — and for nothing else.
    #[serde(default)]
    pub(crate) parent_tool_use_id: Option<String>,
    /// The CLI's own id for the sub-agent that produced the message, where
    /// one did: the `task_id` its `task_started` carries.
    #[serde(default)]
    pub(crate) agent_id: Option<String>,
    /// On a `user` line that carries a tool result: what the tool reported
    /// about itself, in a shape of the tool's own. Kept as a value because
    /// every tool shapes it differently — an object for most, a bare string
    /// for some — and a field that failed to parse would take the result with
    /// it.
    #[serde(default)]
    pub(crate) tool_use_result: Option<serde_json::Value>,
    /// On a `user` line that carries a tool result: why a call did not run
    /// to its end, and from 2.1.309 how its permission was settled, per call.
    /// The live stream carries it under this name; a transcript keeps only
    /// the decision, as `permissionDecision`, which the transcript reader
    /// puts here.
    #[serde(default)]
    pub(crate) tool_result_meta: Vec<ResultMeta>,
    /// On an `assistant` line: the id of the API request the message is the
    /// answer to, which is what a report to the provider names it by. Only
    /// the live stream carries it under this name.
    #[serde(default)]
    pub(crate) request_id: Option<String>,
    /// On an `assistant` line: set where the operator's interrupt stopped the
    /// message as it was written. Recorded from Claude Code 2.1.285, whose
    /// closing `result` then counts none of the message's tokens.
    #[serde(default)]
    pub(crate) aborted: bool,
    /// On an `assistant` line the CLI wrote itself after a request failed:
    /// the kind of failure. `rate_limit` names the API's 429, which a spent
    /// plan window answers with and so does a server limiting requests.
    #[serde(default)]
    pub(crate) error: Option<String>,
    /// On the same line, the API's own name for the failure —
    /// `usage_limit_reached` when a plan's window is spent.
    #[serde(rename = "apiError", default)]
    pub(crate) api_error: Option<String>,
}

/// Why one tool call did not run, as the CLI says beside its result.
#[derive(Debug, Deserialize)]
pub(crate) struct ResultMeta {
    pub(crate) id: Option<String>,
    /// `user-rejected` for a call cut off by an interrupt, `permission-rule`
    /// for one refused over the control channel, as recorded from 2.1.278 and
    /// 2.1.285. Recorded from 2.1.309, `permission-rule` also marks a call the
    /// CLI's own rules refused and one a `PreToolUse` hook blocked, and no
    /// call that ran, a tool's own error included.
    #[serde(default)]
    pub(crate) non_execution_kind: Option<String>,
    /// How the call's permission was settled, from 2.1.309: `decision` is
    /// `accept` or `reject`, beside who settled it.
    #[serde(default)]
    pub(crate) permission_decision: Option<PermissionDecision>,
    /// Who refused the call, where the CLI names it: `auto_mode` for its
    /// auto-mode classifier, as recorded from 2.1.358.
    #[serde(default)]
    pub(crate) refused_by: Option<String>,
}

/// How the CLI settled whether a call may run, as it says beside the call's
/// result on the live stream and in the transcript's `permissionDecision`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PermissionDecision {
    /// `accept` or `reject`.
    #[serde(default)]
    pub(crate) decision: Option<String>,
    /// Who settled it: `user_reject` or `user_temporary` for the operator,
    /// `config` for the CLI's own settings and checks, `hook` for a hook.
    #[serde(default)]
    pub(crate) source: Option<String>,
    /// What in `source` settled it — `rule`, `classifier`, `hook`, `mode` —
    /// spelled `reasonType` in a transcript.
    #[serde(default, alias = "reasonType")]
    pub(crate) reason_type: Option<String>,
}

/// Who refused a call the CLI did not run, as the CLI says beside the
/// refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefusedBy {
    /// The CLI's auto-mode classifier.
    AutoMode,
    /// A permission rule the CLI was started with: its settings, or an
    /// argument such as `--disallowedTools`.
    Rule,
    /// A `PreToolUse` hook.
    Hook,
    /// The operator, over the control channel.
    Operator,
}

impl RefusedBy {
    /// Who a `permission_denied`'s `decision_reason_type`, or a decision's
    /// `reason_type`, names; nobody where it is one this reading does not
    /// know, such as `other`.
    pub(crate) fn of_reason_type(kind: &str) -> Option<Self> {
        match kind {
            "classifier" => Some(Self::AutoMode),
            "rule" => Some(Self::Rule),
            "hook" => Some(Self::Hook),
            _ => None,
        }
    }
}

impl ResultMeta {
    /// Whether this says the call did not run because it was not allowed to:
    /// refused by the operator, by a rule or by a hook.
    pub(crate) fn refused(&self) -> bool {
        let rejected = self
            .permission_decision
            .as_ref()
            .and_then(|settled| settled.decision.as_deref())
            == Some("reject");
        match self.non_execution_kind.as_deref() {
            Some("permission-rule" | "automode-blocked") => true,
            Some(_) => false,
            None => rejected,
        }
    }

    /// Who refused the call, where this says it was refused and by whom.
    pub(crate) fn refused_by(&self) -> Option<RefusedBy> {
        if !self.refused() {
            return None;
        }
        if self.refused_by.as_deref() == Some("auto_mode")
            || self.non_execution_kind.as_deref() == Some("automode-blocked")
        {
            return Some(RefusedBy::AutoMode);
        }
        let settled = self.permission_decision.as_ref()?;
        match settled.source.as_deref() {
            Some("user_reject") => Some(RefusedBy::Operator),
            Some("hook") => Some(RefusedBy::Hook),
            _ => settled
                .reason_type
                .as_deref()
                .and_then(RefusedBy::of_reason_type),
        }
    }
}

/// Whether `text` is the note the CLI writes into the conversation, as a user
/// turn of its own, where the operator's interrupt stopped a request:
/// `[Request interrupted by user]`, or the same words with ` for tool use]`.
/// The CLI writes it, unmarked, to its transcripts as well as its stream.
pub(crate) fn is_interrupt_note(text: &str) -> bool {
    text.starts_with("[Request interrupted by user")
}

/// Whether `content`, a user turn's, holds the note [`is_interrupt_note`]
/// reads, as a block of its own: what [`Envelope::says_interrupted`] reads
/// off a message, for a reader that has the content before the message.
pub(crate) fn says_interrupted(content: Option<&Content>) -> bool {
    let Some(Content::Blocks(blocks)) = content else {
        return false;
    };
    blocks.iter().any(|block| match block {
        Block::Text { text } => is_interrupt_note(text),
        Block::ToolUse { .. }
        | Block::ToolResult { .. }
        | Block::Thinking { .. }
        | Block::Image { .. }
        | Block::Other => false,
    })
}

impl Envelope {
    /// Whether this is the note the CLI writes into the conversation where
    /// the operator's interrupt stopped the request in flight:
    /// `[Request interrupted by user]` while a reply was written, and the
    /// same words with ` for tool use]` while a call ran, as recorded from
    /// 2.1.285 and 2.1.292.
    pub(crate) fn says_interrupted(&self) -> bool {
        says_interrupted(self.message.content.as_ref())
    }

    /// The words the CLI wrote where a plan's usage limit stopped a request,
    /// if this line is that note: `You've hit your session limit · resets
    /// 11:10pm (Europe/Berlin)`.
    ///
    /// Read from the API's name for the failure the CLI puts on the line
    /// (`usage_limit_reached`) and, for a release that names none, from the
    /// opening words of a message no model wrote — the transcripts of 2.1.292
    /// carry both. The kind of failure beside it (`rate_limit`) is not enough:
    /// Claude Code 2.1.317 gives it to every 429, among them the one it words
    /// "Server is temporarily limiting requests (not your usage limit)", which
    /// is a request that failed and not a window spent.
    pub(crate) fn usage_limit(&self) -> Option<String> {
        let Some(Content::Blocks(blocks)) = &self.message.content else {
            return None;
        };
        let text = blocks.iter().find_map(|block| match block {
            Block::Text { text } => Some(text.clone()),
            Block::ToolUse { .. }
            | Block::ToolResult { .. }
            | Block::Thinking { .. }
            | Block::Image { .. }
            | Block::Other => None,
        })?;
        let named = self.api_error.as_deref() == Some("usage_limit_reached");
        let written_by_the_cli =
            self.message.model.as_deref() == Some("<synthetic>") && is_usage_limit_text(&text);
        (named || written_by_the_cli).then_some(text)
    }

    /// Whether the call `id` did not run to its end because the operator
    /// stopped the turn it was in.
    pub(crate) fn interrupted(&self, id: &str) -> bool {
        self.tool_result_meta.iter().any(|meta| {
            meta.id.as_deref() == Some(id)
                && meta.non_execution_kind.as_deref() == Some("user-rejected")
        })
    }

    /// Whether this line says call `id` was not allowed to run.
    pub(crate) fn refused(&self, id: &str) -> bool {
        self.tool_result_meta
            .iter()
            .any(|meta| meta.id.as_deref() == Some(id) && meta.refused())
    }

    /// Who this line says refused call `id`, where it says.
    pub(crate) fn refused_by(&self, id: &str) -> Option<RefusedBy> {
        self.tool_result_meta
            .iter()
            .filter(|meta| meta.id.as_deref() == Some(id))
            .find_map(ResultMeta::refused_by)
    }

    /// Whether the tool this line answers started work that carries on after
    /// the call returned: a sub-agent the CLI ran in the background, whose
    /// end the CLI reports later as a `system`/`task_notification`.
    pub(crate) fn launched_in_background(&self) -> bool {
        self.tool_use_result
            .as_ref()
            .and_then(|result| result.get("status"))
            .and_then(serde_json::Value::as_str)
            == Some("async_launched")
    }

    /// The CLI's own id for the sub-agent the call this line answers spawned,
    /// or set to work again by a message after it had finished.
    pub(crate) fn agent_at_work(&self) -> Option<&str> {
        let report = self.tool_use_result.as_ref()?;
        report
            .get("resumedAgentId")
            .or_else(|| report.get("agentId"))?
            .as_str()
    }
}

/// Whether `text` opens the way the CLI words a spent usage limit.
pub(crate) fn is_usage_limit_text(text: &str) -> bool {
    text.starts_with("You've hit your ")
}

/// What a file tool — `Edit`, `Write` — reports about itself beside its
/// result, as recorded from Claude Code 2.1.278 and read in the CLI's own
/// transcripts of 2.1.27x–2.1.281.
///
/// Every field the bridge reads is optional or defaulted except the patch's
/// own: a report missing one of those is not read at all, and the change is
/// shown by its counts rather than by a diff with a hole in it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileReport {
    /// The file, as an absolute path.
    #[serde(default)]
    pub(crate) file_path: Option<String>,
    /// `create` or `update` on a `Write`; absent on an `Edit`.
    #[serde(rename = "type", default)]
    pub(crate) kind: Option<String>,
    /// What a `Write` left in the file.
    #[serde(default)]
    pub(crate) content: Option<String>,
    /// What the file held before a `Write` over it, with its `\r`s taken
    /// off. `None` on a created file, and on one past 10 MiB, which the CLI
    /// neither diffs nor sends back.
    #[serde(default)]
    pub(crate) original_file: Option<String>,
    /// The CLI's diff of the file before the call against the file after it,
    /// with three lines of context. Empty for a file that was created.
    #[serde(default)]
    pub(crate) structured_patch: Vec<PatchHunk>,
}

/// What the `Bash` tool reports about itself beside its result, as read in
/// the CLI's own transcripts of 2.1.27x–2.1.281 and recorded live from
/// 2.1.281.
///
/// It never carries the status the command exited with. What it carries is
/// what decides whether a success can be read as one: a command that was
/// interrupted, moved to the background, or whose non-zero status the CLI
/// read as a success of its own accord (`grep` finding nothing) all come back
/// as successes. `interrupted` is required so that a report of another tool is
/// not read as this one.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShellReport {
    pub(crate) interrupted: bool,
    /// The CLI's reading of a status it did not treat as a failure:
    /// `No matches found`, `Files differ`.
    #[serde(default)]
    pub(crate) return_code_interpretation: Option<String>,
    /// Set where the command went on running in the background, so the
    /// result is of its launch and not of its end.
    #[serde(default)]
    pub(crate) background_task_id: Option<String>,
    /// Set where the output was too large to hand the model whole: the CLI
    /// wrote it to this file and the result carries only its first part.
    #[serde(default)]
    pub(crate) persisted_output_path: Option<String>,
    /// How many bytes the CLI wrote to that file, which is what tells the
    /// file it wrote from one that has since changed.
    #[serde(default)]
    pub(crate) persisted_output_size: Option<u64>,
    /// Set by Niobe's own hook, where it trimmed the output the model read:
    /// the file it wrote the whole of it to. Not the CLI's: the hook adds it
    /// to the result it hands back, and the CLI passes it through.
    #[serde(default)]
    pub(crate) niobe_raw_output_path: Option<String>,
    /// How many bytes the hook wrote to that file.
    #[serde(default)]
    pub(crate) niobe_raw_output_size: Option<u64>,
}

/// One hunk of a [`FileReport`]: a unified diff's `@@` header and the lines
/// under it, each still carrying its ` `, `-` or `+`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PatchHunk {
    pub(crate) old_start: u64,
    pub(crate) old_lines: u64,
    pub(crate) new_start: u64,
    pub(crate) new_lines: u64,
    pub(crate) lines: Vec<String>,
}

/// The message itself.
#[derive(Debug, Deserialize)]
pub(crate) struct ApiMessage {
    pub(crate) content: Option<Content>,
    /// The model that answered, on an `assistant` message.
    #[serde(default)]
    pub(crate) model: Option<String>,
    /// The API's id for an `assistant` message, which every line the CLI
    /// splits one response over repeats, and its `message_start` names.
    #[serde(default)]
    pub(crate) id: Option<String>,
    /// On an `assistant` line: the message's counts as they stood when the
    /// line was written — a snapshot, not what the message finished at. See
    /// `translate.rs` for when it is all there is.
    #[serde(default)]
    pub(crate) usage: Option<Usage>,
}

/// A message's content, which the CLI writes as a bare string for a plain turn
/// and as blocks for anything else.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum Content {
    Text(String),
    Blocks(Vec<Block>),
}

/// One content block.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Block {
    Text {
        #[serde(default)]
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        #[serde(default)]
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        content: Option<Content>,
        is_error: Option<bool>,
    },
    /// The model's thinking, where the CLI carries its words: empty where it
    /// carries only the signature, and otherwise a line such as the one
    /// saying what the model will look at next, which the CLI shows.
    Thinking {
        #[serde(default)]
        thinking: String,
    },
    /// An image, as a tool's result carries a picture file the agent read:
    /// its `source` is `{type: "base64", media_type, data}` as recorded from
    /// 2.1.358. Kept as a value, so a source of another shape leaves the
    /// image unread rather than failing the message it is in.
    Image {
        #[serde(default)]
        source: Option<serde_json::Value>,
    },
    /// Redacted thinking and the rest: blocks with no place in the
    /// transcript, kept as a variant so that they parse rather than failing
    /// the message they are in.
    #[serde(other)]
    Other,
}

impl Block {
    /// The bytes of the image this block is, where it is one carried as
    /// base64 no longer than `most` characters.
    pub(crate) fn image_bytes(&self, most: usize) -> Option<Vec<u8>> {
        let Block::Image {
            source: Some(source),
        } = self
        else {
            return None;
        };
        if source.get("type").and_then(serde_json::Value::as_str) != Some("base64") {
            return None;
        }
        let data = source.get("data").and_then(serde_json::Value::as_str)?;
        niobe_core::base64::decode(data, most)
    }
}

/// A `stream_event` line.
#[derive(Debug, Deserialize)]
pub(crate) struct StreamEvent {
    pub(crate) event: StreamBody,
    pub(crate) parent_tool_use_id: Option<String>,
}

/// What a `stream_event` carries.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum StreamBody {
    MessageStart {
        message: StartMessage,
    },
    MessageDelta {
        usage: Option<Usage>,
    },
    ContentBlockDelta {
        delta: Delta,
    },
    #[serde(other)]
    Other,
}

/// The head of a message: the only place the model it runs on is named, and
/// on the live stream the only place its speed is.
#[derive(Debug, Deserialize)]
pub(crate) struct StartMessage {
    pub(crate) model: Option<String>,
    /// The API's id for the message, which its `assistant` lines repeat.
    #[serde(default)]
    pub(crate) id: Option<String>,
    pub(crate) usage: Option<Usage>,
}

impl StartMessage {
    /// Whether the message is served in fast mode.
    pub(crate) fn fast(&self) -> bool {
        self.usage.as_ref().is_some_and(Usage::fast)
    }
}

/// A fragment of one content block.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Delta {
    TextDelta {
        text: String,
    },
    /// Thinking, signatures and the JSON of a tool call's arguments as it is
    /// typed: fragments with nowhere to go in the transcript.
    #[serde(other)]
    Other,
}

/// Token counts, as every message and every turn reports them.
#[derive(Debug, Default, Clone, Deserialize)]
pub(crate) struct Usage {
    #[serde(default, deserialize_with = "count")]
    pub(crate) input_tokens: u64,
    #[serde(default, deserialize_with = "count")]
    pub(crate) output_tokens: u64,
    #[serde(default, deserialize_with = "count")]
    pub(crate) cache_read_input_tokens: u64,
    #[serde(default, deserialize_with = "count")]
    pub(crate) cache_creation_input_tokens: u64,
    pub(crate) cache_creation: Option<CacheCreation>,
    /// The API requests the message took, each with its own counts. Read for
    /// the split of the cache writes by lifetime, which Claude Code 2.1.278
    /// puts here and not beside the total on a `message_delta`, and for the
    /// prompt of the last request, which the total sums with the others.
    ///
    /// Written as `null` on a message the CLI wrote itself, which took no
    /// request: 80 such records, from 2.1.241 to 2.1.278, stood in the
    /// transcripts on the machine this was written on, and reading the `null`
    /// as an error lost the message the operator had been shown.
    #[serde(default, deserialize_with = "none_as_empty")]
    pub(crate) iterations: Vec<Iteration>,
    /// `"fast"` for a request the API served in fast mode, which it bills at
    /// a multiple of the standard rates, and `"standard"` otherwise — every
    /// recorded message says `"standard"`, including one sent while the
    /// session's `fast_mode_state` read `on`. The API documents both values.
    /// On the live stream it is on `message_start`, never on `message_delta`.
    pub(crate) speed: Option<String>,
}

impl Usage {
    /// Whether the request was served in fast mode.
    pub(crate) fn fast(&self) -> bool {
        self.speed.as_deref() == Some("fast")
    }

    /// The counts of a message whose `message_start` said `self` and whose
    /// `message_delta` says `delta`: the delta's, but for a prompt count it
    /// gives as nothing, which is the start's.
    ///
    /// The API counts the prompt when the message starts and the output as
    /// it ends, and a `message_delta` is not bound to repeat the prompt: the
    /// stand-in API `api-errors.jsonl` was recorded against sent
    /// `{"output_tokens":5}` alone, the CLI passed it on so, and its `result`
    /// still billed the 10 input tokens the start had counted. The CLI keeps
    /// a start's count where the delta's is zero, so the same is done here;
    /// the output, which only the end knows whole, is always the delta's.
    pub(crate) fn completed_by(&self, delta: &Usage) -> Usage {
        let either = |end: u64, start: u64| if end > 0 { end } else { start };
        Usage {
            input_tokens: either(delta.input_tokens, self.input_tokens),
            output_tokens: delta.output_tokens,
            cache_read_input_tokens: either(
                delta.cache_read_input_tokens,
                self.cache_read_input_tokens,
            ),
            cache_creation_input_tokens: either(
                delta.cache_creation_input_tokens,
                self.cache_creation_input_tokens,
            ),
            // The start's split is of its first request alone. Where the
            // delta splits its writes per request instead, the start's would
            // win over those in `cache_write_1h` and give the whole
            // message's writes the first request's lifetime.
            cache_creation: match (&delta.cache_creation, delta.splits_requests()) {
                (Some(split), _) => Some(split.clone()),
                (None, true) => None,
                (None, false) => self.cache_creation.clone(),
            },
            iterations: match delta.iterations.is_empty() {
                true => self.iterations.clone(),
                false => delta.iterations.clone(),
            },
            speed: delta.speed.clone().or_else(|| self.speed.clone()),
        }
    }
}

/// A token count, where `null` is one nobody reported: the API's schema
/// lets a count be `null`, and a gateway in front of it writes one so. Read
/// as an error, it lost the whole message — a reply the operator never saw,
/// or a `result` and with it the end of the turn — over one figure. A count
/// left out is read the same way already.
fn count<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<u64>::deserialize(deserializer)?.unwrap_or_default())
}

/// A list the CLI writes as `null` where it has nothing in it.
fn none_as_empty<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

impl Usage {
    /// Every prompt token of the last API request the message took: its
    /// uncached input, cache reads and cache writes.
    ///
    /// The last iteration where the CLI lists them, because the total beside
    /// them sums every request of the message and no prompt that size was
    /// ever sent; the total where it lists none, which is then one request.
    pub(crate) fn last_prompt(&self) -> u64 {
        let (input, read, write) = match self.iterations.last() {
            Some(last) => (
                last.input_tokens,
                last.cache_read_input_tokens,
                last.cache_creation_input_tokens,
            ),
            None => (
                self.input_tokens,
                self.cache_read_input_tokens,
                self.cache_creation_input_tokens,
            ),
        };
        input.saturating_add(read).saturating_add(write)
    }

    /// The API requests the message took, each with its own counts, where
    /// its iterations account for every token of its totals; the message
    /// whole, as one request, where they do not.
    ///
    /// A provider bills a long-context rate on one request's own prompt, so
    /// a message of two 150K requests priced as its 300K sum would be priced
    /// past a 200K threshold that neither request crossed. Iterations that
    /// do not add up to the totals, or whose lifetimes do not add up to the
    /// split the totals give, say something else than this reading of them,
    /// and the message is left as the CLI summed it.
    pub(crate) fn requests(&self) -> Vec<Usage> {
        if self.iterations.len() < 2 {
            return vec![self.clone()];
        }
        let split = self.cache_write_1h();
        let requests: Vec<Usage> = self
            .iterations
            .iter()
            .map(|iteration| Usage {
                input_tokens: iteration.input_tokens,
                output_tokens: iteration.output_tokens,
                cache_read_input_tokens: iteration.cache_read_input_tokens,
                cache_creation_input_tokens: iteration.cache_creation_input_tokens,
                // A request that wrote nothing bought nothing for any
                // lifetime, which is a split of its writes where the message
                // has one.
                cache_creation: iteration.cache_creation.clone().or_else(|| {
                    (split.is_some() && iteration.cache_creation_input_tokens == 0)
                        .then(CacheCreation::default)
                }),
                iterations: Vec::new(),
                speed: self.speed.clone(),
            })
            .collect();
        let sum =
            |count: fn(&Usage) -> u64| requests.iter().map(count).fold(0u64, u64::saturating_add);
        let adds_up = sum(|r| r.input_tokens) == self.input_tokens
            && sum(|r| r.output_tokens) == self.output_tokens
            && sum(|r| r.cache_read_input_tokens) == self.cache_read_input_tokens
            && sum(|r| r.cache_creation_input_tokens) == self.cache_creation_input_tokens;
        let split_adds_up = match split {
            None => true,
            Some(hour) => {
                requests.iter().all(|r| r.cache_creation.is_some())
                    && sum(|r| r.cache_write_1h().unwrap_or_default()) == hour
            }
        };
        match adds_up && split_adds_up {
            true => requests,
            false => vec![self.clone()],
        }
    }

    /// Whether any request the message took says how its writes split by
    /// lifetime.
    fn splits_requests(&self) -> bool {
        self.iterations
            .iter()
            .any(|iteration| iteration.cache_creation.is_some())
    }

    /// Of the cache writes, the ones bought for an hour rather than for the
    /// default five minutes. `None` where the CLI reported no split, beside
    /// the total or in any iteration.
    ///
    /// The split beside the total wins where there is one; otherwise it is
    /// summed over the iterations. Reading only the first would price every
    /// one-hour write on a 2.1.278 `message_delta` as a five-minute one — in
    /// the session recorded on 19 September 2026, every cache write it made.
    pub(crate) fn cache_write_1h(&self) -> Option<u64> {
        match &self.cache_creation {
            Some(split) => Some(split.ephemeral_1h_input_tokens),
            None => self
                .iterations
                .iter()
                .filter_map(|iteration| iteration.cache_creation.as_ref())
                .fold(None, |sum: Option<u64>, split| {
                    Some(
                        sum.unwrap_or(0)
                            .saturating_add(split.ephemeral_1h_input_tokens),
                    )
                }),
        }
    }
}

/// One API request of a message, as its `usage` lists them.
#[derive(Debug, Default, Clone, Deserialize)]
pub(crate) struct Iteration {
    #[serde(default, deserialize_with = "count")]
    pub(crate) input_tokens: u64,
    #[serde(default, deserialize_with = "count")]
    pub(crate) output_tokens: u64,
    #[serde(default, deserialize_with = "count")]
    pub(crate) cache_read_input_tokens: u64,
    #[serde(default, deserialize_with = "count")]
    pub(crate) cache_creation_input_tokens: u64,
    pub(crate) cache_creation: Option<CacheCreation>,
}

/// How the cache writes of a message split by lifetime.
#[derive(Debug, Default, Clone, Deserialize)]
pub(crate) struct CacheCreation {
    #[serde(default, deserialize_with = "count")]
    pub(crate) ephemeral_1h_input_tokens: u64,
}

/// A `rate_limit_event`: how much of the plan's metered windows is gone.
///
/// The message also carries `status`, `rateLimitType` and `resetsAt`, which
/// are not read: they restate the window the CLI happens to be closest to, and
/// a status word nothing draws would widen the shared vocabulary for a figure
/// no pane shows. The windows, the overage flag, and whether overage is
/// allowed and why not, are.
#[derive(Debug, Deserialize)]
pub(crate) struct RateLimit {
    pub(crate) rate_limit_info: Option<RateLimitInfo>,
}

/// The body of a `rate_limit_event`.
#[derive(Debug, Deserialize)]
pub(crate) struct RateLimitInfo {
    #[serde(rename = "unifiedWindows")]
    pub(crate) unified_windows: Option<UnifiedWindows>,
    /// Whether the plan has started spending beyond its flat fee. Absent on a
    /// CLI version that does not report it, which is read as "did not say"
    /// rather than as a promise that nothing extra is being charged.
    #[serde(rename = "isUsingOverage", default, deserialize_with = "lenient_flag")]
    pub(crate) is_using_overage: bool,
    /// Whether the plan may spend beyond its fee: `allowed`, `allowed_warning`
    /// or `rejected` in Claude Code 2.1.309's own schema. Empty where the CLI
    /// did not say, or said it in a shape this does not read.
    #[serde(rename = "overageStatus", default, deserialize_with = "lenient_text")]
    pub(crate) overage_status: String,
    /// Why overage is refused, from the CLI's own list (`out_of_credits`,
    /// `overage_not_provisioned`, `org_level_disabled` and the rest). Empty
    /// where it gave none.
    #[serde(
        rename = "overageDisabledReason",
        default,
        deserialize_with = "lenient_text"
    )]
    pub(crate) overage_disabled_reason: String,
}

/// The two windows a plan is metered against.
#[derive(Debug, Deserialize)]
pub(crate) struct UnifiedWindows {
    pub(crate) five_hour: Option<Window>,
    pub(crate) seven_day: Option<Window>,
}

/// One window: how much of it is gone, and when it starts over.
#[derive(Debug, Deserialize)]
pub(crate) struct Window {
    /// The share used, 0–1. Absent from a window the CLI named without
    /// measuring, which is a window this bridge reports nothing for.
    pub(crate) utilization: Option<f64>,
    #[serde(rename = "resetsAt", default, deserialize_with = "lenient_seconds")]
    pub(crate) resets_at: Option<u64>,
}

/// A string where there is one, and nothing where there is a number, a null or
/// no field at all: a figure no pane depends on is not worth losing the whole
/// message over.
fn lenient_text<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_str().unwrap_or_default().to_owned())
}

/// A boolean where there is one, and false where there is anything else.
fn lenient_flag<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_bool().unwrap_or(false))
}

/// A whole number of seconds where there is one, a fractional one cut to its
/// whole seconds, and nothing where there is anything else.
fn lenient_seconds<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .map(|seconds| seconds as u64)
    }))
}

/// A whole number where there is one, and nothing where there is anything
/// else: a count that cannot be read is not worth losing the whole line over.
fn lenient_count<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(serde_json::Value::deserialize(deserializer)?.as_u64())
}

/// A `control_request`: the CLI asking Niobe to decide something.
///
/// `request_id` is what an answer is addressed to, and it is the CLI's own id
/// rather than the tool call's: the two are carried separately because one
/// call can be asked about more than once across a resumed session.
#[derive(Debug, Deserialize)]
pub(crate) struct ControlRequest {
    pub(crate) request_id: Option<String>,
    pub(crate) request: Option<ControlBody>,
}

/// A `control_cancel_request`: the `control_request` of this id is no
/// longer waiting on an answer.
#[derive(Debug, Deserialize)]
pub(crate) struct CancelRequest {
    pub(crate) request_id: Option<String>,
}

/// What a `control_request` is asking.
#[derive(Debug, Deserialize)]
pub(crate) struct ControlBody {
    pub(crate) subtype: Option<String>,
    pub(crate) tool_name: Option<String>,
    pub(crate) tool_use_id: Option<String>,
    pub(crate) input: Option<serde_json::Value>,
    /// Why the CLI is asking, in its words: a command it could not check, a
    /// path it would not read on its own. Recorded on Claude Code 2.1.278.
    pub(crate) decision_reason: Option<String>,
    /// The file a path-guarded call was stopped at, where the CLI named one.
    pub(crate) blocked_path: Option<String>,
    /// What the call's subject is, where the CLI says: for a skill, the
    /// skill's own description. Recorded on Claude Code 2.1.327.
    pub(crate) description: Option<String>,
    /// Whether the CLI offers no answer to keep for this ask: one would
    /// allow more than the ask, as for a skill whose hooks run commands for
    /// the rest of the session, or the ask comes from a run a plugin
    /// started. Recorded on Claude Code 2.1.333; absent is not said.
    pub(crate) suppress_always_allow_rule: Option<bool>,
}

/// A `control_response`: the CLI answering a request Niobe made.
///
/// Every one of these answers something this side asked — the CLI's own
/// questions arrive as `control_request` and are answered the other way — so a
/// failure here is a request of Niobe's that did not take effect.
#[derive(Debug, Deserialize)]
pub(crate) struct ControlResponse {
    pub(crate) response: Option<ControlOutcome>,
}

/// How a request Niobe made ended.
#[derive(Debug, Deserialize)]
pub(crate) struct ControlOutcome {
    pub(crate) subtype: Option<String>,
    /// The request this answers, as Niobe addressed it.
    pub(crate) request_id: Option<String>,
    pub(crate) error: Option<String>,
    /// What a request that succeeded answered with: the answers to
    /// `initialize` and to `generate_session_title` carry what Niobe reads.
    pub(crate) response: Option<ControlAnswer>,
}

/// The body of a successful answer.
///
/// The answer to `initialize` also says who is signed in, which output styles
/// there are and the process's id. Of the account only the plan's name is
/// read: who is signed in is the CLI's business, and the rest arrives again
/// on `init`.
#[derive(Debug, Deserialize)]
pub(crate) struct ControlAnswer {
    /// The account the CLI is signed in with, in the answer to `initialize`.
    pub(crate) account: Option<Account>,
    /// The settings in force, in the answer to `get_settings`.
    pub(crate) applied: Option<Applied>,
    /// Every slash command the CLI runs, as it stood when it answered.
    pub(crate) commands: Option<Vec<Command>>,
    /// Every model the signed-in account can run the session on, in the order
    /// the CLI's own picker lists them. Recorded from Claude Code 2.1.288 on a
    /// Max login: its aliases (`default`, `opus`, `fable`, …) and the exact
    /// releases beside them. Nothing else carries the list.
    pub(crate) models: Option<Vec<Model>>,
    /// Why `/fast` will not switch fast mode on in this process, where it
    /// will not. Claude Code 2.1.282 says `sdk_opt_in_required` over
    /// stream-json and answers the command with a refusal.
    pub(crate) fast_mode_disabled_reason: Option<String>,
    /// Every MCP server the CLI configured, with why one failed, the scope it
    /// was found in, its configuration and its tools: the answer to
    /// `mcp_status`, recorded from Claude Code 2.1.292.
    #[serde(rename = "mcpServers")]
    pub(crate) mcp_servers: Option<Vec<McpServerStatus>>,
    /// The answer to a `side_question`. Recorded from Claude Code 2.1.358
    /// against a stand-in API: `{"response":"…","synthetic":false}`, after a
    /// `control_request_progress` line saying it `started`; asked while a
    /// turn ran, it is answered whenever its own request finishes, the turn
    /// going on beside it.
    pub(crate) response: Option<String>,
    /// Whether the CLI wrote the side question's answer itself rather than
    /// its model — `(No answer available for this side question. …)` —
    /// which is no answer.
    pub(crate) synthetic: Option<bool>,
    /// The title `generate_session_title` made, or `null` where it made none.
    /// Recorded from Claude Code 2.1.288: `{"title":"Static file handler etag
    /// support"}` for a prompt about etags.
    pub(crate) title: Option<String>,
    /// Whether `rewind_files` can put the files back as they were before the
    /// prompt it names. Recorded from Claude Code 2.1.309, started with
    /// `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`: a dry run answers
    /// `{"canRewind":true,"filesChanged":["/abs/stats.py"],"insertions":0,
    /// "deletions":2}`, the rewind itself `{"canRewind":true,"skippedLinks":0}`.
    #[serde(rename = "canRewind")]
    pub(crate) can_rewind: Option<bool>,
    /// The files a dry run of `rewind_files` would put back, by absolute path.
    #[serde(rename = "filesChanged")]
    pub(crate) files_changed: Option<Vec<String>>,
    /// The lines a dry run of `rewind_files` would add back.
    pub(crate) insertions: Option<u64>,
    /// The lines a dry run of `rewind_files` would take out.
    pub(crate) deletions: Option<u64>,
    /// Why `rewind_files` cannot put the files back, where it cannot.
    pub(crate) error: Option<String>,
    /// How many of the files a rewind itself was to put back it left as they
    /// are, finding a link or another file that is not a regular one at the
    /// path, or a directory that no longer resolves where it did. Claude Code
    /// 2.1.310 documents it as set only on the rewind, never on a dry run,
    /// whose counts do not allow for it, and answers the rewind as done all
    /// the same.
    #[serde(rename = "skippedLinks")]
    pub(crate) skipped_links: Option<u64>,
    /// How much of each of the plan's usage windows is gone, from the
    /// claude.ai usage endpoint the CLI asks: the answer to `get_usage`.
    /// `null` where plan limits do not apply — an API key, Bedrock, Vertex —
    /// or the CLI could not read them. Recorded from Claude Code 2.1.322 on a
    /// Max login, before any turn.
    pub(crate) rate_limits: Option<PlanLimits>,
    /// What the context holds, by part, as the CLI counted it: the answer to
    /// `get_context_usage`. Recorded from Claude Code 2.1.358 before any turn:
    /// `{"id":"system_prompt","name":"System prompt","tokens":3053,
    /// "kind":"used"}`, then the tools, the MCP tools and their instructions,
    /// the agents, the memory files, the skills and the messages, each
    /// `used`, and the deferred tools, the autocompact buffer and the free
    /// space under other kinds.
    pub(crate) categories: Option<Vec<ContextCategory>>,
    /// The memory files the CLI loads with every prompt, each with its
    /// tokens, in the answer to `get_context_usage`.
    #[serde(rename = "memoryFiles")]
    pub(crate) memory_files: Option<Vec<MemoryFileUsage>>,
}

/// One part of the context in the answer to `get_context_usage`.
#[derive(Debug, Deserialize)]
pub(crate) struct ContextCategory {
    /// What the part is, in a word the CLI does not show (`system_prompt`,
    /// `messages`).
    pub(crate) id: Option<String>,
    /// The part as the CLI's `/context` names it (`System prompt`).
    pub(crate) name: Option<String>,
    /// Its tokens, as the CLI counted them.
    pub(crate) tokens: Option<u64>,
    /// `used` for a part the context holds; `deferred`, `buffer` and `free`
    /// for what it does not.
    pub(crate) kind: Option<String>,
}

/// One memory file in the answer to `get_context_usage`. Recorded from
/// Claude Code 2.1.358: `{"path":"/abs/AGENTS.md","type":"Project",
/// "tokens":57785}`.
#[derive(Debug, Deserialize)]
pub(crate) struct MemoryFileUsage {
    pub(crate) path: Option<String>,
    /// Where the CLI found it: `User`, `Project`, `AutoMem` were recorded.
    #[serde(rename = "type")]
    pub(crate) scope: Option<String>,
    pub(crate) tokens: Option<u64>,
}

/// The account in the answer to `initialize`. Recorded from Claude Code
/// 2.1.325 on a subscription login: `{"email":…,"organization":…,
/// "subscriptionType":"Claude Ultra","apiProvider":"firstParty"}`. The email
/// and organisation name the person signed in, and are not read.
#[derive(Debug, Deserialize)]
pub(crate) struct Account {
    /// The plan the sign-in is on, in the CLI's words; absent for a sign-in
    /// that is on none.
    #[serde(rename = "subscriptionType")]
    pub(crate) subscription_type: Option<String>,
    /// The API the session goes through, in the spellings a bill's
    /// [`ModelUsage::provider`] has: `firstParty` for Anthropic's own, and
    /// otherwise the cloud or gateway in between. Said before any turn,
    /// where a bill names it only with a turn's result.
    #[serde(rename = "apiProvider")]
    pub(crate) api_provider: Option<String>,
}

/// The settings in force, in the answer to `get_settings`. Recorded from
/// Claude Code 2.1.325: beside every source's settings it gives what they came
/// to, `{"model":"claude-opus-5-5","effort":"high",…}`, with the alias the
/// settings name (`opus`) resolved to the release it runs.
#[derive(Debug, Deserialize)]
pub(crate) struct Applied {
    /// The model the session runs on until it is told otherwise.
    pub(crate) model: Option<String>,
    /// How hard the model works on a turn until it is told otherwise, in
    /// the CLI's word for the level (`high`).
    pub(crate) effort: Option<String>,
}

/// The plan's windows as the answer to `get_usage` has them.
///
/// The answer carries a good deal more — per-model weekly buckets, a
/// breakdown by surface, the session's own cost — which nothing here reads:
/// the five-hour and seven-day windows are the ones `rate_limit_event`
/// reports during a turn, and so the ones a pane already draws.
#[derive(Debug, Deserialize)]
pub(crate) struct PlanLimits {
    /// `null` where no five-hour window is open: nothing was spent in the last
    /// five hours, and the endpoint gives no level for it.
    pub(crate) five_hour: Option<PlanWindow>,
    pub(crate) seven_day: Option<PlanWindow>,
    /// Whether the plan may spend beyond its fee.
    pub(crate) extra_usage: Option<ExtraUsage>,
}

/// One window in the answer to `get_usage`.
#[derive(Debug, Deserialize)]
pub(crate) struct PlanWindow {
    /// The share used in percent, 0–100 — not the 0–1 `rate_limit_event`
    /// carries: `12` where that event would say `0.12`.
    pub(crate) utilization: Option<f64>,
    /// When the window starts over, written `2026-11-17T22:59:59.788036+00:00`.
    pub(crate) resets_at: Option<String>,
}

/// Whether a plan may spend beyond its fee, in the answer to `get_usage`.
#[derive(Debug, Deserialize)]
pub(crate) struct ExtraUsage {
    pub(crate) is_enabled: Option<bool>,
    /// Why it may not, in the words `rate_limit_event`'s
    /// `overageDisabledReason` uses: `out_of_credits` was recorded.
    pub(crate) disabled_reason: Option<String>,
}

/// `conversation_reset`: the CLI dropped the conversation and started a new
/// one in the same process.
///
/// Recorded from Claude Code 2.1.282 after `/clear`, with `trigger: "clear"`,
/// the `session_id` of the conversation it dropped and a
/// `new_conversation_id`. That id is not the one the CLI goes on to call the
/// new conversation by — the next `init` names another — so nothing is read
/// off it: the `init` is what names the session.
#[derive(Debug, Deserialize)]
pub(crate) struct Reset {}

/// `tool_progress`: the CLI's word that something is still under way.
///
/// Recorded from Claude Code 2.1.287 as a heartbeat sent every thirty seconds
/// while a tool call runs, with `elapsed_time_seconds` and `heartbeat: true`.
/// Its `tool_use_id` is not the call's — it is the call's id with
/// `-heartbeat-<n>` after it — and its `parent_tool_use_id` is the call
/// itself rather than a sub-agent. The same type carries a sub-agent's request
/// being retried (`subagent_retry`), and, on a remote or container session, a
/// shell command's progress. None of it is read: it holds no tokens and no
/// cost, the shell times a running call off its own clock, and the CLI's own
/// SDK adapter drops the heartbeat and the retry too.
#[derive(Debug, Deserialize)]
pub(crate) struct Progress {}

/// `command_lifecycle`: where one of the operator's messages stands, by the
/// `uuid` it was sent with — `command_uuid`, as recorded from 2.1.323; the
/// line's own `uuid` is the line's — and a `state` of `queued`, `started`,
/// `completed` or `cancelled`.
///
/// Sent as a top-level `type`, not as a `system` subtype. Only what it says
/// of a message the CLI held, and what woke it to start one of its own, is read: a turn's start and end already arrive
/// as the stream's first event and the `result`, and a message the CLI
/// cancelled once it had started it ends its turn with an aborted `result`
/// that is read as the operator's stop. One it held and cancelled — a stop
/// cancels each queued behind the turn, as recorded from 2.1.333, before it
/// answers the interrupt — was never read. See [`crate::translate`] for what
/// holding one is.
#[derive(Debug, Deserialize)]
pub(crate) struct Lifecycle {
    pub(crate) command_uuid: Option<String>,
    pub(crate) state: Option<String>,
    /// On the `started` of a turn the CLI began on its own: what woke it.
    /// `loop_wakeup` for a wakeup the agent scheduled with `ScheduleWakeup`,
    /// as recorded from 2.1.358, beside the `scheduled_for` it was set for.
    #[serde(default)]
    pub(crate) wakeup_source: Option<String>,
}

/// `prompt_suggestion`: what the CLI's model guesses the operator types
/// next, a few words long.
///
/// Recorded from Claude Code 2.1.333, a second or so after the `result` of
/// every turn but the session's first, with `uuid`, `session_id` and
/// `written_at` beside it, none of which is read. The CLI makes it with a
/// request of its own on the session's model, which its running totals count
/// and the next `result` reports.
#[derive(Debug, Deserialize)]
pub(crate) struct Suggestion {
    pub(crate) suggestion: Option<String>,
}

/// The `result` line that closes a turn.
///
/// Its numbers are the CLI's own running totals for the session, not the
/// turn's: see [`crate::translate`], which is where that costs something.
#[derive(Debug, Deserialize)]
pub(crate) struct Outcome {
    pub(crate) subtype: Option<String>,
    #[serde(default)]
    pub(crate) is_error: bool,
    pub(crate) usage: Option<Usage>,
    #[serde(rename = "modelUsage", default)]
    pub(crate) model_usage: std::collections::BTreeMap<String, ModelUsage>,
    #[serde(default, deserialize_with = "cost")]
    pub(crate) total_cost_usd: Option<Cost>,
    #[serde(default)]
    pub(crate) permission_denials: Vec<Denial>,
    pub(crate) result: Option<String>,
    /// Why the turn ended, where the CLI says so apart from `result` — a
    /// budget it stopped on says it here and leaves `result` out.
    #[serde(default)]
    pub(crate) errors: Vec<String>,
    /// How the turn came to an end: `completed`, or `aborted_tools` and
    /// `aborted_streaming` for a turn an interrupt stopped while a call ran
    /// and while a reply was being written, as recorded from 2.1.285.
    pub(crate) terminal_reason: Option<String>,
    /// How many of the operator's prompts the CLI still holds queued as this
    /// turn ends: sent while it ran and not taken into it, each started as a
    /// turn of its own once this end is written. Absent where the CLI does
    /// not say, and read as nothing where it is not a whole number.
    #[serde(default, deserialize_with = "lenient_count")]
    pub(crate) queued_turn_count: Option<u64>,
    /// How many requests the turn made of the model: none for a command the
    /// CLI answers itself, such as `/clear`. Absent where the CLI does not
    /// say, and read as nothing where it is not a whole number.
    #[serde(default, deserialize_with = "lenient_count")]
    pub(crate) num_turns: Option<u64>,
}

impl Outcome {
    /// Whether the turn ended because it was interrupted, which is how the
    /// operator stops one.
    pub(crate) fn interrupted(&self) -> bool {
        self.terminal_reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with("aborted"))
    }
}

/// What one model has cost the session so far.
#[derive(Debug, Deserialize)]
pub(crate) struct ModelUsage {
    #[serde(rename = "inputTokens", default, deserialize_with = "count")]
    pub(crate) input_tokens: u64,
    #[serde(rename = "outputTokens", default, deserialize_with = "count")]
    pub(crate) output_tokens: u64,
    #[serde(rename = "cacheReadInputTokens", default, deserialize_with = "count")]
    pub(crate) cache_read_input_tokens: u64,
    #[serde(
        rename = "cacheCreationInputTokens",
        default,
        deserialize_with = "count"
    )]
    pub(crate) cache_creation_input_tokens: u64,
    #[serde(rename = "costUSD", default, deserialize_with = "cost")]
    pub(crate) cost_usd: Option<Cost>,
    /// `"list"` where the figure was computed from published prices rather
    /// than billed. A subscription plan reports exactly that.
    #[serde(rename = "costBasis")]
    pub(crate) cost_basis: Option<String>,
    /// The model id the messages billed here name. It differs from the key
    /// when the key carries the context window — `claude-opus-5[1m]` over
    /// messages that say `claude-opus-5`.
    #[serde(rename = "canonicalModel")]
    pub(crate) canonical_model: Option<String>,
    /// The API that served the model: `firstParty` for Anthropic's own, and
    /// otherwise the cloud or gateway in between — `bedrock`, `vertex`,
    /// `foundry`, `gateway` and the rest of the CLI's list.
    pub(crate) provider: Option<String>,
    /// The size of the model's context window in tokens, as the CLI knows it
    /// for the id this entry is keyed by.
    #[serde(rename = "contextWindow")]
    pub(crate) context_window: Option<u64>,
}

/// The most one of the CLI's running totals can be and still be a bill, in
/// USD.
///
/// At the dearest output rate the price table holds, $55 per million tokens,
/// doubled for fast mode, a million dollars is some nine billion output
/// tokens: years of a model writing without a pause, in one session. A figure
/// past it is no session's spend, and a figure like `1e308` drawn as dollars,
/// or two of them summed to infinity, is worse than none.
pub(crate) const MOST_A_SESSION_COSTS_USD: f64 = 1_000_000.0;

/// A cost the CLI stated, as it stated it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Cost {
    /// An amount in USD that a bill can be: finite, not below nothing and not
    /// past [`MOST_A_SESSION_COSTS_USD`].
    Said(f64),
    /// What stood where the cost goes, as written, where no bill can be it.
    Unmeant(String),
}

impl Cost {
    /// The amount, where it is one a bill can be.
    pub(crate) fn usd(&self) -> Option<f64> {
        match self {
            Cost::Said(usd) => Some(*usd),
            Cost::Unmeant(_) => None,
        }
    }
}

/// A cost where there is one: `null` is none stated, and anything that is not
/// an amount a bill can be is kept as written, so the translator can say what
/// it passed over rather than count it or lose the message it came in.
pub(crate) fn cost<'de, D>(deserializer: D) -> Result<Option<Cost>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    const SHOWN: usize = 40;
    let value = serde_json::Value::deserialize(deserializer)?;
    let usd = value
        .as_f64()
        .filter(|usd| usd.is_finite() && (0.0..=MOST_A_SESSION_COSTS_USD).contains(usd));
    Ok(match (value, usd) {
        (serde_json::Value::Null, _) => None,
        (_, Some(usd)) => Some(Cost::Said(usd)),
        (value, None) => Some(Cost::Unmeant(
            value.to_string().chars().take(SHOWN).collect(),
        )),
    })
}

/// One call the CLI refused to make.
#[derive(Debug, Deserialize)]
pub(crate) struct Denial {
    pub(crate) tool_name: Option<String>,
    pub(crate) tool_use_id: Option<String>,
    pub(crate) tool_input: Option<serde_json::Value>,
}

/// `line` with every `\u` escape that is half of a UTF-16 surrogate pair on
/// its own written as `\ufffd`, or `None` where it holds no such escape.
///
/// The CLI is JavaScript, whose strings are UTF-16: one it cuts to a length,
/// as it cuts a long tool result, can end between the two halves of an
/// emoji, and `JSON.stringify` writes the half left as an escape of its own.
/// serde_json refuses that escape and with it the whole line — a tool call's
/// end, or the `result` that ends the turn — so the half is read as U+FFFD,
/// as a byte that is not UTF-8 is. A backslash appears in JSON only inside a
/// string, so every escape is found by walking from one backslash to the
/// next without following the strings; `\\` is passed over whole, so a
/// literal backslash before a `u` is never read as an escape.
pub(crate) fn without_lone_surrogates(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let unit = |at: usize| -> Option<u16> {
        let digits = bytes.get(at..at.checked_add(4)?)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    };
    let mut mended = String::new();
    let mut copied = 0;
    let mut at = 0;
    while let Some(found) = bytes
        .get(at..)
        .and_then(|rest| rest.iter().position(|&byte| byte == b'\\'))
    {
        let escape = at + found;
        if bytes.get(escape + 1) != Some(&b'u') {
            at = escape + 2;
            continue;
        }
        at = escape + 6;
        let lone = match unit(escape + 2) {
            Some(0xD800..=0xDBFF) => {
                let low = (bytes.get(escape + 6..escape + 8) == Some(b"\\u".as_slice()))
                    .then(|| unit(escape + 8))
                    .flatten();
                match low {
                    Some(0xDC00..=0xDFFF) => {
                        at = escape + 12;
                        false
                    }
                    _ => true,
                }
            }
            Some(0xDC00..=0xDFFF) => true,
            _ => false,
        };
        if lone {
            mended.push_str(line.get(copied..escape)?);
            mended.push_str("\\ufffd");
            copied = escape + 6;
        }
    }
    if copied == 0 {
        return None;
    }
    mended.push_str(line.get(copied..)?);
    Some(mended)
}

/// How many JSON values a line read from a file may hold.
///
/// A value read takes tens of bytes however few the line spent on it, so a
/// line of `[0,0,0,…]` read whole takes fifty times its length; the CLI's
/// directory holds whatever was put there, and its files are read to
/// hundreds of megabytes. A record the CLI writes holds a few hundred values:
/// the largest of every transcript on the machine this was written on, 4
/// November 2026, held fewer than 25,000, counted as [`values_past`] counts.
pub(crate) const VALUES: usize = 250_000;

/// What a line read by [`from_line`] had done to it before it read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Mended {
    /// Each half of a surrogate pair it held alone was written as U+FFFD:
    /// see [`without_lone_surrogates`].
    pub(crate) halves: bool,
    /// What it nested deeper than serde_json reads was left out: see
    /// [`shallow`].
    pub(crate) cut: bool,
}

/// `line` read as a `T`, and what it read only once it was mended of. The
/// error is the one `line` gave as written, or that it holds more than
/// [`VALUES`] values, which it is not read past.
pub(crate) fn from_line<T: serde::de::DeserializeOwned>(
    line: &str,
) -> Result<(T, Mended), serde_json::Error> {
    if values_past(line, VALUES) {
        return Err(<serde_json::Error as serde::de::Error>::custom(format!(
            "it holds more than {VALUES} values, more than any record the CLI writes"
        )));
    }
    let error = match serde_json::from_str(line) {
        Ok(read) => return Ok((read, Mended::default())),
        Err(error) => error,
    };
    let halves = without_lone_surrogates(line);
    let whole = halves.as_deref().unwrap_or(line);
    if halves.is_some()
        && let Ok(read) = serde_json::from_str(whole)
    {
        return Ok((
            read,
            Mended {
                halves: true,
                cut: false,
            },
        ));
    }
    match shallow(whole).and_then(|cut| serde_json::from_str(&cut).ok()) {
        Some(read) => Ok((
            read,
            Mended {
                halves: halves.is_some(),
                cut: true,
            },
        )),
        None => Err(error),
    }
}

/// Whether the JSON `line` holds more than `most` values, counted as the
/// commas, colons and opening brackets outside its strings — at least one
/// for every value but the first — without reading it.
fn values_past(line: &str, most: usize) -> bool {
    let mut count = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in line.bytes() {
        match (in_string, escaped, byte) {
            (true, true, _) => escaped = false,
            (true, false, b'\\') => escaped = true,
            (true, false, b'"') | (false, _, b'"') => in_string = !in_string,
            (false, _, b',' | b':' | b'[' | b'{') => {
                count = count.saturating_add(1);
                if count > most {
                    return true;
                }
            }
            (true, false, _) | (false, _, _) => {}
        }
    }
    false
}

/// How deeply serde_json reads arrays and objects nested in one another: the
/// container that would be the 128th open at once refuses the whole line.
const DEPTH_READ: usize = 128;

/// How deeply a line read again by [`shallow`] nests at most, well inside
/// [`DEPTH_READ`] so that what the line is read into can nest a few levels of
/// its own. No message the CLI writes comes near it.
pub(crate) const DEPTH_KEPT: usize = 64;

/// `line` with every array or object at [`DEPTH_KEPT`] that holds another
/// written as `null`, so that it nests less deeply than that, or `None` where
/// the line is one serde_json reads as it is, nesting less than
/// [`DEPTH_READ`] deep.
///
/// The nesting is free-form wherever the CLI passes on what it did not
/// write — a tool's arguments, the structured result an MCP server returned
/// — and serde_json refuses a line nested too deep whole: a message read
/// into a type tagged by its `type` holds every field before it reads any,
/// so a field nothing reads still loses the line, and with it a permission
/// prompt the CLI waits on for ever or the `result` that ends the turn. Read
/// again with the depths cut, its `type`, its ids and its figures, which sit
/// near the top, read as they were.
///
/// The container holding the one too deep is what is cut, not that one, so
/// that what is written is never longer than the line: a container that
/// holds another is at least the four bytes of `null`. One pass, holding
/// nothing but the copy, following the strings and their escapes as
/// [`values_past`] does, so a bracket inside a string is text.
pub(crate) fn shallow(line: &str) -> Option<String> {
    let mut kept = String::new();
    let mut depth = 0usize;
    let mut deepest = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut copied = 0;
    let mut cutting = false;
    let mut opened = 0;
    for (at, byte) in line.bytes().enumerate() {
        match (in_string, escaped, byte) {
            (true, true, _) => escaped = false,
            (true, false, b'\\') => escaped = true,
            (true, false, b'"') | (false, _, b'"') => in_string = !in_string,
            (false, _, b'[' | b'{') => {
                depth = depth.saturating_add(1);
                deepest = deepest.max(depth);
                if depth == DEPTH_KEPT && !cutting {
                    opened = at;
                } else if depth > DEPTH_KEPT && !cutting {
                    // Held only once there is something to cut, so a line
                    // that fails to read for another reason costs no copy.
                    kept.reserve(line.len().saturating_sub(kept.len()));
                    kept.push_str(line.get(copied..opened)?);
                    kept.push_str("null");
                    cutting = true;
                }
            }
            (false, _, b']' | b'}') => {
                if cutting && depth == DEPTH_KEPT {
                    cutting = false;
                    copied = at + 1;
                }
                depth = depth.saturating_sub(1);
            }
            (true, false, _) | (false, _, _) => {}
        }
    }
    if deepest < DEPTH_READ {
        return None;
    }
    if !cutting {
        kept.push_str(line.get(copied..)?);
    }
    Some(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How deeply `json` nests its arrays and objects, as serde_json counts.
    fn depth_of(json: &str) -> usize {
        let value: serde_json::Value = serde_json::from_str(json).expect("the line reads");
        let mut deepest = 0;
        let mut open = vec![(&value, 0)];
        while let Some((value, depth)) = open.pop() {
            let inner: Vec<&serde_json::Value> = match value {
                serde_json::Value::Array(items) => items.iter().collect(),
                serde_json::Value::Object(fields) => fields.values().collect(),
                _ => continue,
            };
            deepest = deepest.max(depth + 1);
            open.extend(inner.into_iter().map(|inner| (inner, depth + 1)));
        }
        deepest
    }

    fn tower(levels: usize) -> String {
        format!("{}{}", "[".repeat(levels), "]".repeat(levels))
    }

    #[test]
    fn a_line_nested_past_what_is_read_is_read_again_cut_where_it_nests_too_deep() {
        let line = format!(
            r#"{{"type":"x","deep":{},"beside":[1,{{"b":"]]}}\"[["}}],"also":{},"id":"t1"}}"#,
            tower(200),
            tower(DEPTH_READ),
        );
        assert!(serde_json::from_str::<serde_json::Value>(&line).is_err());

        let kept = shallow(&line).expect("the line nests past what is read");

        let read: serde_json::Value = serde_json::from_str(&kept).expect("the cut line reads");
        assert_eq!(read["type"], "x");
        assert_eq!(read["id"], "t1", "what follows a cut is kept");
        assert_eq!(
            read["beside"],
            serde_json::json!([1, {"b": "]]}\"[["}]),
            "brackets in a string are text"
        );
        assert_eq!(depth_of(&kept), DEPTH_KEPT - 1);
        assert!(kept.len() <= line.len());
    }

    #[test]
    fn a_line_serde_reads_as_it_is_is_not_cut() {
        let line = tower(DEPTH_READ - 1);
        assert!(serde_json::from_str::<serde_json::Value>(&line).is_ok());
        assert!(serde_json::from_str::<serde_json::Value>(&tower(DEPTH_READ)).is_err());

        assert_eq!(shallow(&line), None);
        assert_eq!(shallow(r#"{"a":"[[[[","b":1}"#), None);
    }

    #[test]
    fn a_cut_line_is_never_longer_than_the_line() {
        // A thousand of the smallest containers that hold another, each at
        // the depth kept, beside the one that nests past what is read.
        let line = format!(
            "{}{}{}{}",
            "[".repeat(DEPTH_KEPT - 1),
            "[[]],".repeat(1_000),
            tower(DEPTH_READ),
            "]".repeat(DEPTH_KEPT - 1)
        );

        let kept = shallow(&line).expect("the line nests past what is read");

        assert!(kept.len() <= line.len(), "{} > {}", kept.len(), line.len());
        assert_eq!(depth_of(&kept), DEPTH_KEPT - 1);
    }

    #[test]
    fn a_line_left_open_past_the_depth_is_cut_and_still_fails_to_read() {
        let line = format!(r#"{{"type":"x","a":{}"#, "[".repeat(300));

        let kept = shallow(&line).expect("the line nests past what is read");

        assert!(kept.len() <= line.len());
        assert!(serde_json::from_str::<serde_json::Value>(&kept).is_err());
    }

    #[test]
    fn a_line_of_more_values_than_any_record_holds_is_not_read() {
        let past = format!("{{\"a\":[{}0]}}", "0,".repeat(VALUES));
        let within = format!("{{\"a\":[{}0]}}", "0,".repeat(VALUES - 3));

        let refused = from_line::<serde_json::Value>(&past).expect_err("too many values");

        assert!(refused.to_string().contains("more than"), "{refused}");
        assert!(from_line::<serde_json::Value>(&within).is_ok());
        // Commas, colons and brackets in a string are text, not values.
        let quoted = format!("{{\"a\":\"{}\"}}", ",:[{\\\"".repeat(VALUES));
        assert!(from_line::<serde_json::Value>(&quoted).is_ok());
    }

    fn usage(json: &str) -> Usage {
        serde_json::from_str(json).expect("the usage is written as the CLI writes it")
    }

    #[test]
    fn a_message_delta_counting_only_the_output_keeps_the_prompt_the_start_counted() {
        let start = usage(
            r#"{"input_tokens":10,"output_tokens":1,"cache_read_input_tokens":300,"cache_creation_input_tokens":40,"speed":"fast"}"#,
        );

        let whole = start.completed_by(&usage(r#"{"output_tokens":5}"#));

        assert_eq!(
            (
                whole.input_tokens,
                whole.output_tokens,
                whole.cache_read_input_tokens,
                whole.cache_creation_input_tokens,
            ),
            (10, 5, 300, 40)
        );
        assert!(whole.fast());
        assert_eq!(whole.last_prompt(), 350);
    }

    #[test]
    fn a_message_delta_that_counts_the_prompt_is_taken_over_the_start() {
        let start = usage(r#"{"input_tokens":10,"output_tokens":1,"cache_read_input_tokens":300}"#);

        let whole = start.completed_by(&usage(
            r#"{"input_tokens":12,"output_tokens":5,"cache_read_input_tokens":310}"#,
        ));

        assert_eq!(
            (
                whole.input_tokens,
                whole.output_tokens,
                whole.cache_read_input_tokens
            ),
            (12, 5, 310)
        );
    }

    #[test]
    fn a_type_this_bridge_does_not_know_parses_as_unknown() {
        let message: Message = serde_json::from_str(r#"{"type":"teleport","to":"mars"}"#)
            .expect("an unknown type is a value, not a parse error");

        assert!(matches!(message, Message::Unknown));
    }

    #[test]
    fn a_known_message_that_grew_a_field_still_parses() {
        let message: Message = serde_json::from_str(
            r#"{"type":"system","subtype":"init","model":"opus-5","a_key_from_a_later_version":7}"#,
        )
        .expect("an unknown field is ignored");

        let Message::System(system) = message else {
            panic!("a system message");
        };
        assert_eq!(system.model.as_deref(), Some("opus-5"));
    }

    #[test]
    fn a_turn_written_as_a_bare_string_parses_like_one_written_as_blocks() {
        let string: Message =
            serde_json::from_str(r#"{"type":"user","message":{"role":"user","content":"hi"}}"#)
                .expect("a bare string turn");
        let blocks: Message = serde_json::from_str(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#,
        )
        .expect("a block turn");

        let (Message::User(string), Message::User(blocks)) = (string, blocks) else {
            panic!("both are user messages");
        };
        assert!(matches!(string.message.content, Some(Content::Text(_))));
        assert!(matches!(blocks.message.content, Some(Content::Blocks(_))));
    }

    #[test]
    fn cache_writes_without_a_reported_split_have_no_split() {
        let usage: Usage = serde_json::from_str(r#"{"cache_creation_input_tokens":99}"#)
            .expect("usage without a split");

        assert_eq!(usage.cache_creation_input_tokens, 99);
        assert_eq!(usage.cache_write_1h(), None);
    }

    #[test]
    fn the_one_hour_share_is_read_past_the_five_minute_one_beside_it() {
        let usage: Usage = serde_json::from_str(
            r#"{"cache_creation_input_tokens":90,"cache_creation":{"ephemeral_1h_input_tokens":60,"ephemeral_5m_input_tokens":30}}"#,
        )
        .expect("usage with both lifetimes");

        assert_eq!(usage.cache_creation_input_tokens, 90);
        assert_eq!(usage.cache_write_1h(), Some(60));
    }

    #[test]
    fn the_one_hour_share_is_read_from_the_iterations_where_the_total_carries_no_split() {
        // A `message_delta` as Claude Code 2.1.278 prints it: the split by
        // lifetime is only on the iteration that produced the message.
        let usage: Usage = serde_json::from_str(
            r#"{"input_tokens":2,"cache_creation_input_tokens":10059,"cache_read_input_tokens":11685,"output_tokens":300,"output_tokens_details":{"thinking_tokens":0},"iterations":[{"input_tokens":2,"output_tokens":300,"cache_read_input_tokens":11685,"cache_creation_input_tokens":10059,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":10059},"type":"message"}]}"#,
        )
        .expect("a message_delta's usage");

        assert_eq!(usage.cache_write_1h(), Some(10_059));
    }

    /// A message of two requests, in the shapes Claude Code 2.1.278 streams:
    /// the `message_start` splits the first request's 200 writes, all for
    /// five minutes, beside its total; the `message_delta` sums both
    /// requests' 500 and splits them only per request, the second's 300 for
    /// an hour. The start's split describes one request of the two, so read
    /// beside the delta's total it would price the hour's 300 writes at the
    /// five-minute rate.
    #[test]
    fn a_message_of_several_requests_splits_its_writes_by_every_request_not_the_first() {
        let start = usage(
            r#"{"input_tokens":4,"cache_creation_input_tokens":200,"cache_read_input_tokens":1000,"cache_creation":{"ephemeral_5m_input_tokens":200,"ephemeral_1h_input_tokens":0},"output_tokens":1}"#,
        );
        let delta = usage(
            r#"{"input_tokens":10,"cache_creation_input_tokens":500,"cache_read_input_tokens":3000,"output_tokens":90,"iterations":[{"input_tokens":4,"output_tokens":40,"cache_read_input_tokens":1000,"cache_creation_input_tokens":200,"cache_creation":{"ephemeral_5m_input_tokens":200,"ephemeral_1h_input_tokens":0},"type":"message"},{"input_tokens":6,"output_tokens":50,"cache_read_input_tokens":2000,"cache_creation_input_tokens":300,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":300},"type":"message"}]}"#,
        );

        let whole = start.completed_by(&delta);

        assert_eq!(whole.cache_creation_input_tokens, 500);
        assert_eq!(whole.cache_write_1h(), Some(300));
    }

    /// Where the delta says nothing of the lifetimes, beside its total or in
    /// any request, the start's split is all there is, and it is kept.
    #[test]
    fn a_message_delta_with_no_split_keeps_the_one_its_start_gave() {
        let start = usage(
            r#"{"input_tokens":2,"cache_creation_input_tokens":40,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":40},"output_tokens":1}"#,
        );

        let whole = start.completed_by(&usage(r#"{"output_tokens":5}"#));

        assert_eq!(whole.cache_write_1h(), Some(40));
    }

    /// Each request of a message is its own, with the lifetime it bought
    /// its writes for; a request that wrote nothing split nothing.
    #[test]
    fn a_message_whose_requests_add_up_to_its_totals_is_read_as_those_requests() {
        let whole = usage(
            r#"{"input_tokens":10,"cache_creation_input_tokens":300,"cache_read_input_tokens":3000,"output_tokens":90,"iterations":[{"input_tokens":4,"output_tokens":40,"cache_read_input_tokens":1000,"cache_creation_input_tokens":0,"type":"message"},{"input_tokens":6,"output_tokens":50,"cache_read_input_tokens":2000,"cache_creation_input_tokens":300,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":300},"type":"message"}]}"#,
        );

        let read: Vec<_> = whole
            .requests()
            .iter()
            .map(|r| {
                (
                    r.input_tokens,
                    r.output_tokens,
                    r.cache_read_input_tokens,
                    r.cache_creation_input_tokens,
                    r.cache_write_1h(),
                    r.last_prompt(),
                )
            })
            .collect();
        assert_eq!(
            read,
            [
                (4, 40, 1000, 0, Some(0), 1004),
                (6, 50, 2000, 300, Some(300), 2306)
            ]
        );
    }

    /// Requests that do not account for the totals, or for the split of
    /// their writes, are not read as the message's: it stays the one record
    /// the CLI summed.
    #[test]
    fn a_message_whose_requests_do_not_add_up_is_read_whole() {
        let short = usage(
            r#"{"input_tokens":10,"output_tokens":90,"iterations":[{"input_tokens":4,"output_tokens":40,"type":"message"},{"input_tokens":5,"output_tokens":50,"type":"compaction"}]}"#,
        );
        let unsplit = usage(
            r#"{"input_tokens":10,"cache_creation_input_tokens":500,"output_tokens":90,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":500},"iterations":[{"input_tokens":4,"output_tokens":40,"cache_creation_input_tokens":200,"type":"message"},{"input_tokens":6,"output_tokens":50,"cache_creation_input_tokens":300,"type":"message"}]}"#,
        );
        let one = usage(
            r#"{"input_tokens":4,"output_tokens":40,"iterations":[{"input_tokens":4,"output_tokens":40,"type":"message"}]}"#,
        );

        for whole in [short, unsplit, one] {
            let requests = whole.requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].input_tokens, whole.input_tokens);
            assert_eq!(requests[0].cache_write_1h(), whole.cache_write_1h());
        }
    }

    #[test]
    fn a_message_the_cli_wrote_itself_lists_no_iterations_and_is_still_read() {
        // The usage the CLI stamps on a message of its own, written by no
        // model, as its transcripts hold it from 2.1.241 to 2.1.278.
        let usage: Usage = serde_json::from_str(
            r#"{"output_tokens_details":null,"input_tokens":0,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"server_tool_use":{"web_search_requests":0,"web_fetch_requests":0},"service_tier":null,"cache_creation":{"ephemeral_1h_input_tokens":0,"ephemeral_5m_input_tokens":0},"inference_geo":null,"iterations":null,"speed":null}"#,
        )
        .expect("a message the CLI wrote itself");

        assert!(usage.iterations.is_empty());
        assert_eq!(usage.last_prompt(), 0);
    }

    #[test]
    fn a_window_the_cli_named_without_measuring_carries_no_share() {
        let message: Message = serde_json::from_str(
            r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"resetsAt":1789779600}}}}"#,
        )
        .expect("a rate limit event");

        let Message::RateLimitEvent(event) = message else {
            panic!("a rate limit event");
        };
        let info = event.rate_limit_info.expect("the event carries a body");
        let windows = info.unified_windows.expect("the body carries its windows");
        let five_hour = windows.five_hour.expect("the five-hour window is named");
        assert_eq!(five_hour.utilization, None);
        assert_eq!(five_hour.resets_at, Some(1_789_779_600));
        assert!(windows.seven_day.is_none());
        assert!(!info.is_using_overage);
    }

    #[test]
    fn a_permission_request_is_read_from_inside_its_request() {
        let message: Message = serde_json::from_str(
            r#"{"type":"control_request","request_id":"c1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"echo one"},"tool_use_id":"toolu_1"}}"#,
        )
        .expect("a control request");

        let Message::ControlRequest(request) = message else {
            panic!("a control request");
        };
        assert_eq!(request.request_id.as_deref(), Some("c1"));
        let body = request.request.expect("the request carries a body");
        assert_eq!(body.subtype.as_deref(), Some("can_use_tool"));
        assert_eq!(body.tool_name.as_deref(), Some("Bash"));
        assert_eq!(body.tool_use_id.as_deref(), Some("toolu_1"));
    }

    #[test]
    fn half_of_a_surrogate_pair_is_written_as_a_replacement_and_a_whole_pair_is_kept() {
        let mend = |line: &str| without_lone_surrogates(line);

        assert_eq!(mend(r#"{"a":"ok"}"#), None);
        assert_eq!(mend(r#"{"a":"\ud83d\ude00"}"#), None, "a whole pair");
        assert_eq!(
            mend(r#"{"a":"x\ud83d"}"#).as_deref(),
            Some(r#"{"a":"x\ufffd"}"#)
        );
        assert_eq!(
            mend(r#"{"a":"\ude00x"}"#).as_deref(),
            Some(r#"{"a":"\ufffdx"}"#)
        );
        assert_eq!(
            mend(r#"{"a":"\ud83d\ud83d\ude00"}"#).as_deref(),
            Some(r#"{"a":"\ufffd\ud83d\ude00"}"#),
            "the first of two leading halves has no pair"
        );
        assert_eq!(
            mend(r#"{"a":"\\ud83d","b":"\ud83d"}"#).as_deref(),
            Some(r#"{"a":"\\ud83d","b":"\ufffd"}"#),
            "an escaped backslash before a u is text"
        );
        assert_eq!(mend(r#"{"a":"\ud8"}"#), None, "too short to be an escape");
    }

    #[test]
    fn a_line_mended_of_its_lone_halves_parses() {
        let mended = without_lone_surrogates(r#"{"a":"é \ud83d","b":"\ude00"}"#)
            .expect("both halves are lone");
        let value: serde_json::Value =
            serde_json::from_str(&mended).expect("the mended line is JSON");
        assert_eq!(value["a"], "é \u{fffd}");
        assert_eq!(value["b"], "\u{fffd}");
    }
}
