// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Session state, derived from the event stream and from nothing else.
//!
//! [`SessionState`] is a fold over [`Event`]s: feed it a live channel or a
//! recorded log and it ends in the same place. That is what makes the replay
//! test meaningful — the totals the TUI shows are the totals a fixture can
//! assert.
//!
//! What this type does *not* do is price anything. It sums the money backends
//! reported and says which tokens no reported figure covers, so the ledger can
//! label what it derives measured, API-equivalent or unpriced. A number
//! invented here would be indistinguishable from a measured one, which is the
//! product gone.
//!
//! "Covers" is the fold's own bookkeeping, and it is what keeps a fully
//! reported session from reading as a floor forever. A backend that reports
//! tokens per message and money once per turn — the `claude` CLI does — closes
//! the turn with a figure for everything it has billed under that model so
//! far. That record says so ([`crate::event::Usage::settles_model`]), and the
//! records it covers stop being owed for.

use crate::decision;
use crate::diff::{self, Hunk, Mark};
use crate::goal::Goal;
use crate::question;
use crate::test_run::{self, FailedTests, TestCounts};
use crate::work::{self, Work};
use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet};

use crate::event::{
    AgentId, AgentOutcome, BaseContext, Billing, ChangeScope, CompactTrigger, Context, Event,
    McpServer, Mode, ModelOption, OPERATOR_SHELL, SessionMeta, SlashCommand, TokenCounts,
    ToolCallId, ToolOutcome, Touch, TouchKind, Usage, UsageWindow, UsageWindows,
};

/// Token and cost totals, summed from every [`Event::Usage`] in the stream.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Totals {
    /// Input tokens billed at the full rate.
    pub input: u64,
    /// Output tokens.
    pub output: u64,
    /// Input tokens served from the prompt cache.
    pub cache_read: u64,
    /// Input tokens written into the prompt cache.
    pub cache_write: u64,
    /// Of [`Totals::cache_write`], the tokens written to live for an hour
    /// rather than the default five minutes. A share of the writes, not more
    /// of them, so it is never added to [`Totals::tokens`]: providers bill the
    /// hour at a higher rate, and a consumer that prices the session needs the
    /// share to price it at all.
    pub cache_write_1h: u64,
    /// Of [`Totals::cache_write`], the tokens in records whose backend did not
    /// say how long they were bought for, so that a share of the hour is never
    /// read off writes nobody split.
    pub cache_write_unsplit: u64,
    /// Reasoning tokens.
    pub reasoning: u64,
    /// How many usage records were folded in.
    pub records: u64,
    /// The sum of the costs backends actually reported, in USD.
    pub reported_cost_usd: f64,
    /// How many usage records carried no cost and have not since been settled
    /// by one that did. While this is non-zero,
    /// [`Totals::reported_cost_usd`] is a floor, not the session's cost.
    pub records_unsettled: u64,
    /// How many usage records reported a cost without saying whether it
    /// settles the model's earlier records: records stored before the backend
    /// said so.
    pub costs_unsaid: u64,
    /// Those records, per model.
    ///
    /// A backend that reports money once per turn leaves the turn priced by
    /// nothing while it runs. These are the tokens no reported figure covers,
    /// in the shape a price table takes, so a consumer that has one can show
    /// what the turn is costing instead of showing nothing. The fold itself
    /// prices nothing: an invented number here would be indistinguishable
    /// from a measured one.
    ///
    /// A model is in the map only while it is owed for.
    pub unsettled: BTreeMap<String, Owed>,
    /// Every token the session spent, summed per model, on the same definition
    /// [`Totals::tokens`] uses — so the map adds up to that total exactly.
    ///
    /// Cumulative, and untouched by settlement: a model whose cost has landed
    /// has not stopped having spent the tokens. That is what separates this
    /// from [`Totals::unsettled`], which empties as money arrives and so can
    /// only answer what is still owed for, never who spent what.
    ///
    /// The key is the model id the backend reported, unaltered. Two ids that
    /// bill apart are two entries, even where they read alike.
    pub tokens_by_model: BTreeMap<String, u64>,
    /// The costs backends reported, summed per model, so that they add up to
    /// [`Totals::reported_cost_usd`].
    ///
    /// A model is in the map only once a cost was reported for it. One that
    /// spent tokens and was billed nothing is absent rather than at zero: what
    /// it cost is unknown, and a consumer prices it or says so.
    pub reported_cost_by_model: BTreeMap<String, f64>,
    /// Whether a sub-agent has been at work since the last reported cost
    /// settled what was owed.
    ///
    /// A backend can bill an agent's work without reporting its tokens as it
    /// goes — the `claude` CLI streams a sub-agent's messages whole, with no
    /// count to read, and states what the agent spent only in its next bill —
    /// so an agent at work is money no usage record holds yet. While this is
    /// set, [`Totals::reported_cost_usd`] and anything valued beside it are a
    /// floor, not the bill. The next settlement clears it, since a bill is the
    /// backend's running total and takes in everything spent before it —
    /// unless the work was left unbilled by a process that has since ended:
    /// the process that takes the session up again bills from the totals it
    /// restored, and no bill of it takes that work in.
    pub agent_work_unbilled: bool,
    /// Whether a process the session ran in ended with a sub-agent's work
    /// unbilled, so that no settlement clears
    /// [`Totals::agent_work_unbilled`] again.
    agent_work_stranded: bool,
    /// Whether the session is served through a provider other than the
    /// model maker's own API, so that what it owes for is marked so.
    served_elsewhere: bool,
}

/// The records of one model that no reported cost covers.
///
/// Each record is kept as the backend reported it, not only summed, because
/// what a request costs can turn on the request itself: a provider bills a
/// prompt past a long-context threshold at dearer rates, and a sum of short
/// prompts read as one request would cross that threshold where none of them
/// did.
#[derive(Debug, Clone, PartialEq)]
pub struct Owed {
    total: Usage,
    records: Vec<Usage>,
    /// How many of the first records no settlement covers: those of a
    /// process that ended before a bill reached them. See [`Totals::strand`].
    stranded: usize,
    /// Whether the records were served through a provider other than the
    /// model maker's own API. See [`Owed::served_elsewhere`].
    elsewhere: bool,
}

impl Owed {
    fn new(model: &str) -> Self {
        Self {
            total: Usage {
                input: 0,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: None,
                reasoning: 0,
                model: model.to_owned(),
                cost_usd: None,
                settles_model: Some(false),
                fast: false,
            },
            records: Vec::new(),
            stranded: 0,
            elsewhere: false,
        }
    }

    /// Forgets the records a settlement covers — every one but those a
    /// process that has ended left behind — and says how many that was.
    fn settle(&mut self) -> usize {
        let stranded = self.records.len().min(self.stranded);
        let covered = self.records.len() - stranded;
        let left: Vec<Usage> = self.records.drain(..stranded).collect();
        let mut kept = Self::new(&self.total.model);
        for record in &left {
            kept.push(record);
        }
        kept.stranded = stranded;
        kept.elsewhere = self.elsewhere;
        *self = kept;
        covered
    }

    fn push(&mut self, usage: &Usage) {
        let total = &mut self.total;
        total.input = total.input.saturating_add(usage.input);
        total.output = total.output.saturating_add(usage.output);
        total.cache_read = total.cache_read.saturating_add(usage.cache_read);
        total.cache_write = total.cache_write.saturating_add(usage.cache_write);
        total.cache_write_1h = match (total.cache_write_1h, usage.cache_write_1h) {
            (None, None) => None,
            (sum, more) => Some(sum.unwrap_or(0).saturating_add(more.unwrap_or(0))),
        };
        total.reasoning = total.reasoning.saturating_add(usage.reasoning);
        self.records.push(usage.clone());
    }

    /// Every token owed for, summed. Its `cost_usd` is always `None` — it is
    /// what is *not* accounted for.
    ///
    /// For counting tokens, not for pricing: a sum of several requests priced
    /// as one can land in a rate none of them was billed at. Price
    /// [`Owed::records`] one at a time.
    pub fn total(&self) -> &Usage {
        &self.total
    }

    /// The records owed for, in the order they were folded, each as its
    /// backend reported it. Never empty.
    pub fn records(&self) -> &[Usage] {
        &self.records
    }

    /// Whether a record owed for carries no tokens at all, so that what it
    /// is owed for is money no token count measured.
    ///
    /// A record of no tokens and no cost is how a backend says a cost it
    /// could not count is missing — the Claude bridge owes one after each
    /// settlement of a resumed session whose earlier spend it could not read,
    /// and one for each guess at the next prompt until a bill covers it —
    /// so pricing the tokens owed for leaves that money out, and a total
    /// that adds them up is a floor, not an estimate.
    pub fn unmeasured(&self) -> bool {
        self.records.iter().any(|record| record.tokens() == 0)
    }

    /// Whether the records were served through a provider other than the
    /// model maker's own API ([`Event::ServedElsewhere`]).
    ///
    /// Such a provider bills under ids of its own at rates of its own, while
    /// the messages a record is read from name the maker's id, so pricing a
    /// record by its model would value it at a list price that provider does
    /// not charge — or at one where it charges a price nobody has published.
    /// A total that adds them up is a floor, not an estimate.
    pub fn served_elsewhere(&self) -> bool {
        self.elsewhere
    }
}

impl Totals {
    /// Every token, cache traffic included.
    pub fn tokens(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
            .saturating_add(self.reasoning)
    }

    /// Whether any usage record measured something: carried a token, or
    /// reported a cost, even one of nothing.
    ///
    /// Not the same as any record folded in: a record of neither owes for a
    /// request only the backend's next bill states, so a session of only
    /// those has no token count to show, and a zero there would read as a
    /// measurement. A turn of only those has no token figure either.
    pub fn measured(&self) -> bool {
        self.tokens() > 0 || !self.reported_cost_by_model.is_empty()
    }

    /// Each model that spent a token, with what it spent, in the order of
    /// [`Totals::tokens_by_model`]: a model none of whose records carried one
    /// — each owing for a request, or stating only a cost — spent no share
    /// of anything, and is left out rather than given a zero. What is left
    /// still adds up to [`Totals::tokens`].
    pub fn models_spent(&self) -> impl Iterator<Item = (&str, u64)> {
        self.tokens_by_model
            .iter()
            .filter(|(_, spent)| **spent > 0)
            .map(|(model, spent)| (model.as_str(), *spent))
    }

    /// Whether a reported cost covers every usage record, i.e. whether
    /// [`Totals::reported_cost_usd`] is the whole bill and may be shown as a
    /// measurement rather than a floor.
    ///
    /// Not while a sub-agent has worked since the last bill
    /// ([`Totals::agent_work_unbilled`]): what it spent is in no record yet.
    pub fn cost_fully_reported(&self) -> bool {
        self.records_unsettled == 0 && !self.agent_work_unbilled
    }

    /// Whether the floor may be lower than the bill only because the session
    /// was recorded before its records said what they settle, so what reads
    /// as owed for was quite possibly covered. Read off the records, not off
    /// the day they were made. `false` where nothing is owed for.
    pub fn settlement_unrecorded(&self) -> bool {
        self.records_unsettled > 0 && self.costs_unsaid > 0
    }

    fn add(&mut self, usage: &Usage) {
        self.input = self.input.saturating_add(usage.input);
        self.output = self.output.saturating_add(usage.output);
        self.cache_read = self.cache_read.saturating_add(usage.cache_read);
        self.cache_write = self.cache_write.saturating_add(usage.cache_write);
        match usage.cache_write_1h {
            Some(one_hour) => self.cache_write_1h = self.cache_write_1h.saturating_add(one_hour),
            None => {
                self.cache_write_unsplit =
                    self.cache_write_unsplit.saturating_add(usage.cache_write);
            }
        }
        self.reasoning = self.reasoning.saturating_add(usage.reasoning);
        bump(&mut self.records);
        self.tokens_by_model
            .entry(usage.model.clone())
            .and_modify(|spent| *spent = spent.saturating_add(usage.tokens()))
            .or_insert_with(|| usage.tokens());

        // A settlement is read before its own cost is taken, so that a record
        // both settling the model and carrying tokens of its own — which the
        // Claude bridge emits for tokens no message reported — leaves nothing
        // owed rather than owing for itself.
        let cost = reported_cost(usage);
        if usage.settles_model == Some(true) && cost.is_some() {
            self.clear_unsettled(&usage.model);
            self.agent_work_unbilled = self.agent_work_stranded;
        }
        if usage.settles_model.is_none() && cost.is_some() {
            bump(&mut self.costs_unsaid);
        }

        match cost {
            // Each cost is finite, and so is what they add up to: a sum of
            // two that overflows stops at the largest there is rather than
            // drawing as infinite money.
            Some(cost) => {
                self.reported_cost_usd = finite_sum(self.reported_cost_usd, cost);
                let by_model = self
                    .reported_cost_by_model
                    .entry(usage.model.clone())
                    .or_default();
                *by_model = finite_sum(*by_model, cost);
            }
            None => self.owe(usage),
        }
    }

    /// Records tokens that no reported cost covers.
    fn owe(&mut self, usage: &Usage) {
        bump(&mut self.records_unsettled);
        let owed = self
            .unsettled
            .entry(usage.model.clone())
            .or_insert_with(|| Owed::new(&usage.model));
        owed.elsewhere |= self.served_elsewhere;
        owed.push(usage);
    }

    /// Marks everything owed for, and everything owed for from here on, as
    /// served through a provider other than the model maker's own API.
    fn serve_elsewhere(&mut self) {
        self.served_elsewhere = true;
        for owed in self.unsettled.values_mut() {
            owed.elsewhere = true;
        }
    }

    /// Forgets what `model` was owed for, because a cost has now covered it.
    fn clear_unsettled(&mut self, model: &str) {
        let Some(owed) = self.unsettled.get_mut(model) else {
            return;
        };
        let covered = u64::try_from(owed.settle()).unwrap_or(u64::MAX);
        if owed.records.is_empty() {
            self.unsettled.remove(model);
        }
        self.records_unsettled = self.records_unsettled.saturating_sub(covered);
    }

    /// Keeps everything still owed for owed from here on, because the
    /// process that spent it has ended without a bill reaching it.
    ///
    /// A backend's bill is a running total of its own process, and one that
    /// takes the session up again bills from the totals it restored — which
    /// the `claude` CLI writes as it leaves and Niobe takes as already
    /// reported, or which the process killed under a turn never wrote. Either
    /// way the money for what was owed at the end reaches no record, so a
    /// later settlement of the same model covers none of it: read as covered,
    /// the session's figure would be shown whole while it is short by
    /// whatever the ended process spent last.
    fn strand(&mut self) {
        for owed in self.unsettled.values_mut() {
            owed.stranded = owed.records.len();
        }
        self.agent_work_stranded |= self.agent_work_unbilled;
    }

    /// Nothing spent, served as `totals` was: what a conversation started
    /// over begins its figures from.
    fn served_as(totals: &Totals) -> Totals {
        Totals {
            served_elsewhere: totals.served_elsewhere,
            ..Totals::default()
        }
    }
}

/// Whether a record measured anything: carried a token, or reported a cost,
/// even one of nothing. One of no tokens and no cost is how a backend owes
/// for a request only its next bill states — the Claude bridge owes one for
/// each title it asks for and each guess at the next prompt.
fn measures(usage: &Usage) -> bool {
    usage.tokens() > 0 || reported_cost(usage).is_some()
}

/// The money a record reports, where it is a sum of money at all.
///
/// A cost that is not finite, or is below nothing, is not a figure anything
/// on screen can stand behind: added in, a `NaN` poisons every total after it
/// and a negative one quietly takes spend away. Such a record is folded as one
/// that reported no money, so its tokens are owed for like any other's.
fn reported_cost(usage: &Usage) -> Option<f64> {
    usage
        .cost_usd
        .filter(|cost| cost.is_finite() && *cost >= 0.0)
}

/// Tool call counters, for the tools pane and for waste accounting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolTotals {
    /// Calls that started.
    pub started: u64,
    /// Calls that finished, however they finished.
    pub finished: u64,
    /// Calls that reported failure.
    pub failed: u64,
    /// Calls the operator denied.
    pub denied: u64,
    /// Calls that ended because the operator stopped them: they neither
    /// failed nor were refused, and they did not run to their end either.
    pub stopped: u64,
    /// Bytes of tool output, before trimming.
    pub output_bytes: u64,
    /// Finished calls per tool name.
    pub by_name: BTreeMap<String, u64>,
    /// Failed calls per tool name, for a pane that says which tool the
    /// failures belong to. A tool with no failures has no entry rather than a
    /// zero, so a caller cannot read an absent count as a measured none.
    pub failed_by_name: BTreeMap<String, u64>,
    /// Denied calls per tool name, kept as the failures are and for the same
    /// reason: a pane counting calls by tool says which of them never ran.
    pub denied_by_name: BTreeMap<String, u64>,
    /// Stopped calls per tool name, kept as the refusals are and for the
    /// same reason: a stopped call did not run to its end.
    pub stopped_by_name: BTreeMap<String, u64>,
    /// Ends that arrived without a matching start. A non-zero count means the
    /// producer is dropping events, so it is surfaced rather than swallowed.
    pub unmatched_ends: u64,
    /// Finished calls by the kind of work they did ([`crate::work`]). Every
    /// finished call is under exactly one kind, so the kinds' calls add up to
    /// [`ToolTotals::finished`], their failures to [`ToolTotals::failed`],
    /// their refusals to [`ToolTotals::denied`] and their stops to
    /// [`ToolTotals::stopped`].
    pub by_work: BTreeMap<Work, WorkTotals>,
    /// Calls the session or their turn ended under: still running when a
    /// fatal error ended the backend, or when the backend ended the turn
    /// without reporting their end, so no end will arrive for them. Neither
    /// finished nor failed — the agent did not fail them, the session stopped
    /// them.
    pub interrupted: u64,
}

impl ToolTotals {
    /// The calls that ran to their end and did not fail: every finished call
    /// but those that failed, were denied or were stopped.
    pub fn succeeded(&self) -> u64 {
        self.finished
            .saturating_sub(self.failed)
            .saturating_sub(self.denied)
            .saturating_sub(self.stopped)
    }
}

/// The calls of one kind of work.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkTotals {
    /// Calls that finished, however they finished.
    pub calls: u64,
    /// Of those, the calls that reported failure.
    pub failed: u64,
    /// Of those, the calls the operator denied.
    pub denied: u64,
    /// Of those, the calls the operator stopped.
    pub stopped: u64,
    /// How many of the calls each program or tool took part in: once per
    /// call however often the call ran it, so a pipeline of two `grep`s is
    /// one call that used `grep`.
    pub specifics: BTreeMap<String, u64>,
}

/// A file the operator saved in the shell's Editor, and what their saves to
/// it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorSave {
    /// The file, relative to the directory the session runs in.
    pub path: String,
    /// Lines added across the saves; `None` once one could not be counted.
    pub added: Option<u64>,
    /// Lines removed across the saves; `None` once one could not be counted.
    pub removed: Option<u64>,
    /// How many times it was saved.
    pub saves: u64,
}

/// What a session did to one file: how much of it changed, and the model's own
/// words about why.
///
/// [`FileChanges::added`] and [`FileChanges::removed`] sum the calls that said
/// how many lines they changed. Where a call did not say,
/// [`FileChanges::added_unstated`] or [`FileChanges::removed_unstated`] counts
/// it and that side of the figure is a floor — the file changed by at least
/// this much, and by how much more the backend did not report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChanges {
    /// The file, as the backend named it.
    pub path: String,
    /// Lines added by the calls that said how many.
    pub added: u64,
    /// Lines removed by the calls that said how many.
    pub removed: u64,
    /// Calls that changed this file without saying how many lines they added.
    pub added_unstated: u64,
    /// Calls that changed this file without saying how many they removed.
    pub removed_unstated: u64,
    /// How many calls changed this file.
    pub changes: u64,
    /// What the model said just before the last change to this file, lifted
    /// from its own prose.
    ///
    /// A heuristic, and shown as one: it is the sentence that happened to
    /// precede the call, not a claim about intent. The most recent one rather
    /// than the first, because the pane redraws as the session runs and the
    /// line beside a file that has just changed should explain the change the
    /// operator watched, not one from ten turns ago.
    pub why: Option<String>,
    /// Where the session's changes sit in the file now: see
    /// [`FileChanges::marks`].
    marks: Option<Vec<Mark>>,
}

impl FileChanges {
    /// Whether every call that changed this file said how many lines it added,
    /// i.e. whether [`FileChanges::added`] is the whole figure rather than a
    /// floor.
    pub fn added_stated(&self) -> bool {
        self.added_unstated == 0
    }

    /// Whether every call that changed this file said how many lines it
    /// removed.
    pub fn removed_stated(&self) -> bool {
        self.removed_unstated == 0
    }

    /// Where the session's own changes sit in the file now, numbered as its
    /// last change left it: each change's reported hunks carried through
    /// every change after it ([`crate::diff::rebased`]).
    ///
    /// `None` once any change to the file did not say which lines it
    /// changed, or said it in hunks that are no one change, and from then
    /// on: what that change moved is not known, so no line the session marks
    /// after it could be placed against the ones before. A change that said
    /// it changed no line at all, such as a `Write` that left the file as it
    /// was, moved nothing and leaves the marks as they were. [`FileChanges::added`]
    /// and [`FileChanges::removed`] still count what each call said, apart
    /// from this.
    pub fn marks(&self) -> Option<&[Mark]> {
        self.marks.as_deref()
    }

    /// Carries the marks through a change whose lines are `hunks`, which
    /// said it added `added` lines and removed `removed`; leaves them as
    /// they were where it said it changed no line, and unknown where it
    /// named no lines and changed some.
    fn mark(&mut self, hunks: &[Hunk], added: Option<u64>, removed: Option<u64>) {
        self.marks = match (hunks.is_empty(), added, removed) {
            (false, _, _) => self
                .marks
                .take()
                .and_then(|marks| diff::rebased(&marks, hunks)),
            // A `Write` that left the file as it was: it moved no line.
            (true, Some(0), Some(0)) => self.marks.take(),
            (true, _, _) => None,
        };
    }
}

/// What the fold keeps of a call while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InFlight {
    /// The tool, as the backend spells it.
    name: String,
    /// The command as the operator typed it, where this is one of the
    /// operator's: what its end is to be kept with when the shell that ran
    /// it is not the one that ends it. `None` for the backend's calls, whose
    /// arguments the fold has no use for and which can run to megabytes.
    command: Option<String>,
    /// Where the call's last start said it works, at most
    /// [`Touch::MOST_PER_CALL`] of them, a touch whose path is longer than
    /// [`Touch::MOST_BYTES`] left out.
    touches: Vec<Touch>,
    /// The sub-agent that made the call, where one did.
    agent: Option<AgentId>,
    /// The place the call's start took among the session's starts.
    order: u64,
}

impl InFlight {
    /// Whether this is a command the operator ran with `!`, which is not the
    /// backend's and ends with a report of its own.
    fn is_operators(&self) -> bool {
        self.name == OPERATOR_SHELL
    }

    /// Whether a sub-agent in `running` made the call: it goes on past the
    /// turn that spawned the agent, as the agent does.
    fn is_agent_running(&self, running: &BTreeSet<AgentId>) -> bool {
        self.agent
            .as_ref()
            .is_some_and(|agent| running.contains(agent))
    }
}

/// The tool calls that started and have not ended, by id, each with its
/// tool's name: [`SessionState::in_flight_tools`].
#[derive(Debug, Clone, Copy)]
pub struct InFlightTools<'a>(&'a BTreeMap<ToolCallId, InFlight>);

impl<'a> InFlightTools<'a> {
    /// Each call with its tool's name, in the order of their ids.
    pub fn iter(&self) -> InFlightNames<'a> {
        InFlightNames(self.0.iter())
    }

    /// The calls' ids, in order.
    pub fn keys(&self) -> impl Iterator<Item = &'a ToolCallId> + use<'a> {
        self.0.keys()
    }

    /// The tool call `id` runs, where it is running. Generic over what the
    /// id is borrowed as, as a map's lookup is.
    pub fn get<Q>(&self, id: &Q) -> Option<&'a String>
    where
        ToolCallId: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.0.get(id).map(|call| &call.name)
    }

    /// The command the operator's call `id` runs, as its last start said
    /// it, where `id` is one of the operator's `!` commands and still
    /// running. `None` for a backend's call.
    pub fn operators_command(&self, id: &ToolCallId) -> Option<&'a str> {
        self.0.get(id)?.command.as_deref()
    }

    /// Whether call `id` is running.
    pub fn contains_key<Q>(&self, id: &Q) -> bool
    where
        ToolCallId: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.0.contains_key(id)
    }

    /// How many calls are running.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no call is running.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<'a> IntoIterator for InFlightTools<'a> {
    type Item = (&'a ToolCallId, &'a String);
    type IntoIter = InFlightNames<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// The calls running, each with its tool's name: [`InFlightTools::iter`].
#[derive(Debug, Clone)]
pub struct InFlightNames<'a>(std::collections::btree_map::Iter<'a, ToolCallId, InFlight>);

impl<'a> Iterator for InFlightNames<'a> {
    type Item = (&'a ToolCallId, &'a String);

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(id, call)| (id, &call.name))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

/// Where a call still running works: one of the [`Touch`]es its start named,
/// with the call that named it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenTouch<'a> {
    /// The file or directory, as the touch names it.
    pub path: &'a str,
    /// What the call does there.
    pub kind: TouchKind,
    /// The call.
    pub call: &'a ToolCallId,
    /// The call's tool, as the backend spells it.
    pub tool: &'a str,
    /// The sub-agent that made the call, or `None` for the session's own.
    pub agent: Option<&'a AgentId>,
}

/// A decision a reply stated, or a call recorded with Logos' MCP server, as
/// the agent tells it.
///
/// The agent's own account of its reasoning, read out of its words by
/// [`crate::decision`] or out of the call's arguments by the backend
/// ([`Event::ToolCallEnd`]'s `decided`), and so never more than what it says
/// it did: whatever shows one says whose account it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionRecord {
    /// One line, as the reply stated it or the call recorded it.
    pub summary: String,
    /// The sub-agent whose reply stated it or whose call recorded it, or
    /// `None` for the session's own.
    pub agent: Option<AgentId>,
}

/// A question the session's own agent asked the operator in a reply rather
/// than through the backend's question tool, as it put it.
///
/// The agent's own account of what it waits on, read out of its words by
/// [`crate::question`]: whatever shows one says whose account it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskedQuestion {
    /// One line, as the reply asked it.
    pub text: String,
    /// Whether the operator sent a prompt answering it, in the form
    /// [`question::answer`] writes, since the agent last asked it. Asked
    /// again, it is open again: the agent says it is still waiting.
    pub answered: bool,
}

/// The most questions asked in replies a conversation keeps, the oldest let
/// go first: each one asked is looked for among them, so a stream asking
/// without end costs a bounded amount per reply.
pub const MOST_QUESTIONS: usize = 100;

/// A test run the session made, as it reported itself.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TestRunRecord {
    /// What its summary counted. `None` where its output did not hold the
    /// whole run, so its result was not read.
    pub counts: Option<TestCounts>,
    /// The status the command exited with, where the backend reported one.
    pub exit_code: Option<i32>,
    /// Whether the run is known to have failed after its tests started,
    /// counted or not. A run whose counts say a test failed, or that named a
    /// failing test, always has.
    pub failed: bool,
    /// The tests each failing binary named, in the order they ran, where
    /// its whole list was left: each is its binary's, and together they are
    /// never known to be the run's whole list.
    pub failures: Vec<FailedTests>,
}

/// A session's test runs, by how each came out. Every run is under exactly
/// one of the three, so they add up to every run the session made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TestRuns {
    /// Runs whose whole output was read and counted no test failing.
    pub passed: u64,
    /// Runs known to have failed after their tests started.
    pub failed: u64,
    /// Runs neither: their output was cut before a summary, or they stopped
    /// before a test ran. Not a pass, which nothing read.
    pub unread: u64,
}

impl TestRuns {
    fn count(&mut self, run: &TestRunRecord) {
        let under = match (run.failed, run.counts) {
            (true, _) => &mut self.failed,
            (false, Some(_)) => &mut self.passed,
            (false, None) => &mut self.unread,
        };
        *under = under.saturating_add(1);
    }

    /// Every run, however it came out.
    pub fn all(&self) -> u64 {
        self.passed
            .saturating_add(self.failed)
            .saturating_add(self.unread)
    }
}

impl TestRunRecord {
    /// The run an [`Event::TestRun`] reported, with `failed` set wherever its
    /// counts say a test failed or it named one, whatever the event said.
    pub fn new(
        counts: Option<TestCounts>,
        exit_code: Option<i32>,
        failed: bool,
        failures: Vec<FailedTests>,
    ) -> Self {
        Self {
            counts,
            exit_code,
            failed: failed || counts.is_some_and(|counts| counts.failing()) || !failures.is_empty(),
            failures,
        }
    }

    /// What a shell command that ran `cargo test` reported, read out of what
    /// it printed, so that every backend reads a run the same way.
    ///
    /// `output` is what the backend handed over, cut or whole; `whole` is the
    /// whole of it, where the backend can tell it has that, which is the only
    /// output the counts are read from. Which tests failed is read from the
    /// whole output where there is one and from what is left otherwise, and
    /// whether the run failed from what is left: the start of a run is what
    /// survives a cut from the end.
    pub fn read(command: &str, output: &str, whole: Option<&str>, exit_code: Option<i32>) -> Self {
        let counts = whole.and_then(|whole| test_run::counts(command, whole, exit_code));
        let failed = match counts {
            Some(counts) => counts.failing(),
            None => test_run::failed(command, output, exit_code),
        };
        let failures = test_run::failures(whole.unwrap_or(output));
        Self::new(counts, exit_code, failed, failures)
    }
}

/// One finished turn's own figures — what it spent between the prompt that
/// opened it and the end that closed it — and the prompt it is known by.
///
/// No time is in here, because the event model carries none: how long a turn
/// took is read off whatever clock the consumer stamped the two ends with.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnRecord {
    /// Which turn this was, counted from one in the order turns ended.
    pub number: u64,
    /// Every token the turn spent, cache traffic included, on the definition
    /// [`Totals::tokens`] uses: the session's total when the turn ended less
    /// its total when the turn began.
    ///
    /// `None` where no usage record that measured anything landed in that
    /// span — a turn interrupted or failed before its first message was
    /// reported nothing, and a record of no tokens and no cost only owes for
    /// a request, so a zero would read as a measurement — and where the
    /// session's total had reached the largest count there is, which it
    /// stays at whatever is added. `Some(0)` is a turn whose records said it
    /// spent none.
    pub tokens: Option<u64>,
    /// How far the five-hour window moved across the turn, as a share of the
    /// window: `0.01` is one percent of it.
    ///
    /// The difference between the level last reported before the turn began
    /// and the level last reported by its end. `None` wherever that is not a
    /// measurement: nothing was reported before the turn, nothing was
    /// reported during it — the level at its end would be the one it began
    /// with, read again — either report left the window out or gave no reset,
    /// the reset moved so the window started over in between, or the level
    /// went down. Never a zero standing in for any of those.
    ///
    /// It is the turn's own to within one request and one point. The `claude`
    /// CLI reports the level with an API response, read from the response's
    /// headers, so a report cannot count the output of the request it came
    /// with: both ends lag by that one request, which shifts a request's
    /// worth from each turn to the next rather than a turn's. And the CLI
    /// reports only when the level moves a whole point, so a turn that moved
    /// it less is reported nothing and has no share, and one that is drawn as
    /// a point may have spent less than a point that crossed one.
    ///
    /// The window is the account's, not the session's: anything else the
    /// account ran during the turn moved it too. A level reported before the
    /// session was left is not measured from, so the first turn after it is
    /// taken up again has no share: the account's other sessions may have
    /// moved the window any distance in between, which that turn did not.
    pub five_hour_share: Option<f64>,
    /// Whether the turn was cut off rather than ended by the backend: the
    /// session failed under it, or the process running it stopped.
    pub cut: bool,
    /// What started the compaction of the conversation the turn ran, where it
    /// ran one: a turn the operator opened to compact, or one the backend
    /// compacted part-way through.
    pub compacted: Option<CompactTrigger>,
    /// The first prompt the operator sent in the turn, as sent: what the
    /// operator knows the turn by, where its number tells them nothing.
    /// `None` for a turn none of theirs reached — one the backend started
    /// of itself as work it left in the background ended, or one the words
    /// of the operator's `!` commands opened.
    pub prompt: Option<String>,
}

/// Something a process spent before it said how it is billed, which waits to
/// join the metered part or not until it does.
#[derive(Debug, Clone, PartialEq)]
enum Unbilled {
    /// A usage record.
    Usage(Usage),
    /// A sub-agent at work, whose spend no record holds until the next bill:
    /// see [`Totals::agent_work_unbilled`].
    AgentWork,
}

/// Where a turn began: what the session had spent, and the window as last
/// reported, at that moment.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct TurnMark {
    tokens: u64,
    five_hour: Option<UsageWindow>,
}

/// A prompt the running turn took, which the backend may yet be said never
/// to have received ([`Event::PromptUndelivered`]): what folding it in did
/// to the turn and the captions, to be undone then.
#[derive(Debug, Clone, PartialEq)]
struct Unconfirmed {
    text: String,
    /// How the session stood before the prompt opened the running turn,
    /// where it did and the session's own agent has not been heard at work
    /// in that turn since.
    opened: Option<Unopened>,
    /// Whether it is the running turn's first prompt, which captions it.
    captions_turn: bool,
    /// Whether it is the session's first prompt, which captions it.
    first: bool,
    /// The goal it let go of, which had ended and was kept until the next
    /// prompt.
    goal: Option<Goal>,
    /// The errors since the prompt before it, which folding it in took off
    /// what is still to be read.
    errors_read: u64,
    /// The question asked in a reply that it answered, which was open until
    /// it was folded in.
    answered: Option<String>,
}

impl Unconfirmed {
    /// Does as well what `earlier`, a prompt of the same turn that reached
    /// no backend, did first: had that one never been folded in, this one
    /// would have done it.
    fn take_over(&mut self, earlier: Unconfirmed) {
        self.opened = self.opened.take().or(earlier.opened);
        self.captions_turn |= earlier.captions_turn;
        self.first |= earlier.first;
        self.goal = self.goal.take().or(earlier.goal);
        self.errors_read = self.errors_read.saturating_add(earlier.errors_read);
    }
}

/// What opening a turn changes, as it stood before a prompt did: see
/// [`Unconfirmed::opened`].
#[derive(Debug, Clone, PartialEq)]
struct Unopened {
    turn_began: Option<TurnMark>,
    window_reported: bool,
    usage_reported: bool,
    fatal_error: Option<String>,
    suggestion: Option<String>,
    /// [`SessionState::ended_last`] and [`SessionState::left_last`], while
    /// nothing that happened in the conversation has been folded in since
    /// the prompt: after that, `false`, as that would have left them.
    ended_last: bool,
    left_last: bool,
}

/// A count kept beside the fold that is no part of what it holds: two folds
/// equal in everything else are equal whatever it reads, as a session read
/// back from its record is the one it was live, however many events that
/// took.
#[derive(Debug, Clone, Copy, Default)]
struct Revision(u64);

impl PartialEq for Revision {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// Whether `event` names where a call works, what the session changed or
/// who is at work: what moves [`SessionState::touches_revision`] whatever
/// else it does.
fn moves_touches(event: &Event) -> bool {
    match event {
        Event::ToolCallStart { .. }
        | Event::ToolCallEnd { .. }
        | Event::FileChange { .. }
        | Event::OperatorEdit { .. }
        | Event::Cleared
        | Event::UserMessage { .. }
        | Event::CommandsHanded { .. }
        | Event::TurnEnded
        | Event::SessionLeft
        | Event::AgentSpawn { .. }
        | Event::AgentExit { .. }
        | Event::PermissionRequest { .. }
        | Event::PermissionResponse { .. }
        | Event::PermissionWithdrawn { .. }
        | Event::SessionMeta(_)
        | Event::Error { .. } => true,
        Event::PromptNotSent { .. }
        | Event::PromptUndelivered { .. }
        | Event::ProcessEnded
        | Event::EditsHanded { .. }
        | Event::Titled { .. }
        | Event::SideAnswered { .. }
        | Event::PromptSuggested { .. }
        | Event::AssistantDelta { .. }
        | Event::AssistantMessage { .. }
        | Event::Narration { .. }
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
        | Event::CompactionStarted
        | Event::CompactionEnded
        | Event::Compacted { .. }
        | Event::ModeSelected { .. }
        | Event::ModeUnknown
        | Event::ModelSelected { .. }
        | Event::ModelRefused { .. }
        | Event::TestRun { .. }
        | Event::AgentProgress { .. }
        | Event::Addressed { .. }
        | Event::BackgroundCommandStarted { .. }
        | Event::BackgroundCommandEnded { .. }
        | Event::Wakeup { .. }
        | Event::Commands { .. }
        | Event::McpServers { .. }
        | Event::Models { .. }
        | Event::TurnTotalDiffers { .. }
        | Event::Notice { .. }
        | Event::LimitReached { .. }
        | Event::SignInNeeded { .. }
        | Event::Looked
        | Event::Goal { .. } => false,
    }
}

/// Everything derivable from a session's events.
///
/// Built by folding [`SessionState::apply`] over a stream, or in one go with
/// [`SessionState::replay`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionState {
    meta: Option<SessionMeta>,
    mode: Option<Mode>,
    /// What the session is on: what the backend last said it was running, or
    /// the model the operator has since chosen and it has not yet confirmed.
    model: Option<String>,
    /// The model the backend's settings start it on, as it said before a turn
    /// named one: what a refused change falls back to where no turn has.
    configured_model: Option<String>,
    /// The effort the backend's settings start it at, as it said before a
    /// turn: the backend reports no change to it after that, so a level the
    /// operator chose since is the shell's to know.
    configured_effort: Option<String>,
    /// The plan the backend's sign-in is on, as the backend last named it.
    plan: Option<String>,
    totals: Totals,
    /// What the backend last said was left of the plan's usage windows.
    /// `None` until one has said: a metered profile never reports these, and
    /// neither does a backend version that does not emit them.
    usage_windows: Option<UsageWindows>,
    /// How the session is billed, as last reported. `None` until something
    /// has said — never assumed from the backend's name.
    billing: Option<Billing>,
    /// Whether the session has been billed more than one way: resumed under
    /// a profile billed differently from the one it was recorded under.
    billing_changed: bool,
    /// Whether usage has been billed under `billing` since it was last said,
    /// so that a billing put right before anything was spent under it — the
    /// profile's, said at spawn, then the backend's — is not a second way.
    billed_since_said: bool,
    /// Whether the process the session runs in now has said how it is
    /// billed, or ended a turn without saying and so is taken to be billed
    /// as the session last was. `false` at the start, after the process
    /// leaves and after a clear, which the backend says it again after.
    process_billed: bool,
    /// What the process spent before it said how it is billed, in the order
    /// it arrived: billed the way it says once it does. A backend can learn
    /// that only at a turn's end — the Claude bridge reads a plan login off
    /// the turn's result — while a resumed session's last billing is a
    /// process's that has gone, which may have been billed the other way.
    unbilled: Vec<Unbilled>,
    /// The usage folded while the session was billed by use.
    metered: Totals,
    /// The main agent's last request. `None` until one has been reported.
    context: Option<Context>,
    /// Whether `context` is a compaction's report of what it left rather
    /// than a request's measurement: a floor under the next prompt.
    context_floor: bool,
    tools: ToolTotals,
    /// Every call that has started and not ended, and what the fold keeps of
    /// it while it runs: one map, so that a call that ends or is cut takes
    /// its agent and where it worked with it.
    in_flight_tools: BTreeMap<ToolCallId, InFlight>,
    /// How many calls have started, a start said again for a running call
    /// being none: the place the next call to start takes, which orders the
    /// calls in flight newest first. Never reset, a clear included, since the
    /// calls a clear keeps running are older than any it starts.
    starts: u64,
    /// How often where the calls work, what the session changed or who is at
    /// work has moved: see [`SessionState::touches_revision`]. Carried across
    /// a clear, which moves it, and moved past what a state put back in this
    /// one's place had reached ([`SessionState::keep_revision_ahead_of`]),
    /// so that a reader never sees a number again.
    touches: Revision,
    /// The calls cut short, until each ends: see [`SessionState::cut_calls`].
    cut_tools: BTreeSet<ToolCallId>,
    /// The calls whose end has been counted, so that an end said again for
    /// one of them is not a second call.
    ended_tools: BTreeSet<ToolCallId>,
    /// Whether the backend is still answering the last prompt.
    turn_running: bool,
    /// Whether the backend is compacting the conversation now.
    compacting: bool,
    /// What started a compaction since the last turn ended, for the record
    /// of the turn it ran in.
    compacted: Option<CompactTrigger>,
    /// Every turn that has ended, oldest first.
    turns: Vec<TurnRecord>,
    /// Where the running turn began. `None` between turns, and for a turn the
    /// fold never saw begin.
    turn_began: Option<TurnMark>,
    /// The first prompt the operator sent in the running turn, for its
    /// record. `None` between turns and until one is sent.
    turn_prompt: Option<String>,
    /// The prompts the running turn took, oldest first, any of which the
    /// backend may yet be said never to have received. Empty between turns:
    /// a turn that ended is not rewritten.
    unconfirmed: Vec<Unconfirmed>,
    /// How many of the prompts sent since the last clear were said to have
    /// reached no backend after all: still among
    /// [`SessionState::user_messages`], and none of them a prompt the new
    /// conversation's first turn carried.
    undelivered_prompts: u64,
    /// Where the last turn ended, which is where a turn that ends without
    /// having been seen to begin is counted from.
    turn_last_ended: TurnMark,
    /// Whether a window has been reported since the last turn began or ended.
    window_reported: bool,
    /// How many reports have given the five-hour window's level, so that a
    /// level read at one moment can be told from the same level read again.
    five_hour_reports: u64,
    /// Whether the five-hour level the fold holds was reported before the
    /// session was last left: a reading from a process that has stopped,
    /// which the account's other sessions may have moved any distance since.
    /// The level is still what the fold shows, but no turn is measured from
    /// it, until the window is reported again.
    five_hour_left: bool,
    /// Whether the last event folded ended a turn — its end, or a fatal
    /// error — which an end straight after it repeats rather than closes a
    /// turn of its own.
    ended_last: bool,
    /// Whether the last event folded was the session's process leaving it.
    left_last: bool,
    /// Whether a usage record that measured anything has landed since the
    /// last turn began or ended, which is the span a turn's tokens are
    /// counted over.
    usage_reported: bool,
    user_messages: u64,
    /// The last title the backend gave the session.
    title: Option<String>,
    /// The side questions the operator asked of this conversation and what
    /// became of each, oldest first.
    asides: Vec<(String, crate::event::SideAnswer)>,
    /// The prompt the backend last guessed the operator might send next,
    /// until a turn begins or the conversation is cleared.
    suggestion: Option<String>,
    /// The first thing the operator said, which captions a session the
    /// backend gave no title.
    first_prompt: Option<String>,
    assistant_messages: u64,
    pending_assistant: String,
    last_assistant: Option<String>,
    /// What each sub-agent last said, by agent: the why of a file that agent
    /// changes, which the session's own words are not.
    agents_said: BTreeMap<AgentId, String>,
    /// The sub-agent that made the call that ended last, or `None` for the
    /// session's own. A file change arrives directly after the end of the call
    /// that made it, so this is whose change it is.
    ended_by: Option<AgentId>,
    permission_requests: u64,
    permissions_denied: u64,
    pending_permissions: BTreeSet<ToolCallId>,
    /// One entry per file changed, in the order the session first changed
    /// them. Stable rather than sorted: the pane redraws on every event, and a
    /// list that reorders itself under the operator is a list nobody can read.
    files: Vec<FileChanges>,
    files_at: BTreeMap<String, usize>,
    /// The agent's own notes the session changed, by the path the backend
    /// named each with: out of [`SessionState::files`] and its figures, and
    /// still a file the agent is given as memory that changed.
    notes: BTreeSet<String>,
    /// The files the operator saved in the shell's Editor, in the order they
    /// first saved each: out of [`SessionState::files`] and its figures.
    operator_saves: Vec<OperatorSave>,
    /// The files the operator saved since the agent was last told of them
    /// ([`Event::EditsHanded`]), each with what its saves since changed.
    untold_saves: Vec<OperatorSave>,
    /// Every decision the session's replies stated, in the order they were
    /// stated.
    decisions: Vec<DecisionRecord>,
    /// The questions the session's own agent asked in its replies, in the
    /// order it first asked each, no more than [`MOST_QUESTIONS`].
    questions: Vec<AskedQuestion>,
    /// The latest test run, which replaces the one before it: an earlier
    /// run's result says nothing about the code as it is now.
    test_run: Option<TestRunRecord>,
    /// Every test run the session made, by how each came out.
    test_runs: TestRuns,
    agents_spawned: u64,
    agents_completed: u64,
    agents_failed: u64,
    agents_cancelled: u64,
    /// Sub-agents still running when a fatal error ended the session.
    agents_interrupted: u64,
    running_agents: BTreeSet<AgentId>,
    /// The sub-agents whose end has been counted, by their exit or by the
    /// session ending under them, so that an exit said after it is not a
    /// second end.
    ended_agents: BTreeSet<AgentId>,
    peak_running_agents: u64,
    /// The calls whose shell command the backend moved to the background
    /// and has not said ended.
    background_commands: BTreeSet<ToolCallId>,
    /// When the backend will next start a turn of its own on a wakeup the
    /// agent scheduled, in seconds since the Unix epoch, while one is pending.
    wakeup: Option<u64>,
    errors: u64,
    /// The errors reported since the operator last sent a prompt.
    errors_since_prompt: u64,
    /// What the backend's own turn totals carried beyond what the turns'
    /// messages reported, summed over the session.
    beyond_messages: TokenCounts,
    fatal_error: Option<String>,
    /// The commands the backend last said it runs from a prompt.
    commands: Vec<SlashCommand>,
    /// The models the backend last said it offers.
    models: Vec<ModelOption>,
    /// The MCP servers the backend last said it has configured.
    mcp_servers: Vec<McpServer>,
    /// What every request of a fresh conversation carries, as the backend
    /// last counted it.
    base_context: Option<BaseContext>,
    /// The goal the operator set, while it is worked toward and, once a
    /// check found it met or the operator cleared it, until their next
    /// prompt. A clear of the conversation ends it, as the backend does.
    goal: Option<Goal>,
    /// Whether the turn that typed a clear has not ended — or, for a
    /// conversation read back from the clear it opens on, may not have: its
    /// end belongs to the conversation that was cleared, and is not a turn of
    /// the new one.
    clear_open: bool,
}

impl SessionState {
    /// What the backend's turn totals reported beyond what the turns'
    /// messages did, summed over the session: tokens the session's totals
    /// hold only where a bill carried them, and no message accounts for.
    pub fn beyond_messages(&self) -> &TokenCounts {
        &self.beyond_messages
    }

    /// An empty session.
    pub fn new() -> Self {
        Self::default()
    }

    /// Folds a whole stream in one call.
    pub fn replay<'a>(events: impl IntoIterator<Item = &'a Event>) -> Self {
        let mut state = Self::new();
        for event in events {
            state.apply(event);
        }
        state
    }

    /// Folds one event in.
    ///
    /// Every case is total: an end without a start, an exit without a spawn, a
    /// response without a request are all counted rather than dropped, because
    /// a silently ignored event is a total that cannot be defended. What
    /// changes nothing is an event said again: a turn's end straight after
    /// the end it repeats, and a call's end or an agent's exit once that
    /// call or agent has ended.
    pub fn apply(&mut self, event: &Event) {
        // A prompt that reached no backend, the operator looking, the
        // backend saying another turn follows and its taking in or dropping a
        // queued prompt are not things that happened in the session's conversation,
        // so an end said again after any of them is still said again.
        if let Event::PromptNotSent { .. }
        | Event::Looked
        | Event::TurnFollows
        | Event::PromptTaken
        | Event::PromptWithdrawn = event
        {
            return;
        }
        // Nor is a prompt kept as sent reaching none after all, which takes
        // back what folding it in did.
        if let Event::PromptUndelivered { text, .. } = event {
            self.undelivered(text);
            return;
        }
        // A guess at the next prompt is not something that happened in the
        // conversation either. One made while a turn runs is about a
        // conversation that has already moved past it.
        if let Event::PromptSuggested { text } = event {
            if !self.turn_running {
                self.suggestion = Some(text.clone());
            }
            return;
        }
        let was_running = self.turn_running;
        let shape = self.touch_shape();
        if self.opens_a_turn(event) {
            self.turn_running = true;
        }
        let confirms = self.confirms_the_turn(event);
        for prompt in &mut self.unconfirmed {
            match (&mut prompt.opened, confirms) {
                (Some(_), true) => prompt.opened = None,
                // Something happened in the conversation after the prompt,
                // which would have said the last event was no end.
                (Some(before), false) => {
                    before.ended_last = false;
                    before.left_last = false;
                }
                (None, _) => {}
            }
        }
        self.fold(event);
        if moves_touches(event) || self.touch_shape() != shape {
            self.touches.0 = self.touches.0.wrapping_add(1);
        }
        // A turn after the error that ended the process is the session taken
        // up again in another, as `--resume` takes it: the error ended that
        // process and not the session, which is still counted as reporting it.
        if self.turn_running && !was_running {
            self.fatal_error = None;
            self.suggestion = None;
        }
        self.ended_last = matches!(
            event,
            Event::TurnEnded | Event::Error { fatal: true, .. } | Event::SessionLeft
        );
        self.left_last = matches!(event, Event::SessionLeft);
    }

    /// Whether `event` is the first anyone hears of a turn no prompt
    /// opened: the session's own agent at work
    /// ([`Event::is_main_agent_at_work`]) while no turn runs. The backend
    /// starts such a turn of itself when a sub-agent or a command it left in
    /// the background ends and it is told so. Its beginning is not marked, so
    /// the turn is counted, as one the fold never saw begin, from where the
    /// last one ended. A sub-agent working on after its turn ended opens
    /// nothing, and nor does the reply in the turn that typed a clear, which
    /// is no turn of the conversation it starts. A command the operator ran
    /// with `!` is not the agent's either: the backend runs nothing of it,
    /// and hears of it only once it has ended, in the turn an
    /// [`Event::CommandsHanded`] opens.
    fn opens_a_turn(&self, event: &Event) -> bool {
        event.is_main_agent_at_work() && !self.turn_running && !self.clear_open
    }

    /// Whether `event` says the running turn is one the backend works on,
    /// whatever became of the prompts it took before: its own agent heard
    /// at work in it, as [`SessionState::opens_a_turn`] reads that, or the
    /// operator's commands handed on into it. No prompt that reached no
    /// backend takes such a turn with it.
    fn confirms_the_turn(&self, event: &Event) -> bool {
        matches!(event, Event::CommandsHanded { .. })
            || (event.is_main_agent_at_work() && !self.clear_open)
    }

    /// The newest prompt the running turn took with `text` reached no
    /// backend ([`Event::PromptUndelivered`]): what folding it in did to the
    /// turn and the captions is done by the next prompt the turn took, which
    /// would have done it had this one never been folded, or else taken
    /// back. It stays counted among the session's prompts, which the
    /// operator sent. Nothing where the turn took no such prompt.
    fn undelivered(&mut self, text: &str) {
        let Some(at) = self
            .unconfirmed
            .iter()
            .rposition(|prompt| prompt.text == text)
        else {
            return;
        };
        let mut prompt = self.unconfirmed.remove(at);
        bump(&mut self.undelivered_prompts);
        // The answer it carried reached nobody, whatever a later prompt does:
        // the question it answered is still open.
        if let Some(question) = prompt.answered.take() {
            self.ask(question);
        }
        self.touches.0 = self.touches.0.wrapping_add(1);
        match self.unconfirmed.get_mut(at) {
            Some(next) => {
                if prompt.first {
                    self.first_prompt = Some(next.text.clone());
                }
                if prompt.captions_turn {
                    self.turn_prompt = Some(next.text.clone());
                }
                next.take_over(prompt);
            }
            None => self.take_back(prompt),
        }
    }

    /// Takes back what folding `prompt` in did, no later prompt of the turn
    /// doing it instead: the captions it gave, the errors it took as read,
    /// the ended goal it let go of and the turn it opened, where the backend
    /// was heard in none.
    fn take_back(&mut self, prompt: Unconfirmed) {
        self.errors_since_prompt = self.errors_since_prompt.saturating_add(prompt.errors_read);
        if prompt.first {
            self.first_prompt = None;
        }
        if prompt.captions_turn {
            self.turn_prompt = None;
        }
        if self.goal.is_none() {
            self.goal = prompt.goal;
        }
        if let Some(before) = prompt.opened {
            self.turn_running = false;
            self.turn_began = before.turn_began;
            self.window_reported |= before.window_reported;
            self.usage_reported |= before.usage_reported;
            self.fatal_error = self.fatal_error.take().or(before.fatal_error);
            self.suggestion = self.suggestion.take().or(before.suggestion);
            self.ended_last = before.ended_last;
            self.left_last = before.left_last;
        }
    }

    /// What opening a turn changes, as it stands now.
    fn unopened(&self) -> Unopened {
        Unopened {
            turn_began: self.turn_began,
            window_reported: self.window_reported,
            usage_reported: self.usage_reported,
            fatal_error: self.fatal_error.clone(),
            suggestion: self.suggestion.clone(),
            ended_last: self.ended_last,
            left_last: self.left_last,
        }
    }

    /// Something was sent for the agent to answer: it opens a turn, or
    /// joins the one running.
    fn prompted(&mut self) {
        if !self.turn_running && !self.clear_open {
            self.turn_began = Some(self.mark());
            self.window_reported = false;
            self.usage_reported = false;
        }
        self.turn_running = true;
    }

    fn fold(&mut self, event: &Event) {
        match event {
            // A meta that names the conversation and not the model says
            // nothing about the model: the one known stays, on the meta too,
            // which is what a refused change falls back to.
            Event::SessionMeta(meta) => {
                let mut meta = meta.clone();
                if meta.model.is_none() {
                    meta.model = self.meta.as_ref().and_then(|known| known.model.clone());
                }
                if let Some(model) = &meta.model {
                    self.model = Some(model.clone());
                }
                self.meta = Some(meta);
            }

            Event::ModeSelected { mode } => self.mode = Some(*mode),
            Event::ModeUnknown => self.mode = None,

            // The operator's choice stands until the backend says what it
            // resolved that to, which is the next `SessionMeta`, or refuses
            // it. Showing the model it has moved off instead would tell the
            // operator their choice did not land.
            Event::ModelSelected { model } => self.model = Some(model.clone()),

            // Back to what the backend is running: the model a change it took
            // put it on where the refusal says so, otherwise what it last
            // reported, or no model where it has reported none. The choice it
            // refused never ran.
            Event::ModelRefused { back_to } => {
                self.model = back_to
                    .clone()
                    .or_else(|| self.meta.as_ref().and_then(|meta| meta.model.clone()))
                    .or_else(|| self.configured_model.clone());
            }

            // Said before any turn, and so the session's model only where
            // nothing truer has named one: a turn's report, or the operator's
            // choice.
            Event::ModelConfigured { model, effort } => {
                self.configured_model = Some(model.clone());
                self.configured_effort = effort.clone();
                if self.model.is_none() {
                    self.model = Some(model.clone());
                }
            }

            Event::Account { plan } => self.plan = plan.clone(),
            Event::BaseContext(base) => self.base_context = Some(base.clone()),

            Event::Titled { title } => self.title = Some(title.clone()),
            Event::SideAnswered { question, answer } => {
                self.asides.push((question.clone(), answer.clone()));
            }

            // Nothing was asked, so nothing is counted: no turn, no prompt
            // and no caption. `apply` passes it over before it reaches here,
            // and keeps a suggestion there for the same reason.
            Event::PromptNotSent { .. } | Event::PromptSuggested { .. } => {}

            // A prompt sent while a turn runs joins it: the turn began with
            // the first one. So does one sent while the turn that typed a
            // clear may still run, which a conversation read back from its
            // clear cannot tell from one that has ended until that turn's end
            // comes: joined, what the conversation spent before the prompt is
            // its first turn's, as it is live.
            Event::UserMessage { text } => {
                let errors_read = std::mem::take(&mut self.errors_since_prompt);
                let unconfirmed = Unconfirmed {
                    errors_read,
                    answered: self.answer(text),
                    text: text.clone(),
                    opened: (!self.turn_running).then(|| self.unopened()),
                    captions_turn: self.turn_prompt.is_none(),
                    first: self.first_prompt.is_none(),
                    goal: self.goal.clone().filter(|goal| !goal.is_pursued()),
                };
                self.unconfirmed.push(unconfirmed);
                bump(&mut self.user_messages);
                self.goal = self.goal.take().filter(Goal::is_pursued);
                if self.first_prompt.is_none() {
                    self.first_prompt = Some(text.clone());
                }
                self.prompted();
                if self.turn_prompt.is_none() {
                    self.turn_prompt = Some(text.clone());
                }
            }

            // The operator's commands handed to the agent open a turn, or
            // join the one running, as a prompt does; the words are Niobe's,
            // so they are no prompt of the operator's and leave a goal be.
            Event::CommandsHanded { .. } => self.prompted(),

            // An end with no turn running is still a turn, one the fold did
            // not see begin — a command the CLI answers itself sends no
            // prompt — as long as anything came between it and the last end.
            // With nothing between, it is the last turn's end said again,
            // and a turn recorded for it would be one nobody ran.
            Event::TurnEnded if self.ended_last => {}
            Event::TurnEnded if self.clear_open => self.end_clear(false),
            Event::TurnEnded => self.end_turn(false),

            Event::AssistantDelta { text } => self.pending_assistant.push_str(text),

            Event::AssistantMessage { text, agent: None } => {
                bump(&mut self.assistant_messages);
                self.pending_assistant.clear();
                self.last_assistant = Some(text.clone());
                self.decided(text, None);
                for question in question::questions(text) {
                    self.ask(question);
                }
            }
            Event::AssistantMessage {
                text,
                agent: Some(agent),
            } => {
                self.agents_said.insert(agent.clone(), text.clone());
                self.decided(text, Some(agent));
                self.agent_worked();
            }

            Event::ToolCallStart {
                id,
                name,
                input,
                agent,
                touches,
                ..
            } => {
                self.call_started(id, name, input, agent.as_ref(), touches);
                if agent.is_some() {
                    self.agent_worked();
                }
            }

            // An end said again for a call already ended is the same call
            // ending, as a start said twice is one start.
            Event::ToolCallEnd { id, .. } if self.ended_tools.contains(id) => {}
            Event::ToolCallEnd {
                id,
                name,
                input,
                bytes,
                outcome,
                summary,
                command,
                decided,
                ..
            } => {
                self.ended_tools.insert(id.clone());
                bump(&mut self.tools.finished);
                self.tools.output_bytes = self.tools.output_bytes.saturating_add(*bytes);
                bump(self.tools.by_name.entry(name.clone()).or_default());
                let reading = work::of_call(name, command.as_deref(), summary.as_deref(), input);
                let kind = self.tools.by_work.entry(reading.work).or_default();
                bump(&mut kind.calls);
                for specific in reading.specifics {
                    bump(kind.specifics.entry(specific).or_default());
                }
                match outcome {
                    ToolOutcome::Ok => {}
                    ToolOutcome::Failed => {
                        bump(&mut self.tools.failed);
                        bump(self.tools.failed_by_name.entry(name.clone()).or_default());
                        bump(&mut kind.failed);
                    }
                    ToolOutcome::Denied => {
                        bump(&mut self.tools.denied);
                        bump(self.tools.denied_by_name.entry(name.clone()).or_default());
                        bump(&mut kind.denied);
                    }
                    // The operator's own stop: the tool neither failed nor
                    // was refused, so it counts against neither.
                    ToolOutcome::Interrupted => {
                        bump(&mut self.tools.stopped);
                        bump(self.tools.stopped_by_name.entry(name.clone()).or_default());
                        bump(&mut kind.stopped);
                    }
                }
                let open = self.in_flight_tools.remove(id);
                if open.is_none() {
                    // A call that was cut short and has now ended: it ran to
                    // its end after the turn or the agent that left it
                    // running, so it is one call that finished, and not one
                    // that was interrupted as well, nor an end with no start.
                    match self.cut_tools.remove(id) {
                        true => {
                            self.tools.interrupted = self.tools.interrupted.saturating_sub(1);
                        }
                        false => bump(&mut self.tools.unmatched_ends),
                    }
                }
                let agent = open.and_then(|call| call.agent);
                if let Some(summary) = decided {
                    self.decisions.push(DecisionRecord {
                        summary: summary.clone(),
                        agent: agent.clone(),
                    });
                }
                self.ended_by = agent;
            }

            Event::Usage(usage) => {
                self.totals.add(usage);
                match self.process_billed {
                    true => self.bill_usage(usage),
                    false => self.unbilled.push(Unbilled::Usage(usage.clone())),
                }
                // A record that measured nothing owes for a request its
                // backend states only in its next bill: owed above, and no
                // sign that the turn spent anything.
                self.usage_reported |= measures(usage);
            }

            // The last report replaces the one before it: a window is a level,
            // not a quantity, so summing two reports of it would be nonsense.
            // A report that names no window says only whether the plan is
            // spending beyond its fee; the levels before it still stand. One
            // that does not say whether extra is allowed leaves what was last
            // said: silence is not a change of mind.
            Event::UsageWindows(windows) => {
                let measured = !windows.is_empty();
                if windows.five_hour.is_some() {
                    bump(&mut self.five_hour_reports);
                    self.five_hour_left = false;
                }
                let said = match (windows.overage, self.usage_windows) {
                    (crate::event::Overage::Unreported, Some(before)) => before.overage,
                    (overage, _) => overage,
                };
                let windows = match (windows.is_empty(), self.usage_windows) {
                    (true, Some(before)) => UsageWindows {
                        using_overage: windows.using_overage,
                        ..before
                    },
                    _ => *windows,
                };
                self.usage_windows = Some(UsageWindows {
                    overage: said,
                    ..windows
                });
                self.window_reported |= measured;
            }

            // The last report stands for what the session is billed from here
            // on; what was spent before a change was spent the other way,
            // but for what this process spent before it said, which is
            // billed the way it says.
            Event::Billing { billing } => {
                if self.billed_since_said && self.billing.is_some_and(|before| before != *billing) {
                    self.billing_changed = true;
                }
                if self.billing != Some(*billing) {
                    self.billed_since_said = false;
                }
                self.billing = Some(*billing);
                self.bill_what_waited();
            }

            // A level again, and the last one stands — including after a
            // compaction, when it drops: a high-water mark would keep showing
            // a context the model no longer has.
            Event::Context(context) => {
                self.context = Some(context.clone());
                self.context_floor = false;
            }

            // The conversation started over is a new session in everything
            // but the process: see `started_over`.
            Event::Cleared => *self = self.started_over(),

            // The provider serves the session whatever it has spent, and goes
            // on serving it past a clear: see `started_over`.
            Event::ServedElsewhere => {
                self.totals.serve_elsewhere();
                self.metered.serve_elsewhere();
            }

            // As a fatal error does, without being one: the process stopped,
            // and whatever it was running will report nothing more.
            Event::SessionLeft => {
                self.pending_permissions.clear();
                self.pending_assistant.clear();
                self.interrupt_backend_work();
                self.cut_short();
                self.process_ended();
                self.five_hour_left = true;
                self.turn_last_ended.five_hour = None;
            }

            // As the session leaving does for the money, and for nothing
            // else: no turn was running, what ran in the background was said
            // to have ended before this, and the session goes on in the
            // process the backend starts on the same conversation.
            Event::ProcessEnded => self.process_ended(),

            Event::PermissionRequest { id, .. } => {
                bump(&mut self.permission_requests);
                self.pending_permissions.insert(id.clone());
            }

            Event::PermissionWithdrawn { id } => {
                self.pending_permissions.remove(id);
            }

            Event::PermissionResponse { id, decision, .. } => {
                self.pending_permissions.remove(id);
                if !decision.allowed() {
                    bump(&mut self.permissions_denied);
                }
            }

            Event::FileChange {
                path,
                added,
                removed,
                hunks,
                scope,
            } => match scope {
                ChangeScope::Project => self.change_file(path, *added, *removed, hunks),
                // The agent's own notes are not what is being built: the
                // session's files and their line counts are the project's.
                ChangeScope::AgentMemory => {
                    self.notes.insert(path.clone());
                }
            },

            Event::OperatorEdit {
                path,
                added,
                removed,
                hunks,
            } => self.operator_edited(path, *added, *removed, hunks),

            // What the agent was told is no longer to be told.
            Event::EditsHanded { paths } => {
                self.untold_saves.retain(|save| !paths.contains(&save.path));
            }

            Event::TestRun {
                counts,
                exit_code,
                failed,
                failures,
                ..
            } => {
                let run = TestRunRecord::new(*counts, *exit_code, *failed, failures.clone());
                self.test_runs.count(&run);
                self.test_run = Some(run);
            }

            // A spawn said again for an agent already running is the same
            // agent, as an exit said twice is one exit. One for an agent that
            // has ended runs it again, and its next exit is that run's.
            Event::AgentSpawn { id, .. } => {
                self.ended_agents.remove(id);
                if self.running_agents.insert(id.clone()) {
                    bump(&mut self.agents_spawned);
                }
                let running = self.running_agents.len() as u64;
                self.peak_running_agents = self.peak_running_agents.max(running);
            }

            Event::BackgroundCommandStarted { id } => {
                self.background_commands.insert(id.clone());
            }
            Event::BackgroundCommandEnded { id, .. } => {
                self.background_commands.remove(id);
            }

            Event::Wakeup { at } => self.wakeup = *at,

            // A sub-agent's own figures are what a pane draws beside it. Its
            // context size is not a spend, and its tokens are already in the
            // session's usage records, so nothing here counts them again.
            Event::AgentProgress { .. } | Event::Addressed { .. } => {}

            // An exit without a spawn is still an agent that ended. One the
            // backend's end already counted as interrupted did not also
            // complete, and an exit reported twice is one exit. A call the
            // agent still had running reports no end now that it has gone.
            Event::AgentExit { id, .. } if self.ended_agents.contains(id) => {}
            Event::AgentExit { id, outcome } => {
                self.running_agents.remove(id);
                self.ended_agents.insert(id.clone());
                let cut: Vec<ToolCallId> = self
                    .in_flight_tools
                    .iter()
                    .filter(|(_, call)| call.agent.as_ref() == Some(id))
                    .map(|(call, _)| call.clone())
                    .collect();
                self.cut_calls(cut);
                match outcome {
                    AgentOutcome::Completed => bump(&mut self.agents_completed),
                    AgentOutcome::Failed => bump(&mut self.agents_failed),
                    AgentOutcome::Cancelled => bump(&mut self.agents_cancelled),
                }
            }

            Event::Error { message, fatal } => {
                bump(&mut self.errors);
                bump(&mut self.errors_since_prompt);
                if *fatal {
                    self.fatal_error = Some(message.clone());
                    // Nothing is left to take an answer: a prompt the session
                    // ended on was asked and never answered, and waits on no
                    // one now.
                    self.pending_permissions.clear();
                    self.pending_assistant.clear();
                    self.interrupt_backend_work();
                    self.cut_short();
                    self.process_ended();
                }
            }

            // A request the backend could not sign in for failed, as one
            // that errored did, but nothing else of the session's changes:
            // the backend is still there, and goes on once signed in again.
            Event::SignInNeeded { .. } => {
                bump(&mut self.errors);
                bump(&mut self.errors_since_prompt);
            }

            // A notice changes nothing that is counted: it explains the
            // numbers around it, and the transcript is where it is read.
            Event::Notice { .. } | Event::LimitReached { .. } => {}
            // Passed over in `apply`, before the fold: the turn it forecasts
            // is counted when it comes, from what it does, and the prompt
            // taken in or dropped was counted when it was sent; one that
            // reached no backend after all is taken back there.
            // What the agent says of its work is words on the screen, and
            // no figure or state of the session's.
            Event::Looked
            | Event::PromptUndelivered { .. }
            | Event::TurnFollows
            | Event::PromptTaken
            | Event::PromptWithdrawn
            | Event::Narration { .. } => {}
            Event::Goal { report } => self.goal = Goal::after(self.goal.take(), report),
            // Kept apart rather than added to the totals: where the backend
            // bills what its messages did not report, the turn's bill already
            // carries it, and adding it here would count it twice.
            Event::TurnTotalDiffers {
                per_message,
                reported,
                ..
            } => {
                self.beyond_messages = self.beyond_messages.plus(&per_message.short_of(reported));
            }
            Event::Commands { commands } => self.commands = commands.clone(),
            Event::McpServers { servers } => self.mcp_servers = servers.clone(),
            Event::CompactionStarted => self.compacting = true,
            Event::CompactionEnded => self.compacting = false,
            // The boundary is the compaction done, which a backend may report
            // without having said it ended.
            Event::Compacted { trigger, after, .. } => {
                self.compacting = false;
                self.compacted = Some(*trigger);
                self.context_compacted(*after);
            }
            Event::Models { models } => self.models = models.clone(),
        }
    }

    /// The context once a compaction has ended, `after` being what the
    /// backend says it left.
    ///
    /// The last request's figure is of a conversation the model no longer
    /// has, so it goes whatever happens. What the backend says is left stands
    /// in as a floor, on the model and window that request measured; without
    /// that request there is no window to read it against, and without the
    /// backend's figure there is nothing, as after [`Event::Cleared`]. The
    /// next request's measurement replaces either.
    fn context_compacted(&mut self, after: Option<u64>) {
        let last = self.context.take();
        self.context = last.zip(after).map(|(last, tokens)| Context {
            tokens,
            model: last.model,
            window: last.window,
        });
        self.context_floor = self.context.is_some();
    }

    /// Records every call and sub-agent the backend had running as cut short
    /// by its end: none of them will report an end now, and one counted as
    /// running for good is a session the panes say is still working.
    ///
    /// A command the operator ran with `!` is not the backend's, keeps
    /// running, and ends with a report of its own.
    fn interrupt_backend_work(&mut self) {
        let cut: Vec<ToolCallId> = self
            .in_flight_tools
            .iter()
            .filter(|(_, call)| !call.is_operators())
            .map(|(id, _)| id.clone())
            .collect();
        self.cut_calls(cut);
        let agents = std::mem::take(&mut self.running_agents);
        self.agents_interrupted = self.agents_interrupted.saturating_add(agents.len() as u64);
        self.ended_agents.extend(agents);
        // The backend's commands end with it, and no end of theirs will come.
        self.background_commands.clear();
    }

    /// Records every call the ending turn left running as cut short: the
    /// backend has said the turn is over, and an end it did not send before
    /// that — a call whose permission prompt the stop withdrew — it will not
    /// send after it.
    ///
    /// A sub-agent still running goes on past the turn that spawned it, in
    /// the background, and its calls with it; so does a command the operator
    /// ran with `!`.
    fn interrupt_what_the_turn_left(&mut self) {
        let cut: Vec<ToolCallId> = self
            .in_flight_tools
            .iter()
            .filter(|(_, call)| {
                !call.is_operators() && !call.is_agent_running(&self.running_agents)
            })
            .map(|(id, _)| id.clone())
            .collect();
        self.cut_calls(cut);
    }

    /// Folds a call's start in. A start said again for a call already running
    /// is one call, where its last start says it works and running the
    /// command its last start names, in the place its first start took and
    /// under the agent either named; one for a call that has ended starts it
    /// again, as the newest call.
    fn call_started(
        &mut self,
        id: &ToolCallId,
        name: &str,
        input: &str,
        agent: Option<&AgentId>,
        touches: &[Touch],
    ) {
        self.ended_tools.remove(id);
        let command = (name == OPERATOR_SHELL).then(|| input.to_owned());
        let touches: Vec<Touch> = touches
            .iter()
            .filter(|touch| Touch::fits(&touch.path))
            .take(Touch::MOST_PER_CALL)
            .cloned()
            .collect();
        match self.in_flight_tools.get_mut(id) {
            Some(call) => {
                name.clone_into(&mut call.name);
                call.command = command;
                call.touches = touches;
                if let Some(agent) = agent {
                    call.agent = Some(agent.clone());
                }
            }
            None => {
                let order = self.starts;
                self.starts = self.starts.saturating_add(1);
                bump(&mut self.tools.started);
                self.in_flight_tools.insert(
                    id.clone(),
                    InFlight {
                        name: name.to_owned(),
                        command,
                        touches,
                        agent: agent.cloned(),
                        order,
                    },
                );
            }
        }
    }

    /// Records each of `cut` as cut short: no end will arrive for it.
    ///
    /// Each is remembered, since an end that was only late — a sub-agent's
    /// own records are folded in by their stamps, and one can come after its
    /// agent's exit — is still the end of the call and moves it from
    /// interrupted to finished.
    fn cut_calls(&mut self, cut: Vec<ToolCallId>) {
        for id in cut {
            self.in_flight_tools.remove(&id);
            self.cut_tools.insert(id);
            bump(&mut self.tools.interrupted);
        }
    }

    /// Where the session stands now, as a turn beginning or ending here would
    /// be measured from.
    fn mark(&self) -> TurnMark {
        TurnMark {
            tokens: self.totals.tokens(),
            five_hour: self
                .usage_windows
                .and_then(|windows| windows.five_hour)
                .filter(|_| !self.five_hour_left),
        }
    }

    /// Keeps `question`, asked in a reply, as open: asked again, the one
    /// kept is open again where it was, and a new one goes last, letting go
    /// of the oldest past [`MOST_QUESTIONS`].
    fn ask(&mut self, question: String) {
        match self.questions.iter_mut().find(|kept| kept.text == question) {
            Some(kept) => kept.answered = false,
            None => {
                if self.questions.len() >= MOST_QUESTIONS {
                    self.questions.remove(0);
                }
                self.questions.push(AskedQuestion {
                    text: question,
                    answered: false,
                });
            }
        }
    }

    /// Marks answered the open question `prompt` answers, in the form
    /// [`question::answer`] writes, and gives it back; `None` where it
    /// answers none that is open.
    fn answer(&mut self, prompt: &str) -> Option<String> {
        let question = question::answered(prompt)?;
        let kept = self
            .questions
            .iter_mut()
            .find(|kept| !kept.answered && kept.text == question)?;
        kept.answered = true;
        Some(question)
    }

    /// Keeps each decision the finished reply `reply` states, under the
    /// sub-agent that stated it, or under none where the reply is the
    /// session's own agent's.
    fn decided(&mut self, reply: &str, agent: Option<&AgentId>) {
        self.decisions
            .extend(
                decision::decisions(reply)
                    .into_iter()
                    .map(|summary| DecisionRecord {
                        summary,
                        agent: agent.cloned(),
                    }),
            );
    }

    /// Notes that the process the session ran in has ended, taking with it
    /// any bill of what is still owed for: see [`Totals::strand`]. What it
    /// spent before saying how it is billed is billed as the session last
    /// was, since no later process says it for this one; the next process
    /// is heard from afresh.
    fn process_ended(&mut self) {
        // The process held the wakeup, and nothing fires it now.
        self.wakeup = None;
        self.bill_what_waited();
        self.totals.strand();
        self.metered.strand();
        self.process_billed = false;
    }

    /// Notes that a sub-agent did something a backend bills for — wrote a
    /// message or called a tool — which no usage record may hold until the
    /// next bill: see [`Totals::agent_work_unbilled`]. The work is billed
    /// the way its process says, as each record is.
    fn agent_worked(&mut self) {
        self.totals.agent_work_unbilled = true;
        match self.process_billed {
            true => self.bill_agent_work(),
            // One mark stands for any run of work: what it says is only
            // that the next bill is short, wherever in the run it falls.
            false if self.unbilled.last() == Some(&Unbilled::AgentWork) => {}
            false => self.unbilled.push(Unbilled::AgentWork),
        }
    }

    /// Bills a record the way the session was last said to be billed.
    fn bill_usage(&mut self, usage: &Usage) {
        self.billed_since_said = true;
        if self.billing == Some(Billing::Metered) {
            self.metered.add(usage);
        }
    }

    /// Bills a sub-agent's work the way the session was last said to be
    /// billed.
    fn bill_agent_work(&mut self) {
        if self.billing == Some(Billing::Metered) {
            self.metered.agent_work_unbilled = true;
        }
    }

    /// Bills what the process spent before it said how it is billed, in the
    /// order it was spent, the way the session was last said to be, and
    /// takes that as what the process says from here on.
    ///
    /// Called where the process says, and where it has run a turn to its end
    /// or ended without saying: then the billing last said is the one thing
    /// known, and a record held for ever would be in no part.
    fn bill_what_waited(&mut self) {
        self.process_billed = true;
        for waited in std::mem::take(&mut self.unbilled) {
            match waited {
                Unbilled::Usage(usage) => self.bill_usage(&usage),
                Unbilled::AgentWork => self.bill_agent_work(),
            }
        }
    }

    /// What the session is once its conversation has been started over: a
    /// new one, which has said and spent nothing, on the same backend.
    ///
    /// What stays is what the backend and the account say rather than what
    /// the session did — the conversation's identity, the mode and model, the
    /// plan's windows, how it is billed, the commands, models and servers on
    /// offer — and what is in flight and cannot be forgotten without
    /// dropping it: a question waiting on the operator, a sub-agent still
    /// running with the calls it has running, a command the operator ran.
    /// Each is counted as started in the conversation it goes on in, so that
    /// its end is an end and not one without a start. The turn that typed the
    /// clear is still open, and its end is the old conversation's.
    fn started_over(&mut self) -> Self {
        let running_agents = std::mem::take(&mut self.running_agents);
        let pending_permissions = std::mem::take(&mut self.pending_permissions);
        let mut in_flight_tools = std::mem::take(&mut self.in_flight_tools);
        in_flight_tools
            .retain(|_, call| call.is_operators() || call.is_agent_running(&running_agents));
        let running = running_agents.len() as u64;
        Self {
            meta: self.meta.take(),
            mode: self.mode,
            model: self.model.take(),
            configured_model: self.configured_model.take(),
            configured_effort: self.configured_effort.take(),
            plan: self.plan.take(),
            usage_windows: self.usage_windows.take(),
            five_hour_left: self.five_hour_left,
            billing: self.billing.take(),
            commands: std::mem::take(&mut self.commands),
            models: std::mem::take(&mut self.models),
            mcp_servers: std::mem::take(&mut self.mcp_servers),
            base_context: self.base_context.take(),
            permission_requests: pending_permissions.len() as u64,
            pending_permissions,
            agents_spawned: running,
            peak_running_agents: running,
            running_agents,
            // A command in the background is the backend's, not the
            // conversation's, and goes on past a clear as an agent does.
            background_commands: std::mem::take(&mut self.background_commands),
            // So is a wakeup: the backend's process holds it, and fires it
            // into whichever conversation it then holds.
            wakeup: self.wakeup.take(),
            tools: ToolTotals {
                started: in_flight_tools.len() as u64,
                ..ToolTotals::default()
            },
            in_flight_tools,
            starts: self.starts,
            touches: self.touches,
            turn_running: self.turn_running,
            // Open whether or not a turn was seen running: a conversation
            // read back from its own record opens on the clear, and the
            // prompt that typed it is the last of the session before. Its
            // turn's end is no turn of this conversation either way, and
            // `end_clear` still counts a turn that sent a prompt or spent.
            clear_open: true,
            totals: Totals::served_as(&self.totals),
            metered: Totals::served_as(&self.metered),
            ..Self::default()
        }
    }

    /// Ends the turn that typed a clear, which is no turn of the conversation
    /// it started: nothing is recorded, and nothing it left open is carried
    /// into the new one.
    ///
    /// `cut` is whether the session ended under it rather than the backend
    /// ending it.
    fn end_clear(&mut self, cut: bool) {
        // A prompt sent, or tokens spent, after the clear belong to the new
        // conversation, and the turn that carried them ends here: it is its
        // first, and the turns would otherwise not add up to the session's
        // total. A prompt that reached no backend is carried by no turn.
        if self.user_messages > self.undelivered_prompts || self.usage_reported {
            self.end_turn(cut);
            return;
        }
        // No turn to record, but the backend has still said this one is
        // over: a question or a call of its own it left open ends with it,
        // as any turn's does, or the panes would say it waits for ever.
        self.close_what_the_turn_left();
        self.turn_running = false;
    }

    /// Ends the turn the session's own end cut short, and records what it
    /// spent; with no turn running, and none that may be, there is none to
    /// end.
    ///
    /// The turn that typed a clear is ended as its own end would end it, so
    /// that the conversation reads the same live, where the fold saw that
    /// turn running, and read back from the clear it opens on, where it did
    /// not: a turn of its own in neither where nothing was sent or spent
    /// since the clear, and the first one in both where something was.
    fn cut_short(&mut self) {
        match (self.clear_open, self.turn_running) {
            (true, _) => self.end_clear(true),
            (false, true) => self.end_turn(true),
            (false, false) => {}
        }
    }

    /// Closes what the ending turn left open, whether or not it is recorded
    /// as a turn.
    fn close_what_the_turn_left(&mut self) {
        self.clear_open = false;
        self.unconfirmed.clear();
        // A process that ran a turn to its end without saying how it is
        // billed is not going to say for that turn.
        self.bill_what_waited();
        // Nothing more of the turn comes until the next prompt, so a question
        // it left open waits on nobody: an answer to it would reach nothing.
        // A sub-agent still running is not the turn: one launched in the
        // background goes on after it, as its calls do, and the backend still
        // waits on what it asked. A reply left half-streamed is not the start
        // of the next one.
        let in_flight_tools = &self.in_flight_tools;
        let running_agents = &self.running_agents;
        self.pending_permissions.retain(|id| {
            in_flight_tools
                .get(id)
                .is_some_and(|call| call.is_agent_running(running_agents))
        });
        self.pending_assistant.clear();
        self.interrupt_what_the_turn_left();
        self.compacting = false;
    }

    /// Records the running turn as ended, and whether it was `cut` off rather
    /// than ended by the backend.
    fn end_turn(&mut self, cut: bool) {
        self.close_what_the_turn_left();
        let ended = self.mark();
        let began = self.turn_began.take().unwrap_or(self.turn_last_ended);
        let five_hour_share = match self.window_reported {
            true => window_share(began.five_hour, ended.five_hour),
            false => None,
        };
        // A total pinned at the largest count has stopped counting, so what
        // the turn spent cannot be read off it.
        let counted = self.usage_reported && ended.tokens != u64::MAX;
        self.turns.push(TurnRecord {
            number: u64::try_from(self.turns.len())
                .unwrap_or(u64::MAX)
                .saturating_add(1),
            tokens: counted.then(|| ended.tokens.saturating_sub(began.tokens)),
            five_hour_share,
            cut,
            compacted: self.compacted.take(),
            prompt: self.turn_prompt.take(),
        });
        self.turn_last_ended = ended;
        self.window_reported = false;
        self.usage_reported = false;
        self.turn_running = false;
    }

    /// The operator saved the file at `path` in the shell's Editor: kept
    /// apart from what the session changed, whose figures it leaves as they
    /// were, and whose lines in the file it moves — carried through the
    /// save's `hunks`, the operator's own lines marked as no one's, or no
    /// longer known where the save did not say which lines.
    fn operator_edited(
        &mut self,
        path: &str,
        added: Option<u64>,
        removed: Option<u64>,
        hunks: &[Hunk],
    ) {
        if let Some(file) = self
            .files_at
            .get(path)
            .and_then(|at| self.files.get_mut(*at))
        {
            let nothing = (added, removed) == (Some(0), Some(0));
            file.marks = match (hunks.is_empty(), nothing) {
                (true, true) => file.marks.take(),
                (true, false) => None,
                (false, _) => file
                    .marks
                    .take()
                    .and_then(|marks| crate::diff::carried(&marks, hunks)),
            };
        }
        if (added, removed) == (Some(0), Some(0)) {
            return;
        }
        for saves in [&mut self.operator_saves, &mut self.untold_saves] {
            saved_into(saves, path, added, removed);
        }
    }

    /// Folds one file change in, against the file's running totals and the
    /// marks of where the session's changes sit in it.
    ///
    /// The "why" is taken here rather than carried on the event: the fold is
    /// what knows the order the stream arrived in, and every backend gets the
    /// same rule for free — the last thing the model said before this call is
    /// the last [`Event::AssistantMessage`] the fold saw from the agent that
    /// made the call, because nothing else that agent says comes between a
    /// call and its result. Another agent's words can, while agents run at
    /// once, which is why each agent's are kept apart.
    fn change_file(
        &mut self,
        path: &str,
        added: Option<u64>,
        removed: Option<u64>,
        hunks: &[Hunk],
    ) {
        let said = match &self.ended_by {
            Some(agent) => self.agents_said.get(agent),
            None => self.last_assistant.as_ref(),
        };
        let why = said
            .map(String::as_str)
            .and_then(first_line)
            .map(str::to_owned);

        let at = match self.files_at.get(path) {
            Some(at) => *at,
            None => {
                self.files_at.insert(path.to_owned(), self.files.len());
                self.files.push(FileChanges {
                    path: path.to_owned(),
                    added: 0,
                    removed: 0,
                    added_unstated: 0,
                    removed_unstated: 0,
                    changes: 0,
                    why: None,
                    marks: Some(Vec::new()),
                });
                self.files.len() - 1
            }
        };

        let Some(file) = self.files.get_mut(at) else {
            return;
        };
        bump(&mut file.changes);
        file.mark(hunks, added, removed);
        match added {
            Some(lines) => file.added = file.added.saturating_add(lines),
            None => bump(&mut file.added_unstated),
        }
        match removed {
            Some(lines) => file.removed = file.removed.saturating_add(lines),
            None => bump(&mut file.removed_unstated),
        }
        // A change the model said nothing before keeps whatever it said before
        // the last one: an explanation that disappeared on the second edit to
        // the same file would read as the file having no reason to be there.
        if why.is_some() {
            file.why = why;
        }
    }

    /// The files the session changed, in the order it first changed them.
    pub fn files(&self) -> &[FileChanges] {
        &self.files
    }

    /// The files the operator saved in the shell's Editor this session, in
    /// the order they first saved each, with what their saves changed: none
    /// of it in [`SessionState::files`] or the session's figures.
    pub fn operator_saves(&self) -> &[OperatorSave] {
        &self.operator_saves
    }

    /// The files the operator saved since the agent was last told of them,
    /// in the order first saved since, with what those saves changed: what
    /// the next prompt sent tells it of, live or read back.
    pub fn untold_saves(&self) -> &[OperatorSave] {
        &self.untold_saves
    }

    /// The agent's own notes the session changed, each by the path the
    /// backend named it with, in order of path. None of them is among
    /// [`SessionState::files`].
    pub fn notes_changed(&self) -> impl Iterator<Item = &String> {
        self.notes.iter()
    }

    /// What is running, once the backend has said.
    pub fn meta(&self) -> Option<&SessionMeta> {
        self.meta.as_ref()
    }

    /// How tool calls are gated, once something has said, and none where the
    /// backend last said it gates them in a way [`Mode`] has no name for.
    pub fn mode(&self) -> Option<Mode> {
        self.mode
    }

    /// The model the session is on: what the backend last reported, or the one
    /// the operator has since chosen and it has not yet confirmed.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// The model the session is on as the operator reads it: [`Self::model`],
    /// but an alias the operator chose named by the release the backend said
    /// it runs on today, as the backend names the model it reports.
    ///
    /// [`Self::model`] keeps the alias, since it is what the backend takes and
    /// what a list of the models offered marks as chosen. An alias the backend
    /// said nothing of resolving is named as it was chosen rather than guessed
    /// at.
    pub fn model_release(&self) -> Option<&str> {
        let model = self.model()?;
        Some(
            self.models
                .iter()
                .find(|offer| offer.id == model)
                .and_then(|offer| offer.resolves_to.as_deref())
                .unwrap_or(model),
        )
    }

    /// The effort the backend's settings started the session at, where it
    /// said; a level chosen since is not folded here, since the backend does
    /// not report one.
    pub fn configured_effort(&self) -> Option<&str> {
        self.configured_effort.as_deref()
    }

    /// Token and cost totals.
    pub fn totals(&self) -> &Totals {
        &self.totals
    }

    /// What is left of the plan's usage windows, once a backend has said.
    ///
    /// `None` means nothing reported any — a metered profile, or a backend
    /// that does not emit them — and whatever shows these shows nothing at
    /// all rather than a zero, which would read as a window untouched.
    pub fn usage_windows(&self) -> Option<&UsageWindows> {
        self.usage_windows.as_ref()
    }

    /// How many reports have given the five-hour window's level. A level
    /// compared with one read earlier is a measurement of how far the window
    /// moved only where this has grown in between: otherwise it is the same
    /// reading, however much was spent since.
    pub fn five_hour_reports(&self) -> u64 {
        self.five_hour_reports
    }

    /// The plan the backend's sign-in is on, in the backend's own words, as
    /// it last said; `None` where it has said nothing of one.
    pub fn plan(&self) -> Option<&str> {
        self.plan.as_deref()
    }

    /// How the session is billed, as the backend or the profile last said.
    /// `None` where nothing has, which a consumer shows as not knowing rather
    /// than as either mode.
    pub fn billing(&self) -> Option<Billing> {
        self.billing
    }

    /// Whether the session has been billed more than one way, so that its
    /// cost is part list-price work on a plan and part money spent: the
    /// money is in [`SessionState::metered_totals`].
    pub fn billing_changed(&self) -> bool {
        self.billing_changed
    }

    /// Token and cost totals of the usage folded while the session was billed
    /// by use: of a session billed both ways, the part whose cost is money
    /// spent. A plan's part is left out, because its figure is what the work
    /// would have cost on the API and not what anyone paid.
    ///
    /// Usage is taken to be billed the way its own process says: a record
    /// that arrives once the process has said is billed as the session was
    /// last said to be, and one that arrives before — at the session's start,
    /// after a process takes it up again, after a clear — waits for the
    /// process to say, since a backend may learn it only from a turn's end.
    /// Where the process ends a turn, or itself, without saying, what waited
    /// is billed as the session was last said to be, and so in no part where
    /// nothing has said. A turn's cost settles only the records of its own
    /// part.
    pub fn metered_totals(&self) -> &Totals {
        &self.metered
    }

    /// The prompt the main agent's last request sent, and the window it went
    /// into where the backend said. `None` until a request has been reported,
    /// which is not an empty context: nothing has been measured.
    pub fn context(&self) -> Option<&Context> {
        self.context.as_ref()
    }

    /// Whether [`Self::context`] is what a compaction said it left — the
    /// summary and what was kept, without the system prompt and tools the
    /// next request sends beside them — rather than a request's measurement.
    /// Such a figure is a floor, and the next request replaces it.
    pub fn context_is_a_floor(&self) -> bool {
        self.context_floor
    }

    /// Tool call counters.
    pub fn tools(&self) -> &ToolTotals {
        &self.tools
    }

    /// Tool calls that started and have not ended, by name. A fatal error
    /// leaves only the operator's own commands here: it cuts the backend's
    /// short ([`ToolTotals::interrupted`]).
    pub fn in_flight_tools(&self) -> InFlightTools<'_> {
        InFlightTools(&self.in_flight_tools)
    }

    /// Where the calls still running work: every [`Touch`] the start of a
    /// call in [`SessionState::in_flight_tools`] named, the newest call's
    /// first and each call's in the order it named them — the first
    /// [`Touch::MOST_PER_CALL`] of a call's, a path longer than
    /// [`Touch::MOST_BYTES`] none of them. A call that ends or
    /// is cut short works nowhere from then on, and a clear keeps only the
    /// calls it keeps running, as it keeps the calls.
    pub fn open_touches(&self) -> Vec<OpenTouch<'_>> {
        let mut calls: Vec<(&ToolCallId, &InFlight)> = self.in_flight_tools.iter().collect();
        calls.sort_by_key(|(_, call)| std::cmp::Reverse(call.order));
        calls
            .into_iter()
            .flat_map(|(id, call)| {
                call.touches.iter().map(move |touch| OpenTouch {
                    path: &touch.path,
                    kind: touch.kind,
                    call: id,
                    tool: &call.name,
                    agent: call.agent.as_ref(),
                })
            })
            .collect()
    }

    /// A number that moves whenever what [`SessionState::open_touches`],
    /// [`SessionState::files`], the questions waiting, the turn or the
    /// sub-agents running say may have moved — a call starting, ending or cut
    /// short, a file changed, a question asked or answered, a turn starting or
    /// ending, a sub-agent spawned or exiting, a clear — and at no other
    /// event, so that a reader building something of those again only when it
    /// moves passes over the words streaming between them.
    ///
    /// Only told apart from the last one read, never counted: two states
    /// that hold the same compare equal whatever it reads.
    pub fn touches_revision(&self) -> u64 {
        self.touches.0
    }

    /// Moves [`SessionState::touches_revision`] past `seen`, the revision a
    /// later state of the session had reached, for this state, kept from
    /// before it, put back in its place — as a shell puts the session back
    /// as it stood before a prompt the backend never took. A reader that
    /// built something of that later state, or of any before it, reads this
    /// one as moved, and the events folded from here move it to numbers no
    /// reader has read; put back as it was, the state's next event would be
    /// numbered as the later state's was.
    pub fn keep_revision_ahead_of(&mut self, seen: u64) {
        self.touches.0 = self.touches.0.max(seen).wrapping_add(1);
    }

    /// The newest call agent `agent` has in flight, by the order the calls
    /// started — the session's own for `None` — never a command the operator
    /// ran with `!`, which is not the agent's.
    pub fn newest_in_flight(&self, agent: Option<&AgentId>) -> Option<&ToolCallId> {
        self.newest_in_flight_by_agent().get(&agent).copied()
    }

    /// [`SessionState::newest_in_flight`] for every agent with a call in
    /// flight, read in one pass over the calls: a reader that asked for each
    /// agent alone looked over every call once per agent.
    pub fn newest_in_flight_by_agent(&self) -> BTreeMap<Option<&AgentId>, &ToolCallId> {
        let mut newest: BTreeMap<Option<&AgentId>, (u64, &ToolCallId)> = BTreeMap::new();
        for (id, call) in &self.in_flight_tools {
            if call.is_operators() {
                continue;
            }
            let held = newest
                .entry(call.agent.as_ref())
                .or_insert((call.order, id));
            if call.order >= held.0 {
                *held = (call.order, id);
            }
        }
        newest
            .into_iter()
            .map(|(agent, (_, id))| (agent, id))
            .collect()
    }

    /// What [`SessionState::touches_revision`] watches besides the events
    /// that name a call, a file or an agent: a call cut short by a turn's or
    /// the process's end, or a question closed with the turn.
    fn touch_shape(&self) -> (bool, usize, usize, usize) {
        (
            self.turn_running,
            self.in_flight_tools.len(),
            self.pending_permissions.len(),
            self.running_agents.len(),
        )
    }

    /// Whether the end of call `id` has been counted since it last started,
    /// so that an end said for it now is the same end said again and counts
    /// for nothing. A consumer that keeps its own record of calls reads this
    /// before folding an end in, to treat the repeat as the fold does.
    pub fn call_ended(&self, id: &ToolCallId) -> bool {
        self.ended_tools.contains(id)
    }

    /// Whether the backend is still answering the last prompt: from the prompt
    /// until [`Event::TurnEnded`], or a fatal error ends the session under it.
    /// A turn the backend starts of itself, with no prompt, runs from the
    /// first word or call of the session's own agent after the last end.
    ///
    /// A log recorded by a backend that never reports a turn's end leaves its
    /// last turn running here; whether that turn is running *now* is a question
    /// about a live process, which a fold of a record cannot answer.
    pub fn turn_running(&self) -> bool {
        self.turn_running
    }

    /// Whether the last thing the session's record says happened in it —
    /// the operator's looks and prompts that reached no backend aside — is
    /// its process leaving it: an [`Event::SessionLeft`] that a session taken
    /// up again need not record a second time.
    pub fn left(&self) -> bool {
        self.left_last
    }

    /// Whether the turn that typed a clear may still be running: from the
    /// clear until that turn's end. Live the fold saw that turn running; read
    /// back from the clear a conversation opens on it did not, and
    /// [`Self::turn_running`] says so, but a prompt sent in either is one
    /// that waits behind it and joins it.
    pub fn clearing(&self) -> bool {
        self.clear_open
    }

    /// Whether the backend is compacting the conversation: between its word
    /// that it began and its word that it stopped, or the end of the turn it
    /// was compacting in.
    pub fn compacting(&self) -> bool {
        self.compacting
    }

    /// Every turn that has ended, oldest first. A turn still running is not
    /// in it: its figures are not final until it ends.
    pub fn turns(&self) -> &[TurnRecord] {
        &self.turns
    }

    /// How many prompts the operator sent.
    pub fn user_messages(&self) -> u64 {
        self.user_messages
    }

    /// How many replies the assistant completed. A sub-agent's messages are
    /// its own conversation with the session, not replies, and are not
    /// counted.
    pub fn assistant_messages(&self) -> u64 {
        self.assistant_messages
    }

    /// The reply currently streaming, assembled from deltas. Empty between
    /// messages.
    pub fn pending_assistant(&self) -> &str {
        &self.pending_assistant
    }

    /// The last completed reply: the session's own, never a sub-agent's.
    pub fn last_assistant(&self) -> Option<&str> {
        self.last_assistant.as_deref()
    }

    /// How many permission prompts were raised.
    pub fn permission_requests(&self) -> u64 {
        self.permission_requests
    }

    /// How many were denied.
    pub fn permissions_denied(&self) -> u64 {
        self.permissions_denied
    }

    /// Requests still waiting on the operator.
    pub fn pending_permissions(&self) -> &BTreeSet<ToolCallId> {
        &self.pending_permissions
    }

    /// The title the backend last gave the session. `None` where it has
    /// given none.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// The prompt the backend last guessed the operator might send next
    /// ([`Event::PromptSuggested`]), as it worded it. `None` where it guessed
    /// none since the last turn began, or since the conversation was cleared:
    /// a guess made before either is a guess about a conversation that has
    /// moved on.
    pub fn suggestion(&self) -> Option<&str> {
        self.suggestion.as_deref()
    }

    /// The side questions the operator asked of this conversation since it
    /// began or was last cleared, oldest first, each with what became of it
    /// ([`Event::SideAnswered`]). None of them is part of the conversation.
    pub fn asides(&self) -> &[(String, crate::event::SideAnswer)] {
        &self.asides
    }

    /// What the session is about, on one line: the last title the backend
    /// gave it, or else the first line of the operator's first message —
    /// passing over one said to have reached no backend after all
    /// ([`Event::PromptUndelivered`]).
    ///
    /// A title follows the backend, which may re-title a session; a caption
    /// taken from the first message is written once and stays, because what
    /// a session was started to do does not change when the talk moves on.
    /// `None` where there is neither — a session nobody has spoken in — or
    /// where what there is holds no words.
    pub fn caption(&self) -> Option<String> {
        let words = |text: &str| {
            let line = text.lines().find(|line| !line.trim().is_empty())?;
            Some(line.split_whitespace().collect::<Vec<_>>().join(" "))
        };
        self.title
            .as_deref()
            .and_then(words)
            .or_else(|| self.first_prompt.as_deref().and_then(words))
    }

    /// The questions the session's own agent asked the operator in its
    /// replies since the conversation began, in the order it first asked
    /// each, with whether the operator has answered each since it was last
    /// asked: the agent's own account of what it waits on.
    pub fn questions(&self) -> &[AskedQuestion] {
        &self.questions
    }

    /// How many of [`SessionState::questions`] the operator has not
    /// answered since the agent last asked them.
    pub fn open_questions(&self) -> usize {
        self.questions.iter().filter(|kept| !kept.answered).count()
    }

    /// Every decision the session's replies stated or its calls recorded with
    /// Logos, oldest first: the agent's account of what it chose, never a fact
    /// the fold checked.
    pub fn decisions(&self) -> &[DecisionRecord] {
        &self.decisions
    }

    /// The latest test run the session made. `None` where it has made none,
    /// which is not a run of no tests.
    pub fn test_run(&self) -> Option<&TestRunRecord> {
        self.test_run.as_ref()
    }

    /// Every test run the session made, by how each came out.
    pub fn test_runs(&self) -> &TestRuns {
        &self.test_runs
    }

    /// How many sub-agents were spawned.
    pub fn agents_spawned(&self) -> u64 {
        self.agents_spawned
    }

    /// Sub-agents that finished their task.
    pub fn agents_completed(&self) -> u64 {
        self.agents_completed
    }

    /// Sub-agents that failed.
    pub fn agents_failed(&self) -> u64 {
        self.agents_failed
    }

    /// Sub-agents that were killed or hit a budget.
    pub fn agents_cancelled(&self) -> u64 {
        self.agents_cancelled
    }

    /// Sub-agents that were still running when a fatal error ended the
    /// session. Kept apart from the cancelled and the failed: nobody stopped
    /// them and they did not fail, the session ended under them.
    pub fn agents_interrupted(&self) -> u64 {
        self.agents_interrupted
    }

    /// Sub-agents running now.
    pub fn running_agents(&self) -> &BTreeSet<AgentId> {
        &self.running_agents
    }

    /// The calls whose shell command is running in the background, which
    /// the backend will take up again in a turn of its own once it ends.
    pub fn background_commands(&self) -> &BTreeSet<ToolCallId> {
        &self.background_commands
    }

    /// When the backend will next start a turn of its own on a wakeup the
    /// agent scheduled, in seconds since the Unix epoch, as it reported it;
    /// `None` while none is pending, and from the moment the backend's process
    /// that held one ends.
    pub fn wakeup(&self) -> Option<u64> {
        self.wakeup
    }

    /// The most sub-agents that ran at once.
    pub fn peak_running_agents(&self) -> u64 {
        self.peak_running_agents
    }

    /// How many errors were reported.
    pub fn errors(&self) -> u64 {
        self.errors
    }

    /// How many errors were reported since the operator last sent a prompt:
    /// what they still have to read of what went wrong, since sending a
    /// prompt is what they do once they have read it, and an error an earlier
    /// turn hit says nothing about this one.
    pub fn errors_since_prompt(&self) -> u64 {
        self.errors_since_prompt
    }

    /// The commands the backend last said it runs from a prompt, in its
    /// order. Empty until it has said, which is not a backend with none.
    pub fn commands(&self) -> &[SlashCommand] {
        &self.commands
    }

    /// The MCP servers the backend last said it has configured, in its
    /// order. Empty until it has said, or where it has none.
    pub fn mcp_servers(&self) -> &[McpServer] {
        &self.mcp_servers
    }

    /// What every request of a fresh conversation carries before a word of
    /// it is said, as the backend last counted it; `None` until it has, or
    /// where it cannot say.
    pub fn base_context(&self) -> Option<&BaseContext> {
        self.base_context.as_ref()
    }

    /// The goal the operator set, while it is worked toward, and how it
    /// ended until their next prompt; see [`crate::goal`]. `None` where no
    /// goal was set, or the conversation was cleared since.
    pub fn goal(&self) -> Option<&Goal> {
        self.goal.as_ref()
    }

    /// The models the backend last said it offers, in its order. Empty until
    /// it has said, which is not a backend with none.
    pub fn models(&self) -> &[ModelOption] {
        &self.models
    }

    /// The error that ended the session, if one did: the last that ended
    /// the process it ran in, where no turn has run since.
    pub fn fatal_error(&self) -> Option<&str> {
        self.fatal_error.as_deref()
    }
}

/// How far a window moved between two reports of it, where the two are
/// reports of the same window: both give the moment it starts over, and it is
/// the same moment. A level that went down is a window that started over
/// without saying so, and is no measurement of what was spent.
fn window_share(before: Option<UsageWindow>, after: Option<UsageWindow>) -> Option<f64> {
    let (before, after) = (before?, after?);
    if before.resets_at.is_none() || before.resets_at != after.resets_at {
        return None;
    }
    let moved = after.utilization - before.utilization;
    (moved.is_finite() && moved >= 0.0).then_some(moved)
}

/// The first line of a message that has anything on it.
///
/// A model opens a turn with a sentence and then goes on; that sentence is the
/// whole of what the pane has room for, and cutting it anywhere else would put
/// half a thought beside a file.
fn first_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

/// Adds one to a counter, stopping at its largest value rather than wrapping:
/// a count that wrapped would read as a session that did almost nothing.
/// One more save of the file at `path`, which changed `added` and `removed`
/// lines, counted among `saves`.
fn saved_into(saves: &mut Vec<OperatorSave>, path: &str, added: Option<u64>, removed: Option<u64>) {
    let at = match saves.iter().position(|save| save.path == path) {
        Some(at) => at,
        None => {
            saves.push(OperatorSave {
                path: path.to_owned(),
                added: Some(0),
                removed: Some(0),
                saves: 0,
            });
            saves.len() - 1
        }
    };
    if let Some(save) = saves.get_mut(at) {
        bump(&mut save.saves);
        save.added = save
            .added
            .zip(added)
            .map(|(sum, more)| sum.saturating_add(more));
        save.removed = save
            .removed
            .zip(removed)
            .map(|(sum, more)| sum.saturating_add(more));
    }
}

fn bump(counter: &mut u64) {
    *counter = counter.saturating_add(1);
}

/// `a + b`, stopped at the largest finite value where it would overflow.
fn finite_sum(a: f64, b: f64) -> f64 {
    let sum = a + b;
    match sum.is_finite() {
        true => sum,
        false => f64::MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{AgentId, Backend, Mode, PermissionDecision, SlashCommand, UsageWindow};

    fn usage(input: u64, output: u64, cost: Option<f64>) -> Event {
        on_model("opus-5", input, output, cost)
    }

    fn on_model(model: &str, input: u64, output: u64, cost: Option<f64>) -> Event {
        Event::Usage(Usage {
            input,
            output,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: model.to_owned(),
            cost_usd: cost,
            settles_model: Some(false),
            fast: false,
        })
    }

    /// What the Claude bridge emits at a turn's end: the money for every token
    /// reported under the model so far, and whatever tokens the per-message
    /// records had not already carried.
    fn settlement(model: &str, cost: f64) -> Event {
        let Event::Usage(mut usage) = on_model(model, 0, 0, Some(cost)) else {
            unreachable!("on_model builds a usage event")
        };
        usage.settles_model = Some(true);
        Event::Usage(usage)
    }

    fn agent_said(text: &str) -> Event {
        Event::AssistantMessage {
            text: text.to_owned(),
            agent: Some(AgentId::new("toolu_agent")),
        }
    }

    /// A sub-agent whose backend reports its spend only in the next bill is
    /// money no record holds while it works: the cost is a floor from its
    /// first message or call until a bill settles, and whole again after.
    #[test]
    fn a_sub_agent_at_work_after_the_last_bill_leaves_the_cost_short_until_the_next() {
        let billed = [usage(100, 10, None), settlement("opus-5", 0.25)];
        assert!(SessionState::replay(&billed).totals().cost_fully_reported());

        let calls = Event::ToolCallStart {
            id: ToolCallId::new("toolu_read"),
            name: "Read".to_owned(),
            input: "{}".to_owned(),
            summary: None,
            agent: Some(AgentId::new("toolu_agent")),
            touches: Vec::new(),
        };
        for worked in [agent_said("reading"), calls] {
            let mut state = SessionState::replay(&billed);
            state.apply(&worked);
            let totals = state.totals();
            assert!(totals.agent_work_unbilled, "{worked:?}");
            assert!(!totals.cost_fully_reported(), "{worked:?}");
            assert_eq!(totals.records_unsettled, 0, "{worked:?}");
            assert!(!totals.settlement_unrecorded(), "{worked:?}");

            state.apply(&settlement("opus-5", 0.5));
            assert!(state.totals().cost_fully_reported(), "{worked:?}");
        }

        // The session's own agent is reported as it goes: its message is no
        // spend left out.
        let mut own = SessionState::replay(&billed);
        own.apply(&Event::AssistantMessage {
            text: "done".to_owned(),
            agent: None,
        });
        assert!(own.totals().cost_fully_reported());

        // A cost that is not a sum of money settles nothing, the agent's
        // spend included.
        let mut nonsense = SessionState::replay(&billed);
        nonsense.apply(&agent_said("reading"));
        nonsense.apply(&settlement("opus-5", f64::NAN));
        assert!(nonsense.totals().agent_work_unbilled);
    }

    /// A process that ended with records no bill of its had settled took
    /// their money with it: the process that takes the session up again
    /// bills from the running totals it restored, which never reached the
    /// fold, so its settlement covers its own records and not those.
    #[test]
    fn what_a_process_left_unbilled_stays_owed_past_the_next_process_bill() {
        for ended in [
            Event::SessionLeft,
            Event::Error {
                message: "the `claude` session ended while a turn was running".to_owned(),
                fatal: true,
            },
        ] {
            let mut state = SessionState::replay(&[
                Event::UserMessage {
                    text: "first".to_owned(),
                },
                usage(100, 10, None),
                settlement("opus-5", 0.25),
                Event::TurnEnded,
                Event::UserMessage {
                    text: "second".to_owned(),
                },
                usage(300, 30, None),
                ended.clone(),
                Event::UserMessage {
                    text: "third".to_owned(),
                },
                usage(500, 50, None),
                settlement("opus-5", 0.5),
                Event::TurnEnded,
            ]);
            let totals = state.totals();
            assert!(!totals.cost_fully_reported(), "{ended:?}");
            assert_eq!(totals.records_unsettled, 1, "{ended:?}");
            let owed = &totals.unsettled["opus-5"];
            assert_eq!(owed.records().len(), 1, "{ended:?}");
            assert_eq!(owed.total().tokens(), 330, "{ended:?}");

            // A clear starts the money over, what was left with it.
            state.apply(&Event::Cleared);
            assert!(state.totals().cost_fully_reported(), "{ended:?}");
        }
    }

    /// An agent's work no bill had reached when its process ended is in no
    /// later bill either.
    #[test]
    fn an_agents_work_a_process_left_unbilled_stays_unbilled_past_the_next_bill() {
        let state = SessionState::replay(&[
            settlement("opus-5", 0.25),
            agent_said("reading"),
            Event::SessionLeft,
            usage(500, 50, None),
            settlement("opus-5", 0.5),
        ]);
        assert!(state.totals().agent_work_unbilled);
        assert!(!state.totals().cost_fully_reported());
    }

    /// The shape `sub-agents.jsonl` recorded, stopped between turns: the
    /// first bill is $0.1151232 of Sonnet and $0.0460473 of Haiku,
    /// $0.1611705 in all; the summariser then streams two Haiku messages no
    /// bill has reached — $0.02234865 by the next bill the recording holds,
    /// $0.06839595 less $0.0460473 — and the CLI is stopped by a signal with
    /// no turn running. The CLI that carries the session on restores totals
    /// that hold that work and bills from them, so its first bill, $0.05 of
    /// Sonnet, reports the new spend alone: $0.2111705 is a floor, short by
    /// what the summariser spent.
    #[test]
    fn an_agents_work_a_process_stopped_between_turns_left_unbilled_stays_unbilled() {
        let sonnet = "claude-sonnet-5";
        let haiku = "claude-haiku-4-5-20251001";
        let mut events = vec![
            prompted("first"),
            settlement(sonnet, 0.115_123_2),
            settlement(haiku, 0.046_047_3),
            Event::TurnEnded,
            agent_said("summarising"),
            agent_said("summarised"),
            Event::AgentExit {
                id: AgentId::new("toolu_agent"),
                outcome: AgentOutcome::Cancelled,
            },
            Event::ProcessEnded,
            prompted("second"),
            settlement(sonnet, 0.05),
            Event::TurnEnded,
        ];

        let state = SessionState::replay(&events);
        let totals = state.totals();
        assert!(
            (totals.reported_cost_usd - 0.211_170_5).abs() < 1e-9,
            "{}",
            totals.reported_cost_usd
        );
        assert!(totals.agent_work_unbilled);
        assert!(!totals.cost_fully_reported());

        // Not an end of the session: no fatal error, no turn cut, and the
        // next prompt opened a turn of its own that ended.
        assert!(state.fatal_error().is_none());
        assert_eq!(state.turns().len(), 2);
        assert!(!state.turn_running());

        // Without word of the process's end, the same bills read whole.
        events.retain(|event| *event != Event::ProcessEnded);
        assert!(SessionState::replay(&events).totals().cost_fully_reported());
    }

    /// A guess at the next prompt is a request the CLI bills only in the
    /// next turn's bill, owed for meanwhile as a record of no tokens. The
    /// process stopped before that bill took it with it: the next process's
    /// bill covers its own spend, and the guess stays owed for good.
    #[test]
    fn a_guess_owed_for_when_its_process_stopped_between_turns_stays_owed() {
        let state = SessionState::replay(&[
            prompted("first"),
            usage(100, 10, None),
            settlement("opus-5", 0.25),
            Event::TurnEnded,
            usage(0, 0, None),
            Event::ProcessEnded,
            prompted("second"),
            usage(300, 30, None),
            settlement("opus-5", 0.5),
            Event::TurnEnded,
            prompted("third"),
            settlement("opus-5", 0.75),
            Event::TurnEnded,
        ]);
        let totals = state.totals();
        assert!(!totals.cost_fully_reported());
        assert_eq!(totals.records_unsettled, 1);
        let owed = &totals.unsettled["opus-5"];
        assert!(owed.unmeasured(), "{owed:?}");
        assert_eq!(owed.total().tokens(), 0);

        // A clear starts the money over, what was left with it.
        let mut cleared = state.clone();
        cleared.apply(&Event::Cleared);
        assert!(cleared.totals().cost_fully_reported());
    }

    /// A clear starts the money over, and with it what an agent left
    /// unbilled; the metered part is short only where the work was metered.
    #[test]
    fn an_agents_unbilled_work_starts_over_at_a_clear_and_follows_the_billing() {
        let mut state = SessionState::replay(&[
            Event::Billing {
                billing: Billing::Metered,
            },
            settlement("opus-5", 0.25),
            agent_said("reading"),
        ]);
        assert!(state.metered_totals().agent_work_unbilled);
        state.apply(&Event::Cleared);
        assert!(!state.totals().agent_work_unbilled);
        assert!(state.totals().cost_fully_reported());

        let plan = SessionState::replay(&[
            Event::Billing {
                billing: Billing::Plan,
            },
            agent_said("reading"),
        ]);
        assert!(plan.totals().agent_work_unbilled);
        assert!(!plan.metered_totals().agent_work_unbilled);
    }

    #[test]
    fn a_cost_that_is_not_a_sum_of_money_is_taken_as_not_reported() {
        for nonsense in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.5] {
            let state = SessionState::replay(&[
                usage(100, 10, Some(0.25)),
                usage(200, 20, Some(nonsense)),
                settlement("opus-5", nonsense),
            ]);

            let totals = state.totals();
            assert!(
                (totals.reported_cost_usd - 0.25).abs() < f64::EPSILON,
                "{nonsense}: {}",
                totals.reported_cost_usd
            );
            assert_eq!(totals.records_unsettled, 2, "{nonsense}");
            assert!(!totals.cost_fully_reported(), "{nonsense}");
            assert!(
                totals
                    .reported_cost_by_model
                    .values()
                    .all(|cost| (cost - 0.25).abs() < f64::EPSILON),
                "{nonsense}"
            );
        }
    }

    #[test]
    fn a_settlement_prices_the_records_it_covers() {
        // The CLI reports tokens per message and money once per turn, in a
        // record that prices every token reported under the model so far. The
        // message records are not unpriced once it lands; they are paid for.
        let state = SessionState::replay(&[
            usage(100, 10, None),
            usage(200, 20, None),
            settlement("opus-5", 0.75),
        ]);

        let totals = state.totals();
        assert_eq!(totals.records_unsettled, 0);
        assert!(totals.cost_fully_reported());
        assert!((totals.reported_cost_usd - 0.75).abs() < f64::EPSILON);
    }

    /// A record that reported a cost before the bridge said what it settles:
    /// what every stored record of a session recorded before then is.
    fn unsaid(model: &str, cost: f64) -> Event {
        let Event::Usage(mut usage) = on_model(model, 0, 0, Some(cost)) else {
            unreachable!("on_model builds a usage event")
        };
        usage.settles_model = None;
        Event::Usage(usage)
    }

    #[test]
    fn a_floor_left_by_records_that_never_said_what_they_settle_is_marked_so() {
        let state = SessionState::replay(&[usage(100, 10, None), unsaid("opus-5", 0.75)]);

        let totals = state.totals();
        assert_eq!(totals.records_unsettled, 1);
        assert!(totals.settlement_unrecorded());
    }

    #[test]
    fn a_floor_under_records_that_said_they_settle_nothing_is_not_marked() {
        let state = SessionState::replay(&[usage(100, 10, None), usage(0, 0, Some(0.75))]);

        let totals = state.totals();
        assert_eq!(totals.records_unsettled, 1);
        assert!(!totals.settlement_unrecorded());
    }

    #[test]
    fn a_whole_bill_is_not_marked_however_old_its_records_are() {
        let state = SessionState::replay(&[unsaid("opus-5", 0.75)]);

        assert!(state.totals().cost_fully_reported());
        assert!(!state.totals().settlement_unrecorded());
    }

    #[test]
    fn a_settlement_leaves_another_models_records_unsettled() {
        let state = SessionState::replay(&[
            on_model("opus-5", 100, 10, None),
            on_model("haiku-4-5", 300, 30, None),
            settlement("opus-5", 0.75),
        ]);

        let totals = state.totals();
        assert_eq!(totals.records_unsettled, 1);
        assert!(!totals.cost_fully_reported());
        let owed = totals
            .unsettled
            .get("haiku-4-5")
            .expect("haiku is owed for")
            .total();
        assert_eq!((owed.input, owed.output), (300, 30));
        assert!(!totals.unsettled.contains_key("opus-5"));
    }

    /// Two models each settled by their own record leave nothing owed,
    /// whichever settles first, and each keeps its own bill.
    #[test]
    fn two_models_settle_in_either_order() {
        for (first, second) in [("opus-5", "haiku-4-5"), ("haiku-4-5", "opus-5")] {
            let owing = [
                on_model("opus-5", 100, 10, None),
                on_model("haiku-4-5", 300, 30, None),
                on_model("opus-5", 200, 20, None),
            ];
            let halfway = SessionState::replay(owing.iter().chain([&settlement(first, 0.5)]));
            let owed: Vec<&String> = halfway.totals().unsettled.keys().collect();
            assert_eq!(owed, [second], "{first} settled first");
            let expected = if second == "opus-5" { 2 } else { 1 };
            assert_eq!(
                halfway.totals().records_unsettled,
                expected,
                "{first} first"
            );

            let settled = SessionState::replay(
                owing
                    .iter()
                    .chain([&settlement(first, 0.5), &settlement(second, 0.25)]),
            );
            let totals = settled.totals();
            assert_eq!(totals.records_unsettled, 0, "{first} first");
            assert!(totals.unsettled.is_empty(), "{first} first");
            assert!((totals.reported_cost_by_model[first] - 0.5).abs() < 1e-9);
            assert!((totals.reported_cost_by_model[second] - 0.25).abs() < 1e-9);
        }
    }

    /// A settlement for a model nothing is owed for takes nothing off what
    /// another model owes: the count of records owed for never goes below
    /// the records that are.
    #[test]
    fn a_settlement_with_nothing_owed_leaves_what_is_owed_alone() {
        let state = SessionState::replay(&[
            on_model("haiku-4-5", 300, 30, None),
            on_model("haiku-4-5", 300, 30, None),
            settlement("opus-5", 0.75),
            settlement("opus-5", 0.75),
        ]);

        let totals = state.totals();
        assert_eq!(totals.records_unsettled, 2);
        assert_eq!(totals.unsettled["haiku-4-5"].records().len(), 2);
        assert!((totals.reported_cost_usd - 1.5).abs() < 1e-9);
    }

    #[test]
    fn tokens_reported_after_a_settlement_are_unsettled_again() {
        let state = SessionState::replay(&[
            usage(100, 10, None),
            settlement("opus-5", 0.75),
            usage(200, 20, None),
        ]);

        let totals = state.totals();
        assert_eq!(totals.records_unsettled, 1);
        assert!(!totals.cost_fully_reported());
        let owed = totals
            .unsettled
            .get("opus-5")
            .expect("the new turn is owed for")
            .total();
        assert_eq!((owed.input, owed.output), (200, 20));
    }

    #[test]
    fn each_record_owed_for_is_kept_as_it_was_reported_and_summed() {
        // A long-context rate is decided per request, so a consumer pricing
        // what is owed needs each request's own prompt, not only their sum.
        let state = SessionState::replay(&[
            usage(100, 10, None),
            usage(200, 20, None),
            on_model("haiku-4-5", 300, 30, None),
        ]);

        let owed = &state.totals().unsettled["opus-5"];
        let each: Vec<_> = owed
            .records()
            .iter()
            .map(|record| (record.input, record.output))
            .collect();
        assert_eq!(each, [(100, 10), (200, 20)]);
        assert_eq!((owed.total().input, owed.total().output), (300, 30));
        assert_eq!(owed.total().model, "opus-5");
    }

    /// A record of no tokens owed for stands for money no count measured,
    /// and one with tokens does not.
    #[test]
    fn what_is_owed_is_unmeasured_once_a_record_of_no_tokens_is_among_it() {
        let measured = SessionState::replay(&[usage(100, 10, None)]);
        assert!(!measured.totals().unsettled["opus-5"].unmeasured());

        let short = SessionState::replay(&[usage(100, 10, None), usage(0, 0, None)]);
        assert!(short.totals().unsettled["opus-5"].unmeasured());
    }

    /// What each model was billed is kept apart, so that a pane can price a
    /// model's row without dividing the session's bill by a share of tokens —
    /// two models bill at different rates, and a split by tokens would
    /// invent both figures.
    #[test]
    fn reported_cost_is_kept_per_model() {
        let state = SessionState::replay(&[
            on_model("opus-5", 100, 10, Some(0.50)),
            on_model("haiku-4-5", 300, 30, None),
            settlement("opus-5", 0.25),
        ]);

        let totals = state.totals();
        let opus = totals.reported_cost_by_model.get("opus-5").copied();
        assert!(
            opus.is_some_and(|cost| (cost - 0.75).abs() < 1e-9),
            "{opus:?}"
        );
        // A model nothing billed has no figure at all, not a zero.
        assert_eq!(totals.reported_cost_by_model.get("haiku-4-5"), None);
    }

    #[test]
    fn nothing_says_how_a_session_is_billed_until_a_backend_does() {
        let mut state = SessionState::new();
        assert_eq!(state.billing(), None, "a billing mode was guessed");

        state.apply(&Event::Billing {
            billing: Billing::Plan,
        });
        state.apply(&Event::Billing {
            billing: Billing::Metered,
        });
        assert_eq!(state.billing(), Some(Billing::Metered));
    }

    #[test]
    fn what_a_session_billed_both_ways_spent_by_use_is_kept_apart() {
        for [first, then] in [
            [Billing::Plan, Billing::Metered],
            [Billing::Metered, Billing::Plan],
        ] {
            let mut events = vec![Event::Billing { billing: first }];
            events.extend([usage(100, 10, None), settlement("opus-5", 0.25)]);
            events.push(Event::Billing { billing: then });
            events.extend([usage(200, 20, None), settlement("opus-5", 0.5)]);
            let state = SessionState::replay(&events);

            let metered = state.metered_totals();
            let (tokens, cost) = match first {
                Billing::Metered => (110, 0.25),
                Billing::Plan => (220, 0.5),
            };
            assert_eq!(metered.tokens(), tokens, "{first:?} then {then:?}");
            assert_eq!(metered.records, 2, "{first:?} then {then:?}");
            assert!(metered.cost_fully_reported(), "{first:?} then {then:?}");
            assert!(
                (metered.reported_cost_usd - cost).abs() < 1e-9,
                "{first:?} then {then:?}: {}",
                metered.reported_cost_usd
            );
            assert_eq!(state.totals().tokens(), 330, "{first:?} then {then:?}");
        }
    }

    /// A billing said before the backend spoke — the profile's, at spawn — and
    /// put right before anything was spent is not a second way the session
    /// was billed: nothing was billed the first way.
    #[test]
    fn a_billing_put_right_before_anything_was_spent_is_the_only_one() {
        let events = [
            Event::Billing {
                billing: Billing::Plan,
            },
            Event::Billing {
                billing: Billing::Metered,
            },
            usage(100, 10, None),
            settlement("opus-5", 0.25),
        ];
        let state = SessionState::replay(&events);

        assert_eq!(state.billing(), Some(Billing::Metered));
        assert!(!state.billing_changed(), "nothing was spent on the plan");

        let mut then_plan = events.to_vec();
        then_plan.push(Event::Billing {
            billing: Billing::Plan,
        });
        assert!(
            SessionState::replay(&then_plan).billing_changed(),
            "what was spent by use was billed one way, and the rest another"
        );
    }

    #[test]
    fn a_session_never_billed_by_use_spent_nothing_by_use() {
        for billing in [None, Some(Billing::Plan)] {
            let mut events: Vec<Event> = billing
                .map(|billing| Event::Billing { billing })
                .into_iter()
                .collect();
            events.extend([usage(100, 10, None), settlement("opus-5", 0.25)]);
            let state = SessionState::replay(&events);

            assert_eq!(state.metered_totals(), &Totals::default(), "{billing:?}");
        }
    }

    fn billed(billing: Billing) -> Event {
        Event::Billing { billing }
    }

    fn prompted(text: &str) -> Event {
        Event::UserMessage {
            text: text.to_owned(),
        }
    }

    /// A session last billed by use and taken up again on a plan login: the
    /// Claude bridge learns the plan only from the turn's result, after the
    /// turn's own records, which were spent on the plan all the same.
    #[test]
    fn what_a_resumed_process_spends_before_it_says_it_is_on_a_plan_is_not_metered() {
        let state = SessionState::replay(&[
            billed(Billing::Metered),
            prompted("a"),
            usage(1_000, 0, None),
            settlement("opus-5", 0.05),
            Event::TurnEnded,
            Event::SessionLeft,
            prompted("b"),
            usage(200_000, 0, None),
            billed(Billing::Plan),
            settlement("opus-5", 1.0),
            Event::TurnEnded,
        ]);

        let metered = state.metered_totals();
        assert_eq!(metered.input, 1_000);
        assert_eq!(metered.records, 2);
        assert_eq!(metered.records_unsettled, 0);
        assert!(metered.cost_fully_reported());
        assert_eq!(metered.reported_cost_usd, 0.05);
        assert_eq!(state.totals().input, 201_000);
        assert_eq!(state.billing(), Some(Billing::Plan));
        assert!(state.billing_changed());
    }

    /// A process whose billing by use is learned only at its first turn's
    /// end — a cloud provider behind a login that names no key — spent that
    /// turn by use from its first record.
    #[test]
    fn a_first_turn_learned_to_be_metered_only_at_its_end_is_metered_whole() {
        let state = SessionState::replay(&[
            prompted("a"),
            usage(1_000, 10, None),
            billed(Billing::Metered),
            settlement("opus-5", 0.25),
            Event::TurnEnded,
        ]);

        let metered = state.metered_totals();
        assert_eq!(metered.tokens(), 1_010);
        assert_eq!(metered.records, 2);
        assert!(metered.cost_fully_reported());
        assert_eq!(metered.reported_cost_usd, 0.25);
        assert!(!state.billing_changed(), "nothing was spent any other way");
    }

    /// A key the new process starts on is said at its start, so what it
    /// spends is money from its first record, and the plan's part before it
    /// stays out.
    #[test]
    fn a_process_resumed_on_a_key_bills_its_records_by_use_from_its_start() {
        let state = SessionState::replay(&[
            prompted("a"),
            usage(1_000, 0, None),
            billed(Billing::Plan),
            settlement("opus-5", 0.05),
            Event::TurnEnded,
            Event::SessionLeft,
            billed(Billing::Metered),
            prompted("b"),
            usage(300, 0, None),
            settlement("opus-5", 0.5),
            Event::TurnEnded,
        ]);

        let metered = state.metered_totals();
        assert_eq!(metered.input, 300);
        assert_eq!(metered.records, 2);
        assert!(metered.cost_fully_reported());
        assert_eq!(metered.reported_cost_usd, 0.5);
        assert!(state.billing_changed());
    }

    /// A process that ends a turn without a word of how it is billed is taken
    /// to be billed as the session last was, which is the one thing known.
    #[test]
    fn a_process_that_never_says_how_it_is_billed_is_billed_as_the_session_last_was() {
        let mut state = SessionState::replay(&[
            billed(Billing::Metered),
            prompted("a"),
            usage(1_000, 0, None),
            settlement("opus-5", 0.05),
            Event::TurnEnded,
            Event::SessionLeft,
            prompted("b"),
            usage(300, 0, None),
        ]);
        assert_eq!(
            state.metered_totals().input,
            1_000,
            "the new process has not said yet"
        );

        state.apply(&settlement("opus-5", 0.5));
        state.apply(&Event::TurnEnded);
        let metered = state.metered_totals();
        assert_eq!(metered.input, 1_300);
        assert_eq!(metered.records, 4);
        assert!(metered.cost_fully_reported());
        assert!((metered.reported_cost_usd - 0.55).abs() < 1e-9);
        assert!(!state.billing_changed());

        // Taken as said for that process: its next records are billed as
        // they arrive.
        state.apply(&prompted("c"));
        state.apply(&usage(40, 0, None));
        assert_eq!(state.metered_totals().input, 1_340);
    }

    /// A process that leaves before a turn of its ends, or before it says
    /// how it is billed, spent what it spent the way the session last was
    /// billed: no later process says it for it.
    #[test]
    fn a_process_that_leaves_without_saying_is_billed_as_the_session_last_was() {
        for ended in [
            Event::SessionLeft,
            Event::Error {
                message: "the `claude` session ended while a turn was running".to_owned(),
                fatal: true,
            },
        ] {
            let state = SessionState::replay(&[
                billed(Billing::Metered),
                Event::SessionLeft,
                usage(70, 0, None),
                ended.clone(),
                billed(Billing::Plan),
                usage(5_000, 0, None),
            ]);
            assert_eq!(state.metered_totals().input, 70, "{ended:?}");
            assert_eq!(state.metered_totals().records_unsettled, 1, "{ended:?}");
        }
    }

    /// A clear starts the money over, and what a process had spent before
    /// it said how it is billed goes with it.
    #[test]
    fn a_clear_drops_what_waited_on_the_process_saying_how_it_is_billed() {
        let state = SessionState::replay(&[
            billed(Billing::Metered),
            Event::SessionLeft,
            prompted("a"),
            usage(1_000, 0, None),
            Event::Cleared,
            billed(Billing::Metered),
            prompted("b"),
            usage(200, 0, None),
            settlement("opus-5", 0.1),
            Event::TurnEnded,
        ]);

        let metered = state.metered_totals();
        assert_eq!(metered.input, 200);
        assert_eq!(metered.records, 2);
        assert!(metered.cost_fully_reported());
    }

    /// A sub-agent's work is money the same way its process's records are:
    /// work done before a resumed process says it is on a plan leaves the
    /// metered part whole.
    #[test]
    fn an_agents_work_before_its_process_says_it_is_on_a_plan_leaves_the_metered_part_whole() {
        let state = SessionState::replay(&[
            billed(Billing::Metered),
            prompted("a"),
            usage(1_000, 0, None),
            settlement("opus-5", 0.05),
            Event::TurnEnded,
            Event::SessionLeft,
            prompted("b"),
            agent_said("reading"),
            billed(Billing::Plan),
        ]);
        assert!(state.totals().agent_work_unbilled);
        assert!(!state.metered_totals().agent_work_unbilled);
        assert!(state.metered_totals().cost_fully_reported());

        // And where it is learned to be by use, the metered part is short
        // until the next bill.
        let metered = SessionState::replay(&[
            prompted("a"),
            agent_said("reading"),
            billed(Billing::Metered),
        ]);
        assert!(metered.metered_totals().agent_work_unbilled);
    }

    /// Who spent the session's tokens is a different question from what is
    /// still owed for: a model whose cost has landed has not stopped having
    /// spent them. `unsettled` empties as money arrives, so it cannot answer
    /// the first question and the fold keeps a cumulative map beside it.
    #[test]
    fn tokens_are_kept_per_model_whether_or_not_the_cost_has_settled() {
        let state = SessionState::replay(&[
            on_model("opus-5", 100, 10, None),
            on_model("haiku-4-5", 300, 30, None),
            settlement("opus-5", 0.75),
        ]);

        let totals = state.totals();
        assert_eq!(totals.tokens_by_model.get("opus-5"), Some(&110));
        assert_eq!(totals.tokens_by_model.get("haiku-4-5"), Some(&330));
        // The settled model is gone from what is owed for and still counted
        // among what was spent.
        assert!(!totals.unsettled.contains_key("opus-5"));
    }

    /// Every token the session counts belongs to exactly one model, so the map
    /// adds up to the whole of [`Totals::tokens`]. The per-model rows in the
    /// shell are shares of that total; a map that did not sum to it would draw
    /// shares that do not either.
    #[test]
    fn the_per_model_tokens_sum_to_the_sessions_own_total() {
        let state = SessionState::replay(&[
            Event::Usage(Usage {
                input: 2_000,
                output: 300,
                cache_read: 18_000,
                cache_write: 900,
                cache_write_1h: Some(400),
                reasoning: 120,
                model: "opus-5".to_owned(),
                cost_usd: Some(0.04),
                settles_model: Some(false),
                fast: false,
            }),
            on_model("haiku-4-5", 300, 30, None),
        ]);

        let totals = state.totals();
        // 2,000 + 300 + 18,000 + 900 + 120 for opus; the hour is a share of
        // the writes, not more of them.
        assert_eq!(totals.tokens_by_model.get("opus-5"), Some(&21_320));
        assert_eq!(
            totals.tokens_by_model.values().sum::<u64>(),
            totals.tokens()
        );
    }

    #[test]
    fn a_models_tokens_add_up_over_every_record_of_it() {
        let state = SessionState::replay(&[
            on_model("opus-5", 100, 10, None),
            on_model("haiku-4-5", 300, 30, None),
            on_model("opus-5", 200, 20, None),
            on_model("haiku-4-5", 3, 0, None),
        ]);

        let totals = state.totals();
        assert_eq!(totals.tokens_by_model.get("opus-5"), Some(&330));
        assert_eq!(totals.tokens_by_model.get("haiku-4-5"), Some(&333));
        assert_eq!(
            totals.tokens_by_model.values().sum::<u64>(),
            totals.tokens()
        );
    }

    #[test]
    fn totals_sum_reported_cost_and_count_what_was_not_reported() {
        let state = SessionState::replay(&[
            usage(100, 10, Some(0.25)),
            usage(200, 20, None),
            usage(300, 30, Some(0.50)),
        ]);

        let totals = state.totals();
        assert_eq!(totals.input, 600);
        assert_eq!(totals.output, 60);
        assert_eq!(totals.tokens(), 660);
        assert_eq!(totals.records, 3);
        // A record that prices itself settles nothing else, so the one that
        // reported no cost is still owed for.
        assert_eq!(totals.records_unsettled, 1);
        assert!((totals.reported_cost_usd - 0.75).abs() < f64::EPSILON);
        assert!(!totals.cost_fully_reported());
    }

    /// A record of no tokens and no cost is how a backend owes for a request
    /// only its next bill states — a title, a guess at the next prompt — and
    /// measures nothing; a record that carries a token or a cost measures
    /// something, even a cost of nothing.
    #[test]
    fn a_model_whose_records_carried_no_token_spent_nothing_to_list() {
        let state = SessionState::replay(&[
            on_model("haiku-4-5", 0, 0, None),
            usage(1_000, 50, None),
            on_model("sonnet-5", 0, 0, Some(0.0)),
        ]);
        assert_eq!(
            state.totals().models_spent().collect::<Vec<_>>(),
            [("opus-5", 1_050)]
        );
    }

    #[test]
    fn only_a_record_carrying_tokens_or_a_cost_measures_anything() {
        let owed = usage(0, 0, None);
        assert!(!SessionState::replay(&[]).totals().measured());
        assert!(!SessionState::replay([&owed]).totals().measured());
        assert!(
            SessionState::replay([&owed, &usage(1, 0, None)])
                .totals()
                .measured()
        );
        assert!(
            SessionState::replay([&owed, &usage(0, 0, Some(0.0))])
                .totals()
                .measured()
        );
    }

    /// A cache write bought for an hour costs twice the input rate where five
    /// minutes costs 1.25×, so the share is what a session is priced from. The
    /// fold has to carry it: a total that drops it prices every write at the
    /// cheaper rate and reports a bill nobody was sent.
    #[test]
    fn one_hour_cache_writes_are_summed_as_a_share_of_the_writes_not_beside_them() {
        let write = |cache_write, cache_write_1h| {
            Event::Usage(Usage {
                input: 0,
                output: 0,
                cache_read: 0,
                cache_write,
                cache_write_1h,
                reasoning: 0,
                model: "opus-5".to_owned(),
                cost_usd: None,
                settles_model: Some(false),
                fast: false,
            })
        };
        let state = SessionState::replay(&[
            write(100, Some(100)),
            write(50, Some(0)),
            write(10, Some(4)),
            write(30, None),
        ]);

        let totals = state.totals();
        assert_eq!(totals.cache_write, 190);
        assert_eq!(totals.cache_write_1h, 104);
        assert_eq!(
            totals.cache_write_unsplit, 30,
            "the writes no record split are neither lifetime"
        );
        assert_eq!(
            totals.tokens(),
            190,
            "the one-hour writes are already in the write total"
        );
    }

    #[test]
    fn deltas_assemble_and_a_complete_message_replaces_them() {
        let mut state = SessionState::new();
        state.apply(&Event::AssistantDelta {
            text: "Reading ".to_owned(),
        });
        state.apply(&Event::AssistantDelta {
            text: "fetch.ts".to_owned(),
        });
        assert_eq!(state.pending_assistant(), "Reading fetch.ts");

        state.apply(&Event::AssistantMessage {
            text: "Reading fetch.ts and its callers.".to_owned(),
            agent: None,
        });
        assert_eq!(state.pending_assistant(), "");
        assert_eq!(
            state.last_assistant(),
            Some("Reading fetch.ts and its callers.")
        );
        assert_eq!(state.assistant_messages(), 1);
    }

    #[test]
    fn a_decision_a_reply_states_is_kept_with_the_agent_that_stated_it() {
        let mut state = SessionState::new();
        state.apply(&Event::AssistantMessage {
            text: "Done.\nDECISION: left the exporter alone; out of scope.".to_owned(),
            agent: None,
        });
        state.apply(&Event::AssistantMessage {
            text: "DECISION: read only the parser".to_owned(),
            agent: Some("a1".into()),
        });
        state.apply(&Event::AssistantDelta {
            text: "DECISION: still streaming".to_owned(),
        });

        let kept: Vec<_> = state
            .decisions()
            .iter()
            .map(|d| (d.summary.as_str(), d.agent.as_ref().map(AgentId::as_str)))
            .collect();
        assert_eq!(
            kept,
            [
                ("left the exporter alone; out of scope.", None),
                ("read only the parser", Some("a1")),
            ]
        );
    }

    #[test]
    fn a_decision_a_call_recorded_is_kept_beside_the_stated_ones_with_its_agent() {
        let mut state = SessionState::new();
        state.apply(&Event::AssistantMessage {
            text: "DECISION: read only the parser".to_owned(),
            agent: None,
        });
        state.apply(&start("t1", "mcp__memory__decide", Some("a1")));
        let ok = |id: &str, name: &str, decided: Option<&str>| Event::ToolCallEnd {
            id: id.into(),
            name: name.to_owned(),
            input: String::new(),
            output: String::new(),
            bytes: 2,
            outcome: ToolOutcome::Ok,
            summary: None,
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: decided.map(str::to_owned),
            images: Vec::new(),
        };
        let recorded = ok("t1", "mcp__memory__decide", Some("Keep the reader apart."));
        state.apply(&recorded);
        state.apply(&recorded);
        state.apply(&start("t2", "Read", None));
        state.apply(&ok("t2", "Read", None));

        let kept: Vec<_> = state
            .decisions()
            .iter()
            .map(|d| (d.summary.as_str(), d.agent.as_ref().map(AgentId::as_str)))
            .collect();
        assert_eq!(
            kept,
            [
                ("read only the parser", None),
                ("Keep the reader apart.", Some("a1")),
            ]
        );
    }

    #[test]
    fn a_clear_starts_the_decisions_over_and_a_compaction_does_not() {
        let mut state = SessionState::new();
        let said = |text: &str| Event::AssistantMessage {
            text: text.to_owned(),
            agent: None,
        };
        state.apply(&said("DECISION: before"));
        state.apply(&Event::CompactionStarted);
        state.apply(&Event::CompactionEnded);
        assert_eq!(state.decisions().len(), 1, "a compaction keeps them");

        state.apply(&Event::Cleared);
        assert!(
            state.decisions().is_empty(),
            "a clear is a new conversation"
        );
        state.apply(&said("DECISION: after"));
        assert_eq!(state.decisions()[0].summary, "after");
    }

    fn replied(text: &str) -> Event {
        Event::AssistantMessage {
            text: text.to_owned(),
            agent: None,
        }
    }

    fn questions_of(state: &SessionState) -> Vec<(&str, bool)> {
        state
            .questions()
            .iter()
            .map(|kept| (kept.text.as_str(), kept.answered))
            .collect()
    }

    #[test]
    fn a_question_asked_in_a_reply_stays_open_until_a_prompt_answers_it() {
        let mut state = SessionState::new();
        state.apply(&said("tidy the exporter"));
        state.apply(&replied(
            "QUESTION: keep the old flag?\nQUESTION: option A, B or C?\nStarting on the rest.",
        ));
        state.apply(&replied("Still waiting on your answers."));
        state.apply(&Event::TurnEnded);
        assert_eq!(
            questions_of(&state),
            [("keep the old flag?", false), ("option A, B or C?", false)]
        );
        assert_eq!(state.open_questions(), 2);

        state.apply(&said("and the README too"));
        assert_eq!(state.open_questions(), 2, "a prompt in any other form");

        state.apply(&said(&question::answer("option A, B or C?", "C")));
        assert_eq!(
            questions_of(&state),
            [("keep the old flag?", false), ("option A, B or C?", true)]
        );
        assert_eq!(state.open_questions(), 1);
    }

    #[test]
    fn a_question_asked_again_is_open_again_where_it_was() {
        let mut state = SessionState::new();
        state.apply(&replied("QUESTION: which port?\nQUESTION: ship today?"));
        state.apply(&said(&question::answer("which port?", "8080")));
        state.apply(&replied("QUESTION: which port?"));

        assert_eq!(
            questions_of(&state),
            [("which port?", false), ("ship today?", false)]
        );
    }

    #[test]
    fn a_sub_agents_question_is_not_the_operators_to_answer() {
        let mut state = SessionState::new();
        state.apply(&Event::AssistantMessage {
            text: "QUESTION: which file?".to_owned(),
            agent: Some(AgentId::from("toolu_1")),
        });

        assert!(state.questions().is_empty());
    }

    #[test]
    fn an_answer_that_reached_no_backend_leaves_its_question_open() {
        let mut state = SessionState::new();
        state.apply(&replied("QUESTION: which port?"));
        state.apply(&Event::TurnEnded);
        let answer = question::answer("which port?", "8080");
        state.apply(&said(&answer));
        state.apply(&said("and keep it quick"));
        assert_eq!(state.open_questions(), 0);

        state.apply(&Event::PromptUndelivered {
            text: answer,
            why: "the backend restarted".to_owned(),
        });

        assert_eq!(questions_of(&state), [("which port?", false)]);
    }

    #[test]
    fn a_clear_starts_the_questions_over() {
        let mut state = SessionState::new();
        state.apply(&replied("QUESTION: before?"));
        state.apply(&Event::Cleared);
        assert!(state.questions().is_empty());
        state.apply(&replied("QUESTION: after?"));

        assert_eq!(questions_of(&state), [("after?", false)]);
    }

    #[test]
    fn questions_past_the_most_kept_let_the_oldest_go() {
        let mut state = SessionState::new();
        for n in 0..=MOST_QUESTIONS {
            state.apply(&replied(&format!("QUESTION: number {n}?")));
        }

        assert_eq!(state.questions().len(), MOST_QUESTIONS);
        assert_eq!(state.questions()[0].text, "number 1?");
    }

    #[test]
    fn a_turn_runs_from_the_prompt_until_the_backend_says_it_ended() {
        let mut state = SessionState::new();
        assert!(!state.turn_running());

        state.apply(&Event::UserMessage {
            text: "fix the test".to_owned(),
        });
        assert!(state.turn_running());
        state.apply(&Event::AssistantMessage {
            text: "Reading it first.".to_owned(),
            agent: None,
        });
        assert!(state.turn_running(), "a reply mid-turn is not its end");

        state.apply(&Event::TurnEnded);
        assert!(!state.turn_running());
    }

    #[test]
    fn commands_handed_to_the_agent_open_a_turn_and_are_no_prompt_of_the_operators() {
        let mut state = SessionState::new();
        state.apply(&Event::CommandsHanded {
            commands: vec!["cargo test".to_owned()],
            text: "I ran cargo test".to_owned(),
        });
        assert!(state.turn_running());
        assert_eq!(state.user_messages(), 0);
        assert_eq!(state.caption(), None, "the session is not named by it");

        state.apply(&Event::AssistantMessage {
            text: "Two tests fail; fixing them.".to_owned(),
            agent: None,
        });
        state.apply(&Event::TurnEnded);
        assert!(!state.turn_running());
        assert_eq!(state.turns().len(), 1, "the turn it opened is counted");
    }

    #[test]
    fn a_fatal_error_ends_the_turn_and_a_recoverable_one_does_not() {
        let mut state = SessionState::new();
        state.apply(&Event::UserMessage {
            text: "go".to_owned(),
        });
        state.apply(&Event::Error {
            message: "retrying".to_owned(),
            fatal: false,
        });
        assert!(state.turn_running());
        state.apply(&Event::Error {
            message: "the CLI exited".to_owned(),
            fatal: true,
        });
        assert!(!state.turn_running());
    }

    #[test]
    fn tool_calls_pair_up_and_the_unpaired_ones_are_visible() {
        let mut state = SessionState::new();
        state.apply(&Event::ToolCallStart {
            id: "t1".into(),
            name: "Read".to_owned(),
            input: "fetch.ts".to_owned(),
            summary: None,
            agent: None,
            touches: Vec::new(),
        });
        assert_eq!(state.in_flight_tools().len(), 1);

        state.apply(&Event::ToolCallEnd {
            id: "t1".into(),
            name: "Read".to_owned(),
            input: "fetch.ts".to_owned(),
            output: "212 lines".to_owned(),
            bytes: 4_096,
            outcome: ToolOutcome::Ok,
            summary: None,
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        });
        state.apply(&Event::ToolCallEnd {
            id: "t9".into(),
            name: "Bash".to_owned(),
            input: "npm test".to_owned(),
            output: "1 failing".to_owned(),
            bytes: 128,
            outcome: ToolOutcome::Failed,
            summary: None,
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        });

        let tools = state.tools();
        assert!(state.in_flight_tools().is_empty());
        assert_eq!(tools.started, 1);
        assert_eq!(tools.finished, 2);
        assert_eq!(tools.failed, 1);
        assert_eq!(tools.unmatched_ends, 1);
        assert_eq!(tools.output_bytes, 4_224);
        assert_eq!(tools.by_name["Read"], 1);
        assert_eq!(tools.by_name["Bash"], 1);
        // The failure belongs to the tool that failed, and the tool that did
        // not fail has no entry at all.
        assert_eq!(tools.failed_by_name["Bash"], 1);
        assert_eq!(tools.failed_by_name.get("Read"), None);
    }

    #[test]
    fn denied_permissions_are_counted_and_stop_pending() {
        let mut state = SessionState::new();
        state.apply(&Event::PermissionRequest {
            id: "t1".into(),
            tool: "Bash".to_owned(),
            input: r#"{"command":"rm -rf build"}"#.to_owned(),
            target: Some("rm -rf build".to_owned()),
            proposal: None,
            reason: None,
            agent: None,
            no_standing_answer: false,
        });
        assert_eq!(state.pending_permissions().len(), 1);

        state.apply(&Event::PermissionResponse {
            id: "t1".into(),
            decision: PermissionDecision::Deny,
            message: None,
            answers: Vec::new(),
        });
        assert!(state.pending_permissions().is_empty());
        assert_eq!(state.permission_requests(), 1);
        assert_eq!(state.permissions_denied(), 1);
    }

    fn asked(id: &str) -> Event {
        Event::PermissionRequest {
            id: id.into(),
            tool: "Bash".to_owned(),
            input: r#"{"command":"ls"}"#.to_owned(),
            target: Some("ls".to_owned()),
            proposal: None,
            reason: None,
            agent: None,
            no_standing_answer: false,
        }
    }

    #[test]
    fn a_prompt_left_open_when_the_turn_ends_waits_on_nobody() {
        let state = SessionState::replay(&[
            Event::UserMessage {
                text: "go".to_owned(),
            },
            asked("a"),
            Event::TurnEnded,
            Event::UserMessage {
                text: "again".to_owned(),
            },
        ]);

        assert!(state.pending_permissions().is_empty());
        assert_eq!(state.permission_requests(), 1);
    }

    #[test]
    fn a_prompt_a_running_sub_agent_is_waiting_on_outlives_the_turn_that_launched_it() {
        // Recorded in the bridge's `sub-agents.jsonl`: an agent launched in
        // the background asks about its calls after the turn's `result`, so
        // one it asked about before that is still waited on by the CLI.
        let mut background = asked("bg");
        if let Event::PermissionRequest { agent, .. } = &mut background {
            *agent = Some("a1".into());
        }
        let state = SessionState::replay(&[
            Event::UserMessage {
                text: "go".to_owned(),
            },
            spawn("a1"),
            start("bg", "Bash", Some("a1")),
            background,
            start("own", "Bash", None),
            asked("own"),
            Event::TurnEnded,
        ]);

        assert_eq!(
            state.pending_permissions().iter().collect::<Vec<_>>(),
            [&ToolCallId::from("bg")]
        );
    }

    #[test]
    fn a_withdrawn_prompt_waits_on_nobody_and_was_not_denied() {
        let state = SessionState::replay(&[
            asked("a"),
            asked("b"),
            Event::PermissionWithdrawn { id: "a".into() },
        ]);

        assert_eq!(
            state.pending_permissions().iter().collect::<Vec<_>>(),
            [&ToolCallId::from("b")]
        );
        assert_eq!(state.permissions_denied(), 0);
    }

    #[test]
    fn a_fatal_error_leaves_no_prompt_waiting_and_a_recoverable_one_does() {
        let mut state = SessionState::new();
        state.apply(&Event::PermissionRequest {
            id: "t1".into(),
            tool: "Bash".to_owned(),
            input: r#"{"command":"ls"}"#.to_owned(),
            target: Some("ls".to_owned()),
            proposal: None,
            reason: None,
            agent: None,
            no_standing_answer: false,
        });
        state.apply(&Event::Error {
            message: "retrying".to_owned(),
            fatal: false,
        });
        assert_eq!(state.pending_permissions().len(), 1);

        state.apply(&Event::Error {
            message: "the CLI exited".to_owned(),
            fatal: true,
        });

        assert!(state.pending_permissions().is_empty());
        // The prompt was asked, and never answered: neither a request nor a
        // refusal is taken back.
        assert_eq!(state.permission_requests(), 1);
        assert_eq!(state.permissions_denied(), 0);
    }

    fn start(id: &str, name: &str, agent: Option<&str>) -> Event {
        Event::ToolCallStart {
            id: id.into(),
            name: name.to_owned(),
            input: String::new(),
            summary: None,
            agent: agent.map(Into::into),
            touches: Vec::new(),
        }
    }

    #[test]
    fn a_spawn_or_a_start_said_twice_is_one_agent_and_one_call() {
        let mut state = SessionState::new();
        for _ in 0..2 {
            state.apply(&Event::AgentSpawn {
                id: "a1".into(),
                parent: None,
                kind: None,
                label: "test-writer".to_owned(),
            });
            state.apply(&start("t1", "Bash", None));
        }

        assert_eq!(state.agents_spawned(), 1);
        assert_eq!(state.tools().started, 1);
    }

    fn end(id: &str, name: &str) -> Event {
        Event::ToolCallEnd {
            id: id.into(),
            name: name.to_owned(),
            input: String::new(),
            output: String::new(),
            bytes: 64,
            outcome: ToolOutcome::Failed,
            summary: None,
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        }
    }

    #[test]
    fn an_end_said_twice_is_one_finished_call() {
        let state = SessionState::replay(&[
            start("t1", "Bash", None),
            end("t1", "Bash"),
            end("t1", "Bash"),
            end("t9", "Read"),
            end("t9", "Read"),
        ]);

        let tools = state.tools();
        assert_eq!(tools.started, 1);
        assert_eq!(tools.finished, 2);
        assert_eq!(tools.unmatched_ends, 1);
        assert_eq!(tools.failed, 2);
        assert_eq!(tools.output_bytes, 128);
        assert_eq!(tools.by_name["Bash"], 1);
        assert_eq!(tools.by_name["Read"], 1);
        assert_eq!(tools.failed_by_name["Bash"], 1);
    }

    #[test]
    fn a_call_started_again_after_its_end_ends_again() {
        let state = SessionState::replay(&[
            start("t1", "Bash", None),
            end("t1", "Bash"),
            start("t1", "Bash", None),
            end("t1", "Bash"),
        ]);

        let tools = state.tools();
        assert_eq!(tools.started, 2);
        assert_eq!(tools.finished, 2);
        assert_eq!(tools.unmatched_ends, 0);
        assert!(state.in_flight_tools().is_empty());
    }

    fn exit(id: &str, outcome: AgentOutcome) -> Event {
        Event::AgentExit {
            id: id.into(),
            outcome,
        }
    }

    #[test]
    fn an_exit_without_a_spawn_is_counted_and_an_exit_said_again_is_not() {
        let state = SessionState::replay(&[
            exit("a1", AgentOutcome::Completed),
            exit("a1", AgentOutcome::Completed),
            exit("a2", AgentOutcome::Failed),
        ]);

        assert_eq!(state.agents_spawned(), 0);
        assert_eq!(state.agents_completed(), 1);
        assert_eq!(state.agents_failed(), 1);
        assert!(state.running_agents().is_empty());
    }

    #[test]
    fn an_agent_the_session_ended_under_does_not_also_exit() {
        let state = SessionState::replay(&[
            Event::AgentSpawn {
                id: "a1".into(),
                parent: None,
                kind: None,
                label: "test-writer".to_owned(),
            },
            Event::SessionLeft,
            exit("a1", AgentOutcome::Completed),
        ]);

        assert_eq!(state.agents_spawned(), 1);
        assert_eq!(state.agents_interrupted(), 1);
        assert_eq!(state.agents_completed(), 0);
    }

    #[test]
    fn a_fatal_error_records_the_calls_it_cut_short_and_leaves_none_running() {
        let mut state = SessionState::new();
        state.apply(&Event::AgentSpawn {
            id: "a1".into(),
            parent: None,
            kind: None,
            label: "test-writer".to_owned(),
        });
        state.apply(&start("t1", "Bash", None));
        state.apply(&start("t2", "Read", Some("a1")));
        state.apply(&Event::Error {
            message: "retrying".to_owned(),
            fatal: false,
        });
        assert_eq!(state.in_flight_tools().len(), 2);

        state.apply(&Event::Error {
            message: "the CLI exited".to_owned(),
            fatal: true,
        });

        let tools = state.tools();
        assert!(state.in_flight_tools().is_empty());
        assert_eq!(tools.interrupted, 2);
        // Cut short is not an end the backend reported, and not a failure
        // the agent made.
        assert_eq!(tools.finished, 0);
        assert_eq!(tools.failed, 0);
        assert_eq!(tools.unmatched_ends, 0);
    }

    #[test]
    fn a_turn_that_ends_before_a_call_does_records_the_call_as_cut_short() {
        let mut state = SessionState::new();
        state.apply(&start("t1", "Bash", None));

        state.apply(&Event::TurnEnded);

        let tools = state.tools();
        assert!(state.in_flight_tools().is_empty());
        assert_eq!(tools.interrupted, 1);
        assert_eq!(tools.finished, 0);
        assert_eq!(tools.failed, 0);
    }

    #[test]
    fn a_turn_end_leaves_a_running_sub_agents_calls_and_the_operators_commands_running() {
        let mut state = SessionState::new();
        for id in ["a1", "a2"] {
            state.apply(&Event::AgentSpawn {
                id: id.into(),
                parent: None,
                kind: None,
                label: "explorer".to_owned(),
            });
        }
        state.apply(&start("t1", "Read", Some("a1")));
        state.apply(&start("t2", "Read", Some("a2")));
        state.apply(&Event::AgentExit {
            id: "a2".into(),
            outcome: AgentOutcome::Completed,
        });
        state.apply(&start("op1", OPERATOR_SHELL, None));

        state.apply(&Event::TurnEnded);

        assert_eq!(
            state.in_flight_tools().keys().collect::<Vec<_>>(),
            [&ToolCallId::from("op1"), &ToolCallId::from("t1")],
            "an agent working in the background and the operator's command go on"
        );
        assert_eq!(state.tools().interrupted, 1);
        assert_eq!(state.running_agents().len(), 1);
        assert_eq!(state.agents_interrupted(), 0);
    }

    #[test]
    fn an_agent_that_exits_cuts_the_calls_it_left_running_and_no_others() {
        let mut state = SessionState::new();
        for id in ["a1", "a2"] {
            state.apply(&Event::AgentSpawn {
                id: id.into(),
                parent: None,
                kind: None,
                label: "explorer".to_owned(),
            });
        }
        state.apply(&Event::TurnEnded);
        state.apply(&start("c1", "Bash", Some("a1")));
        state.apply(&start("c2", "Read", Some("a2")));
        state.apply(&start("c3", "Read", None));

        state.apply(&Event::AgentExit {
            id: "a1".into(),
            outcome: AgentOutcome::Cancelled,
        });

        assert_eq!(
            state.in_flight_tools().keys().collect::<Vec<_>>(),
            [&ToolCallId::from("c2"), &ToolCallId::from("c3")],
            "an agent that has gone reports no end for its calls"
        );
        assert_eq!(state.tools().interrupted, 1);
        assert_eq!(state.agents_cancelled(), 1);
    }

    #[test]
    fn a_call_a_gone_agent_started_late_is_cut_at_the_turn_end_while_a_running_agents_goes_on() {
        let mut state = SessionState::new();
        for id in ["a1", "a2"] {
            state.apply(&Event::AgentSpawn {
                id: id.into(),
                parent: None,
                kind: None,
                label: "explorer".to_owned(),
            });
        }
        state.apply(&Event::AgentExit {
            id: "a2".into(),
            outcome: AgentOutcome::Completed,
        });
        // A sub-agent's own records are folded in by their stamps, so a call
        // can arrive after its agent's exit.
        state.apply(&start("late", "Read", Some("a2")));
        state.apply(&start("live", "Read", Some("a1")));

        state.apply(&Event::TurnEnded);

        assert_eq!(
            state.in_flight_tools().keys().collect::<Vec<_>>(),
            [&ToolCallId::from("live")]
        );
        assert_eq!(state.tools().interrupted, 1);
    }

    fn touching(id: &str, agent: Option<&str>, touches: &[(&str, TouchKind)]) -> Event {
        Event::ToolCallStart {
            id: id.into(),
            name: "Read".to_owned(),
            input: String::new(),
            summary: None,
            agent: agent.map(Into::into),
            touches: touches
                .iter()
                .map(|(path, kind)| Touch {
                    path: (*path).to_owned(),
                    kind: *kind,
                })
                .collect(),
        }
    }

    /// Each open touch as `(call, path)`, in the order the fold gives them.
    fn open(state: &SessionState) -> Vec<(&str, &str)> {
        state
            .open_touches()
            .iter()
            .map(|touch| (touch.call.as_str(), touch.path))
            .collect()
    }

    fn read_ended(id: &str) -> Event {
        Event::ToolCallEnd {
            id: id.into(),
            name: "Read".to_owned(),
            input: String::new(),
            output: String::new(),
            bytes: 0,
            outcome: ToolOutcome::Ok,
            summary: None,
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        }
    }

    fn spawned(id: &str) -> Event {
        Event::AgentSpawn {
            id: id.into(),
            parent: None,
            kind: None,
            label: "explorer".to_owned(),
        }
    }

    #[test]
    fn a_running_call_works_where_its_start_said_until_it_ends() {
        let mut state = SessionState::new();
        state.apply(&touching(
            "t1",
            Some("a1"),
            &[("src/lib.rs", TouchKind::Edit), ("src", TouchKind::Search)],
        ));

        assert_eq!(
            state.open_touches(),
            [
                OpenTouch {
                    path: "src/lib.rs",
                    kind: TouchKind::Edit,
                    call: &ToolCallId::from("t1"),
                    tool: "Read",
                    agent: Some(&AgentId::from("a1")),
                },
                OpenTouch {
                    path: "src",
                    kind: TouchKind::Search,
                    call: &ToolCallId::from("t1"),
                    tool: "Read",
                    agent: Some(&AgentId::from("a1")),
                },
            ]
        );

        state.apply(&read_ended("t1"));
        assert!(state.open_touches().is_empty());
    }

    #[test]
    fn the_newest_call_works_first_whatever_its_id() {
        let mut state = SessionState::new();
        for id in ["t3", "t1", "t2"] {
            state.apply(&touching(id, None, &[(id, TouchKind::Read)]));
        }

        assert_eq!(open(&state), [("t2", "t2"), ("t1", "t1"), ("t3", "t3")]);
    }

    #[test]
    fn a_start_said_again_works_where_it_last_said_once_and_keeps_its_place() {
        let mut state = SessionState::new();
        state.apply(&touching("t1", None, &[("a.rs", TouchKind::Read)]));
        state.apply(&touching("t2", None, &[("b.rs", TouchKind::Read)]));
        state.apply(&touching("t1", None, &[("c.rs", TouchKind::Edit)]));

        assert_eq!(open(&state), [("t2", "b.rs"), ("t1", "c.rs")]);
    }

    #[test]
    fn a_call_names_no_more_places_than_a_call_may() {
        let many: Vec<String> = (0..1_000).map(|n| format!("f{n}.rs")).collect();
        let touches: Vec<(&str, TouchKind)> = many
            .iter()
            .map(|path| (path.as_str(), TouchKind::Read))
            .collect();
        let state = SessionState::replay(&[touching("t1", None, &touches)]);

        let open = open(&state);
        assert_eq!(open.len(), Touch::MOST_PER_CALL);
        assert_eq!(open.first(), Some(&("t1", "f0.rs")));
    }

    /// A log written by hand names what it likes, past what the backend
    /// would have dropped: a path of 200,000 directories is no place a call
    /// works, and takes no place of the calls that a call may name.
    #[test]
    fn a_touch_longer_than_a_touch_may_be_is_not_kept() {
        let deep = format!("{}x.rs", "a/".repeat(200_000));
        let longest = "b".repeat(4_096);
        let mut touches = vec![(deep.as_str(), TouchKind::Edit)];
        touches.extend((0..64).map(|_| ("c.rs", TouchKind::Read)));
        touches[1] = (longest.as_str(), TouchKind::Read);
        let state = SessionState::replay(&[touching("t1", None, &touches)]);

        let open = open(&state);
        assert_eq!(open.len(), Touch::MOST_PER_CALL);
        assert!(open.first() == Some(&("t1", longest.as_str())));
        assert!(open.iter().all(|(_, path)| path.len() <= 4_096));
    }

    #[test]
    fn a_turn_end_drops_where_its_calls_worked_but_not_a_running_sub_agents() {
        let mut state = SessionState::new();
        state.apply(&spawned("a1"));
        state.apply(&touching("t1", Some("a1"), &[("a.rs", TouchKind::Read)]));
        state.apply(&touching("t2", None, &[("b.rs", TouchKind::Edit)]));

        state.apply(&Event::TurnEnded);
        assert_eq!(open(&state), [("t1", "a.rs")]);

        state.apply(&Event::AgentExit {
            id: "a1".into(),
            outcome: AgentOutcome::Completed,
        });
        assert!(state.open_touches().is_empty());
    }

    #[test]
    fn a_session_left_works_nowhere() {
        let mut state = SessionState::new();
        state.apply(&spawned("a1"));
        state.apply(&touching("t1", Some("a1"), &[("a.rs", TouchKind::Read)]));
        state.apply(&touching("t2", None, &[("b.rs", TouchKind::Edit)]));

        state.apply(&Event::SessionLeft);

        assert!(state.open_touches().is_empty());
    }

    #[test]
    fn a_clear_keeps_where_a_running_sub_agent_works_and_a_later_call_is_newer() {
        let mut state = SessionState::new();
        state.apply(&spawned("a1"));
        state.apply(&touching("t1", Some("a1"), &[("a.rs", TouchKind::Read)]));
        state.apply(&touching("t2", None, &[("b.rs", TouchKind::Edit)]));

        state.apply(&Event::Cleared);
        assert_eq!(open(&state), [("t1", "a.rs")]);

        state.apply(&touching("t0", None, &[("c.rs", TouchKind::Read)]));
        assert_eq!(open(&state), [("t0", "c.rs"), ("t1", "a.rs")]);
    }

    #[test]
    fn a_turn_end_straight_after_the_session_was_left_records_no_turn() {
        let state = SessionState::replay(&[
            Event::UserMessage {
                text: "go".to_owned(),
            },
            Event::SessionLeft,
            Event::TurnEnded,
        ]);

        assert_eq!(state.turns().len(), 1);
    }

    #[test]
    fn agents_cut_by_two_endings_are_both_counted() {
        let state = SessionState::replay(&[
            spawn("a1"),
            Event::SessionLeft,
            spawn("a2"),
            Event::Error {
                message: "the CLI exited".to_owned(),
                fatal: true,
            },
            spawn("a3"),
            Event::SessionLeft,
        ]);

        assert_eq!(state.agents_interrupted(), 3);
    }

    fn spawn(id: &str) -> Event {
        Event::AgentSpawn {
            id: id.into(),
            parent: None,
            kind: None,
            label: "explorer".to_owned(),
        }
    }

    fn ended_ok(id: &str, name: &str) -> Event {
        let Event::ToolCallEnd {
            id,
            name,
            input,
            output,
            bytes,
            summary,
            exit_code,
            error,
            command,
            ..
        } = end(id, name)
        else {
            unreachable!("end builds a call's end");
        };
        Event::ToolCallEnd {
            id,
            name,
            input,
            output,
            bytes,
            outcome: ToolOutcome::Ok,
            summary,
            exit_code,
            error,
            command,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        }
    }

    #[test]
    fn what_runs_across_a_clear_is_carried_with_its_calls_and_counted_in_the_new_conversation() {
        let mut state = SessionState::new();
        state.apply(&Event::UserMessage {
            text: "go".to_owned(),
        });
        state.apply(&spawn("a1"));
        state.apply(&start("a1c", "Read", Some("a1")));
        state.apply(&start("op1", OPERATOR_SHELL, None));
        state.apply(&start("t1", "Bash", None));
        state.apply(&asked("q1"));

        state.apply(&Event::Cleared);

        assert_eq!(
            state.in_flight_tools().keys().collect::<Vec<_>>(),
            [&ToolCallId::from("a1c"), &ToolCallId::from("op1")],
            "the agent's call and the operator's command go on; the turn's own call does not"
        );
        assert_eq!(state.agents_spawned(), 1);
        assert_eq!(state.peak_running_agents(), 1);
        assert_eq!(state.permission_requests(), 1);

        state.apply(&ended_ok("op1", OPERATOR_SHELL));
        state.apply(&ended_ok("a1c", "Read"));
        state.apply(&Event::AgentExit {
            id: "a1".into(),
            outcome: AgentOutcome::Completed,
        });
        state.apply(&Event::PermissionResponse {
            id: "q1".into(),
            decision: PermissionDecision::Deny,
            message: None,
            answers: Vec::new(),
        });

        assert_eq!(state.tools().unmatched_ends, 0);
        assert_eq!(state.tools().started, 2);
        assert_eq!(state.tools().finished, 2);
        assert!(
            state.agents_completed()
                + state.agents_failed()
                + state.agents_cancelled()
                + state.agents_interrupted()
                <= state.agents_spawned()
        );
        assert!(state.permissions_denied() <= state.permission_requests());
    }

    /// A command the operator ran is named by its start alone until it ends,
    /// across a clear, and by the last start where one is said again; a
    /// backend's call keeps no command here.
    #[test]
    fn an_operators_command_running_is_the_command_its_start_said() {
        let operators = |input: &str| Event::ToolCallStart {
            id: "op1".into(),
            name: OPERATOR_SHELL.to_owned(),
            input: input.to_owned(),
            summary: None,
            agent: None,
            touches: Vec::new(),
        };
        let mut state = SessionState::new();
        state.apply(&operators("cargo build"));
        state.apply(&Event::ToolCallStart {
            id: "t1".into(),
            name: "Bash".to_owned(),
            input: "cargo test".to_owned(),
            summary: None,
            agent: None,
            touches: Vec::new(),
        });
        assert!(
            state
                .in_flight_tools()
                .contains_key(&ToolCallId::from("t1"))
        );
        assert_eq!(
            state
                .in_flight_tools()
                .operators_command(&ToolCallId::from("t1")),
            None
        );

        state.apply(&Event::Cleared);
        assert_eq!(
            state
                .in_flight_tools()
                .operators_command(&ToolCallId::from("op1")),
            Some("cargo build")
        );

        state.apply(&operators("cargo build --release"));
        assert_eq!(
            state
                .in_flight_tools()
                .operators_command(&ToolCallId::from("op1")),
            Some("cargo build --release")
        );

        state.apply(&ended_ok("op1", OPERATOR_SHELL));
        assert_eq!(
            state
                .in_flight_tools()
                .operators_command(&ToolCallId::from("op1")),
            None
        );
    }

    #[test]
    fn a_prompt_sent_while_the_clears_turn_runs_is_a_turn_with_what_it_spent() {
        let mut state = SessionState::new();
        for event in [
            Event::UserMessage {
                text: "first".to_owned(),
            },
            Event::TurnEnded,
            Event::UserMessage {
                text: "/clear".to_owned(),
            },
            Event::Cleared,
            Event::UserMessage {
                text: "next".to_owned(),
            },
            usage(5, 4, None),
            Event::TurnEnded,
        ] {
            state.apply(&event);
        }

        let turns = state.turns();
        assert_eq!(turns.len(), 1, "{turns:?}");
        assert_eq!(turns[0].tokens, Some(9));
        assert_eq!(state.totals().tokens(), 9);
    }

    #[test]
    fn the_turn_that_typed_a_clear_and_nothing_else_is_still_no_turn() {
        let mut state = SessionState::new();
        for event in [
            Event::UserMessage {
                text: "/clear".to_owned(),
            },
            Event::Cleared,
            Event::TurnEnded,
        ] {
            state.apply(&event);
        }

        assert!(state.turns().is_empty());
    }

    /// A record of no tokens and no cost — a guess at the next prompt or a
    /// title owed for until the next bill — spent nothing that was measured,
    /// so the clear's turn it lands in is still no turn, live or read back,
    /// and what it owes is still owed.
    #[test]
    fn a_request_owed_for_in_the_turn_that_typed_a_clear_makes_it_no_turn() {
        let after_the_clear = [Event::Cleared, usage(0, 0, None), Event::TurnEnded];
        let live: Vec<Event> = std::iter::once(said("/clear"))
            .chain(after_the_clear.iter().cloned())
            .collect();

        for (events, read) in [(&live[..], "live"), (&after_the_clear[..], "read back")] {
            let state = SessionState::replay(events);
            assert!(state.turns().is_empty(), "{read}: {:?}", state.turns());
            assert_eq!(state.totals().records_unsettled, 1, "{read}");
        }
    }

    /// A turn whose only record owes for a request measured no tokens: its
    /// figure is absent, not a zero.
    #[test]
    fn a_turn_whose_only_record_owes_for_a_request_has_no_token_figure() {
        let state = SessionState::replay(&[said("go"), usage(0, 0, None), Event::TurnEnded]);

        let turns = state.turns();
        assert_eq!(turns.len(), 1, "{turns:?}");
        assert_eq!(turns[0].tokens, None);
    }

    #[test]
    fn the_end_of_a_clears_turn_closes_what_that_turn_left_though_it_is_no_turn() {
        let mut state = SessionState::new();
        for event in [
            said("/clear"),
            spawn("a1"),
            start("a1c", "Read", Some("a1")),
            asked("q1"),
            Event::Cleared,
            start("t1", "Edit", None),
            Event::AssistantDelta {
                text: "half".to_owned(),
            },
            Event::CompactionStarted,
            Event::TurnEnded,
        ] {
            state.apply(&event);
        }

        assert!(state.turns().is_empty(), "{:?}", state.turns());
        assert_eq!(
            state.in_flight_tools().keys().collect::<Vec<_>>(),
            [&ToolCallId::from("a1c")],
            "the sub-agent's call goes on; the turn's own call ended with it"
        );
        assert_eq!(state.tools().interrupted, 1);
        assert!(
            state.pending_permissions().is_empty(),
            "the turn's question waits on nobody"
        );
        assert_eq!(state.pending_assistant(), "");
        assert!(!state.compacting());
        assert!(!state.turn_running());
    }

    /// The store keeps the conversation after a clear as a session of its
    /// own that opens on the clear, without the prompt that typed it.
    #[test]
    fn a_conversation_read_back_from_its_clear_counts_the_turns_it_counted_live() {
        let read_back = SessionState::replay(&[
            Event::Cleared,
            Event::TurnEnded,
            Event::UserMessage {
                text: "next".to_owned(),
            },
            usage(5, 4, None),
            Event::TurnEnded,
        ]);

        let turns = read_back.turns();
        assert_eq!(turns.len(), 1, "{turns:?}");
        assert_eq!(turns[0].number, 1);
        assert_eq!(turns[0].tokens, Some(9));
    }

    #[test]
    fn what_the_clears_turn_spent_before_the_next_prompt_is_the_first_turns_live_or_read_back() {
        let after_the_clear = [
            Event::Cleared,
            usage(5, 4, None),
            Event::UserMessage {
                text: "next".to_owned(),
            },
            usage(2, 1, None),
            Event::TurnEnded,
        ];
        let live: Vec<Event> = std::iter::once(Event::UserMessage {
            text: "/clear".to_owned(),
        })
        .chain(after_the_clear.iter().cloned())
        .collect();

        for (events, read) in [(&live[..], "live"), (&after_the_clear[..], "read back")] {
            let state = SessionState::replay(events);
            let turns = state.turns();
            assert_eq!(turns.len(), 1, "{read}: {turns:?}");
            assert_eq!(turns[0].tokens, Some(12), "{read}");
        }
    }

    /// The session ending under the turn that typed a clear, before that
    /// turn's own end came, as the CLI dying or the session failing does.
    fn ended_under_the_clear() -> [Event; 2] {
        [
            Event::SessionLeft,
            Event::Error {
                message: "the CLI exited".to_owned(),
                fatal: true,
            },
        ]
    }

    #[test]
    fn the_turn_that_typed_a_clear_and_was_cut_short_is_still_no_turn_live_or_read_back() {
        for ending in ended_under_the_clear() {
            let live = SessionState::replay(&[
                Event::UserMessage {
                    text: "/clear".to_owned(),
                },
                Event::Cleared,
                ending.clone(),
                Event::UserMessage {
                    text: "next".to_owned(),
                },
                usage(5, 4, None),
                Event::TurnEnded,
            ]);
            let read_back = SessionState::replay(&[
                Event::Cleared,
                ending.clone(),
                Event::UserMessage {
                    text: "next".to_owned(),
                },
                usage(5, 4, None),
                Event::TurnEnded,
            ]);

            for (state, read) in [(&live, "live"), (&read_back, "read back")] {
                let turns = state.turns();
                assert_eq!(turns.len(), 1, "{read} after {ending:?}: {turns:?}");
                assert_eq!(turns[0].number, 1, "{read} after {ending:?}");
                assert_eq!(turns[0].tokens, Some(9), "{read} after {ending:?}");
                assert!(!turns[0].cut, "{read} after {ending:?}");
            }
        }
    }

    #[test]
    fn what_the_clears_turn_spent_before_it_was_cut_short_is_a_cut_turn_live_or_read_back() {
        for ending in ended_under_the_clear() {
            let live = SessionState::replay(&[
                Event::UserMessage {
                    text: "/clear".to_owned(),
                },
                Event::Cleared,
                usage(5, 4, None),
                ending.clone(),
            ]);
            let read_back =
                SessionState::replay(&[Event::Cleared, usage(5, 4, None), ending.clone()]);

            for (state, read) in [(&live, "live"), (&read_back, "read back")] {
                let turns = state.turns();
                assert_eq!(turns.len(), 1, "{read} after {ending:?}: {turns:?}");
                assert_eq!(turns[0].tokens, Some(9), "{read} after {ending:?}");
                assert!(turns[0].cut, "{read} after {ending:?}");
                assert!(!state.turn_running(), "{read} after {ending:?}");
            }
        }
    }

    /// A call counted as cut short whose end then comes is one call, and
    /// finished: the figures never say it was interrupted as well, nor that
    /// its end had no start.
    #[test]
    fn a_call_cut_short_and_ended_late_is_one_call_that_finished() {
        let sequences: [Vec<Event>; 2] = [
            vec![
                prompt(),
                start("c1", "Read", None),
                Event::TurnEnded,
                ended_ok("c1", "Read"),
            ],
            vec![
                spawn("a1"),
                start("c1", "Read", Some("a1")),
                Event::AgentExit {
                    id: "a1".into(),
                    outcome: AgentOutcome::Completed,
                },
                ended_ok("c1", "Read"),
            ],
        ];
        for events in sequences {
            let state = SessionState::replay(&events);
            let tools = state.tools();

            assert_eq!(tools.started, 1, "{events:?}");
            assert_eq!(
                tools.finished + tools.interrupted,
                tools.started,
                "{events:?}"
            );
            assert_eq!(tools.interrupted, 0, "{events:?}");
            assert_eq!(tools.unmatched_ends, 0, "{events:?}");
        }
    }

    #[test]
    fn a_fatal_error_leaves_the_operators_own_commands_running() {
        let mut state = SessionState::new();
        state.apply(&start("t1", "Bash", None));
        state.apply(&start("op1", OPERATOR_SHELL, None));

        state.apply(&Event::Error {
            message: "the CLI exited".to_owned(),
            fatal: true,
        });

        assert_eq!(
            state.in_flight_tools().keys().collect::<Vec<_>>(),
            [&ToolCallId::from("op1")],
            "the backend ending does not end what the operator ran"
        );
        assert_eq!(state.tools().interrupted, 1);

        state.apply(&Event::ToolCallEnd {
            id: "op1".into(),
            name: OPERATOR_SHELL.to_owned(),
            input: "git status".to_owned(),
            output: String::new(),
            bytes: 0,
            outcome: ToolOutcome::Ok,
            summary: None,
            exit_code: Some(0),
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: Vec::new(),
        });
        assert!(state.in_flight_tools().is_empty());
        assert_eq!(state.tools().unmatched_ends, 0);
    }

    #[test]
    fn a_fatal_error_leaves_no_agent_running_and_counts_none_as_failed() {
        let mut state = SessionState::new();
        for id in ["a1", "a2"] {
            state.apply(&Event::AgentSpawn {
                id: id.into(),
                parent: None,
                kind: None,
                label: "test-writer".to_owned(),
            });
        }
        state.apply(&Event::AgentExit {
            id: "a1".into(),
            outcome: AgentOutcome::Completed,
        });

        state.apply(&Event::Error {
            message: "the CLI exited".to_owned(),
            fatal: true,
        });

        assert!(state.running_agents().is_empty());
        assert_eq!(state.agents_interrupted(), 1);
        assert_eq!(state.agents_completed(), 1);
        assert_eq!(state.agents_failed(), 0);
        assert_eq!(state.agents_cancelled(), 0);
        assert_eq!(state.peak_running_agents(), 2);
    }

    #[test]
    fn parallel_agents_report_their_peak() {
        let mut state = SessionState::new();
        for id in ["a1", "a2", "a3"] {
            state.apply(&Event::AgentSpawn {
                id: id.into(),
                parent: None,
                kind: None,
                label: "test-writer".to_owned(),
            });
        }
        state.apply(&Event::AgentExit {
            id: "a1".into(),
            outcome: AgentOutcome::Completed,
        });
        state.apply(&Event::AgentExit {
            id: "a2".into(),
            outcome: AgentOutcome::Cancelled,
        });

        assert_eq!(state.agents_spawned(), 3);
        assert_eq!(state.agents_completed(), 1);
        assert_eq!(state.agents_cancelled(), 1);
        assert_eq!(state.running_agents().len(), 1);
        assert_eq!(state.peak_running_agents(), 3);
    }

    #[test]
    fn a_background_command_runs_past_its_turn_until_its_end_or_the_backends() {
        let id = ToolCallId::new("toolu_bash");
        let mut state = SessionState::new();
        state.apply(&Event::BackgroundCommandStarted { id: id.clone() });
        state.apply(&Event::TurnEnded);
        assert!(
            state.background_commands().contains(&id),
            "the turn's end does not end the command"
        );
        state.apply(&Event::BackgroundCommandEnded {
            id: id.clone(),
            ended: None,
        });
        assert!(state.background_commands().is_empty());

        state.apply(&Event::BackgroundCommandStarted { id });
        state.apply(&Event::SessionLeft);
        assert!(
            state.background_commands().is_empty(),
            "the backend's commands end with it"
        );
    }

    #[test]
    fn a_wakeup_is_pending_past_its_turn_until_it_fires_or_is_replaced() {
        let mut state = SessionState::new();
        assert_eq!(state.wakeup(), None);

        state.apply(&Event::Wakeup { at: Some(1_800) });
        state.apply(&Event::TurnEnded);
        assert_eq!(state.wakeup(), Some(1_800), "the turn's end leaves it set");
        state.apply(&Event::Wakeup { at: Some(2_400) });
        assert_eq!(state.wakeup(), Some(2_400), "a backend holds one at a time");
        state.apply(&Event::Wakeup { at: None });
        assert_eq!(state.wakeup(), None);
    }

    #[test]
    fn a_wakeup_goes_with_the_backends_process_and_stays_past_a_clear() {
        let set = Event::Wakeup { at: Some(1_800) };

        let cleared = SessionState::replay(&[set.clone(), Event::Cleared]);
        assert_eq!(cleared.wakeup(), Some(1_800), "the process still holds it");
        for end in [Event::ProcessEnded, Event::SessionLeft] {
            let state = SessionState::replay(&[set.clone(), end.clone()]);
            assert_eq!(state.wakeup(), None, "{end:?}");
        }
    }

    #[test]
    fn the_peak_of_running_agents_stands_after_fewer_run_again() {
        let spawn = |id: &str| Event::AgentSpawn {
            id: id.into(),
            parent: None,
            kind: None,
            label: "test-writer".to_owned(),
        };
        let state = SessionState::replay(&[
            spawn("a1"),
            spawn("a2"),
            spawn("a3"),
            exit("a1", AgentOutcome::Completed),
            exit("a2", AgentOutcome::Completed),
            spawn("a4"),
        ]);

        assert_eq!(state.running_agents().len(), 2);
        assert_eq!(state.peak_running_agents(), 3);
    }

    #[test]
    fn an_agent_spawned_again_after_its_exit_ends_again() {
        let spawn = Event::AgentSpawn {
            id: "a1".into(),
            parent: None,
            kind: None,
            label: "test-writer".to_owned(),
        };
        let state = SessionState::replay(&[
            spawn.clone(),
            exit("a1", AgentOutcome::Completed),
            spawn,
            exit("a1", AgentOutcome::Failed),
        ]);

        assert!(state.running_agents().is_empty());
        assert_eq!(state.agents_completed(), 1);
        assert_eq!(state.agents_failed(), 1);
    }

    #[test]
    fn meta_is_taken_from_the_stream_and_updated_by_it() {
        let mut state = SessionState::new();
        assert!(state.meta().is_none());

        state.apply(&Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "default".to_owned(),
            model: Some("opus-5".to_owned()),
            backend_session: None,
        }));
        state.apply(&Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "default".to_owned(),
            model: Some("sonnet-5".to_owned()),
            backend_session: None,
        }));

        let meta = state.meta().expect("the stream carried session meta");
        assert_eq!(meta.backend, Backend::Claude);
        assert_eq!(meta.model.as_deref(), Some("sonnet-5"));
    }

    /// A meta that names the conversation before any model, as one read in
    /// from a transcript no reply named a model in does, says nothing of the
    /// model: what was known stays known, and what never was stays unknown.
    #[test]
    fn a_meta_naming_no_model_leaves_the_model_as_it_was() {
        let meta = |model: Option<&str>| {
            Event::SessionMeta(SessionMeta {
                backend: Backend::Claude,
                profile: "max".to_owned(),
                model: model.map(str::to_owned),
                backend_session: Some("conv-1".to_owned()),
            })
        };
        let mut state = SessionState::new();
        state.apply(&meta(None));
        assert_eq!(state.model(), None);
        assert_eq!(
            state
                .meta()
                .and_then(|meta| meta.backend_session.as_deref()),
            Some("conv-1")
        );

        state.apply(&meta(Some("claude-opus-5")));
        state.apply(&meta(None));
        assert_eq!(state.model(), Some("claude-opus-5"));
        assert_eq!(
            state.meta().and_then(|meta| meta.model.as_deref()),
            Some("claude-opus-5")
        );

        // A refused change goes back to the model the meta held.
        state.apply(&Event::ModelSelected {
            model: "haiku".to_owned(),
        });
        state.apply(&Event::ModelRefused { back_to: None });
        assert_eq!(state.model(), Some("claude-opus-5"));
    }

    #[test]
    fn a_fatal_error_is_kept_apart_from_the_count() {
        let mut state = SessionState::new();
        state.apply(&Event::Error {
            message: "tool timed out".to_owned(),
            fatal: false,
        });
        state.apply(&Event::Error {
            message: "backend exited".to_owned(),
            fatal: true,
        });
        assert_eq!(state.errors(), 2);
        assert_eq!(state.fatal_error(), Some("backend exited"));
    }

    /// What the operator still has to read of what went wrong is what went
    /// wrong since they last sent a prompt: sending one is what they do once
    /// they have read it, and an error an earlier turn hit says nothing about
    /// this one. The session's whole count is kept apart.
    #[test]
    fn errors_before_the_operators_last_prompt_are_not_still_to_be_read() {
        let error = |message: &str| Event::Error {
            message: message.to_owned(),
            fatal: false,
        };
        let mut state = SessionState::replay(&[
            prompt(),
            error("tool timed out"),
            Event::SignInNeeded {
                message: "Failed to authenticate".to_owned(),
            },
            Event::TurnEnded,
        ]);
        assert_eq!(state.errors_since_prompt(), 2);

        state.apply(&prompt());
        assert_eq!(state.errors_since_prompt(), 0, "the next prompt reads them");
        assert_eq!(state.errors(), 2, "the session's count keeps them");

        state.apply(&error("the backend stopped answering"));
        assert_eq!(state.errors_since_prompt(), 1);
        assert_eq!(state.errors(), 3);
    }

    /// A request the backend could not sign in for failed, and the session
    /// goes on: counted as an error, ending nothing.
    #[test]
    fn a_sign_in_the_backend_needs_counts_as_an_error_and_ends_nothing() {
        let state = SessionState::replay(&[
            prompt(),
            Event::SignInNeeded {
                message: "Failed to authenticate".to_owned(),
            },
            Event::TurnEnded,
        ]);
        assert_eq!(state.errors(), 1);
        assert_eq!(state.fatal_error(), None);
        assert_eq!(state.turns().len(), 1);
        assert_eq!(
            crate::attention::Attention::of(&Event::SignInNeeded {
                message: String::new()
            }),
            crate::attention::Attention::NeedsYou
        );
    }

    /// A session taken up again after the error that ended its process —
    /// `niobe --resume` starts the CLI again on its conversation — and
    /// carried on did not end on that error, whether the operator or the CLI
    /// opened the turn; it still reported it.
    #[test]
    fn a_turn_after_the_error_that_ended_the_process_means_it_did_not_end_the_session() {
        let died = Event::Error {
            message: "backend exited".to_owned(),
            fatal: true,
        };
        let replied = Event::AssistantMessage {
            text: "back".to_owned(),
            agent: None,
        };
        for opening in [prompt(), replied] {
            let state = SessionState::replay(&[
                prompt(),
                died.clone(),
                Event::SessionLeft,
                opening,
                Event::TurnEnded,
            ]);
            assert_eq!(state.fatal_error(), None);
            assert_eq!(state.errors(), 1);
        }
        let ended = SessionState::replay(&[prompt(), died.clone(), Event::SessionLeft]);
        assert_eq!(ended.fatal_error(), Some("backend exited"));
    }

    #[test]
    fn the_mode_a_session_is_in_is_the_last_one_chosen() {
        let mut state = SessionState::new();
        assert_eq!(state.mode(), None, "a session invented a mode nobody set");

        state.apply(&Event::ModeSelected { mode: Mode::Ask });
        state.apply(&Event::ModeSelected { mode: Mode::Plan });

        assert_eq!(state.mode(), Some(Mode::Plan));
    }

    #[test]
    fn a_mode_no_name_is_kept_for_puts_down_the_one_before_until_one_is_chosen() {
        let mut state = SessionState::new();
        state.apply(&Event::ModeSelected { mode: Mode::Plan });

        state.apply(&Event::ModeUnknown);
        assert_eq!(state.mode(), None, "the mode the session left still stands");

        state.apply(&Event::ModeSelected { mode: Mode::Ask });
        assert_eq!(state.mode(), Some(Mode::Ask));
    }

    #[test]
    fn the_model_the_operator_chose_stands_until_the_backend_says_what_it_ran() {
        let mut state = SessionState::new();
        state.apply(&Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: Some("claude-opus-5".to_owned()),
            backend_session: None,
        }));
        assert_eq!(state.model(), Some("claude-opus-5"));

        // The operator asks for one by the alias the backend takes; the
        // backend answers later with whatever id it resolved that to.
        state.apply(&Event::ModelSelected {
            model: "haiku".to_owned(),
        });
        assert_eq!(state.model(), Some("haiku"));

        state.apply(&Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: Some("claude-haiku-4-5-20251001".to_owned()),
            backend_session: None,
        }));
        assert_eq!(state.model(), Some("claude-haiku-4-5-20251001"));
    }

    #[test]
    fn a_refused_model_gives_way_to_the_one_the_backend_last_reported() {
        let mut state = SessionState::new();
        state.apply(&Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: Some("claude-opus-5".to_owned()),
            backend_session: None,
        }));
        state.apply(&Event::ModelSelected {
            model: "no-such-model".to_owned(),
        });
        assert_eq!(state.model(), Some("no-such-model"));

        state.apply(&Event::ModelRefused { back_to: None });

        assert_eq!(state.model(), Some("claude-opus-5"));
    }

    #[test]
    fn a_refusal_goes_back_to_the_model_a_change_the_backend_took_put_it_on() {
        let mut state = SessionState::new();
        state.apply(&Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: Some("claude-haiku-4-5-20251001".to_owned()),
            backend_session: None,
        }));
        state.apply(&Event::ModelSelected {
            model: "claude-opus-4-8".to_owned(),
        });
        state.apply(&Event::ModelSelected {
            model: "refuse".to_owned(),
        });

        state.apply(&Event::ModelRefused {
            back_to: Some("claude-opus-4-8".to_owned()),
        });

        assert_eq!(state.model(), Some("claude-opus-4-8"));
    }

    #[test]
    fn a_model_refused_before_the_backend_reported_one_leaves_no_model() {
        let mut state = SessionState::new();
        state.apply(&Event::ModelSelected {
            model: "no-such-model".to_owned(),
        });

        state.apply(&Event::ModelRefused { back_to: None });

        assert_eq!(state.model(), None);
    }

    /// What the backend's settings start it on names the session before any
    /// turn, and gives way to the operator's choice and to a turn's report.
    #[test]
    fn the_configured_model_names_the_session_until_a_choice_or_a_turn_does() {
        let mut state = SessionState::new();
        state.apply(&Event::ModelConfigured {
            model: "claude-opus-5-5".to_owned(),
            effort: None,
        });
        assert_eq!(state.model(), Some("claude-opus-5-5"));

        state.apply(&Event::ModelSelected {
            model: "no-such-model".to_owned(),
        });
        state.apply(&Event::ModelRefused { back_to: None });
        assert_eq!(state.model(), Some("claude-opus-5-5"));

        state.apply(&Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: Some("claude-sonnet-5-5".to_owned()),
            backend_session: None,
        }));
        state.apply(&Event::ModelConfigured {
            model: "claude-opus-5-5".to_owned(),
            effort: None,
        });
        assert_eq!(state.model(), Some("claude-sonnet-5-5"));
    }

    /// An alias the operator chose is named by the release the backend said
    /// it runs on, as the model the backend reports is, so a choice does not
    /// read as a model with no version until the next turn names one.
    #[test]
    fn a_chosen_alias_is_named_by_the_release_the_backend_said_it_runs_on() {
        let offered = |id: &str, resolves_to: Option<&str>| ModelOption {
            id: id.to_owned(),
            name: None,
            description: None,
            resolves_to: resolves_to.map(str::to_owned),
            auto_mode: None,
            effort_levels: None,
        };
        let mut state = SessionState::new();
        state.apply(&Event::Models {
            models: vec![
                offered("opus", Some("claude-opus-5-5")),
                offered("haiku", None),
            ],
        });
        state.apply(&Event::ModelConfigured {
            model: "claude-sonnet-5-5".to_owned(),
            effort: None,
        });
        assert_eq!(state.model_release(), Some("claude-sonnet-5-5"));

        state.apply(&Event::ModelSelected {
            model: "opus".to_owned(),
        });
        assert_eq!(state.model(), Some("opus"));
        assert_eq!(state.model_release(), Some("claude-opus-5-5"));

        // An alias the backend said nothing of resolving is named as chosen,
        // never guessed at.
        state.apply(&Event::ModelSelected {
            model: "haiku".to_owned(),
        });
        assert_eq!(state.model_release(), Some("haiku"));
    }

    /// Before the backend has said anything of a model, nothing is named.
    #[test]
    fn no_model_is_named_by_its_release_before_the_backend_names_one() {
        assert_eq!(SessionState::new().model_release(), None);
    }

    /// A model the operator chose before the backend answered what its
    /// settings start it on is not overruled by that late answer.
    #[test]
    fn a_configured_model_said_after_a_choice_leaves_the_choice() {
        let mut state = SessionState::new();
        state.apply(&Event::ModelSelected {
            model: "haiku".to_owned(),
        });
        state.apply(&Event::ModelConfigured {
            model: "claude-opus-5-5".to_owned(),
            effort: None,
        });
        assert_eq!(state.model(), Some("haiku"));
    }

    /// The effort the backend's settings start it at is kept as the backend
    /// last said it, through a clear, and is nothing where it said none.
    #[test]
    fn the_configured_effort_is_the_one_the_backend_last_said_and_outlasts_a_clear() {
        let mut state = SessionState::new();
        assert_eq!(state.configured_effort(), None);
        state.apply(&Event::ModelConfigured {
            model: "claude-opus-5-5".to_owned(),
            effort: Some("high".to_owned()),
        });
        assert_eq!(state.configured_effort(), Some("high"));
        state.apply(&Event::Cleared);
        assert_eq!(state.configured_effort(), Some("high"));

        state.apply(&Event::ModelConfigured {
            model: "claude-opus-5-5".to_owned(),
            effort: None,
        });
        assert_eq!(state.configured_effort(), None);
    }

    #[test]
    fn the_plan_is_the_one_the_backend_last_named_and_outlasts_a_clear() {
        let mut state = SessionState::new();
        assert_eq!(state.plan(), None);
        state.apply(&Event::Account {
            plan: Some("Claude Max".to_owned()),
        });
        state.apply(&Event::Account {
            plan: Some("Claude Ultra".to_owned()),
        });
        state.apply(&Event::Cleared);
        assert_eq!(state.plan(), Some("Claude Ultra"));

        state.apply(&Event::Account { plan: None });
        assert_eq!(state.plan(), None);
    }

    #[test]
    fn the_operators_save_leaves_the_sessions_figures_and_carries_its_lines_through() {
        use crate::diff::{Mark, file_hunks, line_hash};

        let wrote = Hunk::created("a\nb\n").expect("two lines");
        let session = Event::FileChange {
            path: "notes.txt".to_owned(),
            added: Some(2),
            removed: Some(0),
            hunks: vec![wrote],
            scope: ChangeScope::Project,
        };
        let saved = Event::OperatorEdit {
            path: "notes.txt".to_owned(),
            added: Some(1),
            removed: Some(0),
            hunks: file_hunks("a\nb\n", "top\na\nb\n").expect("comparable"),
        };
        let before = SessionState::replay(std::slice::from_ref(&session));
        let after = SessionState::replay(&[session.clone(), saved.clone()]);

        let file = |state: &SessionState| {
            state
                .files()
                .iter()
                .find(|file| file.path == "notes.txt")
                .cloned()
                .expect("the session changed it")
        };
        assert_eq!(
            (
                file(&after).added,
                file(&after).removed,
                file(&after).changes
            ),
            (
                file(&before).added,
                file(&before).removed,
                file(&before).changes
            ),
            "the operator's save is not the session's"
        );
        assert_eq!(after.totals(), before.totals());
        assert_eq!(
            file(&after).marks(),
            Some(
                &[Mark::Added {
                    start: 2,
                    lines: vec![line_hash("a"), line_hash("b")],
                }][..]
            ),
            "the session's lines moved down past the operator's"
        );
        assert_eq!(after.operator_saves().len(), 1);
        assert_eq!(
            (
                after.operator_saves()[0].added,
                after.operator_saves()[0].removed
            ),
            (Some(1), Some(0))
        );

        let mut live = SessionState::default();
        live.apply(&session);
        live.apply(&saved);
        assert_eq!(live, after, "read back as it was live");

        let uncounted = Event::OperatorEdit {
            path: "notes.txt".to_owned(),
            added: None,
            removed: None,
            hunks: Vec::new(),
        };
        let unknown = SessionState::replay(&[session, uncounted]);
        assert_eq!(
            file(&unknown).marks(),
            None,
            "a save that said no lines leaves them unknown"
        );
        assert_eq!(unknown.operator_saves()[0].added, None);
    }

    #[test]
    fn saves_not_yet_told_are_untold_until_the_agent_is_told_whenever_they_are_read_back() {
        let save = |path: &str, added: u64| Event::OperatorEdit {
            path: path.to_owned(),
            added: Some(added),
            removed: Some(0),
            hunks: Vec::new(),
        };
        let unchanged = Event::OperatorEdit {
            path: "same.rs".to_owned(),
            added: Some(0),
            removed: Some(0),
            hunks: Vec::new(),
        };
        let before_a_quit = SessionState::replay(&[save("a.rs", 1), save("a.rs", 2), unchanged]);
        let untold: Vec<(&str, Option<u64>, u64)> = before_a_quit
            .untold_saves()
            .iter()
            .map(|save| (save.path.as_str(), save.added, save.saves))
            .collect();
        assert_eq!(
            untold,
            [("a.rs", Some(3), 2)],
            "a save that changed nothing is none"
        );

        let told = SessionState::replay(&[
            save("a.rs", 1),
            Event::EditsHanded {
                paths: vec!["a.rs".to_owned()],
            },
            save("b.rs", 1),
        ]);
        let left: Vec<&str> = told
            .untold_saves()
            .iter()
            .map(|save| save.path.as_str())
            .collect();
        assert_eq!(left, ["b.rs"]);
        assert_eq!(
            told.operator_saves().len(),
            2,
            "every save is still the session's record"
        );
    }

    #[test]
    fn a_save_that_changed_nothing_leaves_the_sessions_lines_where_they_were() {
        let wrote = Hunk::created("a\n").expect("a line");
        let session = Event::FileChange {
            path: "notes.txt".to_owned(),
            added: Some(1),
            removed: Some(0),
            hunks: vec![wrote],
            scope: ChangeScope::Project,
        };
        let nothing = Event::OperatorEdit {
            path: "notes.txt".to_owned(),
            added: Some(0),
            removed: Some(0),
            hunks: Vec::new(),
        };
        let before = SessionState::replay(std::slice::from_ref(&session));
        let after = SessionState::replay(&[session, nothing]);
        assert_eq!(after.files()[0].marks(), before.files()[0].marks());
        assert!(after.files()[0].marks().is_some());
    }

    fn changed(path: &str, added: Option<u64>, removed: Option<u64>) -> Event {
        Event::FileChange {
            path: path.to_owned(),
            added,
            removed,
            hunks: Vec::new(),
            scope: ChangeScope::Project,
        }
    }

    use crate::diff::Line;

    fn changed_lines(path: &str, hunks: Vec<Hunk>) -> Event {
        Event::FileChange {
            path: path.to_owned(),
            added: Some(1),
            removed: Some(0),
            hunks,
            scope: ChangeScope::Project,
        }
    }

    /// A line put after line `after` of a file, with that line as context.
    fn inserted_after(after: u64) -> Hunk {
        Hunk::checked(
            after,
            1,
            after,
            2,
            vec![
                Line::Context("kept".to_owned()),
                Line::Added("new".to_owned()),
            ],
        )
        .expect("one line before, two after")
    }

    /// The line [`inserted_after`] writes, put at line `at`.
    fn new_at(at: u64) -> Mark {
        Mark::Added {
            start: at,
            lines: vec![crate::diff::line_hash("new")],
        }
    }

    fn marks_of<'a>(state: &'a SessionState, path: &str) -> Option<&'a [Mark]> {
        state
            .files()
            .iter()
            .find(|file| file.path == path)
            .and_then(FileChanges::marks)
    }

    /// A line put after line 4, then one after line 1: the first is pushed
    /// down from line 5 to line 6, beside the new line 2.
    #[test]
    fn the_lines_a_session_added_to_a_file_are_marked_where_its_changes_left_them() {
        let state = SessionState::replay(&[
            changed_lines("src/lib.rs", vec![inserted_after(4)]),
            changed_lines("src/lib.rs", vec![inserted_after(1)]),
        ]);

        assert_eq!(
            marks_of(&state, "src/lib.rs"),
            Some(&[new_at(2), new_at(6)][..])
        );
        let file = &state.files()[0];
        assert_eq!((file.added, file.removed, file.changes), (2, 0, 2));
    }

    #[test]
    fn a_change_that_did_not_say_which_lines_leaves_the_files_marks_unknown_for_good() {
        let state = SessionState::replay(&[
            changed_lines("src/lib.rs", vec![inserted_after(4)]),
            changed("src/lib.rs", Some(1), Some(1)),
            changed_lines("src/lib.rs", vec![inserted_after(1)]),
        ]);
        assert_eq!(marks_of(&state, "src/lib.rs"), None);

        let first = SessionState::replay(&[changed("a.rs", None, None)]);
        assert_eq!(marks_of(&first, "a.rs"), None);
    }

    /// A `Write` that left the file as it was says it changed no line and
    /// carries no hunk: it moved nothing, so the marks stand.
    #[test]
    fn a_change_that_says_it_changed_no_line_keeps_the_files_marks() {
        let state = SessionState::replay(&[
            changed_lines("src/lib.rs", vec![inserted_after(4)]),
            changed("src/lib.rs", Some(0), Some(0)),
        ]);
        assert_eq!(marks_of(&state, "src/lib.rs"), Some(&[new_at(5)][..]));

        let unsaid = SessionState::replay(&[
            changed_lines("src/lib.rs", vec![inserted_after(4)]),
            changed("src/lib.rs", Some(0), None),
        ]);
        assert_eq!(marks_of(&unsaid, "src/lib.rs"), None);
    }

    #[test]
    fn hunks_that_are_no_one_change_leave_the_files_marks_unknown() {
        let state = SessionState::replay(&[
            changed_lines("src/lib.rs", vec![inserted_after(4)]),
            changed_lines("src/lib.rs", vec![inserted_after(8), inserted_after(1)]),
        ]);
        assert_eq!(marks_of(&state, "src/lib.rs"), None);
    }

    #[test]
    fn each_file_is_marked_apart_and_a_clear_starts_the_marks_over() {
        let mut state = SessionState::replay(&[
            changed("a.rs", None, None),
            changed_lines("b.rs", vec![inserted_after(1)]),
        ]);
        assert_eq!(marks_of(&state, "a.rs"), None);
        assert_eq!(marks_of(&state, "b.rs"), Some(&[new_at(2)][..]));

        state.apply(&Event::Cleared);
        state.apply(&changed_lines("a.rs", vec![inserted_after(2)]));

        assert_eq!(marks_of(&state, "a.rs"), Some(&[new_at(3)][..]));
        assert_eq!(marks_of(&state, "b.rs"), None);
    }

    #[test]
    fn a_change_to_the_agents_own_notes_is_left_out_of_the_files_the_session_changed() {
        let mut state = SessionState::new();
        state.apply(&changed("src/lib.rs", Some(3), Some(1)));
        state.apply(&Event::FileChange {
            path: "/home/me/.claude/projects/-w-app/memory/MEMORY.md".to_owned(),
            added: Some(2),
            removed: Some(1),
            hunks: Vec::new(),
            scope: ChangeScope::AgentMemory,
        });

        let files: Vec<_> = state
            .files()
            .iter()
            .map(|file| (file.path.as_str(), file.added, file.removed))
            .collect();
        assert_eq!(files, [("src/lib.rs", 3, 1)]);
    }

    #[test]
    fn the_agents_own_notes_it_changed_are_kept_apart_by_the_path_the_backend_named() {
        let note = "/home/me/.claude/projects/-w-app/memory/MEMORY.md";
        let mut state = SessionState::new();
        state.apply(&changed("src/lib.rs", Some(3), Some(1)));
        for _ in 0..2 {
            state.apply(&Event::FileChange {
                path: note.to_owned(),
                added: Some(2),
                removed: Some(1),
                hunks: Vec::new(),
                scope: ChangeScope::AgentMemory,
            });
        }

        let notes: Vec<&str> = state.notes_changed().map(String::as_str).collect();
        assert_eq!(notes, [note]);
    }

    #[test]
    fn the_notes_a_conversation_changed_go_with_it_when_it_starts_over() {
        let mut state = SessionState::new();
        state.apply(&Event::FileChange {
            path: "/home/me/.claude/projects/-w-app/memory/MEMORY.md".to_owned(),
            added: Some(2),
            removed: Some(1),
            hunks: Vec::new(),
            scope: ChangeScope::AgentMemory,
        });
        state.apply(&Event::Cleared);

        assert_eq!(state.notes_changed().count(), 0);
    }

    fn tested(counts: Option<TestCounts>, exit_code: Option<i32>) -> Event {
        Event::TestRun {
            id: ToolCallId::new("t"),
            counts,
            exit_code,
            failed: false,
            failures: Vec::new(),
        }
    }

    #[test]
    fn the_latest_test_run_is_the_one_the_session_reports() {
        assert_eq!(SessionState::replay(&[]).test_run(), None);

        let failing = TestCounts {
            passed: 3,
            failed: 1,
            ignored: 0,
            suites: 1,
        };
        let state =
            SessionState::replay(&[tested(Some(failing), Some(101)), tested(None, Some(0))]);
        assert_eq!(
            state.test_run(),
            Some(&TestRunRecord {
                counts: None,
                exit_code: Some(0),
                failed: false,
                failures: Vec::new(),
            }),
            "an earlier run's counts are not carried over a run that was not read"
        );
    }

    #[test]
    fn every_test_run_is_counted_as_passed_failed_or_unread() {
        assert_eq!(SessionState::replay(&[]).test_runs(), &TestRuns::default());

        let counted = |failed| TestCounts {
            passed: 3,
            failed,
            ignored: 0,
            suites: 1,
        };
        let state = SessionState::replay(&[
            tested(Some(counted(1)), Some(101)),
            tested(Some(counted(0)), Some(0)),
            tested(Some(counted(0)), Some(0)),
            tested(None, Some(0)),
        ]);
        let runs = state.test_runs();
        assert_eq!((runs.passed, runs.failed, runs.unread), (2, 1, 1));
        assert_eq!(runs.all(), 4);
    }

    #[test]
    fn a_run_whose_counts_say_it_failed_failed_whatever_the_backend_said() {
        let failing = TestCounts {
            passed: 3,
            failed: 1,
            ignored: 0,
            suites: 1,
        };
        let recorded = SessionState::replay(&[tested(Some(failing), Some(101))]);
        assert_eq!(recorded.test_run().map(|run| run.failed), Some(true));
    }

    #[test]
    fn a_run_known_to_have_failed_is_kept_as_failed_without_counts() {
        let cut = Event::TestRun {
            id: ToolCallId::new("t"),
            counts: None,
            exit_code: Some(101),
            failed: true,
            failures: Vec::new(),
        };
        assert_eq!(
            SessionState::replay(&[cut]).test_run(),
            Some(&TestRunRecord {
                counts: None,
                exit_code: Some(101),
                failed: true,
                failures: Vec::new(),
            })
        );
    }

    #[test]
    fn the_tests_a_failing_run_named_are_kept_with_it() {
        let named = FailedTests {
            binary: "--test statement".to_owned(),
            tests: vec!["a_line_rounds".to_owned()],
        };
        let cut = Event::TestRun {
            id: ToolCallId::new("t"),
            counts: None,
            exit_code: Some(101),
            failed: true,
            failures: vec![named.clone()],
        };
        let state = SessionState::replay(&[cut]);
        assert_eq!(
            state.test_run().map(|run| run.failures.as_slice()),
            Some(&[named][..])
        );
    }

    #[test]
    fn a_run_that_named_a_failing_test_failed_whatever_its_status_said() {
        // `cargo test 2>&1 | tail -8` of a failing run: the status is tail's,
        // and the list left in the tail proves itself.
        let tail = "failures:\n    tests::wrong\n\n\
                    test result: FAILED. 3 passed; 1 failed; 1 ignored; 0 measured; \
                    0 filtered out; finished in 0.00s\n\n\
                    error: test failed, to rerun pass `--lib`\n";
        let run = TestRunRecord::read("cargo test 2>&1 | tail -8", tail, None, Some(0));
        assert_eq!(run.counts, None, "a tail holds no count");
        assert!(run.failed);
        assert_eq!(
            run.failures,
            [FailedTests {
                binary: "--lib".to_owned(),
                tests: vec!["tests::wrong".to_owned()],
            }]
        );
    }

    #[test]
    fn a_passing_tail_is_a_run_whose_result_was_not_read() {
        let tail = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; \
                    0 filtered out; finished in 0.07s\n";
        let run = TestRunRecord::read("cargo test | tail -1", tail, None, Some(0));
        assert_eq!((run.counts, run.failed), (None, false));
        assert!(run.failures.is_empty());
    }

    #[test]
    fn a_files_changes_add_up_across_the_calls_that_made_them() {
        let state = SessionState::replay(&[
            changed("src/fetch.rs", Some(12), Some(3)),
            changed("src/cache.rs", Some(4), Some(0)),
            changed("src/fetch.rs", Some(1), Some(7)),
        ]);

        let files = state.files();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "src/fetch.rs", "files lost their order");
        assert_eq!((files[0].added, files[0].removed), (13, 10));
        assert_eq!(files[0].changes, 2);
        assert!(files[0].added_stated() && files[0].removed_stated());
        assert_eq!((files[1].added, files[1].removed), (4, 0));
    }

    #[test]
    fn a_change_that_did_not_say_how_much_it_removed_leaves_that_side_a_floor() {
        let state = SessionState::replay(&[
            changed("doomed.txt", Some(1), None),
            changed("doomed.txt", Some(2), Some(2)),
        ]);

        let file = &state.files()[0];
        assert_eq!(file.added, 3);
        assert_eq!(file.removed, 2, "an unstated removal was counted as lines");
        assert!(file.added_stated());
        assert!(
            !file.removed_stated(),
            "a figure the backend never gave was shown as the whole of it"
        );
        assert_eq!(file.removed_unstated, 1);
    }

    #[test]
    fn a_change_of_wholly_unstated_size_is_still_a_file_the_session_changed() {
        let state = SessionState::replay(&[changed("notes.ipynb", None, None)]);

        let file = &state.files()[0];
        assert_eq!((file.added, file.removed), (0, 0));
        assert_eq!(file.changes, 1);
        assert!(!file.added_stated() && !file.removed_stated());
    }

    #[test]
    fn the_why_beside_a_file_is_the_last_thing_the_model_said_before_changing_it() {
        let state = SessionState::replay(&[
            Event::AssistantMessage {
                text: "Adding the etag header.\nThen the cache lookup.".to_owned(),
                agent: None,
            },
            changed("src/fetch.rs", Some(9), Some(0)),
            Event::AssistantMessage {
                text: "  Short-circuiting the 304 path.  ".to_owned(),
                agent: None,
            },
            changed("src/cache.rs", Some(2), Some(0)),
        ]);

        assert_eq!(
            state.files()[1].why.as_deref(),
            Some("Short-circuiting the 304 path."),
            "the sentence beside a file was neither its first line nor trimmed"
        );
        assert_eq!(
            state.files()[0].why.as_deref(),
            Some("Adding the etag header."),
            "only the first line of a message belongs on one line beside a file"
        );
    }

    /// The pane redraws as the session runs, so a file changed twice carries
    /// the explanation of the change the operator has just watched.
    #[test]
    fn a_file_changed_again_takes_the_newer_explanation() {
        let state = SessionState::replay(&[
            Event::AssistantMessage {
                text: "Adding the etag header.".to_owned(),
                agent: None,
            },
            changed("src/fetch.rs", Some(9), Some(0)),
            Event::AssistantMessage {
                text: "Short-circuiting the 304 path.".to_owned(),
                agent: None,
            },
            changed("src/fetch.rs", Some(4), Some(1)),
        ]);

        assert_eq!(
            state.files()[0].why.as_deref(),
            Some("Short-circuiting the 304 path.")
        );
    }

    /// A call and its end, made by `agent`, that changed `path`.
    fn edited_by(agent: Option<&str>, id: &str, path: &str) -> [Event; 3] {
        [
            Event::ToolCallStart {
                id: ToolCallId::new(id),
                name: "Edit".to_owned(),
                input: String::new(),
                summary: None,
                agent: agent.map(AgentId::new),
                touches: Vec::new(),
            },
            Event::ToolCallEnd {
                id: ToolCallId::new(id),
                name: "Edit".to_owned(),
                input: String::new(),
                output: String::new(),
                bytes: 0,
                outcome: ToolOutcome::Ok,
                summary: None,
                exit_code: None,
                error: None,
                command: None,
                untrimmed: None,
                decided: None,
                images: Vec::new(),
            },
            changed(path, Some(1), Some(1)),
        ]
    }

    /// Two agents at work at once: each file's why is what the agent that
    /// changed it said last, never the other's words that happened to land
    /// in between.
    #[test]
    fn the_why_beside_a_file_is_what_the_agent_that_changed_it_said() {
        let said = |text: &str, agent: Option<&str>| Event::AssistantMessage {
            text: text.to_owned(),
            agent: agent.map(AgentId::new),
        };
        let mut events = vec![
            said("Fixing the session's header.", None),
            said("Let me check how eviction is triggered.", Some("toolu_a")),
        ];
        events.extend(edited_by(None, "t1", "src/fetch.rs"));
        events.push(said("Evicting on write, not on read.", Some("toolu_a")));
        events.extend(edited_by(Some("toolu_a"), "t2", "src/cache.rs"));
        let state = SessionState::replay(&events);

        let why = |at: usize| state.files()[at].why.as_deref();
        assert_eq!(why(0), Some("Fixing the session's header."));
        assert_eq!(why(1), Some("Evicting on write, not on read."));
        assert_eq!(
            state.last_assistant(),
            Some("Fixing the session's header."),
            "a sub-agent's words were taken for the session's reply"
        );
        assert_eq!(state.assistant_messages(), 1);
    }

    /// A sub-agent's message never streams, so it does not finish the reply
    /// the session is streaming.
    #[test]
    fn a_sub_agents_message_leaves_the_sessions_streaming_reply_alone() {
        let state = SessionState::replay(&[
            Event::AssistantDelta {
                text: "Reading fetch".to_owned(),
            },
            Event::AssistantMessage {
                text: "Found it.".to_owned(),
                agent: Some(AgentId::new("toolu_a")),
            },
        ]);
        assert_eq!(state.pending_assistant(), "Reading fetch");
    }

    /// A sub-agent that said nothing before editing a file the session had
    /// explained leaves the explanation where it was.
    #[test]
    fn a_file_changed_again_with_nothing_said_keeps_the_explanation_it_had() {
        let mut events = vec![Event::AssistantMessage {
            text: "Adding the etag header.".to_owned(),
            agent: None,
        }];
        events.extend(edited_by(None, "t1", "src/fetch.rs"));
        events.extend(edited_by(Some("toolu_a"), "t2", "src/fetch.rs"));
        let state = SessionState::replay(&events);

        assert_eq!(state.files()[0].changes, 2);
        assert_eq!(
            state.files()[0].why.as_deref(),
            Some("Adding the etag header.")
        );
    }

    #[test]
    fn a_file_changed_before_the_model_said_anything_has_no_why_invented_for_it() {
        let state = SessionState::replay(&[changed("src/fetch.rs", Some(1), Some(1))]);
        assert_eq!(state.files()[0].why, None);
    }

    /// A report that names no window says only whether the plan is spending
    /// beyond its fee; the levels last reported still stand.
    #[test]
    fn a_report_of_overage_alone_keeps_the_levels_before_it() {
        use crate::event::{UsageWindow, UsageWindows};
        let level = Some(UsageWindow {
            utilization: 0.97,
            resets_at: Some(1_789_779_600),
        });
        let mut state = SessionState::new();
        state.apply(&Event::UsageWindows(UsageWindows {
            five_hour: level,
            seven_day: None,
            using_overage: false,
            overage: crate::event::Overage::Unreported,
        }));

        state.apply(&Event::UsageWindows(UsageWindows {
            five_hour: None,
            seven_day: None,
            using_overage: true,
            overage: crate::event::Overage::Unreported,
        }));

        assert_eq!(
            state.usage_windows().copied(),
            Some(UsageWindows {
                five_hour: level,
                seven_day: None,
                using_overage: true,
                overage: crate::event::Overage::Unreported,
            })
        );
    }

    /// Whether extra usage is allowed is a standing answer: a later report that
    /// does not say leaves it, and one that does replaces it.
    #[test]
    fn what_was_said_about_extra_usage_stands_until_the_backend_says_otherwise() {
        use crate::event::{Overage, OverageRefusal, UsageWindows};
        let report = |overage| {
            Event::UsageWindows(UsageWindows {
                five_hour: None,
                seven_day: None,
                using_overage: false,
                overage,
            })
        };
        let mut state = SessionState::new();
        state.apply(&report(Overage::Refused(OverageRefusal::OutOfCredits)));
        state.apply(&report(Overage::Unreported));
        assert_eq!(
            state.usage_windows().map(|windows| windows.overage),
            Some(Overage::Refused(OverageRefusal::OutOfCredits))
        );

        state.apply(&report(Overage::Allowed));
        assert_eq!(
            state.usage_windows().map(|windows| windows.overage),
            Some(Overage::Allowed)
        );
    }

    #[test]
    fn the_usage_windows_a_session_shows_are_the_last_ones_reported() {
        use crate::event::{UsageWindow, UsageWindows};

        let mut state = SessionState::new();
        assert_eq!(
            state.usage_windows(),
            None,
            "a session invented a usage window nobody reported"
        );

        for used in [0.14, 0.15] {
            state.apply(&Event::UsageWindows(UsageWindows {
                five_hour: Some(UsageWindow {
                    utilization: used,
                    resets_at: Some(1_789_779_600),
                }),
                seven_day: Some(UsageWindow {
                    utilization: 0.36,
                    resets_at: Some(1_790_118_000),
                }),
                using_overage: false,
                overage: crate::event::Overage::Unreported,
            }));
        }

        let windows = state.usage_windows().expect("two reports arrived");
        assert_eq!(
            windows.five_hour.map(|w| w.utilization),
            Some(0.15),
            "two reports of the same window were added together"
        );
        assert_eq!(
            windows.five_hour.and_then(|w| w.resets_at),
            Some(1_789_779_600)
        );
        assert!(!windows.using_overage);
    }

    fn context(tokens: u64) -> Event {
        Event::Context(crate::event::Context {
            tokens,
            model: "opus-5".to_owned(),
            window: Some(1_000_000),
        })
    }

    #[test]
    fn a_session_that_has_sent_nothing_has_no_context() {
        assert_eq!(SessionState::new().context(), None);
    }

    fn compacted(after: Option<u64>) -> Event {
        Event::Compacted {
            trigger: CompactTrigger::Manual,
            before: Some(150_000),
            after,
        }
    }

    /// A compaction shrinks the next prompt, and the fold follows it down:
    /// the context is the last request's, never the largest one's.
    #[test]
    fn the_context_is_the_last_requests_even_when_it_shrank() {
        let state =
            SessionState::replay(&[context(150_000), compacted(Some(4_282)), context(20_000)]);
        assert_eq!(state.context().map(|c| c.tokens), Some(20_000));
        assert!(!state.context_is_a_floor());
    }

    /// Between a compaction and the next request, the size the backend says
    /// the conversation shrank to is all there is: a floor, on the model and
    /// window the last request measured, and never the size it had before.
    #[test]
    fn a_compacted_context_is_the_size_it_shrank_to_until_the_next_request() {
        let state = SessionState::replay(&[context(150_000), compacted(Some(4_282))]);
        let context = state.context().expect("the compaction said what it left");
        assert_eq!(context.tokens, 4_282);
        assert_eq!(context.model, "opus-5");
        assert_eq!(context.window, Some(1_000_000));
        assert!(state.context_is_a_floor());
    }

    /// A compaction that does not say what it left leaves no figure: the
    /// last one is of a conversation the model no longer has.
    #[test]
    fn a_compaction_that_says_nothing_of_what_it_left_leaves_no_context() {
        let state = SessionState::replay(&[context(150_000), compacted(None)]);
        assert_eq!(state.context(), None);
        assert!(!state.context_is_a_floor());

        let state = SessionState::replay(&[context(150_000), compacted(None), context(9_000)]);
        assert_eq!(state.context().map(|c| c.tokens), Some(9_000));
    }

    /// With no request before it there is no model or window to put a floor
    /// on, and a size alone would say nothing the next request will not.
    #[test]
    fn a_compaction_before_any_request_leaves_no_context() {
        let state = SessionState::replay(&[compacted(Some(4_282))]);
        assert_eq!(state.context(), None);
    }

    #[test]
    fn a_cleared_conversation_after_a_compaction_has_no_floor() {
        let state =
            SessionState::replay(&[context(150_000), compacted(Some(4_282)), Event::Cleared]);
        assert_eq!(state.context(), None);
        assert!(!state.context_is_a_floor());
    }

    #[test]
    fn a_cleared_conversation_has_no_context_until_its_first_request() {
        let state = SessionState::replay(&[context(150_000), Event::Cleared]);
        assert_eq!(state.context(), None);

        let state = SessionState::replay(&[context(150_000), Event::Cleared, context(9_000)]);
        assert_eq!(state.context().map(|c| c.tokens), Some(9_000));
    }

    fn before_a_clear() -> Vec<Event> {
        vec![
            prompt(),
            start("t1", "Bash", None),
            end("t1", "Bash"),
            Event::AgentSpawn {
                id: "a1".into(),
                parent: None,
                kind: None,
                label: "test-writer".to_owned(),
            },
            exit("a1", AgentOutcome::Failed),
            Event::Error {
                message: "rate limited".to_owned(),
                fatal: false,
            },
            Event::Titled {
                title: "Old work".to_owned(),
            },
            on_model("opus-5", 100, 10, Some(0.5)),
            on_model("haiku-4", 20, 2, Some(0.01)),
            Event::TurnEnded,
        ]
    }

    #[test]
    fn a_cleared_conversation_starts_the_session_over() {
        let mut events = before_a_clear();
        events.extend([
            Event::Cleared,
            prompt(),
            start("t2", "Read", None),
            on_model("sonnet-5", 7, 3, Some(0.02)),
            Event::TurnEnded,
        ]);
        let state = SessionState::replay(&events);

        assert_eq!(state.tools().started, 1);
        assert_eq!(state.tools().by_name.get("Bash"), None);
        assert_eq!(state.agents_spawned(), 0);
        assert_eq!(state.agents_failed(), 0);
        assert_eq!(state.errors(), 0);
        assert_eq!(state.title(), None);
        assert_eq!(state.user_messages(), 1);
        assert_eq!(state.turns().len(), 1);
        assert_eq!(state.turns()[0].number, 1);
        let models: Vec<&str> = state
            .totals()
            .tokens_by_model
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(models, ["sonnet-5"]);
        assert!((state.totals().reported_cost_usd - 0.02).abs() < 1e-9);

        let before = SessionState::replay(&before_a_clear());
        assert_eq!(before.tools().started, 1);
        assert_eq!(before.agents_failed(), 1);
        assert_eq!(before.errors(), 1);
        assert_eq!(before.title(), Some("Old work"));
        assert_eq!(before.totals().tokens_by_model.len(), 2);
    }

    #[test]
    fn what_the_account_says_survives_a_clear() {
        let window = UsageWindow {
            utilization: 0.4,
            resets_at: None,
        };
        let state = SessionState::replay(&[
            Event::UsageWindows(UsageWindows {
                five_hour: Some(window),
                seven_day: None,
                using_overage: false,
                overage: crate::event::Overage::Unreported,
            }),
            Event::ModeSelected { mode: Mode::Plan },
            Event::Cleared,
        ]);
        assert!(state.usage_windows().is_some());
        assert_eq!(state.mode(), Some(Mode::Plan));
    }

    /// What the backend offered once, at the start — its models, its commands
    /// and its servers — is not said again after a clear, so a clear that
    /// dropped it would leave the model picker empty for the rest of the
    /// session; nor is how the account is billed.
    #[test]
    fn the_lists_and_the_billing_the_backend_gave_once_survive_a_clear() {
        let model = |id: &str| ModelOption {
            id: id.to_owned(),
            name: None,
            description: None,
            resolves_to: None,
            auto_mode: None,
            effort_levels: None,
        };
        let command = SlashCommand {
            name: "review".to_owned(),
            description: "Review a change".to_owned(),
            argument_hint: None,
            mid_prompt: false,
        };
        let server = McpServer {
            name: "docs".to_owned(),
            status: crate::event::McpStatus::Connected,
            source: None,
            tools: vec!["search".to_owned()],
            scope: None,
            error: None,
            endpoint: None,
            reports_as: None,
        };
        let state = SessionState::replay(&[
            Event::Models {
                models: vec![model("opus"), model("haiku")],
            },
            Event::Commands {
                commands: vec![command.clone()],
            },
            Event::McpServers {
                servers: vec![server.clone()],
            },
            Event::Billing {
                billing: Billing::Metered,
            },
            prompt(),
            Event::TurnEnded,
            Event::Cleared,
        ]);

        assert_eq!(
            state
                .models()
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            ["opus", "haiku"]
        );
        assert_eq!(state.commands(), [command]);
        assert_eq!(state.mcp_servers(), [server]);
        assert_eq!(state.billing(), Some(Billing::Metered));
    }

    /// The command that typed the clear is still a turn when the reset
    /// arrives, and its end is not a turn of the conversation that follows.
    #[test]
    fn the_turn_that_typed_a_clear_is_not_a_turn_of_the_new_conversation() {
        let state = SessionState::replay(&[
            prompt(),
            Event::TurnEnded,
            Event::UserMessage {
                text: "/clear".to_owned(),
            },
            Event::Cleared,
            Event::TurnEnded,
            prompt(),
            Event::TurnEnded,
        ]);
        assert_eq!(state.turns().len(), 1);
        assert_eq!(state.turns()[0].number, 1);
        assert_eq!(state.user_messages(), 1);
    }

    #[test]
    fn a_compaction_between_turns_numbers_the_next_turn_on() {
        let mut events = Vec::new();
        for _ in 0..3 {
            events.extend([prompt(), Event::TurnEnded]);
        }
        events.extend([
            Event::UserMessage {
                text: "/compact".to_owned(),
            },
            Event::CompactionStarted,
            Event::CompactionEnded,
            Event::Compacted {
                trigger: CompactTrigger::Manual,
                before: Some(9_000),
                after: Some(1_000),
            },
            Event::TurnEnded,
            prompt(),
            Event::TurnEnded,
        ]);
        let state = SessionState::replay(&events);
        let numbers: Vec<u64> = state.turns().iter().map(|turn| turn.number).collect();
        assert_eq!(numbers, [1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_question_and_a_sub_agent_in_flight_at_a_clear_are_not_dropped() {
        let state = SessionState::replay(&[
            Event::AgentSpawn {
                id: "a1".into(),
                parent: None,
                kind: None,
                label: "worker".to_owned(),
            },
            asked("t9"),
            Event::Cleared,
        ]);
        assert_eq!(state.pending_permissions().len(), 1);
        assert_eq!(state.running_agents().len(), 1);
    }

    fn said(text: &str) -> Event {
        Event::UserMessage {
            text: text.to_owned(),
        }
    }

    fn titled(title: &str) -> Event {
        Event::Titled {
            title: title.to_owned(),
        }
    }

    fn suggested(text: &str) -> Event {
        Event::PromptSuggested {
            text: text.to_owned(),
        }
    }

    #[test]
    fn the_newest_suggestion_after_a_turn_is_kept_until_the_next_prompt() {
        let mut state = SessionState::replay(&[
            said("fix the bug"),
            Event::TurnEnded,
            suggested("run the tests"),
            suggested("run the tests and commit"),
        ]);
        assert_eq!(state.suggestion(), Some("run the tests and commit"));

        state.apply(&said("run the tests and commit"));
        assert_eq!(state.suggestion(), None);
    }

    #[test]
    fn a_suggestion_is_dropped_by_a_turn_the_backend_starts_on_its_own_and_by_a_clear() {
        let woken = SessionState::replay(&[
            said("fix the bug"),
            Event::TurnEnded,
            suggested("run the tests"),
            Event::AssistantDelta {
                text: "The agent finished.".to_owned(),
            },
        ]);
        assert_eq!(woken.suggestion(), None);

        let cleared =
            SessionState::replay(&[said("fix it"), Event::TurnEnded, suggested("commit")]);
        let mut cleared = cleared;
        cleared.apply(&Event::Cleared);
        assert_eq!(cleared.suggestion(), None);
    }

    /// A side question's answer is kept beside the conversation, never in
    /// it: it opens no turn, counts no prompt and captions nothing, and a
    /// clear leaves the conversation after it with none.
    #[test]
    fn a_side_answer_is_kept_beside_the_conversation_until_a_clear() {
        use crate::event::SideAnswer;
        let aside = |question: &str, answer: SideAnswer| Event::SideAnswered {
            question: question.to_owned(),
            answer,
        };
        let mut state = SessionState::replay(&[
            said("fix the bug"),
            aside("which file?", SideAnswer::Said("src/lib.rs".to_owned())),
            Event::TurnEnded,
            aside("why?", SideAnswer::Unanswered("No answer.".to_owned())),
        ]);
        assert_eq!(
            state.asides(),
            [
                (
                    "which file?".to_owned(),
                    SideAnswer::Said("src/lib.rs".to_owned())
                ),
                (
                    "why?".to_owned(),
                    SideAnswer::Unanswered("No answer.".to_owned())
                ),
            ]
        );
        assert_eq!(state.turns().len(), 1, "the asides opened no turn");
        assert_eq!(state.caption(), Some("fix the bug".to_owned()));
        assert!(
            !state.turn_running(),
            "an answer after the turn starts none"
        );
        state.apply(&Event::Cleared);
        assert!(state.asides().is_empty());
    }

    #[test]
    fn a_suggestion_that_arrives_while_a_turn_runs_is_not_kept() {
        let state = SessionState::replay(&[said("fix the bug"), suggested("run the tests")]);
        assert_eq!(state.suggestion(), None);
    }

    #[test]
    fn a_suggestion_is_no_part_of_the_conversation() {
        let ended = SessionState::replay(&[said("fix the bug"), Event::TurnEnded]);
        let mut suggested_after = ended.clone();
        suggested_after.apply(&suggested("run the tests"));
        // A turn's end said again after the suggestion is still said again.
        suggested_after.apply(&Event::TurnEnded);

        assert_eq!(suggested_after.turns(), ended.turns());
        assert_eq!(suggested_after.user_messages(), 1);
        assert_eq!(suggested_after.caption().as_deref(), Some("fix the bug"));
    }

    #[test]
    fn a_session_nobody_has_spoken_in_has_no_caption() {
        assert_eq!(SessionState::new().caption(), None);
    }

    #[test]
    fn an_untitled_session_is_captioned_by_the_first_line_of_its_first_prompt() {
        let state = SessionState::replay(&[
            said("\n  Fix the   retry\tloop\nin catalog/fetch.ts"),
            Event::TurnEnded,
            said("now the tests"),
        ]);

        assert_eq!(state.caption().as_deref(), Some("Fix the retry loop"));
    }

    #[test]
    fn a_prompt_that_reached_no_backend_is_no_turn_no_prompt_and_no_caption() {
        let unsent = Event::PromptNotSent {
            text: "hello".to_owned(),
            why: None,
        };
        let mut state = SessionState::replay(std::slice::from_ref(&unsent));
        state.apply(&Event::SessionLeft);

        assert_eq!(state.caption(), None);
        assert_eq!(state.user_messages(), 0);
        assert!(!state.turn_running());
        assert!(state.turns().is_empty());

        let later = SessionState::replay(&[unsent, said("fix the retry loop")]);
        assert_eq!(later.caption().as_deref(), Some("fix the retry loop"));
        assert_eq!(later.user_messages(), 1);
    }

    fn undelivered(text: &str) -> Event {
        Event::PromptUndelivered {
            text: text.to_owned(),
            why: "the subprocess has gone".to_owned(),
        }
    }

    /// The prompts each ended turn was opened by, oldest first.
    fn turn_prompts(state: &SessionState) -> Vec<Option<&str>> {
        state
            .turns()
            .iter()
            .map(|turn| turn.prompt.as_deref())
            .collect()
    }

    /// A prompt kept as sent because something was folded in after it, and
    /// then said to have reached no backend, leaves the session as one kept
    /// as never sent in its place would — no turn, no caption, and what
    /// opening a turn put by, the error that ended the process and the
    /// backend's guess at the next prompt, as it was — but for counting it
    /// among the prompts the operator sent.
    #[test]
    fn a_prompt_kept_as_sent_that_reached_no_backend_folds_as_one_never_sent() {
        let before = [
            suggested("add a test"),
            Event::Error {
                message: "the CLI left".to_owned(),
                fatal: true,
            },
        ];
        let mode = Event::ModeSelected { mode: Mode::Plan };
        let kept: Vec<Event> = before
            .iter()
            .cloned()
            .chain([said("two"), mode.clone(), undelivered("two")])
            .collect();
        let unsent: Vec<Event> = before
            .iter()
            .cloned()
            .chain([
                Event::PromptNotSent {
                    text: "two".to_owned(),
                    why: None,
                },
                mode,
            ])
            .collect();
        let mut state = SessionState::replay(&kept);
        let mut never_sent = SessionState::replay(&unsent);
        never_sent.user_messages = 1;
        never_sent.undelivered_prompts = 1;

        assert_eq!(state, never_sent);
        assert!(!state.turn_running(), "a turn nobody started runs");
        assert_eq!(state.caption(), None);
        state.apply(&said("three"));
        state.apply(&Event::TurnEnded);
        assert_eq!(turn_prompts(&state), [Some("three")]);
    }

    /// A prompt that joined a turn already running takes nothing of it with
    /// it when it turns out never to have reached the backend: the turn
    /// runs on, captioned by the prompt that opened it.
    #[test]
    fn a_prompt_that_joined_a_running_turn_and_reached_no_backend_leaves_it_running() {
        let mut state = SessionState::replay(&[
            said("one"),
            Event::AssistantDelta {
                text: "On it".to_owned(),
            },
            said("two"),
            Event::ModeSelected { mode: Mode::Plan },
            undelivered("two"),
        ]);

        assert!(state.turn_running(), "the turn one opened was stopped");
        assert_eq!(state.user_messages(), 2, "the operator sent both");
        state.apply(&Event::TurnEnded);
        assert_eq!(turn_prompts(&state), [Some("one")]);
    }

    /// A turn the session's own agent was heard at work in after a prompt
    /// opened it is one the backend started of itself where that prompt
    /// reached it not: it runs on, captioned by no prompt.
    #[test]
    fn a_turn_the_agent_was_heard_in_runs_on_without_the_prompt_that_reached_no_backend() {
        let mut state = SessionState::replay(&[
            said("two"),
            Event::ModeSelected { mode: Mode::Plan },
            Event::AssistantDelta {
                text: "The tests finished".to_owned(),
            },
            undelivered("two"),
        ]);

        assert!(state.turn_running());
        assert_eq!(state.caption(), None);
        state.apply(&Event::TurnEnded);
        assert_eq!(turn_prompts(&state), [None]);
    }

    /// Of two prompts kept in one turn, the first reaching no backend leaves
    /// the turn to the second, which opens and captions it; both reaching
    /// none leave no turn at all.
    #[test]
    fn the_next_prompt_of_a_turn_opens_it_where_the_one_before_reached_no_backend() {
        let kept = [
            said("two"),
            Event::ModeSelected { mode: Mode::Plan },
            said("three"),
            Event::ModeSelected { mode: Mode::Ask },
            undelivered("two"),
        ];
        let mut state = SessionState::replay(&kept);

        assert!(state.turn_running(), "three's turn was taken with two");
        assert_eq!(state.caption().as_deref(), Some("three"));
        let mut neither = state.clone();
        state.apply(&Event::TurnEnded);
        assert_eq!(turn_prompts(&state), [Some("three")]);

        neither.apply(&undelivered("three"));
        assert!(!neither.turn_running());
        assert_eq!(neither.caption(), None);
        assert_eq!(neither.user_messages(), 2, "the operator sent both");
    }

    /// A turn that has ended is history: a prompt of it said afterwards to
    /// have reached no backend changes nothing of it, nor anything else.
    #[test]
    fn a_prompt_said_undelivered_after_its_turn_ended_rewrites_nothing() {
        let ended = [said("two"), Event::TurnEnded];
        let state = SessionState::replay(ended.iter().chain([&undelivered("two")]));

        assert_eq!(state, SessionState::replay(&ended));
        assert_eq!(turn_prompts(&state), [Some("two")]);
    }

    /// Said for a prompt the running turn never took, it changes nothing.
    #[test]
    fn a_prompt_said_undelivered_that_was_never_folded_in_changes_nothing() {
        let running = [said("one"), Event::ModeSelected { mode: Mode::Plan }];
        let state = SessionState::replay(running.iter().chain([&undelivered("two")]));

        assert_eq!(state, SessionState::replay(&running));
    }

    /// Of a turn's prompts alike in their words, the one that reached no
    /// backend is the newest — the shell says so of the last it sent — and
    /// the oldest goes on captioning the turn and the session.
    #[test]
    fn the_prompt_that_reached_no_backend_is_the_newest_of_its_words() {
        let mut state = SessionState::replay(&[
            said("continue"),
            said("also fix the test"),
            said("continue"),
            Event::ModeSelected { mode: Mode::Plan },
            undelivered("continue"),
        ]);
        state.apply(&Event::TurnEnded);
        assert_eq!(turn_prompts(&state), [Some("continue")]);

        let state =
            SessionState::replay(&[said("go"), said("stop"), said("go"), undelivered("go")]);
        assert_eq!(state.caption().as_deref(), Some("go"));
    }

    /// The prompt `text` kept as never sent.
    fn never_sent(text: &str) -> Event {
        Event::PromptNotSent {
            text: text.to_owned(),
            why: None,
        }
    }

    /// The turn that typed a clear, ended with nothing sent or spent after
    /// the clear but a prompt that reached no backend, is no turn of the new
    /// conversation, as with that prompt kept as never sent: live, and read
    /// back from the clear.
    #[test]
    fn a_clears_turn_with_only_a_prompt_that_reached_no_backend_after_it_is_no_turn() {
        let kept = [
            said("/clear"),
            Event::Cleared,
            said("two"),
            Event::Looked,
            undelivered("two"),
            Event::TurnEnded,
        ];
        let unsent = [
            said("/clear"),
            Event::Cleared,
            never_sent("two"),
            Event::Looked,
            Event::TurnEnded,
        ];

        assert_eq!(turn_prompts(&SessionState::replay(&unsent)), []);
        assert_eq!(turn_prompts(&SessionState::replay(&kept)), []);
        assert_eq!(turn_prompts(&SessionState::replay(&kept[1..])), []);
    }

    /// An end said again after a prompt that reached no backend, with only
    /// the operator looking between, is still the end before said again,
    /// as with that prompt kept as never sent; and a session left before
    /// such a prompt reads as left.
    #[test]
    fn an_end_said_again_past_a_prompt_that_reached_no_backend_is_no_second_turn() {
        let unsent = [
            said("one"),
            Event::TurnEnded,
            never_sent("two"),
            Event::Looked,
        ];
        let kept = [
            said("one"),
            Event::TurnEnded,
            said("two"),
            Event::Looked,
            undelivered("two"),
        ];
        let late_end = |events: &[Event]| {
            let mut state = SessionState::replay(events);
            state.apply(&Event::TurnEnded);
            state.turns().len()
        };

        assert_eq!(late_end(&unsent), 1);
        assert_eq!(late_end(&kept), 1, "the late end made a turn");

        let left = [
            said("one"),
            Event::SessionLeft,
            said("two"),
            undelivered("two"),
        ];
        assert!(
            SessionState::replay(&left).left(),
            "the session reads as not left"
        );
    }

    #[test]
    fn the_backends_latest_title_captions_the_session_over_the_first_prompt() {
        let state = SessionState::replay(&[
            said("fix it"),
            titled("Interstellar objects in catalog"),
            titled("Interstellar objects search"),
        ]);

        assert_eq!(
            state.caption().as_deref(),
            Some("Interstellar objects search")
        );
    }

    #[test]
    fn a_title_or_prompt_of_nothing_but_whitespace_is_no_caption() {
        assert_eq!(SessionState::replay(&[said(" \n\t")]).caption(), None);
        assert_eq!(
            SessionState::replay(&[titled("  "), said("Etag support")])
                .caption()
                .as_deref(),
            Some("Etag support")
        );
    }

    /// Folding is a function of the events alone: the same events folded in
    /// two runs, into a state that has already folded the first of them,
    /// land where folding them all in one does.
    #[test]
    fn folding_events_in_two_runs_lands_where_folding_them_in_one_does() {
        let events = vec![
            Event::UserMessage {
                text: "add etags".to_owned(),
            },
            usage(1_000, 100, Some(0.04)),
            Event::TurnEnded,
            Event::UserMessage {
                text: "and the tests".to_owned(),
            },
            usage(500, 50, None),
        ];
        let (first, second) = events.split_at(3);
        let mut state = SessionState::replay(first);
        for event in second {
            state.apply(event);
        }

        assert_eq!(state, SessionState::replay(&events));
        assert_eq!(state.turns().len(), 1);
        assert_eq!(state.totals().records, 2);
    }

    fn prompt() -> Event {
        Event::UserMessage {
            text: "go on".to_owned(),
        }
    }

    /// A usage record with cache traffic in it, so that a turn's tokens are
    /// seen to count every kind, as the session's total does.
    fn cached(input: u64, output: u64, cache_read: u64, cache_write: u64) -> Event {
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
    }

    fn five_hour(used: f64, resets_at: Option<u64>) -> Event {
        Event::UsageWindows(UsageWindows {
            five_hour: Some(UsageWindow {
                utilization: used,
                resets_at,
            }),
            seven_day: None,
            using_overage: false,
            overage: crate::event::Overage::Unreported,
        })
    }

    const RESET: Option<u64> = Some(1_789_779_600);

    #[test]
    fn each_turn_counts_only_the_tokens_it_spent() {
        // Turn one: 1 200 + 300 + 8 000 + 500 = 10 000 and 20 + 5 = 25, so
        // 10 025. Turn two: 40 + 7 + 9 000 = 9 047. Summed by hand, not by
        // the fold: the session's total is 19 072 and neither turn is it.
        let state = SessionState::replay(&[
            prompt(),
            cached(1_200, 300, 8_000, 500),
            cached(20, 5, 0, 0),
            Event::TurnEnded,
            prompt(),
            cached(40, 7, 9_000, 0),
            Event::TurnEnded,
        ]);

        let turns = state.turns();
        assert_eq!(turns.len(), 2);
        assert_eq!((turns[0].number, turns[0].tokens), (1, Some(10_025)));
        assert_eq!((turns[1].number, turns[1].tokens), (2, Some(9_047)));
        assert_eq!(state.totals().tokens(), 19_072);
    }

    /// A turn no usage record landed in — interrupted, or failed before the
    /// first message — has no token figure, which is not the same as one
    /// that reported spending none: a record of no tokens that states a
    /// cost, here one of nothing.
    #[test]
    fn a_turn_nothing_reported_usage_for_has_no_token_figure() {
        let state = SessionState::replay(&[
            prompt(),
            cached(100, 10, 0, 0),
            Event::TurnEnded,
            prompt(),
            Event::TurnEnded,
            prompt(),
            usage(0, 0, Some(0.0)),
            Event::TurnEnded,
        ]);
        let tokens: Vec<Option<u64>> = state.turns().iter().map(|turn| turn.tokens).collect();
        assert_eq!(tokens, [Some(110), None, Some(0)]);
    }

    /// A total that has reached the largest count there is stays there, so
    /// what a later turn added cannot be told from it; that turn has no
    /// token figure rather than a zero nothing measured.
    #[test]
    fn a_turn_after_the_total_is_pinned_at_its_largest_has_no_token_figure() {
        let state = SessionState::replay(&[
            prompt(),
            cached(u64::MAX, 0, 0, 0),
            Event::TurnEnded,
            prompt(),
            cached(1_000, 0, 0, 0),
            Event::TurnEnded,
        ]);

        let tokens: Vec<Option<u64>> = state.turns().iter().map(|turn| turn.tokens).collect();
        assert_eq!(tokens, [None, None]);
    }

    /// Whether a turn's tokens were measured is decided over the same span
    /// its tokens are counted over: from the prompt that opened it where the
    /// fold saw one, and from the end of the turn before where it did not.
    #[test]
    fn a_turns_tokens_are_measured_over_the_span_they_are_counted_over() {
        let state = SessionState::replay(&[
            prompt(),
            Event::TurnEnded,
            cached(30, 0, 0, 0),
            Event::TurnEnded,
            cached(20, 0, 0, 0),
            prompt(),
            Event::TurnEnded,
        ]);
        let tokens: Vec<Option<u64>> = state.turns().iter().map(|turn| turn.tokens).collect();
        assert_eq!(tokens, [None, Some(30), None]);
    }

    #[test]
    fn a_reply_left_half_streamed_by_its_turn_is_not_the_start_of_the_next() {
        let state = SessionState::replay(&[
            prompt(),
            Event::AssistantDelta {
                text: "Hello wor".to_owned(),
            },
            Event::TurnEnded,
            prompt(),
            Event::AssistantDelta {
                text: "New".to_owned(),
            },
        ]);
        assert_eq!(state.pending_assistant(), "New");

        let ended = SessionState::replay(&[
            prompt(),
            Event::AssistantDelta {
                text: "cut".to_owned(),
            },
            Event::Error {
                message: "the CLI exited".to_owned(),
                fatal: true,
            },
        ]);
        assert_eq!(ended.pending_assistant(), "");
    }

    #[test]
    fn an_agent_the_end_interrupted_does_not_also_complete() {
        let state = SessionState::replay(&[
            Event::AgentSpawn {
                id: "a1".into(),
                parent: None,
                kind: None,
                label: "review".to_owned(),
            },
            Event::Error {
                message: "the CLI exited".to_owned(),
                fatal: true,
            },
            Event::AgentExit {
                id: "a1".into(),
                outcome: AgentOutcome::Completed,
            },
        ]);

        assert_eq!(state.agents_spawned(), 1);
        assert_eq!(state.agents_interrupted(), 1);
        assert_eq!(state.agents_completed(), 0);
    }

    #[test]
    fn token_totals_stop_at_their_largest_value_rather_than_wrapping() {
        let huge = usage(u64::MAX, u64::MAX, None);
        let state = SessionState::replay(&[huge.clone(), huge]);

        assert_eq!(state.totals().input, u64::MAX);
        assert_eq!(state.totals().output, u64::MAX);
        assert_eq!(state.totals().tokens(), u64::MAX);
        assert_eq!(state.totals().records, 2);
    }

    /// A backend that says a turn ended twice in a row has ended one turn,
    /// so the second records no turn of its own. What makes it a repeat is
    /// that nothing came between the two: any event between them, a notice
    /// included, makes the second the end of a turn the fold did not see
    /// begin (see [`only_an_end_straight_after_an_end_is_a_repeat`]).
    #[test]
    fn a_turn_end_said_again_straight_after_an_end_records_no_turn() {
        let state = SessionState::replay(&[
            prompt(),
            usage(100, 0, None),
            Event::TurnEnded,
            Event::TurnEnded,
        ]);
        let turns: Vec<(u64, Option<u64>)> = state
            .turns()
            .iter()
            .map(|turn| (turn.number, turn.tokens))
            .collect();
        assert_eq!(turns, [(1, Some(100))]);
    }

    /// A queued prompt taken in is not something that happened in the
    /// conversation: it opens no turn, and an end said again after it is
    /// still the same end, as after the backend's word that a turn follows.
    #[test]
    fn a_queued_prompt_taken_in_opens_no_turn_and_counts_nothing() {
        let state = SessionState::replay(&[
            prompt(),
            usage(100, 0, None),
            Event::TurnEnded,
            Event::PromptTaken,
            Event::TurnEnded,
        ]);
        let turns: Vec<(u64, Option<u64>)> = state
            .turns()
            .iter()
            .map(|turn| (turn.number, turn.tokens))
            .collect();
        assert_eq!(turns, [(1, Some(100))]);
        assert!(!state.turn_running());
        assert_eq!(state.totals().tokens(), 100);
    }

    /// The same holds for an end said after a fatal error already ended the
    /// turn; and an end the fold never saw begin, with a reply before it, is
    /// a turn — a command the CLI answers itself sends no prompt.
    #[test]
    fn only_an_end_straight_after_an_end_is_a_repeat() {
        let state = SessionState::replay(&[
            prompt(),
            Event::Error {
                message: "the CLI exited".to_owned(),
                fatal: true,
            },
            Event::TurnEnded,
            Event::AssistantMessage {
                text: "## Context Usage".to_owned(),
                agent: None,
            },
            Event::TurnEnded,
            Event::TurnEnded,
        ]);
        assert_eq!(state.turns().len(), 2, "{:?}", state.turns());
    }

    /// The backend starts a turn of its own when a background sub-agent or
    /// command it was told of ends: no prompt opens it, and the agent's words
    /// and calls are the first anyone hears of it. A sub-agent still working
    /// after the turn ended is not that turn.
    #[test]
    fn the_agent_answering_after_its_turn_ended_with_no_prompt_is_a_turn_running() {
        let mut state = SessionState::replay(&[prompt(), cached(100, 10, 0, 0), Event::TurnEnded]);
        state.apply(&Event::AssistantMessage {
            text: "still reviewing".to_owned(),
            agent: Some(AgentId::new("toolu_a")),
        });
        assert!(!state.turn_running(), "a sub-agent's words opened a turn");

        state.apply(&cached(50, 0, 0, 0));
        state.apply(&Event::AssistantDelta {
            text: "The review".to_owned(),
        });
        assert!(state.turn_running(), "the agent answers and nothing runs");

        state.apply(&cached(0, 20, 0, 0));
        state.apply(&Event::TurnEnded);
        assert!(!state.turn_running());
        let turns: Vec<(u64, Option<u64>)> = state
            .turns()
            .iter()
            .map(|turn| (turn.number, turn.tokens))
            .collect();
        assert_eq!(turns, [(1, Some(110)), (2, Some(70))]);

        for opens in [
            Event::AssistantMessage {
                text: "done".to_owned(),
                agent: None,
            },
            Event::ToolCallStart {
                id: ToolCallId::new("t9"),
                name: "Read".to_owned(),
                input: "{}".to_owned(),
                summary: None,
                agent: None,
                touches: Vec::new(),
            },
        ] {
            let mut state = SessionState::replay(&[prompt(), Event::TurnEnded]);
            state.apply(&opens);
            assert!(state.turn_running(), "{opens:?} opened no turn");
        }
    }

    /// A `!` command is the operator's, not the agent's: run between turns
    /// it is no turn, and the prompt after it opens one of its own.
    #[test]
    fn an_operators_command_between_turns_opens_no_turn() {
        let mut state = SessionState::replay(&[prompt(), cached(100, 10, 0, 0), Event::TurnEnded]);
        state.apply(&start("op1", OPERATOR_SHELL, None));
        assert!(
            !state.turn_running(),
            "the operator's command opened a turn"
        );
        state.apply(&ended_ok("op1", OPERATOR_SHELL));
        assert!(!state.turn_running());

        state.apply(&cached(40, 0, 0, 0));
        state.apply(&prompt());
        state.apply(&cached(50, 5, 0, 0));
        state.apply(&Event::TurnEnded);
        let turns: Vec<(u64, Option<u64>)> = state
            .turns()
            .iter()
            .map(|turn| (turn.number, turn.tokens))
            .collect();
        assert_eq!(turns, [(1, Some(110)), (2, Some(55))]);
        assert!(!state.turn_running());
    }

    #[test]
    fn a_turn_still_running_has_no_record() {
        let state = SessionState::replay(&[prompt(), cached(100, 10, 0, 0)]);
        assert!(state.turns().is_empty(), "{:?}", state.turns());
    }

    #[test]
    fn what_a_turn_total_carried_beyond_its_messages_is_kept_apart_from_the_totals() {
        let counts = |input, output, cache_read, cache_write| TokenCounts {
            input,
            output,
            cache_read,
            cache_write,
            cache_write_1h: None,
        };
        let differs = |per_message, reported| Event::TurnTotalDiffers {
            per_message,
            reported,
            backend_session: Some("cli-session".to_owned()),
            unfinished: vec!["msg_1".to_owned()],
        };

        let state = SessionState::replay(&[
            differs(
                counts(38, 19_386, 1_832_928, 117_517),
                counts(40, 19_394, 1_950_998, 120_328),
            ),
            // A turn whose messages reported more than its total adds nothing:
            // there is nothing beyond the messages to account for.
            differs(counts(5, 5, 5, 5), counts(4, 4, 4, 4)),
        ]);

        assert_eq!(*state.beyond_messages(), counts(2, 8, 118_070, 2_811));
        assert_eq!(state.totals().tokens(), 0);
        assert_eq!(state.errors(), 0);
    }

    #[test]
    fn a_turn_keeps_the_first_prompt_the_operator_sent_in_it() {
        let state = SessionState::replay(&[
            said("fix the wrap"),
            cached(100, 10, 0, 0),
            said("and its test"),
            Event::TurnEnded,
            said("now the docs"),
            Event::TurnEnded,
        ]);
        let prompts: Vec<Option<&str>> = state
            .turns()
            .iter()
            .map(|turn| turn.prompt.as_deref())
            .collect();
        assert_eq!(prompts, [Some("fix the wrap"), Some("now the docs")]);
    }

    #[test]
    fn a_turn_no_prompt_of_the_operators_reached_keeps_none() {
        let state = SessionState::replay(&[
            prompt(),
            Event::TurnEnded,
            Event::AssistantMessage {
                text: "the build finished".to_owned(),
                agent: None,
            },
            Event::TurnEnded,
            Event::CommandsHanded {
                commands: vec!["ls".to_owned()],
                text: "I ran `ls`".to_owned(),
            },
            Event::TurnEnded,
        ]);
        let prompts: Vec<Option<&str>> = state
            .turns()
            .iter()
            .map(|turn| turn.prompt.as_deref())
            .collect();
        assert_eq!(prompts, [Some("go on"), None, None]);
    }

    #[test]
    fn the_first_turn_after_a_clear_keeps_the_prompt_sent_after_it() {
        let state = SessionState::replay(&[
            said("before"),
            Event::TurnEnded,
            said("/clear"),
            Event::Cleared,
            said("after"),
            cached(100, 10, 0, 0),
            Event::TurnEnded,
        ]);
        assert_eq!(state.turns().len(), 1);
        assert_eq!(state.turns()[0].prompt.as_deref(), Some("after"));
    }

    #[test]
    fn a_turn_a_fatal_error_ended_is_recorded_with_its_numbers() {
        let state = SessionState::replay(&[
            prompt(),
            cached(100, 10, 0, 0),
            Event::Error {
                message: "the CLI exited".to_owned(),
                fatal: true,
            },
        ]);
        assert_eq!(state.turns().len(), 1);
        assert_eq!(state.turns()[0].tokens, Some(110));
    }

    #[test]
    fn a_fatal_error_between_turns_closes_no_turn() {
        let state = SessionState::replay(&[
            prompt(),
            Event::TurnEnded,
            Event::Error {
                message: "the CLI exited".to_owned(),
                fatal: true,
            },
        ]);
        assert_eq!(state.turns().len(), 1, "{:?}", state.turns());
    }

    /// The window moved from 14 % to 15 % across turn two, and the turn is
    /// what it moved across. Turn one has no report before it, so it has no
    /// share rather than a share of everything reported so far.
    #[test]
    fn a_turns_window_share_is_what_the_window_moved_across_it() {
        let state = SessionState::replay(&[
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
            prompt(),
            five_hour(0.15, RESET),
            Event::TurnEnded,
        ]);
        let turns = state.turns();
        assert_eq!(turns[0].five_hour_share, None);
        let share = turns[1].five_hour_share.expect("both ends were reported");
        assert!((share - 0.01).abs() < 1e-9, "{share}");
    }

    /// Five turns as the `claude` CLI reported them live: a report at the end
    /// of a request, and only when the level moved a whole point. Turn one
    /// moved it 14 → 15 but nothing was reported before it; turn two
    /// 15 → 16 → 17; turn three 17 → 18; turn four made four requests and
    /// moved it under a point, so nothing was reported; turn five 18 → 19.
    /// The shares that are measured add up to the session's 15 → 19.
    #[test]
    fn several_reports_in_a_turn_measure_it_from_the_last_before_to_the_last_in_it() {
        let state = SessionState::replay(&[
            prompt(),
            cached(2, 88, 28_859, 0),
            five_hour(0.14, RESET),
            cached(2, 249, 117_066, 458),
            five_hour(0.15, RESET),
            Event::TurnEnded,
            prompt(),
            five_hour(0.16, RESET),
            five_hour(0.17, RESET),
            Event::TurnEnded,
            prompt(),
            five_hour(0.18, RESET),
            Event::TurnEnded,
            prompt(),
            cached(2, 90, 117_524, 427),
            Event::TurnEnded,
            prompt(),
            five_hour(0.19, RESET),
            Event::TurnEnded,
        ]);

        let shares: Vec<Option<u64>> = state
            .turns()
            .iter()
            .map(|turn| turn.five_hour_share.map(|s| (s * 100.0).round() as u64))
            .collect();
        assert_eq!(shares, [None, Some(2), Some(1), None, Some(1)]);
    }

    /// A session left at 14 % and taken up again while the account's other
    /// sessions took the window to 60 %: the first turn after it is not what
    /// moved the window those 46 points, and the level before it is a reading
    /// from a process that has stopped. Turns after a report of the new
    /// process's are measured again.
    #[test]
    fn a_session_says_it_was_left_until_anything_else_happens_in_it() {
        let mut state = SessionState::replay(&[prompt(), Event::SessionLeft]);
        assert!(state.left());
        state.apply(&Event::Looked);
        assert!(state.left(), "a look is the operator's, not the session's");
        state.apply(&prompt());
        assert!(!state.left());
        assert!(!SessionState::replay(&[prompt(), Event::TurnEnded]).left());
    }

    #[test]
    fn the_first_turn_after_the_session_was_left_is_not_measured_from_before_it() {
        let state = SessionState::replay(&[
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
            Event::SessionLeft,
            prompt(),
            five_hour(0.60, RESET),
            Event::TurnEnded,
            prompt(),
            five_hour(0.61, RESET),
            Event::TurnEnded,
        ]);
        let shares: Vec<Option<u64>> = state
            .turns()
            .iter()
            .map(|turn| turn.five_hour_share.map(|s| (s * 100.0).round() as u64))
            .collect();
        assert_eq!(shares, [None, None, Some(1)]);
    }

    /// The same for a turn the backend opened of itself after the session was
    /// taken up again, which is counted from where the last one ended, and
    /// across a clear typed before anything reported the window again.
    #[test]
    fn no_turn_after_the_session_was_left_is_measured_from_before_it() {
        let unprompted = SessionState::replay(&[
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
            Event::SessionLeft,
            Event::AssistantMessage {
                text: "done".to_owned(),
                agent: None,
            },
            five_hour(0.60, RESET),
            Event::TurnEnded,
        ]);
        assert_eq!(unprompted.turns()[1].five_hour_share, None);

        let cleared = SessionState::replay(&[
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
            Event::SessionLeft,
            Event::Cleared,
            Event::TurnEnded,
            prompt(),
            five_hour(0.60, RESET),
            Event::TurnEnded,
        ]);
        assert_eq!(
            cleared.turns().last().map(|turn| turn.five_hour_share),
            Some(None),
            "{:?}",
            cleared.turns()
        );
    }

    #[test]
    fn a_turn_the_window_was_not_reported_in_has_no_share() {
        let state = SessionState::replay(&[
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
            prompt(),
            cached(100, 10, 0, 0),
            Event::TurnEnded,
        ]);
        assert_eq!(
            state.turns()[1].five_hour_share,
            None,
            "a level nobody reported during the turn was read as its end"
        );
    }

    #[test]
    fn a_turn_that_heard_only_of_overage_has_no_share() {
        let state = SessionState::replay(&[
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
            prompt(),
            Event::UsageWindows(UsageWindows {
                five_hour: None,
                seven_day: None,
                using_overage: true,
                overage: crate::event::Overage::Unreported,
            }),
            Event::TurnEnded,
        ]);
        assert_eq!(
            state.turns()[1].five_hour_share,
            None,
            "a level nobody reported during the turn was read as its end"
        );
    }

    #[test]
    fn a_window_that_started_over_during_the_turn_gives_no_share() {
        let state = SessionState::replay(&[
            prompt(),
            five_hour(0.02, RESET),
            Event::TurnEnded,
            prompt(),
            five_hour(0.05, Some(1_789_797_600)),
            Event::TurnEnded,
        ]);
        assert_eq!(state.turns()[1].five_hour_share, None);
    }

    /// The level falling within one reset is no measure of what the turn
    /// spent, and a share of nothing would read as a measured one.
    #[test]
    fn a_level_that_fell_within_one_reset_gives_no_share() {
        let state = SessionState::replay(&[
            prompt(),
            five_hour(0.15, RESET),
            Event::TurnEnded,
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
        ]);
        assert_eq!(state.turns()[1].five_hour_share, None);
    }

    #[test]
    fn a_window_reported_without_its_reset_gives_no_share() {
        let state = SessionState::replay(&[
            prompt(),
            five_hour(0.02, None),
            Event::TurnEnded,
            prompt(),
            five_hour(0.05, None),
            Event::TurnEnded,
        ]);
        assert_eq!(
            state.turns()[1].five_hour_share,
            None,
            "a window with no reset cannot be told from one that started over"
        );
    }

    #[test]
    fn a_turn_whose_report_dropped_the_five_hour_window_has_no_share() {
        let state = SessionState::replay(&[
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
            prompt(),
            Event::UsageWindows(UsageWindows {
                five_hour: None,
                seven_day: Some(UsageWindow {
                    utilization: 0.4,
                    resets_at: RESET,
                }),
                using_overage: false,
                overage: crate::event::Overage::Unreported,
            }),
            Event::TurnEnded,
        ]);
        assert_eq!(state.turns()[1].five_hour_share, None);
    }

    /// A backend that ends a turn it was never seen to start — a second
    /// prompt queued behind the first, a record that begins mid-turn — has
    /// its tokens counted from the end of the turn before, so no token is in
    /// two turns.
    #[test]
    fn an_end_with_no_prompt_before_it_counts_from_the_last_end() {
        let state = SessionState::replay(&[
            prompt(),
            cached(100, 0, 0, 0),
            Event::TurnEnded,
            cached(30, 0, 0, 0),
            Event::TurnEnded,
        ]);
        let tokens: Vec<Option<u64>> = state.turns().iter().map(|turn| turn.tokens).collect();
        assert_eq!(tokens, [Some(100), Some(30)]);
    }

    /// What arrives between an end and the next prompt is in neither turn:
    /// a turn the fold saw begin is measured from its prompt, not from the
    /// end of the turn before.
    #[test]
    fn a_turn_with_a_prompt_counts_from_the_prompt_and_not_from_the_last_end() {
        let state = SessionState::replay(&[
            prompt(),
            cached(100, 0, 0, 0),
            Event::TurnEnded,
            cached(20, 0, 0, 0),
            prompt(),
            cached(5, 0, 0, 0),
            Event::TurnEnded,
        ]);
        let tokens: Vec<Option<u64>> = state.turns().iter().map(|turn| turn.tokens).collect();
        assert_eq!(tokens, [Some(100), Some(5)]);
    }

    /// The same for a report of the window: a level reported between turns
    /// is where the next turn began, not part of what it moved.
    #[test]
    fn a_window_reported_between_turns_is_where_the_next_one_began() {
        let state = SessionState::replay(&[
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
            five_hour(0.16, RESET),
            prompt(),
            five_hour(0.17, RESET),
            Event::TurnEnded,
        ]);
        let share = state.turns()[1]
            .five_hour_share
            .expect("both ends were reported");
        assert!((share - 0.01).abs() < 1e-9, "{share}");
    }

    /// A turn that reported no window of its own has no share, even where a
    /// report arrived between the turns: that one is where it began.
    #[test]
    fn a_window_reported_only_between_turns_gives_the_next_one_no_share() {
        let state = SessionState::replay(&[
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
            five_hour(0.14, RESET),
            prompt(),
            cached(100, 10, 0, 0),
            Event::TurnEnded,
        ]);
        assert_eq!(state.turns()[1].five_hour_share, None);
    }

    /// A level reported during the turn at the same height it began from is
    /// a measured nothing, not a missing figure.
    #[test]
    fn a_level_that_held_through_a_turn_is_a_share_of_zero() {
        let state = SessionState::replay(&[
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
            prompt(),
            five_hour(0.14, RESET),
            Event::TurnEnded,
        ]);
        assert_eq!(state.turns()[1].five_hour_share, Some(0.0));
    }

    #[test]
    fn a_prompt_sent_mid_turn_leaves_the_tokens_spent_before_it_in_the_turn() {
        let state = SessionState::replay(&[
            prompt(),
            cached(100, 10, 0, 0),
            prompt(),
            cached(20, 5, 0, 0),
            Event::TurnEnded,
        ]);
        let tokens: Vec<Option<u64>> = state.turns().iter().map(|turn| turn.tokens).collect();
        assert_eq!(tokens, [Some(135)]);
    }

    fn command(name: &str) -> SlashCommand {
        SlashCommand {
            name: name.to_owned(),
            description: format!("what /{name} does"),
            argument_hint: None,
            mid_prompt: false,
        }
    }

    #[test]
    fn the_last_command_list_the_backend_sent_replaces_the_one_before() {
        let state = SessionState::replay(&[
            Event::Commands {
                commands: vec![command("compact"), command("context")],
            },
            prompt(),
            Event::Commands {
                commands: vec![command("review_changes (MCP)")],
            },
        ]);
        let names: Vec<&str> = state.commands().iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["review_changes (MCP)"]);
        assert!(SessionState::new().commands().is_empty());
    }

    /// The base context is the backend's setup, so its last count stands and
    /// a clear of the conversation, which starts a new one on the same setup,
    /// keeps it.
    #[test]
    fn the_last_base_context_the_backend_counted_stands_through_a_clear() {
        use crate::event::{ContextFile, ContextPart};

        let base = |total: u64| BaseContext {
            total,
            parts: vec![ContextPart {
                name: "System prompt".to_owned(),
                tokens: total,
            }],
            files: vec![ContextFile {
                path: "/work/app/AGENTS.md".to_owned(),
                scope: Some("Project".to_owned()),
                tokens: 40,
            }],
        };
        assert_eq!(SessionState::new().base_context(), None);
        let state = SessionState::replay(&[
            Event::BaseContext(base(900)),
            prompt(),
            Event::BaseContext(base(1_000)),
            Event::Cleared,
        ]);
        assert_eq!(state.base_context(), Some(&base(1_000)));
    }

    #[test]
    fn the_last_mcp_server_list_the_backend_sent_replaces_the_one_before() {
        use crate::event::{McpServer, McpStatus};

        let server = |name: &str, status: McpStatus| McpServer {
            name: name.to_owned(),
            status,
            source: Some("user".to_owned()),
            tools: Vec::new(),
            scope: None,
            error: None,
            endpoint: None,
            reports_as: None,
        };
        let state = SessionState::replay(&[
            Event::McpServers {
                servers: vec![server("notes", McpStatus::Pending)],
            },
            prompt(),
            Event::McpServers {
                servers: vec![
                    server("notes", McpStatus::Connected),
                    server("broken", McpStatus::Failed),
                ],
            },
        ]);
        assert_eq!(
            state.mcp_servers(),
            [
                server("notes", McpStatus::Connected),
                server("broken", McpStatus::Failed)
            ]
        );
        assert!(SessionState::new().mcp_servers().is_empty());
    }

    #[test]
    fn a_turn_the_session_left_running_is_cut_and_the_next_prompt_opens_its_own() {
        let said = |text: &str| Event::UserMessage {
            text: text.to_owned(),
        };
        let state = SessionState::replay(&[
            said("slow"),
            Event::AssistantDelta {
                text: "tick 0".to_owned(),
            },
            Event::SessionLeft,
            said("again"),
            Event::TurnEnded,
        ]);

        let cut: Vec<bool> = state.turns().iter().map(|turn| turn.cut).collect();
        assert_eq!(cut, [true, false]);
        assert!(!state.turn_running());
    }

    #[test]
    fn a_session_left_with_no_turn_running_ends_no_turn() {
        let state = SessionState::replay(&[
            Event::UserMessage {
                text: "go".to_owned(),
            },
            Event::TurnEnded,
            Event::SessionLeft,
        ]);

        assert_eq!(state.turns().len(), 1);
    }

    #[test]
    fn a_session_billed_one_way_and_then_the_other_says_so() {
        let billed = |billing| Event::Billing { billing };
        let once = SessionState::replay(&[billed(Billing::Plan), billed(Billing::Plan)]);
        assert!(!once.billing_changed());

        let twice = SessionState::replay(&[
            billed(Billing::Plan),
            usage(100, 10, None),
            billed(Billing::Metered),
        ]);
        assert!(twice.billing_changed());
        assert_eq!(twice.billing(), Some(Billing::Metered));
    }

    #[test]
    fn costs_that_add_up_past_what_a_float_holds_stay_finite() {
        let costly = || {
            Event::Usage(Usage {
                input: 1,
                output: 1,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: Some(0),
                reasoning: 0,
                model: "opus-5".to_owned(),
                cost_usd: Some(1e308),
                settles_model: Some(false),
                fast: false,
            })
        };
        let state = SessionState::replay(&[costly(), costly()]);

        assert!(state.totals().reported_cost_usd.is_finite());
    }

    #[test]
    fn a_compaction_is_a_phase_from_its_start_to_its_end() {
        let mut state = SessionState::new();
        state.apply(&Event::UserMessage {
            text: "/compact".to_owned(),
        });
        assert!(!state.compacting());

        state.apply(&Event::CompactionStarted);
        assert!(state.compacting());

        state.apply(&Event::CompactionEnded);
        assert!(!state.compacting());
    }

    #[test]
    fn a_compaction_reported_done_without_its_end_is_no_longer_running() {
        let state = SessionState::replay(&[
            prompt(),
            Event::CompactionStarted,
            Event::Compacted {
                trigger: CompactTrigger::Auto,
                before: Some(23_193),
                after: Some(4_282),
            },
        ]);
        assert!(state.turn_running());
        assert!(!state.compacting());
    }

    #[test]
    fn a_compaction_still_running_when_its_turn_ends_ends_with_it() {
        for end in [
            Event::TurnEnded,
            Event::SessionLeft,
            Event::Cleared,
            Event::Error {
                message: "gone".to_owned(),
                fatal: true,
            },
        ] {
            let state = SessionState::replay(&[
                Event::UserMessage {
                    text: "/compact".to_owned(),
                },
                Event::CompactionStarted,
                end.clone(),
            ]);
            assert!(!state.compacting(), "{end:?}");
        }
    }

    #[test]
    fn a_turn_that_compacted_the_conversation_is_recorded_with_what_started_it() {
        for trigger in [
            CompactTrigger::Manual,
            CompactTrigger::Auto,
            CompactTrigger::Unstated,
        ] {
            let state = SessionState::replay(&[
                Event::UserMessage {
                    text: "go".to_owned(),
                },
                Event::CompactionStarted,
                Event::CompactionEnded,
                Event::Compacted {
                    trigger,
                    before: Some(23_193),
                    after: Some(4_282),
                },
                Event::TurnEnded,
                Event::UserMessage {
                    text: "again".to_owned(),
                },
                Event::TurnEnded,
            ]);
            let compacted: Vec<_> = state.turns().iter().map(|turn| turn.compacted).collect();
            assert_eq!(compacted, [Some(trigger), None]);
        }
    }

    fn ended(id: &str, name: &str, command: Option<&str>, outcome: ToolOutcome) -> [Event; 2] {
        [
            Event::ToolCallStart {
                id: id.into(),
                name: name.to_owned(),
                input: "{}".to_owned(),
                summary: None,
                agent: None,
                touches: Vec::new(),
            },
            Event::ToolCallEnd {
                id: id.into(),
                name: name.to_owned(),
                input: "{}".to_owned(),
                output: String::new(),
                bytes: 0,
                outcome,
                summary: None,
                exit_code: None,
                error: None,
                command: command.map(str::to_owned),
                untrimmed: None,
                decided: None,
                images: Vec::new(),
            },
        ]
    }

    #[test]
    fn every_finished_call_is_counted_under_one_kind_of_work_with_what_did_it() {
        let events: Vec<Event> = [
            ended("a", "Bash", Some("grep -n x f | head"), ToolOutcome::Ok),
            ended("b", "Bash", Some("grep y f"), ToolOutcome::Ok),
            ended("c", "Read", None, ToolOutcome::Ok),
            ended("d", "Bash", Some("cargo test"), ToolOutcome::Failed),
            ended("e", "Bash", Some("rm -rf build"), ToolOutcome::Denied),
            ended(
                "f",
                "mcp__claude_ai_Notion__notion-fetch",
                None,
                ToolOutcome::Ok,
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
        let state = SessionState::replay(&events);
        let tools = state.tools();

        let exploring = &tools.by_work[&Work::Exploring];
        assert_eq!(exploring.calls, 3);
        assert_eq!(
            exploring.specifics,
            BTreeMap::from([
                ("grep".to_owned(), 2),
                ("head".to_owned(), 1),
                ("Read".to_owned(), 1),
            ])
        );
        let building = &tools.by_work[&Work::Building];
        assert_eq!((building.calls, building.failed), (1, 1));
        let editing = &tools.by_work[&Work::Editing];
        assert_eq!((editing.calls, editing.denied), (1, 1));
        assert_eq!(tools.by_work[&Work::Server("Notion".to_owned())].calls, 1);

        let calls: u64 = tools.by_work.values().map(|kind| kind.calls).sum();
        let failed: u64 = tools.by_work.values().map(|kind| kind.failed).sum();
        let denied: u64 = tools.by_work.values().map(|kind| kind.denied).sum();
        assert_eq!(
            (calls, failed, denied),
            (tools.finished, tools.failed, tools.denied)
        );
    }

    #[test]
    fn a_call_denied_or_stopped_is_not_one_that_succeeded() {
        let events: Vec<Event> = [
            ended("a", "Read", None, ToolOutcome::Ok),
            ended("b", "Bash", Some("cargo test"), ToolOutcome::Failed),
            ended("c", "Bash", Some("rm -rf build"), ToolOutcome::Denied),
            ended("d", "Bash", Some("sleep 60"), ToolOutcome::Interrupted),
        ]
        .into_iter()
        .flatten()
        .collect();
        let tools = SessionState::replay(&events).tools().clone();

        assert_eq!(
            (tools.finished, tools.failed, tools.denied, tools.stopped),
            (4, 1, 1, 1)
        );
        assert_eq!(tools.succeeded(), 1);
        assert_eq!(
            tools.stopped_by_name,
            BTreeMap::from([("Bash".to_owned(), 1)])
        );
        let stopped: u64 = tools.by_work.values().map(|kind| kind.stopped).sum();
        assert_eq!(stopped, tools.stopped);
    }

    #[test]
    fn an_end_said_again_is_not_a_second_call_of_its_kind() {
        let [start, end] = ended("a", "Bash", Some("ls"), ToolOutcome::Ok);
        let state = SessionState::replay(&[start, end.clone(), end]);
        assert_eq!(state.tools().by_work[&Work::Exploring].calls, 1);
    }

    fn goal(report: crate::goal::GoalReport) -> Event {
        Event::Goal { report }
    }

    fn goal_set() -> Event {
        goal(crate::goal::GoalReport::Set {
            condition: "the tests pass".to_owned(),
        })
    }

    #[test]
    fn a_goal_is_held_while_it_is_worked_toward_and_its_end_until_the_next_prompt() {
        use crate::goal::{GoalReport, Standing};
        let met = goal(GoalReport::Met {
            reason: Some("they pass".to_owned()),
        });
        let mut state = SessionState::replay(&[
            prompt(),
            goal_set(),
            goal(GoalReport::NotMet {
                reason: "one fails".to_owned(),
            }),
            prompt(),
        ]);
        let pursued = state.goal().expect("the goal is still worked toward");
        assert_eq!(pursued.checks(), 1);

        state.apply(&met);
        state.apply(&Event::TurnEnded);
        let ended = state
            .goal()
            .expect("the goal's end is shown until a prompt");
        assert_eq!(
            ended.standing(),
            &Standing::Met {
                reason: Some("they pass".to_owned())
            }
        );
        assert_eq!(ended.checks(), 2);

        state.apply(&prompt());
        assert_eq!(state.goal(), None);
    }

    #[test]
    fn a_cleared_conversation_has_no_goal_as_the_backend_drops_it() {
        let state = SessionState::replay(&[prompt(), goal_set(), Event::TurnEnded, Event::Cleared]);
        assert_eq!(state.goal(), None);
        assert!(SessionState::new().goal().is_none());
    }

    #[test]
    fn where_the_calls_work_moves_its_revision_and_words_streaming_leave_it_be() {
        let mut state = SessionState::new();
        let mut last = state.touches_revision();
        let mut moved = |state: &mut SessionState, event: Event| {
            state.apply(&event);
            let now = state.touches_revision();
            let changed = now != last;
            last = now;
            changed
        };
        assert!(moved(&mut state, prompt()), "a turn starting");
        assert!(
            !moved(
                &mut state,
                Event::AssistantDelta {
                    text: "thinking".to_owned()
                }
            ),
            "a reply streaming"
        );
        assert!(
            moved(&mut state, start("t1", "Read", None)),
            "a call starting"
        );
        assert!(moved(&mut state, ended_ok("t1", "Read")), "a call ending");
        assert!(
            moved(
                &mut state,
                Event::FileChange {
                    path: "a.rs".to_owned(),
                    added: Some(1),
                    removed: Some(0),
                    hunks: Vec::new(),
                    scope: crate::event::ChangeScope::Project,
                }
            ),
            "a file changing"
        );
        assert!(
            moved(
                &mut state,
                Event::AgentSpawn {
                    id: "a1".into(),
                    parent: None,
                    kind: None,
                    label: "look".to_owned(),
                }
            ),
            "a sub-agent starting"
        );
        assert!(moved(&mut state, start("t2", "Read", Some("a1"))));
        assert!(
            moved(
                &mut state,
                Event::AgentExit {
                    id: "a1".into(),
                    outcome: crate::event::AgentOutcome::Completed,
                }
            ),
            "a sub-agent ending"
        );
        assert!(moved(&mut state, start("t3", "Read", None)));
        assert!(moved(&mut state, Event::TurnEnded), "the turn ending");
        let before = state.touches_revision();
        state.apply(&Event::Cleared);
        assert_ne!(state.touches_revision(), before, "a clear");
        assert_ne!(
            state.touches_revision(),
            SessionState::new().touches_revision(),
            "a clear carries the revision on rather than starting it again"
        );
    }

    #[test]
    fn the_newest_call_in_flight_is_each_agents_own_by_start_and_never_the_operators() {
        let mut state = SessionState::new();
        state.apply(&prompt());
        assert_eq!(state.newest_in_flight(None), None);
        state.apply(&start("old", "Read", None));
        state.apply(&start("sub", "Read", Some("a1")));
        state.apply(&start("new", "Grep", None));
        state.apply(&start("op1", OPERATOR_SHELL, None));
        assert_eq!(state.newest_in_flight(None), Some(&ToolCallId::from("new")));
        let agent = AgentId::new("a1");
        assert_eq!(
            state.newest_in_flight(Some(&agent)),
            Some(&ToolCallId::from("sub"))
        );
        state.apply(&ended_ok("new", "Grep"));
        assert_eq!(state.newest_in_flight(None), Some(&ToolCallId::from("old")));
        state.apply(&ended_ok("old", "Read"));
        assert_eq!(
            state.newest_in_flight(None),
            None,
            "the operator's is not one"
        );
    }

    /// Every agent's newest call in flight is read in one pass, as the one
    /// [`SessionState::newest_in_flight`] gives for each agent alone.
    #[test]
    fn every_agents_newest_call_in_flight_is_the_one_asked_for_alone() {
        let mut state = SessionState::new();
        state.apply(&prompt());
        assert!(state.newest_in_flight_by_agent().is_empty());
        state.apply(&start("old", "Read", None));
        state.apply(&start("a-old", "Read", Some("a1")));
        state.apply(&start("b", "Grep", Some("b1")));
        state.apply(&start("a-new", "Grep", Some("a1")));
        state.apply(&start("new", "Grep", None));
        state.apply(&start("op1", OPERATOR_SHELL, None));
        let (a, b) = (AgentId::new("a1"), AgentId::new("b1"));
        let newest = state.newest_in_flight_by_agent();
        assert_eq!(newest.len(), 3, "{newest:?}");
        for agent in [None, Some(&a), Some(&b)] {
            assert_eq!(
                newest.get(&agent).copied(),
                state.newest_in_flight(agent),
                "{agent:?}"
            );
        }
        assert_eq!(newest.get(&Some(&a)), Some(&&ToolCallId::from("a-new")));
        state.apply(&ended_ok("new", "Grep"));
        state.apply(&ended_ok("old", "Read"));
        assert_eq!(
            state.newest_in_flight_by_agent().get(&None),
            None,
            "the operator's is not one"
        );
    }
}
