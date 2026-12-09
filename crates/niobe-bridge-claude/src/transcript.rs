// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The session transcripts the `claude` CLI keeps for itself, read.
//!
//! The CLI writes every session it runs to a JSON Lines file of its own, one
//! directory per working directory it has run in. Niobe reads those files and
//! writes nothing back: the CLI's store is the CLI's, and the only thing Niobe
//! does with what it finds there is show it and hand the session id to
//! `--resume`, which is the CLI's own way of continuing a conversation.
//!
//! Nothing here goes near a credential. The transcripts hold messages, tool
//! calls and token counts; the CLI's tokens live elsewhere in its
//! configuration directory and are never opened.
//!
//! # The transcript is not the stream
//!
//! The file carries the same messages as the live protocol in envelopes of its
//! own, so the folding is [`Translator`]'s and only the envelopes are read
//! here. Five differences are the reason this module exists:
//!
//! * **The operator's turns are in it.** A live session's prompts are ones
//!   Niobe sent, so the translator drops the CLI's echo of them; a transcript
//!   is the only record of what was said, so its user turns become
//!   [`Event::UserMessage`].
//! * **Usage is on the message, and repeated.** One API response is written
//!   out as several records — one per run of content blocks — each with the
//!   `usage` the CLI had when it wrote it. Mostly the figures repeat; where
//!   they move it is `output_tokens` growing, and the last record carries the
//!   largest, so one per `message.id` is counted, from its last record; see
//!   [`last_usage`].
//! * **There is no `result` line, and the bill is under other names.** What the
//!   session cost is in a `cost-state` record the CLI writes when it leaves,
//!   whose `modelUsage` is the same running total per model that closes a live
//!   turn — but keyed by the id the session was *billed* under, which is not
//!   the id its messages named. What one covers is therefore counted from it
//!   alone, and what none does — a session the CLI has not closed yet, or the
//!   turns a resumed session took after the last time it was — is counted
//!   from its messages; see [`Fold::assistant`] for why the two cannot both
//!   count the same message. The CLI writes one each time a process leaves,
//!   so a resumed session's file holds several, each the running total up to
//!   where it stands.
//! * **Most records are the CLI's own furniture.** Attachments, file
//!   snapshots and queue operations say nothing about what the session did,
//!   what it changed or what it cost. They are named here so that they are
//!   passed over in silence rather than reported as messages Niobe cannot
//!   read. The one piece of furniture that is read is the CLI's title for the
//!   session, which becomes [`Event::Titled`]; a transcript the CLI never
//!   titled is titled by the first prompt the operator typed.
//! * **A sub-agent's messages are not in it.** The CLI writes each agent's
//!   conversation to a transcript of its own, in a directory named after the
//!   session, and the session's file says only that the agent was launched
//!   and, later, that it stopped. Each agent's own messages — its calls, its
//!   edits, the model it ran on — are read from its file and folded in where
//!   the CLI's timestamps put them among the session's, which is where the
//!   live stream would have shown them; see [`side_files`] and [`Threads`].
//!
//! A live event is dated by the clock as it arrives; a transcript's is dated
//! by the `timestamp` of the record it was read from, which [`timed`] carries
//! out beside it. A record with no stamp — most of the furniture — dates
//! nothing, and what the reader says itself has no time either.
//!
//! [`Event::Titled`]: niobe_core::event::Event::Titled
//!
//! [`Event::UserMessage`]: niobe_core::event::Event::UserMessage

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use niobe_core::event::{Backend, CompactTrigger, Event, SessionMeta};

use crate::backward::{self, Found};
use crate::conformance;
use crate::spilled;
use crate::stamp;
use crate::translate::Spent;
use crate::translate::{self, Counts, RecordedAgent, Translator};
use crate::wire;

/// The directory under the CLI's own configuration directory that holds one
/// directory per working directory it has run in.
const PROJECTS: &str = "projects";

/// The extension the CLI gives a transcript.
const EXTENSION: &str = "jsonl";

/// The largest transcript read back whole, in bytes. What a session last
/// recorded spending is read from the file's end, at any size; see [`spent`].
///
/// The largest of the 1,052 transcripts on the machine this was written on,
/// 3 October 2026, was 49 MB. A file five times that is not a session anyone
/// will read back, and holding more of one in memory would cost the shell
/// more than its history is worth.
const LIMIT: u64 = 256 * 1024 * 1024;

/// How many records of one file are read, the rest left out with a warning.
///
/// Every record is held while the file is read, and the CLI's directory holds
/// whatever was put there: under [`LIMIT`] alone, a file of the shortest
/// lines a record can be is sixteen million of them. The longest session on
/// the machine this was written on, 4 November 2026, held 43,811 records in
/// 469 MB, so a session that reaches this has never been written.
const RECORDS: usize = 1_000_000;

/// What the CLI wraps a turn it wrote itself in, rather than one the operator
/// typed: a slash command as the CLI expanded it, and the output of one; a
/// command the operator ran in the CLI's own `!` mode, and what it printed.
///
/// Read off transcripts recorded by Claude Code 2.1.277 on 18 September 2026,
/// and the `!` mode's off 2.1.308 on 3 November 2026. Only the session list
/// and the caption use this — the line that says what a session was about
/// skips over it.
const CLI_WROTE_IT: [&str; 4] = [
    "<command-name>",
    "<local-command-stdout>",
    "<bash-input>",
    "<bash-stdout>",
];

/// What the CLI puts where a message's model would be when it wrote the
/// message itself rather than asking a model for it — the line it shows when a
/// request failed, and the like. Read off the transcripts above, where it
/// stands against exactly the messages no model produced.
const NO_MODEL: &str = "<synthetic>";

/// The directory beside a session's transcript, named after the session, that
/// holds its sub-agents' own transcripts.
const SUB_AGENTS: &str = "subagents";

/// What the CLI ends the name of a sub-agent's description file with. The
/// transcript beside it has the same name with [`EXTENSION`] in its place.
const META: &str = ".meta.json";

/// The `commandMode` of the attachment the CLI writes when background work
/// stops while a turn is running, and the notification is folded into that
/// turn rather than starting one of its own.
///
/// Read off the transcripts on the machine this was written on, 25 September
/// 2026: 1,841 such attachments from 2.1.241 to 2.1.281, 1,609 of them naming a
/// call in `<tool-use-id>`. Without it, an agent that finished while its
/// session was working would read back as running for ever.
const QUEUED_NOTIFICATION: &str = "task-notification";

/// The `commandMode` of the attachment the CLI writes when a prompt reaches a
/// turn that is still running, which the CLI hands the model with the next
/// result rather than as a turn of its own and keeps no user turn for.
const QUEUED_PROMPT: &str = "prompt";

/// The `origin.kind` of a queued prompt the operator typed. Read off the
/// transcripts on the machine this was written on, 3 November 2026: of 214
/// queued prompts from 2.1.285 to 2.1.316, each attached to a call's result
/// in a running turn, 24 were the operator's and marked so; 189 were a
/// sub-agent's report handed back (`peer`, marked `isMeta`) and one the CLI's
/// own `auto-continuation`, neither of which the operator said.
const TYPED: &str = "human";

/// The variable the CLI takes its configuration directory from.
pub const CONFIG_DIR_VAR: &str = "CLAUDE_CONFIG_DIR";

/// The directory under the home directory the CLI keeps its state in when
/// [`CONFIG_DIR_VAR`] does not say.
const DEFAULT_DIR: &str = ".claude";

/// The CLI's own configuration directory: what [`CONFIG_DIR_VAR`] names, and
/// `~/.claude` where nothing does.
///
/// Only an absolute `configured` counts. A relative one names a different
/// directory from every working directory, and Niobe's is not always the one
/// the CLI is started in; resolving it here would be a guess at which.
///
/// `None` is a machine that says neither, where there is nothing to look in.
pub fn config_dir(configured: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    let absolute = |dir: &OsStr| Some(PathBuf::from(dir)).filter(|dir| dir.is_absolute());
    configured
        .and_then(absolute)
        .or_else(|| absolute(home?).map(|home| home.join(DEFAULT_DIR)))
}

/// The directory the CLI writes `cwd`'s transcripts into, under `config` —
/// its own configuration directory.
///
/// The CLI names the directory after the working directory with every
/// character but an ASCII letter or digit replaced by `-`, and where that name
/// is longer than [`NAME_LIMIT`] it keeps the first [`NAME_LIMIT`] characters
/// and appends a hash of the whole path. Read off the `claude` 2.1.282 binary
/// on 26 September 2026, where the rule is
/// `e.replace(/[^a-zA-Z0-9]/g,"-")`. On the machine this was written on, all
/// forty directories whose transcripts record a `cwd` matched it under that
/// rule, and the ten others record none.
///
/// The hash is not reproduced. It is the runtime's own string hash, which
/// Niobe has no copy of, and a guessed one would read as "no sessions" the
/// day the runtime changed it. A long path is found instead by the `cwd` the
/// transcripts under each candidate recorded; see [`hashed`].
pub fn directory(config: &Path, cwd: &Path) -> PathBuf {
    let projects = config.join(PROJECTS);
    let flattened = flatten(cwd);
    match flattened.get(..NAME_LIMIT) {
        // Every character of the flattened name is ASCII, so the cut is on a
        // character boundary and `get` only fails where the name is short.
        Some(kept) if flattened.len() > NAME_LIMIT => {
            hashed(&projects, kept, cwd).unwrap_or_else(|| projects.join(kept))
        }
        _ => projects.join(flattened),
    }
}

/// How long a directory name the CLI makes of a working directory may be
/// before it is cut and a hash appended.
const NAME_LIMIT: usize = 200;

/// `cwd` flattened into a directory name as the CLI flattens it.
///
/// The CLI's pattern has no `u` flag, so it replaces UTF-16 code units rather
/// than characters: a character outside the basic plane is two dashes.
fn flatten(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .flat_map(|c| {
            let (kept, dashes) = if c.is_ascii_alphanumeric() {
                (Some(c), 0)
            } else {
                (None, c.len_utf16())
            };
            kept.into_iter().chain(std::iter::repeat_n('-', dashes))
        })
        .collect()
}

/// Among the directories under `projects` named `kept` followed by a hash,
/// the one whose transcripts recorded `cwd` as where they ran.
///
/// Two working directories that share their first [`NAME_LIMIT`] flattened
/// characters differ only in the hash, so the prefix alone cannot choose.
fn hashed(projects: &Path, kept: &str, cwd: &Path) -> Option<PathBuf> {
    let named = format!("{kept}-");
    std::fs::read_dir(projects)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&named))
        .map(|entry| entry.path())
        .find(|dir| ran_in(dir, cwd))
}

/// Whether a transcript in `dir` recorded `cwd` as the directory it ran in.
fn ran_in(dir: &Path, cwd: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(OsStr::to_str) == Some(EXTENSION))
        .any(|path| recorded_cwd(&path).is_some_and(|recorded| recorded == cwd))
}

/// The directory the transcript at `path` recorded running in, where that is
/// a directory other than `cwd`; nothing where it is `cwd` or says none.
pub fn ran_elsewhere(path: &Path, cwd: &Path) -> Option<PathBuf> {
    recorded_cwd(path).filter(|ran| ran != cwd)
}

/// The working directory the transcript at `path` says it ran in: the first
/// `cwd` any of its records carries. The CLI's own bookkeeping records that
/// open a file carry none, so the first line is not enough.
fn recorded_cwd(path: &Path) -> Option<PathBuf> {
    #[derive(Deserialize)]
    struct Placed {
        cwd: Option<PathBuf>,
    }
    lines(open(path).ok()?)
        .filter_map(|line| wire::from_line::<Placed>(&line).ok())
        .map(|(placed, _)| placed)
        .find_map(|placed| placed.cwd)
}

/// The worktree the claude CLI takes session `session` back into when it is
/// resumed from the transcript at `path`: where the last `worktree-state`
/// record of that session says it is, by its `worktreePath`, or its record
/// as written where it names none; nothing where no record says so or the
/// last says `null`, the session having left it.
///
/// The 2.1.333 CLI appends one each time the session enters or leaves a
/// worktree, and again with the session's other records, keeps the last of
/// each session's as it loads the file, and on `--resume` makes the
/// worktree the directory it reads its project and local settings from.
/// A record cut off writing is passed over, as the CLI passes it over.
pub fn worktree(path: &Path, session: &str) -> Result<Option<String>, TranscriptError> {
    #[derive(Deserialize)]
    struct State {
        #[serde(rename = "type")]
        kind: Option<String>,
        #[serde(rename = "sessionId")]
        session: Option<String>,
        #[serde(rename = "worktreeSession", default)]
        worktree: Option<serde_json::Value>,
    }

    let file = open(path).map_err(|error| TranscriptError::File {
        path: path.to_path_buf(),
        error,
    })?;
    let mut reader = BufReader::new(file);
    let mut bytes = Vec::new();
    let mut last = None;
    // One buffer for every line, and only a line naming the record decoded:
    // a resume reads the whole transcript, which holds hundreds of
    // megabytes of other records.
    loop {
        bytes.clear();
        match reader.read_until(b'\n', &mut bytes) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if !holds(&bytes, b"worktree-state") {
            continue;
        }
        let line = String::from_utf8_lossy(trimmed(&bytes));
        let Ok((state, _)) = wire::from_line::<State>(&line) else {
            continue;
        };
        if state.kind.as_deref() == Some("worktree-state")
            && state.session.as_deref() == Some(session)
        {
            last = state.worktree;
        }
    }
    Ok(last.map(|worktree| match worktree.get("worktreePath") {
        Some(serde_json::Value::String(path)) => path.clone(),
        _ => worktree.to_string(),
    }))
}

/// The lines of `file`, with anything in them that is not UTF-8 read as
/// U+FFFD, as [`read`] reads a whole transcript, until the file ends or
/// cannot be read further.
///
/// A record the CLI was cut off writing inside a character is a line that
/// does not parse, and is passed over like any other: a reader that stopped
/// at it would leave every record after it unread — among them the one that
/// says where the session ran.
fn lines(file: std::io::Take<File>) -> impl Iterator<Item = String> {
    BufReader::new(file)
        .split(b'\n')
        .map_while(Result::ok)
        .map(|line| String::from_utf8_lossy(trimmed(&line)).into_owned())
}

/// `line` without the line break it ends with, a carriage return before it
/// included.
fn trimmed(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Whether `bytes` hold `needle` anywhere, read as bytes so that nothing is
/// decoded to look.
fn holds(bytes: &[u8], needle: &[u8]) -> bool {
    // `windows` takes no width of nothing, and every text holds nothing.
    needle.is_empty() || bytes.windows(needle.len()).any(|window| window == needle)
}

/// One session the CLI has recorded for a working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    /// The id the CLI calls the session by, which is the file's name without
    /// its extension and the id its `--resume` takes.
    pub id: String,
    /// The file it was read from.
    pub path: PathBuf,
    /// When the CLI last wrote to it. `None` where the filesystem did not say.
    pub last_at: Option<SystemTime>,
    /// The first turn the CLI did not write itself, where the transcript has
    /// one.
    pub first_prompt: Option<String>,
    /// Whether the CLI recorded the session as started by a program over its
    /// SDK protocol rather than at a terminal: its records' `entrypoint` names
    /// the SDK. Such a session's prompts were written by a script or an
    /// orchestrating agent. A Niobe session is one too, since Niobe drives the
    /// CLI the same way, and is read from Niobe's own store. A transcript that
    /// names no entrypoint, as older releases' do not, is not marked.
    pub scripted: bool,
}

/// Why a transcript could not be read.
#[derive(Debug)]
pub enum TranscriptError {
    /// The directory of transcripts could not be listed.
    Directory {
        /// The directory that was being listed.
        path: PathBuf,
        /// What the operating system said.
        error: std::io::Error,
    },
    /// One transcript could not be read.
    File {
        /// The file that was being read.
        path: PathBuf,
        /// What the operating system said.
        error: std::io::Error,
    },
}

impl std::fmt::Display for TranscriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Directory { path, error } => write!(
                f,
                "cannot read the claude sessions in {}: {error}",
                path.display()
            ),
            Self::File { path, error } => {
                write!(f, "cannot read {}: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for TranscriptError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Directory { error, .. } | Self::File { error, .. } => Some(error),
        }
    }
}

/// The sessions the CLI has recorded in `dir` for the working directory
/// `cwd`, newest first.
///
/// The CLI names a directory of transcripts after the working directory with
/// every character but an ASCII letter or digit made a `-`, so `/w/b-c` and
/// `/w/b/c`, or two folders named in another script with as many characters,
/// share one. A transcript that recorded running in a directory other than
/// `cwd` is that directory's session and is left out: offered here, opening it
/// would carry another repository's conversation on in this one. One that
/// records no directory, as some older releases' do not, is listed.
///
/// A directory that is not there is a working directory the CLI has never run
/// in, which is a list of no sessions and not a failure.
///
/// A transcript whose first turn cannot be read is still listed, with no
/// prompt against it: the id is what continues the session, and a file that
/// cannot be read reports itself when it is.
pub fn list(dir: &Path, cwd: &Path) -> Result<Vec<Transcript>, TranscriptError> {
    let failed = |error: std::io::Error| TranscriptError::Directory {
        path: dir.to_path_buf(),
        error,
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(failed(error)),
    };

    let mut transcripts = Vec::new();
    for entry in entries {
        let entry = entry.map_err(failed)?;
        let path = entry.path();
        if path.extension().and_then(OsStr::to_str) != Some(EXTENSION) {
            continue;
        }
        let Some(id) = path.file_stem().and_then(OsStr::to_str) else {
            continue;
        };
        let opening = opening(&path);
        if opening.cwd.as_deref().is_some_and(|ran| ran != cwd) {
            continue;
        }
        transcripts.push(Transcript {
            id: id.to_owned(),
            last_at: entry.metadata().ok().and_then(|at| at.modified().ok()),
            first_prompt: opening.first_prompt,
            scripted: opening.entrypoint.as_deref().is_some_and(is_sdk),
            path,
        });
    }

    // Newest first, and by id where two carry the same time or none — a
    // listing whose order changed between runs would be one nobody could read
    // twice. A transcript the filesystem gave no time for sorts last, because
    // `None` is not a claim that it is old.
    transcripts.sort_by(|a, b| b.last_at.cmp(&a.last_at).then_with(|| a.id.cmp(&b.id)));
    Ok(transcripts)
}

/// How far from its end a transcript is searched for the last `cost-state`.
///
/// The CLI writes one as each process leaves, so a session resumed after a
/// clean exit has it among its last lines; what comes after one is a process
/// that ran without leaving cleanly, and a gibibyte of that is not a session
/// the CLI could resume. The bound is for a file that is not a transcript at
/// all — a sparse file of terabytes would otherwise be read to its start.
const SPENT_REACH: u64 = 1024 * 1024 * 1024;

/// The longest `cost-state` record read. One holds a few hundred bytes for
/// each model the session ran; a line longer than this is read by its start,
/// which is a record cut off where it is the CLI's accounting.
const COST_STATE_LONGEST: usize = 1024 * 1024;

/// What the transcript at `path` last recorded the session as spending: the
/// running totals the CLI restores when that session is resumed, which the
/// resumed process's first turn reports on top of. Nothing where the CLI never
/// wrote a `cost-state`, which is a session it did not leave cleanly.
///
/// The last `cost-state` record alone is the one the CLI restores, if it
/// restores any. A process killed outright writes none, so after one the
/// last record is the process's before it, which holds nothing of the killed
/// one's spend, and nothing says whether the CLI started next restores it or
/// counts from nothing. A session carried on past such a kill is handed its
/// spend as unknown instead of this ([`crate::Session::next`]); read back,
/// what the killed process's messages reported beyond the accounting after
/// them is counted from them and owed for. Where the last record
/// cannot be read — a field of a shape this build does not know, or a record
/// the CLI was cut off writing — the spend is [`Spent::unknown`] and not an
/// older record's figure, which would count the turns in between again as
/// measured on the resumed session's first result.
///
/// The file is read from its end, so a history too long to read back whole
/// still says what it spent: the record the CLI writes as it leaves is among
/// its last lines.
pub fn spent(path: &Path) -> Result<Spent, TranscriptError> {
    spent_within(path, SPENT_REACH)
}

/// [`spent`], searching no further than `reach` bytes from the file's end.
fn spent_within(path: &Path, reach: u64) -> Result<Spent, TranscriptError> {
    let found = backward::find(path, reach, COST_STATE_LONGEST, last_spent).map_err(|error| {
        TranscriptError::File {
            path: path.to_path_buf(),
            error,
        }
    })?;
    Ok(match found {
        Found::Line(spent) => spent,
        Found::Nothing => Spent::default(),
        Found::Beyond => Spent::unknown(format!(
            "no cost-state record in the transcript's last {} MiB",
            reach / (1024 * 1024)
        )),
    })
}

/// What `line` says was spent, where it is the CLI's `cost-state` record.
fn last_spent(line: &str) -> Option<Spent> {
    if !line.contains(r#""cost-state""#) {
        return None;
    }
    match wire::from_line::<Line>(line).map(|(record, _)| record) {
        Ok(Line::CostState(record)) => Some(Spent::from_model_usage(&record.model_usage)),
        // Another record that happens to name the type, a message that talks
        // about it: not the CLI's accounting.
        Ok(_) => None,
        Err(error) if is_cost_state(line) => Some(Spent::unknown(format!(
            "the transcript's last cost-state record cannot be read: {error}"
        ))),
        Err(_) => None,
    }
}

/// Whether `line`, which this build could not read as a record, is a
/// `cost-state` one: its `type` says so, or it was cut off in the middle of
/// writing what begins by saying so.
fn is_cost_state(line: &str) -> bool {
    match wire::from_line::<serde_json::Value>(line) {
        Ok((value, _)) => value.get("type").and_then(|t| t.as_str()) == Some("cost-state"),
        Err(_) => line.trim_start().starts_with(r#"{"type":"cost-state""#),
    }
}

/// One event a transcript folded to, and when the CLI recorded the record it
/// came from.
#[derive(Debug, Clone, PartialEq)]
pub struct Timed {
    /// What happened.
    pub event: Event,
    /// The `timestamp` of the record the event was read from. Every event one
    /// record folds to carries that record's time, and nothing is
    /// interpolated between two records. `None` where the record carries no
    /// stamp, as the CLI's bookkeeping records do not, where the stamp is not
    /// in the shape the CLI writes, and for what the reader says itself
    /// rather than reads off a record — the session's caption, a warning
    /// about the release that wrote it.
    pub at: Option<SystemTime>,
}

/// Everything the transcript at `path` says happened, as events, for a session
/// running under `profile` in `cwd`; [`timed`] without the times.
pub fn events(path: &Path, profile: &str, cwd: &Path) -> Result<Vec<Event>, TranscriptError> {
    Ok(timed(path, profile, cwd)?
        .into_iter()
        .map(|timed| timed.event)
        .collect())
}

/// Everything the transcript at `path` says happened, as events, for a session
/// running under `profile` in `cwd`, each at the time the CLI recorded it.
///
/// A line that cannot be read becomes a warning entry and the rest of the file
/// is still folded, exactly as on the live stream: a transcript written by a
/// newer CLI than this build knows must not take the history with it.
pub fn timed(path: &Path, profile: &str, cwd: &Path) -> Result<Vec<Timed>, TranscriptError> {
    timed_within(path, profile, cwd, EVENTS)
}

/// How many events a transcript is read to, the rest left out with a
/// warning. Every event is held, and a record can make several: a file of
/// a million of the shortest calls made millions, and gigabytes. The
/// longest session on the machine this was written on, 4 November 2026,
/// made 24,602 from 81 MiB, so a session of the 256 MiB a file is read to
/// would make some 80,000. The count is checked between records, and one
/// record within [`wire::VALUES`] makes a few tens of thousands at most.
const EVENTS: usize = 200_000;

/// [`timed`], read to `most` events.
fn timed_within(
    path: &Path,
    profile: &str,
    cwd: &Path,
    most: usize,
) -> Result<Vec<Timed>, TranscriptError> {
    let text = read(path)?;
    let id = path
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_owned();

    // Read once, then folded: whether a message is covered by an accounting
    // decides where its tokens are counted from, and the record that says so
    // comes after it.
    let (read, cut) = records(&text, RECORDS);
    let mut accountings = VecDeque::new();
    let mut titled = false;
    let mut first_prompt = None;
    // Each record is glanced at for its type, and read whole only where the
    // fold must know what it says before it folds anything: reading every
    // record whole once more cost seconds over a file of large ones.
    for record in &read {
        let Ok((glance, _)) = wire::from_line::<Glance>(record.line) else {
            continue;
        };
        match glance.kind.as_deref() {
            Some("cost-state") => {
                if let Ok(Line::CostState(accounting)) = record.parse().record {
                    accountings.push_back(accounting.started());
                }
            }
            Some("ai-title") => titled |= matches!(record.parse().record, Ok(Line::AiTitle(_))),
            Some("user") if first_prompt.is_none() => {
                first_prompt = record.parse().record.ok().as_ref().and_then(prompt);
            }
            Some(_) | None => {}
        }
    }
    let Sides {
        read: mut sides,
        left_out,
    } = side_files(path, LIMIT, SIDE_FILES);
    // One agent has one file. Where two name the same call, the first by name
    // is read and the other is said to have been passed over, with the call:
    // read in turn they would replace each other, and which won would depend
    // on the directory.
    let mut passed_over: Vec<(String, String)> = Vec::new();
    sides.dedup_by(|later, kept| {
        let same = later.call == kept.call;
        if same {
            passed_over.push((later.call.clone(), later.file.clone()));
        }
        same
    });
    let mut threads = Threads::read(&sides, RECORDS.saturating_sub(read.len()));
    let last_usage = last_usage(read.iter().chain(threads.records()));
    let agents = sides
        .iter()
        .map(|side| (side.call.clone(), recorded_agent(&side.text)))
        .collect();

    let mut fold = Fold::new(profile, cwd, id.clone(), accountings, agents).counting(last_usage);
    fold.most = most;
    if cut {
        fold.out.push(cut_short("the transcript's records"));
    }
    if left_out > 0 {
        fold.out.push(translate::warn(format!(
            "the session has more sub-agents' files than are read — more than {SIDE_FILES}, or \
             more than {} MiB between them: {left_out} of them are not read, and what they hold \
             is not counted",
            LIMIT / (1024 * 1024)
        )));
    }
    for file in &threads.cut {
        fold.out
            .push(cut_short(&format!("the sub-agent records in `{file}`")));
    }
    for (call, file) in passed_over {
        fold.out.push(translate::warn(format!(
            "two files of sub-agent records name the call `{call}`: `{file}` is not read, and \
             what it holds is not counted"
        )));
    }
    // A session the CLI never titled is captioned by what the operator first
    // asked. Said here rather than left to the first message, because the
    // first message in a transcript may be one the CLI wrote itself.
    if !titled && let Some(title) = first_prompt {
        fold.out.push(Event::Titled { title });
    }
    // Before anything is folded: what was recorded by a release nobody has
    // read is read at the operator's own risk, and a session imported from one
    // is read without anyone watching it happen.
    if let Some(version) = release_of(&text)
        && !conformance::recorded(&version)
    {
        fold.out
            .push(translate::warn(conformance::unrecorded(&version)));
    }
    let next_stamps = next_stamps(&read);
    for (record, next_stamp) in read.into_iter().zip(next_stamps) {
        if fold.full() {
            break;
        }
        // The session's own file is kept in the order the CLI wrote it, which
        // is not always the order of its stamps: an agent's records go in
        // before the first of the session's that was stamped after them.
        if let Some(at) = &record.at {
            threads.fold_before(Some(at), &mut fold);
        }
        // A `cost-state` carries no stamp, and covers everything the process
        // wrote before it left — an agent's records stamped after the
        // session's last record before it among them, where the operator
        // left while a background agent was still writing. Those go in ahead
        // of it, or the accounting would be settled before them and each of
        // their responses counted again on top of it.
        let parsed = record.parse();
        if matches!(parsed.record, Ok(Line::CostState(_))) {
            threads.fold_before(next_stamp.as_deref(), &mut fold);
        }
        threads.spawned_in(&parsed.record);
        fold.record(&record, parsed, None);
    }
    threads.fold_before(None, &mut fold);
    if fold.full() {
        fold.out.push(translate::warn(format!(
            "the transcript makes more than {most} entries, more than any session does: what \
             comes after them is not read, and is not counted"
        )));
    }
    let mut timed = fold.timed();
    name_the_conversation(&mut timed, profile, id);
    Ok(timed)
}

/// Whether `record`, the session's own, says the failure the translator
/// holds from the message before it was the turn's, as the live `result`
/// that repeats it or the output ending does: a message the session went on
/// with, after which no stop forgets it; a turn that says something, which
/// a prompt starts; and the accounting the CLI writes as it leaves.
///
/// Not the interrupt note, which says the operator's stop cut the request
/// and has the translator forget it. Nor what the CLI writes between the
/// two where a stop cuts a call — the call's result, refused, in a turn of
/// its own, as 2.1.332 writes it — or anything that settles nothing on the
/// live stream: those leave the failure held for what follows.
fn settles_a_held_failure(record: &Result<Line, serde_json::Error>) -> bool {
    match record {
        Ok(Line::User(user)) => {
            let content = user.message.content.as_ref();
            says_something(content) && !wire::says_interrupted(content)
        }
        Ok(Line::Assistant(_) | Line::CostState(_)) => true,
        Ok(
            Line::PermissionMode(_)
            | Line::AiTitle(_)
            | Line::Attachment(_)
            | Line::System(_)
            | Line::Aside
            | Line::Unknown,
        )
        | Err(_) => false,
    }
}

/// Whether `content` holds any of what [`said`] reads as prose, without
/// putting it together: a turn of nothing but the results of calls says
/// nothing.
fn says_something(content: Option<&wire::Content>) -> bool {
    match content {
        Some(wire::Content::Text(text)) => !text.trim().is_empty(),
        Some(wire::Content::Blocks(blocks)) => blocks.iter().any(|block| match block {
            wire::Block::Text { text } => !text.trim().is_empty(),
            wire::Block::ToolUse { .. }
            | wire::Block::ToolResult { .. }
            | wire::Block::Thinking { .. }
            | wire::Block::Other => false,
        }),
        None => false,
    }
}

/// Opens `timed` with what conversation it is, where no reply in it named a
/// model: the CLI says which conversation it is only with the model a reply
/// ran on, and a transcript with none — commands run, a prompt left before
/// any answer — would otherwise be read in as a session carrying no
/// conversation on, which is listed beside the conversation it was read from
/// and opened as a new one.
fn name_the_conversation(timed: &mut Vec<Timed>, profile: &str, id: String) {
    let named = timed
        .iter()
        .any(|timed| matches!(timed.event, Event::SessionMeta(_)));
    if named || id.is_empty() {
        return;
    }
    timed.insert(
        0,
        Timed {
            event: Event::SessionMeta(SessionMeta {
                backend: Backend::Claude,
                profile: profile.to_owned(),
                model: None,
                backend_session: Some(id),
            }),
            at: None,
        },
    );
}

/// For each of `records`, the stamp of the first record after it that has
/// one, or nothing where none after it does.
fn next_stamps(records: &[Record<'_>]) -> Vec<Option<String>> {
    let mut next = None;
    let mut stamps: Vec<Option<String>> = records
        .iter()
        .rev()
        .map(|record| {
            let after = next.clone();
            if let Some(at) = &record.at {
                next = Some(at.clone());
            }
            after
        })
        .collect();
    stamps.reverse();
    stamps
}

/// The text of the transcript at `path`, with anything that is not UTF-8 in
/// it read as U+FFFD.
///
/// A CLI stopped while it writes a record can cut it inside a character, and
/// a file read as strict UTF-8 is then not read at all — the whole history
/// gone over the one record that was never finished. Read this way, the cut
/// record is a last line that does not parse, which [`records`] leaves out.
fn read(path: &Path) -> Result<String, TranscriptError> {
    let mut bytes = Vec::new();
    open(path)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .map_err(|error| TranscriptError::File {
            path: path.to_path_buf(),
            error,
        })?;
    // The text is kept as read where it is UTF-8, as it almost always is,
    // rather than copied: a copy is the whole file again.
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
}

/// The file at `path`, opened to be read no further than [`LIMIT`], where it
/// is a regular file no larger than that.
///
/// The CLI's directory is the operator's, but what is in it is whatever was
/// put there: a FIFO named as a transcript would hold the open until something
/// wrote to it, and a device or a file of gigabytes would be read into memory
/// whole. Either is refused without waiting on it or reading it. One that
/// grows past the limit while it is read is cut there, and its last record,
/// cut with it, is left out as one still being written would be.
fn open(path: &Path) -> std::io::Result<std::io::Take<File>> {
    let file = spilled::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if metadata.len() > LIMIT {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("larger than {} MiB", LIMIT / (1024 * 1024)),
        ));
    }
    Ok(file.take(LIMIT))
}

/// One record of a transcript, as read, with the time the CLI stamped on it.
struct Record<'a> {
    line: &'a str,
    /// When the CLI wrote it: `2026-09-19T11:14:47.000Z`, always to the
    /// millisecond and always in UTC, so that two stamps compare as text.
    /// Measured on the machine this was written on, 26 September 2026: all
    /// 143,141 stamps in the sessions that ran sub-agents, and in their
    /// agents' files, were written that way.
    at: Option<String>,
}

impl Record<'_> {
    /// The record read, which is done as it is needed and not held: a line's
    /// JSON read into values takes many times the line, and a transcript held
    /// read whole took fifty times its size where its lines held many small
    /// values.
    fn parse(&self) -> Parsed {
        match wire::from_line::<Line>(self.line) {
            Ok((record, mended)) => Parsed {
                record: Ok(record),
                mended,
            },
            Err(error) => Parsed {
                record: Err(error),
                mended: wire::Mended::default(),
            },
        }
    }
}

/// One record of a transcript, read.
struct Parsed {
    record: Result<Line, serde_json::Error>,
    /// What the record read only once it was mended of — each half of a
    /// surrogate pair it held alone read as U+FFFD, or what it nested
    /// deeper than serde_json reads left out — which is said where it is
    /// folded.
    mended: wire::Mended,
}

/// Every record of the transcript `text`, in the order it holds them.
///
/// The CLI writes a record as a line and its line break, so a transcript
/// whose CLI is still running can end part-way through the next one. A last
/// line with no break after it that does not read is that record on its way
/// and is left out; one that reads is whole, and is kept. Past `room`
/// records none is, and the file is said to have been cut.
fn records(text: &str, room: usize) -> (Vec<Record<'_>>, bool) {
    #[derive(Deserialize)]
    struct Stamp {
        timestamp: Option<String>,
    }

    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let mut records: Vec<Record<'_>> = lines
        .by_ref()
        .take(room)
        .map(|line| Record {
            line,
            at: wire::from_line::<Stamp>(line)
                .ok()
                .and_then(|(stamp, _)| stamp.timestamp),
        })
        .collect();
    let cut = lines.next().is_some();
    if !cut
        && !text.ends_with('\n')
        && records
            .last()
            .is_some_and(|last| wire::from_line::<Line>(last.line).is_err())
    {
        records.pop();
    }
    (records, cut)
}

/// The warning that the records in `file` are past the [`RECORDS`] the
/// session's files are read to, and are not read.
fn cut_short(file: &str) -> Event {
    translate::warn(format!(
        "{file} go past the {RECORDS} records a session's files are read to, more than any \
         session writes: what comes after them is not read, and is not counted"
    ))
}

/// The usage of the last record the CLI wrote of each API response, by its
/// `message.id`.
///
/// The CLI writes one response out as several records, and on each the
/// output count as it stood when that record was written: only the last is
/// the response's own. Measured on the machine this was written on, 26
/// September 2026: of 58,546 responses written over more than one record,
/// the counts moved within 8,200, always in `output_tokens` alone, and the
/// last record held the largest count every time. Almost all of those were in
/// sub-agents' files; four were in sessions' own.
fn last_usage<'a>(records: impl Iterator<Item = &'a Record<'a>>) -> BTreeMap<String, wire::Usage> {
    let mut last = BTreeMap::new();
    for record in records {
        if let Ok((glance, _)) = wire::from_line::<Glance>(record.line)
            && glance.kind.as_deref() == Some("assistant")
            && let Some(GlancedMessage {
                id: Some(id),
                usage: Some(usage),
            }) = glance.message
        {
            last.insert(id, usage);
        }
    }
    last
}

/// What a record is, and the id and usage of the response it carries where
/// it is one, read without reading the rest of it: a line's other fields are
/// passed over unread.
#[derive(Deserialize)]
struct Glance {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "glanced")]
    message: Option<GlancedMessage>,
}

#[derive(Deserialize)]
struct GlancedMessage {
    id: Option<String>,
    usage: Option<wire::Usage>,
}

/// A record's `message` where it is an object; nothing where it is anything
/// else, which says no response.
fn glanced<'de, D>(deserializer: D) -> Result<Option<GlancedMessage>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Either {
        Message(GlancedMessage),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Either::deserialize(deserializer)? {
        Either::Message(message) => Some(message),
        Either::Other(_) => None,
    })
}

/// Every sub-agent's own records, each waiting for its place among the
/// session's.
///
/// An agent's records are folded in the order its file holds them, and each
/// goes in once the session has reached the time the CLI stamped on it. Two
/// agents' records stamped the same instant go in the order the agents were
/// spawned. No record goes in before the call that spawned its agent has been
/// folded, whatever its stamp says: the call is what the agent's work is
/// shown under. An agent whose spawn the session never records is left out.
struct Threads<'a> {
    /// Each agent's records not yet folded, by the id of the call that spawned
    /// it.
    waiting: BTreeMap<String, VecDeque<Record<'a>>>,
    /// The agents whose spawn has been folded, in the order it was.
    spawned: Vec<String>,
    /// The same agents, to look one up in: a record can name thousands of
    /// calls, and a list searched for each made it quadratic.
    spawned_ids: BTreeSet<String>,
    /// The agents whose spawn has been folded and who have a record waiting,
    /// by the stamp of that record and the order they were spawned in: the
    /// first is the next to go in. Kept in order as records go in, so the
    /// next is found without looking at every agent for every record, which
    /// over thousands of agents was a minute for a few thousand records.
    fronts: BTreeSet<(Option<String>, usize)>,
    /// The files whose records went past what was left of [`RECORDS`], by
    /// name.
    cut: Vec<String>,
}

impl<'a> Threads<'a> {
    /// Every agent's records, as many as fit in `room` between them, in the
    /// order of `sides`.
    fn read(sides: &'a [SideFile], mut room: usize) -> Self {
        let mut cut = Vec::new();
        let waiting = sides
            .iter()
            .map(|side| {
                let (kept, over) = records(&side.text, room);
                room = room.saturating_sub(kept.len());
                if over {
                    cut.push(side.file.clone());
                }
                (side.call.clone(), kept.into())
            })
            .collect();
        Self {
            waiting,
            spawned: Vec::new(),
            spawned_ids: BTreeSet::new(),
            fronts: BTreeSet::new(),
            cut,
        }
    }

    /// Every record still waiting, in no particular order.
    fn records(&self) -> impl Iterator<Item = &Record<'a>> {
        self.waiting.values().flatten()
    }

    /// Notes each agent whose spawning call `record` makes.
    fn spawned_in(&mut self, record: &Result<Line, serde_json::Error>) {
        let Ok(Line::Assistant(assistant)) = record else {
            return;
        };
        let Some(wire::Content::Blocks(blocks)) = &assistant.message.content else {
            return;
        };
        for block in blocks {
            if let wire::Block::ToolUse { id, .. } = block
                && let Some(waiting) = self.waiting.get(id)
                && self.spawned_ids.insert(id.clone())
            {
                if let Some(front) = waiting.front() {
                    self.fronts.insert((front.at.clone(), self.spawned.len()));
                }
                self.spawned.push(id.clone());
            }
        }
    }

    /// Folds every agent record stamped before `bound`, or every one left
    /// where there is no bound, earliest first.
    fn fold_before(&mut self, bound: Option<&str>, fold: &mut Fold) {
        while let Some((call, record)) = self.next_before(bound) {
            if fold.full() {
                return;
            }
            let parsed = record.parse();
            self.spawned_in(&parsed.record);
            fold.record(&record, parsed, Some(&call));
        }
    }

    /// The earliest waiting record of a spawned agent stamped before `bound`,
    /// and the call that spawned its agent. A record with no stamp goes in as
    /// soon as the one before it has.
    ///
    /// The records that may go in are those with no stamp and those stamped
    /// before `bound`, which are the first of [`Threads::fronts`] in its
    /// order, so the first of all is one of them or none is.
    fn next_before(&mut self, bound: Option<&str>) -> Option<(String, Record<'a>)> {
        let (at, spawn) = self.fronts.first()?.clone();
        if let (Some(bound), Some(at)) = (bound, at.as_deref())
            && at >= bound
        {
            return None;
        }
        self.fronts.pop_first();
        let call = self.spawned.get(spawn)?.clone();
        let waiting = self.waiting.get_mut(&call)?;
        let record = waiting.pop_front()?;
        if let Some(next) = waiting.front() {
            self.fronts.insert((next.at.clone(), spawn));
        }
        Some((call, record))
    }
}

/// A sub-agent's own transcript, and the call that spawned the agent.
struct SideFile {
    call: String,
    /// The name of the file the text was read from, without its extension.
    file: String,
    text: String,
}

/// Every sub-agent's own transcript, for the session whose transcript is at
/// `path`, each with the id of the call that spawned it.
///
/// The CLI keeps each agent in `<session>/subagents/agent-<id>.jsonl`, beside
/// a `.meta.json` that names the call that spawned it in `toolUseId`. Read off
/// the machine this was written on, 25 September 2026: 455 agents' files from
/// 2.1.246 to 2.1.280, every one of them with a description naming its call.
///
/// An agent whose files are missing or cannot be read is left out, and shows
/// what the session's own file says about it and no more: the session's
/// history does not depend on them.
///
/// Each file read is held whole, so they are read to `budget` bytes between
/// them, in the order of their calls, and those past it are left out and
/// counted: a directory of thousands of files, each under the limit one file
/// is read to, would otherwise be held at thousands of times that limit.
fn side_files(path: &Path, budget: u64, most: usize) -> Sides {
    #[derive(Deserialize)]
    struct Meta {
        #[serde(rename = "toolUseId")]
        tool_use_id: Option<String>,
    }

    let dir = path.with_extension("").join(SUB_AGENTS);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Sides::default();
    };
    let mut stems: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            name.to_str()
                .and_then(|name| name.strip_suffix(META))
                .map(str::to_owned)
        })
        .collect();
    stems.sort();
    let over = stems.len().saturating_sub(most);
    stems.truncate(most);
    let mut named = Vec::new();
    for stem in stems {
        let Some(call) = description(&dir.join(format!("{stem}{META}")))
            .and_then(|text| wire::from_line::<Meta>(&text).ok())
            .and_then(|(meta, _)| meta.tool_use_id)
        else {
            continue;
        };
        named.push((call, stem));
    }
    // The directory's own order is the file system's; the call's id, and the
    // file's name where two name the same call, are at least the same on every
    // machine.
    named.sort();
    let mut sides = Sides::default();
    let mut held = 0u64;
    for (at, (call, file)) in named.iter().enumerate() {
        let Ok(text) = read(&dir.join(format!("{file}.{EXTENSION}"))) else {
            continue;
        };
        held = held.saturating_add(u64::try_from(text.len()).unwrap_or(u64::MAX));
        if held > budget {
            sides.left_out = named.len() - at;
            break;
        }
        sides.read.push(SideFile {
            call: call.clone(),
            file: file.clone(),
            text,
        });
    }
    sides.left_out = sides.left_out.saturating_add(over);
    sides
}

/// How many sub-agents' files of one session are read. The machine this was
/// written on held 455 agents' files across every session, 25 September
/// 2026; each description is opened and read, so a directory of a million
/// is not.
const SIDE_FILES: usize = 10_000;

/// How much of a sub-agent's description is read: it is a line naming the
/// agent's kind and the call that spawned it, a few hundred bytes.
const DESCRIPTION: u64 = 64 * 1024;

/// The text of the description at `path`, where it is a regular file no
/// longer than [`DESCRIPTION`].
fn description(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    open(path)
        .ok()?
        .take(DESCRIPTION.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > DESCRIPTION {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// The sub-agents' files of a session: those read, and how many were left out
/// for want of room.
#[derive(Default)]
struct Sides {
    read: Vec<SideFile>,
    left_out: usize,
}

/// What one sub-agent's transcript says about it beyond its messages: the
/// text of its last message, where no call followed it.
///
/// An agent's last message is its answer only once it has stopped; while it
/// works, its text is what it says before its next call, and the call is
/// what follows. So a call clears the answer, and a transcript cut off
/// mid-step has none.
fn recorded_agent(text: &str) -> RecordedAgent {
    let mut agent = RecordedAgent::default();
    for line in text.lines() {
        let Ok((Line::Assistant(assistant), _)) = wire::from_line::<Line>(line) else {
            continue;
        };
        let Some(wire::Content::Blocks(blocks)) = assistant.message.content else {
            continue;
        };
        if blocks
            .iter()
            .any(|block| matches!(block, wire::Block::ToolUse { .. }))
        {
            agent.answer = None;
        } else if let Some(said) = said(&wire::Content::Blocks(blocks)) {
            agent.answer = Some(said);
        }
    }
    agent
}

/// The CLI release a transcript was written by, off the first record that says.
///
/// The CLI stamps `version` on every record it writes during a turn, and on
/// none of the furniture it writes between them; a transcript that names no
/// release at all is one this bridge can say nothing about.
fn release_of(text: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Stamp {
        version: Option<String>,
    }

    text.lines()
        .filter_map(|line| wire::from_line::<Stamp>(line).ok())
        .find_map(|(stamp, _)| stamp.version)
}

/// What a list says of a transcript, read from its first records.
#[derive(Debug, Default)]
struct Opening {
    /// The first turn the CLI did not write itself.
    first_prompt: Option<String>,
    /// How the CLI was started, as the first record that says spells it.
    entrypoint: Option<String>,
    /// Where it ran, as the first record that says: see [`recorded_cwd`].
    cwd: Option<PathBuf>,
}

/// The first turn of the transcript at `path` that the CLI did not write
/// itself, how the CLI that wrote it was started and where it ran. Read only
/// as far as all three are known, since a list reads every transcript of the
/// repository; the record a turn is typed in carries all three.
fn opening(path: &Path) -> Opening {
    #[derive(Deserialize)]
    struct Entered {
        entrypoint: Option<String>,
        cwd: Option<PathBuf>,
    }

    let mut opening = Opening::default();
    let Ok(file) = open(path) else {
        return opening;
    };
    for line in lines(file) {
        if opening.entrypoint.is_none() || opening.cwd.is_none() {
            let entered = wire::from_line::<Entered>(&line).ok();
            if let Some((entered, _)) = entered {
                opening.entrypoint = opening.entrypoint.or(entered.entrypoint);
                opening.cwd = opening.cwd.or(entered.cwd);
            }
        }
        if opening.first_prompt.is_none()
            && let Ok((record, _)) = wire::from_line::<Line>(&line)
        {
            opening.first_prompt = prompt(&record);
        }
        if opening.first_prompt.is_some() && opening.entrypoint.is_some() && opening.cwd.is_some() {
            break;
        }
    }
    opening
}

/// Whether `entrypoint` is the CLI started over its SDK protocol: `sdk-cli`
/// for `claude -p` and stream-json, and the `sdk-` names of the SDKs that
/// spawn it.
fn is_sdk(entrypoint: &str) -> bool {
    entrypoint.starts_with("sdk")
}

/// What the operator said in `record`, where it is a turn they typed rather
/// than one the CLI wrote itself.
fn prompt(record: &Line) -> Option<String> {
    let Line::User(user) = record else {
        return None;
    };
    if user.is_meta || user.is_compact_summary || user.transcript_only || user.notifies() {
        return None;
    }
    let said = user.message.content.as_ref().and_then(said)?;
    let cli_wrote_it =
        CLI_WROTE_IT.iter().any(|mark| said.starts_with(mark)) || wire::is_interrupt_note(&said);
    (!cli_wrote_it).then_some(said)
}

/// Where the transcript being read stands with a process that ended without
/// writing its accounting: see [`Fold::say_lost_process_ended`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Lost {
    /// No message since the last accounting was spent by such a process.
    #[default]
    Nothing,
    /// One was, and no record of the process after it has been read yet.
    Spending,
    /// One was, and its end was said where the process after it began.
    Ended,
}

/// Folds one transcript into events.
struct Fold {
    translator: Translator,
    out: Vec<Event>,
    /// When each of `out` was recorded, by position, as far as a record has
    /// said; an event past its end was pushed by the reader itself and has
    /// no time.
    times: Vec<Option<SystemTime>>,
    /// When the process that wrote each of the CLI's `cost-state` records
    /// still to be folded started, in the order they are written, where the
    /// record says. A message with one still ahead of it is counted by that
    /// accounting, unless it was stamped before that accounting's process
    /// started; one after the last is counted by nothing but itself. See
    /// [`Fold::assistant`].
    accountings: VecDeque<Option<SystemTime>>,
    /// When the record being folded was stamped, where it was.
    at: Option<SystemTime>,
    /// When the session's last message was stamped, where it was: when a
    /// failure the translator holds from it happened, which is said later.
    replied_at: Option<SystemTime>,
    /// The running totals the last accounting folded recorded, which a
    /// process that resumes the session restores; nothing before the first.
    restored: Spent,
    /// When the count the last accounting folded began, where it said: a
    /// process that restored those totals restored this with them.
    restored_start: Option<SystemTime>,
    /// Whether a message since the last accounting was counted from its own
    /// usage although another accounting is still ahead, because its process
    /// ended without writing one, and whether that end was said yet.
    lost: Lost,
    /// Whether a message since the operator last spoke was left to an
    /// accounting still ahead to count.
    awaited: bool,
    /// What the messages left to the accounting still ahead reported, by
    /// the model each names less any choice it is billed under
    /// ([`translate::family`]): see [`Fold::beyond_the_accounting`].
    awaited_spend: BTreeMap<String, Counts>,
    /// Whether a turn that has ended since the last accounting left messages
    /// to the next one, which then bills more than the turn it lands in.
    awaited_before: bool,
    /// The `message.id` of every API response whose tokens have been counted,
    /// so that the records that repeat one are not billed again, beside the
    /// call that spawned the agent whose file it was first read from — `None`
    /// for the session's own.
    counted: BTreeMap<String, Option<String>>,
    /// The usage the last record of each API response carries, which is the
    /// response's own; see [`last_usage`].
    last_usage: BTreeMap<String, wire::Usage>,
    /// The mode the session was last recorded in, as the CLI spells it. The
    /// CLI writes the mode out again whenever it writes anything, so only a
    /// change is worth an event.
    mode: Option<String>,
    /// The title the CLI last gave the session, for the same reason.
    title: Option<String>,
    /// Whether the main agent has answered since the operator last spoke,
    /// so that the operator speaking again ends the turn.
    answered: bool,
    /// Whether a compaction's boundary record has been folded and the
    /// summary written after it has not, so that the summary does not report
    /// the same compaction again.
    compacted: bool,
    /// A command line the CLI recorded the operator typing, not yet known to
    /// be a prompt: a local command makes no request, and what it printed
    /// follows it, so it is the CLI's note between turns and no turn of its
    /// own. Anything else that follows makes it the prompt it was.
    command: Option<String>,
    /// A compaction the operator asked for, held until the `/compact` that
    /// asked for it: the CLI writes the command after the compaction's
    /// boundary and summary, and live the compaction is part of that
    /// command's turn rather than of the turn before it. Anything else the
    /// session records first puts it down where it stands.
    asked_compaction: Option<Event>,
    /// How many records were warned about as not read whole; past
    /// [`UNREAD_LISTED`] each is counted here and named in one warning at the
    /// end rather than listed.
    unread: usize,
    /// How many events the transcript is read to.
    most: usize,
    /// The thread that last changed each file — `None` for the session's
    /// own, or the call that spawned the sub-agent — and when the record it
    /// came from was stamped: see [`Fold::unplace_unordered`].
    changed_last: BTreeMap<String, (Option<String>, Option<SystemTime>)>,
}

/// How many records a transcript lists as not read whole, each with its own
/// warning, before it counts the rest. A file in the CLI's directory is
/// whatever was put there, and a warning a line is an entry and its words
/// held for every line: a few megabytes of lines nobody can read would take
/// gigabytes, for a list nobody reads past its first screen.
const UNREAD_LISTED: usize = 20;

impl Fold {
    fn new(
        profile: &str,
        cwd: &Path,
        id: String,
        accountings: VecDeque<Option<SystemTime>>,
        agents: BTreeMap<String, RecordedAgent>,
    ) -> Self {
        Self {
            translator: Translator::new(profile)
                .in_dir(cwd)
                .of_session(id)
                .reading_spilled_with(spilled::read)
                .knowing_agents(agents),
            out: Vec::new(),
            times: Vec::new(),
            accountings,
            at: None,
            replied_at: None,
            restored: Spent::default(),
            restored_start: None,
            lost: Lost::Nothing,
            awaited: false,
            awaited_spend: BTreeMap::new(),
            awaited_before: false,
            counted: BTreeMap::new(),
            last_usage: BTreeMap::new(),
            mode: None,
            title: None,
            answered: false,
            compacted: false,
            command: None,
            asked_compaction: None,
            unread: 0,
            most: EVENTS,
            changed_last: BTreeMap::new(),
        }
    }

    /// Whether the fold holds as many events as the transcript is read to.
    fn full(&self) -> bool {
        self.out.len() >= self.most
    }

    /// The same fold, counting each API response by the usage its last
    /// record carries rather than by the first it meets.
    fn counting(mut self, last_usage: BTreeMap<String, wire::Usage>) -> Self {
        self.last_usage = last_usage;
        self
    }

    /// Every event folded, each with the time of the record it came from.
    fn timed(mut self) -> Vec<Timed> {
        self.say_held_failure();
        self.put_down_compaction();
        self.flush_command();
        if let Some(more) = self
            .unread
            .checked_sub(UNREAD_LISTED)
            .filter(|more| *more > 0)
        {
            self.out.push(translate::warn(format!(
                "{more} more records this version of Niobe could not read whole are not listed"
            )));
        }
        self.times.resize(self.out.len(), None);
        self.out
            .into_iter()
            .zip(self.times)
            .map(|(event, at)| Timed { event, at })
            .collect()
    }

    /// Folds one record of the session's own file, where `agent` is `None`,
    /// or of the file of the sub-agent spawned by call `agent`, every event it
    /// folds to at the moment `at` names.
    ///
    /// A record that read only once a half of a surrogate pair in it was read
    /// as U+FFFD, or once what it nested too deep was left out, is said to
    /// have, with the warning the live stream gives.
    fn record(&mut self, record: &Record<'_>, parsed: Parsed, agent: Option<&str>) {
        if agent.is_none() && settles_a_held_failure(&parsed.record) {
            self.say_held_failure();
        }
        let start = self.out.len();
        if parsed.mended.halves {
            self.unread_record(|| translate::warn(translate::HALF_A_CHARACTER.to_owned()));
        }
        if parsed.mended.cut {
            self.unread_record(|| translate::warn(translate::TOO_DEEP.to_owned()));
        }
        let at = record.at.as_deref().and_then(stamp::parse);
        self.at = at;
        self.say_lost_process_ended();
        self.fold_record(record.line, parsed.record, agent);
        self.unplace_unordered(start, agent, at);
        self.times.resize(start, None);
        self.times.resize(self.out.len(), at);
    }

    /// Says that a process which ended without an accounting has ended, at
    /// the first record stamped once the process the next accounting counts
    /// had started, as a live session is told when its CLI is stopped
    /// between turns: what the lost process was still owed for is in no
    /// running total a later process bills from, so no later bill covers it.
    /// A record with no stamp says nothing of which process wrote it; the
    /// accounting itself says it then, where nothing stamped did first.
    fn say_lost_process_ended(&mut self) {
        let next_began = match (self.accountings.front(), self.at) {
            (Some(Some(started)), Some(at)) => at >= *started,
            _ => false,
        };
        if self.lost == Lost::Spending && next_began {
            self.lost = Lost::Ended;
            self.out.push(Event::ProcessEnded);
        }
    }

    /// Leaves out where the lines are of each change from `start` on that
    /// another thread — the session or a sub-agent — made to the same file
    /// at an instant no later and no earlier than this one, `agent`'s at
    /// `at`, or at one either did not stamp.
    ///
    /// Such changes are put in an order the stamps do not decide, which may
    /// not be the order the live stream had them in. How many lines each
    /// added and removed holds in either order; where they stand does not,
    /// since each change is numbered against the file the one before it
    /// left. A change with no lines leaves the file's lines unlocated from
    /// there, which is what the fold shows rather than a guess.
    fn unplace_unordered(&mut self, start: usize, agent: Option<&str>, at: Option<SystemTime>) {
        for event in self.out.get_mut(start..).into_iter().flatten() {
            let Event::FileChange { path, hunks, .. } = event else {
                continue;
            };
            let this = (agent.map(str::to_owned), at);
            if let Some((thread, when)) = self.changed_last.get(path.as_str())
                && *thread != this.0
                && (when.is_none() || at.is_none() || *when == at)
            {
                hunks.clear();
            }
            self.changed_last.insert(path.clone(), this);
        }
    }

    fn fold_record(
        &mut self,
        line: &str,
        record: Result<Line, serde_json::Error>,
        agent: Option<&str>,
    ) {
        if agent.is_none() && !waits_on_a_command(&record) {
            self.put_down_compaction();
        }
        match record {
            Ok(Line::Assistant(record)) => self.assistant(*record, agent),
            Ok(Line::User(record)) => self.user(*record, agent),
            Ok(Line::CostState(record)) => self.cost(*record),
            Ok(Line::PermissionMode(record)) => self.mode(record),
            Ok(Line::AiTitle(record)) => self.title(record),
            Ok(Line::Attachment(record)) => self.attachment(record, agent),
            Ok(Line::System(record)) => self.system(*record),
            Ok(Line::Aside) => {}
            Ok(Line::Unknown) => self.unread_record(|| {
                translate::unread(format!(
                    "the transcript holds a record of type `{}`, which this version of Niobe \
                     does not know how to read. It was not counted.",
                    translate::kind_of(line)
                ))
            }),
            Err(error) => self.unread_record(|| {
                translate::warn(format!(
                    "the transcript holds a `{}` record this version of Niobe could not read, \
                     so it was not counted: {error}",
                    translate::kind_of(line)
                ))
            }),
        }
    }

    /// Says the failure the translator holds from the session's last message,
    /// where it holds one, at the time that message was stamped.
    fn say_held_failure(&mut self) {
        let Some(failure) = self.translator.take_failure() else {
            return;
        };
        self.times.resize(self.out.len(), None);
        self.out.push(failure);
        self.times.push(self.replied_at);
    }

    /// Says that a record was not read whole with the event `warning` makes,
    /// where fewer than [`UNREAD_LISTED`] have been; counts it otherwise.
    fn unread_record(&mut self, warning: impl FnOnce() -> Event) {
        self.unread = self.unread.saturating_add(1);
        if self.unread <= UNREAD_LISTED {
            self.out.push(warning());
        }
    }

    /// A message from the model: the session's own, or where `agent` names a
    /// call, the sub-agent's that call spawned, folded as the live stream
    /// folds one that names its `parent_tool_use_id` — its model reported as
    /// the agent's rather than the session's, its tokens under that model,
    /// and the session's context meter left where it was.
    fn assistant(&mut self, record: Assistant, agent: Option<&str>) {
        let Assistant {
            message,
            error,
            api_error,
        } = record;
        // A forked agent's file opens with a copy of the session's record of
        // the call that spawned it, which is the session's message and none of
        // the fork's: read as the fork's, it would spawn the fork again under
        // itself. Measured on the machine this was written on, 25 October
        // 2026: all sixteen forks' files opened that way, and no other
        // agent's file held a response another file had written first.
        if let Some(id) = &message.id
            && let Some(first) = self.counted.get(id)
            && first.as_deref() != agent
        {
            return;
        }
        let parent = agent.map(str::to_owned);
        if agent.is_none() {
            // A command the model went on to answer was a prompt.
            self.flush_command();
            self.answered = true;
        }

        // The model is named on the message itself, which is where the live
        // stream reads it from too — off the head of the message rather than
        // off the session, so that a session that moved model says so where it
        // moved. A message the CLI wrote itself, such as the one it shows when
        // a request failed, is marked as written by no model; it is still what
        // the operator was shown, so it is kept, but naming the session after
        // it would put a model that does not exist in front of the operator
        // would overwrite the one the session is really on.
        let written_by_cli = message.model.as_deref() == Some(NO_MODEL);
        let family = message
            .model
            .as_deref()
            .map(|model| translate::family(model).to_owned());
        if let Some(model) = message.model.filter(|model| model != NO_MODEL) {
            self.fold(wire::Message::StreamEvent(wire::StreamEvent {
                event: wire::StreamBody::MessageStart {
                    message: wire::StartMessage {
                        model: Some(model),
                        id: None,
                        usage: None,
                    },
                },
                parent_tool_use_id: parent.clone(),
            }));
        }

        // Once per API response, however many records the CLI split it over.
        // A record the CLI gave no id cannot be recognised as a repeat of one
        // already counted; it is counted, because a record with no id is one
        // the CLI wrote once.
        let first_time = match &message.id {
            Some(id) => self.counted.insert(id.clone(), parent.clone()).is_none(),
            None => true,
        };

        self.fold(wire::Message::Assistant(wire::Envelope {
            message: wire::ApiMessage {
                content: message.content,
                // Reported above, off the message's head, as the stream does.
                // A message of the session's that the CLI wrote itself keeps
                // its mark, which is what the stream reads such a message by:
                // a failed request's words are the turn's failure, and a
                // command's answer keeps its lines. An agent's is left
                // unmarked, since the mark would be read as the agent's model.
                model: (written_by_cli && parent.is_none()).then(|| NO_MODEL.to_owned()),
                // Counted below, once per response, from the record's own
                // figures: a transcript holds every message whole, so none of
                // them is left to be counted from a snapshot.
                id: None,
                usage: None,
            },
            parent_tool_use_id: parent.clone(),
            tool_use_result: None,
            tool_result_meta: Vec::new(),
            request_id: None,
            aborted: false,
            error,
            api_error,
        }));
        // A request that failed is the turn's failure, which the live stream
        // says when the turn's `result` repeats it, and forgets where the
        // interrupt note after it says the operator's stop cut it. A
        // transcript keeps no `result`, so it is said before the next record
        // of the session's that is not that note (`Fold::record`), or where
        // the transcript ends.
        if parent.is_none() {
            self.replied_at = self.at;
        }

        // Counted here only where no accounting is still to come. A message
        // names the model it ran on as the family — `claude-opus-5` — and the
        // CLI bills the session against the id that carries the context window
        // with it — `claude-opus-5[1m]`, which is a different rate. Measured on
        // this machine on 18 September 2026 across twenty-five transcripts: not
        // one message named the id its session was billed under. Counting both
        // would report every token twice, and deciding that one id is the
        // other would be a guess about a price: the live `result` names the
        // family behind a billed id in `canonicalModel`, and `cost-state`
        // does not. So what an accounting covers is counted from it, and this
        // from the messages. What none covers — the whole of a session the CLI
        // has not closed yet, or what a resumed one did after the last time
        // it was closed — is counted from the messages, which is measured and
        // reads as a floor.
        //
        // A sub-agent's messages are counted the same way. They are billed
        // like the session's own, and the CLI's accounting for a session
        // includes them: measured on the machine this was written on, 26
        // September 2026, across the 56 closed sessions that ran agents, the
        // sessions' own messages came to 33.6% of the cache writes their
        // `cost-state` recorded and 92.4% with their agents' messages added,
        // and the agents' took no session over its own record in 55 of them.
        // What that record covers is counted from it, so an agent's messages
        // add nothing there; an unclosed session's floor without them would
        // leave out most of what it spent.
        //
        // A message the CLI wrote itself answers no request: its `usage` of
        // nothing measured no prompt, so it is not counted, and the context
        // meter stays at the last request that was sent rather than falling
        // to a zero nobody measured.
        let usage = message
            .id
            .as_ref()
            .and_then(|id| self.last_usage.get(id).cloned())
            .or(message.usage)
            .filter(|_| !written_by_cli);
        let accounted = self.accounted();
        if let Some(usage) = &usage
            && first_time
            && accounted
        {
            self.awaited = true;
            // A message naming no model cannot be held against any model's
            // part of the accounting, and is left to it.
            if let Some(family) = family {
                self.awaited_spend
                    .entry(family)
                    .or_default()
                    .add(Counts::from(usage));
            }
        }
        if let Some(usage) = usage
            && first_time
            && !accounted
        {
            if self.lost == Lost::Nothing && !self.accountings.is_empty() {
                self.lost = Lost::Spending;
            }
            self.fold(wire::Message::StreamEvent(wire::StreamEvent {
                event: wire::StreamBody::MessageDelta { usage: Some(usage) },
                parent_tool_use_id: parent,
            }));
        }
    }

    /// Whether the message being folded is one the next accounting counts:
    /// there is one still ahead, and the message was not stamped before the
    /// process that wrote it started. A message from before that start was
    /// written by a process that ended without an accounting of its own, and
    /// what it spent is in no running total the CLI wrote down.
    fn accounted(&self) -> bool {
        match self.accountings.front() {
            None => false,
            Some(Some(started)) => self.at.is_none_or(|at| at >= *started),
            Some(None) => true,
        }
    }

    /// One of the CLI's own notes, each subtype read or passed over for its
    /// own reason. The subtypes are every one the transcripts on the machine
    /// this was written on carry, releases up to 2.1.296; the README names
    /// which of them the live stream carries too.
    fn system(&mut self, record: SystemRecord) {
        let content = record.content.as_ref().and_then(|content| content.as_str());
        match record.subtype.as_deref() {
            Some("compact_boundary") => {
                let metadata = record.compact_metadata.unwrap_or_default();
                let asked = metadata.trigger.as_deref() == Some("manual");
                let compacted = self.translator.compacted(metadata);
                match asked {
                    true => self.asked_compaction = Some(compacted),
                    false => self.out.push(compacted),
                }
                self.compacted = true;
            }
            // A request that failed and was made again, which the live stream
            // reports as `api_retry`. Said in the CLI's own sentence for the
            // failure, so that a session read back does not look as though
            // every request went through.
            Some("api_error") => {
                let error = record.error.unwrap_or_default();
                let failure = error
                    .formatted
                    .or(error.message)
                    .unwrap_or_else(|| "no reason given".to_owned());
                self.out.push(translate::retrying(
                    &failure,
                    translate::Retry {
                        attempt: record.retry_attempt,
                        of: record.max_retries,
                        in_ms: record.retry_in_ms,
                    },
                ));
            }
            Some("model_refusal_no_fallback") => self.out.push(translate::declined(
                record.original_model.as_deref(),
                record.api_refusal_category.as_deref(),
                record.api_refusal_explanation.as_deref(),
            )),
            Some("informational") => {
                self.out.extend(
                    content.and_then(|said| translate::informed(said, record.level.as_deref())),
                );
            }
            // What a slash command printed, which a release before 2.1.296
            // wrote as a user turn and which is read the same way here: the
            // CLI's answer to the command, from inside its markup.
            Some("local_command") => {
                if let Some(printed) = content.and_then(local_output) {
                    self.printed(printed);
                }
            }
            // A scheduled prompt firing — a `/loop` waking up — which is why
            // the turn after it starts with nobody having typed.
            Some("scheduled_task_fire") => {
                if let Some(said) = content.filter(|said| !said.trim().is_empty()) {
                    self.out.push(Event::Notice {
                        message: said.to_owned(),
                    });
                }
            }
            // Passed over, each on purpose:
            //
            // * `turn_duration` is the CLI's own timing of a turn, which its
            //   screen draws as `Done in Ns`; the turn is in the history
            //   either way.
            // * `stop_hook_summary` lists the hooks the CLI ran as a turn
            //   stopped, at the CLI's `suggestion` level; every one of the
            //   750 on the machine this was written on said nothing failed.
            // * `away_summary` is a model's recap of the session for an
            //   operator who stepped away, restating the history being read.
            // * `agents_killed` names no agent and no call, so there is
            //   nothing to end by it.
            //
            // And any subtype a later release adds, which in a history is the
            // CLI's furniture until it is read.
            Some(_) | None => {}
        }
    }

    /// A turn of the session's, or where `agent` names a call, of the
    /// conversation the sub-agent that call spawned had with the session.
    fn user(&mut self, mut record: User, agent: Option<&str>) {
        if let Some(call) = agent {
            record.drop_result_of(call);
        }
        // Background work stopping is written as a user turn too, and it is
        // the CLI speaking. What it says is how a sub-agent launched in the
        // background ended, which the call's own result never does, and how
        // a command put in the background did. Read before the CLI's other
        // notes are passed over, because in a sub-agent's own file the CLI
        // marks this turn as one of them, which the session's file never
        // does: see
        // `a_sub_agents_background_commands_end_where_its_own_file_says_they_stopped`.
        if record.notifies() {
            if let Some(text) = record.message.content.as_ref().and_then(said) {
                self.notified(&text);
                // The turn is the CLI's own, started on this news, and the
                // reply that follows answers it; the live session reads the
                // same record as the turn starts.
                if agent.is_none() {
                    let told = self.translator.told(&text);
                    self.out.extend(told);
                }
            }
            return;
        }
        // The CLI writes notes of its own into the transcript as user turns —
        // the caveat that precedes a local command's output, and the like —
        // and marks them. They are not what the operator said.
        if record.is_meta {
            return;
        }
        // After a compaction the CLI carries the session on from its own
        // summary of the conversation, written as a user turn. Nobody typed
        // it; that the context was compacted is what it says, where the
        // boundary record before it has not already said so.
        if record.is_compact_summary {
            if !std::mem::take(&mut self.compacted) {
                self.out.push(Event::Compacted {
                    trigger: CompactTrigger::Unstated,
                    before: None,
                    after: None,
                });
            }
            return;
        }
        if record.transcript_only {
            return;
        }
        // What an agent is told is the session speaking to it, and the
        // operator said none of it.
        if agent.is_none()
            && let Some(text) = record.message.content.as_ref().and_then(said)
        {
            // What a local command printed is the CLI's answer to it, not
            // something the operator said.
            if let Some(printed) = local_output(&text) {
                self.put_down_compaction();
                self.printed(printed);
            } else if let Some(ran) = shell_mode(&text) {
                self.put_down_compaction();
                self.flush_command();
                // A command that printed nothing leaves nothing to show.
                if !ran.is_empty() {
                    self.out.push(Event::Notice { message: ran });
                }
            } else if wire::is_interrupt_note(&text) {
                // The CLI's note that the operator stopped the request, which
                // the live stream carries too and the shell does not show as
                // a prompt: nobody typed it, and it opens no turn.
            } else if let Some(command) = typed_command(&text) {
                self.flush_command();
                match self.asked_compaction.take() {
                    Some(compaction) if is_compact(&command) => {
                        self.compacted_by(command, compaction);
                    }
                    held => {
                        self.asked_compaction = held;
                        self.put_down_compaction();
                        self.command = Some(command);
                    }
                }
            } else {
                self.put_down_compaction();
                self.flush_command();
                self.said(text);
            }
        }
        // The same record carries the results of the calls the turn before it
        // made, which the translator reads and this does not.
        let tool_result_meta = record.result_meta();
        self.fold(wire::Message::User(wire::Envelope {
            message: wire::ApiMessage {
                content: record.message.content,
                model: None,
                id: None,
                usage: None,
            },
            parent_tool_use_id: agent.map(str::to_owned),
            tool_use_result: record.tool_use_result,
            // The CLI keeps no note of an interrupt in its own transcripts,
            // so an interrupted call reads as a failed one there; a refusal it
            // notes, from 2.1.309.
            tool_result_meta,
            request_id: None,
            aborted: false,
            error: None,
            api_error: None,
        }));
    }

    /// What the CLI attached to a running turn. Three attachments are read: a
    /// notification that background work stopped while the turn ran, and, in
    /// the session's own file, a prompt the operator typed while it ran and
    /// what became of the goal the operator set — set, checked or cleared;
    /// the rest is context the CLI gave the model, and says nothing about
    /// what the session did.
    fn attachment(&mut self, record: Attachment, agent: Option<&str>) {
        let Some(attached) = record.attachment else {
            return;
        };
        let field = |key: &str| attached.get(key).and_then(serde_json::Value::as_str);
        if agent.is_none()
            && let Some(report) = crate::goal::Status::read(&attached)
        {
            self.out.push(Event::Goal { report });
            return;
        }
        if field("type") != Some("queued_command") {
            return;
        }
        if field("commandMode") == Some(QUEUED_NOTIFICATION)
            && let Some(text) = field("prompt")
        {
            let text = text.to_owned();
            self.notified(&text);
        } else if agent.is_none()
            && field("commandMode") == Some(QUEUED_PROMPT)
            && let Some(text) = typed_into_a_turn(&attached)
        {
            self.joined(text);
        }
    }

    /// The operator speaking while a turn runs. The prompt joins that turn,
    /// as one sent while a turn runs does live, so it ends nothing.
    fn joined(&mut self, text: String) {
        self.put_down_compaction();
        self.flush_command();
        self.out.push(Event::UserMessage { text });
    }

    /// The CLI's word, in its own markup, that background work stopped. What
    /// it says about a sub-agent is how it ended; its `<summary>` is the
    /// CLI's wording and not the agent's, and is read only for the status a
    /// background command exited with.
    ///
    /// One turn can hold several notifications, each its own element, and
    /// each is read on its own: a tag read off the whole text would be the
    /// first notification's, and the others' work would never end.
    fn notified(&mut self, text: &str) {
        for notification in crate::woken::notifications(text) {
            if let Some(id) = tag(notification, "tool-use-id") {
                let mut ended = self.translator.task_stopped(
                    id,
                    tag(notification, "status"),
                    tag(notification, "summary"),
                );
                self.out.append(&mut ended);
            }
        }
    }

    /// The CLI's accounting as a process left the session. The CLI carries
    /// the last accounting's running totals over into a process that resumes
    /// the session, so each covers every message written before it, in this
    /// process or an earlier one that wrote an accounting of its own — and
    /// none of a process that ended without one, whether stamped before the
    /// start this accounting names ([`Fold::accounted`]) or after it, where
    /// its process restored the accounting before
    /// ([`Fold::beyond_the_accounting`]); see `tests/fixtures/README.md`.
    fn cost(&mut self, record: CostState) {
        self.accountings.pop_front();
        // What was counted from messages since the last accounting is in no
        // running total this one carries: its process restored the last
        // accounting's, or nothing, and counted on from its own start. Its
        // difference is measured from what it restored, so those messages are
        // not taken off its own spend.
        let lost = std::mem::take(&mut self.lost);
        if lost == Lost::Spending {
            self.out.push(Event::ProcessEnded);
        }
        if lost != Lost::Nothing {
            self.translator.restarted_from(&self.restored);
        }
        // A process that restored the last accounting's running totals
        // restored the start they count from with them; one that names a
        // start of its own restored nothing, and its totals are its own spend
        // whole. See
        // `an_accounting_that_did_not_carry_the_one_before_is_counted_from_nothing`.
        let started = record.started();
        if let (Some(before), Some(now)) = (self.restored_start, started)
            && before != now
        {
            self.translator.counted_afresh();
        }
        self.restored = Spent::from_model_usage(&record.model_usage);
        self.restored_start = started;
        // The CLI says when it could not price something it ran, and a total
        // that is missing a model is a floor rather than the bill. Said
        // plainly, because nothing else in the record marks which model it was.
        if record.has_unknown_model_cost {
            self.out.push(translate::warn(
                "the CLI could not price part of this session, so what it recorded for it is \
                 less than the session cost."
                    .to_owned(),
            ));
        }
        // `modelUsage` is the session's running total per model, which is what
        // closes a turn on the live stream as well, so it is folded by the
        // same path: what is reported is the difference from what the
        // per-message records already accounted for.
        //
        // An accounting that also covers the messages of a turn already
        // ended is the spend of more than the turn it lands in, and which
        // part was whose is not written down: the turn is ended before it,
        // so that it is counted in the session and in no turn's figure,
        // rather than as the last turn's. One that covers a single turn is
        // that turn's bill, and ends it as a `result` does.
        //
        // Either way the turn has ended once the accounting is folded, so the
        // operator's next prompt does not end it again: anything the resumed
        // process records before that prompt — a local command's note, a
        // change of mode — would otherwise stand between the two ends and
        // make the second a turn nobody ran.
        let spans_turns = std::mem::take(&mut self.awaited_before);
        self.awaited = false;
        self.answered = false;
        if spans_turns {
            self.out.push(Event::TurnEnded);
        }
        let mut billed = self
            .translator
            .message(wire::Message::Result(wire::Outcome {
                subtype: Some("success".to_owned()),
                is_error: false,
                // The transcript states no per-turn total, so there is nothing for
                // the per-message records to be reconciled against.
                usage: None,
                model_usage: record.model_usage,
                total_cost_usd: record.total_cost_usd,
                // A refusal is in the transcript as the tool result it became; the
                // CLI keeps no list of them here.
                permission_denials: Vec::new(),
                result: None,
                errors: Vec::new(),
                terminal_reason: None,
                // A transcript read back runs nothing, so no turn follows.
                queued_turn_count: None,
            }));
        if spans_turns {
            billed.retain(|event| !matches!(event, Event::TurnEnded));
        }
        self.beyond_the_accounting(&billed);
        self.out.append(&mut billed);
    }

    /// Counts from the messages what they reported beyond what the
    /// accounting they were left to holds of their model, `billed` being
    /// what that accounting was read to add: spend of a process that ended
    /// without an accounting, whose successor restored the one before it —
    /// `startTime` and all, so nothing marks those messages as outside it.
    ///
    /// What no accounting holds is counted with no cost and stays owed for,
    /// since the process that spent it is said to have ended before the
    /// accounting settles its model: the session's figure is a floor rather
    /// than read as whole. Where the accounting holds at least what the
    /// messages reported, nothing is counted again. A count is compared
    /// kind by kind, so a process whose own spend went on past the lost one's
    /// in one kind still shows the lost one's in another.
    fn beyond_the_accounting(&mut self, billed: &[Event]) {
        let mut held: BTreeMap<&str, Counts> = BTreeMap::new();
        for event in billed {
            if let Event::Usage(usage) = event {
                held.entry(translate::family(&usage.model))
                    .or_default()
                    .add(Counts::from(usage));
            }
        }
        let beyond: Vec<(String, Counts)> = std::mem::take(&mut self.awaited_spend)
            .into_iter()
            .map(|(model, reported)| {
                let held = held.get(model.as_str()).copied().unwrap_or_default();
                (model, held.beyond(reported))
            })
            .filter(|(_, beyond)| !beyond.is_empty())
            .collect();
        if beyond.is_empty() {
            return;
        }
        for (model, tokens) in beyond {
            let record = self.translator.uncosted_record(model, tokens);
            self.out.push(record);
        }
        self.out.push(Event::ProcessEnded);
    }

    /// The CLI's title, whenever it differs from the last one: the CLI writes
    /// the same title out again and again, and only a change is news.
    fn title(&mut self, record: AiTitle) {
        let Some(title) = record.title.filter(|title| !title.trim().is_empty()) else {
            return;
        };
        if self.title.as_deref() == Some(title.as_str()) {
            return;
        }
        self.title = Some(title.clone());
        self.out.push(Event::Titled { title });
    }

    fn mode(&mut self, record: PermissionMode) {
        let Some(spelt) = record.permission_mode else {
            return;
        };
        if self.mode.as_deref() == Some(spelt.as_str()) {
            return;
        }
        match translate::read_mode(&spelt) {
            Some(mode) => self.out.push(Event::ModeSelected { mode }),
            // The CLI gates calls in ways Niobe has no word for. Naming the
            // one this session ran under beats showing a mode it was not in,
            // and so does putting down the one it was in before: a session
            // read back is started again in the mode its fold ends on, and
            // one that left plan would otherwise be put back in it.
            None => {
                self.out.push(translate::warn(format!(
                    "the session was gating tool calls as `{spelt}`, which this version of \
                     Niobe does not model. No mode is reported until the session is moved to \
                     one it does."
                )));
                self.out.push(Event::ModeUnknown);
            }
        }
        self.mode = Some(spelt);
    }

    fn fold(&mut self, message: wire::Message) {
        self.out.append(&mut self.translator.message(message));
    }

    /// The operator speaking: a transcript has no `result` to end a turn
    /// with, so a turn ends where the operator speaks again after an answer.
    fn said(&mut self, text: String) {
        if std::mem::take(&mut self.answered) {
            self.awaited_before |= std::mem::take(&mut self.awaited);
            self.out.push(Event::TurnEnded);
        }
        self.out.push(Event::UserMessage { text });
    }

    /// The `/compact` the operator typed, as the turn it was live: the
    /// prompt, the compaction it ran, and an answer the operator's next
    /// prompt ends, as a reply's would be.
    fn compacted_by(&mut self, command: String, compaction: Event) {
        self.said(command);
        self.out.push(compaction);
        self.answered = true;
    }

    /// A compaction held for the command that asked for it, where it stands
    /// now that something else came first.
    fn put_down_compaction(&mut self) {
        if let Some(compaction) = self.asked_compaction.take() {
            self.out.push(compaction);
        }
    }

    /// The command line held back, as the prompt it turned out to be.
    fn flush_command(&mut self) {
        if let Some(command) = self.command.take() {
            self.said(command);
        }
    }

    /// What a local command printed, which is the CLI's note and no turn of
    /// the operator's: the command line held back for it is dropped, since a
    /// command that made no request is not a prompt.
    ///
    /// A command that printed nothing keeps its line, as a live session shows
    /// `/clear` typed: there is no note to be the whole of it.
    fn printed(&mut self, printed: &str) {
        match (self.command.take(), printed.is_empty()) {
            (Some(command), true) => self.said(command),
            (_, true) => {}
            (_, false) => self.out.push(Event::Notice {
                message: printed.to_owned(),
            }),
        }
    }
}

/// The words of a queued prompt the CLI `attached` to a running turn, where
/// the operator typed them rather than the CLI or a sub-agent writing them;
/// see [`TYPED`]. A prompt with an image pasted into it is written as blocks,
/// and only its text is what was said.
fn typed_into_a_turn(attached: &serde_json::Value) -> Option<String> {
    let by = attached
        .get("origin")
        .and_then(|origin| origin.get("kind"))
        .and_then(serde_json::Value::as_str);
    let meta = attached.get("isMeta").and_then(serde_json::Value::as_bool);
    if by != Some(TYPED) || meta == Some(true) {
        return None;
    }
    let prompt = serde_json::from_value::<wire::Content>(attached.get("prompt")?.clone()).ok()?;
    said(&prompt)
}

/// What a local command printed, where `text` is the CLI's record of that
/// rather than something typed: the inside of its `<local-command-stdout>` or
/// `<local-command-stderr>`.
fn local_output(text: &str) -> Option<&str> {
    ["local-command-stdout", "local-command-stderr"]
        .into_iter()
        .find(|name| text.starts_with(&format!("<{name}>")))
        .map(|name| tag(text, name).unwrap_or_default())
}

/// What the CLI's own `!` mode wrote, where `text` is its record of that: the
/// command line the operator ran, as the CLI's screen shows it, or what the
/// command printed, its error output after the rest.
///
/// Such a command makes no request — the CLI hands it to the model as
/// context with the next prompt — so it is a note between turns, as a local
/// command's output is, and no turn of the operator's. The CLI keeps no exit
/// status for it, so none is said.
fn shell_mode(text: &str) -> Option<String> {
    if text.starts_with("<bash-input>") {
        return Some(format!("! {}", tag(text, "bash-input").unwrap_or_default()));
    }
    if !text.starts_with("<bash-stdout>") {
        return None;
    }
    let printed: Vec<&str> = ["bash-stdout", "bash-stderr"]
        .into_iter()
        .filter_map(|name| tag(text, name))
        .filter(|printed| !printed.is_empty())
        .collect();
    Some(printed.join("\n"))
}

/// Whether `command` is the `/compact` command line, with its arguments or
/// none.
fn is_compact(command: &str) -> bool {
    command == "/compact" || command.starts_with("/compact ")
}

/// Whether `record` can stand between a compaction the operator asked for and
/// the command that asked for it, as the CLI writes them: its own furniture,
/// and the summary, the caveat and the command, which are user turns.
fn waits_on_a_command(record: &Result<Line, serde_json::Error>) -> bool {
    matches!(
        record,
        Ok(Line::User(_)
            | Line::PermissionMode(_)
            | Line::AiTitle(_)
            | Line::Attachment(_)
            | Line::Aside)
    )
}

/// The command line the operator typed, where `text` is the markup the CLI
/// writes for one it expanded: `<command-name>/clear</command-name>` with its
/// `<command-args>`, which a live session sees as the `/clear` typed.
fn typed_command(text: &str) -> Option<String> {
    if !text.starts_with("<command-name>") {
        return None;
    }
    let name = tag(text, "command-name")?.trim();
    Some(match tag(text, "command-args").map(str::trim) {
        Some(args) if !args.is_empty() => format!("{name} {args}"),
        _ => name.to_owned(),
    })
}

/// The text of the first `<name>` element in a turn the CLI wrote in its own
/// markup, such as a task notification.
pub(crate) fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(&open)?.checked_add(open.len())?;
    let rest = text.get(start..)?;
    let length = rest.find(&close)?;
    Some(rest.get(..length)?.trim())
}

/// What a turn holds as prose, where it holds any.
///
/// A turn is written as a bare string when it is nothing but text and as
/// blocks when it is anything else; the blocks of a turn are its text and the
/// results of the calls before it, and only the text is what was said.
fn said(content: &wire::Content) -> Option<String> {
    let text = match content {
        wire::Content::Text(text) => text.clone(),
        wire::Content::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                wire::Block::Text { text } => Some(text.as_str()),
                wire::Block::ToolUse { .. } | wire::Block::ToolResult { .. } => None,
                wire::Block::Thinking { .. } | wire::Block::Other => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    };
    (!text.trim().is_empty()).then_some(text)
}

/// One line of a transcript.
///
/// Every record the CLI writes is named, including the ones that are read for
/// nothing: a record type that fell into [`Line::Unknown`] is reported, and a
/// transcript full of furniture would otherwise report a warning per line.
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum Line {
    // The records with the most to say are boxed, so that every record held
    // while a transcript is read is a few words long whatever it is: held
    // inline, each of the shortest lines a record can be took the size of the
    // largest, three hundred bytes for sixteen.
    #[serde(rename = "assistant")]
    Assistant(Box<Assistant>),
    #[serde(rename = "user")]
    User(Box<User>),
    /// What the session cost, written when the CLI leaves.
    #[serde(rename = "cost-state")]
    CostState(Box<CostState>),
    /// How the session was gating tool calls.
    #[serde(rename = "permission-mode")]
    PermissionMode(PermissionMode),
    /// The CLI's own title for the session.
    #[serde(rename = "ai-title")]
    AiTitle(AiTitle),
    /// Something the CLI attached to a turn: mostly context it gave the
    /// model, and once in a while the notice that a sub-agent stopped or a
    /// prompt the operator typed while the turn ran.
    #[serde(rename = "attachment")]
    Attachment(Attachment),
    /// The CLI's own notes to the screen: a compaction's boundary, a retried
    /// request, a refusal, a banner, a command's output and a scheduled
    /// prompt firing are read, and the rest passed over (`Fold::system`).
    #[serde(rename = "system")]
    System(Box<SystemRecord>),
    /// Records that say nothing about what the session did, changed or cost:
    /// the name the CLI gives a sub-agent's session (`agent-name`) and the
    /// colour it draws one in (`agent-color`), the prompt it offers to repeat
    /// (`last-prompt`), the file snapshots a rewind would restore (`file-history-snapshot`,
    /// `file-history-delta`), its queue (`queue-operation`), its editing mode
    /// (`mode`, which is not the permission mode), its latched status line (`atis-latch`), the pull request it
    /// opened from the session (`pr-link`), the handle its own service
    /// holds the session under (`bridge-session`), its copy of each request
    /// it sent (`api-request`, `api-request-blob`, `api-request-shape`: the
    /// parameters, messages and system prompt, and no usage) and the note a
    /// forked agent's file opens with of where its context came from
    /// (`fork-context-ref`), and the list of the tools a process used that
    /// the CLI writes beside its accounting from 2.1.312 (`tools-used`).
    ///
    /// Read off every record type present across the transcripts on the
    /// machine this was written on — twenty-three in all — rather than off the
    /// types one session happened to produce. Seven of them are read
    /// (`assistant`, `user`, `cost-state`, `permission-mode`, `ai-title`,
    /// `attachment`, `system`), the operator's own title (`custom-title`) is
    /// not and is reported, and the other fifteen are here. A type left out is a warning entry per record in front
    /// of the operator, for a record that says nothing: `bridge-session` alone
    /// stood in fifteen thousand of them, and the request copies, which every
    /// transcript from 2.1.300 holds, in 66,884 records across 171 sessions and their
    /// agents on 24 October 2026.
    #[serde(
        rename = "agent-name",
        alias = "agent-color",
        alias = "api-request",
        alias = "api-request-blob",
        alias = "api-request-shape",
        alias = "atis-latch",
        alias = "bridge-session",
        alias = "file-history-delta",
        alias = "file-history-snapshot",
        alias = "fork-context-ref",
        alias = "last-prompt",
        alias = "mode",
        alias = "pr-link",
        alias = "queue-operation",
        alias = "tools-used"
    )]
    Aside,
    #[serde(other)]
    Unknown,
}

/// One of the CLI's own notes to the screen.
#[derive(Debug, Deserialize)]
struct SystemRecord {
    subtype: Option<String>,
    /// On `compact_boundary`: what started the compaction and what the
    /// conversation held before it.
    #[serde(rename = "compactMetadata")]
    compact_metadata: Option<wire::CompactMetadata>,
    /// On `informational`, `local_command` and `scheduled_task_fire`: what
    /// the CLI showed. Held as any value so that a subtype whose `content`
    /// has another shape does not cost the record.
    content: Option<serde_json::Value>,
    /// On `informational`: the level the CLI shows `content` at.
    level: Option<String>,
    /// On `api_error`: the failure, and which retry of it the CLI made.
    error: Option<ApiErrorRecord>,
    #[serde(rename = "retryAttempt")]
    retry_attempt: Option<u64>,
    #[serde(rename = "maxRetries")]
    max_retries: Option<u64>,
    #[serde(rename = "retryInMs")]
    retry_in_ms: Option<u64>,
    /// On `model_refusal_no_fallback`: the model that declined and why.
    #[serde(rename = "originalModel")]
    original_model: Option<String>,
    #[serde(rename = "apiRefusalCategory")]
    api_refusal_category: Option<String>,
    #[serde(rename = "apiRefusalExplanation")]
    api_refusal_explanation: Option<String>,
}

/// A failed request, as an `api_error` record holds it.
#[derive(Debug, Default, Deserialize)]
struct ApiErrorRecord {
    /// The sentence the CLI shows for the failure: `529 Overloaded`.
    formatted: Option<String>,
    /// The failure as the API client put it, for a record with no sentence.
    message: Option<String>,
}

/// A message from the model, as the transcript wraps it.
#[derive(Debug, Deserialize)]
struct Assistant {
    message: AssistantBody,
    /// Set on a message the CLI wrote itself after a request failed: the kind
    /// of failure, `rate_limit` for any 429 the API answered.
    #[serde(default)]
    error: Option<String>,
    /// The API's name for that failure, `usage_limit_reached` for a spent
    /// window.
    #[serde(rename = "apiError", default)]
    api_error: Option<String>,
}

/// The message itself: the same API message the live stream carries, with the
/// model and the token counts on it rather than on lines of their own.
#[derive(Debug, Deserialize)]
struct AssistantBody {
    /// The API's id for the response, which several records may repeat.
    id: Option<String>,
    model: Option<String>,
    usage: Option<wire::Usage>,
    content: Option<wire::Content>,
}

/// A turn from the operator, or the results of the calls the last turn made.
#[derive(Debug, Deserialize)]
struct User {
    message: UserBody,
    /// Set on a turn the CLI wrote for its own purposes rather than one the
    /// operator sent.
    #[serde(rename = "isMeta", default)]
    is_meta: bool,
    /// Set on the summary the CLI continues a compacted session from, which
    /// is written as a user turn and is not one.
    #[serde(rename = "isCompactSummary", default)]
    is_compact_summary: bool,
    /// Set on a turn the CLI keeps for its own transcript view and never sent
    /// as the operator's; it comes with the compaction summary.
    #[serde(rename = "isVisibleInTranscriptOnly", default)]
    transcript_only: bool,
    /// Where the turn came from. The CLI writes it both as a bare word
    /// (`"cli"`) and as an object with a `kind`, so it is read as a value: a
    /// shape this cannot type would otherwise lose the turn it is on.
    #[serde(default)]
    origin: Option<serde_json::Value>,
    /// What the tool whose result this record carries reported about itself;
    /// the live stream's `tool_use_result`, under the transcript's spelling.
    #[serde(rename = "toolUseResult", default)]
    tool_use_result: Option<serde_json::Value>,
    /// How the CLI settled whether the call whose result this record carries
    /// could run, kept in transcripts from 2.1.309: what the live stream says
    /// in `tool_result_meta`, and the only note a transcript keeps of a call
    /// refused over the control channel.
    #[serde(rename = "permissionDecision", default)]
    permission_decision: Option<wire::PermissionDecision>,
}

impl User {
    /// The live stream's note beside this record's result, made of what the
    /// transcript keeps of it. Only for a record carrying exactly one result:
    /// the decision is of one call, and no key on the record says which of
    /// several it was.
    fn result_meta(&self) -> Vec<wire::ResultMeta> {
        let Some(settled) = &self.permission_decision else {
            return Vec::new();
        };
        let Some(wire::Content::Blocks(blocks)) = &self.message.content else {
            return Vec::new();
        };
        let mut results = blocks.iter().filter_map(|block| match block {
            wire::Block::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
            wire::Block::Text { .. }
            | wire::Block::ToolUse { .. }
            | wire::Block::Thinking { .. }
            | wire::Block::Other => None,
        });
        match (results.next(), results.next()) {
            (Some(id), None) => vec![wire::ResultMeta {
                id: Some(id),
                non_execution_kind: None,
                permission_decision: Some(settled.clone()),
            }],
            _ => Vec::new(),
        }
    }

    /// Leaves out the result of call `id`, and what the record says about
    /// that result. In the file of the agent call `id` spawned, that result is
    /// the session's: a fork's file carries it after the copy of the call
    /// that `Fold::assistant` passes over, and read as the agent's it would
    /// end the agent as it began.
    fn drop_result_of(&mut self, id: &str) {
        let Some(wire::Content::Blocks(blocks)) = &mut self.message.content else {
            return;
        };
        let before = blocks.len();
        blocks.retain(|block| {
            !matches!(block, wire::Block::ToolResult { tool_use_id, .. } if tool_use_id == id)
        });
        let dropped = blocks.len() != before;
        let results_left = blocks
            .iter()
            .any(|block| matches!(block, wire::Block::ToolResult { .. }));
        if dropped && !results_left {
            self.tool_use_result = None;
            self.permission_decision = None;
        }
    }

    /// Whether this is the turn the CLI writes when background work stops,
    /// which is the CLI speaking and not the operator.
    fn notifies(&self) -> bool {
        self.origin
            .as_ref()
            .and_then(|origin| origin.get("kind"))
            .and_then(serde_json::Value::as_str)
            == Some(crate::woken::TASK_NOTIFICATION)
    }
}

/// The turn itself.
#[derive(Debug, Deserialize)]
struct UserBody {
    content: Option<wire::Content>,
}

/// Something the CLI attached to a turn.
#[derive(Debug, Deserialize)]
struct Attachment {
    /// What was attached, which takes a different shape for every kind of
    /// attachment; read as a value, so that a kind this cannot type is passed
    /// over rather than reported as a record that could not be read.
    #[serde(default)]
    attachment: Option<serde_json::Value>,
}

/// What the session has cost, per model and in total.
#[derive(Debug, Deserialize)]
struct CostState {
    #[serde(rename = "modelUsage", default)]
    model_usage: BTreeMap<String, wire::ModelUsage>,
    #[serde(rename = "totalCostUSD", default, deserialize_with = "wire::cost")]
    total_cost_usd: Option<wire::Cost>,
    /// Set where the CLI ran a model it has no price for, which makes the
    /// total it recorded a floor.
    #[serde(rename = "hasUnknownModelCost", default)]
    has_unknown_model_cost: bool,
    /// When the process that wrote the record started, in milliseconds since
    /// the epoch. Read loosely: a value of another shape is no start rather
    /// than an accounting this build cannot read.
    #[serde(rename = "startTime", default)]
    start_time: Option<serde_json::Value>,
}

impl CostState {
    /// When the process that wrote this accounting started, where it says.
    fn started(&self) -> Option<SystemTime> {
        let millis = self.start_time.as_ref()?.as_u64()?;
        UNIX_EPOCH.checked_add(Duration::from_millis(millis))
    }
}

/// The CLI's title for the session, in its own words.
///
/// The interactive CLI writes one once the session has a subject, and again
/// whenever it re-titles it — the same record over and over, mostly. Read off
/// the transcripts on the machine this was written on, 25 September 2026: 261
/// of 534 carried one, all but nine of them interactive sessions; no headless
/// session from 2.1.277 on carried one, so a session driven over the stream
/// is captioned from its first prompt instead. One title in the whole set
/// changed after it was first written.
#[derive(Debug, Deserialize)]
struct AiTitle {
    #[serde(rename = "aiTitle")]
    title: Option<String>,
}

/// How the session was gating tool calls, in the CLI's own spelling.
#[derive(Debug, Deserialize)]
struct PermissionMode {
    #[serde(rename = "permissionMode")]
    permission_mode: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::time::Duration;

    use niobe_core::GoalReport;
    use niobe_core::event::{AgentId, AgentOutcome, Mode};

    #[test]
    fn the_cli_keeps_its_transcripts_where_its_own_variable_says() {
        let var = |dir: &str| Some(OsStr::new(dir).to_owned());

        assert_eq!(
            config_dir(var("/elsewhere").as_deref(), var("/home/me").as_deref()),
            Some(PathBuf::from("/elsewhere"))
        );
        assert_eq!(
            config_dir(None, var("/home/me").as_deref()),
            Some(PathBuf::from("/home/me/.claude"))
        );
        // A relative one names a different directory from every working
        // directory, so it says nothing on its own.
        assert_eq!(
            config_dir(var("state").as_deref(), var("/home/me").as_deref()),
            Some(PathBuf::from("/home/me/.claude"))
        );
        assert_eq!(config_dir(None, None), None);
    }

    #[test]
    fn a_working_directory_names_the_directory_the_cli_writes_it_to() {
        assert_eq!(
            directory(Path::new("/home/me/.claude"), Path::new("/w/my.app")),
            Path::new("/home/me/.claude/projects/-w-my-app")
        );
        assert_eq!(
            directory(Path::new("/c"), Path::new("/w/a-b")),
            Path::new("/c/projects/-w-a-b")
        );
    }

    #[test]
    fn every_character_but_an_ascii_letter_or_digit_is_flattened_as_the_cli_does() {
        let named = |cwd: &str| directory(Path::new("/c"), Path::new(cwd));

        assert_eq!(
            named("/home/u/my_project"),
            Path::new("/c/projects/-home-u-my-project")
        );
        assert_eq!(
            named("/home/u/My Project"),
            Path::new("/c/projects/-home-u-My-Project")
        );
        assert_eq!(named("/home/u/café"), Path::new("/c/projects/-home-u-caf-"));
        assert_eq!(
            named("/home/u/a+b@c"),
            Path::new("/c/projects/-home-u-a-b-c")
        );
        // The CLI's pattern has no `u` flag, so it replaces UTF-16 code units:
        // a character outside the basic plane is two of them, and two dashes.
        assert_eq!(named("/w/🦀"), Path::new("/c/projects/-w---"));
    }

    /// A working directory whose flattened name is 250 characters long.
    fn long_cwd(last: &str) -> PathBuf {
        PathBuf::from(format!("/{}/{last}", "d".repeat(244)))
    }

    #[test]
    fn a_working_directory_past_200_characters_is_found_by_the_cwd_its_transcripts_recorded() {
        let config = tempfile::tempdir().expect("a temporary directory can be created");
        let cwd = long_cwd("mine");
        let prefix = &flatten(&cwd)[..200];
        // Two directories the CLI could have written: the same first 200
        // characters, told apart only by a hash of the whole path.
        let other = config.path().join(PROJECTS).join(format!("{prefix}-1a2b"));
        let ours = config.path().join(PROJECTS).join(format!("{prefix}-3c4d"));
        for dir in [&other, &ours] {
            std::fs::create_dir_all(dir).expect("the directory is created");
        }
        let recorded = |cwd: &Path| {
            format!(
                "{{\"type\":\"queue-operation\"}}\n{{\"type\":\"user\",\"cwd\":{:?},\
                 \"message\":{{\"role\":\"user\",\"content\":\"hello\"}}}}\n",
                cwd.to_string_lossy()
            )
        };
        transcript(
            &other,
            "theirs",
            Duration::ZERO,
            &recorded(&long_cwd("other")),
        );
        transcript(&ours, "mine", Duration::ZERO, &recorded(&cwd));

        let found = directory(config.path(), &cwd);

        assert_eq!(found, ours);
        let listed = list(&found, &cwd).expect("the directory lists");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "mine");
    }

    #[test]
    fn a_long_working_directory_the_cli_never_ran_in_holds_no_sessions() {
        let config = tempfile::tempdir().expect("a temporary directory can be created");

        let found = directory(config.path(), &long_cwd("never"));

        assert_eq!(
            list(&found, &long_cwd("never")).expect("absence is not a failure"),
            []
        );
    }

    /// Writes `text` as the transcript of session `id` in `dir`, last written
    /// to `age` before now.
    fn transcript(dir: &Path, id: &str, age: Duration, text: &str) -> PathBuf {
        let path = dir.join(format!("{id}.{EXTENSION}"));
        std::fs::write(&path, text).expect("the transcript is written");
        let at = SystemTime::now() - age;
        File::options()
            .write(true)
            .open(&path)
            .expect("the transcript opens")
            .set_times(std::fs::FileTimes::new().set_modified(at))
            .expect("the modification time is set");
        path
    }

    fn prompt(text: &str) -> String {
        format!(r#"{{"type":"user","message":{{"role":"user","content":{text:?}}}}}"#)
    }

    /// The record the CLI continues a compacted session from, as it writes
    /// it: a user turn, marked, holding the CLI's own words.
    const COMPACT_SUMMARY: &str = r#"{"type":"user","isCompactSummary":true,"isVisibleInTranscriptOnly":true,"message":{"role":"user","content":"This session is being continued from a previous conversation that ran out of context."}}"#;

    /// A session that opened with background work ending, a local command
    /// and its output, and then two prompts the operator typed, each
    /// answered.
    const CLI_TURNS_FIRST: &str = concat!(
        r#"{"type":"user","message":{"role":"user","content":"<task-notification>\n<task-id>beal33jrc</task-id>\n<status>completed</status>\n</task-notification>"},"origin":{"kind":"task-notification"}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"<command-name>/model</command-name>\n<command-args>opus</command-args>"}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"<local-command-stdout>Set model to Opus 5.5</local-command-stdout>"}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"first real prompt"}}"#,
        "\n",
        r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5","content":[{"type":"text","text":"one"}]}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"second prompt"}}"#,
        "\n",
        r#"{"type":"assistant","message":{"id":"msg_2","model":"claude-opus-5","content":[{"type":"text","text":"two"}]}}"#,
        "\n",
    );

    /// A conversation no reply named a model in still says which conversation
    /// it is, first, so the session that reads it in carries it on; and one a
    /// reply named a model in says so once, with the model.
    #[test]
    fn a_transcript_no_reply_named_a_model_in_still_names_its_conversation_first() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        transcript(
            dir.path(),
            "unanswered",
            Duration::from_secs(60),
            r#"{"type":"user","message":{"role":"user","content":"rename the crate"},"cwd":"/repo"}"#,
        );

        let unanswered = events(
            &dir.path().join("unanswered.jsonl"),
            "max",
            Path::new("/repo"),
        )
        .expect("the transcript folds");
        assert_eq!(
            unanswered.first(),
            Some(&Event::SessionMeta(niobe_core::event::SessionMeta {
                backend: niobe_core::event::Backend::Claude,
                profile: "max".to_owned(),
                model: None,
                backend_session: Some("unanswered".to_owned()),
            })),
            "{unanswered:?}"
        );

        transcript(
            dir.path(),
            "answered",
            Duration::from_secs(60),
            &response("msg_1", "claude-opus-5", 3, 40),
        );
        let answered = events(
            &dir.path().join("answered.jsonl"),
            "max",
            Path::new("/repo"),
        )
        .expect("the transcript folds");
        let metas: Vec<Option<&str>> = answered
            .iter()
            .filter_map(|event| match event {
                Event::SessionMeta(meta) => Some(meta.model.as_deref()),
                _ => None,
            })
            .collect();
        assert_eq!(metas, [Some("claude-opus-5")]);
    }

    #[test]
    fn what_the_cli_wrote_is_neither_the_operators_words_nor_the_title_and_turns_end_at_prompts() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        transcript(
            dir.path(),
            "cli-first",
            Duration::from_secs(60),
            CLI_TURNS_FIRST,
        );

        let listed = list(dir.path(), Path::new("/repo")).expect("the directory lists");
        assert_eq!(listed[0].first_prompt.as_deref(), Some("first real prompt"));

        let events = events(
            &dir.path().join("cli-first.jsonl"),
            "max",
            Path::new("/repo"),
        )
        .expect("the transcript folds");
        let titles: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::Titled { title } => Some(title.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(titles, ["first real prompt"]);
        let said: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::UserMessage { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        // A local command makes no request, so what it printed is a note
        // between turns and the line that asked for it is not something the
        // operator said.
        assert_eq!(said, ["first real prompt", "second prompt"]);
        assert!(
            events.iter().any(
                |event| matches!(event, Event::Notice { message } if message == "Set model to Opus 5.5")
            ),
            "{events:?}"
        );
        let state = niobe_core::SessionState::replay(&events);
        assert_eq!(state.turns().len(), 1, "the first answered turn ended");
        assert!(
            state.turn_running(),
            "the second is the one the record stops in"
        );
    }

    /// A session left with `/exit` ends on a command the CLI answered itself.
    const LEFT_WITH_EXIT: &str = concat!(
        r#"{"type":"user","message":{"role":"user","content":"a real prompt"}}"#,
        "\n",
        r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5","content":[{"type":"text","text":"an answer"}]}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"<command-name>/exit</command-name>\n<command-args></command-args>"}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"<local-command-stdout>Catch you later!</local-command-stdout>"}}"#,
        "\n",
    );

    #[test]
    fn a_session_left_with_exit_ends_on_a_note_and_not_on_a_turn_the_operator_took() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        transcript(dir.path(), "left", Duration::from_secs(60), LEFT_WITH_EXIT);

        let events = events(&dir.path().join("left.jsonl"), "max", Path::new("/repo"))
            .expect("the transcript folds");

        let said: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::UserMessage { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(said, ["a real prompt"], "/exit is not a prompt");
        assert!(
            events.iter().any(|event| matches!(
                event,
                Event::Notice { message } if message == "Catch you later!"
            )),
            "{events:?}"
        );
        let state = niobe_core::SessionState::replay(&events);
        assert_eq!(
            state.turns().len() + usize::from(state.turn_running()),
            1,
            "the command opened no turn of its own"
        );
    }

    /// A session in which the operator ran a shell command in the CLI's own
    /// `!` mode between two prompts, written as the CLI wrote it on 2.1.308:
    /// the caveat it marks, then the command line and what it printed, each
    /// a user turn it leaves unmarked.
    const SHELL_MODE_BETWEEN: &str = concat!(
        r#"{"type":"user","message":{"role":"user","content":"first real prompt"}}"#,
        "\n",
        r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5","content":[{"type":"text","text":"one"}]}}"#,
        "\n",
        r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"<local-command-caveat>The command below was run directly in Claude Code, not sent to you as a request, and its output goes straight to the user.</local-command-caveat>"}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"<bash-input> git push</bash-input>"}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"<bash-stdout></bash-stdout><bash-stderr>Everything up-to-date</bash-stderr>"}}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"second prompt"}}"#,
        "\n",
        r#"{"type":"assistant","message":{"id":"msg_2","model":"claude-opus-5","content":[{"type":"text","text":"two"}]}}"#,
        "\n",
    );

    #[test]
    fn a_command_run_in_the_clis_shell_mode_is_a_note_and_no_turn_of_the_operators() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        transcript(
            dir.path(),
            "shell-mode",
            Duration::from_secs(60),
            SHELL_MODE_BETWEEN,
        );

        let events = events(
            &dir.path().join("shell-mode.jsonl"),
            "max",
            Path::new("/repo"),
        )
        .expect("the transcript folds");

        let said: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::UserMessage { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(said, ["first real prompt", "second prompt"]);
        let notes: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::Notice { message } => Some(message.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(notes, ["! git push", "Everything up-to-date"]);
        let state = niobe_core::SessionState::replay(&events);
        assert_eq!(state.turns().len(), 1, "the first answered turn ended");
        assert!(
            state.turn_running(),
            "the second is the one the record stops in"
        );
    }

    #[test]
    fn a_session_opened_with_a_shell_mode_command_is_listed_by_its_first_prompt() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let opened = concat!(
            r#"{"type":"user","message":{"role":"user","content":"<bash-input>ls</bash-input>"}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"<bash-stdout>Cargo.toml</bash-stdout><bash-stderr></bash-stderr>"}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"rename the crate"}}"#,
            "\n",
        );
        transcript(dir.path(), "opened", Duration::from_secs(60), opened);

        let listed = list(dir.path(), Path::new("/repo")).expect("the directory lists");
        assert_eq!(listed[0].first_prompt.as_deref(), Some("rename the crate"));
        let events = events(&dir.path().join("opened.jsonl"), "max", Path::new("/repo"))
            .expect("the transcript folds");
        assert!(
            events.iter().any(
                |event| matches!(event, Event::Titled { title } if title == "rename the crate")
            ),
            "{events:?}"
        );
    }

    #[test]
    fn a_command_the_model_goes_on_to_answer_is_still_a_prompt() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let expanded = concat!(
            r#"{"type":"user","message":{"role":"user","content":"<command-name>/review</command-name>\n<command-args>the diff</command-args>"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5","content":[{"type":"text","text":"reviewed"}]}}"#,
            "\n",
        );
        transcript(dir.path(), "skill", Duration::from_secs(60), expanded);

        let events = events(&dir.path().join("skill.jsonl"), "max", Path::new("/repo"))
            .expect("the transcript folds");

        assert!(
            events.iter().any(|event| matches!(
                event,
                Event::UserMessage { text } if text == "/review the diff"
            )),
            "{events:?}"
        );
    }

    #[test]
    fn a_session_a_program_started_over_the_sdk_is_told_from_one_typed_at_a_terminal() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let entered = |entrypoint: &str, text: &str| {
            format!(
                r#"{{"type":"user","entrypoint":"{entrypoint}","message":{{"role":"user","content":{text:?}}}}}"#
            )
        };
        transcript(
            dir.path(),
            "typed",
            Duration::from_secs(60),
            &entered("cli", "rename the crate"),
        );
        transcript(
            dir.path(),
            "scripted",
            Duration::from_secs(120),
            &entered("sdk-cli", "Commit it now"),
        );
        transcript(
            dir.path(),
            "unsaid",
            Duration::from_secs(180),
            &prompt("an older release wrote no entrypoint"),
        );

        let listed = list(dir.path(), Path::new("/repo")).expect("the directory lists");
        let scripted: Vec<(&str, bool)> =
            listed.iter().map(|t| (t.id.as_str(), t.scripted)).collect();
        assert_eq!(
            scripted,
            [("typed", false), ("scripted", true), ("unsaid", false)],
            "only a record that says it came over the SDK marks a session scripted"
        );
    }

    /// A transcript whose first prompt was typed in `cwd`, as the CLI
    /// records where each of its turns ran.
    fn ran_in(cwd: &str, text: &str) -> String {
        format!(
            "{{\"type\":\"queue-operation\"}}\n{{\"type\":\"user\",\"cwd\":{cwd:?},\
             \"message\":{{\"role\":\"user\",\"content\":{text:?}}}}}\n"
        )
    }

    #[test]
    fn a_session_another_directory_s_name_flattens_into_this_one_s_is_not_listed_here() {
        // `/w/b-c` and `/w/b/c` are both `-w-b-c` to the CLI, which keeps
        // the transcripts of both in one directory.
        let config = tempfile::tempdir().expect("a temporary directory can be created");
        let here = Path::new("/w/b-c");
        let dir = directory(config.path(), here);
        assert_eq!(dir, directory(config.path(), Path::new("/w/b/c")));
        std::fs::create_dir_all(&dir).expect("the directory is created");
        transcript(
            &dir,
            "ours",
            Duration::from_secs(60),
            &ran_in("/w/b-c", "fix the parser"),
        );
        transcript(
            &dir,
            "theirs",
            Duration::from_secs(120),
            &ran_in("/w/b/c", "delete the old releases"),
        );
        transcript(
            &dir,
            "unplaced",
            Duration::from_secs(180),
            &prompt("an older release wrote no cwd"),
        );

        let listed = list(&dir, here).expect("the directory lists");

        let ids: Vec<&str> = listed.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            ids,
            ["ours", "unplaced"],
            "a session recorded as run in another directory is that directory's"
        );
        assert_eq!(
            ran_elsewhere(&dir.join("theirs.jsonl"), here),
            Some(PathBuf::from("/w/b/c"))
        );
        assert_eq!(ran_elsewhere(&dir.join("ours.jsonl"), here), None);
        assert_eq!(ran_elsewhere(&dir.join("unplaced.jsonl"), here), None);
    }

    /// A record cut inside a character, ahead of the one that says where the
    /// session ran, is still passed over to that one: a file the reader
    /// stopped at for the cut would say no directory, and be listed and
    /// opened in any repository whose name flattens into its directory's.
    #[test]
    fn a_record_cut_inside_a_character_does_not_hide_where_the_session_ran() {
        let config = tempfile::tempdir().expect("a temporary directory can be created");
        let here = Path::new("/w/b-c");
        let dir = directory(config.path(), here);
        std::fs::create_dir_all(&dir).expect("the directory is created");
        let path = dir.join("theirs.jsonl");
        let mut bytes = b"{\"type\":\"queue-operation\",\"content\":\"\xe2\x82".to_vec();
        bytes.extend_from_slice(b"\n");
        bytes.extend_from_slice(ran_in("/w/b/c", "delete the old releases").as_bytes());
        std::fs::write(&path, bytes).expect("the transcript is written");

        assert_eq!(ran_elsewhere(&path, here), Some(PathBuf::from("/w/b/c")));
        assert!(
            list(&dir, here).expect("the directory lists").is_empty(),
            "a session recorded as run in another directory is that directory's"
        );
        let listed = list(&dir, Path::new("/w/b/c")).expect("the directory lists");
        assert_eq!(
            listed
                .iter()
                .map(|t| t.first_prompt.as_deref())
                .collect::<Vec<_>>(),
            [Some("delete the old releases")]
        );
    }

    #[test]
    fn a_transcript_the_operator_typed_nothing_in_has_no_first_prompt() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let text = CLI_TURNS_FIRST
            .lines()
            .take(3)
            .collect::<Vec<_>>()
            .join("\n");
        transcript(dir.path(), "nothing-typed", Duration::from_secs(60), &text);

        let listed = list(dir.path(), Path::new("/repo")).expect("the directory lists");
        assert_eq!(listed[0].first_prompt, None);
    }

    #[test]
    fn a_compaction_summary_is_neither_the_first_prompt_nor_the_title() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let text = format!("{COMPACT_SUMMARY}\n{}", prompt("now fix the bug"));
        transcript(dir.path(), "compacted", Duration::from_secs(60), &text);

        let listed = list(dir.path(), Path::new("/repo")).expect("the directory lists");
        assert_eq!(listed[0].first_prompt.as_deref(), Some("now fix the bug"));

        let events = events(
            &dir.path().join("compacted.jsonl"),
            "max",
            Path::new("/repo"),
        )
        .expect("the transcript folds");
        let titles: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::Titled { title } => Some(title.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(titles, ["now fix the bug"]);
        let said: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::UserMessage { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(said, ["now fix the bug"]);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Compacted { .. })),
            "{events:?}"
        );
    }

    #[test]
    fn sessions_are_listed_newest_first_with_what_they_were_asked() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        transcript(
            dir.path(),
            "older",
            Duration::from_secs(600),
            &prompt("the older one"),
        );
        transcript(
            dir.path(),
            "newer",
            Duration::from_secs(60),
            &prompt("the newer one"),
        );
        std::fs::write(dir.path().join("notes.txt"), "not a transcript")
            .expect("the file is written");

        let listed = list(dir.path(), Path::new("/repo")).expect("the directory lists");

        let named: Vec<(&str, Option<&str>)> = listed
            .iter()
            .map(|t| (t.id.as_str(), t.first_prompt.as_deref()))
            .collect();
        assert_eq!(
            named,
            [
                ("newer", Some("the newer one")),
                ("older", Some("the older one"))
            ]
        );
    }

    /// What `read` returns, or a failure where it has not returned within a
    /// couple of seconds: long enough for a loaded machine, far shorter than
    /// waiting on a FIFO or reading a file past [`LIMIT`] into memory.
    fn promptly<T: Send + 'static>(read: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || sender.send(read()));
        received
            .recv_timeout(Duration::from_secs(2))
            .expect("the read returns without waiting on the file")
    }

    /// Lists `dir`, and reads the transcript named `id` in it every other way,
    /// each of which has to return promptly; the listing's prompt for `id`,
    /// and what reading its events and its spend said.
    fn read_every_way(dir: &Path, id: &str) -> (Option<String>, String, String) {
        let path = dir.join(format!("{id}.{EXTENSION}"));
        let listed = promptly({
            let dir = dir.to_path_buf();
            move || list(&dir, Path::new("/repo")).expect("the directory lists")
        });
        let named = listed
            .iter()
            .find(|transcript| transcript.id == id)
            .expect("the file is still listed");
        let events = promptly({
            let path = path.clone();
            move || {
                events(&path, "max", Path::new("/repo"))
                    .expect_err("the file is refused")
                    .to_string()
            }
        });
        let spent = promptly(move || spent(&path).expect_err("the file is refused").to_string());
        (named.first_prompt.clone(), events, spent)
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_named_as_a_transcript_is_refused_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let made = std::process::Command::new("mkfifo")
            .arg(dir.path().join(format!("stuck.{EXTENSION}")))
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "the FIFO is made");

        let (first_prompt, events, spent) = read_every_way(dir.path(), "stuck");

        assert_eq!(first_prompt, None);
        assert!(events.ends_with("not a regular file"), "{events}");
        assert!(spent.ends_with("not a regular file"), "{spent}");
    }

    /// A file of `LIMIT` zero bytes, never written, and then the line `last`.
    fn vast(dir: &Path, last: &str) -> PathBuf {
        use std::io::{Seek, SeekFrom, Write};
        let path = dir.join(format!("vast.{EXTENSION}"));
        let mut file = File::create(&path).expect("the file is made");
        file.set_len(LIMIT).expect("the file is sized");
        file.seek(SeekFrom::End(0)).expect("the file seeks");
        writeln!(file, "\n{last}").expect("the file is written");
        path
    }

    #[test]
    fn a_transcript_past_the_limit_is_refused_without_reading_it() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = vast(dir.path(), r#"{"type":"system"}"#);

        let listed = promptly({
            let dir = dir.path().to_path_buf();
            move || list(&dir, Path::new("/repo")).expect("the directory lists")
        });
        let events = promptly(move || {
            events(&path, "max", Path::new("/repo"))
                .expect_err("the file is refused")
                .to_string()
        });

        assert_eq!(listed[0].first_prompt, None);
        assert!(events.ends_with("larger than 256 MiB"), "{events}");
    }

    /// What a session spent is its last record's, which the CLI writes as it
    /// leaves: a history too long to read back still says it, read from the
    /// end.
    #[test]
    fn what_a_transcript_past_the_limit_last_recorded_spending_is_read_from_its_end() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = vast(dir.path(), COST_STATE);

        let spent = promptly(move || spent(&path).expect("the file's end reads"));

        assert!(spent.is_known());
        assert_eq!(spent.cost_usd("claude-sonnet-5"), Some(2.5));
    }

    const COST_STATE: &str = r#"{"type":"cost-state","sessionId":"s","totalCostUSD":2.5,"modelUsage":{"claude-sonnet-5":{"inputTokens":1,"outputTokens":1,"cacheReadInputTokens":0,"cacheCreationInputTokens":0,"costUSD":2.5}}}"#;

    /// A record further back than the search reaches is not taken for
    /// nothing spent: the CLI may still restore it, and the first turn would
    /// bill it again.
    #[test]
    fn a_cost_state_further_back_than_the_search_reaches_leaves_the_spend_unknown() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join(format!("long.{EXTENSION}"));
        let after = r#"{"type":"user","message":{"role":"user","content":"go on"}}"#;
        std::fs::write(&path, format!("{COST_STATE}\n{after}\n{after}\n"))
            .expect("the temporary directory is writable");

        let near = spent_within(&path, 2 * 1024 * 1024).expect("the file reads");
        let far = spent_within(&path, after.len() as u64 + 1).expect("the file reads");

        assert_eq!(near.cost_usd("claude-sonnet-5"), Some(2.5));
        assert!(!far.is_known());
        assert_eq!(far.cost_usd("claude-sonnet-5"), None);
    }

    /// An accounting naming more models than any CLI bills a session under
    /// is no bill to measure a resumed session's from, as a live bill naming
    /// that many is passed over.
    #[test]
    fn a_cost_state_naming_more_models_than_any_cli_bills_leaves_the_spend_unknown() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join(format!("crowded.{EXTENSION}"));
        let models: Vec<String> = (0..=translate::MOST_MODELS_BILLED)
            .map(|n| format!(r#""m{n}":{{"inputTokens":1,"outputTokens":1,"costUSD":0.5}}"#))
            .collect();
        let record = format!(
            r#"{{"type":"cost-state","totalCostUSD":1,"modelUsage":{{{}}}}}"#,
            models.join(",")
        );
        std::fs::write(&path, format!("{record}\n")).expect("the temporary directory is writable");

        let spent = spent(&path).expect("the file reads");

        assert!(!spent.is_known());
        assert_eq!(spent.cost_usd("m0"), None);
    }

    #[test]
    fn a_cost_state_record_too_long_to_hold_is_read_as_one_cut_off() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join(format!("padded.{EXTENSION}"));
        let padded = COST_STATE.replacen(
            r#""sessionId":"s""#,
            &format!(r#""sessionId":"{}""#, "s".repeat(COST_STATE_LONGEST)),
            1,
        );
        std::fs::write(&path, format!("{COST_STATE}\n{padded}\n"))
            .expect("the temporary directory is writable");

        let spent = spent(&path).expect("the file reads");

        assert!(!spent.is_known());
        assert_eq!(spent.cost_usd("claude-sonnet-5"), None);
    }

    #[test]
    fn a_directory_the_cli_has_never_written_to_holds_no_sessions() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        assert_eq!(
            list(&dir.path().join("never-run-here"), Path::new("/repo"))
                .expect("absence is not a failure"),
            []
        );
    }

    #[test]
    fn the_prompt_a_session_is_listed_by_is_the_first_the_cli_did_not_write() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let lines = [
            r#"{"type":"user","message":{"role":"user","content":"a caveat"},"isMeta":true}"#
                .to_owned(),
            prompt("<command-name>/clear</command-name>\n<command-args></command-args>"),
            prompt("<local-command-stdout>Set model to Opus</local-command-stdout>"),
            prompt("what changed in the last commit?"),
        ];
        let path = transcript(dir.path(), "s", Duration::ZERO, &lines.join("\n"));

        assert_eq!(
            opening(&path).first_prompt.as_deref(),
            Some("what changed in the last commit?")
        );
    }

    #[test]
    fn a_session_that_said_nothing_is_listed_without_a_prompt() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = transcript(
            dir.path(),
            "s",
            Duration::ZERO,
            r#"{"type":"mode","mode":"normal"}"#,
        );

        assert_eq!(opening(&path).first_prompt, None);
    }

    /// How each call `lines` ended, in order.
    fn outcomes(lines: &[&str]) -> Vec<niobe_core::event::ToolOutcome> {
        folded(lines)
            .into_iter()
            .filter_map(|event| match event {
                Event::ToolCallEnd { outcome, .. } => Some(outcome),
                _ => None,
            })
            .collect()
    }

    const SHELL_CALL: &str = r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5-5","content":[{"type":"tool_use","id":"toolu_t","name":"Bash","input":{"command":"touch a.txt"}}]}}"#;

    /// The result of [`SHELL_CALL`] as Claude Code 2.1.309 writes it, with
    /// the `permissionDecision` it records beside it.
    fn shell_result(content: &str, decision: &str) -> String {
        format!(
            r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_t","content":"{content}","is_error":true}}]}},"toolUseResult":"Error: {content}","permissionDecision":{decision}}}"#
        )
    }

    #[test]
    fn a_read_back_call_the_cli_recorded_as_rejected_is_a_refusal() {
        for decision in [
            r#"{"decision":"reject","source":"user_reject","reasonCode":"unknown"}"#,
            r#"{"decision":"reject","source":"hook","reasonType":"hook","reasonCode":"hook:PreToolUse"}"#,
        ] {
            let result = shell_result("The operator denied this call in Niobe.", decision);

            assert_eq!(
                outcomes(&[SHELL_CALL, &result]),
                [niobe_core::event::ToolOutcome::Denied],
                "{decision}"
            );
        }
    }

    #[test]
    fn a_read_back_call_that_was_allowed_and_broke_is_a_failure() {
        let result = shell_result(
            "Exit code 1",
            r#"{"decision":"accept","source":"config","reasonType":"mode"}"#,
        );

        assert_eq!(
            outcomes(&[SHELL_CALL, &result]),
            [niobe_core::event::ToolOutcome::Failed]
        );
    }

    /// Folds `lines` as the transcript of a session in `/repo`.
    fn folded(lines: &[&str]) -> Vec<Event> {
        folded_knowing(lines, BTreeMap::new())
    }

    /// Folds `lines` as the transcript of a session in `/repo` whose
    /// sub-agents' own transcripts say `agents`.
    fn folded_knowing(lines: &[&str], agents: BTreeMap<String, RecordedAgent>) -> Vec<Event> {
        fold_of(lines, agents).out
    }

    /// Folds `lines` as the whole transcript of a session in `/repo`: what
    /// is said once the transcript has ended said too.
    fn read_back(lines: &[&str]) -> Vec<Event> {
        fold_of(lines, BTreeMap::new())
            .timed()
            .into_iter()
            .map(|timed| timed.event)
            .collect()
    }

    /// The fold of `lines`, as [`folded_knowing`] reads them, left open.
    fn fold_of(lines: &[&str], agents: BTreeMap<String, RecordedAgent>) -> Fold {
        let accountings = lines
            .iter()
            .filter_map(|line| match serde_json::from_str::<Line>(line) {
                Ok(Line::CostState(accounting)) => Some(accounting.started()),
                _ => None,
            })
            .collect();
        let mut fold = Fold::new(
            "max",
            Path::new("/repo"),
            "s-1".to_owned(),
            accountings,
            agents,
        );
        for line in lines {
            let record = Record { line, at: None };
            let parsed = Parsed {
                record: serde_json::from_str::<Line>(line),
                mended: wire::Mended::default(),
            };
            fold.record(&record, parsed, None);
        }
        fold
    }

    /// A call to the sub-agent tool, as the transcript writes it.
    const AGENT_CALL: &str = r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5","content":[{"type":"tool_use","id":"toolu_a","name":"Agent","input":{"subagent_type":"quick-lookup","description":"Summarize catalog/cache.py","prompt":"Summarize it."}}]}}"#;

    /// What a sub-agent's own transcript said: it answered.
    fn answered() -> BTreeMap<String, RecordedAgent> {
        BTreeMap::from([(
            "toolu_a".to_owned(),
            RecordedAgent {
                answer: Some("## The cache is an LRU map.\nIt evicts the oldest entry.".to_owned()),
            },
        )])
    }

    /// The model, context size and latest line of each report on `toolu_a`,
    /// and whether it ended, in order.
    fn agent_story(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::AgentSpawn { .. } => Some("spawn".to_owned()),
                Event::AgentProgress {
                    model,
                    context_tokens,
                    latest,
                    ..
                } => Some(format!("{model:?} {context_tokens:?} {latest:?}")),
                Event::AgentExit { outcome, .. } => Some(format!("exit {outcome:?}")),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_sub_agent_that_ran_in_the_foreground_reports_its_recorded_answer_before_its_end() {
        let events = folded_knowing(
            &[
                AGENT_CALL,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"The cache is an LRU map."}]}}"#,
            ],
            answered(),
        );

        assert_eq!(
            agent_story(&events),
            [
                "spawn",
                r#"None None Some("The cache is an LRU map.")"#,
                "exit Completed",
            ]
        );
    }

    #[test]
    fn a_sub_agent_that_failed_shows_no_answer() {
        let events = folded_knowing(
            &[
                AGENT_CALL,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"Agent crashed","is_error":true}]}}"#,
            ],
            answered(),
        );

        assert_eq!(agent_story(&events), ["spawn", "exit Failed"]);
    }

    #[test]
    fn a_sub_agent_with_no_transcript_of_its_own_reports_nothing_more() {
        let events = folded(&[
            AGENT_CALL,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"done"}]}}"#,
        ]);

        assert_eq!(agent_story(&events), ["spawn", "exit Completed"]);
    }

    /// A notification the CLI folded into a running turn as an attachment,
    /// and the context it attaches to every turn, which is passed over.
    #[test]
    fn a_notification_attached_to_a_running_turn_ends_its_agent() {
        let events = folded(&[
            AGENT_CALL,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"Async agent launched successfully."}]},"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a1"}}"#,
            r#"{"type":"attachment","attachment":{"type":"date","date":"2026-09-19"}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","prompt":"<tool-use-id>toolu_a</tool-use-id><status>completed</status>"}}"#,
        ]);
        assert_eq!(
            agent_story(&events),
            ["spawn"],
            "only a notification ends it"
        );

        let events = folded(&[
            AGENT_CALL,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"Async agent launched successfully."}]},"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a1"}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification","prompt":"<task-notification>\n<tool-use-id>toolu_a</tool-use-id>\n<status>completed</status>\n<summary>Agent \"Summarize catalog/cache.py\" finished</summary>\n</task-notification>"}}"#,
        ]);
        assert_eq!(agent_story(&events), ["spawn", "exit Completed"]);
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, Event::Error { .. } | Event::Notice { .. })),
            "{events:?}"
        );
    }

    /// What the operator said, and where a turn ended, in order.
    fn spoken(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::UserMessage { text } => Some(text.clone()),
                Event::TurnEnded => Some("end".to_owned()),
                _ => None,
            })
            .collect()
    }

    /// A turn that ran a command and answered, with `attached` attached to
    /// the result of the command, as the CLI attaches a prompt typed while
    /// the turn ran.
    fn typed_while_working(attached: &str) -> Vec<Event> {
        folded(&[
            r#"{"type":"user","message":{"role":"user","content":"List the files."}}"#,
            r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5","content":[{"type":"tool_use","id":"toolu_b","name":"Bash","input":{"command":"ls"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_b","content":"a.txt"}]}}"#,
            attached,
            r#"{"type":"assistant","message":{"id":"msg_2","model":"claude-opus-5","content":[{"type":"text","text":"Listed, hidden ones skipped."}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":"Thanks."}}"#,
        ])
    }

    #[test]
    fn a_goal_read_back_is_set_checked_and_met_where_the_cli_recorded_each() {
        let goals = |lines: &[&str]| -> Vec<GoalReport> {
            folded(lines)
                .into_iter()
                .filter_map(|event| match event {
                    Event::Goal { report } => Some(report),
                    _ => None,
                })
                .collect()
        };
        let set = r#"{"type":"attachment","attachment":{"type":"goal_status","met":false,"sentinel":true,"condition":"two replies"}}"#;
        let read = goals(&[
            set,
            r#"{"type":"user","message":{"role":"user","content":"<command-name>/goal</command-name>"}}"#,
            r#"{"type":"system","subtype":"local_command","content":"<local-command-stdout>Goal set: two replies</local-command-stdout>"}"#,
            r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5","content":[{"type":"text","text":"A"}]}}"#,
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"Stop hook feedback:\n[two replies]: Only A so far."}]}}"#,
            r#"{"type":"attachment","attachment":{"type":"goal_status","met":false,"condition":"two replies","reason":"Only A so far."}}"#,
            r#"{"type":"assistant","message":{"id":"msg_2","model":"claude-opus-5","content":[{"type":"text","text":"B"}]}}"#,
            r#"{"type":"attachment","attachment":{"type":"goal_status","met":true,"condition":"two replies","reason":"Both were sent.","iterations":2}}"#,
        ]);
        assert_eq!(
            read,
            [
                GoalReport::Set {
                    condition: "two replies".to_owned()
                },
                GoalReport::NotMet {
                    reason: "Only A so far.".to_owned()
                },
                GoalReport::Met {
                    reason: Some("Both were sent.".to_owned())
                },
            ]
        );

        let cleared = goals(&[
            set,
            r#"{"type":"attachment","attachment":{"type":"goal_status","met":true,"sentinel":true}}"#,
        ]);
        assert_eq!(cleared.last(), Some(&GoalReport::Cleared));
    }

    #[test]
    fn a_prompt_the_operator_typed_while_a_turn_ran_is_said_in_that_turn() {
        let typed = typed_while_working(
            r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","prompt":"Skip the hidden ones.","origin":{"kind":"human"},"humanTurn":true}}"#,
        );
        assert_eq!(
            spoken(&typed),
            ["List the files.", "Skip the hidden ones.", "end", "Thanks."]
        );

        let pasted = typed_while_working(
            r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","prompt":[{"type":"text","text":"Skip the hidden ones."},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="}}],"origin":{"kind":"human"},"humanTurn":true,"imagePasteIds":[1]}}"#,
        );
        assert_eq!(spoken(&pasted), spoken(&typed));
    }

    #[test]
    fn a_report_or_a_continuation_the_cli_queued_into_a_turn_is_not_the_operator_speaking() {
        for attached in [
            r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","prompt":"[Subagent hand-back] The files are listed.","origin":{"kind":"peer","from":"a1"},"isMeta":true}}"#,
            r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","prompt":"Goal set: continue working.","origin":{"kind":"auto-continuation"}}}"#,
        ] {
            assert_eq!(
                spoken(&typed_while_working(attached)),
                ["List the files.", "end", "Thanks."],
                "{attached}"
            );
        }
    }

    #[test]
    fn an_agents_answer_is_its_last_message_where_no_call_followed_it() {
        let line = |content: &str, model: &str| {
            format!(
                r#"{{"type":"assistant","isSidechain":true,"message":{{"model":"{model}","content":{content}}}}}"#
            )
        };
        let thinking = r#"[{"type":"thinking","thinking":"…","signature":"s"}]"#;
        let call = r#"[{"type":"tool_use","id":"t","name":"Read","input":{}}]"#;
        let text = |said: &str| format!(r#"[{{"type":"text","text":"{said}"}}]"#);

        let finished = [
            line(&text("Let me read it."), "claude-opus-5"),
            line(call, "claude-opus-5"),
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t","content":"x"}]}}"#.to_owned(),
            line(thinking, "claude-opus-5"),
            line(&text("It is an LRU map."), "claude-opus-5"),
            line(&text("An error the CLI wrote."), NO_MODEL),
        ]
        .join("\n");
        assert_eq!(
            recorded_agent(&finished),
            RecordedAgent {
                answer: Some("An error the CLI wrote.".to_owned()),
            },
            "a message no model wrote is still the last thing said"
        );

        let cut_off = [
            line(&text("Let me read it."), "claude-opus-5"),
            line(call, "claude-opus-5"),
        ]
        .join("\n");
        assert_eq!(recorded_agent(&cut_off).answer, None);
    }

    #[test]
    fn each_agents_transcript_is_found_by_the_call_its_description_names() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let session = dir.path().join("s.jsonl");
        let agents = dir.path().join("s").join(SUB_AGENTS);
        std::fs::create_dir_all(&agents).expect("the sub-agents' directory is made");
        let answer = r#"{"type":"assistant","message":{"model":"claude-haiku-4-5","content":[{"type":"text","text":"Done."}]}}"#;
        for (name, meta) in [
            (
                "agent-a1",
                r#"{"agentType":"quick-lookup","toolUseId":"toolu_a"}"#,
            ),
            // A description that names no call has no agent to go with.
            ("agent-a2", r#"{"agentType":"quick-lookup"}"#),
        ] {
            std::fs::write(agents.join(format!("{name}{META}")), meta)
                .expect("the temporary directory is writable");
            std::fs::write(agents.join(format!("{name}.{EXTENSION}")), answer)
                .expect("the temporary directory is writable");
        }
        // A description whose transcript is gone.
        std::fs::write(
            agents.join(format!("agent-a3{META}")),
            r#"{"toolUseId":"toolu_c"}"#,
        )
        .expect("the temporary directory is writable");

        let found: Vec<(String, String)> = side_files(&session, LIMIT, SIDE_FILES)
            .read
            .into_iter()
            .map(|side| (side.call, side.text))
            .collect();
        assert_eq!(found, [("toolu_a".to_owned(), answer.to_owned())]);
        assert!(
            side_files(&dir.path().join("none.jsonl"), LIMIT, SIDE_FILES)
                .read
                .is_empty(),
            "a session with no sub-agents"
        );
    }

    /// Writes, for the session at `dir/s.jsonl`, the sub-agent spawned by
    /// call `call` with its own transcript `text`.
    fn write_agent(dir: &Path, name: &str, call: &str, text: &str) {
        let agents = dir.join("s").join(SUB_AGENTS);
        std::fs::create_dir_all(&agents).expect("the sub-agents' directory is made");
        std::fs::write(
            agents.join(format!("{name}{META}")),
            format!(r#"{{"toolUseId":"{call}"}}"#),
        )
        .expect("the temporary directory is writable");
        std::fs::write(agents.join(format!("{name}.{EXTENSION}")), text)
            .expect("the temporary directory is writable");
    }

    /// Every record of every agent is put among the session's at its stamp,
    /// so finding the next one must not mean looking at every agent: over
    /// thousands of them that was a minute for a few thousand records.
    #[test]
    fn a_session_of_thousands_of_agents_is_read_without_looking_at_each_for_every_record() {
        const AGENTS: usize = 2000;
        const EACH: usize = 20;
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let calls: Vec<String> = (0..AGENTS)
            .map(|n| {
                format!(
                    r#"{{"type":"tool_use","id":"toolu_{n}","name":"Agent","input":{{"subagent_type":"quick-lookup","description":"look","prompt":"Look."}}}}"#
                )
            })
            .collect();
        let session = format!(
            "{}\n{}\n",
            format_args!(
                r#"{{"type":"assistant","timestamp":"2026-09-19T11:00:00.000Z","message":{{"id":"m","model":"claude-opus-5","content":[{}]}}}}"#,
                calls.join(",")
            ),
            prompt("after them all").replace(
                r#"{"type":"user""#,
                r#"{"type":"user","timestamp":"2026-09-19T12:00:00.000Z""#
            )
        );
        std::fs::write(dir.path().join("s.jsonl"), session)
            .expect("the temporary directory is writable");
        for n in 0..AGENTS {
            let text: String = (0..EACH)
                .map(|r| {
                    format!(
                        "{{\"type\":\"assistant\",\"timestamp\":\"2026-09-19T11:{:02}:{:02}.000Z\",\"message\":{{\"id\":\"m-{n}-{r}\",\"model\":\"claude-haiku-4-5\",\"content\":[{{\"type\":\"text\",\"text\":\"x\"}}]}}}}\n",
                        r,
                        n % 60
                    )
                })
                .collect();
            write_agent(
                dir.path(),
                &format!("agent-{n}"),
                &format!("toolu_{n}"),
                &text,
            );
        }

        // A ceiling set by a loaded machine running a debug build, not by the
        // code: looking at every agent for every record took over a minute.
        // It shares its binary with every other test of the crate, so a read
        // the machine held past it is read once more, as a timing test on a
        // loaded machine is (AGENTS.md §9), and only a ceiling missed twice
        // fails.
        let ceiling = Duration::from_secs(30);
        let read = || {
            let started = std::time::Instant::now();
            let events = events(&dir.path().join("s.jsonl"), "max", Path::new("/repo"))
                .expect("the file is readable");
            (events, started.elapsed())
        };
        let (mut events, mut took) = read();
        if took >= ceiling {
            (events, took) = read();
        }
        assert!(took < ceiling, "{took:?} twice past {ceiling:?}");
        assert_eq!(
            events.last(),
            Some(&Event::UserMessage {
                text: "after them all".to_owned()
            }),
            "every agent's records go in before the prompt stamped after them"
        );
    }

    /// Each agent's file is read whole and held, so a directory of them is
    /// read to a budget, and the agents past it are left out and counted.
    #[test]
    fn the_agents_files_are_read_to_a_budget_and_the_rest_counted() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        for n in 0..5 {
            write_agent(
                dir.path(),
                &format!("agent-{n}"),
                &format!("toolu_{n}"),
                "0123456789",
            );
        }

        let sides = side_files(&dir.path().join("s.jsonl"), 25, SIDE_FILES);

        assert_eq!(sides.read.len(), 2);
        assert_eq!(sides.left_out, 3);
    }

    /// A description is a line of JSON naming a call; one past a few
    /// kilobytes is not one the CLI wrote, and thousands of them are read
    /// only so far, so a directory of them cannot hold the read up.
    #[test]
    fn the_agents_descriptions_are_read_only_so_far_and_only_so_many() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        for n in 0..3 {
            write_agent(dir.path(), &format!("agent-{n}"), &format!("toolu_{n}"), "");
        }
        let agents = dir.path().join("s").join(SUB_AGENTS);
        std::fs::write(
            agents.join(format!("agent-big{META}")),
            format!(
                r#"{{"toolUseId":"toolu_big","x":"{}"}}"#,
                "x".repeat(128 * 1024)
            ),
        )
        .expect("the temporary directory is writable");
        std::fs::write(agents.join(format!("agent-big.{EXTENSION}")), "")
            .expect("the temporary directory is writable");

        let all = side_files(&dir.path().join("s.jsonl"), LIMIT, SIDE_FILES);
        let few = side_files(&dir.path().join("s.jsonl"), LIMIT, 2);

        let calls: Vec<&str> = all.read.iter().map(|side| side.call.as_str()).collect();
        assert_eq!(calls, ["toolu_0", "toolu_1", "toolu_2"]);
        assert_eq!(few.read.len(), 2);
        assert_eq!(few.left_out, 2);
    }

    /// The records every file holds are read to one budget, not to one each:
    /// a thousand agents' files of a budget each is a thousand budgets.
    #[test]
    fn the_agents_records_are_read_to_what_the_session_left_of_the_budget() {
        let side = |call: &str, file: &str| SideFile {
            call: call.to_owned(),
            file: file.to_owned(),
            text: "{\"type\":\"mode\"}\n".repeat(3),
        };
        let sides = [side("toolu_a", "agent-a"), side("toolu_b", "agent-b")];

        let threads = Threads::read(&sides, 4);

        assert_eq!(threads.records().count(), 4);
        assert_eq!(threads.cut, ["agent-b"]);
    }

    #[test]
    fn an_agents_transcript_cut_inside_a_character_is_still_found_and_answers() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let session = dir.path().join("s.jsonl");
        let agents = dir.path().join("s").join(SUB_AGENTS);
        std::fs::create_dir_all(&agents).expect("the sub-agents' directory is made");
        std::fs::write(
            agents.join(format!("agent-a1{META}")),
            r#"{"toolUseId":"toolu_a"}"#,
        )
        .expect("the temporary directory is writable");
        let answer = r#"{"type":"assistant","message":{"model":"claude-haiku-4-5","content":[{"type":"text","text":"Done."}]}}"#;
        let mut bytes = format!("{answer}\n").into_bytes();
        bytes.extend_from_slice(&"{\"type\":\"assistant\",\"text\":\"—".as_bytes()[..30]);
        std::fs::write(agents.join(format!("agent-a1.{EXTENSION}")), bytes)
            .expect("the temporary directory is writable");

        let found = side_files(&session, LIMIT, SIDE_FILES).read;
        let [side] = found.as_slice() else {
            panic!("one agent: {:?}", found.len());
        };
        assert_eq!(side.call, "toolu_a");
        assert_eq!(recorded_agent(&side.text).answer.as_deref(), Some("Done."));
    }

    #[test]
    fn the_clis_timing_hooks_recap_and_stopped_agents_are_passed_over_in_silence() {
        let events = folded(&[
            r#"{"type":"system","subtype":"turn_duration","durationMs":12}"#,
            r#"{"type":"system","subtype":"stop_hook_summary","hookCount":1,"hookInfos":[{"command":"echo","durationMs":40}],"hookErrors":[],"preventedContinuation":false,"level":"suggestion"}"#,
            r#"{"type":"system","subtype":"away_summary","content":"Fixed the parser; the gate is green."}"#,
            r#"{"type":"system","subtype":"agents_killed"}"#,
        ]);

        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn a_scheduled_prompt_firing_says_why_the_next_turn_began_with_nobody_typing() {
        let events = folded(&[
            r#"{"type":"system","subtype":"scheduled_task_fire","content":"Claude resuming /loop wakeup (Oct 3 5:56pm)","taskKind":"loop"}"#,
        ]);

        assert_eq!(
            events,
            [Event::Notice {
                message: "Claude resuming /loop wakeup (Oct 3 5:56pm)".to_owned()
            }]
        );
    }

    #[test]
    fn a_retry_recorded_with_no_sentence_of_the_clis_is_said_in_the_api_clients_words() {
        let events = folded(&[
            r#"{"type":"system","subtype":"api_error","level":"error","error":{"message":"Connection error."},"retryAttempt":1,"maxRetries":10}"#,
        ]);

        assert_eq!(
            events,
            [Event::Error {
                message: "a request failed (Connection error.), and the CLI is retrying it: \
                          attempt 1 of 10"
                    .to_owned(),
                fatal: false,
            }]
        );
    }

    #[test]
    fn the_mode_is_reported_when_it_changes_and_not_on_every_record() {
        let events = folded(&[
            r#"{"type":"permission-mode","permissionMode":"plan"}"#,
            r#"{"type":"permission-mode","permissionMode":"plan"}"#,
            r#"{"type":"permission-mode","permissionMode":"default"}"#,
        ]);

        assert_eq!(
            events,
            [
                Event::ModeSelected { mode: Mode::Plan },
                Event::ModeSelected { mode: Mode::Ask },
            ]
        );
    }

    #[test]
    fn a_mode_niobe_has_no_word_for_is_named_rather_than_shown_as_one_it_has() {
        let events =
            folded(&[r#"{"type":"permission-mode","permissionMode":"bypassPermissions"}"#]);

        let [Event::Error { message, fatal }, Event::ModeUnknown] = events.as_slice() else {
            panic!("one warning, and no mode: {events:?}");
        };
        assert!(!fatal);
        assert!(message.contains("bypassPermissions"), "{message}");
    }

    #[test]
    fn a_session_moved_from_plan_to_a_mode_niobe_does_not_model_no_longer_reads_as_plan() {
        let events = folded(&[
            r#"{"type":"permission-mode","permissionMode":"plan"}"#,
            r#"{"type":"permission-mode","permissionMode":"acceptEdits"}"#,
        ]);

        let state = niobe_core::session::SessionState::replay(&events);
        assert_eq!(
            state.mode(),
            None,
            "a session read back in plan is started again in plan, which the operator left: \
             {events:?}"
        );
    }

    #[test]
    fn the_records_the_cli_keeps_for_its_own_screen_are_passed_over_in_silence() {
        let events = folded(&[
            r#"{"type":"attachment","attachment":{"type":"model"}}"#,
            r#"{"type":"file-history-snapshot","messageId":"m"}"#,
            r#"{"type":"queue-operation","operation":"add"}"#,
            r#"{"type":"mode","mode":"normal"}"#,
            r#"{"type":"atis-latch","atis":""}"#,
            r#"{"type":"last-prompt","lastPrompt":"again"}"#,
            r#"{"type":"system","subtype":"turn_duration","durationMs":12}"#,
        ]);

        assert_eq!(events, []);
    }

    /// The records the CLI writes from 2.1.300 of every request it made, in
    /// the shapes recorded on the machine this was written on: one
    /// `api-request` per request and a `api-request-blob` per message it sent,
    /// each beside the session's messages and its agents'.
    #[test]
    fn the_clis_copies_of_its_own_requests_are_passed_over_in_silence() {
        let events = folded(&[
            r#"{"type":"api-request-shape","sessionId":"s-1","shapeHash":"c4b0","timestamp":"2026-10-23T22:47:04.199Z","version":"2.1.309","shape":{"system":[]}}"#,
            r#"{"type":"api-request-blob","sessionId":"s-1","hash":"a9ef","message":{"role":"user","content":[{"type":"text","text":"fix the bug"}]}}"#,
            r#"{"type":"api-request","sessionId":"s-1","id":"69cc","timestamp":"2026-10-23T22:47:04.199Z","version":"2.1.309","querySource":"sdk","shapeHash":"c4b0","params":{"model":"claude-opus-5","max_tokens":32000},"keep":0,"tail":[],"cacheControl":null,"requestDigest":"d1"}"#,
            r#"{"type":"fork-context-ref","agentId":"a46a","parentSessionId":"s-1","parentLastUuid":"8c70","contextLength":1520}"#,
            r#"{"type":"agent-color","agentColor":"red","sessionId":"s-1"}"#,
        ]);

        assert_eq!(events, []);
    }

    /// The list of tools a process used, which the CLI writes beside its
    /// accounting from 2.1.312: furniture, and nothing the fold reads.
    #[test]
    fn the_clis_list_of_the_tools_it_used_is_passed_over_in_silence() {
        let session = [
            prompt("list the files"),
            response("msg_1", "claude-opus-5", 3, 40),
            r#"{"type":"cost-state","startTime":1790744390000,"totalCostUSD":0.01,"modelUsage":{"claude-opus-5":{"inputTokens":3,"outputTokens":40,"costUSD":0.01}}}"#.to_owned(),
        ];
        let tools_used = r#"{"type":"tools-used","tools":["Bash"],"sessionId":"s-1"}"#;
        let without: Vec<&str> = session.iter().map(String::as_str).collect();
        let with: Vec<&str> = without
            .iter()
            .copied()
            .chain([
                tools_used,
                r#"{"type":"tools-used","tools":["Bash","ToolSearch"],"sessionId":"s-1"}"#,
            ])
            .collect();

        assert_eq!(imported(&with), imported(&without));
        assert_eq!(folded(&[tools_used]), []);
    }

    #[test]
    fn the_clis_title_is_reported_when_it_changes_and_not_on_every_record() {
        let events = folded(&[
            r#"{"type":"ai-title","aiTitle":"Interstellar objects in catalog","sessionId":"s-1"}"#,
            r#"{"type":"ai-title","aiTitle":"Interstellar objects in catalog","sessionId":"s-1"}"#,
            r#"{"type":"ai-title","aiTitle":"  ","sessionId":"s-1"}"#,
            r#"{"type":"ai-title","aiTitle":"interstellar-objects-search-issue","sessionId":"s-1"}"#,
        ]);

        assert_eq!(
            events,
            [
                Event::Titled {
                    title: "Interstellar objects in catalog".to_owned()
                },
                Event::Titled {
                    title: "interstellar-objects-search-issue".to_owned()
                },
            ]
        );
    }

    #[test]
    fn a_transcript_the_cli_never_titled_is_titled_by_the_first_prompt_the_operator_typed() {
        let events = imported(&[
            r#"{"type":"user","message":{"role":"user","content":"<command-name>/clear</command-name>"}}"#,
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"Caveat: the messages below were generated by the user"}}"#,
            r#"{"type":"user","message":{"role":"user","content":"Add etag support to the fetcher"}}"#,
        ]);

        // After the conversation is named, which no reply here did.
        assert_eq!(
            events
                .iter()
                .find(|event| !matches!(event, Event::SessionMeta(_))),
            Some(&Event::Titled {
                title: "Add etag support to the fetcher".to_owned()
            })
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::Titled { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn a_transcript_the_cli_titled_is_titled_by_the_cli_alone() {
        let events = imported(&[
            r#"{"type":"user","message":{"role":"user","content":"Add etag support to the fetcher"}}"#,
            r#"{"type":"ai-title","aiTitle":"Etag support","sessionId":"s-1"}"#,
        ]);

        let titles: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::Titled { title } => Some(title.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(titles, ["Etag support"]);
    }

    /// Folds the transcript `lines` through the whole of [`events`], which is
    /// where a file is read as a file rather than as records already parsed.
    fn imported(lines: &[&str]) -> Vec<Event> {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = transcript(dir.path(), "s-1", Duration::ZERO, &lines.join("\n"));
        events(&path, "max", Path::new("/repo")).expect("the transcript reads")
    }

    /// A session opened while its CLI is still writing it ends in the part of
    /// a line the CLI has not finished: that is a record on its way, not one
    /// that could not be read.
    #[test]
    fn a_last_line_the_cli_is_still_writing_is_left_for_later_quietly() {
        let events = imported(&[
            &prompt("folded"),
            r#"{"type":"assistant","message":{"id":"m"#,
        ]);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { .. } | Event::Notice { .. })),
            "{events:?}"
        );
        assert_eq!(
            events.last(),
            Some(&Event::UserMessage {
                text: "folded".to_owned()
            }),
        );
    }

    /// A CLI stopped part-way through a record can leave it cut inside a
    /// character, which is not text at all. That record is on its way like
    /// any other, and what the CLI finished writing before it still reads.
    #[test]
    fn a_record_cut_inside_a_character_is_left_out_and_the_rest_still_reads() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let cut = prompt("cut — here");
        let dash = cut.find('—').expect("the prompt holds a dash");
        let mut bytes = [
            prompt("folded"),
            r#"{"type":"cost-state","totalCostUSD":0.01,"modelUsage":{"claude-sonnet-5":{"inputTokens":1,"outputTokens":2,"costUSD":0.01}}}"#.to_owned(),
            prompt("after"),
        ]
        .map(|line| format!("{line}\n"))
        .concat()
        .into_bytes();
        bytes.extend_from_slice(&cut.as_bytes()[..=dash]);
        let path = dir.path().join(format!("s-1.{EXTENSION}"));
        std::fs::write(&path, bytes).expect("the transcript is written");

        let spent = spent(&path).expect("the transcript reads");
        assert_eq!(spent.cost_usd("claude-sonnet-5"), Some(0.01));
        let events = events(&path, "max", Path::new("/repo")).expect("the transcript reads");
        let prompts: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::UserMessage { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(prompts, ["folded", "after"]);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { .. } | Event::Notice { .. })),
            "{events:?}"
        );
    }

    /// A line the CLI finished, with its line break after it, is a record,
    /// wherever it is: one that cannot be read says so, last or not.
    #[test]
    fn a_finished_line_that_cannot_be_read_says_so_wherever_it_is() {
        for lines in [
            vec![
                prompt("folded"),
                "{\"type\":\"assi".to_owned(),
                prompt("after"),
            ],
            vec![prompt("folded"), "{\"type\":\"assi\n".to_owned()],
        ] {
            let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
            let events = imported(&lines);
            assert!(
                events.iter().any(|event| matches!(
                    event,
                    Event::Error { message, fatal: false } if message.contains("could not read")
                )),
                "{events:?}"
            );
        }
    }

    #[test]
    fn a_session_recorded_by_a_cli_release_nobody_recorded_says_so_once() {
        let events = imported(&[
            r#"{"type":"mode","mode":"normal","version":"9.9.9"}"#,
            r#"{"type":"mode","mode":"normal","version":"9.9.9"}"#,
            &prompt("what did this cost?"),
        ]);

        let said: Vec<&String> = events
            .iter()
            .filter_map(|event| match event {
                Event::Error { message, .. } => Some(message),
                _ => None,
            })
            .collect();
        assert_eq!(said.len(), 1, "{events:?}");
        assert!(said[0].contains("9.9.9"), "{said:?}");
    }

    #[test]
    fn a_session_recorded_by_a_recorded_cli_release_says_nothing_about_it() {
        let version = crate::conformance::RECORDED
            .last()
            .expect("a recorded release");
        let events = imported(&[
            &format!(r#"{{"type":"mode","mode":"normal","version":"{version}"}}"#),
            &prompt("what did this cost?"),
        ]);

        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { .. })),
            "{events:?}"
        );
    }

    #[test]
    fn a_record_this_version_cannot_read_is_shown_and_the_rest_is_kept() {
        let events = folded(&[
            r#"{"type":"teleport","to":"mars"}"#,
            "not json at all",
            &prompt("still folded"),
        ]);

        // A type nobody has read is a notice; a line that is not a record at
        // all is something that could not be read.
        let [
            Event::Notice { message: unknown },
            Event::Error {
                message: unreadable,
                ..
            },
            said,
        ] = events.as_slice()
        else {
            panic!("a notice, a warning and the turn: {events:?}");
        };
        assert!(unknown.contains("teleport"), "{unknown}");
        assert!(unreadable.contains("(untyped)"), "{unreadable}");
        assert_eq!(
            said,
            &Event::UserMessage {
                text: "still folded".to_owned()
            }
        );
    }

    /// A file in the CLI's directory is whatever was put there, and a warning
    /// a line is an entry, its words and a record held while the file is
    /// read: a few megabytes of lines nobody can read would take gigabytes. A
    /// few are listed, which is all anyone reads, and the rest counted.
    #[test]
    fn a_transcript_of_records_nobody_can_read_lists_a_few_and_counts_the_rest() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("s-1.jsonl");
        let mut text = String::new();
        for _ in 0..1000 {
            text.push_str("{\"type\":\"user\"}\n{\"type\":\"teleport\"}\n");
        }
        text.push_str(&prompt("still folded"));
        text.push('\n');
        std::fs::write(&path, text).expect("the temporary directory is writable");

        let events = events(&path, "max", Path::new("/repo")).expect("the file is readable");

        let warned: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::Notice { message } | Event::Error { message, .. } => Some(message.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(warned.len(), UNREAD_LISTED + 1, "{warned:#?}");
        assert!(
            warned
                .last()
                .is_some_and(|last| last.contains(&(2000 - UNREAD_LISTED).to_string())),
            "{warned:#?}"
        );
        assert!(events.contains(&Event::UserMessage {
            text: "still folded".to_owned()
        }));
    }

    #[test]
    fn a_transcript_holding_more_records_than_any_session_writes_is_read_to_the_limit_and_says_so()
    {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("s-1.jsonl");
        let text = format!(
            "{}{}\n{}\n",
            "{\"type\":\"mode\"}\n".repeat(RECORDS - 1),
            prompt("at the limit"),
            prompt("past the limit")
        );
        std::fs::write(&path, text).expect("the temporary directory is writable");

        let events = events(&path, "max", Path::new("/repo")).expect("the file is readable");

        let said = |text: &str| {
            events.contains(&Event::UserMessage {
                text: text.to_owned(),
            })
        };
        assert!(said("at the limit"));
        assert!(!said("past the limit"));
        assert!(
            events.iter().any(|event| matches!(event,
                Event::Error { message, .. } if message.contains(&RECORDS.to_string()))),
            "{:?}",
            events.last()
        );
    }

    #[test]
    fn a_transcript_that_makes_more_entries_than_any_session_is_read_to_the_limit_and_says_so() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("s-1.jsonl");
        let text: String = (0..50)
            .map(|n| format!("{}\n", prompt(&format!("p{n}"))))
            .collect();
        std::fs::write(&path, text).expect("the temporary directory is writable");

        let events: Vec<Event> = timed_within(&path, "max", Path::new("/repo"), 10)
            .expect("the file is readable")
            .into_iter()
            .map(|timed| timed.event)
            .collect();

        assert!(events.len() < 20, "{}", events.len());
        assert!(
            events.iter().any(|event| matches!(event,
                Event::Error { message, .. } if message.contains("more than 10 entries"))),
            "{events:?}"
        );
    }

    /// Every line of a transcript is held as a record while it is read, so a
    /// file of the shortest lines a record can be is held at this many times
    /// its size: a line of a variant's whole struct, held inline, made a
    /// sixteen-byte line hold three hundred and fifty.
    #[test]
    fn a_record_held_while_a_transcript_is_read_is_a_few_words_long() {
        assert!(
            std::mem::size_of::<Record<'_>>() <= 96,
            "{}",
            std::mem::size_of::<Record<'_>>()
        );
    }

    /// One API response, written out as the CLI writes one.
    fn response(id: &str, model: &str, input: u64, output: u64) -> String {
        format!(
            r#"{{"type":"assistant","message":{{"id":"{id}","role":"assistant","model":"{model}",
               "content":[{{"type":"text","text":"said"}}],
               "usage":{{"input_tokens":{input},"output_tokens":{output}}}}}}}"#
        )
        .replace('\n', "")
    }

    #[test]
    fn a_session_the_cli_has_not_closed_is_counted_from_its_own_messages() {
        let one = response("msg_1", "claude-opus-5", 3, 40);

        let events = folded(&[&one, &one]);

        let counted: Vec<&Event> = events
            .iter()
            .filter(|event| matches!(event, Event::Usage(_)))
            .collect();
        // Once for the response, however many records it was written over, and
        // with nothing else to count it from.
        assert_eq!(
            counted,
            [&Event::Usage(niobe_core::Usage {
                input: 3,
                output: 40,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: None,
                reasoning: 0,
                model: "claude-opus-5".to_owned(),
                cost_usd: None,
                settles_model: Some(false),
                fast: false,
            })]
        );
    }

    /// A session the CLI has not closed is counted from its messages, and the
    /// lifetime a message's cache writes were bought for is on the message.
    /// Dropping it here would price those writes at the five-minute rate, on
    /// exactly the sessions that have no accounting to be checked against.
    #[test]
    fn an_unclosed_sessions_cache_writes_keep_the_lifetime_they_were_bought_for() {
        let written = r#"{"type":"assistant","message":{"id":"msg_1","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"said"}],"usage":{"input_tokens":3,"output_tokens":40,"cache_read_input_tokens":900,"cache_creation_input_tokens":80,"cache_creation":{"ephemeral_1h_input_tokens":50,"ephemeral_5m_input_tokens":30}}}}"#;

        let events = folded(&[written]);

        let counted: Vec<&Event> = events
            .iter()
            .filter(|event| matches!(event, Event::Usage(_)))
            .collect();
        assert_eq!(
            counted,
            [&Event::Usage(niobe_core::Usage {
                input: 3,
                output: 40,
                cache_read: 900,
                cache_write: 80,
                cache_write_1h: Some(50),
                reasoning: 0,
                model: "claude-opus-5".to_owned(),
                cost_usd: None,
                settles_model: Some(false),
                fast: false,
            })]
        );
    }

    /// The CLI writes the speed each request was served at beside its
    /// counts. A message served in fast mode is owed for at the fast price,
    /// which the price table knows as a multiple of the standard one; read as
    /// standard, an unclosed session's estimate would be half of it.
    #[test]
    fn a_message_served_in_fast_mode_is_counted_as_fast() {
        let at = |speed: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"id":"msg_1","role":"assistant","model":"claude-opus-5","content":[{{"type":"text","text":"said"}}],"usage":{{"input_tokens":3,"output_tokens":40,"speed":"{speed}"}}}}}}"#
            )
        };
        let fast = |speed: &str| -> Vec<bool> {
            folded(&[&at(speed)])
                .iter()
                .filter_map(|event| match event {
                    Event::Usage(usage) => Some(usage.fast),
                    _ => None,
                })
                .collect()
        };

        assert_eq!(fast("fast"), [true]);
        assert_eq!(fast("standard"), [false]);
    }

    #[test]
    fn a_message_the_cli_wrote_itself_does_not_rename_the_model_the_session_runs_on() {
        let events = folded(&[
            &response("msg_1", "claude-opus-5", 3, 40),
            &response("msg_2", NO_MODEL, 0, 0),
        ]);

        let models: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::SessionMeta(meta) => meta.model.as_deref(),
                _ => None,
            })
            .collect();
        assert_eq!(models, ["claude-opus-5"]);
        // The message itself is still what the operator was shown.
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::AssistantMessage { .. }))
                .count(),
            2
        );
    }

    /// The CLI writes the message it shows for a failed request, or for the
    /// plan's limit, with a `usage` of nothing: no request was sent, so it
    /// measured no context. Read as one, the context meter would fall to a
    /// `0` nobody measured, and a compaction's row would say it shrank the
    /// conversation to nothing.
    #[test]
    fn a_message_the_cli_wrote_itself_leaves_the_context_where_the_last_request_put_it() {
        let events = folded(&[
            &response("msg_1", "claude-opus-5", 3, 40),
            &response("msg_2", NO_MODEL, 0, 0),
        ]);

        let contexts: Vec<u64> = events
            .iter()
            .filter_map(|event| match event {
                Event::Context(context) => Some(context.tokens),
                _ => None,
            })
            .collect();
        assert_eq!(contexts, [3]);
        let usage: Vec<u64> = events
            .iter()
            .filter_map(|event| match event {
                Event::Usage(usage) => Some(usage.output),
                _ => None,
            })
            .collect();
        assert_eq!(usage, [40], "a request nobody sent is no usage record");
    }

    #[test]
    fn a_cost_the_cli_could_not_finish_is_said_to_be_short() {
        let events = folded(&[
            r#"{"type":"cost-state","totalCostUSD":0.5,"hasUnknownModelCost":true,
                "modelUsage":{"m":{"inputTokens":1,"outputTokens":1,"costUSD":0.5}}}"#,
        ]);

        // The cost-state line is read as the CLI's closing line, so the turn
        // it closes ends after it.
        let [
            Event::Error { message, fatal },
            Event::Usage(_),
            Event::TurnEnded,
        ] = events.as_slice()
        else {
            panic!("the warning and the cost: {events:?}");
        };
        assert!(!fatal);
        assert!(message.contains("less than the session cost"), "{message}");
    }

    #[test]
    fn the_turns_the_cli_wrote_for_itself_are_not_the_operators() {
        let events = folded(&[
            r#"{"type":"user","message":{"role":"user","content":"a caveat"},"isMeta":true}"#,
            &prompt("and this is mine"),
        ]);

        assert_eq!(
            events,
            [Event::UserMessage {
                text: "and this is mine".to_owned()
            }]
        );
    }

    /// Stopping a request at the CLI's own prompt leaves its note in the
    /// session's file as a user turn of plain text, unmarked, as 2.1.285
    /// writes it. Read as a prompt, it would be recalled by Up and listed in
    /// the history as one the operator sent, and open a turn of its own.
    #[test]
    fn the_note_an_interrupt_leaves_is_not_a_prompt_and_opens_no_turn() {
        let interrupted = |text: &str| {
            format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"text","text":{text:?}}}]}},"entrypoint":"cli"}}"#
            )
        };
        let events = folded(&[
            &prompt("refactor the parser"),
            r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5","content":[{"type":"text","text":"Starting"}]}}"#,
            &interrupted("[Request interrupted by user]"),
            &interrupted("[Request interrupted by user for tool use]"),
            &prompt("only the lexer, then"),
        ]);

        let said: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::UserMessage { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(said, ["refactor the parser", "only the lexer, then"]);
        let state = niobe_core::SessionState::replay(&events);
        assert_eq!(
            state.turns().len() + usize::from(state.turn_running()),
            2,
            "{events:?}"
        );
    }

    /// The message Claude Code 2.1.333 writes for the request its own abort
    /// cut where the operator stopped a turn during a call, taking the abort
    /// for a sleep, as its transcript keeps it.
    const CUT_BY_THE_STOP: &str = r#"{"type":"assistant","error":"server_error","isApiErrorMessage":true,"message":{"id":"m-cut","model":"<synthetic>","role":"assistant","content":[{"type":"text","text":"API Error: Your computer went to sleep mid-response. The response above may be incomplete."}],"usage":{"input_tokens":0,"output_tokens":0}}}"#;

    /// A call of the session's to `Bash`, as the transcript keeps it.
    const BASH_CALL: &str = r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5-5","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"sleep 30"}}]}}"#;

    /// The note the CLI writes where the operator stopped a call.
    const INTERRUPTED_FOR_TOOL_USE: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]}}"#;

    fn warnings(events: &[Event]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Error { message, .. } => Some(message.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Read back as the live session read it: the stop the operator asked
    /// for, and no failure of the request it cut.
    #[test]
    fn the_request_a_stop_cut_is_not_said_as_a_failure_when_read_back() {
        let events = read_back(&[
            &prompt("wait a while"),
            BASH_CALL,
            CUT_BY_THE_STOP,
            INTERRUPTED_FOR_TOOL_USE,
        ]);
        assert!(warnings(&events).is_empty(), "{events:?}");

        // The call's result, refused, goes between the two where the CLI
        // writes one, as 2.1.332 does for a call the operator stopped.
        let refused = read_back(&[
            &prompt("wait a while"),
            BASH_CALL,
            CUT_BY_THE_STOP,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","is_error":true,"content":"The user doesn't want to proceed with this tool use. The tool use was rejected."}]}}"#,
            INTERRUPTED_FOR_TOOL_USE,
        ]);
        assert!(warnings(&refused).is_empty(), "{refused:?}");
    }

    /// A failure the session went on past was not the stop's, as the live
    /// session reads it.
    #[test]
    fn a_failure_the_session_went_on_past_is_said_when_read_back_though_a_stop_follows() {
        let events = read_back(&[
            &prompt("wait a while"),
            BASH_CALL,
            CUT_BY_THE_STOP,
            r#"{"type":"assistant","message":{"id":"msg_2","model":"claude-opus-5-5","content":[{"type":"text","text":"Trying again."}]}}"#,
            INTERRUPTED_FOR_TOOL_USE,
        ]);

        assert_eq!(warnings(&events).len(), 1, "{events:?}");
    }

    /// A failure no stop followed is the turn's, said where the next record
    /// of the session's is read, or where the transcript ends.
    #[test]
    fn a_failure_no_stop_followed_is_said_when_read_back() {
        let words = "API Error: Your computer went to sleep mid-response. The response above may \
                     be incomplete.";
        let at_the_end = read_back(&[&prompt("wait a while"), BASH_CALL, CUT_BY_THE_STOP]);
        assert_eq!(warnings(&at_the_end), [words], "{at_the_end:?}");

        let before_the_next = folded(&[
            &prompt("wait a while"),
            BASH_CALL,
            CUT_BY_THE_STOP,
            &prompt("try again"),
        ]);
        assert_eq!(warnings(&before_the_next), [words], "{before_the_next:?}");
        let said = before_the_next
            .iter()
            .position(|event| matches!(event, Event::Error { .. }));
        let asked = before_the_next
            .iter()
            .rposition(|event| matches!(event, Event::UserMessage { text } if text == "try again"));
        assert!(said < asked, "{before_the_next:?}");
    }

    #[test]
    fn an_interrupts_note_is_never_what_a_session_is_listed_by() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let lines = [
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#
                .to_owned(),
            prompt("what changed in the last commit?"),
        ];
        let path = transcript(dir.path(), "s", Duration::ZERO, &lines.join("\n"));

        assert_eq!(
            opening(&path).first_prompt.as_deref(),
            Some("what changed in the last commit?")
        );
    }

    /// A sub-agent call and the CLI's answer that it launched the agent in the
    /// background, as Claude Code 2.1.278 writes both to its transcript.
    const LAUNCHED: [&str; 2] = [
        r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-haiku-4-5-20251001","content":[{"type":"tool_use","id":"toolu_a","name":"Agent","input":{"subagent_type":"quick-lookup","description":"Summarize catalog/cache.py","prompt":"Read it."}}]}}"#,
        r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_a","content":[{"type":"text","text":"Async agent launched successfully."}]}]},"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a819f5cc82e486a11"}}"#,
    ];

    /// The turn the CLI writes when background work stops, naming the call
    /// that started it.
    fn notification(id: &str, status: &str) -> String {
        format!(
            r#"{{"type":"user","message":{{"role":"user","content":"<task-notification>\n<task-id>a819f5cc82e486a11</task-id>\n<tool-use-id>{id}</tool-use-id>\n<output-file>/tmp/a.output</output-file>\n<status>{status}</status>\n<summary>Agent \"Summarize catalog/cache.py\" finished</summary>\n</task-notification>"}},"origin":{{"kind":"task-notification"}}}}"#
        )
    }

    #[test]
    fn a_background_sub_agent_in_a_transcript_ends_where_the_cli_wrote_that_it_stopped() {
        let launched = folded(&LAUNCHED);
        assert!(
            launched
                .iter()
                .any(|event| matches!(event, Event::AgentSpawn { .. })),
            "{launched:?}"
        );
        assert!(
            launched
                .iter()
                .all(|event| !matches!(event, Event::AgentExit { .. })),
            "ended at its launch: {launched:?}"
        );

        for (status, outcome) in [
            ("completed", AgentOutcome::Completed),
            ("failed", AgentOutcome::Failed),
            ("killed", AgentOutcome::Cancelled),
        ] {
            let stopped = notification("toolu_a", status);
            let events = folded(&[LAUNCHED[0], LAUNCHED[1], &stopped]);

            let exits: Vec<&Event> = events
                .iter()
                .filter(|event| matches!(event, Event::AgentExit { .. }))
                .collect();
            assert_eq!(
                exits,
                [&Event::AgentExit {
                    id: AgentId::new("toolu_a"),
                    outcome
                }],
                "{status}"
            );
        }
    }

    #[test]
    fn the_cli_saying_background_work_stopped_is_not_the_operator_speaking() {
        let about_a_command = notification("toolu_bash", "completed");
        let events = folded(&[&about_a_command]);

        assert_eq!(
            events,
            [Event::Notice {
                message: "the CLI started this turn to tell the agent: Agent \"Summarize \
                          catalog/cache.py\" finished"
                    .to_owned()
            }],
            "said as the CLI's own news of work this transcript never showed starting"
        );
    }

    /// An edit as the CLI writes it to its own transcript: the report of the
    /// change is under `toolUseResult`, the transcript's spelling of the live
    /// stream's `tool_use_result`.
    #[test]
    fn an_imported_edit_carries_the_hunks_the_cli_wrote_beside_it() {
        let events = folded(&[
            r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5","content":[{"type":"tool_use","id":"toolu_e","name":"Edit","input":{"file_path":"/repo/notes.txt","old_string":"beta","new_string":"gamma","replace_all":false}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_e","content":"The file /repo/notes.txt has been updated successfully."}]},"toolUseResult":{"filePath":"/repo/notes.txt","oldString":"beta","newString":"gamma","structuredPatch":[{"oldStart":1,"oldLines":2,"newStart":1,"newLines":2,"lines":[" alpha","-beta","+gamma"]}],"userModified":false,"replaceAll":false}}"#,
        ]);

        let hunks: Vec<usize> = events
            .iter()
            .filter_map(|event| match event {
                Event::FileChange { hunks, .. } => Some(hunks.len()),
                _ => None,
            })
            .collect();
        assert_eq!(hunks, [1], "{events:?}");
    }

    /// Two sub-agents spawned in one message, each editing `/repo/notes.txt`
    /// in its own file, the first agent's result stamped at `first` and the
    /// second's at `second`: the session's events, folded.
    fn two_agents_editing(first: &str, second: &str) -> Vec<Event> {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let spawn = |id: &str| {
            format!(
                r#"{{"type":"tool_use","id":"{id}","name":"Agent","input":{{"subagent_type":"quick-lookup","description":"edit","prompt":"Edit."}}}}"#
            )
        };
        let session = format!(
            r#"{{"type":"assistant","timestamp":"2026-09-19T11:00:00.000Z","message":{{"id":"m","model":"claude-opus-5","content":[{},{}]}}}}"#,
            spawn("toolu_a"),
            spawn("toolu_b")
        );
        std::fs::write(dir.path().join("s.jsonl"), session)
            .expect("the temporary directory is writable");
        let edit = |agent: &str, at: &str, hunk: &str| {
            format!(
                "{}\n{}\n",
                format_args!(
                    r#"{{"type":"assistant","timestamp":"2026-09-19T11:00:01.000Z","message":{{"id":"m_{agent}","model":"claude-haiku-4-5","content":[{{"type":"tool_use","id":"toolu_e{agent}","name":"Edit","input":{{"file_path":"/repo/notes.txt","old_string":"x","new_string":"y","replace_all":false}}}}]}}}}"#
                ),
                format_args!(
                    r#"{{"type":"user","timestamp":"{at}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_e{agent}","content":"The file /repo/notes.txt has been updated successfully."}}]}},"toolUseResult":{{"filePath":"/repo/notes.txt","oldString":"x","newString":"y","structuredPatch":[{hunk}],"userModified":false,"replaceAll":false}}}}"#
                )
            )
        };
        let top =
            r#"{"oldStart":1,"oldLines":1,"newStart":1,"newLines":2,"lines":["+header"," alpha"]}"#;
        let lower =
            r#"{"oldStart":9,"oldLines":1,"newStart":9,"newLines":2,"lines":[" i","+after i"]}"#;
        write_agent(dir.path(), "agent-a", "toolu_a", &edit("a", first, top));
        write_agent(dir.path(), "agent-b", "toolu_b", &edit("b", second, lower));
        events(&dir.path().join("s.jsonl"), "max", Path::new("/repo"))
            .expect("the transcript reads")
    }

    /// Two agents' edits to one file stamped the same instant are put in an
    /// order the stamps do not decide, which may not be the order the live
    /// stream had them in, and where the session's lines now are depends on
    /// that order: the file's lines read as not located rather than placed
    /// by a guess. Stamped apart, they are placed as the stamps order them.
    #[test]
    fn two_agents_edits_to_one_file_stamped_the_same_instant_leave_its_lines_unlocated() {
        let tied = two_agents_editing("2026-09-19T11:00:02.000Z", "2026-09-19T11:00:02.000Z");
        let state = niobe_core::SessionState::replay(&tied);
        let file = state
            .files()
            .iter()
            .find(|file| file.path == "notes.txt")
            .expect("the file is changed");
        assert_eq!(
            (file.added, file.removed),
            (2, 0),
            "the counts hold whatever the order"
        );
        assert_eq!(file.marks(), None, "{tied:?}");

        let apart = two_agents_editing("2026-09-19T11:00:02.000Z", "2026-09-19T11:00:03.000Z");
        let state = niobe_core::SessionState::replay(&apart);
        let file = state
            .files()
            .iter()
            .find(|file| file.path == "notes.txt")
            .expect("the file is changed");
        assert!(file.marks().is_some(), "{apart:?}");
    }

    /// Writes a session's file and one sub-agent's file beside it, spawned by
    /// call `toolu_a`, and folds the session.
    fn with_agent(session: &[&str], agent: &[&str]) -> Vec<Event> {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join(format!("s.{EXTENSION}"));
        std::fs::write(&path, session.join("\n")).expect("the session is written");
        let sides = dir.path().join("s").join(SUB_AGENTS);
        std::fs::create_dir_all(&sides).expect("the sub-agents' directory is made");
        std::fs::write(
            sides.join(format!("agent-a1{META}")),
            r#"{"toolUseId":"toolu_a"}"#,
        )
        .expect("the temporary directory is writable");
        std::fs::write(
            sides.join(format!("agent-a1.{EXTENSION}")),
            agent.join("\n"),
        )
        .expect("the temporary directory is writable");
        events(&path, "max", Path::new("/repo")).expect("the transcript reads")
    }

    /// A shell command a sub-agent put in the background, as its own file
    /// holds the call and the CLI's word that the command was moved there.
    fn agent_backgrounds(call: &str, task: &str) -> [String; 2] {
        [
            format!(
                r#"{{"type":"assistant","message":{{"id":"msg_{call}","model":"claude-haiku-4-5-20251001","content":[{{"type":"tool_use","id":"{call}","name":"Bash","input":{{"command":"cargo build","run_in_background":true}}}}]}}}}"#
            ),
            format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{call}","content":"Command running in background with ID: {task}.","is_error":false}}]}},"toolUseResult":{{"stdout":"","stderr":"","interrupted":false,"backgroundTaskId":"{task}"}}}}"#
            ),
        ]
    }

    /// One `<task-notification>` as the CLI writes it into a turn.
    fn stopped(call: &str, task: &str, status: &str, summary: &str) -> String {
        format!(
            r"<task-notification>\n<task-id>{task}</task-id>\n<tool-use-id>{call}</tool-use-id>\n<output-file>/tmp/{task}.output</output-file>\n<status>{status}</status>\n<summary>{summary}</summary>\n</task-notification>"
        )
    }

    fn background_ends(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::BackgroundCommandEnded { id } => Some(id.to_string()),
                _ => None,
            })
            .collect()
    }

    /// A turn the CLI started on its own to pass a monitor's news on reads
    /// back as it read live: what it was started to tell the agent first,
    /// then the reply. A background command's end, which its own notice
    /// says, is not said a second time.
    #[test]
    fn a_turn_the_cli_started_on_a_monitors_news_says_that_news_before_its_reply() {
        let [called, moved] = agent_backgrounds("toolu_bg", "b1");
        let expired = r#"{"type":"user","message":{"role":"user","content":"<task-notification>\n<task-id>bj2u282zx</task-id>\n<summary>Monitor event: \"gate.log\"</summary>\n<event>[Monitor expired after 30m with 2 events delivered.]</event>\n</task-notification>"},"uuid":"n1","origin":{"kind":"task-notification","producer":"session-task"},"promptSource":"system","turnOrigin":"task_notification"}"#;
        let command_ended = format!(
            r#"{{"type":"user","message":{{"role":"user","content":"{}"}},"origin":{{"kind":"task-notification"}}}}"#,
            stopped(
                "toolu_bg",
                "b1",
                "completed",
                r#"Background command \"cargo build\" completed (exit code 0)"#
            ),
        );
        let reply = r#"{"type":"assistant","message":{"id":"msg_r","model":"claude-opus-5","content":[{"type":"text","text":"The monitor expired."}]}}"#;
        let events = folded(&[&called, &moved, expired, reply, &command_ended]);

        let said: Vec<String> = events
            .iter()
            .filter_map(|event| match event {
                Event::Notice { message } => Some(message.clone()),
                Event::AssistantMessage { text, .. } => Some(format!("reply: {text}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            said,
            [
                "the CLI started this turn to tell the agent: Monitor event: \"gate.log\" — \
                 [Monitor expired after 30m with 2 events delivered.]",
                "reply: The monitor expired.",
                "the background command `cargo build` finished with exit code 0",
            ]
        );
    }

    /// In a sub-agent's own file the CLI marks the turn that says its
    /// background work stopped as one of its own notes (`isMeta`), which the
    /// session's file never does. Measured on the machine this was written
    /// on, 1 November 2026: all 146 such turns in agents' files were marked,
    /// none of the 1,282 in sessions' files, and five of the agents' named
    /// two commands in one turn. Passed over as a note, the command read
    /// back as running for ever, and how it ended was never said.
    #[test]
    fn a_sub_agents_background_commands_end_where_its_own_file_says_they_stopped() {
        let [called_1, moved_1] = agent_backgrounds("toolu_bg1", "b1");
        let [called_2, moved_2] = agent_backgrounds("toolu_bg2", "b2");
        let both = format!(
            r#"{{"type":"user","isMeta":true,"message":{{"role":"user","content":"{}\n{}"}},"origin":{{"kind":"task-notification"}}}}"#,
            stopped(
                "toolu_bg1",
                "b1",
                "failed",
                r#"Background command \"cargo build\" failed with exit code 101"#
            ),
            stopped(
                "toolu_bg2",
                "b2",
                "completed",
                r#"Background command \"cargo build\" completed (exit code 0)"#
            ),
        );
        let events = with_agent(
            &[
                r#"{"type":"assistant","message":{"id":"msg_s","model":"claude-opus-5","content":[{"type":"tool_use","id":"toolu_a","name":"Agent","input":{"subagent_type":"general-purpose","description":"Build it","prompt":"Build."}}]}}"#,
            ],
            &[&called_1, &moved_1, &called_2, &moved_2, &both],
        );

        assert_eq!(
            background_ends(&events),
            ["toolu_bg1", "toolu_bg2"],
            "{events:?}"
        );
        let notices: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::Notice { message } => Some(message.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            notices,
            [
                "the background command `cargo build` failed with exit code 101",
                "the background command `cargo build` finished with exit code 0",
            ]
        );
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, Event::UserMessage { .. })),
            "the CLI's note is nobody speaking: {events:?}"
        );
    }

    fn output_counts(events: &[Event]) -> Vec<(String, u64)> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Usage(usage) => Some((usage.model.clone(), usage.output)),
                _ => None,
            })
            .collect()
    }

    /// A CLI that ended without writing its accounting — killed, or gone
    /// with the machine — leaves nothing of its own for the session's next
    /// process to restore, so that process's `cost-state` may count from its
    /// own start, which it records. Measured on the machine this was written on, 28
    /// October 2026: of 1,218 accountings, three followed messages stamped
    /// before the process that wrote them started. In two the accounting
    /// matched the messages after the start to within the compactions it
    /// ran; the third held nothing of a model that only the messages before
    /// it had run on. Read as covered, those messages are counted by nothing.
    #[test]
    fn what_a_process_that_left_no_accounting_spent_is_counted_from_its_messages() {
        let at = |stamp: &str, record: String| {
            record.replacen('{', &format!(r#"{{"timestamp":"{stamp}","#), 1)
        };
        let events = imported(&[
            &at("2026-09-30T05:00:00.000Z", prompt("first")),
            &at(
                "2026-09-30T05:00:01.000Z",
                response("msg_1", "claude-opus-5", 3, 40),
            ),
            &at("2026-09-30T09:00:30.000Z", prompt("second")),
            &at(
                "2026-09-30T09:00:31.000Z",
                response("msg_2", "claude-opus-5", 5, 7),
            ),
            r#"{"type":"cost-state","startTime":1790758820000,"totalCostUSD":0.01,"modelUsage":{"claude-opus-5":{"inputTokens":5,"outputTokens":7,"costUSD":0.01}}}"#,
        ]);

        let counted = events
            .iter()
            .filter_map(|event| match event {
                Event::Usage(usage) => Some((usage.input, usage.output)),
                _ => None,
            })
            .fold((0, 0), |(input, output), (i, o)| (input + i, output + o));
        assert_eq!(
            counted,
            (3 + 5, 40 + 7),
            "the first process's response from its message, the second's from its accounting: \
             {events:?}"
        );
    }

    /// The CLI writes a `/compact` the operator typed after the compaction it
    /// ran: the boundary, the summary, and only then the command and what it
    /// printed. Live, the command is a turn of its own that the compaction
    /// is part of; read back, it is the same turn, and the turn the operator
    /// worked in before it is no compaction.
    #[test]
    fn a_typed_compact_is_a_turn_of_its_own_and_the_turn_before_it_did_not_compact() {
        let events = imported(&[
            &prompt("first"),
            &response("msg_1", "claude-opus-5", 150_000, 40),
            r#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"manual","preTokens":150040,"postTokens":4282}}"#,
            COMPACT_SUMMARY,
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"<local-command-caveat>Caveat: the messages below were generated while running local commands.</local-command-caveat>"}}"#,
            r#"{"type":"user","message":{"role":"user","content":"<command-name>/compact</command-name>\n<command-message>compact</command-message>\n<command-args>keep the plan</command-args>"}}"#,
            r#"{"type":"user","message":{"role":"user","content":"<local-command-stdout>Compacted </local-command-stdout>"}}"#,
            &prompt("second"),
            &response("msg_2", "claude-opus-5", 9_000, 20),
        ]);

        let said: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::UserMessage { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(said, ["first", "/compact keep the plan", "second"]);
        let state = niobe_core::SessionState::replay(&events);
        let compacted: Vec<_> = state.turns().iter().map(|turn| turn.compacted).collect();
        assert_eq!(
            compacted,
            [None, Some(CompactTrigger::Manual)],
            "the last turn is still open: {events:?}"
        );
    }

    /// A compaction leaves the context the backend says it left, as it does
    /// live: the window an accounting after it reports for the model is no
    /// reason to put back the size of the conversation the model no longer
    /// has, which would draw the meter as full again and the compaction's
    /// row as having shrunk the context to what it held before.
    #[test]
    fn a_window_learnt_after_a_compaction_does_not_restate_what_it_compacted() {
        let at = |stamp: &str, record: String| {
            record.replacen('{', &format!(r#"{{"timestamp":"{stamp}","#), 1)
        };
        let events = imported(&[
            &at("2026-09-30T05:00:00.000Z", prompt("first")),
            &at(
                "2026-09-30T05:00:01.000Z",
                response("msg_1", "claude-opus-5", 150_000, 40),
            ),
            &at(
                "2026-09-30T05:00:02.000Z",
                r#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"manual","preTokens":150040,"postTokens":4282}}"#.to_owned(),
            ),
            &at("2026-09-30T09:00:30.000Z", prompt("second")),
            r#"{"type":"cost-state","startTime":1790758820000,"totalCostUSD":0.01,"modelUsage":{"claude-opus-5":{"inputTokens":5,"outputTokens":7,"costUSD":0.01,"contextWindow":200000}}}"#,
        ]);

        let compacted = events
            .iter()
            .position(|event| matches!(event, Event::Compacted { .. }))
            .expect("the boundary is read as a compaction");
        let restated: Vec<u64> = events[compacted..]
            .iter()
            .filter_map(|event| match event {
                Event::Context(context) => Some(context.tokens),
                _ => None,
            })
            .collect();
        assert_eq!(restated, Vec::<u64>::new(), "{events:?}");
        let state = niobe_core::SessionState::replay(&events);
        assert_eq!(state.context().map(|context| context.tokens), Some(4_282));
        assert!(state.context_is_a_floor());
    }

    /// A process that ended without an accounting between two that wrote
    /// one: the last restored neither the first's running totals nor the
    /// lost process's, and counted from the start it records, so its
    /// accounting is its own spend.
    #[test]
    fn a_process_lost_between_two_accountings_is_counted_once_and_neither_accounting_twice() {
        let at = |stamp: &str, record: String| {
            record.replacen('{', &format!(r#"{{"timestamp":"{stamp}","#), 1)
        };
        let events = imported(&[
            &at("2026-09-30T05:00:00.000Z", prompt("first")),
            &at(
                "2026-09-30T05:00:01.000Z",
                response("msg_1", "claude-opus-5", 2, 10),
            ),
            r#"{"type":"cost-state","startTime":1790744390000,"totalCostUSD":0.01,"modelUsage":{"claude-opus-5":{"inputTokens":2,"outputTokens":10,"costUSD":0.01}}}"#,
            &at("2026-09-30T07:00:00.000Z", prompt("second")),
            &at(
                "2026-09-30T07:00:01.000Z",
                response("msg_2", "claude-opus-5", 3, 40),
            ),
            &at("2026-09-30T09:00:30.000Z", prompt("third")),
            &at(
                "2026-09-30T09:00:31.000Z",
                response("msg_3", "claude-opus-5", 5, 7),
            ),
            r#"{"type":"cost-state","startTime":1790758820000,"totalCostUSD":0.02,"modelUsage":{"claude-opus-5":{"inputTokens":5,"outputTokens":7,"costUSD":0.02}}}"#,
        ]);

        let counted = events
            .iter()
            .filter_map(|event| match event {
                Event::Usage(usage) => Some((usage.input, usage.output)),
                _ => None,
            })
            .fold((0, 0), |(input, output), (i, o)| (input + i, output + o));
        assert_eq!(counted, (2 + 3 + 5, 10 + 40 + 7), "{events:?}");
    }

    /// The lost process spent money no accounting recorded: the next
    /// accounting's cost covers its own process alone, so the session's
    /// figure is the two accountings' and a floor under what was spent, not
    /// the whole of it.
    #[test]
    fn a_process_lost_between_two_accountings_leaves_the_session_cost_a_floor() {
        let at = |stamp: &str, record: String| {
            record.replacen('{', &format!(r#"{{"timestamp":"{stamp}","#), 1)
        };
        let events = imported(&[
            &at("2026-09-30T05:00:00.000Z", prompt("first")),
            &at(
                "2026-09-30T05:00:01.000Z",
                response("msg_1", "claude-opus-5", 2, 10),
            ),
            r#"{"type":"cost-state","startTime":1790744390000,"totalCostUSD":0.01,"modelUsage":{"claude-opus-5":{"inputTokens":2,"outputTokens":10,"costUSD":0.01}}}"#,
            &at("2026-09-30T07:00:00.000Z", prompt("second")),
            &at(
                "2026-09-30T07:00:01.000Z",
                response("msg_2", "claude-opus-5", 3, 40),
            ),
            &at("2026-09-30T09:00:30.000Z", prompt("third")),
            &at(
                "2026-09-30T09:00:31.000Z",
                response("msg_3", "claude-opus-5", 5, 7),
            ),
            r#"{"type":"cost-state","startTime":1790758820000,"totalCostUSD":0.02,"modelUsage":{"claude-opus-5":{"inputTokens":5,"outputTokens":7,"costUSD":0.02}}}"#,
        ]);

        let state = niobe_core::SessionState::replay(&events);
        let totals = state.totals();
        assert!(
            (totals.reported_cost_usd - 0.03).abs() < 1e-9,
            "{}",
            totals.reported_cost_usd
        );
        assert!(
            !totals.cost_fully_reported(),
            "the lost process's 43 tokens are in no cost, yet the session reads as whole: {events:#?}"
        );
    }

    /// Read back, the process that ended without an accounting ends where the
    /// next one's first record is stamped, as a live session is told when
    /// its CLI is stopped between turns: its 3 input and 40 output tokens
    /// are in neither accounting, so they stay owed for past the next
    /// process's bill rather than being read as covered by it.
    #[test]
    fn a_process_lost_between_two_accountings_ends_before_the_next_and_what_it_spent_stays_owed() {
        let at = |stamp: &str, record: String| {
            record.replacen('{', &format!(r#"{{"timestamp":"{stamp}","#), 1)
        };
        let events = imported(&[
            &at("2026-09-30T05:00:00.000Z", prompt("first")),
            &at(
                "2026-09-30T05:00:01.000Z",
                response("msg_1", "claude-opus-5", 2, 10),
            ),
            r#"{"type":"cost-state","startTime":1790744390000,"totalCostUSD":0.01,"modelUsage":{"claude-opus-5":{"inputTokens":2,"outputTokens":10,"costUSD":0.01}}}"#,
            &at("2026-09-30T07:00:00.000Z", prompt("second")),
            &at(
                "2026-09-30T07:00:01.000Z",
                response("msg_2", "claude-opus-5", 3, 40),
            ),
            &at("2026-09-30T09:00:30.000Z", prompt("third")),
            &at(
                "2026-09-30T09:00:31.000Z",
                response("msg_3", "claude-opus-5", 5, 7),
            ),
            r#"{"type":"cost-state","startTime":1790758820000,"totalCostUSD":0.02,"modelUsage":{"claude-opus-5":{"inputTokens":5,"outputTokens":7,"costUSD":0.02}}}"#,
        ]);

        let ended: Vec<usize> = events
            .iter()
            .enumerate()
            .filter(|(_, event)| **event == Event::ProcessEnded)
            .map(|(at, _)| at)
            .collect();
        let lost = events
            .iter()
            .position(|event| matches!(event, Event::Usage(usage) if usage.output == 40))
            .expect("the lost process's response is counted from its message");
        let third = events
            .iter()
            .position(|event| matches!(event, Event::UserMessage { text } if text == "third"))
            .expect("the third prompt is read");
        assert_eq!(ended.len(), 1, "{events:#?}");
        assert!(lost < ended[0] && ended[0] < third, "{events:#?}");

        let state = niobe_core::SessionState::replay(&events);
        assert!(state.fatal_error().is_none());
        let owed = &state.totals().unsettled["claude-opus-5"];
        assert_eq!(
            (owed.total().input, owed.total().output),
            (3, 40),
            "{events:#?}"
        );
    }

    /// A process killed outright writes no accounting, and the one that
    /// resumes after it may restore the accounting before it, `startTime` and
    /// all, so the killed process's reply is stamped after the start the
    /// next accounting names and that accounting does not hold it. In the
    /// shapes `resumed-open-transcript.jsonl` recorded: the first process
    /// accounts for 2 input, 3 output, 10,341 cache read and 9,370 cache
    /// write tokens of Sonnet, $0.0395822; the second replies with 2, 3,
    /// 12,071 and 11,518 and is killed; the third restores the first's totals
    /// and replies with 2, 3, 12,071 and 12,221, and its accounting holds the
    /// first's and its own — 4, 6, 22,412 and 21,591, $0.0895822 with $0.05
    /// of its own. The second reply's tokens are counted from its message,
    /// owed for, and the session is 6, 9, 34,483 and 33,109 tokens, at least
    /// $0.0895822.
    #[test]
    fn a_reply_the_next_accounting_does_not_hold_is_counted_from_its_message_and_owed_for() {
        let reply = |id: &str, stamp: &str, [input, output, read, write]: [u64; 4]| {
            format!(
                r#"{{"type":"assistant","timestamp":"{stamp}","message":{{"id":"{id}","role":"assistant","model":"claude-sonnet-5-5","content":[{{"type":"text","text":"said"}}],"usage":{{"input_tokens":{input},"output_tokens":{output},"cache_read_input_tokens":{read},"cache_creation_input_tokens":{write}}}}}}}"#
            )
        };
        let accounting = |[input, output, read, write]: [u64; 4], usd: f64| {
            format!(
                r#"{{"type":"cost-state","startTime":1791023440453,"totalCostUSD":{usd},"modelUsage":{{"claude-sonnet-5-5":{{"inputTokens":{input},"outputTokens":{output},"cacheReadInputTokens":{read},"cacheCreationInputTokens":{write},"costUSD":{usd}}}}}}}"#
            )
        };
        let stamped = |stamp: &str, record: String| {
            record.replacen('{', &format!(r#"{{"timestamp":"{stamp}","#), 1)
        };
        let events = imported(&[
            &stamped("2026-10-03T10:30:43.502Z", prompt("one")),
            &reply("msg_a", "2026-10-03T10:30:44.000Z", [2, 3, 10_341, 9_370]),
            &accounting([2, 3, 10_341, 9_370], 0.039_582_2),
            &stamped("2026-10-03T10:30:48.676Z", prompt("two")),
            &reply("msg_b", "2026-10-03T10:30:49.000Z", [2, 3, 12_071, 11_518]),
            &stamped("2026-10-03T10:30:51.857Z", prompt("three")),
            &reply("msg_c", "2026-10-03T10:30:52.000Z", [2, 3, 12_071, 12_221]),
            &accounting([4, 6, 22_412, 21_591], 0.089_582_2),
        ]);

        let state = niobe_core::SessionState::replay(&events);
        let totals = state.totals();
        assert_eq!(
            (
                totals.input,
                totals.output,
                totals.cache_read,
                totals.cache_write
            ),
            (6, 9, 34_483, 33_109),
            "{events:#?}"
        );
        assert!(
            (totals.reported_cost_usd - 0.089_582_2).abs() < 1e-9,
            "{}",
            totals.reported_cost_usd
        );
        assert!(!totals.cost_fully_reported(), "{events:#?}");
        let owed = totals.unsettled["claude-sonnet-5-5"].total();
        assert_eq!(
            (owed.input, owed.output, owed.cache_read, owed.cache_write),
            (2, 3, 12_071, 11_518),
            "{events:#?}"
        );
    }

    /// Where the accounting after a run of replies does hold them, none is
    /// counted again from its message, and the session reads whole: the
    /// second process of `resumed-open-transcript.jsonl` left on its own and
    /// wrote 4, 6, 22,412 and 20,888 tokens, $0.0881024.
    #[test]
    fn replies_the_next_accounting_holds_are_counted_once_and_the_session_reads_whole() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/resumed-open-transcript.jsonl");
        let recorded = std::fs::read_to_string(&path).expect("the recording reads");
        let closed: Vec<&str> = recorded.lines().take(6).collect();

        let events = imported(&closed);

        let totals = niobe_core::SessionState::replay(&events).totals().clone();
        assert_eq!(
            (
                totals.input,
                totals.output,
                totals.cache_read,
                totals.cache_write
            ),
            (4, 6, 22_412, 20_888),
            "{events:#?}"
        );
        assert!(totals.cost_fully_reported(), "{events:#?}");
        assert!(!events.contains(&Event::ProcessEnded), "{events:#?}");
    }

    /// A process that resumed the session without carrying the last
    /// accounting over counts on from its own start, which its accounting
    /// records in place of the earlier one's. Measured on the machine this
    /// was written on, 1 November 2026: of the 178 accountings that followed
    /// another in the same file, the 177 that carried its `startTime` each
    /// held at least its totals, and the one that named a start of its own
    /// held its process's spend alone — 59,335 output tokens of Opus, where
    /// the accounting before it had recorded 381,652. Measured from the
    /// earlier totals, that process's spend is lost, and so is as much of the
    /// next one's as the earlier process spent.
    #[test]
    fn an_accounting_that_did_not_carry_the_one_before_is_counted_from_nothing() {
        let at = |stamp: &str, record: String| {
            record.replacen('{', &format!(r#"{{"timestamp":"{stamp}","#), 1)
        };
        let accounting = |start: u64, input: u64, output: u64, usd: f64| {
            format!(
                r#"{{"type":"cost-state","startTime":{start},"totalCostUSD":{usd},"modelUsage":{{"claude-opus-5":{{"inputTokens":{input},"outputTokens":{output},"costUSD":{usd}}}}}}}"#
            )
        };
        // The second process's own spend, below the first's and above it.
        for (input, output, usd) in [(3, 4, 0.004), (30, 40, 0.03)] {
            let events = imported(&[
                &at("2026-09-30T05:00:00.000Z", prompt("first")),
                &at(
                    "2026-09-30T05:00:01.000Z",
                    response("msg_1", "claude-opus-5", 2, 10),
                ),
                &accounting(1_790_744_390_000, 2, 10, 0.01),
                &at("2026-09-30T09:00:30.000Z", prompt("second")),
                &at(
                    "2026-09-30T09:00:31.000Z",
                    response("msg_2", "claude-opus-5", input, output),
                ),
                &accounting(1_790_758_820_000, input, output, usd),
                &at("2026-09-30T10:00:00.000Z", prompt("third")),
                &at(
                    "2026-09-30T10:00:01.000Z",
                    response("msg_3", "claude-opus-5", 5, 7),
                ),
                &accounting(1_790_758_820_000, input + 5, output + 7, usd + 0.002),
            ]);

            let counted = events
                .iter()
                .filter_map(|event| match event {
                    Event::Usage(usage) => Some((usage.input, usage.output)),
                    _ => None,
                })
                .fold((0, 0), |(i, o), (input, output)| (i + input, o + output));
            assert_eq!(counted, (2 + input + 5, 10 + output + 7), "{events:#?}");
            let totals = niobe_core::SessionState::replay(&events).totals().clone();
            assert!(
                (totals.reported_cost_usd - (0.01 + usd + 0.002)).abs() < 1e-9,
                "{}",
                totals.reported_cost_usd
            );
            assert!(totals.cost_fully_reported(), "{events:#?}");
        }
    }

    /// An accounting that names no start still says it carried nothing over
    /// where it holds less than the one before, which a running total carried
    /// over never does: the rule the live stream, which carries no start,
    /// reads a resumed process's bills by, so both read the same accountings
    /// as the same spend.
    #[test]
    fn an_accounting_below_the_one_before_is_counted_from_nothing_where_no_start_is_named() {
        let at = |stamp: &str, record: String| {
            record.replacen('{', &format!(r#"{{"timestamp":"{stamp}","#), 1)
        };
        let accounting = |input: u64, output: u64, usd: f64| {
            format!(
                r#"{{"type":"cost-state","totalCostUSD":{usd},"modelUsage":{{"claude-opus-5":{{"inputTokens":{input},"outputTokens":{output},"costUSD":{usd}}}}}}}"#
            )
        };
        let events = imported(&[
            &at("2026-09-30T05:00:00.000Z", prompt("first")),
            &at(
                "2026-09-30T05:00:01.000Z",
                response("msg_1", "claude-opus-5", 2, 10),
            ),
            &accounting(2, 10, 0.01),
            &at("2026-09-30T09:00:30.000Z", prompt("second")),
            &at(
                "2026-09-30T09:00:31.000Z",
                response("msg_2", "claude-opus-5", 3, 4),
            ),
            &accounting(3, 4, 0.004),
            &at("2026-09-30T10:00:00.000Z", prompt("third")),
            &at(
                "2026-09-30T10:00:01.000Z",
                response("msg_3", "claude-opus-5", 5, 7),
            ),
            &accounting(8, 11, 0.006),
        ]);

        let counted = events
            .iter()
            .filter_map(|event| match event {
                Event::Usage(usage) => Some((usage.input, usage.output)),
                _ => None,
            })
            .fold((0, 0), |(i, o), (input, output)| (i + input, o + output));
        assert_eq!(counted, (2 + 3 + 5, 10 + 4 + 7), "{events:#?}");
        let totals = niobe_core::SessionState::replay(&events).totals().clone();
        assert!(
            (totals.reported_cost_usd - 0.016).abs() < 1e-9,
            "{}",
            totals.reported_cost_usd
        );
        assert!(totals.cost_fully_reported(), "{events:#?}");
    }

    #[test]
    fn a_response_written_over_several_records_is_counted_once_by_its_last() {
        let record = |at: &str, output: u64, block: &str| {
            format!(
                r#"{{"type":"assistant","timestamp":"{at}","message":{{"id":"msg_1","model":"claude-opus-5","content":[{block}],"usage":{{"input_tokens":2,"output_tokens":{output}}}}}}}"#
            )
        };
        let thinking = r#"{"type":"thinking","thinking":"…","signature":"s"}"#;
        let text = r#"{"type":"text","text":"Done."}"#;

        let events = with_agent(
            &[
                &record("2026-09-19T11:14:40.000Z", 3, thinking),
                &record("2026-09-19T11:14:41.000Z", 40, text),
            ],
            &[],
        );
        assert_eq!(output_counts(&events), [("claude-opus-5".to_owned(), 40)]);
    }

    #[test]
    fn an_agents_record_stamped_before_its_spawn_waits_for_the_spawn() {
        let spawn = r#"{"type":"assistant","timestamp":"2026-09-19T11:14:44.000Z","message":{"id":"msg_1","model":"claude-opus-5","content":[{"type":"tool_use","id":"toolu_a","name":"Agent","input":{"subagent_type":"quick-lookup","description":"Look","prompt":"Look."}}]}}"#;
        let early = r#"{"type":"assistant","timestamp":"2026-09-19T11:14:43.000Z","message":{"id":"msg_a","model":"claude-haiku-4-5","content":[{"type":"tool_use","id":"toolu_r","name":"Read","input":{"file_path":"/repo/a.py"}}],"usage":{"input_tokens":1,"output_tokens":5}}}"#;

        let events = with_agent(&[spawn], &[early]);
        let order: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::AgentSpawn { .. } => Some("spawn"),
                Event::AgentProgress { .. } => Some("model"),
                Event::ToolCallStart { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(order, ["spawn", "toolu_a", "model", "toolu_r"]);
        assert_eq!(
            output_counts(&events),
            [("claude-haiku-4-5".to_owned(), 5)],
            "the agent's tokens are under its own model, and the spawn's record had none"
        );
    }

    #[test]
    fn tag_parsing_handles_malformed_and_multibyte_utf8_safely() {
        assert_eq!(
            tag("<status>completed</status>", "status"),
            Some("completed")
        );
        assert_eq!(
            tag("before <status>   running   </status> after", "status"),
            Some("running")
        );
        assert_eq!(tag("no close tag <status>running", "status"), None);
        assert_eq!(tag("<status></status>", "status"), Some(""));
        assert_eq!(tag("🦀<status>🎉</status>🔥", "status"), Some("🎉"));
        assert_eq!(tag("<status>", "status"), None);
    }

    /// A forked agent's file, in the shape all sixteen forks on the machine
    /// this was written on had, 25 October 2026: it opens with a copy of the
    /// session's record of the call that spawned it, then the result of that
    /// call beside the fork's directive, and only then the fork's own work.
    #[test]
    fn a_forks_copy_of_the_call_that_spawned_it_is_the_sessions_and_not_the_forks() {
        let spawn = r#"{"type":"assistant","timestamp":"2026-09-19T11:14:44.000Z","message":{"id":"msg_1","model":"claude-opus-5","content":[{"type":"tool_use","id":"toolu_a","name":"Agent","input":{"subagent_type":"fork","description":"Look","prompt":"Look."}}],"usage":{"input_tokens":2,"output_tokens":50}}}"#;
        let launched = r#"{"type":"user","timestamp":"2026-09-19T11:14:45.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_a","content":[{"type":"text","text":"Async agent launched successfully."}]}]},"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a1"}}"#;
        let fork = r#"{"type":"fork-context-ref","agentId":"a1","parentSessionId":"s","parentLastUuid":"u0","contextLength":3}"#;
        let started = r#"{"type":"user","isSidechain":true,"timestamp":"2026-09-19T11:14:46.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_a","content":[{"type":"text","text":"Fork started — processing in background"}]},{"type":"text","text":"Your directive: Look."}]}}"#;
        let own = r#"{"type":"assistant","isSidechain":true,"timestamp":"2026-09-19T11:14:47.000Z","message":{"id":"msg_a","model":"claude-opus-5","content":[{"type":"tool_use","id":"toolu_r","name":"Read","input":{"file_path":"/repo/a.py"}}],"usage":{"input_tokens":1,"output_tokens":5}}}"#;

        let events = with_agent(&[spawn, launched], &[fork, spawn, started, own]);

        let story: Vec<String> = events
            .iter()
            .filter_map(|event| match event {
                Event::AgentSpawn { id, parent, .. } => Some(format!("spawn {id:?} {parent:?}")),
                Event::AgentExit { id, .. } => Some(format!("exit {id:?}")),
                Event::ToolCallStart { id, agent, .. } => Some(format!("start {id:?} {agent:?}")),
                Event::ToolCallEnd { id, .. } => Some(format!("end {id:?}")),
                Event::Error { message, .. } => Some(format!("error {message}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            story,
            [
                r#"spawn AgentId("toolu_a") None"#,
                r#"start ToolCallId("toolu_a") None"#,
                r#"end ToolCallId("toolu_a")"#,
                r#"start ToolCallId("toolu_r") Some(AgentId("toolu_a"))"#,
            ],
            "{events:?}"
        );
        assert_eq!(
            output_counts(&events),
            [
                ("claude-opus-5".to_owned(), 50),
                ("claude-opus-5".to_owned(), 5)
            ]
        );
    }

    #[test]
    fn an_agent_whose_spawn_the_session_never_records_is_left_out() {
        let early = r#"{"type":"assistant","timestamp":"2026-09-19T11:14:43.000Z","message":{"id":"msg_a","model":"claude-haiku-4-5","content":[{"type":"tool_use","id":"toolu_r","name":"Read","input":{}}],"usage":{"input_tokens":1,"output_tokens":5}}}"#;
        let said = r#"{"type":"user","timestamp":"2026-09-19T11:14:40.000Z","message":{"content":"hello"}}"#;

        let events = with_agent(&[said], &[early]);
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, Event::ToolCallStart { .. } | Event::Usage(_))),
            "{events:?}"
        );
    }

    #[test]
    fn records_holding_half_of_a_surrogate_pair_read_as_the_live_stream_reads_them() {
        // The CLI cuts a string by UTF-16 units and writes a half left alone
        // as an escape of its own, in its transcripts as on its stream.
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let session = dir.path().join("s.jsonl");
        let agents = dir.path().join("s").join(SUB_AGENTS);
        std::fs::create_dir_all(&agents).expect("the sub-agents' directory is made");
        std::fs::write(
            &session,
            [
                r#"{"type":"assistant","timestamp":"2026-10-25T10:00:00.000Z","message":{"model":"claude-opus-5","id":"m1","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}},{"type":"tool_use","id":"toolu_a","name":"Agent","input":{"subagent_type":"quick-lookup","prompt":"look"}}]}}"#,
                r#"{"type":"user","timestamp":"2026-10-25T10:00:01.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok \ud83d"}]}}"#,
                r#"{"type":"user","timestamp":"2026-10-25T10:00:09.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"Done."}]}}"#,
            ]
            .join("\n")
                + "\n",
        )
        .expect("the temporary directory is writable");
        std::fs::write(
            agents.join(format!("agent-a1{META}")),
            r#"{"toolUseId":"toolu_a"}"#,
        )
        .expect("the temporary directory is writable");
        std::fs::write(
            agents.join(format!("agent-a1.{EXTENSION}")),
            "{\"type\":\"assistant\",\"timestamp\":\"2026-10-25T10:00:05.000Z\",\"message\":{\"model\":\"claude-haiku-4-5\",\"id\":\"m2\",\"content\":[{\"type\":\"text\",\"text\":\"Found \\ude00 it.\"}]}}\n",
        )
        .expect("the temporary directory is writable");

        let timed = timed(&session, "max", dir.path()).expect("the transcript reads");
        let events: Vec<&Event> = timed.iter().map(|timed| &timed.event).collect();

        assert!(
            events.iter().any(|event| matches!(
                event,
                Event::ToolCallEnd { id, output, .. } if id.as_str() == "t1" && output == "ok \u{fffd}"
            )),
            "{events:?}"
        );
        assert!(
            timed.iter().any(|timed| matches!(
                &timed.event,
                Event::AssistantMessage { text, agent: Some(agent) }
                    if agent.as_str() == "toolu_a" && text == "Found \u{fffd} it."
            ) && timed.at.is_some()),
            "{events:?}"
        );
        let halves = events
            .iter()
            .filter(|event| matches!(event, Event::Error { message, fatal: false } if message.contains("half of a character")))
            .count();
        assert_eq!(halves, 2, "{events:?}");
        assert!(
            !events.iter().any(|event| matches!(event, Event::Error { message, .. } if message.contains("could not read"))),
            "{events:?}"
        );
    }

    #[test]
    fn records_nested_past_what_is_read_read_as_the_live_stream_reads_them() {
        // An MCP tool's free-form arguments and structured result, nested
        // past the 127 levels serde_json reads, in the records holding them.
        let deep = format!("{}{}", "[".repeat(130), "]".repeat(130));
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let session = dir.path().join("s.jsonl");
        std::fs::write(
            &session,
            [
                format!(
                    r#"{{"type":"assistant","timestamp":"2026-10-25T10:00:00.000Z","message":{{"model":"claude-opus-5","id":"m1","content":[{{"type":"tool_use","id":"t1","name":"mcp__x__y","input":{{"a":{deep}}}}}],"usage":{{"input_tokens":3,"output_tokens":5}}}}}}"#
                ),
                format!(
                    r#"{{"type":"user","timestamp":"2026-10-25T10:00:01.000Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t1","content":"ok"}}]}},"toolUseResult":{deep}}}"#
                ),
            ]
            .join("\n")
                + "\n",
        )
        .expect("the temporary directory is writable");

        let events = events(&session, "max", dir.path()).expect("the transcript reads");

        assert!(
            events.iter().any(
                |event| matches!(event, Event::ToolCallStart { id, .. } if id.as_str() == "t1")
            ),
            "{events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::ToolCallEnd { id, .. } if id.as_str() == "t1")),
            "{events:?}"
        );
        let cut = events
            .iter()
            .filter(|event| matches!(event, Event::Error { message, fatal: false } if message.contains("nested deeper")))
            .count();
        assert_eq!(cut, 2, "{events:?}");
    }

    /// A `worktree-state` record as the 2.1.333 CLI appends it, for `session`,
    /// with `state` as its `worktreeSession`.
    fn worktree_state(session: &str, state: &str) -> String {
        format!(r#"{{"type":"worktree-state","worktreeSession":{state},"sessionId":"{session}"}}"#)
    }

    #[test]
    fn the_worktree_a_resumed_session_is_taken_back_into_is_its_last_worktree_state() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("s-1.jsonl");
        let entered = worktree_state(
            "s-1",
            r#"{"originalCwd":"/repo","worktreePath":"/repo/.claude/worktrees/fresh","worktreeName":"fresh"}"#,
        );
        let read = |lines: &[&str]| {
            std::fs::write(&path, lines.join("\n")).expect("the transcript is written");
            worktree(&path, "s-1").expect("the transcript reads")
        };

        assert_eq!(read(&[&prompt("fix it")]), None, "none recorded");
        assert_eq!(
            read(&[&prompt("fix it"), &entered, &prompt("go on")]).as_deref(),
            Some("/repo/.claude/worktrees/fresh")
        );
        let left = worktree_state("s-1", "null");
        assert_eq!(read(&[&entered, &left]), None, "left again");
        let elsewhere = worktree_state("s-2", "null");
        assert_eq!(
            read(&[&entered, &elsewhere]).as_deref(),
            Some("/repo/.claude/worktrees/fresh"),
            "another session's record is not this one's"
        );
        let cut = &left[..left.len() - 3];
        assert_eq!(
            read(&[&entered, cut]).as_deref(),
            Some("/repo/.claude/worktrees/fresh"),
            "a record cut off writing is passed over, as the CLI passes it over"
        );
        let nameless = worktree_state("s-1", r#"{"worktreeName":"fresh"}"#);
        assert_eq!(
            read(&[&nameless]).as_deref(),
            Some(r#"{"worktreeName":"fresh"}"#),
            "a record naming no path is still a worktree, said as written"
        );
        assert!(
            worktree(&dir.path().join("gone.jsonl"), "s-1").is_err(),
            "a transcript that is not there is not one with no worktree"
        );
    }

    /// Bytes that are not UTF-8 on a line of their own, or in a string of a
    /// `worktree-state` record, keep neither that record nor those after it
    /// from being read; the lines end in a carriage return too, as a file
    /// written on Windows does.
    #[test]
    fn a_line_that_is_not_utf8_leaves_the_worktree_records_readable() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("s-1.jsonl");
        let entered = worktree_state(
            "s-1",
            r#"{"worktreePath":"/repo/.claude/worktrees/fresh","worktreeName":"fr\xffesh"}"#,
        );
        let mut bytes = b"\xff\xfe not a record\r\n".to_vec();
        bytes.extend_from_slice(&entered.replace("\\xff", "").into_bytes());
        bytes.extend_from_slice(b"\r\n{\"type\":\"user\",\"text\":\"caf\xe9\"}\r\n");
        std::fs::write(&path, &bytes).expect("the transcript is written");

        assert_eq!(
            worktree(&path, "s-1")
                .expect("the transcript reads")
                .as_deref(),
            Some("/repo/.claude/worktrees/fresh")
        );

        let mut invalid_inside = entered.replace("\\xff", "").into_bytes();
        let at = invalid_inside
            .windows(2)
            .rposition(|pair| pair == b"fr")
            .expect("the name is in the record, after the path");
        invalid_inside.insert(at + 2, 0xff);
        std::fs::write(&path, &invalid_inside).expect("the transcript is written");
        assert_eq!(
            worktree(&path, "s-1")
                .expect("the transcript reads")
                .as_deref(),
            Some("/repo/.claude/worktrees/fresh"),
            "a byte that is not UTF-8 is read as U+FFFD, as a whole transcript is"
        );
    }
}
