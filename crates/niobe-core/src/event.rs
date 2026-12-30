// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The event model: the one type every backend produces into.
//!
//! A backend — the `claude` bridge, the `codex` bridge, a native engine —
//! produces [`Event`]s on a channel. The TUI and the ledger consume them and
//! never learn which backend was running: that is what keeps a second backend
//! cheap, and it is the load-bearing decision of the architecture.
//!
//! Two properties are deliberate:
//!
//! * **No backend-specific types.** Nothing here names a vendor wire format. A
//!   bridge translates its own protocol into these variants and keeps its own
//!   types to itself.
//! * **No timestamps and no sequence numbers.** An `Event` is what happened,
//!   not when it was recorded. Whatever persists a stream stores each event in
//!   an append-only record that carries the sequence number and the wall clock,
//!   so that the same `Event` can be replayed from a live channel or from disk
//!   without two shapes existing. The alternative — an envelope struct with
//!   `at` and `seq` on it — was rejected because it forces every producer to
//!   invent a clock and every test fixture to carry one.

use serde::{Deserialize, Serialize};

use crate::proposal::Proposal;

/// Declares a string newtype used to correlate events with each other.
///
/// The ids are opaque: a backend supplies whatever it uses (a UUID, a counter,
/// a tool-use id from a vendor protocol) and Niobe only ever compares them.
macro_rules! id_newtype {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wraps an id produced by a backend.
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            /// The id as the backend spelled it.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl From<&str> for $name {
            fn from(id: &str) -> Self {
                Self::new(id)
            }
        }

        impl From<String> for $name {
            fn from(id: String) -> Self {
                Self(id)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

id_newtype! {
    /// Correlates [`Event::ToolCallStart`] with [`Event::ToolCallEnd`], and a
    /// permission exchange with the call it gates.
    ToolCallId
}

id_newtype! {
    /// Identifies a sub-agent across its spawn and its exit.
    AgentId
}

/// Which engine produced the event stream.
///
/// A tag, not a type: the variants let the UI say what is running and let the
/// ledger pick a rate card. Nothing backend-specific travels with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    /// The official `claude` CLI, driven as a subprocess.
    Claude,
    /// The official `codex` CLI, driven as a subprocess.
    Codex,
    /// Niobe's own agent loop against a provider API.
    Native,
}

impl Backend {
    /// The name the shell calls it by.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Native => "native",
        }
    }
}

impl std::fmt::Display for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a session is running: which backend, under which profile, on which
/// model. Produced once, first, by every backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    /// The engine producing this stream.
    pub backend: Backend,
    /// The named profile that selected the backend and its credentials.
    pub profile: String,
    /// The model the session starts on. A routing decision may move it, in
    /// which case the backend produces a fresh `SessionMeta`.
    ///
    /// `None` where the backend has named its conversation and not yet the
    /// model: a transcript read in before any reply named one says which
    /// conversation it is, and nothing about the model. A meta recorded
    /// before this could be absent holds a string, and reads as `Some`.
    #[serde(default)]
    pub model: Option<String>,
    /// The id the backend calls this session by, where it has one of its own.
    /// A bridge drives a CLI that keeps its own transcript under its own id,
    /// and only that id can hand the transcript back; Niobe's session id names
    /// the recording, not the conversation.
    #[serde(default)]
    pub backend_session: Option<String>,
}

/// How the session's provider bills it, which decides what money on screen
/// means.
///
/// On a flat-rate plan the fee does not move with the work, and what runs out
/// is the plan's usage windows; a figure in dollars there is what the same
/// work would have cost elsewhere, which nobody pays, so none is shown. On a
/// metered account every token is billed, and the dollars are the budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    /// A subscription at a flat fee, metered in usage windows.
    Plan,
    /// Billed for what is used: an API key, a cloud provider, a gateway.
    Metered,
}

impl Billing {
    /// The word a profile and the shell spell it with.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Metered => "metered",
        }
    }
}

/// Token counts and, when the backend reports one, the billed cost of a single
/// unit of work.
///
/// `cost_usd` is `None` whenever the backend did not report money. Niobe never
/// fills that in here: a derived figure is the ledger's job and carries a
/// provenance label with it, so a guess can never be shown as a measurement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens billed at the full rate (cache reads and writes excluded).
    pub input: u64,
    /// Output tokens.
    pub output: u64,
    /// Input tokens served from the prompt cache.
    pub cache_read: u64,
    /// Input tokens written into the prompt cache, whatever their lifetime.
    pub cache_write: u64,
    /// Of [`Usage::cache_write`], the tokens written to live for an hour
    /// rather than the default five minutes. A provider that offers both bills
    /// the hour at a higher rate, so a cost derived from the total alone would
    /// be wrong in whichever direction it guessed. `None` where the backend
    /// did not report the split, and in records written before it was kept:
    /// not "all five-minute", which nobody said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<u64>,
    /// Reasoning tokens, where the backend reports them separately.
    pub reasoning: u64,
    /// The model these counts were billed against.
    pub model: String,
    /// The cost the backend reported, in USD. `None` means "not reported",
    /// never "zero".
    ///
    /// Money spent only where the session is billed by use
    /// ([`Billing::Metered`]). On a plan no money moves with the work, and a
    /// figure the backend prints anyway is not a bill: consumers show none.
    pub cost_usd: Option<f64>,
    /// Whether [`Usage::cost_usd`] settles every record already folded in for
    /// the same model, rather than pricing this record alone.
    ///
    /// A backend that reports tokens per message and money once per turn — the
    /// `claude` CLI does — leaves the message records with no cost of their
    /// own. They are not unpriced: the turn's figure covers them. A consumer
    /// that counted them as unpriced would call a fully reported session a
    /// floor forever. Anything but `Some(true)` prices the record alone.
    ///
    /// `None` is a record that does not say, which is every record stored
    /// before this was kept: the bookkeeping is younger than the recording, so
    /// what it left unsettled may have been billed all the same. Kept apart
    /// from `Some(false)` so that a floor can say which it is, and never
    /// written as a `false` the producer did not write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settles_model: Option<bool>,
    /// Whether the provider served the request in its fast mode, which it
    /// bills at a premium over the model's standard rates. `false` where the
    /// backend did not say, and in records written before this was kept.
    #[serde(default)]
    pub fast: bool,
}

impl Usage {
    /// Every token in this record, cache traffic included.
    pub fn tokens(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
            .saturating_add(self.reasoning)
    }
}

/// Token counts with no model and no money: one side of a comparison a
/// backend can make between two of its own figures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    /// Input tokens billed at the full rate.
    pub input: u64,
    /// Output tokens.
    pub output: u64,
    /// Input tokens served from the prompt cache.
    pub cache_read: u64,
    /// Input tokens written into the prompt cache.
    pub cache_write: u64,
    /// Of the cache writes, the ones bought for an hour rather than for five
    /// minutes. `None` where a side gave no split, or summed a record that
    /// gave none: a share counted from part of the writes would read as all
    /// of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_1h: Option<u64>,
}

impl TokenCounts {
    /// Every token counted here, cache traffic included.
    pub fn total(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }

    /// What `other` has that this does not, field by field. A field where
    /// `other` has less reads as nothing rather than as a negative count.
    pub fn short_of(&self, other: &Self) -> Self {
        Self {
            input: other.input.saturating_sub(self.input),
            output: other.output.saturating_sub(self.output),
            cache_read: other.cache_read.saturating_sub(self.cache_read),
            cache_write: other.cache_write.saturating_sub(self.cache_write),
            cache_write_1h: self
                .cache_write_1h
                .zip(other.cache_write_1h)
                .map(|(this, other)| other.saturating_sub(this)),
        }
    }

    /// These counts and `other`'s, summed field by field. The one-hour share
    /// is summed only where both have one.
    pub fn plus(&self, other: &Self) -> Self {
        Self {
            input: self.input.saturating_add(other.input),
            output: self.output.saturating_add(other.output),
            cache_read: self.cache_read.saturating_add(other.cache_read),
            cache_write: self.cache_write.saturating_add(other.cache_write),
            cache_write_1h: self
                .cache_write_1h
                .zip(other.cache_write_1h)
                .map(|(this, other)| this.saturating_add(other)),
        }
    }
}

/// How much of one of a plan's usage windows is gone, and when it starts over.
///
/// A subscription plan meters rolling windows rather than money, so on such a
/// profile this is the budget — the figure the operator checks, and the one a
/// session runs out of. Both fields are what the backend reported and nothing
/// else: a window inferred from token counts would be a fabricated number on
/// the one figure a plan user reads most often.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct UsageWindow {
    /// The share of the window used, as the backend reported it: `0.33` is a
    /// third of it gone. Not clamped — a backend that reports more than the
    /// whole window is reporting something the operator needs to see.
    pub utilization: f64,
    /// When the window starts over, in seconds since the Unix epoch. `None`
    /// where the backend gave a share without a reset.
    pub resets_at: Option<u64>,
}

/// The usage windows a plan meters, as a backend last reported them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageWindows {
    /// The rolling five-hour window. `None` where the backend reported none,
    /// never a zero: a zero would claim the window is untouched.
    #[serde(default, deserialize_with = "measured_window")]
    pub five_hour: Option<UsageWindow>,
    /// The rolling seven-day window, read the same way.
    #[serde(default, deserialize_with = "measured_window")]
    pub seven_day: Option<UsageWindow>,
    /// Whether the plan has started spending beyond its flat fee.
    ///
    /// `false` is "not spending extra, or the backend did not say". It is only
    /// ever read as a reason to show the marker, never as a promise that
    /// nothing further is being charged.
    #[serde(default)]
    pub using_overage: bool,
    /// Whether the plan may spend beyond its flat fee at all, where the
    /// backend said. Apart from [`UsageWindows::using_overage`], which is
    /// whether it is spending now: a plan can be allowed extra it has not
    /// needed yet, and a plan refused extra says so before anything is cut
    /// off. [`Overage::Unreported`] in a record written before this was kept.
    #[serde(default)]
    pub overage: Overage,
}

/// What every request of a fresh conversation carries before a word of it is
/// said — the system prompt, the tools, the memory files, the skills and the
/// rest the backend loads with each prompt — as the backend counted it.
///
/// A cost paid on every turn, which is why it is shown. The counts are the
/// backend's: Claude Code counts them with the provider's token counter and,
/// where that fails, estimates them itself without saying which it did, so
/// they are drawn as an estimate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseContext {
    /// Every token the backend counted as in use before the conversation's
    /// first prompt: the sum of [`BaseContext::parts`].
    pub total: u64,
    /// What the total is made of, each named as the backend names it, in its
    /// order.
    #[serde(default)]
    pub parts: Vec<ContextPart>,
    /// The memory files the backend loads with every prompt, each with its
    /// tokens, in the order it loads them; their sum is one of the parts.
    #[serde(default)]
    pub files: Vec<ContextFile>,
}

/// What became of a side question ([`Event::SideAnswered`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "text")]
pub enum SideAnswer {
    /// The backend's model answered it, in these words.
    Said(String),
    /// It was not answered: the backend refused it, gave it up or said in
    /// its own words that it had no answer, which this holds.
    Unanswered(String),
}

/// One part of a [`BaseContext`]: the system prompt, the tools, the memory
/// files taken together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPart {
    /// The part, as the backend names it (`System tools`).
    pub name: String,
    /// Its tokens, as the backend counted them.
    pub tokens: u64,
}

/// One memory file of a [`BaseContext`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextFile {
    /// The file, relative to where the session runs ([`crate::path::relative_to`]).
    pub path: String,
    /// Where the backend found it, in its word (`Project`, `User`), where it
    /// said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Its tokens, as the backend counted them.
    pub tokens: u64,
}

/// Whether a plan may spend beyond its flat fee, as its backend reported.
///
/// Three states and not a flag, because the backend saying nothing and the
/// backend saying no are different things to tell an operator: only the
/// second is a promise that no extra is being charged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Overage {
    /// The backend did not say.
    #[default]
    Unreported,
    /// Extra usage is allowed: past the windows, the work goes on and is
    /// billed beyond the fee.
    Allowed,
    /// Extra usage is refused, and why where the backend said.
    Refused(OverageRefusal),
}

/// Why a backend refused a plan extra usage, in Niobe's terms rather than any
/// backend's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverageRefusal {
    /// The credits extra usage is paid from have run out.
    OutOfCredits,
    /// Extra usage was never set up for the account.
    NotSetUp,
    /// Someone with the say over the account turned it off.
    TurnedOff,
    /// The limit extra usage may spend up to is zero.
    ZeroLimit,
    /// The backend gave no reason, or one this build does not know.
    Unstated,
}

impl UsageWindows {
    /// Whether any window was reported at all. A record with neither is a
    /// backend that said nothing, and nothing is what a consumer shows for it.
    pub fn is_empty(&self) -> bool {
        self.five_hour.is_none() && self.seven_day.is_none()
    }
}

/// A window as a record holds it, read back as no window where its level is
/// not a finite number. JSON has no NaN, so a level that was not a number was
/// written as `null`; refusing it would refuse the whole session it is in.
fn measured_window<'de, D>(deserializer: D) -> Result<Option<UsageWindow>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct Stored {
        utilization: Option<f64>,
        resets_at: Option<u64>,
    }
    let stored = Option::<Stored>::deserialize(deserializer)?;
    Ok(stored.and_then(|stored| {
        Some(UsageWindow {
            utilization: stored.utilization.filter(|level| level.is_finite())?,
            resets_at: stored.resets_at,
        })
    }))
}

/// The prompt the main agent's last request sent, and the window it was sent
/// into.
///
/// It describes the request that went, not the one about to: that one also
/// carries the last reply and whatever tool results come back, which no
/// backend reports until it has been sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    /// Every prompt token of the request — uncached input, cache reads and
    /// cache writes, which are disjoint parts of one prompt and all count
    /// against the window.
    pub tokens: u64,
    /// The model the request ran on, as the session names it: with a
    /// window-selecting suffix such as `[1m]` where the backend uses one, since
    /// that suffix is what the window depends on.
    pub model: String,
    /// The size of that model's context window in tokens, as the backend
    /// reported it. `None` where it has not reported one — which is not a
    /// window of any size, and a consumer that knows the model's published
    /// window may use that instead.
    #[serde(default)]
    pub window: Option<u64>,
}

/// A command the backend runs itself when a prompt starts with `/` and its
/// name: compacting the context, reporting what the context holds, a prompt a
/// server of the backend's supplies.
///
/// Only what the operator needs to choose one: the backend is what runs it,
/// and it runs it from the prompt as typed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommand {
    /// The name, without its `/`, exactly as the backend reads it after one —
    /// which can hold a space, as a server's prompt named `server:prompt (MCP)`
    /// does.
    pub name: String,
    /// What it does, in the backend's words.
    pub description: String,
    /// What it takes after its name, as the backend writes it, such as
    /// `[on|off]`. `None` for a command that takes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    /// Whether naming it anywhere in a prompt, not only at its start, is
    /// read by the backend as asking for it.
    ///
    /// A skill the model can be asked to run is honoured wherever the prompt
    /// names it; a command the backend runs itself, only where the prompt
    /// opens with it. `false` where the backend did not say, which is the
    /// reading that offers nothing it would not run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mid_prompt: bool,
}

/// A model the backend offers to run the session on, as it listed it.
///
/// Only what the operator needs to choose one: the backend is what resolves
/// the id, and a model it does not list is not one this offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    /// What the backend takes the model by — an alias such as `opus` or an
    /// exact release such as `claude-opus-4-8` — and what choosing it sends.
    pub id: String,
    /// What the backend calls it, such as `Opus 4.8`, where it names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What it is for, in the backend's words, where it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The exact model the id runs on today, where the backend said: an
    /// alias moves as releases do, and this is what the session reports
    /// itself running once it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolves_to: Option<String>,
    /// Whether the model can run in `auto` mode, where the backend said. A
    /// backend that does not say leaves it unknown, which is not a refusal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_mode: Option<bool>,
    /// The effort levels the model takes, in the backend's words and order,
    /// where the backend said; empty for a model it said takes none. A
    /// backend that does not say leaves it unknown, which offers every level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_levels: Option<Vec<String>>,
}

impl ModelOption {
    /// Whether the model takes the effort `level`: `false` only where the
    /// backend listed what it takes and `level` is not among them.
    pub fn takes_effort(&self, level: &str) -> bool {
        self.effort_levels
            .as_ref()
            .is_none_or(|levels| levels.iter().any(|taken| taken == level))
    }
}

/// A Model Context Protocol server the backend has configured for the
/// session, as the backend last reported it.
///
/// Which servers there are, how each stands and the tools each gave the
/// model are said unasked; why one failed, the scope its configuration was
/// found in, how it is reached and what it calls itself only where the
/// backend was asked, and each is `None` where it was not, or did not say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServer {
    /// Its name, as it is configured.
    pub name: String,
    /// How it stands.
    pub status: McpStatus,
    /// Where the backend found its configuration, in the backend's own word
    /// — `user`, `project`, `local` — where the backend said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The tools it gave the model, by the server's own names for them, in
    /// the backend's order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// The scope its configuration was found in, in the backend's own word —
    /// `user`, `project`, `local`, or `dynamic` for one handed to the backend
    /// as it started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Why the backend could not connect to it, in the backend's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// How it is reached: its transport and the program run or the address
    /// called, as `stdio · python3` or `http · https://example.com/mcp`.
    /// Never a program's arguments or environment, nor an address's query or
    /// credentials, which is where a configuration keeps its secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// What the server calls itself once connected: its name and version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports_as: Option<String>,
}

impl McpServer {
    /// Where its configuration came from: the scope where the backend was
    /// asked, or else the source it named unasked.
    pub fn origin(&self) -> Option<&str> {
        self.scope.as_deref().or(self.source.as_deref())
    }
}

/// How an MCP server stands.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpStatus {
    /// Connected: its tools are the model's.
    Connected,
    /// Still being connected to.
    Pending,
    /// Waiting for the operator to sign in to it.
    NeedsAuth,
    /// The backend could not connect to it.
    Failed,
    /// Turned off.
    Disabled,
    /// A state this version of Niobe has no word for, in the backend's own.
    Other(String),
}

impl McpStatus {
    /// What the status is called on screen.
    pub fn label(&self) -> &str {
        match self {
            Self::Connected => "connected",
            Self::Pending => "connecting",
            Self::NeedsAuth => "needs sign-in",
            Self::Failed => "failed",
            Self::Disabled => "disabled",
            Self::Other(word) => word,
        }
    }
}

/// The tool name a command the operator ran with `!` is recorded under.
///
/// No backend names a tool this way, so the operator's commands are never
/// counted as one of the agent's tools, nor grouped with its calls. It is
/// shared vocabulary because the session fold tells them apart too: a backend
/// that ends does not end a command the operator started.
pub const OPERATOR_SHELL: &str = "! shell";

/// How a tool call ended. Drives waste accounting: a failed call is spend with
/// nothing to show for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcome {
    /// The tool ran and reported success.
    Ok,
    /// The tool ran and failed, or could not run.
    Failed,
    /// The user denied the permission request that gated the call.
    Denied,
    /// The operator stopped the turn before the call ran to its end: it was
    /// cut off while running, or never started.
    Interrupted,
}

/// The answer to a permission request.
///
/// Rule scoping — "always this tool" against "always this pattern" — belongs
/// to whatever answers the prompt; the stream only records what was decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    /// Allowed this once.
    Allow,
    /// Allowed, and a rule was stored so the prompt does not return.
    AllowAlways,
    /// Allowed without the operator being asked, by a standing rule the
    /// session already held.
    ///
    /// Kept apart from [`PermissionDecision::Allow`] so that a transcript can
    /// say who let a call through. A session recorded before this existed
    /// records a rule's answer as `Allow`.
    AllowByRule,
    /// Denied.
    Deny,
}

impl PermissionDecision {
    /// Whether the call was let through.
    pub fn allowed(self) -> bool {
        matches!(self, Self::Allow | Self::AllowAlways | Self::AllowByRule)
    }
}

/// How a session gates tool calls.
///
/// Three, because three is what an operator cycles through without a menu:
/// plan and change nothing, be asked about every call no standing rule already
/// allows, or leave the decision to the backend. Each backend spells these its
/// own way and the bridge translates; nothing vendor-shaped travels with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Plan first, change nothing.
    Plan,
    /// Ask before any call a standing rule does not already allow.
    Ask,
    /// The backend decides which calls need asking about.
    Auto,
}

impl Mode {
    /// The name the shell calls it by.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Ask => "ask",
            Self::Auto => "auto",
        }
    }

    /// The next mode in the cycle, least permissive first, so one keypress
    /// from `plan` never lands
    /// on the mode that asks about the least.
    pub fn next(self) -> Self {
        match self {
            Self::Plan => Self::Ask,
            Self::Ask => Self::Auto,
            Self::Auto => Self::Plan,
        }
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What started a compaction of the conversation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactTrigger {
    /// The operator asked for it.
    Manual,
    /// The backend did it on its own, because the context was filling up.
    Auto,
    /// The backend did not say, or said it in a word Niobe does not know.
    #[default]
    Unstated,
}

/// How a shell command the backend moved to the background ended, as the
/// backend said.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommandEnded {
    /// The command, as the call that started it ran it.
    pub command: String,
    /// How it ended.
    pub how: CommandEnd,
    /// The status it exited with, where the backend named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

/// How a background command ended.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandEnd {
    /// It ran to its end.
    Finished,
    /// It ended failing.
    Failed,
    /// It was stopped before it ended: by the agent, the operator or the
    /// backend.
    Stopped,
    /// The backend said it ended in words this version does not read, kept
    /// as it said them where it said any.
    Unread {
        /// The backend's own word for how it ended.
        status: Option<String>,
    },
}

impl CommandEnded {
    /// Whether the command failed: it ended failing, or ran to an end with
    /// a status other than 0. A command stopped is not one that failed.
    pub fn failed(&self) -> bool {
        match self.how {
            CommandEnd::Failed => true,
            CommandEnd::Finished => self.exit_code.is_some_and(|code| code != 0),
            CommandEnd::Stopped | CommandEnd::Unread { .. } => false,
        }
    }

    /// How the end reads in words: `the background command `cargo test`
    /// failed with exit code 101`.
    pub fn said(&self) -> String {
        let how = match &self.how {
            CommandEnd::Finished => "finished".to_owned(),
            CommandEnd::Failed => "failed".to_owned(),
            CommandEnd::Stopped => "was stopped".to_owned(),
            CommandEnd::Unread {
                status: Some(status),
            } => format!("ended as `{status}`"),
            CommandEnd::Unread { status: None } => "ended".to_owned(),
        };
        let code = self
            .exit_code
            .map(|code| format!(" with exit code {code}"))
            .unwrap_or_default();
        format!(
            "the background command {} {how}{code}",
            quoted_command(&self.command)
        )
    }
}

/// A shell command as a notice names it: its first line in backticks, and
/// an ellipsis after it where more lines follow.
pub fn quoted_command(command: &str) -> String {
    let mut lines = command.lines();
    let first = lines.next().unwrap_or_default().trim();
    let more = match lines.next() {
        Some(_) => " …",
        None => "",
    };
    format!("`{first}{more}`")
}

/// How a sub-agent finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentOutcome {
    /// Finished its task.
    Completed,
    /// Failed.
    Failed,
    /// Killed from the Activity pane, or by a budget.
    Cancelled,
}

/// A file or directory a tool call works in, as the call's start names it:
/// what an editor marks while the call runs.
///
/// Read off the call's arguments by the backend, which knows its tools, and
/// named as [`crate::path::relative_to`] names it — relative to the
/// directory the session runs in, which the shell's tree of the repository
/// is rooted at: `src/lib.rs` inside it, `.` for the directory itself, `../x`
/// or an absolute path outside it ([`crate::path::is_inside`] tells which).
/// Never a claim that the path exists: it is what the call was asked to
/// touch.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Touch {
    /// The file or directory, without a trailing slash.
    pub path: String,
    /// What the call does there.
    pub kind: TouchKind,
}

impl Touch {
    /// The most touches one call's start is read with, by the backend that
    /// makes them and by the fold that keeps them. A call names a file or
    /// two; a log written by hand can name thousands, and a pane that marked
    /// them all would be marking nothing a person could read.
    pub const MOST_PER_CALL: usize = 64;

    /// The longest path, in bytes, a touch is read with, by the backend that
    /// makes it and by the fold that keeps it: a touch whose path is longer
    /// is dropped, and takes none of [`Touch::MOST_PER_CALL`]'s places. A
    /// path a system opens is shorter — `PATH_MAX` is 4,096 bytes on Linux
    /// and 1,024 on macOS — while a model, or a log written by hand, names
    /// whatever it likes, and a reader keeping each directory above a path
    /// of 200,000 directories would be keeping gigabytes.
    pub const MOST_BYTES: usize = 4_096;

    /// Whether `path` is short enough for a touch to name: see
    /// [`Touch::MOST_BYTES`].
    pub fn fits(path: &str) -> bool {
        path.len() <= Self::MOST_BYTES
    }
}

/// What a tool call does to the path a [`Touch`] names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TouchKind {
    /// Reads the file.
    Read,
    /// Searches in it, or lists it: a directory as often as a file.
    Search,
    /// Changes or writes the file.
    Edit,
}

/// Whose file an [`Event::FileChange`] changed.
///
/// An agent keeps notes for itself between sessions — what it learned about
/// the operator and the project — in files of its own outside the
/// repository. Writing one is part of how the agent works, not a change to
/// what is being built, so it is told apart here, by the backend that knows
/// where its agent keeps them, and nothing downstream has to know a path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeScope {
    /// A file of the project's, or one the backend could not place: every
    /// change is the project's unless the backend says otherwise.
    #[default]
    Project,
    /// One of the notes the agent keeps for itself.
    AgentMemory,
}

impl ChangeScope {
    /// Whether this is [`ChangeScope::Project`], which a recorded event
    /// leaves unwritten: every log written before the scope existed reads as
    /// what it was.
    pub fn is_project(&self) -> bool {
        match self {
            ChangeScope::Project => true,
            ChangeScope::AgentMemory => false,
        }
    }
}

/// Everything that can happen in a session.
///
/// Serialized internally tagged, so a recorded log is one JSON object per line
/// with a `type` field, readable without the schema in hand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// What is running. Produced first, and again whenever the model changes.
    SessionMeta(SessionMeta),

    /// The operator said something.
    UserMessage {
        /// The prompt as typed.
        text: String,
    },

    /// The operator's own commands, run with `!`, handed to the agent once
    /// they ended — each command, how it ended and what it printed — as a
    /// turn of its own, so the agent reads what they did and carries on.
    ///
    /// Its own event rather than an [`Event::UserMessage`]: the operator
    /// typed the commands, not these words, so it is not one of the
    /// session's prompts — not recalled, not what names the session — though
    /// it opens a turn as one does.
    CommandsHanded {
        /// The commands, as the operator typed them, oldest first.
        commands: Vec<String>,
        /// The words the agent was sent, whole.
        text: String,
    },

    /// The operator sent a prompt that reached no backend: the session was
    /// not attached to one, or the one it was attached to would not take it.
    ///
    /// Its own event rather than an [`Event::UserMessage`], because nothing
    /// was asked: it opens no turn, captions nothing, and is not one of the
    /// session's prompts. A log written before this event existed holds such
    /// a prompt as a user message followed by a notice, and reads as it did.
    PromptNotSent {
        /// The prompt as typed.
        text: String,
        /// Why the backend the session was attached to did not take it, in
        /// the words the bridge refused it with. `None` where no backend was
        /// attached, as in every record kept before a refusal was kept so.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
    },

    /// A prompt already folded in as an [`Event::UserMessage`] reached no
    /// backend after all: the backend refused it, or held it and could not
    /// hand it on, once something else had been folded in after it, so that
    /// it could no longer be kept as an [`Event::PromptNotSent`] in its place.
    ///
    /// It is read as the newest prompt of the turn it opened or joined with
    /// this text, since the shell says it of the last prompt it sent, or of
    /// one the backend held, behind which it held every later one. Where two
    /// held prompts read alike, which of them it is taken for changes no
    /// caption, and a turn the other reached still runs, as the older one
    /// keeps the turn it opened.
    ///
    /// It is still one of the session's prompts — the operator sent it, as
    /// they did one the backend withdrew ([`Event::PromptWithdrawn`]), and
    /// the history of prompts they recall lists it — but while that turn
    /// still runs, it captions neither the session nor the turn, the next
    /// prompt the turn took doing so where there is one, and a turn it
    /// opened is that next prompt's, or else no turn, as it would have been
    /// had the prompt been kept as never sent: unless the session's own
    /// agent has been heard at work in it since, or the operator's commands
    /// were handed on into it, which makes it a turn the backend runs. A
    /// turn that has ended is not rewritten.
    PromptUndelivered {
        /// The prompt as typed, as the message it was kept as holds it.
        text: String,
        /// Why it reached no backend, in the words the bridge said it with.
        why: String,
    },

    /// What the backend answered a side question the operator asked beside
    /// the conversation, while a turn ran or not.
    ///
    /// Never part of the conversation: the agent is not told of it, no turn
    /// is started, stopped or changed by it, and it captions nothing. The
    /// backend answers it from the conversation as it stands, with no tool,
    /// and bills it into its running totals as a request of its own, which
    /// no usage record of its own measures.
    SideAnswered {
        /// The question, as the operator asked it.
        question: String,
        /// The answer, or why there is none.
        answer: SideAnswer,
    },

    /// What the session is about, in a few words the backend had for it.
    ///
    /// The last one stands, so a backend that re-titles a session moves the
    /// caption with it. A session that never produces one is captioned from
    /// the operator's first message instead; see [`SessionState::caption`].
    ///
    /// [`SessionState::caption`]: crate::session::SessionState::caption
    Titled {
        /// The title, as the backend gave it.
        title: String,
    },

    /// A prompt the backend's model guessed the operator might send next,
    /// once a turn had ended: a few words — `run the tests`, `commit this` —
    /// the shell offers in an empty composer, to be taken or ignored.
    ///
    /// The backend's guess, never Niobe's and never something that happened
    /// in the conversation: it opens no turn, captions nothing and is no
    /// prompt of the session's until the operator sends it. The fold keeps
    /// the newest one until a turn begins or the conversation is cleared; see
    /// [`SessionState::suggestion`].
    ///
    /// [`SessionState::suggestion`]: crate::session::SessionState::suggestion
    PromptSuggested {
        /// The suggestion, as the backend worded it.
        text: String,
    },

    /// A fragment of the assistant's reply, as it streams.
    AssistantDelta {
        /// The fragment. Consumers append; they do not replace.
        text: String,
    },

    /// The assistant's reply, complete. Carries the whole message, so a
    /// consumer that joined late or dropped deltas still ends up correct.
    AssistantMessage {
        /// The finished message.
        text: String,
        /// The sub-agent that wrote it, or `None` for the session's own
        /// reply. A sub-agent's message never streams as
        /// [`Event::AssistantDelta`]s, so a message that names an agent is
        /// never the end of the reply the deltas were building.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentId>,
    },

    /// What the model said about what it is doing as it works, apart from
    /// its reply: the words of a thinking block the backend carries in full,
    /// as a line saying what it will look at next. Never the reply, so
    /// nothing that reads the reply — what a headless run prints, the
    /// decisions a reply states — reads it.
    Narration {
        /// The words, as the backend gave them.
        text: String,
        /// The sub-agent that said them, or `None` for the session's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentId>,
    },

    /// A tool call started.
    ToolCallStart {
        /// Correlates with the matching [`Event::ToolCallEnd`].
        id: ToolCallId,
        /// Tool name, as the backend spells it: `Read`, `Bash`, `Edit`.
        name: String,
        /// The arguments, rendered for display and for attribution.
        input: String,
        /// What the call does, in one line a person reads without knowing the
        /// tool's schema: the command, the file relative to the session's
        /// directory, the pattern searched for. Worded by the backend, which
        /// is what knows its tools' arguments. `None` means the backend had
        /// nothing better than `input` to say, and `input` is shown instead.
        #[serde(default)]
        summary: Option<String>,
        /// The sub-agent that made the call, or `None` for the session's own.
        /// Carried on the start alone: the end names the call, and the call
        /// names its agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentId>,
        /// The files and directories the call works in, at most
        /// [`Touch::MOST_PER_CALL`] of them, each path at most
        /// [`Touch::MOST_BYTES`] long, where the backend could read
        /// them off its arguments: empty for a call that names none, and in
        /// a record kept before calls carried them. Carried on the start
        /// alone, as `agent` is: a touch marks where a call is at work, which
        /// is from its start to its end, and the end names the call.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        touches: Vec<Touch>,
    },

    /// A tool call finished.
    ///
    /// `name` and `input` repeat what the start carried. The duplication is
    /// deliberate: the ledger attributes a call to a file and a category from
    /// this one event, without holding open state, and a consumer that missed
    /// the start still accounts for the call.
    ToolCallEnd {
        /// The id from the matching [`Event::ToolCallStart`].
        id: ToolCallId,
        /// Tool name.
        name: String,
        /// The arguments the call ran with.
        input: String,
        /// What the tool returned, as it will be fed back to the model.
        output: String,
        /// Size of `output` in bytes, before any trimming. This is the number
        /// any savings from trimming tool output are measured against.
        bytes: u64,
        /// Success, failure or denial.
        outcome: ToolOutcome,
        /// The start's one-line reading of the call, repeated for the same
        /// reason `name` and `input` are.
        #[serde(default)]
        summary: Option<String>,
        /// The status a shell command exited with, where the backend reported
        /// one. `None` for a call that runs no command, and for one whose
        /// command did not finish or whose status the backend did not say: a
        /// status is never inferred from the output.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// Why a call that did not succeed did not, in the backend's words and
        /// without the parts of them that other fields already carry — the
        /// exit status, the markup the model reads them in. `None` for a call
        /// that succeeded, and for a failure the backend gave no reason for,
        /// which is shown as exactly that rather than as a reason made up.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// The whole shell command the call ran, where it ran one: what the
        /// kind of work it did is read from ([`crate::work`]), since the
        /// arguments are the backend's to spell and the summary is one line
        /// of it. `None` for a call that runs no command, and in a record
        /// kept before calls carried it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        /// What the tool returned before Niobe's own trimming left lines out
        /// of it ([`crate::trim`]), where it did: `output` is then the
        /// shorter copy the model read, and `bytes` the size of this. `None`
        /// where nothing was trimmed, and where the whole could not be read
        /// back as it was written.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        untrimmed: Option<String>,
        /// The decision the call recorded, where it was a call to the tool
        /// with which Logos' MCP server records one
        /// ([`crate::decision::RECORDING_TOOL`]) and it succeeded: its `what`,
        /// shaped by [`crate::decision::recorded`]. The backend says which
        /// server is Logos' from what the server called itself, never from
        /// the name the operator gave it. `None` for every other call, for
        /// one that did not succeed, and in a record kept before calls
        /// carried it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decided: Option<String>,
        /// A thumbnail of each image the tool returned, in the order it
        /// returned them — a file the agent read that is a picture — where the
        /// backend carried the image's bytes and they decode
        /// ([`crate::thumbnail`]), a few kilobytes each in a record, which
        /// leaves out the sharp picture one carries live. Empty for every
        /// other call, and in a record kept before calls carried them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<crate::thumbnail::Thumbnail>,
    },

    /// The backend finished answering the operator's last prompt: every call
    /// of the turn has returned and nothing more is coming until the next
    /// prompt.
    ///
    /// Without it a session that is thinking and one that is waiting for the
    /// operator look the same between one tool call and the next.
    TurnEnded,

    /// The backend starts a turn of its own as soon as the turn ending now
    /// has ended: work it ran in the background — a sub-agent, a shell
    /// command — ended while that turn was under way, after the turn last
    /// took such news in, and the backend answers it in a turn rather than in
    /// the one ending; or a prompt the operator sent while it was busy is
    /// still held, not taken in, and the backend starts it as the turn
    /// after. Arrives just before that turn's [`Event::TurnEnded`].
    ///
    /// The background work has ended, and a held prompt is no turn yet, so
    /// nothing still running says another turn is coming; this does. It says
    /// nothing of how the session stands, which the turn that follows shows.
    TurnFollows,

    /// The backend took in a prompt the operator sent while it was busy with
    /// another — a turn running, a conversation being compacted — which it
    /// had held until then: the oldest such prompt it had not taken yet.
    ///
    /// Until this, or the end of the turn the prompt waited behind, the
    /// prompt is queued: the operator has sent it, and the model has not
    /// read it. A prompt sent while the backend was idle is taken at once
    /// and says nothing. It changes nothing the session counts.
    PromptTaken,

    /// The backend dropped a prompt the operator sent while it was busy,
    /// which it had held and not taken in — the oldest such prompt it still
    /// held — so the model never read it and no turn starts on it. A stop
    /// withdraws every prompt queued behind the turn it stops, so that
    /// nothing the operator sent while the turn ran goes on in its place.
    ///
    /// It changes nothing the session counts: the prompt was sent, and is
    /// one of the session's prompts, and it was answered by nothing.
    PromptWithdrawn,

    /// Tokens and, when reported, money.
    Usage(Usage),

    /// How much of the plan's usage windows is gone.
    ///
    /// Carried as an event rather than read off a backend handle so that a
    /// replayed session shows what the live one showed. A window Niobe worked
    /// out for itself would be a guess, and on a flat-rate plan it is the
    /// figure the operator steers by.
    UsageWindows(UsageWindows),

    /// How the session is billed, as the backend worked it out or the
    /// profile said.
    ///
    /// An event of its own rather than a field of [`SessionMeta`], because a
    /// backend may learn it only once the session has run a turn — the
    /// `claude` CLI names the provider that served a model in the turn's
    /// closing report — and a fresh `SessionMeta` then would restate a model
    /// the operator may have just moved off. The last report stands.
    Billing {
        /// How the session is billed from here on.
        billing: Billing,
    },

    /// That the session's models are served through a provider other than
    /// the model maker's own API — a cloud such as Bedrock or Vertex, or a
    /// gateway — which bills at rates of its own under ids of its own.
    ///
    /// Tokens no bill has covered yet are then not valued at the maker's
    /// list price, which is not what that provider charges: they are owed
    /// for unpriced ([`crate::session::Owed::served_elsewhere`]). Said once,
    /// and it stands for the session.
    ServedElsewhere,

    /// What the backend said of the account it is signed in with, which it
    /// can say before any turn.
    ///
    /// Each backend names its own plans, so the plan is carried as the
    /// backend wrote it and shown that way: it is a name, never read for how
    /// the session is billed, which [`Event::Billing`] says. The last report
    /// stands.
    Account {
        /// The subscription plan the sign-in is on, in the backend's words
        /// (`Claude Ultra`); `None` where the backend said nothing of one, as
        /// for a sign-in that is an API key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan: Option<String>,
    },

    /// The model the backend's own settings start the session on, and the
    /// effort they start it at, as the backend said before any turn named the
    /// model it runs.
    ///
    /// The model a turn reports, in [`Event::SessionMeta`], and one the
    /// operator chose are truer, so this names the session's model only until
    /// either has, and is what a change the backend refuses falls back to
    /// where nothing else is known.
    ModelConfigured {
        /// The model, as the backend names it.
        model: String,
        /// How hard the model works on a turn, in the backend's word for
        /// it (`high`), where its settings say; `None` where they say
        /// nothing, which an event recorded before it was read reads as.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },

    /// What every request of a fresh conversation carries before a word of
    /// it is said, as the backend counted it before any turn. The last report
    /// stands, and a clear of the conversation keeps it: it is the backend's
    /// setup, not the conversation's.
    BaseContext(BaseContext),

    /// How much the main agent's last request put in front of the model.
    ///
    /// Carried apart from [`Event::Usage`] because a usage record is money
    /// and tokens for any agent, and this is the size of one conversation's
    /// prompt: a sub-agent's requests are billed to the session but fill a
    /// context of their own.
    Context(Context),

    /// The backend started the conversation over, at the operator's word:
    /// nothing said before this point is in front of the model any more.
    ///
    /// The session it ends and the one it starts are two: the fold forgets
    /// everything the session did — its calls, sub-agents, errors, title,
    /// turns and what it spent — and keeps what the backend and the account
    /// say (the model and mode, the plan's windows, how it is billed, the
    /// commands, models and servers on offer). A store records it as the
    /// first event of a session of its own, so the one before it replays with
    /// its own figures. A backend that names its conversations says what the
    /// new one is called with a fresh [`Event::SessionMeta`].
    Cleared,

    /// The backend began compacting the conversation: summarising what was
    /// said so that the requests after it carry less.
    ///
    /// A phase of the turn rather than a reply: until
    /// [`Event::CompactionEnded`], what the session is waiting on is the
    /// summary, not the model thinking about the last prompt. No backend
    /// reports how far along a compaction is, so nothing here says.
    CompactionStarted,

    /// The backend stopped compacting, whether or not it compacted anything.
    CompactionEnded,

    /// The backend compacted the conversation: from here on the model is sent
    /// a summary in place of what came before.
    ///
    /// What it shrank to is measured by the next request
    /// ([`Event::Context`]); until then `after` is the most a consumer has.
    Compacted {
        /// Who started it.
        #[serde(default)]
        trigger: CompactTrigger,
        /// Every prompt token the conversation held before it, as the backend
        /// measured it. `None` where the backend did not say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<u64>,
        /// The tokens the backend says the conversation holds after it: the
        /// summary and what was kept, without the system prompt and tools
        /// every request sends beside them. A floor under the next request's
        /// prompt, then, and not a measurement of one. `None` where the
        /// backend did not say, which a session stored before it was read
        /// is too.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
    },

    /// The process the session ran in stopped while a turn, or a sub-agent
    /// working in the background after its turn, was running — the operator
    /// quit, or it was killed and this is recorded when the session is taken
    /// up again. A session taken up again after its process stopped between
    /// turns records it then too, with nothing running: what that process
    /// last reported of the plan's windows is no reading a turn of the next
    /// one is measured from.
    ///
    /// The turn ends here, cut: the next prompt opens a turn of its own rather
    /// than joining one a process that is gone was running, and nothing the
    /// turn or an agent had running reports an end after this. What the turn is timed to
    /// is the event before this one, since nothing happened in it after that.
    SessionLeft,

    /// The process the session ran in ended between turns, and the session
    /// goes on in another the backend starts on the same conversation —
    /// the `claude` CLI stopped by a signal with no turn running, carried on
    /// with `--resume` at the next prompt, or one a transcript shows ended
    /// without its accounting before the next took the session up. Not an
    /// end of the session, nor of a turn: what the process left running in
    /// the background was said to have ended before this.
    ///
    /// It says what [`Event::SessionLeft`] says of the money: a backend's
    /// bill is a running total of its own process, and the one that carries
    /// the session on bills from the totals it restored, so whatever no bill
    /// of the ended process had reached is in no later bill, and the
    /// session's cost is a floor from here on.
    ProcessEnded,

    /// A tool call is waiting on the operator.
    PermissionRequest {
        /// The call being gated.
        id: ToolCallId,
        /// Tool name.
        tool: String,
        /// The arguments the operator is approving.
        input: String,
        /// The one thing the call acts on — a shell command, a path, a URL —
        /// where the backend can name it. This is what a standing answer is
        /// written about, so a call with no target can only be answered for
        /// the whole tool. `None` means the backend did not say, never that
        /// the call acts on nothing.
        #[serde(default)]
        target: Option<String>,
        /// What the call would do, where the backend knows the tool well
        /// enough to read it out of `input`. `None` leaves `input` to be
        /// shown as it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal: Option<Proposal>,
        /// Why the backend asked, in its own words, where it said: a command
        /// it could not check, a path outside the project. Shown with the
        /// question, since a call that looks routine is not one the backend
        /// would have stopped on. `None` is that it gave none, which is no
        /// claim that the call is routine.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// The sub-agent whose call is waiting, or `None` for the session's
        /// own. It says who is asking and nothing more: a standing answer is
        /// about the tool and its target, whichever agent asked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentId>,
        /// Whether the backend lets no standing answer answer this call:
        /// only the operator, for this call alone. No rule already kept
        /// allows it, and none is offered to keep — the backend refuses to
        /// keep one itself here, as for a skill whose hooks would run
        /// commands for the rest of the session, which a rule would let a
        /// changed skill bring in unasked. `false` is that the backend said
        /// nothing of it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        no_standing_answer: bool,
    },

    /// The operator answered a permission request.
    PermissionResponse {
        /// The call that was gated.
        id: ToolCallId,
        /// What was decided.
        decision: PermissionDecision,
        /// What the operator wrote instead of choosing one of the answers on
        /// offer, which the backend hands the agent with the refusal. `None`
        /// for every answer that was only a choice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        /// What the operator answered the questions the call put to them
        /// ([`crate::Action::Questions`]), one entry a question, in the
        /// order asked. Empty for every call that asked leave rather than a
        /// question, and for a question refused unanswered.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        answers: Vec<crate::Answered>,
    },

    /// The backend stopped asking about a call: the turn it gated was
    /// interrupted before an answer came. An answer given after this reaches
    /// nothing, so the question is not left open.
    PermissionWithdrawn {
        /// The call that had been gated.
        id: ToolCallId,
    },

    /// How tool calls are gated: the mode a session started under, or the one
    /// the operator moved it to.
    ModeSelected {
        /// The mode from here on.
        mode: Mode,
    },

    /// The backend gates tool calls in a way that is none of [`Mode`]'s — the
    /// CLI's `acceptEdits` or `bypassPermissions`, which a profile's own
    /// arguments can start it in — so the session is in no mode the shell can
    /// name until a [`Event::ModeSelected`] says otherwise. Without it the
    /// mode the session left would stand, and the shell would show `plan` or
    /// `ask` over a backend that asks about nothing.
    ModeUnknown,

    /// The model the operator asked the session to answer with.
    ///
    /// A backend applies it from its next turn and says what it ended up on
    /// with a fresh [`Event::SessionMeta`], which may name the model
    /// differently from the way it was asked for — an alias resolves to an id.
    /// Until then, or until the backend refuses it with
    /// [`Event::ModelRefused`], this is the honest answer to what the session
    /// is on.
    ModelSelected {
        /// The model, as the operator named it.
        model: String,
    },

    /// The backend refused the model the operator last chose, so the session
    /// is still on the one the backend last reported with a
    /// [`Event::SessionMeta`].
    ///
    /// Without it the operator's choice would stand until the next
    /// `SessionMeta`, and the session would be shown, priced and measured
    /// against a model that is not running.
    ModelRefused {
        /// The model the backend is running, where it has said: the one a
        /// change it took before this one put it on, which a later
        /// `SessionMeta` has not yet confirmed. `None` goes back to what the
        /// last `SessionMeta` reported, or to no model where there was none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        back_to: Option<String>,
    },

    /// A tool call changed a file, and by how many lines.
    ///
    /// Produced only for a call that succeeded: a refused or broken edit
    /// changed nothing, and counting it would put a file in the change set
    /// that is not in the diff.
    ///
    /// `added` and `removed` are `None` where the call did not carry enough to
    /// count them — an overwrite whose previous contents the backend never
    /// showed, a replacement it applied an unreported number of times, a file
    /// whose edits are not lines at all. `None` is "not stated", never zero:
    /// a zero here would claim the call left that side of the file alone,
    /// which is the difference between a count and a guess. Whatever shows
    /// these reads the session's figure as a floor while any are `None`.
    ///
    /// Counted with [`crate::diff`] by whichever backend produced it, so that
    /// two backends cannot disagree about what a changed line is.
    ///
    /// Arrives directly after the [`Event::ToolCallEnd`] of the call that
    /// made the change, which is how a transcript puts the change under the
    /// call.
    FileChange {
        /// The file, as the backend named it: relative to the directory the
        /// session runs in, which the shell's tree of the repository is
        /// rooted at, where the backend could say, and absolute where it
        /// could not.
        path: String,
        /// Lines added, where the call said enough to count them.
        added: Option<u64>,
        /// Lines removed, where the call said enough to count them.
        removed: Option<u64>,
        /// The lines that changed, in the order they sit in the file, where
        /// the backend reported them. Empty where it did not: a change is
        /// then shown by its counts alone, never by a diff rebuilt from the
        /// file as it is now.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hunks: Vec<crate::diff::Hunk>,
        /// Whose file it is: the project's, or one of the agent's own notes,
        /// which the session's figures leave out.
        #[serde(default, skip_serializing_if = "ChangeScope::is_project")]
        scope: ChangeScope,
    },

    /// The operator saved a file in the shell's Editor: what it held when
    /// the Editor read it, made what they wrote — their change, not the
    /// agent's, which the session's figures leave out and, unless
    /// `hand_edits` is off, the agent is told of with the next prompt sent.
    ///
    /// Recorded by the shell once the file is written, so a session read
    /// back shows the save where it was made.
    OperatorEdit {
        /// The file, relative to the directory the session runs in.
        path: String,
        /// Lines added, where the two texts could be compared.
        added: Option<u64>,
        /// Lines removed, where the two texts could be compared.
        removed: Option<u64>,
        /// The lines that changed, as one hunk over the file; empty where
        /// the two texts could not be compared.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hunks: Vec<crate::diff::Hunk>,
    },

    /// The agent was told, after a prompt it took in, which files the
    /// operator saved since it was last told: what crossed beside the
    /// prompt, which the record keeps as it was typed.
    EditsHanded {
        /// The files it was told of.
        paths: Vec<String>,
    },

    /// A shell command the session ran was a test run, and this is what it
    /// reported.
    ///
    /// Recognised and read by [`crate::test_run`], whichever backend ran it.
    /// Arrives directly after the [`Event::ToolCallEnd`] of the call, and only
    /// for a call that ran: a refused one ran no tests.
    TestRun {
        /// The call that ran the tests.
        id: ToolCallId,
        /// The counts the run's own summary gave, summed over its test
        /// binaries. `None` where its output did not hold the whole run — it
        /// was filtered, cut short or did not build — or its exit status did
        /// not say it ran to the end: a run whose result was not read, never
        /// one of no tests.
        counts: Option<crate::test_run::TestCounts>,
        /// The status the command exited with, where the backend reported
        /// one, as [`Event::ToolCallEnd`] carries it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// Whether the run is known to have failed after its tests started:
        /// its counts say a test failed or, where they were not read, what is
        /// left of its output says so, as [`crate::test_run::failed`] reads
        /// it. A build that failed ran no tests and is not a failed run.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        failed: bool,
        /// The tests each failing binary named, in the order they ran, where
        /// what is left of its output holds that binary's whole list, as
        /// [`crate::test_run::failures`] reads it. Each list is its binary's,
        /// and together they are never known to be the run's whole list.
        ///
        /// A record written when only the last list was kept holds one list
        /// rather than an array of them, and reads as that one.
        #[serde(
            default,
            skip_serializing_if = "Vec::is_empty",
            deserialize_with = "crate::test_run::one_or_many"
        )]
        failures: Vec<crate::test_run::FailedTests>,
    },

    /// A sub-agent started.
    AgentSpawn {
        /// The new agent.
        id: AgentId,
        /// The agent that spawned it, if it was not the session itself.
        parent: Option<AgentId>,
        /// The kind of agent it was asked to be — `Explore`,
        /// `general-purpose`, an agent the operator defined — where the call
        /// that spawned it named one. The shell names the agent's rows by it.
        /// `None` where the call named none, and in a record written before
        /// the kind was kept apart, whose label still carries it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        /// What it was spawned to do, for the Activity pane.
        label: String,
    },

    /// What a sub-agent's backend reported about it after it started: the
    /// model it answers with, how large its conversation has grown, and the
    /// last thing it was seen doing.
    ///
    /// Each field is `None` where this report says nothing about it, and a
    /// consumer keeps what an earlier report said. None of it is ever filled
    /// in by Niobe: a model the backend did not name, or a step it did not
    /// report, stays unknown rather than being inferred from the spawn.
    AgentProgress {
        /// The agent this is about.
        id: AgentId,
        /// The model the agent's own messages were answered by.
        #[serde(default)]
        model: Option<String>,
        /// The tokens in the agent's conversation at its latest message —
        /// its input, cache reads and writes and output, as one total the
        /// backend counted. A size, not a spend: each message re-reads the
        /// conversation, so what the agent was billed is larger, and the
        /// total has no split to price it by. What it cost is in the
        /// session's usage records, which do not say which agent spent it.
        #[serde(default)]
        context_tokens: Option<u64>,
        /// One line of what the agent was last observed doing, worded by the
        /// backend: the step it is on while it runs (`Reading
        /// catalog/cache.py`), and the first line of its own answer once it
        /// has stopped. Never a description of what it intends.
        #[serde(default)]
        latest: Option<String>,
    },

    /// A sub-agent finished.
    AgentExit {
        /// The agent that finished.
        id: AgentId,
        /// How it finished.
        outcome: AgentOutcome,
    },

    /// A call the session made is addressed to one of its sub-agents: a
    /// message sent to it, which sets a finished agent to work again and
    /// reaches a running one between its steps. Said just after the call's
    /// start, only where the backend could tell from the call's arguments
    /// which of the agents the session spawned it names; a call to an agent
    /// it cannot tell says nothing.
    Addressed {
        /// The call, as its [`Event::ToolCallStart`] named it.
        call: ToolCallId,
        /// The sub-agent it is addressed to, by the id it was spawned with.
        agent: AgentId,
    },

    /// A shell command the backend moved to the background is running: the
    /// call that started it has ended, and the command goes on until an
    /// [`Event::BackgroundCommandEnded`] names the same call. The backend
    /// takes its end as a prompt of its own, so a session with one running
    /// has a turn still to come.
    BackgroundCommandStarted {
        /// The call that started the command.
        id: ToolCallId,
    },

    /// The background command call `id` started has ended, however it
    /// ended.
    BackgroundCommandEnded {
        /// The call that started the command.
        id: ToolCallId,
        /// How it ended, as the backend said. `None` in a record from before
        /// events carried it, where a notice beside it says so instead.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ended: Option<CommandEnded>,
    },

    /// When the backend will next start a turn of the agent's own accord, on
    /// a wakeup the agent asked it for, as the backend reported it. Replaces
    /// the one before: a backend holds one wakeup pending at a time.
    ///
    /// The session ends it itself where the backend's process ends, since the
    /// process that held the wakeup is gone with it.
    Wakeup {
        /// When it fires, in seconds since the Unix epoch, as the backend
        /// scheduled it. `None` once none is pending: it fired, or the agent
        /// cancelled it.
        at: Option<u64>,
    },

    /// Every command the backend offers to run from a prompt, as it now
    /// stands. Replaces the list before it whole: a backend sends it again
    /// when the list changes, and a command it no longer lists is one it will
    /// no longer run.
    Commands {
        /// The commands, in the backend's order.
        commands: Vec<SlashCommand>,
    },

    /// Every MCP server the backend has configured for the session, as they
    /// now stand. Replaces the list before it whole, as [`Event::Commands`]
    /// does.
    McpServers {
        /// The servers, in the backend's order.
        servers: Vec<McpServer>,
    },

    /// Every model the backend offers to run the session on, as it now
    /// stands. Replaces the list before it whole, as [`Event::Commands`] does.
    Models {
        /// The models, in the backend's order.
        models: Vec<ModelOption>,
    },

    /// The backend's own total for a turn is not what the turn's messages
    /// added up to.
    ///
    /// Every pane derives its figures from the per-message records, so a
    /// difference between them and the backend's figure is something the
    /// operator has to be able to see, and trace: the event carries what a
    /// report of it needs — the backend's own name for the conversation and
    /// the messages that never said what they finished at. Which turn it was
    /// and when are where the event stands in the session. Whatever the
    /// backend reported beyond the messages is not added to any total by this
    /// event; where the backend bills it, the turn's bill already carries it.
    TurnTotalDiffers {
        /// What the turn's messages reported, summed.
        per_message: TokenCounts,
        /// What the backend reported for the turn as a whole.
        reported: TokenCounts,
        /// The backend's own id for the conversation, where it named one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backend_session: Option<String>,
        /// The turn's messages whose stream ended before it reported the
        /// count the message finished at, each as the backend names it.
        /// Counted from an earlier figure where the backend gave one, and not
        /// at all where it gave none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unfinished: Vec<String>,
    },

    /// Something happened in the session that is neither a message nor a
    /// failure: a context compaction, a retried request, a backend saying what
    /// it is doing. Kept in the stream rather than shown and forgotten,
    /// because a turn whose numbers jump is explained by the notice that ran
    /// between them.
    Notice {
        /// The line, as it will be shown.
        message: String,
    },

    /// The plan's usage limit refused the session's request, in the backend's
    /// words, which say when the window starts over. Shown as a notice is:
    /// the operator did nothing wrong and the session goes on once the window
    /// does. Apart from [`Event::Notice`] because the turn it ends did not do
    /// its work, which is what a caller of a headless turn has to be told,
    /// and a notice's words are no way to tell it.
    LimitReached {
        /// The line, as it will be shown.
        message: String,
    },

    /// The backend could not authenticate the session's request — the
    /// account it runs under is signed out, or its sign-in expired or was
    /// refused — in the backend's words. Apart from [`Event::Error`] because
    /// what ends it is the operator's to do, and something the shell can do
    /// for them: sign in again with the backend's own CLI, after which the
    /// session goes on. Niobe never reads or writes the sign-in itself.
    SignInNeeded {
        /// The line, as it will be shown.
        message: String,
    },

    /// The operator pressed a key after something had happened, as earlier
    /// releases recorded for a sheet of what happened since. Nothing produces
    /// it now and nothing reads it; it stays so that a store holding it still
    /// reads back.
    Looked,

    /// What the backend reported about the goal the operator set: that one
    /// was set, how a check of it went, or that it was cleared; see
    /// [`crate::goal`].
    Goal {
        /// What was reported.
        report: crate::goal::GoalReport,
    },

    /// Something went wrong.
    Error {
        /// The message, as it will be shown.
        message: String,
        /// Whether the session ended with it.
        fatal: bool,
    },
}

impl Event {
    /// Whether this is a report the backend makes of itself — what it offers,
    /// the account it is signed in with, how that is billed, where the plan's
    /// windows stand, the model it starts on — which a backend makes as it
    /// starts, whether or not anything is then done in the session.
    ///
    /// A session that holds nothing else is one the operator opened and left:
    /// the journal keeps such reports back until something else happens, so
    /// that it lists no session nobody used.
    pub fn reports_the_backend_alone(&self) -> bool {
        match self {
            Event::UsageWindows(_)
            | Event::Billing { .. }
            | Event::ServedElsewhere
            | Event::Account { .. }
            | Event::ModelConfigured { .. }
            | Event::BaseContext(_)
            | Event::Commands { .. }
            | Event::McpServers { .. }
            | Event::Models { .. } => true,
            Event::SessionMeta(_)
            | Event::UserMessage { .. }
            | Event::CommandsHanded { .. }
            | Event::PromptNotSent { .. }
            | Event::PromptUndelivered { .. }
            | Event::Titled { .. }
            | Event::SideAnswered { .. }
            | Event::PromptSuggested { .. }
            | Event::AssistantDelta { .. }
            | Event::AssistantMessage { .. }
            | Event::Narration { .. }
            | Event::ToolCallStart { .. }
            | Event::ToolCallEnd { .. }
            | Event::TurnEnded
            | Event::TurnFollows
            | Event::PromptTaken
            | Event::PromptWithdrawn
            | Event::Usage(_)
            | Event::Context(_)
            | Event::Cleared
            | Event::CompactionStarted
            | Event::CompactionEnded
            | Event::Compacted { .. }
            | Event::SessionLeft
            | Event::ProcessEnded
            | Event::PermissionRequest { .. }
            | Event::PermissionResponse { .. }
            | Event::PermissionWithdrawn { .. }
            | Event::ModeSelected { .. }
            | Event::ModeUnknown
            | Event::ModelSelected { .. }
            | Event::ModelRefused { .. }
            | Event::FileChange { .. }
            | Event::OperatorEdit { .. }
            | Event::EditsHanded { .. }
            | Event::TestRun { .. }
            | Event::AgentSpawn { .. }
            | Event::AgentProgress { .. }
            | Event::Addressed { .. }
            | Event::AgentExit { .. }
            | Event::BackgroundCommandStarted { .. }
            | Event::BackgroundCommandEnded { .. }
            | Event::Wakeup { .. }
            | Event::TurnTotalDiffers { .. }
            | Event::Notice { .. }
            | Event::LimitReached { .. }
            | Event::Looked
            | Event::Goal { .. }
            | Event::SignInNeeded { .. }
            | Event::Error { .. } => false,
        }
    }

    /// Whether this is the session's own agent at work — answering, saying
    /// what it is doing, or calling a tool — which it does only inside a
    /// turn, so it is the first word of a turn the backend started without a
    /// prompt. A sub-agent is not: one launched in the background works on
    /// after the turn that launched it ended. Nor is a command the operator
    /// ran with `!`, which is recorded as a call of no agent's.
    ///
    /// The one rule for it: the fold opens a turn on it, and a bridge and
    /// `niobe -p` read a turn as under way from it, so the three agree on
    /// when one began.
    pub fn is_main_agent_at_work(&self) -> bool {
        match self {
            Event::AssistantDelta { .. } => true,
            Event::AssistantMessage { agent, .. } | Event::Narration { agent, .. } => {
                agent.is_none()
            }
            Event::ToolCallStart { agent, name, .. } => agent.is_none() && name != OPERATOR_SHELL,
            Event::SessionMeta(_)
            | Event::UserMessage { .. }
            | Event::CommandsHanded { .. }
            | Event::PromptNotSent { .. }
            | Event::PromptUndelivered { .. }
            | Event::Titled { .. }
            | Event::SideAnswered { .. }
            | Event::PromptSuggested { .. }
            | Event::ToolCallEnd { .. }
            | Event::TurnEnded
            | Event::TurnFollows
            | Event::PromptTaken
            | Event::PromptWithdrawn
            | Event::Usage(_)
            | Event::UsageWindows(_)
            | Event::Billing { .. }
            | Event::ServedElsewhere
            | Event::Account { .. }
            | Event::ModelConfigured { .. }
            | Event::BaseContext(_)
            | Event::Context(_)
            | Event::Cleared
            | Event::CompactionStarted
            | Event::CompactionEnded
            | Event::Compacted { .. }
            | Event::SessionLeft
            | Event::ProcessEnded
            | Event::PermissionRequest { .. }
            | Event::PermissionResponse { .. }
            | Event::PermissionWithdrawn { .. }
            | Event::ModeSelected { .. }
            | Event::ModeUnknown
            | Event::ModelSelected { .. }
            | Event::ModelRefused { .. }
            | Event::FileChange { .. }
            | Event::OperatorEdit { .. }
            | Event::EditsHanded { .. }
            | Event::TestRun { .. }
            | Event::AgentSpawn { .. }
            | Event::AgentProgress { .. }
            | Event::Addressed { .. }
            | Event::AgentExit { .. }
            | Event::BackgroundCommandStarted { .. }
            | Event::BackgroundCommandEnded { .. }
            | Event::Wakeup { .. }
            | Event::Commands { .. }
            | Event::McpServers { .. }
            | Event::Models { .. }
            | Event::TurnTotalDiffers { .. }
            | Event::Notice { .. }
            | Event::LimitReached { .. }
            | Event::Looked
            | Event::Goal { .. }
            | Event::SignInNeeded { .. }
            | Event::Error { .. } => false,
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_change_to_the_project_is_written_as_before_and_one_to_the_agents_notes_says_so() {
        let change = |scope| Event::FileChange {
            path: "a.md".to_owned(),
            added: Some(1),
            removed: Some(0),
            hunks: Vec::new(),
            scope,
        };
        let project = serde_json::to_string(&change(ChangeScope::Project))
            .expect("the temporary directory is writable");
        assert_eq!(
            project,
            r#"{"type":"file_change","path":"a.md","added":1,"removed":0}"#
        );
        let read: Event = serde_json::from_str(&project).expect("read back");
        assert_eq!(read, change(ChangeScope::Project));

        let memory = serde_json::to_string(&change(ChangeScope::AgentMemory))
            .expect("the temporary directory is writable");
        assert!(memory.contains(r#""scope":"agent_memory""#), "{memory}");
        let read: Event = serde_json::from_str(&memory).expect("read back");
        assert_eq!(read, change(ChangeScope::AgentMemory));
    }

    #[test]
    fn a_window_stored_with_a_level_that_was_not_a_number_reads_back_as_none() {
        let stored = r#"{"five_hour":{"utilization":null,"resets_at":1},"seven_day":{"utilization":0.2,"resets_at":null},"using_overage":false}"#;

        let windows: UsageWindows =
            serde_json::from_str(stored).expect("a stored record reads back");

        assert_eq!(windows.five_hour, None);
        assert_eq!(
            windows.seven_day,
            Some(UsageWindow {
                utilization: 0.2,
                resets_at: None
            })
        );
    }

    #[test]
    fn a_window_stored_before_overage_was_kept_reads_it_as_unreported() {
        let stored = r#"{"five_hour":null,"seven_day":null,"using_overage":true}"#;
        let windows: UsageWindows =
            serde_json::from_str(stored).expect("a stored record reads back");
        assert_eq!(windows.overage, Overage::Unreported);
        assert!(windows.using_overage);
    }

    #[test]
    fn a_refusal_of_extra_usage_and_its_reason_survive_the_store() {
        for overage in [
            Overage::Unreported,
            Overage::Allowed,
            Overage::Refused(OverageRefusal::OutOfCredits),
            Overage::Refused(OverageRefusal::Unstated),
        ] {
            let windows = UsageWindows {
                five_hour: None,
                seven_day: None,
                using_overage: false,
                overage,
            };
            let stored =
                serde_json::to_string(&Event::UsageWindows(windows)).expect("an event is written");
            let read: Event = serde_json::from_str(&stored).expect("and read back");
            assert_eq!(read, Event::UsageWindows(windows), "{stored}");
        }
    }

    #[test]
    fn a_window_whose_level_is_not_a_number_survives_the_store() {
        let windows = UsageWindows {
            five_hour: Some(UsageWindow {
                utilization: f64::NAN,
                resets_at: Some(1),
            }),
            seven_day: None,
            using_overage: true,
            overage: crate::event::Overage::Unreported,
        };

        let stored =
            serde_json::to_string(&Event::UsageWindows(windows)).expect("an event is written");
        let read: Event = serde_json::from_str(&stored).expect("and read back");

        assert_eq!(
            read,
            Event::UsageWindows(UsageWindows {
                five_hour: None,
                seven_day: None,
                using_overage: true,
                overage: crate::event::Overage::Unreported,
            })
        );
    }
    use super::*;

    /// A side answer keeps which kind it is and its words through the store's
    /// encoding, so an answer read back is not read as one never given.
    #[test]
    fn a_side_answer_reads_back_as_it_was_written() {
        for answer in [
            SideAnswer::Said("In src/lib.rs.".to_owned()),
            SideAnswer::Unanswered("no answer came back".to_owned()),
        ] {
            let event = Event::SideAnswered {
                question: "Where?".to_owned(),
                answer,
            };
            let json = serde_json::to_string(&event).expect("an event encodes");
            let back: Event = serde_json::from_str(&json).expect("it decodes");
            assert_eq!(back, event, "{json}");
        }
    }

    /// A configured model stored before its effort was read reads back with
    /// no effort, and one stored with an effort keeps it.
    #[test]
    fn a_stored_configured_model_reads_back_with_its_effort_or_with_none() {
        let old: Event =
            serde_json::from_str(r#"{"type":"model_configured","model":"claude-opus-5-5"}"#)
                .expect("a configured model stored with no effort reads");
        assert_eq!(
            old,
            Event::ModelConfigured {
                model: "claude-opus-5-5".to_owned(),
                effort: None,
            }
        );

        let new = Event::ModelConfigured {
            model: "claude-opus-5-5".to_owned(),
            effort: Some("max".to_owned()),
        };
        let stored = serde_json::to_string(&new).expect("it is stored");
        let read: Event = serde_json::from_str(&stored).expect("and read back");
        assert_eq!(read, new);
    }

    /// A meta stored before its model could be absent holds the model as a
    /// string, and still reads as that model; one stored with none reads
    /// back with none.
    #[test]
    fn a_stored_meta_reads_back_with_its_model_or_with_none() {
        let old: Event = serde_json::from_str(
            r#"{"type":"session_meta","backend":"claude","profile":"max","model":"claude-opus-5","backend_session":"conv-1"}"#,
        )
        .expect("a meta stored with a model reads");
        let Event::SessionMeta(old) = old else {
            panic!("read as another event: {old:?}");
        };
        assert_eq!(old.model.as_deref(), Some("claude-opus-5"));

        let unnamed = Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: None,
            backend_session: Some("conv-1".to_owned()),
        });
        let stored = serde_json::to_string(&unnamed).expect("a meta serializes");
        let read: Event = serde_json::from_str(&stored).expect("a meta it wrote reads");
        assert_eq!(read, unnamed);
    }

    #[test]
    fn usage_tokens_counts_cache_traffic() {
        let usage = Usage {
            input: 10,
            output: 20,
            cache_read: 30,
            cache_write: 40,
            cache_write_1h: Some(0),
            reasoning: 50,
            model: "opus-5".to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        };
        assert_eq!(usage.tokens(), 150);
    }

    #[test]
    fn one_hour_cache_writes_are_a_share_of_cache_write_not_more_tokens() {
        let usage = Usage {
            input: 10,
            output: 20,
            cache_read: 30,
            cache_write: 40,
            cache_write_1h: Some(25),
            reasoning: 50,
            model: "opus-5".to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        };
        assert_eq!(usage.tokens(), 150);
    }

    #[test]
    fn a_usage_record_written_before_settlement_was_kept_reads_as_unsaid() {
        let json = r#"{"type":"usage","input":1,"output":2,"cache_read":3,"cache_write":4,"reasoning":0,"model":"opus-5","cost_usd":0.5}"#;
        let Event::Usage(old) = serde_json::from_str(json).expect("an old record reads") else {
            panic!("a usage record read as something else");
        };
        assert_eq!(old.settles_model, None);

        let said = json.replace(
            "\"cost_usd\":0.5",
            "\"cost_usd\":0.5,\"settles_model\":false",
        );
        let Event::Usage(said) = serde_json::from_str(&said).expect("a new record reads") else {
            panic!("a usage record read as something else");
        };
        assert_eq!(said.settles_model, Some(false));

        // Written and read back, an unsaid settlement stays unsaid rather than
        // becoming a `false` the producer never wrote.
        let line = serde_json::to_string(&Event::Usage(old)).expect("it serializes");
        let Event::Usage(read) = serde_json::from_str(&line).expect("it reads back") else {
            panic!("a usage record read back as something else: {line}");
        };
        assert_eq!(read.settles_model, None, "{line}");
    }

    #[test]
    fn a_usage_record_without_one_hour_writes_reads_the_split_as_unreported() {
        let json = r#"{"type":"usage","input":1,"output":2,"cache_read":3,"cache_write":4,"reasoning":0,"model":"opus-5","cost_usd":null}"#;
        let event: Event = serde_json::from_str(json).expect("a record from before the field");
        let Event::Usage(usage) = event else {
            panic!("the record is a usage record: {event:?}");
        };
        assert_eq!(usage.cache_write, 4);
        assert_eq!(usage.cache_write_1h, None);
        let line = serde_json::to_string(&Event::Usage(usage)).expect("a record serializes");
        assert!(!line.contains("cache_write_1h"), "{line}");
    }

    #[test]
    fn a_test_run_from_before_the_failed_field_reads_as_not_known_to_have_failed() {
        let json = r#"{"type":"test_run","id":"t","counts":null,"exit_code":101}"#;
        let event: Event = serde_json::from_str(json).expect("a record from before the field");
        let Event::TestRun { failed, .. } = event else {
            panic!("the record is a test run: {event:?}");
        };
        assert!(!failed);
    }

    #[test]
    fn a_failed_run_survives_the_round_trip_and_a_run_not_known_to_have_failed_writes_nothing() {
        let run = |failed| Event::TestRun {
            id: ToolCallId::new("t"),
            counts: None,
            exit_code: Some(101),
            failed,
            failures: Vec::new(),
        };
        for failed in [true, false] {
            let line = serde_json::to_string(&run(failed)).expect("a test run record");
            let read: Event = serde_json::from_str(&line).expect("what was written reads back");
            assert_eq!(read, run(failed));
            assert_eq!(line.contains("failed"), failed, "{line}");
        }
    }

    #[test]
    fn the_tests_a_run_named_survive_the_round_trip_and_none_writes_nothing() {
        let run = |failures| Event::TestRun {
            id: ToolCallId::new("t"),
            counts: None,
            exit_code: Some(101),
            failed: true,
            failures,
        };
        let named = crate::test_run::FailedTests {
            binary: "--test statement".to_owned(),
            tests: vec![
                "a_line_rounds".to_owned(),
                "src/lib.rs - add (line 3)".to_owned(),
            ],
        };
        let other = crate::test_run::FailedTests {
            binary: "--lib".to_owned(),
            tests: vec!["tests::wrong".to_owned()],
        };
        for failures in [vec![named, other], Vec::new()] {
            let line = serde_json::to_string(&run(failures.clone())).expect("a test run record");
            let read: Event = serde_json::from_str(&line).expect("what was written reads back");
            assert_eq!(read, run(failures.clone()));
            assert_eq!(line.contains("failures"), !failures.is_empty(), "{line}");
        }
    }

    #[test]
    fn a_call_or_message_stored_before_the_agent_field_is_the_sessions() {
        let call = r#"{"type":"tool_call_start","id":"t","name":"Read","input":"{}"}"#;
        let message = r#"{"type":"assistant_message","text":"Done."}"#;
        for json in [call, message] {
            let read: Event = serde_json::from_str(json).expect("a record from before the field");
            match read {
                Event::ToolCallStart { agent, .. } | Event::AssistantMessage { agent, .. } => {
                    assert_eq!(agent, None, "{json}");
                }
                other => panic!("the record reads as what it was written as: {other:?}"),
            }
        }
    }

    #[test]
    fn a_permission_request_stored_before_the_agent_field_is_the_sessions() {
        let json =
            r#"{"type":"permission_request","id":"t","tool":"Bash","input":"{}","target":"ls"}"#;
        let read: Event = serde_json::from_str(json).expect("a record from before the field");
        let Event::PermissionRequest { agent, .. } = read else {
            panic!("the record reads as what it was written as: {read:?}");
        };
        assert_eq!(agent, None);
    }

    #[test]
    fn whose_a_prompt_is_survives_the_round_trip_and_the_sessions_own_writes_nothing() {
        let asked = |agent| Event::PermissionRequest {
            id: ToolCallId::new("t"),
            tool: "Bash".to_owned(),
            input: "{}".to_owned(),
            target: Some("ls".to_owned()),
            proposal: None,
            reason: None,
            agent,
            no_standing_answer: false,
        };
        for agent in [Some(AgentId::new("toolu_a")), None] {
            let line = serde_json::to_string(&asked(agent.clone())).expect("a prompt record");
            let read: Event = serde_json::from_str(&line).expect("what was written reads back");
            assert_eq!(read, asked(agent.clone()));
            assert_eq!(line.contains("agent"), agent.is_some(), "{line}");
        }
    }

    #[test]
    fn a_prompt_no_standing_answer_may_answer_survives_the_round_trip_and_the_rest_write_nothing() {
        let asked = |no_standing_answer| Event::PermissionRequest {
            id: ToolCallId::new("t"),
            tool: "Skill".to_owned(),
            input: "{}".to_owned(),
            target: Some("probeskill".to_owned()),
            proposal: None,
            reason: None,
            agent: None,
            no_standing_answer,
        };
        for no_standing_answer in [true, false] {
            let line = serde_json::to_string(&asked(no_standing_answer)).expect("a prompt record");
            let read: Event = serde_json::from_str(&line).expect("what was written reads back");
            assert_eq!(read, asked(no_standing_answer));
            assert_eq!(
                line.contains("no_standing_answer"),
                no_standing_answer,
                "{line}"
            );
        }
    }

    #[test]
    fn whose_a_call_is_survives_the_round_trip_and_the_sessions_own_writes_nothing() {
        let call = |agent| Event::ToolCallStart {
            id: ToolCallId::new("t"),
            name: "Read".to_owned(),
            input: "{}".to_owned(),
            summary: None,
            agent,
            touches: Vec::new(),
        };
        for agent in [Some(AgentId::new("toolu_a")), None] {
            let line = serde_json::to_string(&call(agent.clone())).expect("a call record");
            let read: Event = serde_json::from_str(&line).expect("what was written reads back");
            assert_eq!(read, call(agent.clone()));
            assert_eq!(line.contains("agent"), agent.is_some(), "{line}");
        }
    }

    #[test]
    fn where_a_call_works_survives_the_round_trip_and_nowhere_writes_nothing() {
        let call = |touches| Event::ToolCallStart {
            id: ToolCallId::new("t"),
            name: "Edit".to_owned(),
            input: "{}".to_owned(),
            summary: None,
            agent: None,
            touches,
        };
        let named = vec![
            Touch {
                path: "src/lib.rs".to_owned(),
                kind: TouchKind::Edit,
            },
            Touch {
                path: "src".to_owned(),
                kind: TouchKind::Search,
            },
        ];
        for touches in [named, Vec::new()] {
            let line = serde_json::to_string(&call(touches.clone())).expect("a call record");
            let read: Event = serde_json::from_str(&line).expect("what was written reads back");
            assert_eq!(read, call(touches.clone()));
            assert_eq!(line.contains("touches"), !touches.is_empty(), "{line}");
        }
    }

    #[test]
    fn a_touch_is_written_by_its_path_and_the_kind_in_words() {
        let touch = Touch {
            path: "README.md".to_owned(),
            kind: TouchKind::Read,
        };
        let line = serde_json::to_string(&touch).expect("a touch serializes");
        assert_eq!(line, r#"{"path":"README.md","kind":"read"}"#);
    }

    #[test]
    fn a_call_stored_before_touches_works_nowhere() {
        let json = r#"{"type":"tool_call_start","id":"t","name":"Read","input":"{}"}"#;
        let read: Event = serde_json::from_str(json).expect("a record from before the field");
        let Event::ToolCallStart { touches, .. } = read else {
            panic!("the record reads as what it was written as: {read:?}");
        };
        assert!(touches.is_empty());
    }

    #[test]
    fn a_record_that_kept_one_list_of_failures_reads_as_that_list() {
        let json = r#"{"type":"test_run","id":"t","counts":null,"exit_code":101,"failed":true,"failures":{"binary":"--lib","tests":["tests::wrong"]}}"#;
        let read: Event = serde_json::from_str(json).expect("the older shape reads");
        let Event::TestRun { failures, .. } = read else {
            panic!("a test run record reads as one: {read:?}");
        };
        assert_eq!(
            failures,
            [crate::test_run::FailedTests {
                binary: "--lib".to_owned(),
                tests: vec!["tests::wrong".to_owned()],
            }]
        );
    }

    /// Records once said whether their cost was billed or derived from list
    /// prices, which nothing read. A store holding them still opens.
    #[test]
    fn a_usage_record_written_with_a_cost_basis_still_reads() {
        for basis in ["null", r#""api_equivalent""#, r#""measured""#] {
            let json = format!(
                r#"{{"type":"usage","input":1,"output":2,"cache_read":3,"cache_write":4,"reasoning":0,"model":"opus-5","cost_usd":0.25,"cost_basis":{basis}}}"#
            );
            let event: Event = serde_json::from_str(&json).expect("a record with the old field");
            let Event::Usage(usage) = event else {
                panic!("the record is a usage record: {event:?}");
            };
            assert_eq!(usage.cost_usd, Some(0.25), "{basis}");
            assert_eq!(usage.tokens(), 10, "{basis}");
        }
    }

    #[test]
    fn a_session_whose_backend_has_no_id_of_its_own_reads_as_none() {
        let json =
            r#"{"type":"session_meta","backend":"claude","profile":"default","model":"opus-5"}"#;
        let event: Event = serde_json::from_str(json).expect("a record from before the field");

        assert_eq!(
            event,
            Event::SessionMeta(SessionMeta {
                backend: Backend::Claude,
                profile: "default".to_owned(),
                model: Some("opus-5".to_owned()),
                backend_session: None,
            })
        );
    }

    #[test]
    fn usage_windows_survive_the_round_trip_with_their_reset_times() {
        let event = Event::UsageWindows(UsageWindows {
            five_hour: Some(UsageWindow {
                utilization: 0.33,
                resets_at: Some(1_789_779_600),
            }),
            seven_day: Some(UsageWindow {
                utilization: 0.23,
                resets_at: Some(1_790_118_000),
            }),
            using_overage: false,
            overage: crate::event::Overage::Unreported,
        });

        let line = serde_json::to_string(&event).expect("an event serializes");
        let read: Event = serde_json::from_str(&line).expect("what was written reads back");

        assert_eq!(read, event, "{line}");
        assert!(line.contains(r#""type":"usage_windows""#), "{line}");
    }

    #[test]
    fn a_window_the_backend_did_not_report_is_absent_rather_than_untouched() {
        let json = r#"{"type":"usage_windows","five_hour":{"utilization":0.5,"resets_at":null}}"#;
        let event: Event = serde_json::from_str(json).expect("a record with one window");
        let Event::UsageWindows(windows) = event else {
            panic!("the record is a usage-windows record: {event:?}");
        };

        assert_eq!(
            windows.five_hour.map(|w| w.utilization),
            Some(0.5),
            "the window that was reported was lost"
        );
        assert_eq!(
            windows.seven_day, None,
            "a window nobody reported was read as an untouched one"
        );
        assert!(!windows.using_overage);
        assert!(!windows.is_empty());
        assert!(UsageWindows::default().is_empty());
    }

    #[test]
    fn an_unreported_cost_is_none_not_zero() {
        let usage = Usage {
            input: 1,
            output: 1,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: "gpt-5-codex".to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        };
        // Written and read back, as the store does: an unreported cost must
        // not come back as a zero, which would read as measured.
        let line = serde_json::to_string(&Event::Usage(usage)).expect("it serializes");
        let Event::Usage(read) = serde_json::from_str(&line).expect("it reads back") else {
            panic!("a usage record read back as something else: {line}");
        };
        assert_eq!(read.cost_usd, None, "{line}");
    }

    #[test]
    fn ids_are_opaque_strings() {
        let id = ToolCallId::from("toolu_01");
        assert_eq!(id.as_str(), "toolu_01");
        assert_eq!(id.to_string(), "toolu_01");
        assert_eq!(id, ToolCallId::new(String::from("toolu_01")));
    }

    #[test]
    fn modes_cycle_in_the_order_the_shell_shows_them() {
        assert_eq!(Mode::Plan.next(), Mode::Ask);
        assert_eq!(Mode::Ask.next(), Mode::Auto);
        assert_eq!(Mode::Auto.next(), Mode::Plan);
        assert_eq!(Mode::Plan.as_str(), "plan");
        assert_eq!(Mode::Auto.to_string(), "auto");
    }

    #[test]
    fn how_a_session_is_billed_survives_the_round_trip() {
        for billing in [Billing::Plan, Billing::Metered] {
            let event = Event::Billing { billing };
            let line = serde_json::to_string(&event).expect("an event serializes");
            assert_eq!(
                line,
                format!(r#"{{"type":"billing","billing":"{}"}}"#, billing.as_str())
            );
            let back: Event = serde_json::from_str(&line).expect("and reads back");
            assert_eq!(back, event);
        }
    }

    #[test]
    fn a_prompt_that_reached_no_backend_survives_the_round_trip_under_a_type_of_its_own() {
        let event = Event::PromptNotSent {
            text: "hello".to_owned(),
            why: None,
        };
        let line = serde_json::to_string(&event).expect("an event serializes");
        assert_eq!(line, r#"{"type":"prompt_not_sent","text":"hello"}"#);
        let read: Event = serde_json::from_str(&line).expect("what was written reads back");
        assert_eq!(read, event);
    }

    #[test]
    fn a_prompt_that_reached_no_backend_after_all_survives_the_round_trip() {
        let event = Event::PromptUndelivered {
            text: "hello".to_owned(),
            why: "the subprocess has gone".to_owned(),
        };
        let line = serde_json::to_string(&event).expect("an event serializes");
        assert_eq!(
            line,
            r#"{"type":"prompt_undelivered","text":"hello","why":"the subprocess has gone"}"#
        );
        let read: Event = serde_json::from_str(&line).expect("what was written reads back");
        assert_eq!(read, event);
    }

    #[test]
    fn a_prompt_the_backend_withdrew_survives_the_round_trip_under_a_type_of_its_own() {
        let line = serde_json::to_string(&Event::PromptWithdrawn).expect("an event serializes");
        assert_eq!(line, r#"{"type":"prompt_withdrawn"}"#);
        let read: Event = serde_json::from_str(&line).expect("what was written reads back");
        assert_eq!(read, Event::PromptWithdrawn);
    }

    #[test]
    fn a_chosen_mode_and_model_survive_the_round_trip() {
        for event in [
            Event::ModeSelected { mode: Mode::Plan },
            Event::ModelSelected {
                model: "haiku".to_owned(),
            },
            Event::ModelRefused { back_to: None },
            Event::ModelRefused {
                back_to: Some("opus".to_owned()),
            },
        ] {
            let line = serde_json::to_string(&event).expect("an event serializes");
            let read: Event = serde_json::from_str(&line).expect("what was written reads back");
            assert_eq!(read, event, "{line}");
        }
        assert!(
            serde_json::to_string(&Event::ModeSelected { mode: Mode::Ask })
                .expect("an event serializes")
                .contains(r#""mode":"ask""#)
        );
    }

    #[test]
    fn an_answer_in_the_operators_own_words_is_kept_and_a_plain_one_reads_as_before() {
        let answered = Event::PermissionResponse {
            id: "toolu_1".into(),
            decision: PermissionDecision::Deny,
            message: Some("use the staging bucket instead".to_owned()),
            answers: Vec::new(),
        };
        let line = serde_json::to_string(&answered).expect("an event serializes");
        let read: Event = serde_json::from_str(&line).expect("what was written reads back");
        assert_eq!(read, answered, "{line}");

        // A log written before an answer could carry words has no `message`,
        // and one that carries none is written exactly as those were.
        let plain = r#"{"type":"permission_response","id":"toolu_1","decision":"allow"}"#;
        let read: Event = serde_json::from_str(plain).expect("an older record reads");
        assert_eq!(
            read,
            Event::PermissionResponse {
                id: "toolu_1".into(),
                decision: PermissionDecision::Allow,
                message: None,
                answers: Vec::new(),
            }
        );
        assert_eq!(
            serde_json::to_string(&read).expect("an event serializes"),
            plain
        );
    }

    #[test]
    fn a_calls_exit_code_and_reason_survive_the_round_trip_and_an_older_end_has_neither() {
        let ended = Event::ToolCallEnd {
            id: "toolu_1".into(),
            name: "Bash".to_owned(),
            input: "{}".to_owned(),
            output: "Exit code 2\nno such file".to_owned(),
            bytes: 24,
            outcome: ToolOutcome::Failed,
            summary: None,
            exit_code: Some(2),
            error: Some("no such file".to_owned()),
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        };
        let line = serde_json::to_string(&ended).expect("an event serializes");
        let read: Event = serde_json::from_str(&line).expect("what was written reads back");
        assert_eq!(read, ended, "{line}");

        // A log written before a call's end carried either reads as a call
        // that reported neither, and one that reports neither is written
        // exactly as those were.
        let plain = r#"{"type":"tool_call_end","id":"toolu_1","name":"Read","input":"{}","output":"","bytes":0,"outcome":"ok","summary":null}"#;
        let read: Event = serde_json::from_str(plain).expect("an older record reads");
        let Event::ToolCallEnd {
            exit_code, error, ..
        } = &read
        else {
            panic!("the record is a call's end: {read:?}");
        };
        assert_eq!((exit_code, error), (&None, &None));
        assert_eq!(
            serde_json::to_string(&read).expect("an event serializes"),
            plain
        );
    }

    #[test]
    fn a_calls_end_with_a_picture_reads_back_with_it() {
        let picture: crate::thumbnail::Thumbnail =
            serde_json::from_str(r#"{"width":2,"height":1,"rgba":"ff000080001122ff"}"#)
                .expect("a thumbnail's record reads");
        let ended = Event::ToolCallEnd {
            id: ToolCallId::new("toolu_1"),
            name: "Read".into(),
            input: "{}".into(),
            output: String::new(),
            bytes: 0,
            outcome: ToolOutcome::Ok,
            summary: None,
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: vec![picture.clone()],
        };

        let line = serde_json::to_string(&ended).expect("an event serializes");
        let read: Event = serde_json::from_str(&line).expect("what was written reads back");

        assert_eq!(read, ended, "{line}");
        assert!(
            line.contains(r#""images":[{"width":2,"height":1,"rgba":"ff000080001122ff"}]"#),
            "{line}"
        );
        assert_eq!(picture.pixel(1, 0), [0x00, 0x11, 0x22, 0xff]);
    }

    #[test]
    fn allowed_covers_every_allow_variant() {
        assert!(PermissionDecision::Allow.allowed());
        assert!(PermissionDecision::AllowAlways.allowed());
        assert!(PermissionDecision::AllowByRule.allowed());
        assert!(!PermissionDecision::Deny.allowed());
    }

    #[test]
    fn an_mcp_server_recorded_before_its_detail_was_asked_for_reads_back_as_written() {
        let plain = r#"{"type":"mcp_servers","servers":[{"name":"notes","status":"connected","source":"dynamic","tools":["search"]}]}"#;
        let read: Event = serde_json::from_str(plain).expect("an older record reads");
        let Event::McpServers { servers } = &read else {
            panic!("the record is a server list: {read:?}");
        };
        let [notes] = servers.as_slice() else {
            panic!("one server: {servers:?}");
        };
        assert_eq!(
            (
                &notes.scope,
                &notes.error,
                &notes.endpoint,
                &notes.reports_as
            ),
            (&None, &None, &None, &None)
        );
        assert_eq!(notes.origin(), Some("dynamic"));
        assert_eq!(
            serde_json::to_string(&read).expect("an event serializes"),
            plain
        );
    }

    #[test]
    fn an_mcp_servers_scope_is_its_origin_over_the_source_it_was_listed_under() {
        let server = McpServer {
            name: "notes".to_owned(),
            status: McpStatus::Failed,
            source: Some("dynamic".to_owned()),
            tools: Vec::new(),
            scope: Some("project".to_owned()),
            error: None,
            endpoint: None,
            reports_as: None,
        };
        assert_eq!(server.origin(), Some("project"));
    }

    #[test]
    fn the_main_agent_is_at_work_in_its_words_its_narration_and_its_calls_and_no_one_elses() {
        let agent = || Some(AgentId::from("a1"));
        let call = |name: &str, agent: Option<AgentId>| Event::ToolCallStart {
            id: ToolCallId::new("t1"),
            name: name.to_owned(),
            input: String::new(),
            summary: None,
            agent,
            touches: Vec::new(),
        };
        for working in [
            Event::AssistantDelta {
                text: "Fix".to_owned(),
            },
            Event::AssistantMessage {
                text: "Fixed.".to_owned(),
                agent: None,
            },
            Event::Narration {
                text: "Checking the tests.".to_owned(),
                agent: None,
            },
            call("Read", None),
        ] {
            assert!(working.is_main_agent_at_work(), "{working:?}");
        }
        for not_working in [
            Event::AssistantMessage {
                text: "Fixed.".to_owned(),
                agent: agent(),
            },
            Event::Narration {
                text: "Checking the tests.".to_owned(),
                agent: agent(),
            },
            call("Read", agent()),
            call(OPERATOR_SHELL, None),
            Event::UserMessage {
                text: "fix it".to_owned(),
            },
            Event::TurnEnded,
            Event::Error {
                message: "overloaded".to_owned(),
                fatal: false,
            },
        ] {
            assert!(!not_working.is_main_agent_at_work(), "{not_working:?}");
        }
    }

    #[test]
    fn a_background_commands_end_says_how_it_ended_in_the_words_a_notice_used() {
        let ended = |command: &str, how: CommandEnd, exit_code: Option<i32>| CommandEnded {
            command: command.to_owned(),
            how,
            exit_code,
        };
        assert_eq!(
            ended("cargo test\n  --workspace", CommandEnd::Failed, Some(101)).said(),
            "the background command `cargo test …` failed with exit code 101"
        );
        assert_eq!(
            ended("sleep 60", CommandEnd::Stopped, None).said(),
            "the background command `sleep 60` was stopped"
        );
        assert_eq!(
            ended("./check.sh", CommandEnd::Finished, None).said(),
            "the background command `./check.sh` finished"
        );
        let unread = CommandEnd::Unread {
            status: Some("paused".to_owned()),
        };
        assert_eq!(
            ended("x", unread, Some(0)).said(),
            "the background command `x` ended as `paused` with exit code 0"
        );
        assert!(ended("x", CommandEnd::Finished, Some(1)).failed());
        assert!(!ended("x", CommandEnd::Finished, None).failed());
        assert!(!ended("x", CommandEnd::Stopped, Some(143)).failed());
    }
}
