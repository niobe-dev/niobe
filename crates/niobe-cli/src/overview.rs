// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What `niobe overview` prints: every session recorded in the repository,
//! folded, as one Markdown page — what went well, what went wrong, what was
//! left open, the tools the agent reached for, the paths it changed most and
//! the decisions it stated.
//!
//! Every figure is a sum of what [`SessionState`] folds each session to and
//! every list is read off the same folds. Nothing is asked of a model: a
//! summary a model wrote would be a guess with the look of a record. The
//! decisions are the one list in the agent's words, and the page says so.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, SystemTime};

use niobe_core::event::Event;
use niobe_core::session::{DecisionRecord, SessionState};
use niobe_store::{SessionId, SessionSpan, Store, StoredEvent};

use crate::args::Narrowing;
use crate::repo;
use crate::sessions::utc_minute;
use crate::summary::{cache_write, grouped};

/// How many tools and how many paths are listed before the rest are counted.
const ROWS: usize = 10;

/// One recorded session, folded.
#[derive(Debug)]
pub struct Folded {
    /// The session, as `niobe --resume` takes it.
    pub id: SessionId,
    /// When its first event happened.
    pub started_at: SystemTime,
    /// Its events, folded.
    pub state: SessionState,
    /// When each of [`SessionState::decisions`] was stated or recorded, in the same
    /// order: the fold carries no times, and the store does.
    pub decided_at: Vec<SystemTime>,
    /// Whether its last turn went on in a session a clear opened: the prompt
    /// that typed the clear is the last of this session's record, and the
    /// turn's end is the first of the next one's, so the turn this fold
    /// leaves running did not stop. What else it had open at the clear — a
    /// sub-agent running, a question waiting — went on there too, and is
    /// that session's to end.
    pub cleared: bool,
    /// What it had open when the process it ran in was left, where nothing
    /// after that took it up again: the fold ends a turn there, cut, and
    /// lets go of its questions and its sub-agents, so the state alone no
    /// longer says that they were open.
    pub left: Option<Open>,
    /// Whether a niobe holds it now — the shell the overview is opened in,
    /// or another — so that what it has open is still going rather than
    /// left: its turn runs, its question waits on the operator at that
    /// shell, and `niobe --resume` is refused until it is let go of.
    pub running: bool,
}

/// What a session had not finished.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Open {
    /// Its turn was running.
    pub turn: bool,
    /// How many questions waited on the operator.
    pub questions: usize,
    /// How many sub-agents were running.
    pub agents: usize,
}

impl Open {
    /// What `state` has open now.
    fn of(state: &SessionState) -> Self {
        Self {
            turn: state.turn_running(),
            questions: state.pending_permissions().len(),
            agents: state.running_agents().len(),
        }
    }
}

/// Every session the store at `root` holds, folded, oldest first; none where
/// nothing has been recorded there.
///
/// The store starts a session at each clear, but a store written before it
/// did holds a clear inside the session it cleared. The fold forgets what a
/// conversation spent at its clear, so such a record folded whole would count
/// only what was spent after its last clear: each of its conversations is
/// folded as a session of its own instead, under the record's id, as the
/// store now keeps them.
///
/// A session the store started at a clear is folded on from the session the
/// clear was typed in, as the shell folded it live: what a clear carries into
/// the new conversation — a sub-agent still running, a question still
/// waiting — is that conversation's from then on, so it is the one that
/// reports whether it ever ended, and the session before it left nothing of
/// it open.
pub fn read(root: &Path) -> Result<Vec<Folded>, String> {
    let Some(store) = repo::read_existing_store(root)? else {
        return Ok(Vec::new());
    };
    let records = records(&store)?;
    let (mut folded, bounds): (Vec<Folded>, Vec<Bounds>) = fold_each(&records);
    let matched = matched_clears(&folded, &bounds);
    for &(before, clearing) in &matched {
        carry_over(&mut folded, &bounds, &records, before, clearing);
    }
    for (before, _) in matched {
        if let Some(session) = folded.get_mut(before) {
            session.cleared = true;
        }
    }
    mark_running(&store, &mut folded, &bounds);
    Ok(folded)
}

/// Marks the sessions a niobe holds now as running: the last conversation
/// of each held record, since a record split at its clears goes on only in
/// its last. A hold that cannot be looked at is taken for none, as the
/// history dialog takes it, so the page says what the record shows.
fn mark_running(store: &Store, folded: &mut [Folded], bounds: &[Bounds]) {
    for (index, session) in folded.iter_mut().enumerate() {
        let last_of_its_record = bounds
            .get(index + 1)
            .is_none_or(|next| next.key.0 != session.id);
        session.running = last_of_its_record && store.is_held(session.id).unwrap_or(false);
    }
}

/// Every record the store holds, with when it was created and its events,
/// oldest first: a record of what was built reads from the start, and a
/// record's conversations in the order they ran.
fn records(store: &Store) -> Result<Vec<Record>, String> {
    let mut records = Vec::new();
    for summary in store.sessions().map_err(|e| e.to_string())? {
        let stored = store.events(summary.id).map_err(|e| e.to_string())?;
        records.push((summary.id, summary.started_at, stored));
    }
    // The store lists the newest first.
    records.sort_by_key(|(id, _, _)| *id);
    Ok(records)
}

/// The records `spans` names, which the store lists oldest first, with their
/// events.
fn records_of<'a>(
    store: &Store,
    spans: impl Iterator<Item = &'a SessionSpan>,
) -> Result<Vec<Record>, String> {
    spans
        .map(|span| {
            let stored = store.events(span.id).map_err(|e| e.to_string())?;
            Ok((span.id, span.started_at, stored))
        })
        .collect()
}

/// Each record's conversations folded on their own, with their bounds.
fn fold_each(records: &[Record]) -> (Vec<Folded>, Vec<Bounds>) {
    records
        .iter()
        .flat_map(|(id, created, stored)| fold(*id, *created, stored, SessionState::new()))
        .unzip()
}

/// The events of the records that the conversation `session` opens on went
/// on from, oldest first, so that folded before `session`'s own they leave
/// it what the shell had when the clear opened it: a sub-agent still
/// running, its call, a question waiting, the operator's command. None where
/// `session` does not open on a clear, or no record's running turn is the
/// one its clear went on with. `cleared_at` is when its first event, the
/// clear, happened.
///
/// Matched as [`read`] matches them, so `--resume` and `niobe cost` agree on
/// which conversation a clear went on from; and only from a record whose last
/// conversation it is, since a record that holds a clear of its own after it
/// did not end where the clear began.
///
/// Read first from the records with an event within [`CLEAR_LOOKBACK`] of
/// the clear rather than from every record the store holds, which a resume
/// would wait on for as long as the repository has history: the conversation
/// a clear went on from is the one that ended last before it, which is
/// moments before. What those records hold settles the chain where each
/// clear in it, and the conversation each went on from, is inside the
/// window, because no record outside it ends there; anything else is read
/// again from every record dated at or before the clear.
pub fn carried_into(
    store: &Store,
    session: SessionId,
    cleared_at: SystemTime,
) -> Result<Vec<StoredEvent>, String> {
    let spans = store.spans().map_err(|e| e.to_string())?;
    let since = cleared_at.checked_sub(CLEAR_LOOKBACK);
    if since.is_some()
        && let Some(carried) = chain(store, &spans, session, cleared_at, since)?
    {
        return Ok(carried);
    }
    Ok(chain(store, &spans, session, cleared_at, None)?.unwrap_or_default())
}

/// How far before a clear [`carried_into`] first looks for the conversation
/// the clear went on from.
const CLEAR_LOOKBACK: Duration = Duration::from_secs(60 * 60);

/// The events of the chain of records the conversation `session` opens on
/// went on from, folded from the records with an event at or before
/// `cleared_at` and, where `since` is given, one at or after it; `None`
/// where those records cannot settle the chain without the ones before
/// `since`.
///
/// Each clear takes the running conversation that ended last before it, of
/// those no earlier clear took, so a clear and a conversation both at or
/// after `since` are matched here as they are among every record: only a
/// clear before `since` takes a conversation that ended before it. A clear
/// dated before `since`, or one matched to a conversation that ended before
/// it, or to none, is left to every record.
fn chain(
    store: &Store,
    spans: &[SessionSpan],
    session: SessionId,
    cleared_at: SystemTime,
    since: Option<SystemTime>,
) -> Result<Option<Vec<StoredEvent>>, String> {
    let records = records_of(
        store,
        spans.iter().filter(|span| {
            span.first_at <= cleared_at && since.is_none_or(|since| span.last_at >= since)
        }),
    )?;
    let (folded, bounds) = fold_each(&records);
    let matched = matched_clears(&folded, &bounds);
    let inside =
        |at: Option<SystemTime>| since.is_none_or(|since| at.is_some_and(|at| at >= since));
    let mut chain = Vec::new();
    let mut opening = bounds.iter().position(|b| b.key == (session, 0));
    while let Some(clearing) = opening {
        let Some(&Bounds {
            first: Some((at, true)),
            ..
        }) = bounds.get(clearing)
        else {
            break;
        };
        let Some(&(before, _)) = matched.iter().find(|(_, opened)| *opened == clearing) else {
            match since {
                Some(_) => return Ok(None),
                None => break,
            }
        };
        let Some(&Bounds {
            key: (id, _), last, ..
        }) = bounds.get(before)
        else {
            break;
        };
        if !inside(Some(at)) || !inside(last) {
            return Ok(None);
        }
        let last_of_its_record = bounds.get(before + 1).is_none_or(|next| next.key.0 != id);
        if !last_of_its_record {
            break;
        }
        chain.push(id);
        // Earlier ids only, so the walk ends.
        opening = bounds.iter().position(|b| b.key == (id, 0));
    }
    Ok(Some(
        chain
            .iter()
            .rev()
            .filter_map(|id| records.iter().find(|(record, _, _)| record == id))
            .flat_map(|(_, _, stored)| stored.iter().cloned())
            .collect(),
    ))
}

/// A record as the store holds it: its id, when it was created and its events.
type Record = (SessionId, SystemTime, Vec<StoredEvent>);

/// Folds again the record that opens on the clear at `clearing`, from the
/// state of the session at `before` the clear went on from.
///
/// Only a record that opens on its clear: a conversation a clear opened
/// inside a record, which a store written before the store split sessions
/// at a clear holds, was already folded on through that clear.
fn carry_over(
    folded: &mut [Folded],
    bounds: &[Bounds],
    records: &[Record],
    before: usize,
    clearing: usize,
) {
    let Some((id, 0)) = bounds.get(clearing).map(|bounds| bounds.key) else {
        return;
    };
    let (Some(start), Some((_, created, stored))) = (
        folded.get(before).map(|session| session.state.clone()),
        records.iter().find(|(record, _, _)| *record == id),
    ) else {
        return;
    };
    let again = fold(id, *created, stored, start);
    for (place, (session, _)) in folded.iter_mut().skip(clearing).zip(again) {
        *place = session;
    }
}

/// The conversations of the record `id`, each from the clear that opened it,
/// or from the record's start, to the event before the next clear, folded,
/// with their bounds. A record with no events is one conversation of none.
///
/// One fold runs through the whole record, as it ran live, from `start`, and
/// each conversation is what it held just before the clear that ended it:
/// what a clear keeps — how the session is billed, its profile and model, the
/// plan's windows — is said once in a record, before the first clear, and
/// the conversations after it are still billed by it.
fn fold(
    id: SessionId,
    created: SystemTime,
    stored: &[StoredEvent],
    start: SessionState,
) -> Vec<(Folded, Bounds)> {
    let mut folded = Vec::new();
    let mut state = start;
    let mut decided_at = Vec::new();
    let mut first: Option<&StoredEvent> = None;
    let mut last: Option<&StoredEvent> = None;
    let mut left = Left::default();
    for event in stored {
        if matches!(event.event, Event::Cleared) && first.is_some() {
            folded.push(conversation(
                id,
                created,
                (first, last),
                (state.clone(), std::mem::take(&mut left).open),
                std::mem::take(&mut decided_at),
                folded.len(),
            ));
            first = None;
        }
        first = first.or(Some(event));
        last = Some(event);
        left.apply(&mut state, &event.event);
        decided_at.resize(state.decisions().len(), event.at);
    }
    folded.push(conversation(
        id,
        created,
        (first, last),
        (state, left.open),
        decided_at,
        folded.len(),
    ));
    folded
}

/// What a conversation had open when its process was last left, kept until
/// something takes it up again.
#[derive(Default)]
struct Left {
    open: Option<Open>,
    /// How many turns had ended once it was left: a turn ending after that
    /// is the session carrying on.
    turns: usize,
}

impl Left {
    /// Applies `event` to `state`, noting what was open if it is the
    /// process being left, and forgetting it if `event` carried on.
    fn apply(&mut self, state: &mut SessionState, event: &Event) {
        let open = matches!(event, Event::SessionLeft).then(|| Open::of(state));
        state.apply(event);
        if open.is_some() {
            self.open = open;
            self.turns = state.turns().len();
        } else if state.turn_running() || state.turns().len() != self.turns {
            self.open = None;
        }
    }
}

/// The `part`-th conversation of the record `id`, between the events `ends`,
/// folded to `state`, with what it had open when it was `left`.
fn conversation(
    id: SessionId,
    created: SystemTime,
    ends: (Option<&StoredEvent>, Option<&StoredEvent>),
    (state, left): (SessionState, Option<Open>),
    decided_at: Vec<SystemTime>,
    part: usize,
) -> (Folded, Bounds) {
    let (first, last) = ends;
    let bounds = Bounds {
        key: (id, part),
        first: first.map(|event| (event.at, matches!(event.event, Event::Cleared))),
        last: last.map(|event| event.at),
    };
    let folded = Folded {
        id,
        // When its first event happened, which an imported session dates
        // by the CLI's own record rather than by its import.
        started_at: first.map_or(created, |event| event.at),
        state,
        decided_at,
        cleared: false,
        left,
        running: false,
    };
    (folded, bounds)
}

/// When a stored session's first and last events happened, and whether the
/// first was a clear.
struct Bounds {
    /// The record it was folded from, and which of the record's
    /// conversations it is.
    key: (SessionId, usize),
    first: Option<(SystemTime, bool)>,
    last: Option<SystemTime>,
}

/// Marks each session whose running turn a later session's clear went on
/// with, `bounds[i]` being `folded[i]`'s: see [`matched_clears`].
#[cfg(test)]
fn mark_cleared(folded: &mut [Folded], bounds: &[Bounds]) {
    for (before, _) in matched_clears(folded, bounds) {
        if let Some(session) = folded.get_mut(before) {
            session.cleared = true;
        }
    }
}

/// Each session whose running turn a later session's clear went on with, by
/// its place in `folded`, beside the place of the session that clear opened,
/// `bounds[i]` being `folded[i]`'s; in the order of the sessions the clears
/// opened.
///
/// The store keeps no link between the two: the journal starts a session at
/// the clear and nothing else. So each session that opens on a clear is
/// matched to the session with a turn still running whose record ended last
/// before the clear, of those created before it and not matched already:
/// another shell's session can come between the two in the store's
/// numbering, but not between the prompt that typed a clear and the clear.
fn matched_clears(folded: &[Folded], bounds: &[Bounds]) -> Vec<(usize, usize)> {
    let mut clears: Vec<(SystemTime, (SessionId, usize), usize)> = bounds
        .iter()
        .enumerate()
        .filter_map(|(index, bounds)| match bounds.first {
            Some((at, true)) => Some((at, bounds.key, index)),
            Some((_, false)) | None => None,
        })
        .collect();
    clears.sort_unstable();
    let mut matched: Vec<(usize, usize)> = Vec::new();
    for (cleared_at, clearing, at) in clears {
        let before = folded
            .iter()
            .zip(bounds)
            .enumerate()
            .filter(|(index, (session, bounds))| {
                bounds.key < clearing
                    && !matched.iter().any(|(before, _)| before == index)
                    && session.state.turn_running()
                    && bounds.last.is_some_and(|last| last <= cleared_at)
            })
            .max_by_key(|(_, (_, bounds))| (bounds.last, bounds.key))
            .map(|(index, _)| index);
        if let Some(before) = before {
            matched.push((before, at));
        }
    }
    matched.sort_unstable_by_key(|(_, clearing)| *clearing);
    matched
}

/// The page, for the shell's overview: written on a thread of its own each
/// time the overview opens, since folding every session a repository has
/// recorded takes as long as there are sessions, and the shell has a frame to
/// draw every tick.
#[derive(Debug)]
pub struct Page {
    root: PathBuf,
    writing: Option<Receiver<String>>,
}

impl Page {
    /// The page for the repository at `root`.
    pub fn at(root: PathBuf) -> Self {
        Self {
            root,
            writing: None,
        }
    }
}

/// The page for `root`, or why it could not be read, as the page.
fn written(root: &Path) -> String {
    match read(root) {
        Ok(folded) => markdown(
            &repo::describe(root).name,
            &folded,
            Narrowing::default(),
            repo::uncommitted(root).as_deref(),
        )
        .join("\n"),
        Err(error) => format!("The sessions recorded here could not be read: {error}"),
    }
}

impl niobe_tui::Overview for Page {
    fn load(&mut self) {
        if self.writing.is_some() {
            return;
        }
        let (sent, received) = mpsc::channel();
        let root = self.root.clone();
        let started = std::thread::Builder::new()
            .name("overview".to_owned())
            .spawn(move || {
                // Nobody left to hand it to is a shell that has closed.
                let _ = sent.send(written(&root));
            });
        if started.is_err() {
            // A process that can start no thread still shows the page:
            // written here, at the cost of the frames it takes.
            let (sent, received) = mpsc::channel();
            let _ = sent.send(written(&self.root));
            self.writing = Some(received);
            return;
        }
        self.writing = Some(received);
    }

    fn drain(&mut self) -> Option<String> {
        let page = match self.writing.as_ref()?.try_recv() {
            Ok(page) => Some(page),
            Err(TryRecvError::Empty) => return None,
            // The writer ended without a page: the dialog goes on saying it
            // is reading, and opening it again starts another.
            Err(TryRecvError::Disconnected) => None,
        };
        self.writing = None;
        page
    }
}

/// The sessions of `folded`, oldest first, that `narrowing` keeps: those
/// started on its day or after, and of them the newest it names.
pub fn narrowed(folded: Vec<Folded>, narrowing: Narrowing) -> Vec<Folded> {
    let mut kept: Vec<Folded> = folded
        .into_iter()
        .filter(|session| {
            narrowing
                .since
                .is_none_or(|since| niobe_ledger::Date::of(session.started_at) >= since)
        })
        .collect();
    if let Some(last) = narrowing.last {
        let cut = kept.len().saturating_sub(last);
        kept.drain(..cut);
    }
    kept
}

/// What `narrowing` kept, said as the page says it; `None` for every
/// session.
fn kept(narrowing: Narrowing) -> Option<String> {
    match (narrowing.last, narrowing.since) {
        (None, None) => None,
        (Some(last), None) => Some(format!(
            "the newest {}",
            counted(last as u64, "session", "sessions")
        )),
        (None, Some(since)) => Some(format!("the sessions started on {since} or later")),
        (Some(last), Some(since)) => Some(format!(
            "the newest {} started on {since} or later",
            counted(last as u64, "session", "sessions")
        )),
    }
}

/// What a listing says where `narrowing` kept no session: that none was
/// recorded only where nothing narrowed them, since sessions kept out by
/// `--last` or `--since` were recorded all the same.
pub(crate) fn none_kept(narrowing: Narrowing) -> String {
    match kept(narrowing) {
        None => "No sessions recorded in this repository.".to_owned(),
        Some(kept) => format!("No session recorded in this repository is among {kept}."),
    }
}

/// The page for the sessions of the repository `name`, oldest first, which
/// `narrowing` kept of those recorded.
///
/// `uncommitted` is the working tree's changed files as git lists them now,
/// or `None` where git could not be read. An empty `sessions` is a page of
/// one line saying so.
pub fn markdown(
    name: &str,
    sessions: &[Folded],
    narrowing: Narrowing,
    uncommitted: Option<&[String]>,
) -> Vec<String> {
    let mut lines = vec![format!("# What has been built in {}", inline(name))];
    let (Some(first), Some(last)) = (sessions.first(), sessions.last()) else {
        lines.push(String::new());
        lines.push(none_kept(narrowing));
        return lines;
    };
    lines.push(String::new());
    lines.push(format!(
        "{} recorded, the first started {} UTC and the last {} UTC.",
        counted(sessions.len() as u64, "session", "sessions"),
        utc_minute(first.started_at),
        utc_minute(last.started_at)
    ));
    if let Some(kept) = kept(narrowing) {
        lines.push(String::new());
        lines.push(format!(
            "Read: {kept}. `niobe overview` alone reads every one."
        ));
    }
    section(&mut lines, "Highlights", highlights(sessions));
    section(&mut lines, "Lowlights", lowlights(sessions));
    section(&mut lines, "Left open", left_open(sessions, uncommitted));
    section(&mut lines, "Most used tools", tools(sessions));
    section(&mut lines, "Most changed paths", paths(sessions));
    section(
        &mut lines,
        "Decisions, as the agents said",
        decisions(sessions),
    );
    section(&mut lines, "Usage", usage(sessions));
    lines
}

fn section(lines: &mut Vec<String>, heading: &str, body: Vec<String>) {
    lines.push(String::new());
    lines.push(format!("## {heading}"));
    lines.push(String::new());
    lines.extend(body);
}

fn highlights(sessions: &[Folded]) -> Vec<String> {
    let turns = sum(sessions, |s| s.turns().len() as u64);
    let prompts = sum(sessions, SessionState::user_messages);
    let replies = sum(sessions, SessionState::assistant_messages);
    let finished = sum(sessions, |s| s.tools().finished);
    let succeeded = sum(sessions, |s| s.tools().succeeded());
    let agents = sum(sessions, SessionState::agents_completed);
    vec![
        format!("- {} ended.", counted(turns, "turn", "turns")),
        format!(
            "- {} sent, {} from the agent.",
            counted(prompts, "prompt", "prompts"),
            counted(replies, "reply", "replies")
        ),
        format!(
            "- {} of {} tool calls finished without failing.",
            grouped(succeeded),
            grouped(finished)
        ),
        format!("- {} finished.", counted(agents, "sub-agent", "sub-agents")),
        format!(
            "- {} counted no test failing.",
            counted(
                sum(sessions, |s| s.test_runs().passed),
                "test run",
                "test runs"
            )
        ),
    ]
}

/// What went wrong, in all and then session by session, each with the
/// command that opens it.
fn lowlights(sessions: &[Folded]) -> Vec<String> {
    let mut lines = vec![
        format!(
            "- {} failed.",
            counted(
                sum(sessions, |s| s.test_runs().failed),
                "test run",
                "test runs"
            )
        ),
        format!(
            "- {} failed, {} denied.",
            counted(
                sum(sessions, |s| s.tools().failed),
                "tool call",
                "tool calls"
            ),
            grouped(sum(sessions, |s| s.tools().denied))
        ),
        format!(
            "- {} reported.",
            counted(sum(sessions, SessionState::errors), "error", "errors")
        ),
        format!(
            "- {} failed.",
            counted(
                sum(sessions, SessionState::agents_failed),
                "sub-agent",
                "sub-agents"
            )
        ),
    ];
    for session in sessions {
        let s = &session.state;
        let mut what = Vec::new();
        if s.tools().failed > 0 {
            what.push(counted(s.tools().failed, "failed call", "failed calls"));
        }
        if s.tools().denied > 0 {
            what.push(counted(s.tools().denied, "denied call", "denied calls"));
        }
        if s.test_runs().failed > 0 {
            what.push(counted(
                s.test_runs().failed,
                "failed test run",
                "failed test runs",
            ));
        }
        if s.errors() > 0 {
            what.push(counted(s.errors(), "error", "errors"));
        }
        if let Some(error) = s.fatal_error() {
            what.push(format!("ended on an error: {}", inline(error)));
        }
        if !what.is_empty() {
            lines.push(format!(
                "- Session {}: {} — `niobe --resume {}`",
                session.id,
                what.join(", "),
                session.id
            ));
        }
    }
    lines
}

/// What the record shows was not finished: a session that stopped in the
/// middle of a turn, on a question nobody answered, on a failing test run, or
/// with sub-agents still running, or that a niobe has open with any of those
/// still going — and the files the sessions changed that are among
/// `uncommitted`, the working tree's changes as git lists them
/// now, `None` where git could not be read.
fn left_open(sessions: &[Folded], uncommitted: Option<&[String]>) -> Vec<String> {
    let mut lines: Vec<String> = sessions
        .iter()
        .filter_map(|session| {
            let s = &session.state;
            // What a clear went on with is the next conversation's to end,
            // and what a session a niobe holds has open is still going.
            let open = match session.cleared || session.running {
                true => Open::default(),
                false => session.left.unwrap_or_else(|| Open::of(s)),
            };
            let mut what = Vec::new();
            if session.running && Open::of(s) != Open::default() {
                what.push("still running in a niobe that has it open".to_owned());
            }
            if open.questions > 0 {
                what.push(format!(
                    "stopped waiting on {}",
                    counted(open.questions as u64, "question", "questions")
                ));
            } else if open.turn {
                what.push("stopped in the middle of a turn".to_owned());
            }
            if s.test_run().is_some_and(|run| run.failed) {
                what.push("its last test run failed".to_owned());
            }
            if open.agents > 0 {
                what.push(format!(
                    "{} never reported an end",
                    counted(open.agents as u64, "sub-agent", "sub-agents")
                ));
            }
            // A held session cannot be resumed until it is let go of.
            let resume = match session.running {
                true => String::new(),
                false => format!(" — `niobe --resume {}`", session.id),
            };
            (!what.is_empty())
                .then(|| format!("- Session {}: {}{resume}", session.id, what.join(", ")))
        })
        .collect();
    lines.extend(not_committed(sessions, uncommitted));
    match lines.is_empty() {
        true => vec![
            "Nothing: every session ended between turns, and what they changed is committed."
                .to_owned(),
        ],
        false => lines,
    }
}

/// The line naming the files the sessions changed that `uncommitted` holds,
/// in the order git sorts them; none where every one is committed.
///
/// A path is matched as the backend named it, which is relative to where the
/// session ran: a session started below the repository's root names its
/// files from there, and git from the root, so those are not matched.
fn not_committed(sessions: &[Folded], uncommitted: Option<&[String]>) -> Option<String> {
    let Some(uncommitted) = uncommitted else {
        return Some(
            "- Whether what the sessions changed is committed could not be read from git."
                .to_owned(),
        );
    };
    let changed: std::collections::BTreeSet<&str> = sessions
        .iter()
        .flat_map(|session| session.state.files())
        .map(|file| file.path.as_str())
        .collect();
    let mut open: Vec<&str> = uncommitted
        .iter()
        .map(String::as_str)
        .filter(|path| changed.contains(path))
        .collect();
    open.sort_unstable();
    open.dedup();
    let (shown, rest) = open.split_at(open.len().min(ROWS));
    let mut named = shown
        .iter()
        .map(|path| format!("`{}`", inline(path)))
        .collect::<Vec<_>>()
        .join(", ");
    if !rest.is_empty() {
        named.push_str(&format!(" and {} more", grouped(rest.len() as u64)));
    }
    (!open.is_empty()).then(|| {
        format!(
            "- {} the sessions changed {} not committed: {named}",
            counted(open.len() as u64, "file", "files"),
            if open.len() == 1 { "is" } else { "are" }
        )
    })
}

fn tools(sessions: &[Folded]) -> Vec<String> {
    let mut calls: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for session in sessions {
        let tools = session.state.tools();
        for (name, n) in &tools.by_name {
            let entry = calls.entry(name).or_default();
            entry.0 = entry.0.saturating_add(*n);
        }
        for (name, n) in &tools.failed_by_name {
            let entry = calls.entry(name).or_default();
            entry.1 = entry.1.saturating_add(*n);
        }
    }
    if calls.is_empty() {
        return vec!["No tool calls finished.".to_owned()];
    }
    let mut rows: Vec<_> = calls.into_iter().collect();
    rows.sort_by(|(a, (a_calls, _)), (b, (b_calls, _))| b_calls.cmp(a_calls).then(a.cmp(b)));
    let mut lines = vec![
        "| Tool | Calls | Failed |".to_owned(),
        "| --- | ---: | ---: |".to_owned(),
    ];
    lines.extend(rows.iter().take(ROWS).map(|(name, (calls, failed))| {
        format!(
            "| {} | {} | {} |",
            cell(name),
            grouped(*calls),
            grouped(*failed)
        )
    }));
    more(&mut lines, rows.len(), "tool", "tools");
    lines
}

/// A path's changes in every session, and how many sessions changed it.
#[derive(Default)]
struct Changed {
    added: u64,
    removed: u64,
    added_unstated: u64,
    removed_unstated: u64,
    changes: u64,
    sessions: u64,
}

fn paths(sessions: &[Folded]) -> Vec<String> {
    let mut changed: BTreeMap<&str, Changed> = BTreeMap::new();
    for session in sessions {
        for file in session.state.files() {
            let entry = changed.entry(&file.path).or_default();
            entry.added = entry.added.saturating_add(file.added);
            entry.removed = entry.removed.saturating_add(file.removed);
            entry.added_unstated = entry.added_unstated.saturating_add(file.added_unstated);
            entry.removed_unstated = entry.removed_unstated.saturating_add(file.removed_unstated);
            entry.changes = entry.changes.saturating_add(file.changes);
            entry.sessions = entry.sessions.saturating_add(1);
        }
    }
    if changed.is_empty() {
        return vec!["No files changed.".to_owned()];
    }
    let mut rows: Vec<_> = changed.into_iter().collect();
    rows.sort_by(|(a, x), (b, y)| {
        let size = |c: &Changed| c.added.saturating_add(c.removed);
        size(y)
            .cmp(&size(x))
            .then(y.sessions.cmp(&x.sessions))
            .then(a.cmp(b))
    });
    let mut lines = vec![
        "| Path | Added | Removed | Sessions |".to_owned(),
        "| --- | ---: | ---: | ---: |".to_owned(),
    ];
    lines.extend(rows.iter().take(ROWS).map(|(path, c)| {
        format!(
            "| {} | {} | {} | {} |",
            cell(path),
            lines_of(c.added, c.added_unstated, c.changes),
            lines_of(c.removed, c.removed_unstated, c.changes),
            grouped(c.sessions)
        )
    }));
    more(&mut lines, rows.len(), "path", "paths");
    lines
}

/// A line count with the marks the changes pane gives it: an em dash where
/// no call said, and a floor where only some did.
fn lines_of(stated: u64, unstated: u64, changes: u64) -> String {
    match (unstated, changes > unstated) {
        (0, _) => grouped(stated),
        (_, true) => format!("≥{}", grouped(stated)),
        (_, false) => "—".to_owned(),
    }
}

/// Tokens only. Whether a session's tokens were money depends on how each
/// was billed, which `niobe --resume <id>` prints session by session; a
/// dollar sum across sessions billed differently would add unlike things.
fn usage(sessions: &[Folded]) -> Vec<String> {
    if !sessions.iter().any(|s| s.state.totals().measured()) {
        return vec!["— no usage was reported.".to_owned()];
    }
    vec![format!(
        "- {} tokens: {} in · {} out · {} cache read · {}.",
        grouped(sum(sessions, |s| s.totals().tokens())),
        grouped(sum(sessions, |s| s.totals().input)),
        grouped(sum(sessions, |s| s.totals().output)),
        grouped(sum(sessions, |s| s.totals().cache_read)),
        cache_write(
            sum(sessions, |s| s.totals().cache_write),
            sum(sessions, |s| s.totals().cache_write_1h),
            sum(sessions, |s| s.totals().cache_write_unsplit),
        )
    )]
}

/// Every decision the sessions' replies stated, newest first, each with when
/// and in which session: the agent's account, said to be one.
fn decisions(sessions: &[Folded]) -> Vec<String> {
    let mut stated: Vec<(SystemTime, SessionId, &DecisionRecord)> = sessions
        .iter()
        .flat_map(|session| {
            session
                .state
                .decisions()
                .iter()
                .zip(&session.decided_at)
                .map(|(decision, at)| (*at, session.id, decision))
        })
        .collect();
    if stated.is_empty() {
        return vec!["None stated.".to_owned()];
    }
    // Newest first, and stable, so two stated in one reply, dated alike,
    // keep the order the reply gave them: reversing an oldest-first sort
    // would turn them round too.
    stated.sort_by(|(at, id, _), (other_at, other_id, _)| (other_at, other_id).cmp(&(at, id)));
    let mut lines = vec![
        "As each session's agent stated them in its replies or recorded them with Logos: its \
         own account of what it chose, which nothing here checked. Newest first."
            .to_owned(),
        String::new(),
    ];
    // A sub-agent's decision is that agent's account and not the session's,
    // and says so.
    lines.extend(stated.into_iter().map(|(at, id, decision)| {
        let by = match decision.agent {
            Some(_) => ", a sub-agent",
            None => "",
        };
        format!(
            "- {} UTC, session {id}{by}: {}",
            utc_minute(at),
            inline(&decision.summary)
        )
    }));
    lines
}

fn more(lines: &mut Vec<String>, rows: usize, one: &str, many: &str) {
    if rows > ROWS {
        lines.push(String::new());
        lines.push(format!(
            "And {} more.",
            counted((rows - ROWS) as u64, one, many)
        ));
    }
}

fn sum(sessions: &[Folded], of: impl Fn(&SessionState) -> u64) -> u64 {
    sessions
        .iter()
        .map(|session| of(&session.state))
        .fold(0, u64::saturating_add)
}

fn counted(n: u64, one: &str, many: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        _ => format!("{} {many}", grouped(n)),
    }
}

/// Text from a session as one table cell: a `|` would end the cell and a
/// line break the row, so each is written as Markdown reads it back.
fn cell(text: &str) -> String {
    inline(text).replace('|', "\\|")
}

/// Text from a session on one line of the page.
fn inline(text: &str) -> String {
    text.split(['\n', '\r']).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use niobe_core::event::{Event, ToolCallId, ToolOutcome};

    use super::*;

    fn folded(id: u32, events: &[Event]) -> Folded {
        let mut state = SessionState::new();
        for event in events {
            state.apply(event);
        }
        Folded {
            id: id.to_string().parse().expect("a number is a session id"),
            started_at: UNIX_EPOCH + Duration::from_secs(1_789_732_800),
            decided_at: vec![
                UNIX_EPOCH + Duration::from_secs(1_789_732_800);
                state.decisions().len()
            ],
            state,
            cleared: false,
            left: None,
            running: false,
        }
    }

    fn call(id: &str, name: &str, outcome: ToolOutcome) -> [Event; 2] {
        [
            Event::ToolCallStart {
                id: ToolCallId::new(id),
                name: name.to_owned(),
                input: "{}".to_owned(),
                summary: None,
                agent: None,
                touches: Vec::new(),
            },
            Event::ToolCallEnd {
                id: ToolCallId::new(id),
                name: name.to_owned(),
                input: "{}".to_owned(),
                output: String::new(),
                bytes: 0,
                outcome,
                summary: None,
                exit_code: None,
                error: None,
                command: None,
                untrimmed: None,
                decided: None,
                images: Vec::new(),
            },
        ]
    }

    /// The shell's page is the one `niobe overview` prints, written off the
    /// caller's thread and handed over once.
    #[test]
    fn the_shells_page_is_written_on_a_thread_and_handed_over_once() {
        use niobe_tui::Overview as _;

        let dir = tempfile::tempdir().expect("a temporary directory");
        let root = dir.path().join("catalog");
        std::fs::create_dir_all(root.join(".git")).expect("a .git directory");
        let mut page = Page::at(root.clone());
        assert_eq!(page.drain(), None, "nothing was asked for");

        page.load();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let written = loop {
            if let Some(written) = page.drain() {
                break written;
            }
            assert!(std::time::Instant::now() < deadline, "no page arrived");
            std::thread::yield_now();
        };
        assert_eq!(
            written,
            markdown("catalog", &[], Narrowing::default(), None).join("\n")
        );
        assert_eq!(page.drain(), None, "handed over once");
    }

    /// Two clears in a row: each session's running turn is the one the next
    /// clear went on with, and a session whose turn ended is matched to none.
    #[test]
    fn each_clear_is_matched_to_the_running_turn_that_ended_last_before_it() {
        let prompt = || Event::UserMessage {
            text: "/clear".to_owned(),
        };
        let at = |minute: u64| UNIX_EPOCH + Duration::from_secs(1_789_732_800 + minute * 60);
        let bounds = |id: u32, first: u64, clear: bool, last: u64| Bounds {
            key: (id.to_string().parse().expect("a number is a session id"), 0),
            first: Some((at(first), clear)),
            last: Some(at(last)),
        };
        let mut sessions = [
            folded(1, &[prompt(), Event::TurnEnded]),
            folded(2, &[prompt()]),
            folded(3, &[Event::Cleared, Event::TurnEnded, prompt()]),
            folded(4, &[Event::Cleared, Event::TurnEnded]),
            folded(5, &[Event::Cleared, Event::TurnEnded]),
        ];
        let stored = [
            bounds(1, 0, false, 1),
            bounds(2, 2, false, 3),
            bounds(3, 3, true, 6),
            bounds(4, 6, true, 7),
            bounds(5, 9, true, 9),
        ];

        mark_cleared(&mut sessions, &stored);

        assert_eq!(
            sessions.iter().map(|s| s.cleared).collect::<Vec<_>>(),
            [false, true, true, false, false]
        );
    }

    #[test]
    fn the_decisions_are_listed_newest_first_as_the_agents_account_with_session_and_time() {
        let said = |text: &str| Event::AssistantMessage {
            text: text.to_owned(),
            agent: None,
        };
        let mut first = folded(1, &[said("DECISION: kept the cache\nDECISION: no | pipes")]);
        first.decided_at = vec![
            UNIX_EPOCH + Duration::from_secs(1_789_732_800),
            UNIX_EPOCH + Duration::from_secs(1_789_732_860),
        ];
        let mut second = folded(2, &[said("DECISION: left the exporter alone")]);
        second.decided_at = vec![UNIX_EPOCH + Duration::from_secs(1_789_819_200)];

        let lines = decisions(&[first, second]);

        assert_eq!(
            lines,
            [
                "As each session's agent stated them in its replies or recorded them with Logos: its \
                 own account of what it chose, which nothing here checked. Newest first.",
                "",
                "- 2026-09-19 12:00 UTC, session 2: left the exporter alone",
                "- 2026-09-18 12:01 UTC, session 1: no | pipes",
                "- 2026-09-18 12:00 UTC, session 1: kept the cache",
            ]
        );
        assert_eq!(
            decisions(&[folded(3, &[said("No decision.")])]),
            ["None stated."]
        );
    }

    /// Two decisions one reply stated are dated alike, and read in the order
    /// the reply gave them; only between replies is the list newest first.
    #[test]
    fn decisions_stated_in_one_reply_are_listed_in_the_order_it_gave_them() {
        let said = |text: &str| Event::AssistantMessage {
            text: text.to_owned(),
            agent: None,
        };
        let mut one = folded(1, &[said("DECISION: first\nDECISION: second")]);
        let at = UNIX_EPOCH + Duration::from_secs(1_789_732_800);
        one.decided_at = vec![at, at];

        let lines = decisions(&[one]);

        assert_eq!(
            lines.get(2..),
            Some(
                &[
                    "- 2026-09-18 12:00 UTC, session 1: first".to_owned(),
                    "- 2026-09-18 12:00 UTC, session 1: second".to_owned(),
                ][..]
            )
        );
    }

    #[test]
    fn a_decision_a_sub_agent_stated_says_it_was_a_sub_agent_s() {
        let mut session = folded(
            1,
            &[Event::AssistantMessage {
                text: "DECISION: read only the parser".to_owned(),
                agent: Some("a1".into()),
            }],
        );
        session.decided_at = vec![UNIX_EPOCH + Duration::from_secs(1_789_732_800)];

        assert_eq!(
            decisions(&[session])[2],
            "- 2026-09-18 12:00 UTC, session 1, a sub-agent: read only the parser"
        );
    }

    #[test]
    fn a_repository_with_no_sessions_says_so_in_one_line() {
        assert_eq!(
            markdown("niobe", &[], Narrowing::default(), None),
            [
                "# What has been built in niobe",
                "",
                "No sessions recorded in this repository."
            ]
        );
    }

    #[test]
    fn the_overview_keeps_the_newest_sessions_started_on_or_after_a_day() {
        let at = |id: u32, day: u64| Folded {
            started_at: UNIX_EPOCH + Duration::from_secs(day * 86_400),
            ..folded(id, &[])
        };
        let ids = |kept: Vec<Folded>| -> Vec<String> {
            kept.iter().map(|session| session.id.to_string()).collect()
        };
        let all = || vec![at(1, 20_000), at(2, 20_010), at(3, 20_020)];
        let since = niobe_ledger::Date::of(UNIX_EPOCH + Duration::from_secs(20_010 * 86_400));

        assert_eq!(ids(narrowed(all(), Narrowing::default())), ["1", "2", "3"]);
        let last = |n| Narrowing {
            last: Some(n),
            since: None,
        };
        assert_eq!(ids(narrowed(all(), last(2))), ["2", "3"]);
        assert_eq!(ids(narrowed(all(), last(9))), ["1", "2", "3"]);
        let from = Narrowing {
            last: None,
            since: Some(since),
        };
        assert_eq!(ids(narrowed(all(), from)), ["2", "3"]);
        let both = Narrowing {
            last: Some(1),
            since: Some(since),
        };
        assert_eq!(ids(narrowed(all(), both)), ["3"]);
        assert_eq!(
            markdown("niobe", &[], from, None)[2],
            format!(
                "No session recorded in this repository is among the sessions started on {since} or later."
            )
        );
    }

    #[test]
    fn a_session_whose_last_test_run_failed_is_left_open_and_counted() {
        let run = |failed| Event::TestRun {
            id: ToolCallId::new("t"),
            counts: None,
            exit_code: Some(if failed { 101 } else { 0 }),
            failed,
            failures: Vec::new(),
        };
        let red = folded(3, &[run(false), run(true)]);
        let green = folded(4, &[run(true), run(false)]);
        let sessions = [red, green];

        assert_eq!(
            left_open(&sessions, Some(&[])),
            ["- Session 3: its last test run failed — `niobe --resume 3`"]
        );
        let low = lowlights(&sessions);
        assert_eq!(low[0], "- 2 test runs failed.");
        assert!(
            low.contains(&"- Session 3: 1 failed test run — `niobe --resume 3`".to_owned()),
            "{low:?}"
        );
    }

    #[test]
    fn the_files_a_session_changed_that_are_still_uncommitted_are_left_open() {
        let changed = |path: &str| Event::FileChange {
            path: path.to_owned(),
            added: Some(1),
            removed: Some(0),
            hunks: Vec::new(),
            scope: niobe_core::event::ChangeScope::Project,
        };
        let sessions = [
            folded(1, &[changed("src/a.rs"), changed("src/b.rs")]),
            folded(2, &[changed("src/a.rs"), changed("README.md")]),
        ];
        let tree = ["README.md", "src/a.rs", "notes.txt"].map(str::to_owned);

        assert_eq!(
            left_open(&sessions, Some(&tree)),
            ["- 2 files the sessions changed are not committed: `README.md`, `src/a.rs`"]
        );
        assert_eq!(
            left_open(&sessions, Some(&[])),
            ["Nothing: every session ended between turns, and what they changed is committed."]
        );
        assert_eq!(
            left_open(&sessions, None),
            ["- Whether what the sessions changed is committed could not be read from git.",]
        );
    }

    #[test]
    fn a_tool_name_or_path_cannot_break_out_of_its_cell() {
        assert_eq!(cell("a|b\nc"), "a\\|b c");
    }

    #[test]
    fn tools_are_counted_across_sessions_most_used_first() {
        let one = folded(
            1,
            &[
                call("a", "Read", ToolOutcome::Ok),
                call("b", "Bash", ToolOutcome::Failed),
            ]
            .concat(),
        );
        let two = folded(2, &call("c", "Bash", ToolOutcome::Ok));
        assert_eq!(
            tools(&[one, two]),
            [
                "| Tool | Calls | Failed |",
                "| --- | ---: | ---: |",
                "| Bash | 2 | 1 |",
                "| Read | 1 | 0 |",
            ]
        );
    }

    #[test]
    fn a_denied_or_stopped_call_is_not_counted_as_finishing_without_failing() {
        let session = folded(
            1,
            &[
                call("a", "Read", ToolOutcome::Ok),
                call("b", "Bash", ToolOutcome::Failed),
                call("c", "Bash", ToolOutcome::Denied),
                call("d", "Bash", ToolOutcome::Interrupted),
            ]
            .concat(),
        );
        assert_eq!(
            highlights(&[session])[2],
            "- 1 of 4 tool calls finished without failing."
        );
    }

    /// A request the backend owes for until its next bill is folded as a
    /// record of no tokens and no cost, which measured no usage.
    #[test]
    fn sessions_whose_only_records_measured_nothing_report_no_usage() {
        let owed = Event::Usage(niobe_core::event::Usage {
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: "opus-5".to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        });
        assert_eq!(
            usage(&[folded(1, std::slice::from_ref(&owed)), folded(2, &[owed])]),
            ["— no usage was reported."]
        );
    }

    #[test]
    fn a_line_count_no_call_stated_is_a_dash_and_one_some_stated_a_floor() {
        assert_eq!(lines_of(21, 0, 2), "21");
        assert_eq!(lines_of(21, 1, 2), "≥21");
        assert_eq!(lines_of(0, 2, 2), "—");
    }

    #[test]
    fn a_session_stopped_on_an_unanswered_question_is_left_open() {
        let mut events = vec![Event::UserMessage {
            text: "go".to_owned(),
        }];
        events.push(Event::PermissionRequest {
            id: ToolCallId::new("a"),
            tool: "Bash".to_owned(),
            input: "{}".to_owned(),
            target: None,
            proposal: None,
            reason: None,
            agent: None,
            no_standing_answer: false,
        });
        let lines = left_open(&[folded(4, &events)], Some(&[]));
        assert_eq!(
            lines,
            ["- Session 4: stopped waiting on 1 question — `niobe --resume 4`"]
        );
        assert_eq!(
            left_open(&[folded(5, &[])], Some(&[])),
            ["Nothing: every session ended between turns, and what they changed is committed."]
        );
    }

    fn stored(events: Vec<Event>) -> Vec<StoredEvent> {
        events
            .into_iter()
            .zip(1..)
            .map(|(event, seq)| StoredEvent {
                seq,
                at: UNIX_EPOCH + Duration::from_secs(1_789_732_800 + seq),
                event,
            })
            .collect()
    }

    fn read_whole(id: u32, events: Vec<Event>) -> Folded {
        let id = id.to_string().parse().expect("a number is a session id");
        let mut read = fold(id, UNIX_EPOCH, &stored(events), SessionState::new());
        assert_eq!(read.len(), 1, "one conversation");
        read.remove(0).0
    }

    fn prompt() -> Event {
        Event::UserMessage {
            text: "go".to_owned(),
        }
    }

    fn question(id: &str) -> Event {
        Event::PermissionRequest {
            id: ToolCallId::new(id),
            tool: "Bash".to_owned(),
            input: "{}".to_owned(),
            target: None,
            proposal: None,
            reason: None,
            agent: None,
            no_standing_answer: false,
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

    /// The shell records that it was left when the operator quits in the
    /// middle of a turn, and the fold ends the turn there, cut: what was
    /// open when it was left is still what the session left open.
    #[test]
    fn a_session_the_operator_quit_in_the_middle_of_a_turn_is_left_open() {
        let quit_mid_turn = read_whole(1, vec![prompt(), Event::SessionLeft]);
        let quit_on_a_question = read_whole(2, vec![prompt(), question("q"), Event::SessionLeft]);
        let quit_with_an_agent = read_whole(
            3,
            vec![
                prompt(),
                spawned("a1"),
                Event::TurnEnded,
                Event::SessionLeft,
            ],
        );

        assert_eq!(
            left_open(
                &[quit_mid_turn, quit_on_a_question, quit_with_an_agent],
                Some(&[])
            ),
            [
                "- Session 1: stopped in the middle of a turn — `niobe --resume 1`",
                "- Session 2: stopped waiting on 1 question — `niobe --resume 2`",
                "- Session 3: 1 sub-agent never reported an end — `niobe --resume 3`",
            ]
        );
    }

    /// A session a niobe has open now — the shell the overview is opened in,
    /// in the middle of its turn — has stopped nothing: its turn is still
    /// running, and `--resume` would be refused while it is held. Once it is
    /// let go of in the middle of a turn, with no `SessionLeft` recorded, as
    /// a niobe killed outright leaves it, it is left open.
    #[test]
    fn a_session_a_niobe_has_open_now_is_running_rather_than_left_open() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let root = dir.path().join("catalog");
        std::fs::create_dir_all(root.join(".git")).expect("a .git directory");
        let store = repo::open_or_create_store(&root).expect("the store opens");
        let mut recorder = niobe_store::Recorder::new(store);
        recorder.record(&prompt()).expect("the prompt is recorded");
        recorder
            .record(&question("q"))
            .expect("the question is recorded");

        let running = read(&root).expect("the store reads");
        assert_eq!(
            left_open(&running, Some(&[])),
            ["- Session 1: still running in a niobe that has it open"]
        );

        drop(recorder);
        let let_go = read(&root).expect("the store reads");
        assert_eq!(
            left_open(&let_go, Some(&[])),
            ["- Session 1: stopped waiting on 1 question — `niobe --resume 1`"]
        );
    }

    /// A session left in the middle of a turn and taken up again, with a
    /// turn of its own after, finished what it was doing there.
    #[test]
    fn a_session_left_and_taken_up_again_is_open_only_if_it_was_left_again() {
        let carried_on = read_whole(
            1,
            vec![prompt(), Event::SessionLeft, prompt(), Event::TurnEnded],
        );

        assert_eq!(
            left_open(&[carried_on], Some(&[])),
            ["Nothing: every session ended between turns, and what they changed is committed."]
        );
        assert_eq!(
            left_open(&[folded(5, &[])], Some(&[])),
            ["Nothing: every session ended between turns, and what they changed is committed."]
        );
    }

    /// A session whose CLI died on an error, taken up again with
    /// `niobe --resume` and carried on, did not end on that error: the error
    /// is still one it reported, and the session went on past it.
    #[test]
    fn a_session_carried_on_past_the_error_that_ended_its_cli_did_not_end_on_it() {
        let died = || Event::Error {
            message: "the `claude` session ended: exit status 1".to_owned(),
            fatal: true,
        };
        let carried_on = read_whole(
            1,
            vec![
                prompt(),
                died(),
                Event::SessionLeft,
                prompt(),
                Event::TurnEnded,
                Event::SessionLeft,
            ],
        );
        let ended = read_whole(2, vec![prompt(), died(), Event::SessionLeft]);

        assert_eq!(
            lowlights(&[carried_on, ended])[4..],
            [
                "- Session 1: 1 error — `niobe --resume 1`",
                "- Session 2: 1 error, ended on an error: the `claude` session ended: \
                 exit status 1 — `niobe --resume 2`",
            ]
        );
    }

    /// A store at `root`, with a recorder that starts a record of its own
    /// for each list of `records`, every event dated as it says; and the
    /// records' ids, in order.
    fn recorded(
        root: &Path,
        records: &[&[(Event, SystemTime)]],
    ) -> (niobe_store::Recorder, Vec<SessionId>) {
        std::fs::create_dir_all(root.join(".git")).expect("a .git directory");
        let store = repo::open_or_create_store(root).expect("the store opens");
        let mut recorder = niobe_store::Recorder::new(store);
        let mut ids = Vec::new();
        for events in records {
            recorder.start_over();
            for (event, at) in *events {
                recorder
                    .record_at(event, *at)
                    .expect("the event is recorded");
            }
            ids.push(recorder.session().expect("the record was opened"));
        }
        (recorder, ids)
    }

    fn dated(carried: &[StoredEvent]) -> Vec<(Event, SystemTime)> {
        carried
            .iter()
            .map(|stored| (stored.event.clone(), stored.at))
            .collect()
    }

    /// One moment, and that many minutes before it.
    fn minutes_before(minutes: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_789_732_800 - minutes * 60)
    }

    fn clear() -> Event {
        Event::UserMessage {
            text: "/clear".to_owned(),
        }
    }

    /// A clear goes on from the conversation that ended last before it
    /// however long before that was: one opened by a clear two hours
    /// before, from a conversation that had waited an hour on its own clear,
    /// is carried whole, as every record read would carry it.
    #[test]
    fn a_clear_is_carried_from_conversations_that_ended_hours_before_it() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let first: &[(Event, SystemTime)] = &[
            (prompt(), minutes_before(180)),
            (question("q"), minutes_before(180)),
            (clear(), minutes_before(180)),
        ];
        let second: &[(Event, SystemTime)] = &[
            (Event::Cleared, minutes_before(120)),
            (clear(), minutes_before(10)),
        ];
        let third: &[(Event, SystemTime)] = &[(Event::Cleared, minutes_before(0))];
        let (recorder, ids) = recorded(dir.path(), &[first, second, third]);

        let carried =
            carried_into(recorder.store(), ids[2], minutes_before(0)).expect("the store reads");

        assert_eq!(dated(&carried), [first, second].concat());
    }

    /// A record near a clear can hold an older conversation that a clear
    /// recorded far from it took: a store written before the store split
    /// sessions at a clear keeps the conversation a clear inside it opened
    /// in the record the clear was typed in. The clear before that is not
    /// matched to the older conversation for want of the record that took
    /// it, but as every record read matches it.
    #[test]
    fn a_clear_is_not_matched_to_a_conversation_a_clear_outside_the_records_read_took() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let first: &[(Event, SystemTime)] = &[(clear(), minutes_before(180))];
        let split_inside: &[(Event, SystemTime)] = &[
            (clear(), minutes_before(162)),
            (Event::Cleared, minutes_before(90)),
            (clear(), minutes_before(5)),
        ];
        let taking_it: &[(Event, SystemTime)] = &[
            (Event::Cleared, minutes_before(156)),
            (Event::TurnEnded, minutes_before(153)),
        ];
        let second: &[(Event, SystemTime)] = &[
            (Event::Cleared, minutes_before(120)),
            (clear(), minutes_before(1)),
        ];
        let third: &[(Event, SystemTime)] = &[(Event::Cleared, minutes_before(0))];
        let (recorder, ids) =
            recorded(dir.path(), &[first, split_inside, taking_it, second, third]);

        let carried =
            carried_into(recorder.store(), ids[4], minutes_before(0)).expect("the store reads");

        assert_eq!(dated(&carried), [first, second].concat());
    }
}
