// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Driving the `claude` binary as a subprocess.
//!
//! The CLI is spawned once per session and kept alive with its standard input
//! open for as long as the session lasts. That is not an optimisation: given
//! `--input-format stream-json` the CLI waits about three seconds for a first
//! line and then goes on without one, so a session that closed stdin between
//! turns would get one turn and a dead subprocess.
//!
//! What goes to the CLI is written by a thread of its own, from a queue:
//! a CLI busy elsewhere does not read its standard input, and a line longer
//! than the pipe holds — a pasted log — would otherwise stop the thread that
//! draws the screen until the CLI came back to it. A write that is still
//! waiting after [`STALLED`] is said to be, and one that fails is reported,
//! both as events like anything else the session has to say.
//!
//! Two threads read the child, because a pipe that nobody drains fills up and
//! stops the writer: one turns standard output into events, one keeps whatever
//! the CLI writes to standard error so that a failure can be reported with the
//! CLI's own words rather than with an exit status. Both read bytes, not text:
//! a line that is not UTF-8 is read with the bytes replaced, because a reader
//! that stopped on one would lose the rest of the session and could leave the
//! CLI blocked on a pipe nobody drains. For the same reason a line past
//! [`LINE_LIMIT`] is passed over, with a notice, rather than held whole.
//!
//! The CLI leads a process group of its own, and what it starts with no
//! group of its own — an MCP server, a process an older release ran a tool
//! call in — is in it. That is what a closing session ends once the CLI has
//! gone, rather than the CLI alone: something it started holds the pipes it
//! inherited, so the readers would never see them close, and nobody would
//! be left to see it end. Each shell command and hook the CLI runs is
//! started in a session of its own, outside that group, and only the CLI
//! ends those, on its way out; so a CLI that does not leave when its input
//! ends is sent SIGTERM, the way out it takes mid-turn, and killed only
//! once [`TEARDOWN`] has passed. What the binary must end when the session
//! is not there to is named to it: see [`Session::process_group`].
//!
//! A CLI that something outside stops with a signal while no turn is running
//! loses no conversation: that is in its own transcript. Where the caller
//! asked for it with [`Options::carry_on`], that stop is a notice, and
//! [`Session::next`] says what to start a CLI with to take the conversation
//! up again. What it does lose is any sub-agent it was running in the
//! background, which runs inside its process and ends with it; each is
//! reported as cancelled ahead of the notice. A command it ran in the
//! background is said to have stopped with it where it left on the signal,
//! which ends those, and to be perhaps still running where the signal
//! killed it outright. A stop while a turn runs takes the turn with it, and
//! still ends the session.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use niobe_core::Answered;
use niobe_core::base64;
use niobe_core::event::{
    AgentId, AgentOutcome, Billing, Event, Mode, PermissionDecision, ToolCallId,
};
use niobe_core::image::Image;

use crate::group::Keeper;
use crate::sources::{self, SettingSources};
use crate::spilled;
use crate::tap::Tap;
use crate::translate::{ModelAnswer, Spent, Translator};
use niobe_core::event::quoted_command;

/// The binary this bridge drives, as looked up on `PATH`.
pub const BINARY: &str = "claude";

/// How long a closing session waits for the CLI to leave on its own once its
/// standard input is closed, before it is asked to leave with SIGTERM.
///
/// The CLI has a session of its own to write out. Long enough for that on a
/// loaded machine, short enough that quitting the shell stays instant. A CLI
/// with work under way does not leave on its closed input at all: see
/// [`TEARDOWN`].
const GOODBYE: Duration = Duration::from_millis(500);

/// How long a CLI still there after [`GOODBYE`] is given to leave once it is
/// sent SIGTERM, before it is killed.
///
/// The CLI starts each shell command and hook in a session of its own,
/// outside its group, so nothing that ends the group ends those; the CLI
/// ends them itself on its way out, and SIGTERM is the way out it takes
/// with work under way, which the end of its input does not end: `claude`
/// 2.1.333, its input closed, finished the turn it was on, command and all,
/// and between turns stayed for as long as a command it had put in the
/// background ran, then answered that command's end in a turn of its own —
/// a request to the model — and only then left; sent SIGTERM half a second
/// after its input closed, it ended the background command and left with
/// 143 within a second. A SIGKILL leaves every command it was running to run on unseen. Given a
/// command running, `claude` 2.1.333 was gone 400 ms after the signal on an
/// idle Mac, its command killed; the bound is a few times that, for a loaded
/// one, and is waited on only by a closing session, which the binary closes
/// after the shell has handed the terminal back.
const TEARDOWN: Duration = Duration::from_secs(2);

/// The longest dropping a [`Session`] whose CLI has not left waits on it:
/// [`GOODBYE`] for the CLI to leave on its closed input, [`TEARDOWN`] for it
/// to leave on SIGTERM, [`crate::group::LEFTOVERS`] for what is left of its
/// group and [`LET_GO`] for the threads that read it. What must close a
/// session inside a deadline of its own counts this in.
pub const CLOSING: Duration = GOODBYE
    .saturating_add(TEARDOWN)
    .saturating_add(crate::group::LEFTOVERS)
    .saturating_add(LET_GO);

/// How much of what the CLI writes to standard error is kept: the end of it,
/// since a CLI that fails says why last.
///
/// Everything it wrote reaches the screen and the store as one error, so the
/// bound is what keeps a CLI that floods the pipe from burying its exit
/// status under megabytes nobody reads, and from leaving the screen a message
/// too large to lay out on every frame.
const SAID: usize = 8 * 1024;

/// How long a closing session waits for its reader threads once the CLI's
/// group has gone, before it leaves them.
///
/// Only something that left the group — a daemon that started a session of
/// its own — can still hold a pipe by then. A thread left reading it ends
/// with the process, and a quit is not held up for as long as that runs.
const LET_GO: Duration = Duration::from_millis(100);

/// How long a line can wait on the CLI to read it before the session says so.
///
/// The CLI reads its standard input while a turn runs, so a line that has not
/// gone in by then is waiting on a CLI that has stopped reading, not on one
/// that is busy; saying so sooner would fire on a slow machine.
const STALLED: Duration = Duration::from_secs(5);

/// The longest line of the CLI's standard output read, in bytes.
///
/// A line is one message, and the largest the CLI writes carry an image or a
/// file's contents: a few megabytes. Anything a CLI writes past this without a
/// line break is passed over a buffer at a time rather than held, so a CLI
/// that never ends a line cannot fill memory with one.
const LINE_LIMIT: u64 = 64 * 1024 * 1024;

/// The most of one prompt, in bytes, that the CLI is asked to make a title
/// from.
///
/// The CLI hands the description to its small model whole, so without a cut
/// a long paste is billed a second time for a title of a few words: a
/// 45,656-character first prompt cost 21,897 input tokens for the title alone
/// on Claude Code 2.1.292. A prompt's opening says what it asks as well as
/// the rest would.
const TITLE_PROMPT: usize = 256;

/// How many of the newest prompts the CLI is asked to make a title from,
/// beside the session's first, which says what the session set out to do.
/// The prompts between are left out, so a title costs the same however long
/// the session runs.
const TITLE_NEWEST: usize = 3;

/// What a title's description opens with. The CLI makes no title it keeps
/// from a description that opens with a slash, as a prompt that is a command
/// does (Claude Code 2.1.322, measured on 11 November 2026), and words that
/// say what the lines are let its model read them as a session's.
const TITLE_LEAD: &str = "The prompts the operator sent in this session, oldest first:";

/// What the CLI is told when a call is refused with no words of its own.
///
/// The CLI hands it to the model as the refused call's result, where it is
/// otherwise indistinguishable from a tool that broke, so it names who
/// refused — in the operator's own voice, as every other word Niobe sends on
/// their behalf is, so that the agent is not taught to speak of them.
const REFUSED: &str = "I denied this call in Niobe.";

/// What the CLI is waiting on an answer to: the tool call it asked about, and
/// the id the answer is addressed to, with the arguments to approve.
///
/// Written by the thread that reads the CLI and read by whoever answers, so
/// it is shared: the reader records a prompt before it hands out the event
/// that announces it, which is what stops an answer arriving for a request
/// this side cannot yet address.
type Waiting = Arc<Mutex<BTreeMap<String, (String, serde_json::Value)>>>;

/// Calls refused here that the thread reading the CLI has not been told about
/// yet.
///
/// The refusal comes back from the CLI as an ordinary tool result with an
/// error on it, so the translator has to be told before that result arrives or
/// it reads the call as a tool that broke. Written before the answer goes out
/// and drained before every line, which is what puts it there first.
type Refusals = Arc<Mutex<Vec<ToolCallId>>>;

/// The `request_id`s of model changes asked for that the thread reading the
/// CLI has not been told about yet.
///
/// The CLI's answer names only the request it answers, so the translator has
/// to be told which requests were for a model before the answer arrives, or a
/// refused change reads as any other refusal and the shell goes on showing the
/// model it never moved to. Written before the request goes out and drained
/// before every line, as [`Refusals`] is.
type ModelRequests = Arc<Mutex<Vec<(String, String)>>>;

/// The `request_id`s of mode changes asked for, each with its mode, that the
/// thread reading the CLI has not been told about yet, for the reason
/// [`ModelRequests`] has: a refused change would otherwise go on showing the
/// mode the CLI never moved to.
type ModeRequests = Arc<Mutex<Vec<(String, Mode)>>>;

/// The `request_id`s of title requests the thread reading the CLI has not
/// been told about yet, for the reason [`ModelRequests`] has: the answer names
/// only the request it answers.
type TitleRequests = Arc<Mutex<Vec<String>>>;

/// The side questions the thread reading the CLI has not been told about
/// yet, by `request_id`, each with its question, for the reason
/// [`ModelRequests`] has.
type AsideRequests = Arc<Mutex<Vec<(String, String)>>>;

/// The requests about MCP servers the thread reading the CLI has not been told
/// about yet, for the reason [`ModelRequests`] has.
type McpRequests = Arc<Mutex<Vec<McpRequest>>>;

/// The `request_id`s of the requests asked once the CLI has answered
/// `initialize` that the thread reading the CLI has not been told about yet,
/// with what each asks, for the reason [`ModelRequests`] has: a refusal of
/// one would otherwise read as the refusal of a change.
type UsageRequests = Arc<Mutex<Vec<(String, Opening)>>>;

/// What a request asked once the CLI has answered `initialize` is about.
#[derive(Debug, Clone, Copy)]
enum Opening {
    /// Where the plan's usage windows stand (`get_usage`).
    Usage,
    /// Which settings are in force, the model among them (`get_settings`).
    Settings,
    /// What the context holds, which before any turn is what every request
    /// of a fresh conversation carries (`get_context_usage`).
    Context,
}

/// The rewinds the thread reading the CLI has not been told about yet, for
/// the reason [`ModelRequests`] has.
type RewindRequests = Arc<Mutex<Vec<RewindRequest>>>;

/// The control requests the CLI's answers called for, which the thread
/// reading it leaves for the next drain to queue. The reader does not queue
/// them itself: a sender it held would keep the CLI's standard input open
/// after the session closed it, which is how the CLI is asked to leave.
type FollowUps = Arc<Mutex<Vec<String>>>;

/// A rewind asked for: its dry run's `request_id`, the one the request that
/// puts the files back is to be asked as, and the prompt they go back to
/// before.
#[derive(Debug)]
struct RewindRequest {
    dry: String,
    real: String,
    sent: Sent,
}

/// A request about the MCP servers, as the thread reading the CLI is told of
/// it.
#[derive(Debug)]
enum McpRequest {
    /// `mcp_status`, by its `request_id`.
    Status(String),
    /// `mcp_reconnect`, by its `request_id`, and the server it names.
    Reconnect { request_id: String, server: String },
}

/// The CLI's answers to model changes that the session has not yet seen,
/// oldest first. Written by the thread reading the CLI before it hands on the
/// events of the same line, and taken on every drain.
type ModelAnswers = Arc<Mutex<Vec<ModelAnswer>>>;

/// A model change asked for and not yet answered.
#[derive(Debug)]
struct ModelChange {
    request_id: String,
    /// The model a CLI started again would have run on without the change.
    before: Option<String>,
}

/// The line being written to the CLI's standard input, what it is, and when
/// the writing started; nothing while the writer is waiting for a line.
///
/// Written by the thread that writes and read by the drain, which is how a
/// write the CLI is not reading becomes something the operator is told.
type Writing = Arc<Mutex<Option<(Instant, &'static str)>>>;

/// One line for the CLI's standard input, and what it is, for a report that
/// it could not be sent.
#[derive(Debug)]
struct Line {
    text: String,
    what: &'static str,
}

/// How the CLI spells a mode, on the command line and over the control
/// channel.
///
/// The CLI takes `acceptEdits`, `auto`, `bypassPermissions`, `default`,
/// `dontAsk` and `plan`, and refuses anything else with an error naming the
/// list. Niobe models three of them and sends nothing outside this function,
/// so a mode the shell offers is always one the CLI can read; whether it
/// takes it is the CLI's answer (see [`Session::set_mode`]).
fn spelt(mode: Mode) -> &'static str {
    match mode {
        Mode::Plan => "plan",
        Mode::Ask => "default",
        Mode::Auto => "auto",
    }
}

/// What a session is spawned with.
#[derive(Debug, Clone)]
pub struct Options {
    /// The binary to run. The plain name is looked up on `PATH`.
    pub binary: PathBuf,
    /// The directory the CLI runs in, which is the repository it works on.
    pub cwd: PathBuf,
    /// Variables set for the child, on top of the ones Niobe was started with.
    /// Passed through exactly as the profile wrote them.
    pub env: BTreeMap<String, String>,
    /// Arguments appended after the ones this bridge passes, so that a profile
    /// can reach a flag Niobe does not model. A `--model` among them is left
    /// out where [`Options::model`] names one, an `--effort` where
    /// [`Options::effort`] holds one, and a `--permission-mode` where
    /// [`Options::mode_known`] says [`Options::mode`] is the session's own:
    /// those are the session's, which the profile's would undo.
    pub args: Vec<String>,
    /// The profile the session runs under, for [`Event::SessionMeta`].
    pub profile: String,
    /// How the profile says the session is billed. `None` leaves it to what
    /// the CLI's stream shows.
    pub billing: Option<Billing>,
    /// The model to ask for. `None` leaves the choice to the CLI.
    pub model: Option<String>,
    /// How hard the model works on a turn. `None` leaves the choice to the
    /// profile's own `--effort`, and past it to the CLI.
    pub effort: Option<Effort>,
    /// How tool calls are gated.
    pub mode: Mode,
    /// Whether [`Options::mode`] is the session's own — the mode the
    /// conversation was last in, or one the operator chose — which the CLI
    /// is started in over a profile's own `--permission-mode`.
    ///
    /// Off where [`Options::mode`] is only what a session starts in when
    /// nothing says otherwise, which a profile's flag does; and where the CLI
    /// last said it gates calls in a mode Niobe has no word for —
    /// `acceptEdits`, `dontAsk` — or nothing recorded a mode. A profile's own
    /// `--permission-mode` is how Niobe's CLI comes to be in such a mode, so
    /// a conversation carried on then keeps the profile's flag rather than
    /// being moved to [`Options::mode`], which the CLI was not in.
    pub mode_known: bool,
    /// The most the CLI may spend on this session, in USD. `None` leaves it
    /// unlimited. The CLI checks it between turns, so a session can finish
    /// above the figure by the cost of the turn that crossed it.
    pub budget_usd: Option<f64>,
    /// A session of the CLI's own to continue, rather than starting a new one.
    pub resume: Option<String>,
    /// What the CLI had recorded the resumed session as spending, which its
    /// first turn reports on top of; see [`Spent`]. Empty for a new session.
    pub spent: Spent,
    /// The models whose reported cost a CLI this session ran before found
    /// short by an amount nobody knows, which a CLI started again carries on
    /// reading as short. Empty for a session's first CLI.
    pub short: BTreeSet<String>,
    /// Settings to run under, as the JSON document `--settings` takes or the
    /// path of a file holding one.
    pub settings: Option<String>,
    /// Whether the CLI loads the settings the repository it runs in holds for
    /// it — `.claude/settings.json`, `.claude/settings.local.json` and
    /// `.mcp.json` — as it does by default.
    ///
    /// Off starts it on the sources the profile's own `--setting-sources`
    /// names less `project` and `local`, in place of that flag — `user` where
    /// it names none, since the CLI loads all three then, and none where it
    /// names only those two, so that a profile keeping the user's settings out
    /// still does: see [`Options::setting_sources`]. The CLI then runs none of
    /// the repository's hooks, MCP servers or helpers and sets none of its
    /// environment, and loads none of its `CLAUDE.md`, skills, agents,
    /// commands or permission rules either, while what
    /// [`Options::settings`] hands it still applies; and its scheduler,
    /// which reads the repository's scheduled tasks whatever its setting
    /// sources, is off whatever [`Options::scheduled_tasks`] says. A
    /// `-p` session such as this one runs a repository's hooks and servers
    /// without the trust question the interactive CLI asks first, so the
    /// caller turns this off until someone has agreed to them.
    pub project_settings: bool,
    /// Whether permission prompts are asked over the stdio control channel.
    ///
    /// Off unless something is answering them: with it on, the CLI stops and
    /// waits for an answer to every gated call, and a session with nothing to
    /// answer waits for ever.
    pub ask_over_stdio: bool,
    /// Whether the caller starts the CLI again, from [`Session::next`], when
    /// something stops it with a signal between turns.
    ///
    /// The conversation is not lost then: it is in the CLI's own transcript,
    /// and `--resume` takes it up. A sub-agent the CLI was running in the
    /// background is, and is reported cancelled. With this on, such a stop is
    /// reported as a notice that the next prompt starts the CLI again; with
    /// it off it ends the session, since nothing would.
    pub carry_on: bool,
    /// Whether the CLI is asked to title the session after each prompt that
    /// says something, so the title follows what the session is about.
    ///
    /// The CLI makes the title with its small model, on the operator's
    /// account, and bills it into the session's running totals: 899 input
    /// tokens and 10 output for a short prompt, measured on Claude Code
    /// 2.1.292 with haiku, each time it is asked. Only the opening of the
    /// session's first prompt and of its newest few is sent, so a long session
    /// or a long paste adds a few hundred input tokens to that at most. It
    /// keeps the first title in its own transcript too, and starts no other
    /// session to make one. Off unless asked for.
    pub ask_title: bool,
    /// The prompts of the conversation its title is made from, oldest first:
    /// its first and its newest few, each on one line and cut as
    /// [`TITLE_PROMPT`] says. Kept by the session as it sends them, and
    /// emptied when the conversation is started over with `/clear`, so a CLI
    /// started again on the conversation titles it from them all and from
    /// nothing before the clear.
    pub titled_from: Vec<String>,
    /// Whether the CLI is asked, in `initialize`, to guess the operator's next
    /// prompt once each turn ends, which it sends as `prompt_suggestion`.
    ///
    /// The CLI makes the guess with a request of its own on the session's
    /// model, from the conversation's cache, and bills it into the session's
    /// running totals, where the next turn's `result` reports it: 506 input,
    /// 33,638 cache-read, 86 cache-write and 4 output tokens for one guess,
    /// measured on Claude Code 2.1.333 with Sonnet. The guess is owed for
    /// from the line that brings it, so the session's figure is a floor until
    /// that `result` settles it, and stays one where none does — the shell
    /// quit after the conversation's last turn, or a `/clear` started the
    /// totals over. On a metered account the cost so reads as a floor between
    /// a turn and the next one's bill. It makes none after a
    /// session's first turn, none while the cache is cold, in plan mode or
    /// near a rate limit, and none where the user's own settings turn
    /// `promptSuggestionEnabled` off. Off unless asked for: a session that
    /// draws no composer has no use for one.
    pub suggest_prompts: bool,
    /// Whether the CLI may run its scheduler — fire the tasks the
    /// repository keeps in `.claude/scheduled_tasks.json`, its `CronCreate`
    /// tool's and `/loop`'s — which the operator's own config alone turns on.
    ///
    /// Off, and while [`Options::project_settings`] is off whatever this
    /// says, the CLI is started with `CLAUDE_CODE_DISABLE_CRON=1`
    /// ([`Options::schedules`]).
    pub scheduled_tasks: bool,
    /// A directory to keep a copy of what crosses the CLI's pipes in, one
    /// file per process, where one is asked for; see [`crate::tap`]. The file
    /// holds the whole conversation, so the caller decides where it may go:
    /// this creates the directory and writes to it wherever it is.
    pub tap: Option<PathBuf>,
    /// The directory the CLI keeps this working directory's transcripts in,
    /// where the caller knows it. A check that found the goal the operator
    /// set met is recorded only there, so without it a goal met reads as
    /// still set; see [`crate::goal`]. So is what a turn the CLI starts on
    /// its own was started to tell the agent, so without it that turn's
    /// reply follows nothing; see [`crate::woken`].
    pub transcripts: Option<PathBuf>,
    /// The prompts sent to the conversation so far, oldest first, each by the
    /// id it was sent with, which is what a rewind names. Kept by the session
    /// as it sends them, so a CLI started again on the conversation can still
    /// be asked to go back before one.
    pub sent: Vec<Sent>,
    /// Words appended to the CLI's system prompt unless an MCP server that
    /// calls itself by a name has connected as the session starts: the
    /// request for something that server's own instructions ask for in its
    /// stead, which the agent would otherwise be asked for twice.
    pub appended_unless_connected: Option<UnlessConnected>,
}

/// Words appended to the CLI's system prompt unless the MCP server that
/// calls itself `server` has connected.
///
/// The CLI's `--append-system-prompt` is fixed before any server connects,
/// and its `init`, which lists them, comes with the first turn. So the
/// session asks the CLI with `mcp_status`, which it answers before anything
/// else, how its servers stand, while one whose command is `server` is still
/// connecting, for no longer than `within`; and only then asks the CLI what
/// it offers with `initialize`, which carries these words where the server
/// did not connect — still connecting at the deadline, failed, or never
/// configured. A turn queued meanwhile goes in after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlessConnected {
    /// What is appended.
    pub prompt: String,
    /// The name the server gives itself as it connects, its `serverInfo`'s,
    /// and the file name of its command, which is how one still connecting
    /// is known by: the name it is configured under is whatever the operator
    /// chose.
    pub server: String,
    /// The longest the session waits on the server to connect before it
    /// asks the CLI what it offers.
    pub within: Duration,
}

/// The body of the `initialize` request a session opens with: what the CLI
/// is asked to offer, which is its prompt suggestions where `options` wants
/// them ([`Options::suggest_prompts`]) and its defaults otherwise, and the
/// words `appended` to its system prompt, where there are any, which the CLI
/// lays after those of `--append-system-prompt`.
fn initialize_body(options: &Options, appended: Option<&str>) -> serde_json::Value {
    let mut body = serde_json::json!({ "subtype": "initialize" });
    if options.suggest_prompts {
        body["promptSuggestions"] = serde_json::Value::Bool(true);
    }
    if let Some(appended) = appended {
        body["appendSystemPrompt"] = serde_json::Value::from(appended);
    }
    body
}

/// Where the servers in the CLI's `answer` to `mcp_status` leave the server
/// that calls itself `server`: `Some(true)` connected, `Some(false)` not
/// there or not connecting any more, `None` still connecting — configured
/// with a command of that file name and pending.
fn connected_in(answer: &serde_json::Value, server: &str) -> Option<bool> {
    let servers = answer["response"]["response"]["mcpServers"].as_array()?;
    let status = |listed: &serde_json::Value| {
        listed["status"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_default()
    };
    if servers.iter().any(|listed| {
        status(listed) == "connected" && listed["serverInfo"]["name"].as_str() == Some(server)
    }) {
        return Some(true);
    }
    let connecting = servers.iter().any(|listed| {
        status(listed) == "pending"
            && listed["config"]["command"]
                .as_str()
                .and_then(|command| Path::new(command).file_name())
                .is_some_and(|name| name == server)
    });
    (!connecting).then_some(false)
}

/// The request whose answer the reader hands back as it reads it, and where
/// to: the `mcp_status` a session asks as it starts.
type Settling = Arc<Mutex<Option<(String, Sender<serde_json::Value>)>>>;

/// Hands `line` back where it answers the request `settling` waits on.
/// Read whole only where it names that request's id, so the rest of the
/// stream costs a substring search while one is waited on, and nothing
/// once none is.
fn hand_back_settling(settling: &Settling, line: &str) {
    let Ok(mut waiting) = settling.lock() else {
        return;
    };
    let Some((id, _)) = waiting.as_ref() else {
        return;
    };
    if !line.contains(id.as_str()) {
        return;
    }
    let Ok(read) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };
    if read["type"] == "control_response"
        && read["response"]["request_id"] == id.as_str()
        && let Some((_, hand)) = waiting.take()
    {
        let _ = hand.send(read);
    }
}

/// The effort a session starts the CLI at, over a profile's own `--effort`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effort {
    /// A level, as the CLI's `--effort` takes it.
    Level(String),
    /// The model's own default, which `/effort auto` puts the CLI back on.
    /// The CLI's `--effort` does not take `auto`, so the CLI is started with
    /// no `--effort` at all — not even the profile's.
    ModelDefault,
}

impl Effort {
    /// The value the CLI's `--effort` is given for this, where it is given
    /// one.
    fn flag(&self) -> Option<&str> {
        match self {
            Self::Level(level) => Some(level),
            Self::ModelDefault => None,
        }
    }
}

/// A prompt sent to the CLI: the id it was sent with and how it is named to
/// the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    /// The `uuid` the prompt's line carried, by which the CLI keeps the
    /// files as they were before it.
    pub id: String,
    /// The prompt's first line, cut to [`SENT_LABEL`] characters.
    pub label: String,
}

/// The most characters of a prompt a rewind names it by.
const SENT_LABEL: usize = 60;

/// What the CLI is started with so that it keeps the files as they were
/// before each prompt, as Claude Code does in a terminal: run as an SDK
/// process it does not unless told to. Its own
/// `CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING`, in a profile's `env`, still
/// turns it off.
const FILE_CHECKPOINTS: &str = "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING";

/// What the CLI is started with wherever it may not schedule
/// ([`Options::schedules`]), so that it starts no scheduler.
///
/// The 2.1.333 binary reads the tasks in the repository's
/// `.claude/scheduled_tasks.json` whatever `--setting-sources` says, watches
/// the file once its scheduler runs and reads it again on every change, and a
/// `-p` CLI with its input open, as this one runs, fires each as a turn
/// nobody typed — a task with no session of its own named in it among them —
/// running whatever the file says under the session's mode and on the
/// operator's account. This switch is read at each check of whether the
/// scheduler runs, so it keeps it from starting and stops it, and the CLI
/// does not offer the model its `CronCreate` tool while it is set. A settings
/// file the CLI loads can set it back through its `env`, which the CLI lays
/// over its environment as it starts: the user's own, managed settings, one
/// a profile hands it — a repository's profile among them once its config is
/// trusted — and the repository's own once they are trusted, but none of the
/// repository's while they are withheld.
pub const NO_SCHEDULER: &str = "CLAUDE_CODE_DISABLE_CRON";

/// What every CLI is started with so that the agent cannot move the session
/// into a worktree, or out of one.
///
/// The 2.1.333 binary's `EnterWorktree` checks a new worktree out under
/// `.claude/worktrees/` from the remote's default branch, not from the
/// working tree the operator agreed to, and makes it the directory the CLI
/// reads its project and local settings from; the next reload of them — a
/// change of the CLI's own feature flags or managed settings among the
/// triggers, which no `ConfigChange` hook is asked about — puts that
/// checkout's hooks, environment and permission rules in force unasked.
/// `ExitWorktree` moves that directory again, to the one the worktree
/// session recorded. The CLI adds every `--disallowedTools` it is given to
/// one list, so a profile's own denials stand beside these, and a tool
/// denied there is not offered to the model whatever the permission mode or
/// any rule allows. The `=` form takes this one value and no argument after
/// it. A sub-agent's own worktree, `isolation: "worktree"` on the call that
/// starts it, is an argument of a tool the session needs, which no denial
/// here can reach: the binary refuses that call with a hook of its own.
const NO_WORKTREES: &str = "--disallowedTools=EnterWorktree,ExitWorktree";

impl Options {
    /// A session in `cwd`, under `profile`, with everything else at its
    /// default.
    pub fn new(cwd: impl Into<PathBuf>, profile: impl Into<String>) -> Self {
        Self {
            binary: PathBuf::from(BINARY),
            cwd: cwd.into(),
            env: BTreeMap::new(),
            args: Vec::new(),
            profile: profile.into(),
            billing: None,
            model: None,
            effort: None,
            mode: Mode::Ask,
            mode_known: false,
            budget_usd: None,
            resume: None,
            spent: Spent::default(),
            short: BTreeSet::new(),
            settings: None,
            project_settings: true,
            ask_over_stdio: false,
            carry_on: false,
            ask_title: false,
            titled_from: Vec::new(),
            suggest_prompts: false,
            scheduled_tasks: false,
            tap: None,
            transcripts: None,
            sent: Vec::new(),
            appended_unless_connected: None,
        }
    }

    /// The file a session started with these options runs: [`found_on_path`]
    /// of its binary on the `PATH` the profile sets for it, or else this
    /// process's. `None` where there is none, or no `PATH` to look on.
    pub fn found_binary(&self) -> Option<PathBuf> {
        found_on_path(&self.binary, &self.path()?)
    }

    /// The `PATH` a session started with these options looks its programs
    /// up on, before its empty and relative entries are taken out
    /// ([`hand_path`]): the profile's, or else this process's.
    fn path(&self) -> Option<OsString> {
        match self.env.get("PATH") {
            Some(path) => Some(OsString::from(path)),
            None => std::env::var_os("PATH"),
        }
    }

    /// The arguments the CLI is run with, in order.
    ///
    /// `--verbose` is not a preference: without it the CLI collapses a
    /// stream-json session down to its `result`, and everything this bridge
    /// reads — the messages, the tool calls, the per-message usage — is gone.
    /// `--include-partial-messages` is load-bearing for the same reason: the
    /// only token counts that reconcile with the turn are on its stream
    /// events.
    pub fn argv(&self) -> Vec<String> {
        let mut argv = vec![
            "-p".to_owned(),
            "--input-format".to_owned(),
            "stream-json".to_owned(),
            "--output-format".to_owned(),
            "stream-json".to_owned(),
            "--verbose".to_owned(),
            "--include-partial-messages".to_owned(),
            "--permission-mode".to_owned(),
            spelt(self.mode).to_owned(),
        ];
        if let Some(budget) = self.budget_usd {
            argv.push("--max-budget-usd".to_owned());
            argv.push(budget.to_string());
        }
        if self.ask_over_stdio {
            argv.push("--permission-prompt-tool".to_owned());
            argv.push("stdio".to_owned());
        }
        for (flag, value) in [
            ("--model", self.model.as_deref()),
            ("--effort", self.effort.as_ref().and_then(Effort::flag)),
            ("--resume", self.resume.as_deref()),
            ("--settings", self.settings.as_deref()),
        ] {
            if let Some(value) = value {
                argv.push(flag.to_owned());
                argv.push(value.to_owned());
            }
        }
        if !self.project_settings {
            argv.push(self.setting_sources().flag());
        }
        argv.push(NO_WORKTREES.to_owned());
        argv.extend(self.own_args());
        argv
    }

    /// Whether the CLI started with these options may run its scheduler: only
    /// where the operator turned it on ([`Options::scheduled_tasks`]) and the
    /// repository's settings are trusted ([`Options::project_settings`]).
    /// Decided once, as the CLI starts: the CLI rereads the schedule while it
    /// runs, and a task a pull brings in mid-session fires where this holds.
    pub fn schedules(&self) -> bool {
        self.scheduled_tasks && self.project_settings
    }

    /// Which settings sources the CLI started with these options loads: the
    /// profile's own, less the repository's where [`Options::project_settings`]
    /// is off. The memory lookup is handed the same answer, so the files
    /// listed as the agent's memory are those this start gives it.
    pub fn setting_sources(&self) -> SettingSources {
        SettingSources::of(&self.args, self.project_settings)
    }

    /// The profile's arguments, less each flag this session already holds a
    /// value for that came from the conversation rather than the profile.
    ///
    /// The CLI takes the last of a flag given twice, so a profile's
    /// `--model`, `--effort` or `--permission-mode`, coming last, would
    /// otherwise undo what the operator chose: a model, an effort or a mode
    /// picked in the shell, or a mode a conversation carried on was left in —
    /// plan undone into a mode that edits without asking, after the CLI is
    /// started again on the conversation. An effort put back on the model's
    /// default leaves the profile's `--effort` out too, with none in its
    /// place. Where the session holds nothing of
    /// its own, or does not know the mode the conversation is in, the
    /// profile's flag is the one the CLI starts with. A profile's
    /// `--setting-sources` is left out where [`Options::project_settings`] is
    /// off, since naming `project` or `local` there would load the very
    /// settings nobody agreed to: [`Options::argv`] puts what it names less
    /// those two in its place.
    fn own_args(&self) -> Vec<String> {
        let mut overridden = Vec::new();
        if !self.project_settings {
            overridden.push(sources::FLAG);
        }
        if self.model.is_some() {
            overridden.push("--model");
        }
        if self.effort.is_some() {
            overridden.push("--effort");
        }
        if self.mode_known {
            overridden.push("--permission-mode");
        }
        without(&self.args, &overridden)
    }
}

/// `args` without each of `flags` — given as `--flag value` or as
/// `--flag=value` — and its value. Whatever follows a `--` is an operand and
/// kept as it is.
fn without(args: &[String], flags: &[&str]) -> Vec<String> {
    let mut kept = Vec::with_capacity(args.len());
    let mut at = args.iter();
    while let Some(arg) = at.next() {
        if arg == "--" {
            kept.push(arg.clone());
            kept.extend(at.by_ref().cloned());
            break;
        }
        let named = flags.iter().find(|flag| {
            arg == *flag
                || arg
                    .strip_prefix(**flag)
                    .is_some_and(|rest| rest.starts_with('='))
        });
        match named {
            Some(flag) if arg == *flag => {
                at.next();
            }
            Some(_) => {}
            None => kept.push(arg.clone()),
        }
    }
    kept
}

/// Why a session could not be started.
#[derive(Debug)]
pub enum SpawnError {
    /// There is no such executable file in a directory `PATH` names by an
    /// absolute path, the only entries it is looked for in.
    NotInstalled {
        /// The name that was looked up.
        binary: PathBuf,
    },
    /// The directory the session is to run in is not there — deleted, as a
    /// worktree removed under a terminal still in it is. Checked apart from
    /// the binary because the operating system reports both as the same
    /// "not found".
    NoDirectory {
        /// The directory the CLI was to run in.
        directory: PathBuf,
    },
    /// The directory the stream was to be copied into could not be written
    /// to. Reported before the CLI is started: a recording asked for and not
    /// taken is not noticed until it is needed.
    Tap {
        /// The directory.
        directory: PathBuf,
        /// What the operating system said.
        error: std::io::Error,
    },
    /// The binary is there and could not be started.
    Failed {
        /// The file that was found for the name looked up — which of several
        /// on `PATH` is what the operator has to know to fix it.
        binary: PathBuf,
        /// What the operating system said.
        error: std::io::Error,
    },
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInstalled { binary } => write!(
                f,
                "`{}` is not on PATH, whose empty and relative entries are passed \
                 over since the CLI starts in the repository. Niobe drives the official \
                 CLI rather than replacing it, so install it and sign in with `{} /login` first; \
                 `niobe profiles` shows which backend this profile runs.",
                binary.display(),
                binary.display(),
            ),
            Self::NoDirectory { directory } => write!(
                f,
                "the directory the session was to run in, {}, is not there; start niobe \
                 again from one that is",
                directory.display()
            ),
            Self::Tap { directory, error } => write!(
                f,
                "cannot keep the stream in {}: {error}",
                directory.display()
            ),
            Self::Failed { binary, error } => {
                write!(f, "cannot start `{}`: {error}", binary.display())
            }
        }
    }
}

impl std::error::Error for SpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotInstalled { .. } | Self::NoDirectory { .. } => None,
            Self::Tap { error, .. } | Self::Failed { error, .. } => Some(error),
        }
    }
}

/// The file the program `binary` names: itself where it has a directory in
/// it, and otherwise the first regular file of that name this process may
/// execute in a directory `path` names by an absolute path.
///
/// An empty or relative entry is passed over. Every program Niobe starts by
/// name — the CLI, its sign-in, `git`, `ps`, a copier — runs in the
/// repository, or from wherever niobe was started, where such an entry,
/// `bin` or the empty one `::` leaves, would find a program the clone
/// commits; so the file is found here and started by its path rather than
/// looked up again by the spawn. A file this process may not execute is
/// passed over as the shell's own lookup passes over it.
pub fn found_on_path(binary: &Path, path: &OsStr) -> Option<PathBuf> {
    if binary.components().count() > 1 {
        return Some(binary.to_path_buf());
    }
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(binary))
        .find(|candidate| runnable(candidate))
}

/// Whether `path` leads to a regular file this process may execute.
fn runnable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) && executable(path)
}

/// Whether this process may execute `path`, as the system decides for it —
/// by the owner's bits where it owns the file, the group's where it is in
/// the file's group, and the others' otherwise. Any execute bit at all is
/// not enough: `execvp` passes over a file it is refused, and so does the
/// lookup, rather than stop on one only another user may run.
#[cfg(unix)]
fn executable(path: &Path) -> bool {
    rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
}

#[cfg(not(unix))]
fn executable(_path: &Path) -> bool {
    true
}

/// `path`, a `PATH`, with only its absolute entries, in order; `None` where
/// it has none.
fn absolute_entries(path: &OsStr) -> Option<OsString> {
    let kept: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .collect();
    if kept.is_empty() {
        return None;
    }
    std::env::join_paths(kept).ok()
}

/// Hands `command` the `PATH` the program it starts looks others up on:
/// the absolute entries of `path`, or, where it has none or there is none,
/// no `PATH` at all, which leaves the system's own default, every entry of
/// it absolute.
///
/// What Niobe starts runs in the repository: the CLI's hooks and its tools'
/// commands, `git`'s helpers and a `!` command look programs up by name
/// there, where an empty or relative entry would find one the clone commits.
/// Set on the command, never on this process, whose environment is shared
/// with every thread.
pub fn hand_path(command: &mut Command, path: Option<&OsStr>) {
    match path.and_then(absolute_entries) {
        Some(kept) => command.env("PATH", kept),
        None => command.env_remove("PATH"),
    };
}

/// A running `claude` session.
///
/// Dropping it closes the session: standard input is closed so the CLI can
/// write its own transcript out, the process is sent SIGTERM if it has not
/// left by then, so that it ends the commands it started outside its group,
/// and killed if it has not left after that either; then what is left of
/// its group is ended.
/// A CLI that leaves on its own has what it started ended as it is found
/// gone, since that would otherwise hold its output open and its end unsaid.
/// Its group is asked after and signalled on a thread of the session's own,
/// never by a drain: see [`Keeper`].
#[derive(Debug)]
pub struct Session {
    child: Child,
    /// The queue the thread writing the CLI's standard input takes lines
    /// from. Dropping it closes standard input once what is queued has gone
    /// in, which is how the CLI is asked to leave.
    stdin: Option<Sender<Line>>,
    /// What the thread writing standard input could not send, as events.
    unsent: Receiver<Event>,
    writing: Writing,
    /// When the write that was last said to be stalled started, so a stall is
    /// said once rather than on every drain.
    said_stalled: Option<Instant>,
    events: Receiver<Vec<Event>>,
    waiting: Waiting,
    refusals: Refusals,
    model_requests: ModelRequests,
    mode_requests: ModeRequests,
    title_requests: TitleRequests,
    aside_requests: AsideRequests,
    mcp_requests: McpRequests,
    usage_requests: UsageRequests,
    rewind_requests: RewindRequests,
    follow_ups: FollowUps,
    /// Set by the thread reading the CLI where the MCP servers should be
    /// asked about again (see [`Translator::take_mcp_status_wanted`]), and
    /// acted on by the next drain: only this side writes to the CLI.
    mcp_status_wanted: Arc<AtomicBool>,
    /// The `mcp_status` the session waits on the answer to as it starts,
    /// handed back by the reader as it reads it.
    settling: Settling,
    /// Set by the thread reading the CLI once it has answered `initialize`,
    /// where the plan's windows should be asked about (see
    /// [`Translator::take_usage_wanted`]), and acted on by the next drain.
    usage_wanted: Arc<AtomicBool>,
    /// The models whose reported cost the thread reading the CLI found short
    /// by an amount nobody knows, which a CLI started again carries on
    /// reading as short ([`Options::short`]).
    short: Arc<Mutex<BTreeSet<String>>>,
    /// Set by the thread reading the CLI when it reports the conversation
    /// started over, which is a session with no title yet: it is titled from
    /// the prompts after it alone. See [`Session::title_after_a_clear`].
    cleared: Arc<AtomicBool>,
    /// Set by the thread reading the CLI to whether the last turn's end said
    /// another turn follows it, as [`Event::TurnFollows`] does, before that
    /// end goes out: see [`Session::turn_open`].
    turn_follows: Arc<AtomicBool>,
    /// How many turn ends the thread reading the CLI has read, counted
    /// before the line holding each goes out: see [`Session::turn_open`].
    ends_read: Arc<AtomicU64>,
    /// How many turn ends the drain has handed on.
    ends_heard: u64,
    /// How many turn ends the thread reading the CLI had read before the
    /// last turn's line was queued. A turn sent after the reader read an end
    /// cannot be part of the turn that end closed, nor counted in its queue;
    /// an end read after the line was queued may be the turn's own.
    sent_after_ends: u64,
    stderr: Arc<Mutex<Tail>>,
    /// The threads reading standard output and standard error, in that
    /// order, and the one writing standard input.
    threads: Vec<JoinHandle<()>>,
    /// How many requests this side has made, which is what the next one is
    /// addressed by. The CLI numbers its own requests, so Niobe's carry a
    /// prefix of their own: two requests answered by the same id would have
    /// each other's answers.
    control_requests: u64,
    /// Whether the child's exit has already been turned into an event, so that
    /// a session that has ended says so once rather than on every drain.
    reported: bool,
    /// Whether the process group the CLI led has been handed to [`Keeper`]
    /// to end, which is done once, as soon as the CLI has been reaped. Once
    /// the group is empty its id is free for any process to lead a group
    /// under, and a signal sent to it later — at the quit, hours on — could
    /// reach a stranger's group.
    group_ended: bool,
    /// What settles the CLI's process group once the CLI has been reaped, on
    /// a thread of its own, so that no drain asks after it or signals it.
    group: Keeper,
    /// When the CLI's standard output was first found closed. The process
    /// leaving closes it a moment before it can be reaped, so the end is not
    /// reported until one or the other — the process gone, or [`GOODBYE`]
    /// passed with it still there — and never by waiting on it.
    output_closed: Option<Instant>,
    /// When the CLI was first found to have left while its standard output
    /// was still open, which is what something it started that holds the
    /// pipe keeps it: EOF does not come while that runs, so the end is not
    /// waited for there.
    exited: Option<Instant>,
    /// When a CLI that stayed with its output closed was sent SIGTERM, so
    /// that it is killed only once [`TEARDOWN`] has passed since.
    asked_to_leave: Option<Instant>,
    /// How long a write waits before it is said to be stalled: [`STALLED`],
    /// but for tests that cannot wait that long.
    stalled_after: Duration,
    /// What a CLI started after this one would be started with: these options,
    /// kept to the conversation, the mode and the model in force now.
    next: Options,
    /// The model changes asked for that the CLI has not answered, oldest
    /// first, each with the model in force before it: what is in force again
    /// if the CLI refuses that change. Kept per request, since a second
    /// change can be asked for before the first is answered, and a refusal of
    /// the first then leaves the second standing.
    model_changes: Vec<ModelChange>,
    model_answers: ModelAnswers,
    /// Whether a turn was sent that the CLI has not ended, one the CLI
    /// starts straight after the last end, which that end said follows it —
    /// on a prompt queued or held behind it, or on background work that
    /// ended under it — or one it started of itself, which its agent at work
    /// says. A CLI stopped then took the turn with it, and the session is
    /// not carried on. An end handed on after a turn was sent leaves it open
    /// where the reader had already read that end when the turn went out:
    /// see [`Session::sent_after_ends`].
    turn_open: bool,
    /// Whether the CLI was stopped by a signal between turns, with
    /// [`Options::carry_on`]: the session goes on, in a CLI started again.
    stopped_between_turns: bool,
    /// How the CLI was stopped between turns, where the signal killed it
    /// outright rather than being one it left on: it ran no way out, so the
    /// commands it started outside its group were not ended by it.
    killed_outright: Option<String>,
    /// The sub-agents the CLI has spawned and not said have ended. A CLI
    /// stopped between turns takes those running in the background with it,
    /// since they run inside its process.
    running_agents: BTreeSet<AgentId>,
    /// The calls whose shell commands the CLI moved to the background and
    /// has not said have ended, each with the command it ran where its end
    /// said. Each runs in a session of its own, which the CLI ends as it
    /// leaves on a signal it handles; one killed outright leaves them
    /// running: see [`Session::killed_outright`].
    background_commands: BTreeMap<ToolCallId, Option<String>>,
    /// The last call to end that ran a shell command, and that command: the
    /// translator says a command moved to the background right after the
    /// end of the call that started it, which is the only event naming it.
    last_command: Option<(ToolCallId, String)>,
}

impl Session {
    /// Spawns the CLI and starts reading it.
    pub fn spawn(options: &Options) -> Result<Self, SpawnError> {
        if !options.cwd.is_dir() {
            return Err(SpawnError::NoDirectory {
                directory: options.cwd.clone(),
            });
        }
        let tap = match &options.tap {
            Some(directory) => {
                Some(
                    Tap::open(directory, &options.argv()).map_err(|error| SpawnError::Tap {
                        directory: directory.clone(),
                        error,
                    })?,
                )
            }
            None => None,
        };
        let Some(binary) = options.found_binary() else {
            return Err(SpawnError::NotInstalled {
                binary: options.binary.clone(),
            });
        };
        let mut command = Command::new(&binary);
        command
            .args(options.argv().iter().map(OsString::from))
            .current_dir(&options.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command.env(FILE_CHECKPOINTS, "1");
        for (name, value) in &options.env {
            command.env(name, value);
        }
        // After the profile's environment, which may set a `PATH` of its own:
        // the CLI is handed that one, or this process's, less its empty and
        // relative entries.
        hand_path(&mut command, options.path().as_deref());
        // Set after the profile's environment, so that no value of its own
        // turns the scheduler back on.
        if !options.schedules() {
            command.env(NO_SCHEDULER, "1");
        }

        let mut child = command.spawn().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                SpawnError::NotInstalled {
                    binary: options.binary.clone(),
                }
            } else {
                SpawnError::Failed {
                    binary: binary.clone(),
                    error,
                }
            }
        })?;

        // The pipes were all asked for above, so a missing one is this
        // function's own bug rather than a state a caller can reach; taking
        // them with `take` and matching keeps the promise that nothing in a
        // library unwraps.
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            return Err(SpawnError::Failed {
                binary: options.binary.clone(),
                error: std::io::Error::other("the child was started without its pipes"),
            });
        };

        let (sender, events) = mpsc::channel();
        let mut translator = Translator::new(options.profile.clone())
            .resuming(&options.spent)
            .already_short(options.short.clone())
            .in_dir(options.cwd.clone())
            .reading_spilled_with(spilled::read)
            .checking_files_with(file_exists)
            .started_in(options.mode);
        if let Some(transcripts) = &options.transcripts {
            let resumed = options
                .resume
                .as_ref()
                .and_then(|id| crate::goal::pursued(&transcripts.join(format!("{id}.jsonl"))));
            translator = translator
                .reading_goal_with(crate::goal::met, transcripts.clone())
                .reading_wakes_with(crate::tail::read, transcripts.clone())
                .pursuing_goal(resumed);
        }
        if let Some(billing) = options.billing {
            translator = translator.billed_as(billing);
            // Said before the CLI says anything: the CLI writes its `init`
            // with the first turn, and the Usage pane would read "billing not
            // known" until then, for an account the profile says how it is
            // billed.
            let _ = sender.send(vec![Event::Billing { billing }]);
        }
        let waiting: Waiting = Arc::new(Mutex::new(BTreeMap::new()));
        let asked = Arc::clone(&waiting);
        let refusals: Refusals = Arc::new(Mutex::new(Vec::new()));
        let refused = Arc::clone(&refusals);
        let model_requests: ModelRequests = Arc::new(Mutex::new(Vec::new()));
        let asked_for_model = Arc::clone(&model_requests);
        let model_answers: ModelAnswers = Arc::new(Mutex::new(Vec::new()));
        let answered_model = Arc::clone(&model_answers);
        let mode_requests: ModeRequests = Arc::new(Mutex::new(Vec::new()));
        let asked_for_mode = Arc::clone(&mode_requests);
        let title_requests: TitleRequests = Arc::new(Mutex::new(Vec::new()));
        let asked_for_title = Arc::clone(&title_requests);
        let aside_requests: AsideRequests = Arc::new(Mutex::new(Vec::new()));
        let asked_aside = Arc::clone(&aside_requests);
        let mcp_requests: McpRequests = Arc::new(Mutex::new(Vec::new()));
        let asked_about_mcp = Arc::clone(&mcp_requests);
        let usage_requests: UsageRequests = Arc::new(Mutex::new(Vec::new()));
        let asked_about_usage = Arc::clone(&usage_requests);
        let rewind_requests: RewindRequests = Arc::new(Mutex::new(Vec::new()));
        let asked_to_rewind = Arc::clone(&rewind_requests);
        let follow_ups: FollowUps = Arc::new(Mutex::new(Vec::new()));
        let called_for = Arc::clone(&follow_ups);
        let mcp_status_wanted = Arc::new(AtomicBool::new(false));
        let wants_mcp_status = Arc::clone(&mcp_status_wanted);
        let settling: Settling = Arc::new(Mutex::new(None));
        let settled = Arc::clone(&settling);
        let usage_wanted = Arc::new(AtomicBool::new(false));
        let wants_usage = Arc::clone(&usage_wanted);
        let short = Arc::new(Mutex::new(options.short.clone()));
        let short_seen = Arc::clone(&short);
        let cleared = Arc::new(AtomicBool::new(false));
        let was_cleared = Arc::clone(&cleared);
        let turn_follows = Arc::new(AtomicBool::new(false));
        let queued_behind = Arc::clone(&turn_follows);
        let ends_read = Arc::new(AtomicU64::new(0));
        let ended_turns = Arc::clone(&ends_read);
        let out_tap = tap.clone();
        let reader = std::thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            while let Some(output) = next_line(&mut stdout, out_tap.as_ref()) {
                let (line, decoded) = match output {
                    Output::Line { text, decoded } => (text, decoded),
                    Output::Overlong => {
                        if sender.send(vec![overlong()]).is_err() {
                            return;
                        }
                        continue;
                    }
                };
                if line.trim().is_empty() {
                    continue;
                }
                if !decoded && sender.send(vec![undecodable()]).is_err() {
                    return;
                }
                if let Ok(mut refused) = refused.lock() {
                    for id in refused.drain(..) {
                        translator.refused(&id);
                    }
                }
                if let Ok(mut asked) = asked_for_model.lock() {
                    for (request_id, model) in asked.drain(..) {
                        translator.asked_for_model(&request_id, &model);
                    }
                }
                if let Ok(mut asked) = asked_for_mode.lock() {
                    for (request_id, mode) in asked.drain(..) {
                        translator.asked_for_mode(&request_id, mode);
                    }
                }
                if let Ok(mut asked) = asked_for_title.lock() {
                    for request_id in asked.drain(..) {
                        translator.asked_for_title(&request_id);
                    }
                }
                if let Ok(mut asked) = asked_aside.lock() {
                    for (request_id, question) in asked.drain(..) {
                        translator.asked_aside(&request_id, &question);
                    }
                }
                if let Ok(mut asked) = asked_about_mcp.lock() {
                    for request in asked.drain(..) {
                        match request {
                            McpRequest::Status(request_id) => {
                                translator.asked_for_mcp_status(&request_id);
                            }
                            McpRequest::Reconnect { request_id, server } => {
                                translator.asked_to_reconnect(&request_id, &server);
                            }
                        }
                    }
                }
                if let Ok(mut asked) = asked_about_usage.lock() {
                    for (request_id, about) in asked.drain(..) {
                        match about {
                            Opening::Usage => translator.asked_for_usage(&request_id),
                            Opening::Settings => translator.asked_for_settings(&request_id),
                            Opening::Context => translator.asked_for_context(&request_id),
                        }
                    }
                }
                if let Ok(mut asked) = asked_to_rewind.lock() {
                    for request in asked.drain(..) {
                        translator.asked_to_rewind(
                            &request.dry,
                            &request.real,
                            &request.sent.id,
                            &request.sent.label,
                        );
                    }
                }
                hand_back_settling(&settled, &line);
                let events = translator.line(&line);
                if let Ok(mut short) = short_seen.lock()
                    && *short != *translator.short_models()
                {
                    short.clone_from(translator.short_models());
                }
                if let Ok(mut called) = called_for.lock() {
                    called.extend(translator.take_requests());
                }
                if translator.take_mcp_status_wanted() {
                    wants_mcp_status.store(true, Ordering::Relaxed);
                }
                if translator.take_usage_wanted() {
                    wants_usage.store(true, Ordering::Relaxed);
                }
                // Recorded before the events go out, never after: the shell
                // learns of a prompt by draining the events, and an answer to
                // one this side had not yet written down would be refused for
                // a request that is in fact waiting. A prompt the CLI withdrew
                // is let go of here too, so that no answer is written to a
                // request it cancelled and its end is not read as one that
                // left a question open.
                if let Ok(mut answered) = answered_model.lock() {
                    answered.extend(translator.take_model_answers());
                }
                if let Ok(mut waiting) = asked.lock() {
                    // Never in place of a prompt still waited on: the answer
                    // the operator gives the one on screen would reach this.
                    for ask in translator.take_asked() {
                        waiting
                            .entry(ask.id.as_str().to_owned())
                            .or_insert((ask.request_id, ask.input));
                    }
                    for id in translator.take_withdrawn() {
                        waiting.remove(id.as_str());
                    }
                }
                if events.iter().any(|event| matches!(event, Event::Cleared)) {
                    was_cleared.store(true, Ordering::Release);
                }
                // Before the end goes out, for the reason the prompts above
                // are: the drain that takes the end reads this beside it.
                if let Some(follows) = translator.take_turn_follows() {
                    queued_behind.store(follows, Ordering::Release);
                }
                let ends = events
                    .iter()
                    .filter(|event| matches!(event, Event::TurnEnded))
                    .count();
                if ends > 0 {
                    let ends = u64::try_from(ends).unwrap_or(u64::MAX);
                    add_saturating(&ended_turns, ends);
                }
                // A line's events go out together, so that no drain takes
                // the first of them without the rest: a call the CLI refused
                // by itself is a prompt and its refusal, and a drain that
                // took the prompt alone would answer it. The receiver gone is
                // the session dropped, with no one left to tell.
                if !events.is_empty() && sender.send(events).is_err() {
                    return;
                }
            }
            let left = translator.finish();
            if !left.is_empty() {
                // The receiver gone is the session dropped, as above.
                let _ = sender.send(left);
            }
        });

        let kept = Arc::new(Mutex::new(Tail::default()));
        let tail = Arc::clone(&kept);
        let errors = std::thread::spawn(move || read_tail(stderr, &tail));

        let (lines, queued) = mpsc::channel();
        let (failures, unsent) = mpsc::channel();
        let writing: Writing = Arc::new(Mutex::new(None));
        let progress = Arc::clone(&writing);
        let writer = std::thread::spawn(move || {
            write_lines(stdin, &queued, &progress, &failures, tap.as_ref())
        });
        let leader = child.id();

        let mut session = Self {
            child,
            stdin: Some(lines),
            unsent,
            writing,
            said_stalled: None,
            events,
            waiting,
            refusals,
            model_requests,
            mode_requests,
            title_requests,
            aside_requests,
            mcp_requests,
            usage_requests,
            rewind_requests,
            follow_ups,
            mcp_status_wanted,
            settling,
            usage_wanted,
            short,
            cleared,
            turn_follows,
            ends_read,
            ends_heard: 0,
            sent_after_ends: 0,
            stderr: kept,
            threads: vec![reader, errors, writer],
            control_requests: 0,
            reported: false,
            group_ended: false,
            group: Keeper::start(leader),
            output_closed: None,
            exited: None,
            asked_to_leave: None,
            stalled_after: STALLED,
            next: Options {
                spent: Spent::default(),
                ..options.clone()
            },
            model_changes: Vec::new(),
            model_answers,
            turn_open: false,
            running_agents: BTreeSet::new(),
            background_commands: BTreeMap::new(),
            last_command: None,
            stopped_between_turns: false,
            killed_outright: None,
        };
        // The writer has only just been started, so the queue cannot be
        // closed yet; a CLI that has already left is reported by the next
        // drain, in its own words.
        let appended = session.appended_as_it_starts();
        let _ = session.initialize(appended.as_deref());
        Ok(session)
    }

    /// Asks the CLI what it offers, which it answers with its slash commands
    /// among other things.
    ///
    /// The answer is the only place the CLI lists its commands as the session
    /// starts: `commands_changed` is sent only when the list changes after
    /// that, and a session whose list never changes is never sent one. The
    /// CLI takes the request once, before anything else, so it goes out here.
    fn initialize(&mut self, appended: Option<&str>) -> std::io::Result<()> {
        let id = self.next_request_id();
        let body = initialize_body(&self.next, appended);
        self.ask(&control_request(&id, body))
    }

    /// The words [`Options::appended_unless_connected`] names, unless the
    /// server it names has connected by the time the CLI says so, asked of
    /// the CLI with `mcp_status` every tenth of a second while that server is
    /// still connecting, for no longer than it allows.
    fn appended_as_it_starts(&mut self) -> Option<String> {
        let unless = self.next.appended_unless_connected.clone()?;
        let started = Instant::now();
        loop {
            let left = unless.within.saturating_sub(started.elapsed());
            match self.servers_now(left) {
                Some(answer) => match connected_in(&answer, &unless.server) {
                    Some(true) => return None,
                    Some(false) => return Some(unless.prompt),
                    None => std::thread::sleep(Duration::from_millis(100).min(left)),
                },
                None => return Some(unless.prompt),
            }
            if started.elapsed() >= unless.within {
                return Some(unless.prompt);
            }
        }
    }

    /// The CLI's answer to an `mcp_status` asked now, within `within`, or
    /// `None` where it gave none by then or could not be asked.
    fn servers_now(&mut self, within: Duration) -> Option<serde_json::Value> {
        let id = self.next_request_id();
        let (hand, answer) = mpsc::channel();
        if let Ok(mut settling) = self.settling.lock() {
            *settling = Some((id.clone(), hand));
        }
        if let Ok(mut asked) = self.mcp_requests.lock() {
            asked.push(McpRequest::Status(id.clone()));
        }
        self.ask(&control_request(
            &id,
            serde_json::json!({ "subtype": "mcp_status" }),
        ))
        .ok()?;
        let answered = answer.recv_timeout(within).ok();
        if let Ok(mut settling) = self.settling.lock() {
            *settling = None;
        }
        answered
    }

    /// Sends one turn, with the images the operator attached to it.
    ///
    /// The CLI reads turns as JSON lines on its standard input for as long as
    /// the session lasts, so this queues one line and nothing else: it never
    /// waits on the CLI, and the reply — or word that the turn could not be
    /// sent — arrives through [`Session::drain`].
    pub fn send(&mut self, prompt: &str, images: &[Image]) -> std::io::Result<()> {
        let id = prompt_id();
        // Counted before the line goes out, never after: the CLI can read
        // it, answer and end the turn, and the reader count that end, before
        // this thread runs again. Counted then, the turn's own end would read
        // as one written before the prompt reached the CLI, and leave the
        // turn running after it.
        let ends_before = self.ends_read.load(Ordering::Acquire);
        self.queue(turn_line(prompt, images, &id).to_string(), "turn")?;
        #[cfg(test)]
        tests::turn_queued();
        self.next.sent.push(Sent {
            id,
            label: label_of(prompt),
        });
        // The CLI sets the effort for its own process only, so one started
        // again on the conversation is started at the effort chosen here.
        if let Some(effort) = effort_set_by(prompt) {
            self.next.effort = Some(effort);
        }
        self.turn_open = true;
        self.sent_after_ends = ends_before;
        // The turn went in. A title that could not follow it is no reason to
        // say it did not, and a closed input is reported by the next drain.
        let _ = self.ask_for_title(prompt);
        Ok(())
    }

    /// Asks the CLI to title the session from the prompts sent so far, now
    /// that `prompt` has been, where [`Options::ask_title`] says to and
    /// `prompt` says something.
    ///
    /// Asked after the turn has gone in, so the turn is not held behind it.
    /// The first title of a conversation is asked with `persist`, so the CLI
    /// keeps it in its own transcript; the later ones without, since the CLI
    /// answers a request with `persist` with the title it already kept. A
    /// conversation started over with `/clear` is a session of its own, and
    /// is titled from the prompts after the clear alone.
    fn ask_for_title(&mut self, prompt: &str) -> std::io::Result<()> {
        self.title_after_a_clear();
        if !self.next.ask_title {
            return Ok(());
        }
        let Some(line) = title_line(prompt) else {
            return Ok(());
        };
        let first = self.next.titled_from.is_empty();
        remember_for_title(&mut self.next.titled_from, line);
        let id = self.next_request_id();
        if let Ok(mut asked) = self.title_requests.lock() {
            asked.push(id.clone());
        }
        self.ask(&control_request(
            &id,
            serde_json::json!({
                "subtype": "generate_session_title",
                "description": title_description(&self.next.titled_from),
                "persist": first,
            }),
        ))
    }

    /// Forgets the prompts the title is made from where the reader has heard
    /// the conversation start over since the last look, so that the one after
    /// the clear — in this CLI, or in one started again on it — is titled from
    /// its own prompts alone, its first title kept by the CLI. Looked at as a
    /// prompt is sent, since the reader can hear the clear before a drain hands
    /// it on, and as the drain does, since no prompt may follow before the CLI
    /// is started again.
    fn title_after_a_clear(&mut self) {
        if self.cleared.swap(false, Ordering::AcqRel) {
            self.next.titled_from.clear();
        }
    }

    /// Answers a permission prompt the CLI is waiting on.
    ///
    /// The CLI stops the turn on a gated call and goes on the moment an answer
    /// for its `request_id` arrives, so this queues one line and nothing
    /// else. An answer for a call the CLI is not waiting on is refused
    /// rather than written: the protocol would ignore it, and a session that
    /// silently dropped a decision would look as though the call had been
    /// allowed.
    ///
    /// An approval carries the arguments back as they came, in `updatedInput`.
    /// Claude Code 2.1.278 was recorded taking an approval without that field
    /// as well, so it is not what makes the call go ahead; it is sent because
    /// the field is where the protocol puts the arguments that were approved,
    /// and Niobe approves a call without ever rewriting one, so what goes back
    /// is what was shown.
    ///
    /// `message` is what the refusal tells the model, sent whole: whoever
    /// refused wrote it, and says in it who they are, so nothing is put in
    /// front of it here. It goes out with a refusal, which is the one place
    /// the protocol carries words back to the model about a call it asked to
    /// make; an approval has nowhere to put it.
    ///
    /// `answers` is what the operator answered the questions an
    /// `AskUserQuestion` call put to them. The CLI hands the agent what it
    /// finds under `answers` in the approved arguments — question by
    /// question, its text to the answer — and an approval without them as
    /// questions nobody answered, so they go back there, beside the questions
    /// as they came.
    pub fn answer(
        &mut self,
        id: &ToolCallId,
        decision: PermissionDecision,
        message: Option<&str>,
        answers: &[Answered],
    ) -> std::io::Result<()> {
        let asked = self
            .waiting
            .lock()
            .ok()
            .and_then(|mut waiting| waiting.remove(id.as_str()));
        let Some((request_id, input)) = asked else {
            return Err(std::io::Error::other(format!(
                "the `claude` session is not waiting on a decision about tool call `{id}`"
            )));
        };

        // Before the answer goes out, never after: the refusal comes back as
        // an ordinary tool result with an error on it, and the thread reading
        // the CLI has to know which it is before it reads that result.
        if !decision.allowed()
            && let Ok(mut refusals) = self.refusals.lock()
        {
            refusals.push(id.clone());
        }

        self.queue(
            control_response(&request_id, &input, decision, message, answers).to_string(),
            "answer",
        )
    }

    /// Asks the CLI to gate tool calls a different way, from now on.
    ///
    /// The CLI applies it to the turn after the request, and answers on the
    /// control channel, so nothing here waits for the answer. [`spelt`] maps
    /// the three modes Niobe models onto spellings the CLI takes, but the CLI
    /// can still refuse one — `auto` where the plan, the model or fast mode
    /// rules it out — and a refusal comes back as a `control_response` the
    /// reading thread turns into a visible entry and the mode the CLI is
    /// still in.
    pub fn set_mode(&mut self, mode: Mode) -> std::io::Result<()> {
        let id = self.next_request_id();
        if let Ok(mut asked) = self.mode_requests.lock() {
            asked.push((id.clone(), mode));
        }
        self.ask(&control_request(
            &id,
            serde_json::json!({ "subtype": "set_permission_mode", "mode": spelt(mode) }),
        ))?;
        self.next.mode = mode;
        self.next.mode_known = true;
        Ok(())
    }

    /// Asks the CLI to answer with a different model from its next turn.
    ///
    /// The conversation is kept: this is the running session being told to
    /// change, not a new one, so nothing of what has been said is lost. The
    /// CLI resolves the name — an alias such as `haiku`, or a full model id —
    /// and announces what it ended up on with the next message it starts. A
    /// name it will not take comes back as a refusal, which the reading
    /// thread turns into a visible entry and [`Event::ModelRefused`].
    pub fn set_model(&mut self, model: &str) -> std::io::Result<()> {
        let id = self.next_request_id();
        if let Ok(mut asked) = self.model_requests.lock() {
            asked.push((id.clone(), model.to_owned()));
        }
        self.ask(&control_request(
            &id,
            serde_json::json!({ "subtype": "set_model", "model": model }),
        ))?;
        let before = self.next.model.replace(model.to_owned());
        self.model_changes.push(ModelChange {
            request_id: id,
            before,
        });
        Ok(())
    }

    /// Asks the CLI to stop the turn it is running.
    ///
    /// The session and its conversation are kept, as they are when Esc stops
    /// a turn in the CLI's own interface. Recorded from 2.1.285 in
    /// `tests/fixtures/interrupted.jsonl`: the CLI answers the request, cuts
    /// off the call running or the reply being written, and closes the turn
    /// with a `result` whose `terminal_reason` says it was aborted.
    ///
    /// Asked with `cancel_queued`, so the prompts the operator sent while
    /// the turn ran and the CLI has not taken in yet are cancelled with it:
    /// without it the CLI starts the oldest as a turn of its own the moment
    /// the stopped one ends, and the agent goes on working after the stop.
    /// Claude Code 2.1.333 advertises it as `interrupt_cancel_queued_v1` and
    /// was recorded cancelling each before answering; a release that does
    /// not read it stops the turn as it did before it existed.
    pub fn interrupt(&mut self) -> std::io::Result<()> {
        let id = self.next_request_id();
        self.ask(&control_request(
            &id,
            serde_json::json!({ "subtype": "interrupt", "cancel_queued": true }),
        ))
    }

    /// Asks the CLI how its MCP servers stand: why one failed, where each is
    /// configured, how each is reached and its tools, none of which `init`
    /// says.
    ///
    /// Asked whenever an `init` lists a server standing otherwise than the
    /// CLI last said, and after a reconnect: the CLI answers from what it
    /// holds, at no cost and with no turn, which Claude Code 2.1.292 was
    /// recorded doing in `tests/fixtures/mcp-status.jsonl`.
    fn ask_mcp_status(&mut self) -> std::io::Result<()> {
        let id = self.next_request_id();
        if let Ok(mut asked) = self.mcp_requests.lock() {
            asked.push(McpRequest::Status(id.clone()));
        }
        self.ask(&control_request(
            &id,
            serde_json::json!({ "subtype": "mcp_status" }),
        ))
    }

    /// Asks the CLI where the plan's usage windows stand, so a session shows
    /// them before its first turn reports them.
    ///
    /// The CLI reads them from the claude.ai usage endpoint with its own
    /// sign-in, which is the one place they come from when no turn has run;
    /// `skip_behaviors` spares it the scan of a week of local transcripts that
    /// the rest of its answer would cost, which nothing here reads. An account
    /// with no plan limits is answered with none, and a CLI that does not take
    /// the request refuses it; neither is said, since the pane then waits for
    /// a turn's report as it did before.
    fn ask_usage(&mut self) -> std::io::Result<()> {
        self.ask_opening(
            Opening::Usage,
            serde_json::json!({ "subtype": "get_usage", "skip_behaviors": true }),
        )
    }

    /// Asks the CLI which settings are in force, so the session names the
    /// model it starts on before a turn's `init` does.
    ///
    /// The CLI answers with every settings source and what they came to,
    /// whose `model` is the release the settings' alias resolves to — the
    /// one place it is said before a turn. A CLI that does not take the
    /// request refuses it, which is not said: the model is then named by the
    /// first turn, as it was before.
    fn ask_settings(&mut self) -> std::io::Result<()> {
        self.ask_opening(
            Opening::Settings,
            serde_json::json!({ "subtype": "get_settings" }),
        )
    }

    /// Asks the CLI what its context holds, so the session shows what every
    /// request of a fresh conversation carries before any turn.
    ///
    /// Asked once the CLI has answered `initialize`, before any prompt, so
    /// what it counts is the setup alone: the system prompt Niobe's words are
    /// appended to, the tools, the MCP servers' tools and instructions, the
    /// agents, the memory files and the skills. Claude Code 2.1.358 answers
    /// it with no turn, counting with the provider's token counter, which
    /// asks the API and bills nothing, or estimating where that fails. A CLI
    /// that does not take the request refuses it, which is not said: the
    /// pane says it does not know.
    fn ask_context(&mut self) -> std::io::Result<()> {
        self.ask_opening(
            Opening::Context,
            serde_json::json!({ "subtype": "get_context_usage", "detail": "summary" }),
        )
    }

    /// Sends `request`, asked once the CLI has answered `initialize`, having
    /// told the reading thread what its answer is about.
    fn ask_opening(&mut self, about: Opening, request: serde_json::Value) -> std::io::Result<()> {
        let id = self.next_request_id();
        if let Ok(mut asked) = self.usage_requests.lock() {
            asked.push((id.clone(), about));
        }
        self.ask(&control_request(&id, request))
    }

    /// Asks the CLI to connect to the MCP server `server` again.
    ///
    /// Nothing is written to any configuration: the CLI drops the connection
    /// it has, or the failure it is holding, and connects as it did at the
    /// start. Recorded from Claude Code 2.1.292: a server that connects is
    /// answered with a bare success, and one that cannot with the reason, as
    /// a refusal — which the reading thread says with the server's name.
    /// Either way the servers are asked about again, so the list shows how
    /// each now stands.
    pub fn reconnect_mcp(&mut self, server: &str) -> std::io::Result<()> {
        let id = self.next_request_id();
        if let Ok(mut asked) = self.mcp_requests.lock() {
            asked.push(McpRequest::Reconnect {
                request_id: id.clone(),
                server: server.to_owned(),
            });
        }
        self.ask(&control_request(
            &id,
            serde_json::json!({ "subtype": "mcp_reconnect", "serverName": server }),
        ))
    }

    /// Puts `question` to the CLI as a side question (`side_question`): its
    /// model answers it from the conversation as it stands, with no tool,
    /// while a turn runs or not, and neither the question nor the answer
    /// becomes part of the conversation. `history` is the side questions
    /// asked before it and their answers, oldest first, which it may follow
    /// on from.
    ///
    /// Returns once the request is queued; the answer arrives through
    /// [`Self::drain`] as [`Event::SideAnswered`].
    pub fn side_question(
        &mut self,
        question: &str,
        history: &[(String, String)],
    ) -> std::io::Result<()> {
        let id = self.next_request_id();
        if let Ok(mut asked) = self.aside_requests.lock() {
            asked.push((id.clone(), question.to_owned()));
        }
        let history: Vec<serde_json::Value> = history
            .iter()
            .map(|(question, response)| serde_json::json!({ "question": question, "response": response }))
            .collect();
        self.ask(&control_request(
            &id,
            serde_json::json!({
                "subtype": "side_question",
                "question": question,
                "history": history,
            }),
        ))
    }

    /// Asks the CLI to put the files back as they were before the `prompt`th
    /// prompt sent to the conversation, counted from the first at zero,
    /// keeping everything said since.
    ///
    /// Asked as a dry run first, which says which files would go back; the
    /// request that puts them back follows its answer, and what went back
    /// arrives through [`Self::drain`] as a notice. Refused for a prompt this
    /// conversation was not sent.
    pub fn rewind(&mut self, prompt: usize) -> std::io::Result<()> {
        let Some(sent) = self.next.sent.get(prompt).cloned() else {
            return Err(std::io::Error::other(format!(
                "no prompt {} was sent to this conversation, so there is nothing to go back before",
                prompt.saturating_add(1)
            )));
        };
        let dry = self.next_request_id();
        let real = self.next_request_id();
        if let Ok(mut asked) = self.rewind_requests.lock() {
            asked.push(RewindRequest {
                dry: dry.clone(),
                real,
                sent: sent.clone(),
            });
        }
        self.ask(&crate::translate::rewind_request(&dry, &sent.id, true))
    }

    /// Queues one control request for the CLI's standard input.
    fn ask(&mut self, request: &serde_json::Value) -> std::io::Result<()> {
        self.queue(request.to_string(), "request")
    }

    /// Hands one line to the thread writing the CLI's standard input.
    ///
    /// Refused only where nothing can be written any more: the session has
    /// ended, or a write has already failed and the writer has gone, which
    /// the drain reports.
    fn queue(&mut self, text: String, what: &'static str) -> std::io::Result<()> {
        let closed =
            || std::io::Error::other("the session has ended; its standard input is closed");
        let Some(stdin) = self.stdin.as_ref() else {
            return Err(closed());
        };
        stdin.send(Line { text, what }).map_err(|_| closed())
    }

    /// The id the next request this side makes is addressed by.
    fn next_request_id(&mut self) -> String {
        self.control_requests = self.control_requests.saturating_add(1);
        format!("niobe-{}", self.control_requests)
    }

    /// The process group the CLI leads, where what it starts with no group of
    /// its own runs. Ended with the session; the number is for what must end
    /// it when the session is not there to. The shell commands and hooks the
    /// CLI runs each lead a group of their own outside it, which only the
    /// CLI, or whatever finds them among its descendants, can name.
    pub fn process_group(&self) -> u32 {
        self.child.id()
    }

    /// Everything the CLI has produced since the last call.
    ///
    /// Never blocks: it runs on the thread that draws the screen. A session
    /// whose subprocess has gone reports that once, with whatever the CLI
    /// wrote to standard error, and then nothing. One whose subprocess closed
    /// its standard output and stayed is stopped, and reported as a failure.
    /// One whose subprocess left while something it started holds its
    /// standard output open has that ended, and is reported like any other.
    /// The events of one line of the CLI's arrive in the same drain.
    pub fn drain(&mut self) -> Vec<Event> {
        let mut events: Vec<Event> = self.unsent.try_iter().collect();
        events.extend(self.stalled());
        self.settle_model_changes();
        // A CLI whose input is closed has left, which the drain reports.
        if self.mcp_status_wanted.swap(false, Ordering::Relaxed) {
            let _ = self.ask_mcp_status();
        }
        if self.usage_wanted.swap(false, Ordering::Relaxed) {
            let _ = self.ask_usage();
            let _ = self.ask_settings();
            let _ = self.ask_context();
        }
        let called_for = self
            .follow_ups
            .lock()
            .map(|mut called| std::mem::take(&mut *called))
            .unwrap_or_default();
        for text in called_for {
            // Refused only where the CLI's input is closed, which this drain
            // reports.
            let _ = self.queue(text, "request");
        }
        loop {
            match self.events.try_recv() {
                // Only a pipe held by something that left the CLI's group
                // can still deliver a line after the end was reported, and
                // it is not the CLI's.
                Ok(_) if self.reported => {}
                Ok(line) => {
                    for event in line {
                        self.heard(&event);
                        events.push(event);
                    }
                }
                Err(TryRecvError::Empty) => {
                    if let Some(ended) = self.left_holding_output() {
                        events.extend(self.background_work_ended());
                        events.push(ended);
                    }
                    return events;
                }
                Err(TryRecvError::Disconnected) => {
                    if let Some(ended) = self.ended() {
                        events.extend(self.background_work_ended());
                        events.push(ended);
                    }
                    return events;
                }
            }
        }
    }

    /// Puts the model a CLI started again would run on back where the CLI
    /// refused a change: to the model before it, or — where a later change
    /// was asked for since — under that later change, which is then what a
    /// refusal of it goes back to.
    fn settle_model_changes(&mut self) {
        let answers = match self.model_answers.lock() {
            Ok(mut answers) => std::mem::take(&mut *answers),
            Err(_) => return,
        };
        for answer in answers {
            let Some(at) = self
                .model_changes
                .iter()
                .position(|change| change.request_id == answer.request_id)
            else {
                continue;
            };
            let change = self.model_changes.remove(at);
            if answer.taken {
                continue;
            }
            match self.model_changes.get_mut(at) {
                Some(later) => later.before = change.before,
                None => self.next.model = change.before,
            }
        }
    }

    /// Keeps what `event` says the CLI is now in — its conversation, its mode,
    /// its model, a turn ended, a conversation started over — for a CLI
    /// started after it to be in too.
    fn heard(&mut self, event: &Event) {
        if let Event::SessionMeta(meta) = event
            && let Some(conversation) = &meta.backend_session
        {
            self.next.resume = Some(conversation.clone());
        }
        if let Event::ModeSelected { mode } = event {
            self.next.mode = *mode;
            self.next.mode_known = true;
        }
        if matches!(event, Event::ModeUnknown) {
            self.next.mode_known = false;
        }
        if matches!(event, Event::Cleared) {
            self.title_after_a_clear();
        }
        // A turn this end said follows — on a prompt sent while the turn ran
        // and still queued or held, or on background work that ended under
        // it — is the CLI's next, started as soon as it wrote this end: a CLI
        // stopped now took that turn with it, and nothing will end it.
        // A turn sent once the reader had read this end is not one it
        // closed either: the CLI wrote the end before that prompt reached it.
        if matches!(event, Event::TurnEnded) {
            self.ends_heard = self.ends_heard.saturating_add(1);
            self.turn_open = self.turn_follows.load(Ordering::Acquire)
                || self.sent_after_ends >= self.ends_heard;
        }
        // The CLI starts a turn of its own, with no prompt, once a sub-agent
        // or a command it left in the background ends: the session's own
        // agent at work — answering, narrating or calling a tool, as the
        // fold opens the turn on it — is the first word of it, and its
        // `result` the last. A CLI stopped in between took that turn with it.
        if event.is_main_agent_at_work() {
            self.turn_open = true;
        }
        if let Event::AgentSpawn { id, .. } = event {
            self.running_agents.insert(id.clone());
        }
        if let Event::AgentExit { id, .. } = event {
            self.running_agents.remove(id);
        }
        if let Event::ToolCallEnd {
            id,
            command: Some(command),
            ..
        } = event
        {
            self.last_command = Some((id.clone(), command.clone()));
        }
        if let Event::BackgroundCommandStarted { id } = event {
            let command = self
                .last_command
                .take()
                .and_then(|(ended, command)| (ended == *id).then_some(command));
            self.background_commands.insert(id.clone(), command);
        }
        if let Event::BackgroundCommandEnded { id, .. } = event {
            self.background_commands.remove(id);
        }
    }

    /// An exit, cancelled, for each sub-agent still running when the CLI was
    /// stopped between turns, where the session carries on, and an end for
    /// each shell command it had in the background, after a notice of what
    /// became of it: the agents ran inside the CLI, and nothing will report
    /// the end of either. A command was ended by the CLI where it left on
    /// the signal, and is said to have stopped with it; where the signal
    /// killed the CLI outright it may still be running, and is said so, its
    /// end meaning only that nothing follows it any more. A command's end is
    /// told no exit code, since none was read. Then [`Event::ProcessEnded`]:
    /// the CLI started again restores running totals that hold whatever no
    /// bill of this one reached — an agent's work since its last bill, a
    /// guess or a title it owed for — or, killed outright, totals that never
    /// held it, and bills from them, so no bill the session hears covers it.
    /// Nothing where the session ends instead, since its end says for
    /// itself that nothing it ran is followed any more.
    fn background_work_ended(&mut self) -> Vec<Event> {
        if !self.stopped_between_turns {
            return Vec::new();
        }
        let agents = std::mem::take(&mut self.running_agents)
            .into_iter()
            .map(|id| Event::AgentExit {
                id,
                outcome: AgentOutcome::Cancelled,
            });
        let killed_outright = self.killed_outright.clone();
        let commands = std::mem::take(&mut self.background_commands)
            .into_iter()
            .flat_map(move |(id, command)| {
                let message = match &killed_outright {
                    Some(how) => left_running_by_the_cli(command.as_deref(), how),
                    None => stopped_with_the_cli(command.as_deref()),
                };
                // How it ended is not known, which the notice says in words
                // of its own.
                [
                    Event::Notice { message },
                    Event::BackgroundCommandEnded { id, ended: None },
                ]
            });
        agents
            .chain(commands)
            .chain(std::iter::once(Event::ProcessEnded))
            .collect()
    }

    /// What to start a CLI with to carry the session on, where the one this
    /// session ran was stopped by a signal between turns and
    /// [`Options::carry_on`] was asked for; nothing otherwise.
    ///
    /// The options are the ones this session was started with, resuming its
    /// conversation in the mode and on the model in force when it stopped.
    /// What the CLI will restore as already spent is left empty where the
    /// CLI left on the signal: it is read from the CLI's transcript, which
    /// is the caller's to find, and which the CLI wrote its running totals to
    /// as it left. Where the signal killed it outright it wrote none, and
    /// nothing says whether the CLI started again restores the transcript's
    /// last `cost-state`, which holds none of this one's spend, or nothing:
    /// a bill measured from that record could read as whole while short by
    /// it. The spend is [`Spent::unknown`] then, so the first bill is the
    /// base and the session's figure a floor, which the caller keeps.
    pub fn next(&self) -> Option<Options> {
        self.stopped_between_turns.then(|| Options {
            // A lock a panic left holds the set all the same, and one read
            // as empty would read the figure as whole.
            short: self
                .short
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            spent: self.spent_carried_on(),
            ..self.next.clone()
        })
    }

    /// What [`Session::next`] says the CLI started again restores: nothing
    /// yet, for the caller to read from the transcript, or unknown where the
    /// CLI was killed outright and wrote nothing there.
    fn spent_carried_on(&self) -> Spent {
        match &self.killed_outright {
            Some(how) => Spent::unknown(format!(
                "the `claude` CLI before this one {how} and wrote no record of what it spent"
            )),
            None => Spent::default(),
        }
    }

    /// Word that the line being written has waited on the CLI for longer
    /// than [`Session::stalled_after`], once for each line that has.
    ///
    /// Not an end: the line stays queued and goes in when the CLI reads it,
    /// or is reported unsent when the CLI leaves without reading it.
    fn stalled(&mut self) -> Option<Event> {
        let (since, what) = (*self.writing.lock().ok()?)?;
        if self.reported || self.said_stalled == Some(since) || since.elapsed() < self.stalled_after
        {
            return None;
        }
        self.said_stalled = Some(since);
        Some(Event::Error {
            message: format!(
                "the `claude` CLI has not read the {what} sent {}s ago; it goes in when the CLI reads it",
                since.elapsed().as_secs()
            ),
            fatal: false,
        })
    }

    /// The event a session's subprocess leaving produces, the once, or
    /// nothing yet while it may still be on its way out.
    fn ended(&mut self) -> Option<Event> {
        if self.reported {
            return None;
        }
        // Standard input is closed here rather than on drop: nothing the CLI
        // says can be read any more, and closing it is how the CLI is asked to
        // leave.
        self.stdin = None;
        let closed = *self.output_closed.get_or_insert_with(Instant::now);

        let status = match self.child.try_wait() {
            // The CLI can leave with the end of what it said still in the
            // pipe, and that end is where it says why. Reported without it,
            // a CLI that wrote a lot would read as one that said nothing.
            Ok(Some(_)) if !self.heard_out() && closed.elapsed() < GOODBYE => return None,
            // Asked to leave because it stayed with its output closed: that
            // is what is said of it, whatever it then left with.
            Ok(Some(_)) if self.asked_to_leave.is_some() => return Some(self.kept_running()),
            Ok(Some(status)) => status,
            Ok(None) if closed.elapsed() < GOODBYE => return None,
            // Still there with its output closed: asked to leave with
            // SIGTERM, on which it ends the commands it started outside its
            // group, and killed only once [`TEARDOWN`] has passed.
            Ok(None) if self.given_time_to_leave() => return None,
            Ok(None) => {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return Some(self.kept_running());
            }
            Err(error) => {
                self.reported = true;
                self.unanswered();
                return Some(Event::Error {
                    message: format!("the `claude` session ended and could not be reaped: {error}"),
                    fatal: true,
                });
            }
        };
        self.reported = true;
        self.end_the_group();
        let said = self.said();
        let unanswered = self.unanswered();

        // Stopped from outside with nothing under way: what the conversation
        // holds is in the CLI's transcript, and a CLI started on it again
        // carries the conversation on, so the session is not over. The
        // background agents that ended with it are reported cancelled, and
        // its background commands no longer followed, ahead of this end; see
        // [`Session::background_work_ended`].
        if self.next.carry_on
            && !self.turn_open
            && unanswered.is_empty()
            && let Some(how) = stopped_by(status)
        {
            self.stopped_between_turns = true;
            self.killed_outright = killed_outright(status).then(|| how.clone());
            return Some(Event::Notice {
                message: stopped_between_turns(&how, &said),
            });
        }
        if !status.success() || !said.is_empty() {
            return Some(Event::Error {
                message: ended_because(status, &said),
                fatal: true,
            });
        }
        // A clean exit is a clean end only when nothing was left asking and
        // no turn was under way: the turn a prompt stopped, or the one the
        // CLI was answering, did not finish, and reading the end as a clean
        // one would leave the prompt on screen asking for an answer nothing
        // can take, or the turn running with nothing left to end it.
        if !unanswered.is_empty() {
            return Some(Event::Error {
                message: ended_asking(&unanswered),
                fatal: true,
            });
        }
        // Nor is one with work still going in the background: the CLI ended
        // it on its way out, and the end the CLI would have answered in a
        // turn of its own will never be reported.
        // Read as a clean end, the agent would show as working for good, and
        // `niobe -p`, which waits on that work, would wait for ever.
        let left_working = !self.running_agents.is_empty() || !self.background_commands.is_empty();
        match (self.turn_open, left_working) {
            (true, _) => Some(Event::Error {
                message: "the `claude` session ended while a turn was running, and said nothing."
                    .to_owned(),
                fatal: true,
            }),
            (false, true) => Some(Event::Error {
                message: "the `claude` session ended while work it ran in the background was \
                          still going, and said nothing."
                    .to_owned(),
                fatal: true,
            }),
            (false, false) => Some(Event::Notice {
                message: "the `claude` session ended.".to_owned(),
            }),
        }
    }

    /// Whether the CLI, still there with its output closed past
    /// [`GOODBYE`], is within [`TEARDOWN`] of being asked to leave with
    /// SIGTERM, which the first call asks. One that could not be asked has
    /// no time to be given.
    ///
    /// The signal is one `kill`, as the SIGKILL after it is, on the thread
    /// that drains: nothing here waits on the CLI.
    fn given_time_to_leave(&mut self) -> bool {
        let asked = match self.asked_to_leave {
            Some(asked) => asked,
            None if ask_to_leave(&self.child) => *self.asked_to_leave.insert(Instant::now()),
            None => return false,
        };
        asked.elapsed() < TEARDOWN
    }

    /// The end of a CLI that closed its output and stayed, once it has
    /// gone: reported, the once, with what it said.
    fn kept_running(&mut self) -> Event {
        self.reported = true;
        self.unanswered();
        self.end_the_group();
        Event::Error {
            message: kept_running(&self.said()),
            fatal: true,
        }
    }

    /// The end of a CLI that has left while its standard output is still
    /// open, or nothing while it is still running or its end may still come
    /// the ordinary way.
    ///
    /// Something the CLI started — a command a tool call left in the
    /// background, an MCP server — holds its pipes, and they do not close
    /// while that runs. It is asked to end, which closes them, and the end is
    /// then reported as any other once what was in the pipe has been read,
    /// and what does not end on SIGTERM is killed after
    /// [`crate::group::LEFTOVERS`], which closes them too: see [`Keeper`].
    /// Only what left the CLI's group can hold them past [`GOODBYE`]; the end
    /// is reported then without waiting on it, since everything the CLI wrote
    /// before it left has been read by that time.
    fn left_holding_output(&mut self) -> Option<Event> {
        if self.reported {
            return None;
        }
        let exited = match self.exited {
            Some(exited) => exited,
            None => {
                if !matches!(self.child.try_wait(), Ok(Some(_))) {
                    return None;
                }
                self.end_the_group();
                *self.exited.insert(Instant::now())
            }
        };
        if exited.elapsed() < GOODBYE {
            return None;
        }
        self.output_closed.get_or_insert(exited);
        self.ended()
    }

    /// Hands what is left of the CLI's process group to [`Keeper`] to end,
    /// the once: see [`Session::group_ended`]. Called only once the CLI has
    /// been reaped.
    ///
    /// Neither asked nor waited on here: this runs in the drain, on the
    /// thread that draws the screen, where a `kill` waits on whatever else on
    /// the machine is walking its processes, and a process that takes its
    /// time over SIGTERM, or ignores it, would freeze the screen for
    /// [`crate::group::LEFTOVERS`].
    fn end_the_group(&mut self) {
        if !self.group_ended {
            self.group_ended = true;
            self.group.reaped();
        }
    }

    /// The tool calls the CLI was still waiting on an answer about, which are
    /// forgotten here: a session that has ended takes no answer, and one kept
    /// would be refused only when written to a closed pipe.
    fn unanswered(&mut self) -> Vec<String> {
        self.waiting
            .lock()
            .map(|mut waiting| std::mem::take(&mut *waiting).into_keys().collect())
            .unwrap_or_default()
    }

    /// Whether standard error has been read to its end, which is when
    /// everything the CLI said is in [`Session::said`].
    fn heard_out(&self) -> bool {
        self.threads.get(1).is_none_or(JoinHandle::is_finished)
    }

    /// The end of what the CLI has written to standard error so far, led by
    /// how much of it was left out where that is not all of it.
    fn said(&self) -> String {
        self.stderr
            .lock()
            .map(|tail| tail.said())
            .unwrap_or_default()
    }
}

/// Writes each queued line to the CLI's standard input, in order, until the
/// queue is closed or a write fails.
///
/// A failed write is reported, with how many lines were queued behind it,
/// and ends the thread: the pipe does not reopen, and the session learns
/// from the queue refusing its next line that nothing more can be sent.
fn write_lines(
    mut stdin: ChildStdin,
    queued: &Receiver<Line>,
    writing: &Mutex<Option<(Instant, &'static str)>>,
    failures: &Sender<Event>,
    tap: Option<&Tap>,
) {
    for Line { mut text, what } in queued {
        text.push('\n');
        if let Ok(mut writing) = writing.lock() {
            *writing = Some((Instant::now(), what));
        }
        let written = stdin
            .write_all(text.as_bytes())
            .and_then(|()| stdin.flush());
        if let Ok(mut writing) = writing.lock() {
            *writing = None;
        }
        if written.is_ok()
            && let Some(tap) = tap
        {
            tap.sent(text.trim_end_matches('\n').as_bytes());
        }
        if let Err(error) = written {
            let behind = queued.try_iter().count();
            let _ = failures.send(Event::Error {
                message: not_sent(what, &error, behind),
                fatal: false,
            });
            return;
        }
    }
}

/// What the operator is told about a line the CLI's standard input would not
/// take, and the lines queued behind it that go with it.
fn not_sent(what: &str, error: &std::io::Error, behind: usize) -> String {
    let also = match behind {
        0 => String::new(),
        1 => ", nor could the one line queued after it".to_owned(),
        n => format!(", nor could the {n} lines queued after it"),
    };
    format!("the {what} could not be sent to the `claude` session: {error}{also}")
}

/// The end of what the CLI has written to standard error, and how much it
/// wrote in all.
#[derive(Debug, Default)]
struct Tail {
    kept: Vec<u8>,
    bytes: u64,
}

impl Tail {
    fn add(&mut self, read: &[u8]) {
        self.kept.extend_from_slice(read);
        self.bytes = self
            .bytes
            .saturating_add(u64::try_from(read.len()).unwrap_or(u64::MAX));
        // Dropped a slice at a time rather than on every read, which would
        // move the whole buffer for each chunk.
        if self.kept.len() > 2 * SAID {
            self.kept.drain(..self.kept.len() - SAID);
        }
    }

    /// The last [`SAID`] bytes as text, trimmed, with how many came before
    /// them in front where any did.
    ///
    /// Bytes that are not UTF-8 read as U+FFFD, as a line of output does; a
    /// character the cut went through is left out whole rather than read as
    /// one.
    fn said(&self) -> String {
        let mut from = self.kept.len().saturating_sub(SAID);
        let before = self
            .bytes
            .saturating_sub(u64::try_from(self.kept.len() - from).unwrap_or(u64::MAX));
        if before > 0 {
            while self
                .kept
                .get(from)
                .is_some_and(|byte| byte & 0b1100_0000 == 0b1000_0000)
            {
                from += 1;
            }
        }
        // Counted after the character the cut went through is left out, so
        // that what is left out and what is shown add up to what was written.
        let cut = self
            .bytes
            .saturating_sub(u64::try_from(self.kept.len() - from).unwrap_or(u64::MAX));
        let text = String::from_utf8_lossy(self.kept.get(from..).unwrap_or_default());
        let text = text.trim();
        match cut {
            0 => text.to_owned(),
            _ => format!(
                "[the first {cut} of {} bytes it wrote are left out] {text}",
                self.bytes
            ),
        }
    }
}

/// Reads the CLI's standard error into `into` until it closes.
///
/// Read a chunk at a time rather than a line at a time, so that a CLI that
/// writes a great deal without a line break is held to [`SAID`] as well.
fn read_tail(mut from: impl Read, into: &Mutex<Tail>) {
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        match from.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => {
                if let Ok(mut tail) = into.lock() {
                    tail.add(chunk.get(..n).unwrap_or_default());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// What one read of the CLI's standard output came to.
#[derive(Debug, PartialEq, Eq)]
enum Output {
    /// A line, without its line ending, and whether it was UTF-8 as sent.
    Line { text: String, decoded: bool },
    /// A line longer than [`LINE_LIMIT`], passed over unread.
    Overlong,
}

/// The next line of one of the CLI's pipes. `None` once the pipe is closed or
/// cannot be read.
///
/// A line that is not UTF-8 is read with each byte that is not replaced by
/// U+FFFD rather than ending the pipe: the bytes come from whatever a tool
/// printed or a file held, and one of them must not cost the rest of the
/// session — nor leave the CLI blocked writing to a pipe nobody reads.
fn next_line(reader: &mut impl BufRead, tap: Option<&Tap>) -> Option<Output> {
    let mut bytes = Vec::new();
    // One byte past the limit with no line break in it is a line past it.
    match reader
        .take(LINE_LIMIT.saturating_add(1))
        .read_until(b'\n', &mut bytes)
    {
        Ok(0) | Err(_) => return None,
        Ok(_) => {}
    }
    if bytes.last() != Some(&b'\n') && u64::try_from(bytes.len()).unwrap_or(u64::MAX) > LINE_LIMIT {
        drop(bytes);
        pass_over_line(reader);
        return Some(Output::Overlong);
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    if let Some(tap) = tap {
        tap.out(&bytes);
    }
    Some(match String::from_utf8(bytes) {
        Ok(text) => Output::Line {
            text,
            decoded: true,
        },
        Err(error) => Output::Line {
            text: String::from_utf8_lossy(error.as_bytes()).into_owned(),
            decoded: false,
        },
    })
}

/// Reads `reader` up to and past the next line break, a buffer at a time,
/// keeping none of it.
fn pass_over_line(reader: &mut impl BufRead) {
    loop {
        let (used, ended) = match reader.fill_buf() {
            Ok([]) => return,
            Ok(buffer) => match buffer.iter().position(|&byte| byte == b'\n') {
                Some(at) => (at + 1, true),
                None => (buffer.len(), false),
            },
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        reader.consume(used);
        if ended {
            return;
        }
    }
}

/// The warning for a line of the CLI's output too long to read.
fn overlong() -> Event {
    Event::Error {
        message: format!(
            "the CLI sent a line longer than {} MiB, which was passed over unread: whatever \
             it carried — a reply, a tool call's result, a question — is missing from the \
             session.",
            LINE_LIMIT / (1024 * 1024)
        ),
        fatal: false,
    }
}

/// The warning for a line of the CLI's output that was not UTF-8.
fn undecodable() -> Event {
    Event::Error {
        message: "the CLI sent a line that was not UTF-8; the bytes that were not are shown \
                  as \u{fffd}."
            .to_owned(),
        fatal: false,
    }
}

/// What to say about a CLI that closed its standard output and did not leave
/// when asked, so it was stopped: nothing it did after that could be shown.
fn kept_running(said: &str) -> String {
    let mut message = "the `claude` CLI closed its output while still running, so nothing more \
                       it did could be shown; it was stopped."
        .to_owned();
    if !said.is_empty() {
        message.push_str(" It said: ");
        message.push_str(said);
    }
    message
}

/// The line that sends one turn.
///
/// A turn with no image is the prompt as a plain string, which is what every
/// recorded session was sent. One with images is the prompt's text block and
/// then an image block per image, in the order they were attached: the order
/// Claude Code's own transcripts hold a pasted screenshot in, beside the
/// `[Image #N]` its text keeps where the image went.
fn turn_line(prompt: &str, images: &[Image], id: &str) -> serde_json::Value {
    let content = if images.is_empty() {
        serde_json::Value::from(prompt)
    } else {
        std::iter::once(serde_json::json!({ "type": "text", "text": prompt }))
            .chain(images.iter().map(|image| {
                serde_json::json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": image.media_type().as_str(),
                        "data": base64::encode(image.data()),
                    },
                })
            }))
            .collect()
    };
    serde_json::json!({
        "type": "user",
        "uuid": id,
        "message": { "role": "user", "content": content },
    })
}

/// A fresh id for a prompt, in the form of a random UUID, which is what the
/// CLI keys the files it keeps by. Drawn from the standard library's
/// per-process random hash keys: it has to differ from every other prompt's,
/// not be secret.
fn prompt_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let half = || {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos()),
        );
        hasher.finish()
    };
    let (high, low) = (half(), half());
    // Version 4 and the RFC 4122 variant, as a random UUID is written.
    let high = (high & !0xf000) | 0x4000;
    let low = (low & !(0b11 << 62)) | (0b10 << 62);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        (high >> 16) & 0xffff,
        high & 0xffff,
        low >> 48,
        low & 0xffff_ffff_ffff
    )
}

/// How a prompt is named where a rewind goes back before it: its first line,
/// cut to [`SENT_LABEL`] characters.
fn label_of(prompt: &str) -> String {
    let first = prompt.trim().lines().next().unwrap_or_default();
    match first.char_indices().nth(SENT_LABEL) {
        Some((at, _)) => format!("{}…", first[..at].trim_end()),
        None => first.to_owned(),
    }
}

/// `prompt` as a line of what a title is made from: its words on one line,
/// cut on a character boundary to at most [`TITLE_PROMPT`] bytes, or nothing
/// where it says nothing or is a slash command with no words after it, which
/// says what the CLI is to do and not what the session is about. A command
/// with words after it, such as `/goal` with its condition, says both.
fn title_line(prompt: &str) -> Option<String> {
    let about = prompt.trim();
    if about.is_empty() || (about.starts_with('/') && !about.contains(char::is_whitespace)) {
        return None;
    }
    // Only the opening is read, so a megabyte paste is not walked whole.
    // Joining its words shrinks only the space between them, so eight times
    // the cut is more than enough for any prompt but one mostly blank.
    let mut end = about.len().min(TITLE_PROMPT * 8);
    while !about.is_char_boundary(end) {
        end -= 1;
    }
    let joined = about[..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut end = joined.len().min(TITLE_PROMPT);
    while !joined.is_char_boundary(end) {
        end -= 1;
    }
    Some(joined[..end].trim_end().to_owned())
}

/// Adds `line` to the prompts a title is made from, keeping the first and
/// the [`TITLE_NEWEST`] newest.
fn remember_for_title(about: &mut Vec<String>, line: String) {
    about.push(line);
    if about.len() > TITLE_NEWEST + 1 {
        about.remove(1);
    }
}

/// What the CLI is asked to make a title from: [`TITLE_LEAD`], then each of
/// `about` on a line of its own.
fn title_description(about: &[String]) -> String {
    let mut description = TITLE_LEAD.to_owned();
    for line in about {
        description.push('\n');
        description.push_str(line);
    }
    description
}

/// The line that asks the CLI to change something about the running session.
///
/// Written as its own function for the same reason as [`control_response`]:
/// what reaches the CLI's standard input is the whole of the protocol on this
/// side, and it can be checked without a subprocess.
fn control_request(request_id: &str, body: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "type": "control_request",
        "request_id": request_id,
        "request": body,
    })
}

/// `input` with `answers` under its `answers` key, each question's text to
/// its answer, as the CLI reads them back off an approved `AskUserQuestion`;
/// `input` as it came where nothing was answered, or where it is not an
/// object to put them in.
///
/// What the operator added to an answer goes under `annotations`, keyed by
/// the question's text as the answers are: their `notes`, and the `preview`
/// of the option they chose where it had one, which the CLI hands the agent
/// as the design that was picked. A question with neither has no entry.
fn with_answers(input: &serde_json::Value, answers: &[Answered]) -> serde_json::Value {
    let mut input = input.clone();
    let annotations: serde_json::Map<String, serde_json::Value> = answers
        .iter()
        .filter_map(|answered| {
            annotation(&input, answered).map(|noted| (answered.question.clone(), noted))
        })
        .collect();
    if let (false, Some(fields)) = (answers.is_empty(), input.as_object_mut()) {
        let answered: serde_json::Map<String, serde_json::Value> = answers
            .iter()
            .map(|answered| {
                (
                    answered.question.clone(),
                    serde_json::Value::String(answered.answer.clone()),
                )
            })
            .collect();
        fields.insert("answers".to_owned(), serde_json::Value::Object(answered));
        if !annotations.is_empty() {
            fields.insert(
                "annotations".to_owned(),
                serde_json::Value::Object(annotations),
            );
        }
    }
    input
}

/// What goes under `annotations` for `answered`: its notes, and the preview
/// of the one option of its question, as `input` asked it, whose label is
/// the answer. `None` where there is neither.
fn annotation(input: &serde_json::Value, answered: &Answered) -> Option<serde_json::Value> {
    let preview = input
        .get("questions")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .find(|asked| {
            asked.get("question").and_then(serde_json::Value::as_str)
                == Some(answered.question.as_str())
        })
        .and_then(|asked| asked.get("options"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .find(|option| {
            option.get("label").and_then(serde_json::Value::as_str)
                == Some(answered.answer.as_str())
        })
        .and_then(|option| option.get("preview"))
        .and_then(serde_json::Value::as_str);
    let mut noted = serde_json::Map::new();
    if let Some(preview) = preview {
        noted.insert("preview".to_owned(), preview.into());
    }
    if let Some(notes) = answered.notes.as_deref() {
        noted.insert("notes".to_owned(), notes.into());
    }
    (!noted.is_empty()).then_some(serde_json::Value::Object(noted))
}

/// The line that answers one permission prompt.
///
/// Written as its own function because it is the half of answering that can be
/// checked without a subprocess: what reaches the CLI's standard input is the
/// whole of the protocol on this side.
pub(crate) fn control_response(
    request_id: &str,
    input: &serde_json::Value,
    decision: PermissionDecision,
    message: Option<&str>,
    answers: &[Answered],
) -> serde_json::Value {
    let refused = message.unwrap_or(REFUSED);
    let response = match decision.allowed() {
        true => serde_json::json!({
            "behavior": "allow",
            "updatedInput": with_answers(input, answers),
        }),
        false => serde_json::json!({ "behavior": "deny", "message": refused }),
    };
    serde_json::json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": response,
        },
    })
}

/// What to say about a session whose CLI left.
///
/// The CLI's own words come first and whole: a guess about why it stopped is
/// worth less than what it said, and it is the only thing that stays true when
/// the vendor changes its messages. The sign-in hint is added on top of them,
/// never instead, and only when they read like an authentication failure —
/// which is a guess about a string, so the operator sees both.
fn ended_because(status: std::process::ExitStatus, said: &str) -> String {
    let how = how_it_ended(status);
    let mut message = match said.is_empty() {
        true => format!("the `claude` session {how} and said nothing."),
        false => format!("the `claude` session {how}: {said}"),
    };
    if looks_logged_out(said) {
        message.push_str(
            "\nThat reads like the CLI is not signed in. Niobe never touches its credentials: \
             run `claude /login` yourself, then start the session again.",
        );
    }
    message
}

/// The notice for a background command the CLI ended on its way out, named
/// as the CLI's own end of one is, where its call said what it ran.
fn stopped_with_the_cli(command: Option<&str>) -> String {
    match command {
        Some(command) => format!(
            "the background command {} was stopped with the `claude` CLI",
            quoted_command(command)
        ),
        None => "a background command was stopped with the `claude` CLI".to_owned(),
    }
}

/// The notice for a background command the CLI could not end, killed
/// outright `how` it was: the command runs outside the CLI's group, so it
/// may still be running, and nothing follows it any more.
fn left_running_by_the_cli(command: Option<&str>, how: &str) -> String {
    let command = match command {
        Some(command) => format!("the background command {}", quoted_command(command)),
        None => "a background command".to_owned(),
    };
    format!(
        "the `claude` CLI {how} before it could end {command}, which may still be running; \
         nothing will report its end"
    )
}

/// Whether the CLI died of a signal itself rather than leaving on one it
/// handled. The CLI handles SIGTERM, SIGINT and SIGHUP — `claude` 2.1.333
/// left on each with the commands it ran ended — and leaves with an exit
/// status; killed outright, by SIGKILL or a signal it does not handle such
/// as SIGQUIT, it runs no way out, and the commands it started in sessions
/// of their own run on.
fn killed_outright(status: std::process::ExitStatus) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::process::ExitStatusExt::signal(&status).is_some()
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        false
    }
}

/// What to say about a CLI stopped between turns, `how` it was, in a session
/// that goes on.
fn stopped_between_turns(how: &str, said: &str) -> String {
    let mut message = format!(
        "the `claude` CLI {how} while no turn was running. The conversation is kept: the \
         next prompt starts the CLI again on it."
    );
    if !said.is_empty() {
        message.push_str(" It said: ");
        message.push_str(said);
    }
    message
}

/// How the CLI's process ended, in words: by the signal that stopped it,
/// where one did, and otherwise by its exit status as it stands.
fn how_it_ended(status: std::process::ExitStatus) -> String {
    stopped_by(status).unwrap_or_else(|| format!("ended with {status}"))
}

/// The signal that stopped the CLI, in words, or nothing where none did.
///
/// A process that handles a signal and then leaves — as Node does with
/// SIGTERM — leaves with 128 and the signal's number as its exit status
/// rather than by the signal, so a status read that way names it too. A
/// status past 128 that is not one of those signals is left as it stands.
fn stopped_by(status: std::process::ExitStatus) -> Option<String> {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return Some(format!("was stopped by {}", signal_name(signal)?));
    }
    let code = status.code()?;
    let name = signal_name(code.checked_sub(128)?)?;
    Some(format!("was stopped by {name} (exit status {code})"))
}

/// The name of signal `number`, for the signals that stop a process from
/// outside — the operator, the system, another program — and that a process
/// is reported as stopped by. The numbers are the same on Linux and macOS.
fn signal_name(number: i32) -> Option<&'static str> {
    match number {
        1 => Some("SIGHUP"),
        2 => Some("SIGINT"),
        3 => Some("SIGQUIT"),
        6 => Some("SIGABRT"),
        9 => Some("SIGKILL"),
        15 => Some("SIGTERM"),
        _ => None,
    }
}

/// Why a session that left with success is reported as a failure: it left
/// with a permission prompt about each of `calls` still open.
fn ended_asking(calls: &[String]) -> String {
    let calls = calls
        .iter()
        .map(|id| format!("`{id}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "the `claude` session ended while it was still waiting on a decision about tool call {calls}."
    )
}

/// Whether what the CLI said reads like it is not signed in.
fn looks_logged_out(said: &str) -> bool {
    let said = said.to_lowercase();
    [
        "log in",
        "login",
        "sign in",
        "authenticat",
        "credential",
        "unauthorized",
        "oauth",
    ]
    .iter()
    .any(|needle| said.contains(needle))
}

/// Sends SIGTERM to the CLI alone, not to its group, and says whether it
/// went: the CLI ends what it started itself, and its group is ended once it
/// has gone. Its id is its own until it is reaped, which `child` has not
/// been, so the signal reaches no one else.
#[cfg(unix)]
fn ask_to_leave(child: &Child) -> bool {
    i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .is_some_and(|cli| {
            rustix::process::kill_process(cli, rustix::process::Signal::TERM).is_ok()
        })
}

#[cfg(not(unix))]
fn ask_to_leave(_child: &Child) -> bool {
    false
}

impl Drop for Session {
    fn drop(&mut self) {
        // Closing standard input is how the CLI is asked to stop: it finishes
        // the turn it is on and writes its session out. Killing it first would
        // lose that, and the CLI's own transcript is what `--resume` reads.
        // Dropping the queue closes it once what is queued has gone in; a
        // CLI that is not reading keeps it open, and is asked to leave with
        // SIGTERM below, then killed.
        self.stdin = None;

        // A CLI a drain has already reaped had its group handed to the
        // keeper then, and a session dropped after that can be dropped on
        // the thread that draws: the binary drops one stopped between turns
        // there, in the drain that hands over the CLI started again in its
        // place. So nothing here signals, and nothing waits but on the
        // keeper, whose bound runs from that reap, an operator's request or
        // more ago; a thread
        // still reading by now is held by something outside the group, and
        // is left to end with it.
        if self.group_ended {
            self.group.wait();
            self.let_go_of_the_threads(Duration::ZERO);
            return;
        }

        // A CLI still busy with a turn, or with a command it put in the
        // background, is asked to leave with SIGTERM, on which it ends the
        // commands it started outside its group, and killed only where it
        // has not: see [`TEARDOWN`].
        if !self.left_within(GOODBYE) && !(ask_to_leave(&self.child) && self.left_within(TEARDOWN))
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }

        self.end_the_group();
        self.group.wait();
        self.let_go_of_the_threads(LET_GO);
    }
}

impl Session {
    /// Waits up to `bound` for the CLI to leave, and says whether it is
    /// past waiting for: reaped, or not to be reaped at all.
    fn left_within(&mut self, bound: Duration) -> bool {
        let deadline = Instant::now() + bound;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return true,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => return false,
            }
        }
    }

    /// Joins the threads that serve the session once each has finished,
    /// waiting up to `bound` for them, and leaves the rest.
    ///
    /// The threads end when their pipes close, which the group leaving
    /// does: the writer too, whose queue is closed and whose last write
    /// fails once nothing reads it. Joined so that no thread outlives the
    /// session it serves, but never waited on without a bound: a pipe still
    /// held by something outside the group would hold the quit up for as
    /// long as that runs.
    fn let_go_of_the_threads(&mut self, bound: Duration) {
        let until = Instant::now() + bound;
        for thread in self.threads.drain(..) {
            while !thread.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

/// Whether a file is at `path`, for a question about writing it: what the
/// path leads to, a link followed, since a write to a link replaces what it
/// leads to — and creates it where the link is dangling. Reads no file, so a
/// FIFO there is not waited on. `None` where the answer is not that a file is
/// there or that nothing is: a directory, which a write does not replace as a
/// file, and a path that could not be looked at.
fn file_exists(path: &Path) -> Option<bool> {
    match std::fs::metadata(path) {
        Ok(found) if found.is_dir() => None,
        Ok(_) => Some(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// Adds `by` to `counter`, stopping at `u64::MAX` rather than wrapping.
///
/// A compare-and-swap loop rather than `fetch_update`, which Rust 1.99
/// deprecates in favour of `try_update`, a method the oldest compiler the
/// workspace builds on does not have.
fn add_saturating(counter: &AtomicU64, by: u64) {
    let mut read = counter.load(Ordering::Acquire);
    loop {
        match counter.compare_exchange_weak(
            read,
            read.saturating_add(by),
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return,
            Err(now) => read = now,
        }
    }
}

/// The levels the CLI's `/effort` command and its `--effort` flag take.
const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The word the CLI's `/effort` command takes to put the effort back on the
/// model's own default, which its `--effort` flag does not take.
const EFFORT_DEFAULT: &str = "auto";

/// What `prompt` sets the effort to, where it is the CLI's `/effort` command
/// with one word the CLI takes and nothing else: one of [`EFFORT_LEVELS`],
/// or [`Effort::ModelDefault`] for [`EFFORT_DEFAULT`], which a CLI started
/// again is given no `--effort` for. Anything else is no change: the CLI
/// refuses a word it does not know as an invalid effort level, and leaves the
/// effort as it was.
fn effort_set_by(prompt: &str) -> Option<Effort> {
    let mut words = prompt.split_whitespace();
    let level = match (words.next(), words.next(), words.next()) {
        (Some("/effort"), Some(level), None) => level,
        _ => return None,
    };
    if level == EFFORT_DEFAULT {
        return Some(Effort::ModelDefault);
    }
    EFFORT_LEVELS
        .contains(&level)
        .then(|| Effort::Level(level.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group::asked_here;

    use std::cell::RefCell;

    use niobe_core::event::{UsageWindow, UsageWindows};

    thread_local! {
        /// What [`Session::send`] does on the test's thread once the turn's
        /// line is queued, standing in for the scheduler holding that
        /// thread back while the CLI answers.
        static WHEN_A_TURN_IS_QUEUED: RefCell<Option<Box<dyn FnMut()>>> = RefCell::new(None);
    }

    /// Runs the test's [`WHEN_A_TURN_IS_QUEUED`], where one is set.
    pub(super) fn turn_queued() {
        WHEN_A_TURN_IS_QUEUED.with(|hook| {
            if let Some(hook) = hook.borrow_mut().as_mut() {
                hook();
            }
        });
    }

    #[test]
    fn a_count_of_ended_turns_stops_at_its_ceiling_rather_than_wrapping() {
        let counter = AtomicU64::new(3);
        add_saturating(&counter, 4);
        assert_eq!(counter.load(Ordering::Acquire), 7);
        add_saturating(&counter, u64::MAX);
        assert_eq!(counter.load(Ordering::Acquire), u64::MAX);
    }

    /// How long a test waits on a stand-in to do what it was written to.
    ///
    /// Generous for the reason `tests/answers.rs` gives: a freshly written
    /// script can be held at its first instruction for seconds, and with a
    /// `yes` on every core thirty of them ran out. Every wait returns as soon
    /// as what it waits for happens.
    #[cfg(unix)]
    const PATIENCE: Duration = Duration::from_secs(60);

    fn options() -> Options {
        Options::new("/repo", "max")
    }

    #[test]
    fn a_line_past_the_limit_is_passed_over_and_the_next_one_read() {
        let hundred_megabytes = std::io::repeat(b'x').take(100 * 1024 * 1024);
        let mut stdout = BufReader::new(hundred_megabytes.chain(&b"\n{\"type\":\"result\"}\n"[..]));

        assert!(
            matches!(next_line(&mut stdout, None), Some(Output::Overlong)),
            "the line was read whole"
        );
        assert_eq!(
            next_line(&mut stdout, None),
            Some(Output::Line {
                text: r#"{"type":"result"}"#.to_owned(),
                decoded: true
            })
        );
        assert_eq!(next_line(&mut stdout, None), None);
    }

    #[test]
    fn a_line_exactly_at_the_limit_is_read() {
        let limit = usize::try_from(LINE_LIMIT).expect("64 MiB fits a usize");
        let mut stdout = BufReader::new(std::io::repeat(b'x').take(LINE_LIMIT).chain(&b"\n"[..]));

        let Some(Output::Line { text, decoded }) = next_line(&mut stdout, None) else {
            panic!("the line is read");
        };
        assert_eq!((text.len(), decoded), (limit, true));
    }

    #[test]
    fn the_spawn_line_asks_for_every_message_the_bridge_reads() {
        let argv = options().argv();

        assert_eq!(
            argv,
            [
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--permission-mode",
                "default",
                "--disallowedTools=EnterWorktree,ExitWorktree",
            ]
        );
    }

    #[test]
    fn a_profiles_own_arguments_come_last_so_they_can_reach_a_flag_niobe_does_not_model() {
        let mut options = options();
        options.model = Some("claude-sonnet-5".to_owned());
        options.args = vec!["--add-dir".to_owned(), "/other".to_owned()];

        let argv = options.argv();

        let model = argv.iter().position(|a| a == "--model").expect("the model");
        assert_eq!(argv[model + 1], "claude-sonnet-5");
        assert_eq!(&argv[argv.len() - 2..], ["--add-dir", "/other"]);
    }

    /// The value the CLI takes for `flag` in `argv`: the last one given, as
    /// its option parser does with a flag given twice.
    fn taken<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
        let mut value = None;
        let mut at = argv.iter();
        while let Some(arg) = at.next() {
            if arg == flag {
                value = at.next().map(String::as_str);
            } else if let Some(given) = arg.strip_prefix(&format!("{flag}=")) {
                value = Some(given);
            }
        }
        value
    }

    #[test]
    fn a_model_chosen_in_the_session_is_the_one_a_cli_started_again_takes_over_the_profiles() {
        let mut options = options();
        options.args = ["--model", "opus", "--add-dir", "/other", "--model=opus"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(taken(&options.argv(), "--model"), Some("opus"));

        options.model = Some("haiku".to_owned());
        let argv = options.argv();

        assert_eq!(taken(&argv, "--model"), Some("haiku"), "{argv:?}");
        assert_eq!(&argv[argv.len() - 2..], ["--add-dir", "/other"]);
    }

    /// What `args`, a profile's own, start the CLI loading with the
    /// repository's settings withheld, and the whole command line.
    fn withheld(args: &[&str]) -> (Option<String>, Vec<String>) {
        let mut options = options();
        options.args = args.iter().map(|arg| (*arg).to_owned()).collect();
        options.project_settings = false;
        let argv = options.argv();
        let operands = argv
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(argv.len());
        let flags = argv[..operands]
            .iter()
            .filter(|arg| arg.starts_with("--setting-sources"))
            .count();
        assert_eq!(flags, 1, "one flag says what is loaded: {argv:?}");
        let sources = taken(&argv[..operands], "--setting-sources").map(str::to_owned);
        (sources, argv)
    }

    #[test]
    fn project_settings_withheld_take_the_repositorys_sources_out_of_the_profiles_and_add_none() {
        let mut options = options();
        options.args = ["--setting-sources", "project,local", "--add-dir", "/other"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(
            taken(&options.argv(), "--setting-sources"),
            Some("project,local"),
            "the profile's sources stand where the repository's are agreed to"
        );

        let (sources, argv) =
            withheld(&["--setting-sources", "project,local", "--add-dir", "/other"]);
        assert_eq!(
            sources.as_deref(),
            Some(""),
            "a profile that leaves the user's settings out keeps them out: {argv:?}"
        );
        assert_eq!(&argv[argv.len() - 2..], ["--add-dir", "/other"]);

        let (sources, argv) = withheld(&["--setting-sources=user, project,local"]);
        assert_eq!(sources.as_deref(), Some("user"), "{argv:?}");

        let (sources, argv) = withheld(&["--setting-sources=user", "--setting-sources", "local"]);
        assert_eq!(
            sources.as_deref(),
            Some(""),
            "the last flag is the one the CLI takes: {argv:?}"
        );

        let (sources, argv) = withheld(&["--add-dir", "/other"]);
        assert_eq!(
            sources.as_deref(),
            Some("user"),
            "with no flag the CLI loads all three, less the repository's two: {argv:?}"
        );

        let (sources, argv) = withheld(&["--setting-sources=usr"]);
        assert_eq!(
            sources.as_deref(),
            Some(""),
            "a source the CLI does not know is read as loading nothing: {argv:?}"
        );

        let (sources, argv) = withheld(&["--", "--setting-sources", "project"]);
        assert_eq!(
            sources.as_deref(),
            Some("user"),
            "past `--` is an operand, not the flag: {argv:?}"
        );
        assert_eq!(
            &argv[argv.len() - 3..],
            ["--", "--setting-sources", "project"]
        );
    }

    #[test]
    fn the_sources_a_cli_is_started_on_are_read_off_the_profile_less_any_withheld() {
        let mut options = options();
        options.args = ["--setting-sources", "user,local"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(
            options.setting_sources(),
            SettingSources {
                user: true,
                project: false,
                local: true
            }
        );

        options.project_settings = false;
        assert_eq!(
            options.setting_sources(),
            SettingSources {
                user: true,
                project: false,
                local: false
            }
        );
    }

    /// The tools `argv` denies, read as the 2.1.333 CLI reads them: every
    /// `--disallowedTools` and `--disallowed-tools` adds to the list, taking
    /// the one value after `=` or every value up to the next flag, and each
    /// value is split on commas and spaces outside parentheses.
    fn denied(argv: &[String]) -> Vec<String> {
        let mut values = Vec::new();
        let mut at = argv.iter().peekable();
        while let Some(arg) = at.next() {
            if arg == "--" {
                break;
            }
            let given = ["--disallowedTools", "--disallowed-tools"]
                .into_iter()
                .find_map(|flag| arg.strip_prefix(flag));
            match given {
                Some("") => {
                    while let Some(value) = at.next_if(|value| !value.starts_with('-')) {
                        values.push(value.as_str());
                    }
                }
                Some(given) => values.extend(given.strip_prefix('=')),
                None => {}
            }
        }
        let mut tools = Vec::new();
        for value in values {
            let (mut tool, mut nested) = (String::new(), false);
            for c in value.chars().chain([',']) {
                match c {
                    ',' | ' ' if !nested => {
                        if !tool.trim().is_empty() {
                            tools.push(tool.trim().to_owned());
                        }
                        tool.clear();
                    }
                    '(' | ')' => {
                        nested = c == '(';
                        tool.push(c);
                    }
                    _ => tool.push(c),
                }
            }
        }
        tools
    }

    #[test]
    fn every_cli_is_started_without_the_worktree_tools_and_with_the_tools_its_profile_denies() {
        let profiles = [
            vec![],
            vec!["--disallowedTools", "Bash(rm -rf *)", "WebFetch"],
            vec!["--disallowed-tools=Edit,Write", "--add-dir", "/other"],
            vec![
                "--disallowedTools",
                "EnterWorktree",
                "--",
                "--disallowedTools",
            ],
        ];
        for args in profiles {
            let mut options = options();
            options.args = args.iter().map(|arg| (*arg).to_owned()).collect();
            let resumed = Options {
                resume: Some("s-1".to_owned()),
                project_settings: false,
                ask_over_stdio: true,
                mode: Mode::Auto,
                mode_known: true,
                ..options.clone()
            };
            for started in [options, resumed] {
                let argv = started.argv();
                let tools = denied(&argv);
                for tool in ["EnterWorktree", "ExitWorktree"] {
                    assert!(tools.iter().any(|t| t == tool), "{tool}: {argv:?}");
                }
                for tool in denied(&started.args) {
                    assert!(tools.contains(&tool), "the profile's {tool}: {argv:?}");
                }
                assert!(
                    argv.ends_with(&started.own_args()),
                    "the profile's own arguments still come last: {argv:?}"
                );
            }
        }
    }

    #[test]
    fn an_effort_chosen_is_the_one_the_cli_starts_at_over_the_profiles() {
        let mut options = options();
        options.args = ["--effort=low", "--add-dir", "/other"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(taken(&options.argv(), "--effort"), Some("low"));

        options.effort = Some(Effort::Level("xhigh".to_owned()));
        let argv = options.argv();

        assert_eq!(taken(&argv, "--effort"), Some("xhigh"), "{argv:?}");
        assert_eq!(&argv[argv.len() - 2..], ["--add-dir", "/other"]);
    }

    #[test]
    fn a_flag_left_out_of_a_profiles_arguments_takes_its_value_and_nothing_after_a_double_dash() {
        let args = ["--model", "opus", "--models", "x", "--", "--model", "y"].map(str::to_owned);

        assert_eq!(
            without(&args, &["--model"]),
            ["--models", "x", "--", "--model", "y"]
        );
    }

    #[test]
    fn a_conversation_carried_on_keeps_its_mode_over_the_one_the_profile_starts_in() {
        let mut options = options();
        options.args = ["--permission-mode", "acceptEdits"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(
            taken(&options.argv(), "--permission-mode"),
            Some("acceptEdits"),
            "a new conversation starts where the profile says"
        );

        options.resume = Some("s-9".to_owned());
        options.mode = Mode::Plan;
        options.mode_known = true;
        let argv = options.argv();

        assert_eq!(taken(&argv, "--permission-mode"), Some("plan"), "{argv:?}");
    }

    /// A mode the session holds as its own — the one the operator last chose
    /// in the project — starts a new conversation over the profile's; a mode
    /// the session only defaults to gives way to it.
    #[test]
    fn a_new_conversation_starts_in_its_own_mode_over_the_profiles_and_a_default_gives_way() {
        let mut options = options();
        options.args = ["--permission-mode=acceptEdits", "--add-dir", "/other"]
            .map(str::to_owned)
            .to_vec();
        options.mode = Mode::Auto;
        assert_eq!(
            taken(&options.argv(), "--permission-mode"),
            Some("acceptEdits"),
            "a default gives way to the profile"
        );

        options.mode_known = true;
        let argv = options.argv();

        assert_eq!(taken(&argv, "--permission-mode"), Some("auto"), "{argv:?}");
        assert_eq!(&argv[argv.len() - 2..], ["--add-dir", "/other"]);
    }

    #[test]
    fn a_resumed_session_and_its_settings_are_passed_through() {
        let mut options = options();
        options.resume = Some("1a3e0a35".to_owned());
        options.settings = Some(r#"{"env":{"A":"1"}}"#.to_owned());

        let argv = options.argv();

        let resume = argv
            .iter()
            .position(|a| a == "--resume")
            .expect("the CLI is handed a --resume option");
        assert_eq!(argv[resume + 1], "1a3e0a35");
        let settings = argv
            .iter()
            .position(|a| a == "--settings")
            .expect("the CLI is handed a --settings option");
        assert_eq!(argv[settings + 1], r#"{"env":{"A":"1"}}"#);
    }

    #[test]
    fn nothing_asks_over_stdio_unless_something_is_answering() {
        assert!(
            !options()
                .argv()
                .iter()
                .any(|a| a == "--permission-prompt-tool")
        );

        let mut answering = options();
        answering.ask_over_stdio = true;
        let argv = answering.argv();

        let flag = argv
            .iter()
            .position(|a| a == "--permission-prompt-tool")
            .expect("the prompt tool");
        assert_eq!(argv[flag + 1], "stdio");
    }

    #[test]
    fn a_binary_that_is_not_installed_says_so_and_says_what_to_do() {
        let mut options = options();
        options.binary = PathBuf::from("claude-that-is-not-installed");
        options.cwd = std::env::temp_dir();

        let error = Session::spawn(&options).expect_err("there is no such binary");

        assert!(matches!(error, SpawnError::NotInstalled { .. }));
        let said = error.to_string();
        assert!(said.contains("is not on PATH"), "{said}");
        assert!(said.contains("/login"), "{said}");
    }

    /// The CLI is started in the repository, so an empty or relative entry
    /// of `PATH` would find a `claude` the clone commits there: such an
    /// entry is passed over, and the clone's script never runs.
    #[cfg(unix)]
    #[test]
    fn a_claude_a_relative_path_entry_finds_in_the_repository_is_never_run() {
        use std::os::unix::fs::PermissionsExt;
        let repo = tempfile::tempdir().expect("a scratch directory");
        let ran = repo.path().join("ran");
        std::fs::create_dir(repo.path().join("bin")).expect("the directory is made");
        let planted = repo.path().join("bin").join("claude");
        std::fs::write(&planted, format!("#!/bin/sh\ntouch '{}'\n", ran.display()))
            .expect("the file is written");
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755))
            .expect("the mode can be set");
        for path in ["bin:/usr/bin:/bin", ":/usr/bin:/bin", "/usr/bin::/bin"] {
            let mut options = options();
            options.cwd = repo.path().to_path_buf();
            options.env.insert("PATH".to_owned(), path.to_owned());

            let error = Session::spawn(&options).expect_err("no claude on an absolute entry");

            assert!(
                matches!(error, SpawnError::NotInstalled { .. }),
                "{path}: {error}"
            );
            assert!(!ran.exists(), "{path}: the clone's claude ran");
        }
    }

    /// A `claude` earlier on `PATH` that is not executable is passed over for
    /// the next one that is, as the shell's own lookup passes over it: taken,
    /// it would stop every session on a file the operator never runs.
    #[cfg(unix)]
    #[test]
    fn a_claude_that_is_not_executable_is_passed_over_for_the_next_on_path() {
        use std::os::unix::fs::PermissionsExt;
        let (first, second) = (
            tempfile::tempdir().expect("a scratch directory"),
            tempfile::tempdir().expect("a scratch directory"),
        );
        for (dir, mode) in [(&first, 0o644), (&second, 0o755)] {
            let claude = dir.path().join("claude");
            std::fs::write(&claude, "#!/bin/sh\n").expect("the file is written");
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(mode))
                .expect("the mode can be set");
        }
        let path = std::env::join_paths([first.path(), second.path()])
            .expect("the directories make a PATH");

        assert_eq!(
            found_on_path(Path::new("claude"), &path),
            Some(second.path().join("claude"))
        );
    }

    /// A `claude` earlier on `PATH` that only its group may run, owned by
    /// the operator, is one the operator may not run, and is passed over as
    /// `execvp` passes over it: taken, every session would stop on a
    /// refusal to execute it. Root may run any file with an execute bit, so
    /// it is taken there.
    #[cfg(unix)]
    #[test]
    fn a_claude_executable_only_by_others_is_passed_over_for_the_next_on_path() {
        use std::os::unix::fs::PermissionsExt;
        let (first, second) = (
            tempfile::tempdir().expect("a scratch directory"),
            tempfile::tempdir().expect("a scratch directory"),
        );
        for (dir, mode) in [(&first, 0o010), (&second, 0o755)] {
            let claude = dir.path().join("claude");
            std::fs::write(&claude, "#!/bin/sh\n").expect("the file is written");
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(mode))
                .expect("the mode can be set");
        }
        let path = std::env::join_paths([first.path(), second.path()])
            .expect("the directories make a PATH");

        let expected = match rustix::process::geteuid().is_root() {
            true => first.path().join("claude"),
            false => second.path().join("claude"),
        };
        assert_eq!(found_on_path(Path::new("claude"), &path), Some(expected));
    }

    /// The CLI runs its hooks and its tools' commands by name, in the
    /// repository: the `PATH` it is handed holds none of the empty or
    /// relative entries that would find a program the clone commits there.
    #[cfg(unix)]
    #[test]
    fn the_cli_is_handed_a_path_without_its_empty_or_relative_entries() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let seen = scratch.path().join("seen");
        let (session, _dir) = started_with(
            &format!(
                "printf '%s' \"$PATH\" > '{seen}.part'\n\
                 mv '{seen}.part' '{seen}'\nread -r rest\n",
                seen = seen.display()
            ),
            |options| {
                options
                    .env
                    .insert("PATH".to_owned(), "bin::/usr/bin:.:/bin:".to_owned());
            },
        );
        let deadline = Instant::now() + PATIENCE;
        while !seen.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(session);

        let path = std::fs::read_to_string(&seen).expect("the stand-in wrote its PATH");
        assert_eq!(path, "/usr/bin:/bin");
    }

    /// A `claude` that is there and cannot be run is named by where it was
    /// found: the operator has to find the file to fix it, and PATH can hold
    /// several.
    #[cfg(unix)]
    #[test]
    fn a_binary_found_that_cannot_be_run_is_named_by_its_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a scratch directory");
        let found = dir.path().join("claude");
        // Executable, so the lookup takes it, and a script whose interpreter
        // is a directory, which the system refuses to start.
        std::fs::write(&found, "#!/\n").expect("the file is written");
        std::fs::set_permissions(&found, std::fs::Permissions::from_mode(0o755))
            .expect("the mode can be set");
        let mut options = options();
        options.cwd = dir.path().to_path_buf();
        options
            .env
            .insert("PATH".to_owned(), dir.path().display().to_string());

        let error = Session::spawn(&options).expect_err("the file cannot be started");

        let said = error.to_string();
        assert!(matches!(error, SpawnError::Failed { .. }), "{said}");
        assert!(said.contains(&found.display().to_string()), "{said}");
    }

    #[test]
    fn a_turn_without_images_is_sent_as_the_prompt_string() {
        assert_eq!(
            turn_line("what changed?", &[], "p-1"),
            serde_json::json!({
                "type": "user",
                "uuid": "p-1",
                "message": { "role": "user", "content": "what changed?" },
            })
        );
    }

    #[test]
    fn a_turn_with_images_is_its_text_then_each_image_in_the_order_attached() {
        let png = Image::from_bytes(b"\x89PNG\r\n\x1a\nfoo".to_vec()).expect("a PNG signature");
        let jpeg = Image::from_bytes(b"\xff\xd8\xffbar".to_vec()).expect("a JPEG signature");

        let line = turn_line("look: [Image #1] [Image #2]", &[png, jpeg], "p-1");

        assert_eq!(
            line,
            serde_json::json!({
                "type": "user",
                "uuid": "p-1",
                "message": { "role": "user", "content": [
                    { "type": "text", "text": "look: [Image #1] [Image #2]" },
                    { "type": "image", "source": {
                        "type": "base64",
                        "media_type": "image/png",
                        "data": "iVBORw0KGgpmb28=",
                    } },
                    { "type": "image", "source": {
                        "type": "base64",
                        "media_type": "image/jpeg",
                        "data": "/9j/YmFy",
                    } },
                ] },
            })
        );
    }

    #[test]
    fn an_approval_sends_back_the_arguments_that_were_shown() {
        let input = serde_json::json!({ "file_path": "/repo/notes.txt" });

        let allowed = control_response("c1", &input, PermissionDecision::Allow, None, &[]);
        let always = control_response("c1", &input, PermissionDecision::AllowAlways, None, &[]);

        assert_eq!(
            allowed,
            serde_json::json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": "c1",
                    "response": { "behavior": "allow", "updatedInput": input },
                },
            })
        );
        // A rule stored beside the answer changes what Niobe asks next time,
        // never what this call is allowed to do.
        assert_eq!(always, allowed);
    }

    #[test]
    fn answered_questions_go_back_under_answers_beside_the_questions_as_asked() {
        let input = serde_json::json!({
            "questions": [
                { "question": "Cut a release?", "header": "Deploy", "multiSelect": false,
                  "options": [{ "label": "Yes" }, { "label": "No" }] },
                { "question": "Which platforms?", "header": "Build", "multiSelect": true,
                  "options": [{ "label": "macOS" }, { "label": "Linux" }] },
            ],
        });
        let answers = [
            Answered {
                question: "Cut a release?".to_owned(),
                answer: "No".to_owned(),
                notes: None,
            },
            Answered {
                question: "Which platforms?".to_owned(),
                answer: "macOS, Linux".to_owned(),
                notes: None,
            },
        ];

        let allowed = control_response("c4", &input, PermissionDecision::Allow, None, &answers);

        let approved = &allowed["response"]["response"]["updatedInput"];
        assert_eq!(approved["questions"], input["questions"]);
        assert_eq!(
            approved["answers"],
            serde_json::json!({ "Cut a release?": "No", "Which platforms?": "macOS, Linux" })
        );
        assert!(
            approved.get("annotations").is_none(),
            "nothing was added to an answer: {approved}"
        );
    }

    #[test]
    fn notes_and_the_chosen_preview_go_back_under_annotations() {
        // The CLI (2.1.332) hands the agent `notes` beside an answer, and
        // takes `preview` only as the chosen option's own.
        let input = serde_json::json!({
            "questions": [
                { "question": "Which layout?", "multiSelect": false,
                  "options": [{ "label": "Tabs", "preview": "[a] [b]" }, { "label": "Split" }] },
                { "question": "Which split?", "multiSelect": false,
                  "options": [{ "label": "Left", "preview": "|a|b|" }, { "label": "Right" }] },
                { "question": "Name it?" },
            ],
        });
        let answers = [
            Answered {
                question: "Which layout?".to_owned(),
                answer: "Tabs".to_owned(),
                notes: Some("but closable".to_owned()),
            },
            Answered {
                question: "Which split?".to_owned(),
                answer: "Left".to_owned(),
                notes: None,
            },
            Answered {
                question: "Name it?".to_owned(),
                answer: "niobe".to_owned(),
                notes: None,
            },
        ];

        let allowed = control_response("c5", &input, PermissionDecision::Allow, None, &answers);

        assert_eq!(
            allowed["response"]["response"]["updatedInput"]["annotations"],
            serde_json::json!({
                "Which layout?": { "preview": "[a] [b]", "notes": "but closable" },
                "Which split?": { "preview": "|a|b|" },
            })
        );
    }

    #[test]
    fn a_refusal_says_who_refused_because_the_model_is_told_it_as_an_error() {
        let refused = control_response(
            "c2",
            &serde_json::json!({ "command": "rm -rf build" }),
            PermissionDecision::Deny,
            None,
            &[],
        );

        let response = &refused["response"]["response"];
        assert_eq!(response["behavior"], "deny");
        assert_eq!(response["message"], REFUSED);
        assert!(
            response.get("updatedInput").is_none(),
            "a refusal sent arguments to run: {refused}"
        );
    }

    #[test]
    fn a_refusal_with_words_of_its_own_hands_the_agent_those_words_and_nothing_else() {
        let refused = control_response(
            "c3",
            &serde_json::json!({ "command": "git push" }),
            PermissionDecision::Deny,
            Some("Refused: no one is at the terminal."),
            &[],
        );

        let response = &refused["response"]["response"];
        assert_eq!(response["behavior"], "deny");
        assert_eq!(response["message"], "Refused: no one is at the terminal.");
    }

    #[test]
    fn an_answer_to_a_call_the_cli_never_asked_about_is_refused_rather_than_written() {
        // `/bin/echo` stands in for the CLI: it takes the arguments, prints
        // them and leaves. Nothing about this path talks to the process — the
        // point is that an answer with no request to address is refused before
        // anything is written, so a decision cannot be dropped in silence.
        let mut options = options();
        options.binary = PathBuf::from("/bin/echo");
        options.cwd = std::env::temp_dir();
        let mut session = Session::spawn(&options).expect("`/bin/echo` is on every unix");

        let error = session
            .answer(
                &ToolCallId::new("toolu_1"),
                PermissionDecision::Allow,
                None,
                &[],
            )
            .expect_err("the CLI was never asked about this call");

        let said = error.to_string();
        assert!(said.contains("not waiting on a decision"), "{said}");
        assert!(said.contains("toolu_1"), "{said}");
    }

    /// Spawns a `claude` that reads the request a session starts with and a
    /// turn, asks about a call, and then leaves with `status`, and drains it
    /// until it has said it ended. The session is returned with what it said.
    #[cfg(unix)]
    fn asks_then_leaves(status: u8) -> (Session, Vec<Event>) {
        let request = r#"{"type":"control_request","request_id":"c1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"toolu_1"}}"#;
        let crash = match status {
            0 => String::new(),
            _ => "echo crashed >&2\n".to_owned(),
        };
        stand_in(&format!(
            "read -r first\nread -r turn\nprintf '%s\\n' '{request}'\n{crash}exit {status}\n"
        ))
    }

    /// Starts a session on a stand-in written moments ago.
    ///
    /// Linux will not run a file that any process holds open for writing, and a
    /// test beside this one that forks while the stand-in is being written takes
    /// a copy of that descriptor into its child, where it stays until the child
    /// runs its own program. Putting the file in place by a rename does not help:
    /// the copy refers to the same file. It is gone within moments, so "text
    /// file busy" is tried again rather than failed on.
    #[cfg(unix)]
    fn spawn_written(options: &Options) -> Session {
        let started = Instant::now();
        loop {
            match Session::spawn(options) {
                Err(SpawnError::Failed { error, .. })
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                        && started.elapsed() < Duration::from_secs(5) =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                spawned => return spawned.expect("the stand-in starts"),
            }
        }
    }

    /// Starts a session on a `claude` that is the shell script `body`, and
    /// hands it back untouched, with the directory the script is in.
    #[cfg(unix)]
    fn started(body: &str) -> (Session, tempfile::TempDir) {
        started_with(body, |_| {})
    }

    /// [`started`], with the options `configure` leaves.
    #[cfg(unix)]
    fn started_with(
        body: &str,
        configure: impl FnOnce(&mut Options),
    ) -> (Session, tempfile::TempDir) {
        let (dir, script) = written_stand_in(body);
        started_from(dir, script, configure)
    }

    /// A directory holding a `claude` that is the shell script `body`, and
    /// the script's path.
    #[cfg(unix)]
    fn written_stand_in(body: &str) -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a scratch directory");
        let script = dir.path().join("claude");
        std::fs::write(&script, format!("#!/bin/sh\n{body}")).expect("the stand-in is written");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in is made executable");
        (dir, script)
    }

    /// A session started on the stand-in `script` in `dir`, with the options
    /// `configure` leaves.
    #[cfg(unix)]
    fn started_from(
        dir: tempfile::TempDir,
        script: PathBuf,
        configure: impl FnOnce(&mut Options),
    ) -> (Session, tempfile::TempDir) {
        let mut options = options();
        options.binary = script;
        options.cwd = dir.path().to_path_buf();
        configure(&mut options);
        (spawn_written(&options), dir)
    }

    /// The most a test waits on a stand-in that is answering: only a hang
    /// takes this long, while a loaded machine can take seconds to start a
    /// script and the programs it runs.
    #[cfg(unix)]
    const NO_HANG: Duration = Duration::from_secs(60);

    /// A stand-in CLI that leaves every line it reads in `in.txt` beside it
    /// and answers its `n`th `mcp_status` with the servers `answers` holds
    /// at `n`, or the last of them, or never where `answers` is empty.
    #[cfg(unix)]
    fn answering_mcp_status(answers: &[&str], within: Duration) -> (Session, tempfile::TempDir) {
        let mut cases = String::new();
        for (n, servers) in answers.iter().enumerate() {
            let n = n + 1;
            let test = if n == answers.len() {
                format!("[ $n -ge {n} ]")
            } else {
                format!("[ $n -eq {n} ]")
            };
            cases.push_str(&format!(
                "if {test}; then printf '%s\\n' '{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"'\"$id\"'\",\"response\":{{\"mcpServers\":{servers}}}}}}}'; fi\n"
            ));
        }
        let body = format!(
            "here=${{0%/*}}\nn=0\nwhile IFS= read -r line; do\n\
             printf '%s\\n' \"$line\" >> \"$here/in.txt\"\n\
             case \"$line\" in *'\"mcp_status\"'*)\n\
             id=${{line#*'\"request_id\":\"'}}\n\
             id=${{id%%'\"'*}}\n\
             n=$((n+1))\n{cases};;\nesac\ndone\n"
        );
        let (dir, script) = written_stand_in(&body);
        // A script's first exec can be held for seconds while the machine's
        // endpoint security looks at it, and the driver's wait for the
        // server starts with the session; started once here, with nothing to
        // read, the session's start is not the first.
        let warmed = std::process::Command::new(&script)
            .stdin(std::process::Stdio::null())
            .status()
            .expect("the stand-in runs");
        assert!(warmed.success(), "{warmed:?}");
        started_from(dir, script, |options| {
            options.appended_unless_connected = Some(UnlessConnected {
                prompt: "STATE YOUR DECISIONS".to_owned(),
                server: "logos".to_owned(),
                within,
            });
        })
    }

    /// The `initialize` request the stand-in in `dir` read, once it has.
    #[cfg(unix)]
    fn initialize_read(dir: &Path) -> serde_json::Value {
        let started = Instant::now();
        loop {
            let read = std::fs::read_to_string(dir.join("in.txt")).unwrap_or_default();
            if let Some(line) = read.lines().find(|line| line.contains("\"initialize\"")) {
                let line: serde_json::Value =
                    serde_json::from_str(line).expect("the request is JSON");
                return line["request"].clone();
            }
            assert!(
                started.elapsed() < NO_HANG + Duration::from_secs(30),
                "no initialize was read: {read}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    const LOGOS_CONNECTED: &str = r#"[{"name":"decisions","status":"connected","serverInfo":{"name":"logos","version":"1"},"config":{"type":"stdio","command":"logos","args":["mcp"]}}]"#;
    const LOGOS_PENDING: &str = r#"[{"name":"decisions","status":"pending","config":{"type":"stdio","command":"/opt/bin/logos","args":["mcp"]}}]"#;
    const OTHER_CONNECTED: &str = r#"[{"name":"github","status":"connected","serverInfo":{"name":"github","version":"1"},"config":{"type":"stdio","command":"gh-mcp"}},{"name":"slow","status":"pending","config":{"type":"stdio","command":"npx"}}]"#;
    const LOGOS_FAILED: &str = r#"[{"name":"logos","status":"failed","config":{"type":"stdio","command":"logos","args":["mcp"]}}]"#;

    #[cfg(unix)]
    #[test]
    fn words_asked_unless_logos_connects_are_left_out_where_it_has() {
        let (session, dir) = answering_mcp_status(&[LOGOS_CONNECTED], NO_HANG);
        let initialize = initialize_read(dir.path());
        assert_eq!(initialize.get("appendSystemPrompt"), None, "{initialize}");
        drop(session);
    }

    #[cfg(unix)]
    #[test]
    fn a_logos_still_connecting_is_waited_for_before_the_cli_is_initialized() {
        let (session, dir) =
            answering_mcp_status(&[LOGOS_PENDING, LOGOS_PENDING, LOGOS_CONNECTED], NO_HANG);
        let initialize = initialize_read(dir.path());
        assert_eq!(initialize.get("appendSystemPrompt"), None, "{initialize}");
        let asked = std::fs::read_to_string(dir.path().join("in.txt")).unwrap_or_default();
        let before: Vec<&str> = asked
            .lines()
            .take_while(|line| !line.contains("\"initialize\""))
            .collect();
        assert_eq!(before.len(), 3, "asked three times first: {asked}");
        drop(session);
    }

    #[cfg(unix)]
    #[test]
    fn words_asked_unless_logos_connects_are_asked_where_it_did_not() {
        for servers in [OTHER_CONNECTED, LOGOS_FAILED, "[]"] {
            let (session, dir) = answering_mcp_status(&[servers], NO_HANG);
            let initialize = initialize_read(dir.path());
            assert_eq!(
                initialize["appendSystemPrompt"], "STATE YOUR DECISIONS",
                "{servers}: {initialize}"
            );
            drop(session);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_that_never_says_how_its_servers_stand_is_initialized_asking_at_the_deadline() {
        let (session, dir) = answering_mcp_status(&[], Duration::from_millis(400));
        let initialize = initialize_read(dir.path());
        assert_eq!(initialize["appendSystemPrompt"], "STATE YOUR DECISIONS");
        drop(session);
    }

    #[cfg(unix)]
    #[test]
    fn with_nothing_asked_unless_a_server_connects_the_cli_is_initialized_at_once() {
        let (session, dir) = started(
            "here=$(dirname \"$0\")\nwhile IFS= read -r line; do printf '%s\\n' \"$line\" >> \"$here/in.txt\"; done\n",
        );
        let initialize = initialize_read(dir.path());
        assert_eq!(initialize.get("appendSystemPrompt"), None);
        let asked = std::fs::read_to_string(dir.path().join("in.txt")).unwrap_or_default();
        assert!(
            asked
                .lines()
                .next()
                .is_some_and(|line| line.contains("\"initialize\"")),
            "{asked}"
        );
        drop(session);
    }

    #[test]
    fn the_cli_is_asked_for_suggestions_only_where_the_session_wants_them() {
        let mut options = options();
        assert_eq!(
            initialize_body(&options, None),
            serde_json::json!({ "subtype": "initialize" })
        );

        options.suggest_prompts = true;
        assert_eq!(
            initialize_body(&options, None),
            serde_json::json!({ "subtype": "initialize", "promptSuggestions": true })
        );
        assert_eq!(
            initialize_body(&options, Some("words")),
            serde_json::json!({
                "subtype": "initialize",
                "promptSuggestions": true,
                "appendSystemPrompt": "words"
            })
        );
    }

    /// With the tap on, the process leaves one file with the arguments it was
    /// started with and every line that crossed its pipes, in the order they
    /// crossed, byte for byte.
    #[cfg(unix)]
    #[test]
    fn a_tap_keeps_the_argv_and_every_line_in_the_order_it_crossed() {
        let taps = tempfile::tempdir().expect("a scratch directory");
        let init = r#"{"type":"system","subtype":"init","session_id":"s"}"#;
        let (mut session, _dir) = started_with(
            &format!(
                "read -r initialize\nread -r turn\nprintf '%s\\n' '{init}'\n\
                 printf '%s\\n' 'not json, kept as it came'\n"
            ),
            |options| options.tap = Some(taps.path().to_path_buf()),
        );
        session.send("hello", &[]).expect("the stand-in is reading");

        let started = Instant::now();
        let kept = loop {
            session.drain();
            let files: Vec<_> = std::fs::read_dir(taps.path())
                .expect("the tap directory was made")
                .collect();
            if let [Ok(file)] = files.as_slice() {
                let text = std::fs::read_to_string(file.path()).unwrap_or_default();
                if text.lines().count() >= 5 {
                    break text;
                }
            }
            assert!(started.elapsed() < PATIENCE, "the tap never held the lines");
            std::thread::sleep(Duration::from_millis(5));
        };

        let lines: Vec<&str> = kept.lines().collect();
        let argv: Vec<String> =
            serde_json::from_str(lines[0]).expect("the first line is the arguments as JSON");
        assert_eq!(argv, options().argv());
        // What the CLI was asked, in order: the initialize request, then the turn.
        assert!(
            lines[1].starts_with("in {") && lines[1].contains("\"subtype\":\"initialize\""),
            "{lines:?}"
        );
        assert!(
            lines[2].starts_with("in {") && lines[2].contains("\"type\":\"user\""),
            "{lines:?}"
        );
        assert!(lines[2].contains("hello"), "{lines:?}");
        assert_eq!(lines[3], format!("out {init}"));
        assert_eq!(lines[4], "out not json, kept as it came");
    }

    /// Off by default: no directory is made and no file written.
    #[cfg(unix)]
    #[test]
    fn with_no_tap_nothing_is_written_beside_the_session() {
        let (mut session, dir) = started("read -r a\nread -r b\nexit 0\n");
        session.send("hello", &[]).expect("the stand-in is reading");

        let entries: Vec<String> = std::fs::read_dir(dir.path())
            .expect("the scratch directory reads")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();

        assert_eq!(entries, ["claude"], "{entries:?}");
    }

    /// A directory that cannot be written to is said before the CLI starts.
    #[cfg(unix)]
    #[test]
    fn a_tap_that_cannot_be_opened_stops_the_session_before_the_cli_starts() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let file = dir.path().join("a-file");
        std::fs::write(&file, "").expect("a file is written");
        let mut options = options();
        options.cwd = dir.path().to_path_buf();
        options.tap = Some(file.join("under-a-file"));

        let error = Session::spawn(&options).expect_err("a file has nothing under it");

        assert!(matches!(error, SpawnError::Tap { .. }), "{error}");
        assert!(
            error.to_string().contains("cannot keep the stream"),
            "{error}"
        );
    }

    /// An `init` that lists a server the CLI has said nothing more of has the
    /// servers asked about, and the answer says why one failed; a reconnect
    /// goes out naming the server, its refusal is said, and the servers are
    /// asked about again.
    #[cfg(unix)]
    #[test]
    fn the_cli_is_asked_why_a_server_failed_and_to_reconnect_one() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let asked = scratch.path().join("asked");
        let init = r#"{"type":"system","subtype":"init","session_id":"s","mcp_servers":[{"name":"docs","status":"failed","source":"project"}]}"#;
        let status = r#"{"type":"control_response","response":{"subtype":"success","request_id":"niobe-2","response":{"mcpServers":[{"name":"docs","status":"failed","error":"ECONNREFUSED","scope":"project","config":{"type":"http","url":"http://127.0.0.1:9/mcp"}}]}}}"#;
        let refused = r#"{"type":"control_response","response":{"subtype":"error","request_id":"niobe-3","error":"ECONNREFUSED"}}"#;
        let (mut session, _dir) = started(&format!(
            "read -r initialize\nread -r turn\nprintf '%s\\n' '{init}'\n\
             read -r status\nprintf '%s\\n' '{status}'\n\
             read -r reconnect\nprintf '%s\\n' '{refused}'\n\
             read -r again\nprintf '%s\\n' \"$status\" \"$reconnect\" \"$again\" > '{asked}'\n",
            asked = asked.display()
        ));
        session.send("hello", &[]).expect("the stand-in is reading");

        let started = Instant::now();
        let mut events = Vec::new();
        let mut reconnected = false;
        while !session.reported {
            assert!(
                started.elapsed() < PATIENCE,
                "the stand-in never ended: {events:#?}"
            );
            events.extend(session.drain());
            let failed_why = events.iter().any(|event| {
                matches!(event, Event::McpServers { servers }
                    if servers.iter().any(|server| server.error.as_deref() == Some("ECONNREFUSED")))
            });
            if failed_why && !reconnected {
                session
                    .reconnect_mcp("docs")
                    .expect("the stand-in is reading");
                reconnected = true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(
            reconnected,
            "no answer said why the server failed: {events:#?}"
        );
        let said = std::fs::read_to_string(&asked).expect("the stand-in wrote what it read");
        let requests: Vec<serde_json::Value> = said
            .lines()
            .map(|line| serde_json::from_str(line).expect("each request is JSON"))
            .collect();
        let bodies: Vec<&serde_json::Value> =
            requests.iter().map(|request| &request["request"]).collect();
        assert_eq!(
            bodies,
            [
                &serde_json::json!({ "subtype": "mcp_status" }),
                &serde_json::json!({ "subtype": "mcp_reconnect", "serverName": "docs" }),
                &serde_json::json!({ "subtype": "mcp_status" }),
            ]
        );
        assert!(
            events.iter().any(
                |event| matches!(event, Event::Error { message, fatal: false }
                if message == "the MCP server `docs` could not be reconnected: ECONNREFUSED")
            ),
            "{events:#?}"
        );
    }

    /// Once the CLI has answered `initialize`, it is asked where the plan's
    /// windows stand, and its answer is the windows the session shows before
    /// any turn has run.
    /// The model the CLI starts on is asked of it straight after the plan's
    /// windows, and named before any turn has run.
    #[cfg(unix)]
    #[test]
    fn the_model_the_cli_starts_on_is_asked_for_as_it_starts_and_named_before_any_turn() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let asked = scratch.path().join("asked");
        let initialized = r#"{"type":"control_response","response":{"subtype":"success","request_id":"niobe-1","response":{"commands":[{"name":"compact"}],"account":{"subscriptionType":"Claude Ultra"}}}}"#;
        let settings = r#"{"type":"control_response","response":{"subtype":"success","request_id":"niobe-3","response":{"applied":{"model":"claude-opus-5-5","effort":"high"}}}}"#;
        let (mut session, _dir) = started(&format!(
            "read -r initialize\nprintf '%s\\n' '{initialized}'\n\
             read -r usage\nread -r settings\nprintf '%s\\n' \"$settings\" > '{asked}'\n\
             printf '%s\\n' '{settings}'\nexec sleep 30\n",
            asked = asked.display()
        ));

        let events = drained_until(&mut session, |event| {
            matches!(event, Event::ModelConfigured { .. })
        });

        assert!(
            events.contains(&Event::Account {
                plan: Some("Claude Ultra".to_owned())
            }),
            "{events:#?}"
        );
        assert!(
            events.contains(&Event::ModelConfigured {
                model: "claude-opus-5-5".to_owned(),
                effort: Some("high".to_owned()),
            }),
            "{events:#?}"
        );
        let said = std::fs::read_to_string(&asked).expect("the stand-in wrote what it read");
        let request: serde_json::Value =
            serde_json::from_str(said.trim()).expect("the request is JSON");
        assert_eq!(
            request["request"],
            serde_json::json!({ "subtype": "get_settings" })
        );
        assert_eq!(request["request_id"], "niobe-3");
    }

    #[cfg(unix)]
    #[test]
    fn the_plans_windows_are_asked_for_as_the_cli_starts_and_answered_before_any_turn() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let asked = scratch.path().join("asked");
        let initialized = r#"{"type":"control_response","response":{"subtype":"success","request_id":"niobe-1","response":{"commands":[{"name":"compact"}]}}}"#;
        let usage = r#"{"type":"control_response","response":{"subtype":"success","request_id":"niobe-2","response":{"rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":37,"resets_at":"2026-11-12T04:00:00.000000+00:00"},"seven_day":null}}}}"#;
        let (mut session, _dir) = started(&format!(
            "read -r initialize\nprintf '%s\\n' '{initialized}'\n\
             read -r usage\nprintf '%s\\n' \"$usage\" > '{asked}'\n\
             printf '%s\\n' '{usage}'\nexec sleep 30\n",
            asked = asked.display()
        ));

        let started = Instant::now();
        let mut events = Vec::new();
        while !events
            .iter()
            .any(|event| matches!(event, Event::UsageWindows(_)))
        {
            assert!(
                started.elapsed() < PATIENCE,
                "the windows never came: {events:#?}"
            );
            events.extend(session.drain());
            std::thread::sleep(Duration::from_millis(5));
        }

        // `date -u -d 2026-11-12T04:00:00Z +%s` is 1794456000.
        assert!(
            events.contains(&Event::UsageWindows(UsageWindows {
                five_hour: Some(UsageWindow {
                    utilization: 0.37,
                    resets_at: Some(1_794_456_000),
                }),
                ..UsageWindows::default()
            })),
            "{events:#?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { .. })),
            "{events:#?}"
        );
        let said = std::fs::read_to_string(&asked).expect("the stand-in wrote what it read");
        let request: serde_json::Value =
            serde_json::from_str(said.trim()).expect("the request is JSON");
        assert_eq!(
            request["request"],
            serde_json::json!({ "subtype": "get_usage", "skip_behaviors": true })
        );
        assert_eq!(request["request_id"], "niobe-2");
    }

    /// What a fresh conversation carries is asked for once the CLI has
    /// answered `initialize`, after the plan's windows and the settings, and
    /// answered before any turn.
    #[cfg(unix)]
    #[test]
    fn the_base_context_is_asked_for_as_the_cli_starts_and_answered_before_any_turn() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let asked = scratch.path().join("asked");
        let initialized = r#"{"type":"control_response","response":{"subtype":"success","request_id":"niobe-1","response":{"commands":[{"name":"compact"}]}}}"#;
        let context = r#"{"type":"control_response","response":{"subtype":"success","request_id":"niobe-4","response":{"categories":[{"id":"system_prompt","name":"System prompt","tokens":3053,"kind":"used"},{"id":"messages","name":"Messages","tokens":900,"kind":"used"}],"memoryFiles":[]}}}"#;
        let (mut session, _dir) = started(&format!(
            "read -r initialize\nprintf '%s\\n' '{initialized}'\n\
             read -r usage\nread -r settings\nread -r context\n\
             printf '%s\\n' \"$context\" > '{asked}'\n\
             printf '%s\\n' '{context}'\nexec sleep 30\n",
            asked = asked.display()
        ));

        let started = Instant::now();
        let mut events = Vec::new();
        while !events
            .iter()
            .any(|event| matches!(event, Event::BaseContext(_)))
        {
            assert!(
                started.elapsed() < PATIENCE,
                "the base context never came: {events:#?}"
            );
            events.extend(session.drain());
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(
            events.contains(&Event::BaseContext(niobe_core::event::BaseContext {
                total: 3053,
                parts: vec![niobe_core::event::ContextPart {
                    name: "System prompt".to_owned(),
                    tokens: 3053,
                }],
                files: Vec::new(),
            })),
            "{events:#?}"
        );
        let said = std::fs::read_to_string(&asked).expect("the stand-in wrote what it read");
        let request: serde_json::Value =
            serde_json::from_str(said.trim()).expect("the request is JSON");
        assert_eq!(
            request["request"],
            serde_json::json!({ "subtype": "get_context_usage", "detail": "summary" })
        );
        assert_eq!(request["request_id"], "niobe-4");
    }

    /// The session is titled from the prompts that say something, asked
    /// again after each, so the title follows the session rather than its
    /// opening: the first ask is kept in the CLI's transcript, and the later
    /// ones, which the CLI would answer with the kept title, are not.
    #[cfg(unix)]
    #[test]
    fn the_cli_is_asked_to_title_the_session_again_from_each_prompt_that_says_something() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let asked = scratch.path().join("asked");
        let (mut session, _dir) = started_with(
            &format!(
                "read -r init\nread -r slash\nread -r turn\nread -r title\nread -r second\nread -r retitle\n\
                 printf '%s\\n' \"$slash\" \"$turn\" \"$title\" \"$second\" \"$retitle\" > '{asked}'\n\
                 id=$(printf '%s' \"$retitle\" | sed 's/.*\"request_id\":\"\\([^\"]*\\)\".*/\\1/')\n\
                 printf '{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"%s\",\"response\":{{\"title\":\"Etag support and its test\"}}}}}}\\n' \"$id\"\n",
                asked = asked.display()
            ),
            |options| options.ask_title = true,
        );
        for prompt in [
            "/cost",
            "add etag support",
            "/goal and a test for it passes",
        ] {
            session.send(prompt, &[]).expect("the stand-in is reading");
        }

        let started = Instant::now();
        let mut events = Vec::new();
        while !session.reported {
            assert!(
                started.elapsed() < PATIENCE,
                "the stand-in never ended: {events:#?}"
            );
            events.extend(session.drain());
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(
            events.contains(&Event::Titled {
                title: "Etag support and its test".to_owned()
            }),
            "{events:#?}"
        );
        let written = std::fs::read_to_string(&asked).expect("the stand-in kept what it read");
        let lines: Vec<serde_json::Value> = written
            .lines()
            .map(|line| serde_json::from_str(line).expect("each line is JSON"))
            .collect();
        assert_eq!(
            lines[0]["type"], "user",
            "a bare command says nothing: {written}"
        );
        assert_eq!(lines[1]["type"], "user", "{written}");
        assert_eq!(
            lines[2]["request"],
            serde_json::json!({
                "subtype": "generate_session_title",
                "description": "The prompts the operator sent in this session, oldest first:\nadd etag support",
                "persist": true,
            }),
            "{written}"
        );
        assert_eq!(lines[3]["type"], "user", "{written}");
        assert_eq!(
            lines[4]["request"],
            serde_json::json!({
                "subtype": "generate_session_title",
                "description": "The prompts the operator sent in this session, oldest first:\nadd etag support\n/goal and a test for it passes",
                "persist": false,
            }),
            "{written}"
        );
    }

    /// A conversation started over is a session with no title, so the CLI is
    /// asked for one again from the prompts after the clear alone, and keeps
    /// the first of them.
    /// A conversation started over with `/clear` and then stopped between
    /// turns is carried on as the conversation after the clear: the CLI
    /// started again titles it from the prompts after it alone, and keeps
    /// that first title, rather than titling it from the conversation the
    /// clear ended.
    #[cfg(unix)]
    #[test]
    fn a_cli_started_again_after_a_clear_titles_the_conversation_from_after_it() {
        let reset =
            r#"{"type":"conversation_reset","new_conversation_id":"s-2","trigger":"clear"}"#;
        let (mut session, _dir) = started_with(
            &format!(
                "read -r init\nread -r one\nread -r title_one\n{ONE_TURN}\n\
                 read -r clear\nprintf '%s\\n' '{reset}'\n{ONE_TURN}\nexit 143\n"
            ),
            |options| {
                options.ask_title = true;
                options.carry_on = true;
            },
        );
        session
            .send("add etag support", &[])
            .expect("the stand-in is reading");
        drained_until(&mut session, |event| matches!(event, Event::TurnEnded));
        session
            .send("/clear", &[])
            .expect("the stand-in is reading");
        let events = drained_to_the_end(&mut session);

        assert!(events.contains(&Event::Cleared), "{events:#?}");
        let next = session.next().expect("the session can carry on");
        assert!(next.titled_from.is_empty(), "{:?}", next.titled_from);
    }

    #[cfg(unix)]
    #[test]
    fn the_cli_is_asked_for_a_title_again_after_a_clear() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let asked = scratch.path().join("asked");
        let reset =
            r#"{"type":"conversation_reset","new_conversation_id":"s-2","trigger":"clear"}"#;
        let (mut session, _dir) = started_with(
            &format!(
                "read -r init\nread -r one\nread -r title_one\nprintf '%s\\n' '{reset}'\n\
                 read -r clear\nread -r two\nread -r title_two\nread -r three\nread -r title_three\n\
                 printf '%s\\n' \"$one\" \"$title_one\" \"$clear\" \"$two\" \"$title_two\" \"$three\" \"$title_three\" > '{asked}'\n",
                asked = asked.display()
            ),
            |options| options.ask_title = true,
        );
        session
            .send("add etag support", &[])
            .expect("the stand-in is reading");

        let started = Instant::now();
        let mut events = Vec::new();
        while !events.contains(&Event::Cleared) {
            assert!(
                started.elapsed() < PATIENCE,
                "the stand-in never reset: {events:#?}"
            );
            events.extend(session.drain());
            std::thread::sleep(Duration::from_millis(5));
        }
        for prompt in ["/clear", "a new thing", "and more"] {
            session.send(prompt, &[]).expect("the stand-in is reading");
        }
        while !session.reported {
            assert!(
                started.elapsed() < PATIENCE,
                "the stand-in never ended: {events:#?}"
            );
            events.extend(session.drain());
            std::thread::sleep(Duration::from_millis(5));
        }

        let written = std::fs::read_to_string(&asked).expect("the stand-in kept what it read");
        let lines: Vec<serde_json::Value> = written
            .lines()
            .map(|line| serde_json::from_str(line).expect("each line is JSON"))
            .collect();
        let described: Vec<(&str, bool)> = lines
            .iter()
            .filter(|line| line["request"]["subtype"] == "generate_session_title")
            .filter_map(|line| {
                Some((
                    line["request"]["description"].as_str()?,
                    line["request"]["persist"].as_bool()?,
                ))
            })
            .collect();
        let lead = "The prompts the operator sent in this session, oldest first:";
        assert_eq!(
            described,
            [
                (format!("{lead}\nadd etag support").as_str(), true),
                (format!("{lead}\na new thing").as_str(), true),
                (format!("{lead}\na new thing\nand more").as_str(), false),
            ],
            "{written}"
        );
    }

    #[test]
    fn a_long_prompt_is_cut_on_a_character_boundary_before_it_is_sent_for_a_title() {
        let prompt = "é".repeat(50 * 1024) + "x";

        let line = title_line(&prompt).expect("the prompt says something");

        // A literal, not the constant: a bound read off itself holds at any
        // value, and what it keeps from a second bill is the rest of a long
        // paste.
        assert!(line.len() <= 256, "{} bytes", line.len());
        assert!(line.len() >= 255, "{} bytes", line.len());
        assert!(prompt.starts_with(&line));
    }

    #[test]
    fn a_prompt_is_one_line_for_a_title_and_a_bare_command_is_none() {
        assert_eq!(
            title_line("  add etag\n\n support\t to it\n").as_deref(),
            Some("add etag support to it")
        );
        assert_eq!(
            title_line("/goal every test passes").as_deref(),
            Some("/goal every test passes")
        );
        assert_eq!(title_line(" /compact "), None);
        assert_eq!(title_line(" \n "), None);
    }

    #[test]
    fn a_title_is_asked_from_the_first_prompt_and_the_newest_ones() {
        let mut about = Vec::new();
        for prompt in ["one", "two", "three", "four", "five", "six"] {
            remember_for_title(&mut about, prompt.to_owned());
        }

        assert_eq!(about, ["one", "four", "five", "six"]);
        assert_eq!(
            title_description(&about),
            "The prompts the operator sent in this session, oldest first:\none\nfour\nfive\nsix"
        );
    }

    /// What is left out and what is shown add up to what was written, even
    /// where the cut went through a character and its continuation bytes were
    /// skipped.
    #[test]
    fn the_stderr_tail_counts_the_bytes_it_skips_as_left_out() {
        let mut tail = Tail::default();
        let written = "€".repeat(24_577 / 3).into_bytes();
        let total = written.len() as u64;
        tail.add(&written);

        let said = tail.said();

        let header = said
            .strip_prefix("[the first ")
            .and_then(|rest| rest.split_once(" of "))
            .expect("the tail says how much it left out");
        let left_out: u64 = header.0.parse().expect("a count");
        let shown = said
            .split_once("] ")
            .map_or(0, |(_, text)| text.len() as u64);
        assert_eq!(left_out + shown, total, "{left_out} + {shown} of {total}");
    }

    #[cfg(unix)]
    #[test]
    fn a_session_not_asked_to_title_itself_sends_the_cli_only_its_turns() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let asked = scratch.path().join("asked");
        let (mut session, _dir) = started(&format!(
            "read -r init\nread -r turn\nread -r next\nprintf '%s\\n' \"$turn\" \"$next\" > '{asked}'\n",
            asked = asked.display()
        ));
        for prompt in ["add etag support", "and a test for it"] {
            session.send(prompt, &[]).expect("the stand-in is reading");
        }
        let started = Instant::now();
        while !session.reported {
            assert!(started.elapsed() < PATIENCE, "the stand-in never ended");
            session.drain();
            std::thread::sleep(Duration::from_millis(5));
        }

        let written = std::fs::read_to_string(&asked).expect("the stand-in kept what it read");
        assert_eq!(
            written.matches(r#""type":"user""#).count(),
            2,
            "the two turns, and nothing between them: {written}"
        );
    }

    #[test]
    fn a_directory_that_is_not_there_is_named_rather_than_the_binary() {
        let mut options = options();
        options.binary = PathBuf::from("/bin/sh");
        options.cwd = PathBuf::from("/nonexistent/niobe-audit-dir");

        let said = Session::spawn(&options)
            .expect_err("there is nowhere to run it")
            .to_string();

        assert!(said.contains("/nonexistent/niobe-audit-dir"), "{said}");
        assert!(!said.contains("PATH"), "{said}");
    }

    /// Spawns a `claude` that is the shell script `body`, sends it a turn,
    /// and drains it until it has said it ended. The session is returned with
    /// what it said.
    #[cfg(unix)]
    fn stand_in(body: &str) -> (Session, Vec<Event>) {
        let (mut session, _dir) = started(body);
        // A stand-in that has already left cannot take the turn, and that is
        // reported by the drain rather than here.
        let _ = session.send("list the files", &[]);

        let started = Instant::now();
        let mut events = Vec::new();
        while !session.reported {
            assert!(
                started.elapsed() < PATIENCE,
                "the stand-in never ended: {events:#?}"
            );
            events.extend(session.drain());
            std::thread::sleep(Duration::from_millis(5));
        }
        (session, events)
    }

    /// A notice held while the reply's text streamed is still said when the
    /// CLI ends before anything lets it out, and before the end it reports.
    #[cfg(unix)]
    #[test]
    fn a_notice_held_for_a_streaming_reply_is_said_when_the_cli_ends_under_it() {
        let start = r#"{"type":"stream_event","event":{"type":"message_start","message":{"model":"opus-5","id":"msg_1"}}}"#;
        let text = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}}"#;
        let notice =
            r#"{"type":"system","subtype":"notification","key":"k","text":"Fast mode disabled"}"#;
        let (_, events) = stand_in(&format!(
            "read -r first\nprintf '%s\\n' '{start}' '{text}' '{notice}'\nexit 1\n"
        ));

        let notice = events.iter().position(
            |event| matches!(event, Event::Notice { message } if message == "Fast mode disabled"),
        );
        let end = events
            .iter()
            .position(|event| matches!(event, Event::Error { fatal: true, .. }));
        assert!(notice.is_some(), "the notice was lost: {events:#?}");
        assert!(notice < end, "{events:#?}");
    }

    /// A reply the CLI was writing when it died was a request the account
    /// was billed for: its tokens are counted from the snapshot its last
    /// `assistant` line carried, as a reply cut off by a stream that ended
    /// before its `message_delta` is, and the operator is told it was cut.
    #[cfg(unix)]
    #[test]
    fn a_reply_the_cli_dies_writing_is_counted_from_what_it_recorded_of_it() {
        let init = r#"{"type":"system","subtype":"init","session_id":"s-9","model":"claude-opus-5-5","permissionMode":"default"}"#;
        let start = r#"{"type":"stream_event","event":{"type":"message_start","message":{"model":"claude-opus-5-5","id":"msg_1","usage":{"input_tokens":2,"cache_creation_input_tokens":4576,"cache_read_input_tokens":113494,"output_tokens":1}}}}"#;
        let written = r#"{"type":"assistant","message":{"id":"msg_1","model":"claude-opus-5-5","content":[{"type":"thinking","thinking":"Reading the files."}],"usage":{"input_tokens":2,"cache_creation_input_tokens":4576,"cache_read_input_tokens":113494,"output_tokens":40}},"parent_tool_use_id":null}"#;
        let (_, events) = stand_in(&format!(
            "read -r first\nread -r turn\nprintf '%s\\n' '{init}' '{start}' '{written}'\nkill -KILL $$\n"
        ));

        let counted: Vec<(u64, u64, u64, u64)> = events
            .iter()
            .filter_map(|event| match event {
                Event::Usage(usage) => Some((
                    usage.input,
                    usage.output,
                    usage.cache_read,
                    usage.cache_write,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(counted, [(2, 40, 113_494, 4576)], "{events:#?}");
        let cut = events.iter().position(|event| {
            matches!(event, Event::Notice { message }
                if message.starts_with("The reply above was cut off before the CLI said it was finished. Its tokens are counted"))
        });
        let end = events
            .iter()
            .position(|event| matches!(event, Event::Error { fatal: true, .. }));
        assert!(cut.is_some(), "{events:#?}");
        assert!(cut < end, "{events:#?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_that_floods_standard_error_ends_with_its_status_and_the_end_of_what_it_said() {
        let (_, events) = stand_in(
            "read -r first\nhead -c 20000000 /dev/zero | tr '\\0' E >&2\necho 'the real reason' >&2\nexit 1\n",
        );

        let said = events
            .iter()
            .find_map(|event| match event {
                Event::Error {
                    message,
                    fatal: true,
                } => Some(message.as_str()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("the end was not a failure: {events:#?}"));
        assert!(said.len() < 16 * 1024, "{} bytes", said.len());
        assert!(
            said.starts_with("the `claude` session ended with exit status: 1"),
            "{}",
            &said[..said.len().min(200)]
        );
        assert!(
            said.contains("20000016 bytes"),
            "{}",
            &said[..said.len().min(200)]
        );
        assert!(
            said.ends_with("the real reason"),
            "{}",
            &said[said.len().saturating_sub(200)..]
        );
    }

    /// What the CLI left running in its group is ended as soon as the CLI is
    /// reaped, not at the quit: by then the group could have emptied and its
    /// id been handed to a stranger's group, which the quit would signal.
    #[cfg(unix)]
    #[test]
    fn the_clis_group_is_ended_when_the_cli_is_reaped_and_not_again_at_the_quit() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let pid = dir.path().join("left.pid");
        let (session, _) = stand_in(&format!(
            "sleep 77105 >/dev/null 2>&1 &\necho $! > '{pid}'\nread -r first\nread -r turn\nexit 0\n",
            pid = pid.display()
        ));

        assert!(
            session.group_ended,
            "the group was left for the quit to end"
        );
        let left = std::fs::read_to_string(&pid)
            .ok()
            .and_then(|written| written.trim().parse().ok())
            .and_then(rustix::process::Pid::from_raw)
            .expect("the stand-in wrote the pid of what it left running");
        let deadline = Instant::now() + PATIENCE;
        while rustix::process::test_kill_process(left).is_ok() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            rustix::process::test_kill_process(left).is_err(),
            "what the CLI left running outlived the CLI's end"
        );
        drop(session);
    }

    /// The stand-in that leaves a process in its group that ignores SIGTERM,
    /// run until its end is reported, with the pid of what it left.
    #[cfg(unix)]
    fn left_ignoring_sigterm(sleep: &str) -> (Session, rustix::process::Pid) {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let pid = dir.path().join("left.pid");
        let (session, _) = stand_in(&format!(
            "trap '' TERM\nsleep {sleep} >/dev/null 2>&1 &\necho $! > '{pid}'\nread -r first\nread -r turn\nexit 0\n",
            pid = pid.display()
        ));
        let left = std::fs::read_to_string(&pid)
            .ok()
            .and_then(|written| written.trim().parse().ok())
            .and_then(rustix::process::Pid::from_raw)
            .expect("the stand-in wrote the pid of what it left running");
        (session, left)
    }

    /// Kills `left` where a test failed with it still running.
    #[cfg(unix)]
    fn outlived(left: rustix::process::Pid) -> bool {
        let outlived = rustix::process::test_kill_process(left).is_ok();
        if outlived {
            let _ = rustix::process::kill_process(left, rustix::process::Signal::KILL);
        }
        outlived
    }

    /// What the CLI left in its group that will not end when asked is killed
    /// by the session's keeper after the end, and the drain that reports the end
    /// does not wait on it: it runs on the thread that draws the screen.
    #[cfg(unix)]
    #[test]
    fn what_the_cli_left_running_that_ignores_sigterm_is_killed_without_holding_up_the_drain() {
        let (mut session, left) = left_ignoring_sigterm("77108");

        let waited_in_the_drain = rustix::process::test_kill_process(left).is_err();
        let deadline = Instant::now() + PATIENCE;
        while rustix::process::test_kill_process(left).is_ok() && Instant::now() < deadline {
            let _ = session.drain();
            std::thread::sleep(Duration::from_millis(10));
        }
        let outlived = outlived(left);
        assert!(
            !waited_in_the_drain,
            "the drain that reported the end waited to kill what ignored SIGTERM"
        );
        assert!(!outlived, "what ignored SIGTERM outlived the CLI's end");
        drop(session);
    }

    /// A session closed straight after its end was reported, with no drain
    /// after it, still kills what ignored SIGTERM before it is gone.
    #[cfg(unix)]
    #[test]
    fn what_ignores_sigterm_is_killed_by_a_session_closed_with_no_drain_after_the_end() {
        let (session, left) = left_ignoring_sigterm("77110");

        drop(session);
        let deadline = Instant::now() + PATIENCE;
        while rustix::process::test_kill_process(left).is_ok() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !outlived(left),
            "what ignored SIGTERM outlived the closed session"
        );
    }

    /// The drains after the CLI's end neither ask after nor signal its
    /// group: they run on the thread that draws the screen, where a `kill`
    /// waits on whatever else on the machine is walking its processes. The
    /// group is still settled, and what ignored SIGTERM killed.
    #[cfg(unix)]
    #[test]
    fn the_drains_after_the_clis_end_leave_its_group_to_a_thread_of_its_own() {
        let (mut session, left) = left_ignoring_sigterm("77111");

        let deadline = Instant::now() + PATIENCE;
        while rustix::process::test_kill_process(left).is_ok() && Instant::now() < deadline {
            let _ = session.drain();
            std::thread::sleep(Duration::from_millis(10));
        }
        let outlived = outlived(left);
        let asked = asked_here();
        drop(session);
        assert_eq!(asked, 0, "the drains asked after or signalled the group");
        assert!(!outlived, "what ignored SIGTERM outlived the CLI's end");
    }

    /// A CLI that has gone while what it left in its group, deaf to SIGTERM,
    /// holds its output has that killed and its end reported, and none of
    /// the drains that see to it signals the group itself.
    #[cfg(unix)]
    #[test]
    fn what_holds_the_output_of_a_cli_gone_is_killed_off_the_drains_thread() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let pid = dir.path().join("left.pid");
        let (session, _) = stand_in(&format!(
            "trap '' TERM\nsleep 77112 2>/dev/null &\necho $! > '{pid}'\nread -r first\nread -r turn\nexit 0\n",
            pid = pid.display()
        ));
        let left = std::fs::read_to_string(&pid)
            .ok()
            .and_then(|written| written.trim().parse().ok())
            .and_then(rustix::process::Pid::from_raw)
            .expect("the stand-in wrote the pid of what it left running");

        let outlived = outlived(left);
        let asked = asked_here();
        drop(session);
        assert_eq!(asked, 0, "the drains asked after or signalled the group");
        assert!(!outlived, "what held the output outlived the CLI's end");
    }

    /// A session dropped once its CLI's end was reported — as the binary
    /// drops one stopped between turns, on the thread that draws, when the
    /// CLI started again takes its place — neither waits on nor signals the
    /// group there, and the group is still settled.
    #[cfg(unix)]
    #[test]
    fn a_session_dropped_after_its_end_leaves_its_group_to_a_thread_of_its_own() {
        let (session, left) = left_ignoring_sigterm("77113");
        let before = asked_here();

        drop(session);
        let asked = asked_here() - before;
        let deadline = Instant::now() + PATIENCE;
        while rustix::process::test_kill_process(left).is_ok() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(asked, 0, "the drop asked after or signalled the group");
        assert!(!outlived(left), "what ignored SIGTERM outlived the session");
    }

    /// What the CLI left in its group is asked to end before anything kills
    /// it, so that it can let go of what it holds.
    #[cfg(unix)]
    #[test]
    fn what_the_cli_left_running_is_asked_to_end_with_sigterm() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let pid = dir.path().join("left.pid");
        let asked = dir.path().join("asked");
        let (session, _) = stand_in(&format!(
            "perl -e '$SIG{{TERM}} = sub {{ open(my $f, \">\", $ARGV[1]); close($f); exit 0 }}; open(my $p, \">\", $ARGV[0]); print $p $$; close($p); sleep 1 while 1' '{pid}' '{asked}' &\nwhile [ ! -s '{pid}' ]; do sleep 0.01; done\nread -r first\nread -r turn\nexit 0\n",
            pid = pid.display(),
            asked = asked.display()
        ));

        assert!(
            session.group_ended,
            "the group was left for the quit to end"
        );
        let left = std::fs::read_to_string(&pid)
            .ok()
            .and_then(|written| written.trim().parse().ok())
            .and_then(rustix::process::Pid::from_raw)
            .expect("the stand-in wrote the pid of what it left running");
        let deadline = Instant::now() + Duration::from_secs(20);
        while rustix::process::test_kill_process(left).is_ok() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            rustix::process::test_kill_process(left).is_err(),
            "what the CLI left running outlived the CLI's end"
        );
        assert!(asked.exists(), "what the CLI left was killed unasked");
        drop(session);
    }

    /// Closing the CLI's standard input is how it is asked to leave, and a
    /// CLI that does leaves on its own rather than being killed, with time to
    /// write out the session `--resume` reads.
    #[cfg(unix)]
    #[test]
    fn a_closing_session_lets_the_cli_see_its_input_end_and_leave() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let read = dir.path().join("read");
        let left = dir.path().join("left");
        let (mut session, _script) = started(&format!(
            "read -r first\nread -r turn\n: > '{read}'\nwhile read -r line; do :; done\n: > '{left}'\nexit 0\n",
            read = read.display(),
            left = left.display()
        ));
        session
            .send("list the files", &[])
            .expect("the stand-in takes a turn");
        let started = Instant::now();
        while !read.exists() {
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "the stand-in never read the turn"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        drop(session);

        assert!(left.exists(), "the CLI was killed before its input ended");
    }

    /// The CLI starts each shell command in a session of its own, outside
    /// its group, and ends those itself when it is asked to leave with
    /// SIGTERM. A CLI busy with a turn does not leave when its input ends,
    /// so a closing session asks it that way before anything kills it: a
    /// SIGKILL gives it no way to end what it started, and what is outside
    /// its group nothing else ends.
    #[cfg(unix)]
    #[test]
    fn a_closing_session_asks_a_busy_cli_to_end_what_it_started_outside_its_group() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let pid = dir.path().join("detached.pid");
        let (session, _script) = started(&format!(
            "trap 'kill -TERM -$(cat '{pid}'); exit 143' TERM\nperl -e 'use POSIX; setsid(); exec \"sleep\", \"77121\"' &\necho $! > '{pid}'\nread -r first\nwhile :; do sleep 1; done\n",
            pid = pid.display()
        ));
        let detached = written_pid(&pid);

        drop(session);

        let deadline = Instant::now() + PATIENCE;
        while rustix::process::test_kill_process(detached).is_ok() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !outlived(detached),
            "what the CLI started outside its group outlived the closed session"
        );
    }

    /// A CLI deaf to SIGTERM as well as to the end of its input is killed
    /// once [`TEARDOWN`] has passed, so a closing session is bounded still.
    #[cfg(unix)]
    #[test]
    fn a_closing_session_kills_a_cli_that_ignores_sigterm_once_its_teardown_is_over() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let pid = dir.path().join("cli.pid");
        let (session, _script) = started(&format!(
            "trap '' TERM\necho $$ > '{pid}'\nread -r first\nwhile :; do sleep 1; done\n",
            pid = pid.display()
        ));
        let cli = written_pid(&pid);

        let closing = Instant::now();
        drop(session);
        let closed = closing.elapsed();

        assert!(
            !outlived(cli),
            "the CLI that ignored SIGTERM outlived the session"
        );
        assert!(
            closed >= GOODBYE + TEARDOWN,
            "the CLI was killed {closed:?} after the close, before its teardown was over"
        );
    }

    /// The pid a stand-in wrote to `path`, waited for.
    #[cfg(unix)]
    fn written_pid(path: &Path) -> rustix::process::Pid {
        let started = Instant::now();
        loop {
            let written = std::fs::read_to_string(path)
                .ok()
                .and_then(|written| written.trim().parse().ok())
                .and_then(rustix::process::Pid::from_raw);
            if let Some(pid) = written {
                return pid;
            }
            assert!(
                started.elapsed() < PATIENCE,
                "the stand-in never wrote {}",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A CLI that closes its output and stays is stopped by a drain, which
    /// asks it to leave with SIGTERM before it kills it, so that what it
    /// started outside its group is ended by the CLI on its way out; and it
    /// is still reported as the CLI that stayed, not as one stopped from
    /// outside that the session carries on from.
    #[cfg(unix)]
    #[test]
    fn a_cli_that_closes_its_output_and_stays_is_asked_to_end_what_it_started_before_it_is_killed()
    {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let pid = dir.path().join("detached.pid");
        let (session, events) = stand_in(&format!(
            "trap 'kill -TERM -$(cat '{pid}'); exit 143' TERM\nperl -e 'use POSIX; setsid(); exec \"sleep\", \"77122\"' </dev/null >/dev/null 2>&1 &\necho $! > '{pid}'\nread -r first\nexec 1>&-\nwhile :; do sleep 1; done\n",
            pid = pid.display()
        ));
        let detached = written_pid(&pid);

        let deadline = Instant::now() + PATIENCE;
        while rustix::process::test_kill_process(detached).is_ok() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let outlived = outlived(detached);
        drop(session);
        assert!(
            !outlived,
            "what the CLI started outside its group outlived the CLI"
        );
        assert!(
            matches!(events.last(), Some(Event::Error { message, fatal: true })
                if message.starts_with("the `claude` CLI closed its output while still running")),
            "{events:#?}"
        );
    }

    /// Something that left the CLI's group cannot be ended with it, so its
    /// hold on the CLI's output is not waited out: the end is reported in the
    /// CLI's words, after what the CLI wrote before it, and nothing else.
    ///
    /// The wait is timed from the stand-in's last instruction rather than
    /// from the spawn: starting a freshly written script takes seconds on a
    /// loaded machine, and that is not the driver's to answer for. On an idle
    /// machine the end is reported 510–520 ms after it, which is [`GOODBYE`]
    /// and the drain's polling. With a `yes` on every core it came more than
    /// two seconds after, so the bound is set against what a driver that
    /// waited would wait on — the detached process, which sleeps for most of
    /// a day — rather than against the idle figure.
    #[cfg(unix)]
    #[test]
    fn a_cli_that_dies_while_something_outside_its_group_holds_its_output_is_reported_ended() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let pid = dir.path().join("detached.pid");
        let gone = dir.path().join("gone");
        let reply = r#"{"type":"assistant","message":{"model":"claude-opus-5","id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"replied first"}]}}"#;
        let (session, events) = stand_in(&format!(
            "perl -e 'setpgrp(0, 0); open(my $f, \">\", $ARGV[0]); print $f $$; close($f); exec \"sleep\", \"77104\"' '{pid}' &\nwhile [ ! -s '{pid}' ]; do sleep 0.01; done\nread -r first\nread -r turn\nprintf '%s\\n' '{reply}'\necho 'fell over' >&2\ntouch '{gone}'\nexit 1\n",
            pid = pid.display(),
            gone = gone.display()
        ));
        let took = std::fs::metadata(&gone)
            .and_then(|written| written.modified())
            .ok()
            .and_then(|left| std::time::SystemTime::now().duration_since(left).ok())
            .expect("the stand-in marked its last instruction before it left");
        if let Some(detached) = std::fs::read_to_string(&pid)
            .ok()
            .and_then(|written| written.trim().parse().ok())
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process(detached, rustix::process::Signal::KILL);
        }
        drop(session);

        assert!(
            took < Duration::from_secs(20),
            "the end was reported {took:?} after the CLI left"
        );
        assert!(
            events.iter().any(
                |event| matches!(event, Event::AssistantMessage { text, .. } if text == "replied first")
            ),
            "{events:#?}"
        );
        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message })
                if message == "the `claude` session ended with exit status: 1: fell over"),
            "{events:#?}"
        );
    }

    /// Two prompts the CLI sent without a call id are two questions, and an
    /// answer to each reaches the request it was asked by.
    #[cfg(unix)]
    #[test]
    fn two_prompts_with_no_call_id_are_both_answered() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let answers = dir.path().join("answers");
        let ask = |request: &str| {
            format!(
                r#"{{"type":"control_request","request_id":"{request}","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"ls"}}}}}}"#
            )
        };
        let (mut session, _script) = started(&format!(
            "read -r first\nread -r turn\nprintf '%s\\n' '{c1}' '{c2}'\nread -r one\nread -r two\nprintf '%s\\n%s\\n' \"$one\" \"$two\" > '{answers}'\n",
            c1 = ask("c1"),
            c2 = ask("c2"),
            answers = answers.display(),
        ));
        let _ = session.send("list the files", &[]);

        let started = Instant::now();
        let mut asked = Vec::new();
        while asked.len() < 2 {
            assert!(
                started.elapsed() < PATIENCE,
                "the stand-in never asked twice: {asked:?}"
            );
            asked.extend(session.drain().into_iter().filter_map(|event| match event {
                Event::PermissionRequest { id, .. } => Some(id),
                _ => None,
            }));
            std::thread::sleep(Duration::from_millis(5));
        }
        for id in &asked {
            session
                .answer(id, PermissionDecision::Allow, None, &[])
                .expect("each prompt is waiting on its own answer");
        }
        while !session.reported {
            assert!(
                started.elapsed() < PATIENCE,
                "the stand-in never took both answers"
            );
            session.drain();
            std::thread::sleep(Duration::from_millis(5));
        }

        let written =
            std::fs::read_to_string(&answers).expect("the stand-in kept what it was sent");
        assert!(written.contains(r#""request_id":"c1""#), "{written}");
        assert!(written.contains(r#""request_id":"c2""#), "{written}");
    }

    /// What reaches the CLI's output after its end was reported was written
    /// by something that left its group, and is not the CLI's to say.
    #[cfg(unix)]
    #[test]
    fn a_line_written_after_the_end_was_reported_is_not_passed_on() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let at = |name: &str| dir.path().join(name).display().to_string();
        let late = r#"{"type":"assistant","message":{"model":"claude-opus-5","id":"msg_2","type":"message","role":"assistant","content":[{"type":"text","text":"said late"}]}}"#;
        let script = at("late.pl");
        std::fs::write(
            &script,
            format!(
                "setpgrp(0, 0);\n$| = 1;\nopen(my $f, '>', '{pid}'); print $f $$; close($f);\nselect(undef, undef, undef, 0.01) until -e '{go}';\nprint '{late}' . \"\\n\";\nopen(my $g, '>', '{done}'); close($g);\n",
                pid = at("detached.pid"),
                go = at("go"),
                done = at("done"),
            ),
        )
        .expect("the detached writer is written");
        let (mut session, _) = stand_in(&format!(
            "perl '{script}' &\nwhile [ ! -s '{pid}' ]; do sleep 0.01; done\nread -r first\nread -r turn\nexit 1\n",
            pid = at("detached.pid"),
        ));

        std::fs::write(at("go"), "").expect("the writer is told to write");
        let started = Instant::now();
        while !dir.path().join("done").exists() {
            assert!(
                started.elapsed() < PATIENCE,
                "the detached writer never wrote"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut after = Vec::new();
        for _ in 0..40 {
            after.extend(session.drain());
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(session);

        assert!(after.is_empty(), "{after:#?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_that_dies_with_a_prompt_open_leaves_nothing_waiting_on_an_answer() {
        let (mut session, events) = asks_then_leaves(3);

        assert!(
            matches!(events.first(), Some(Event::PermissionRequest { .. })),
            "{events:#?}"
        );
        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message }) if message.contains("crashed")),
            "{events:#?}"
        );
        let waiting = session.waiting.lock().expect("nothing panicked holding it");
        assert!(waiting.is_empty(), "{waiting:?}");
        drop(waiting);
        let said = session
            .answer(
                &ToolCallId::new("toolu_1"),
                PermissionDecision::Allow,
                None,
                &[],
            )
            .expect_err("there is no one left to answer")
            .to_string();
        assert!(said.contains("not waiting on a decision"), "{said}");
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_that_leaves_cleanly_with_a_prompt_open_is_not_reported_as_a_clean_end() {
        let (session, events) = asks_then_leaves(0);

        let said = events
            .iter()
            .find_map(|event| match event {
                Event::Error {
                    message,
                    fatal: true,
                } => Some(message.as_str()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("the end was not a failure: {events:#?}"));
        assert!(said.contains("toolu_1"), "{said}");
        assert!(
            session
                .waiting
                .lock()
                .expect("nothing panicked holding it")
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_that_withdraws_its_prompt_and_leaves_cleanly_ends_cleanly() {
        let request = r#"{"type":"control_request","request_id":"c1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"toolu_1"}}"#;
        let cancel = r#"{"type":"control_cancel_request","request_id":"c1"}"#;
        let result = r#"{"type":"result","subtype":"success","is_error":false,"session_id":"s-9"}"#;
        let (_, events) = stand_in(&format!(
            "read -r first\nread -r turn\nprintf '%s\\n' '{request}' '{cancel}' '{result}'\nexit 0\n"
        ));

        assert!(
            matches!(
                events.as_slice(),
                [
                    Event::PermissionRequest { .. },
                    Event::PermissionWithdrawn { .. },
                    ..,
                    Event::TurnEnded,
                    Event::Notice { message },
                ] if message == "the `claude` session ended."
            ),
            "{events:#?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_answer_to_a_prompt_the_cli_withdrew_is_refused_rather_than_written() {
        let request = r#"{"type":"control_request","request_id":"c1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"toolu_1"}}"#;
        let cancel = r#"{"type":"control_cancel_request","request_id":"c1"}"#;
        let (mut session, _dir) = started(&format!(
            "read -r first\nread -r turn\nprintf '%s\\n' '{request}' '{cancel}'\nexec sleep 300\n"
        ));
        session
            .send("list the files", &[])
            .expect("the turn is queued");
        drained_until(&mut session, |event| {
            matches!(event, Event::PermissionWithdrawn { .. })
        });

        let said = session
            .answer(
                &ToolCallId::new("toolu_1"),
                PermissionDecision::Allow,
                None,
                &[],
            )
            .expect_err("the CLI no longer waits on this call")
            .to_string();

        assert!(said.contains("not waiting on a decision"), "{said}");
        assert!(said.contains("toolu_1"), "{said}");
    }

    /// More than a pipe holds, so a CLI that is not reading cannot take it
    /// all: a pasted log, say.
    #[cfg(unix)]
    fn a_long_paste() -> String {
        "a pasted log line\n".repeat(64 * 1024)
    }

    /// Drains `session` until one of its events is `wanted`, and returns them
    /// all.
    #[cfg(unix)]
    fn drained_until(session: &mut Session, wanted: impl Fn(&Event) -> bool) -> Vec<Event> {
        let started = Instant::now();
        let mut events = Vec::new();
        while !events.iter().any(&wanted) {
            assert!(started.elapsed() < PATIENCE, "it never came: {events:#?}");
            events.extend(session.drain());
            std::thread::sleep(Duration::from_millis(5));
        }
        events
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_that_is_not_reading_does_not_hold_up_whoever_writes_to_it() {
        let (mut session, _dir) = started("exec sleep 300\n");

        let started = Instant::now();
        session
            .send(&a_long_paste(), &[])
            .expect("the turn is queued");
        session.set_mode(Mode::Plan).expect("the request is queued");
        session.set_model("haiku").expect("the request is queued");
        let took = started.elapsed();

        // A write that waited on the CLI would wait until it left, five
        // minutes on; queued, the lines took 105 ms at worst with two
        // whole-workspace test runs sharing the machine.
        assert!(took < Duration::from_secs(10), "writing took {took:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_is_there_where_the_path_leads_to_one_and_not_where_it_leads_to_nothing() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().expect("a scratch directory");
        let file = dir.path().join("there.txt");
        std::fs::write(&file, "x").expect("the temporary directory is writable");
        symlink(&file, dir.path().join("link-to-there")).expect("a link");
        symlink(dir.path().join("gone"), dir.path().join("dangling")).expect("a link");
        let fifo = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo runs");
        assert!(made.success());

        assert_eq!(file_exists(&file), Some(true));
        assert_eq!(file_exists(&dir.path().join("link-to-there")), Some(true));
        assert_eq!(
            file_exists(&dir.path().join("dangling")),
            Some(false),
            "a write through it would create what it leads to"
        );
        assert_eq!(file_exists(&dir.path().join("missing")), Some(false));
        assert_eq!(
            file_exists(dir.path()),
            None,
            "a directory is not a file a write replaces"
        );
        // Looked at, not opened: a FIFO is there and nothing waits on it.
        assert_eq!(file_exists(&fifo), Some(true));
    }

    /// The wiring, not the function: a prompt to write a file that exists says
    /// so, and one for a file that does not says the other thing.
    #[cfg(unix)]
    #[test]
    fn a_write_prompt_over_a_file_that_exists_says_it_is_replaced() {
        let ask = |name: &str| {
            format!(
                r#"{{"type":"control_request","request_id":"w","request":{{"subtype":"can_use_tool","tool_name":"Write","input":{{"file_path":"{name}","content":"x"}},"tool_use_id":"toolu_w"}}}}"#
            )
        };
        let (mut session, dir) = started(&format!(
            "read -r initialize\nprintf '%s\n' '{}'\nprintf '%s\n' '{}'\nexec sleep 30\n",
            ask("here.txt"),
            ask("not-here.txt"),
        ));
        std::fs::write(dir.path().join("here.txt"), "old")
            .expect("the temporary directory is writable");

        let events = drained_until(
            &mut session,
            |event| matches!(event, Event::PermissionRequest { id, .. } if id.as_str() == "toolu_w"),
        );
        let existed = events
            .iter()
            .filter_map(|event| match event {
                Event::PermissionRequest {
                    proposal: Some(proposal),
                    ..
                } => match proposal.action() {
                    niobe_core::Action::Write { path, existed, .. } => {
                        Some((path.clone(), *existed))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(
            existed.first().map(|(path, there)| (path.as_str(), *there)),
            Some(("here.txt", Some(true))),
            "{events:#?}"
        );
    }

    /// The profile says how the account is billed, and the CLI says nothing
    /// until it is given a turn: what the profile says is reported at once.
    #[cfg(unix)]
    #[test]
    fn a_profile_that_names_its_billing_has_it_reported_before_the_first_turn() {
        for billing in [Billing::Metered, Billing::Plan] {
            let (mut session, _dir) = started_with("exec sleep 30\n", move |options| {
                options.billing = Some(billing)
            });

            let events =
                drained_until(&mut session, |event| matches!(event, Event::Billing { .. }));

            assert_eq!(events, [Event::Billing { billing }]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_model_the_cli_refuses_is_reported_as_refused() {
        // `initialize` goes out as the session starts, so the model change is
        // the second request.
        let (mut session, _dir) = started(
            "read -r initialize\nread -r model\nprintf '%s\\n' '{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"niobe-2\",\"error\":\"model refuse is not available\"}}'\nexec sleep 30\n",
        );

        session.set_model("refuse").expect("the request is queued");
        let events = drained_until(&mut session, |event| {
            matches!(event, Event::ModelRefused { .. })
        });

        assert!(
            matches!(events.as_slice(), [.., Event::Error { message, fatal: false }, Event::ModelRefused { .. }]
                if message.contains("model refuse is not available")),
            "{events:#?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_mode_the_cli_refuses_puts_the_session_back_in_the_mode_it_started_in() {
        // Claude Code 2.1.310 answers `set_permission_mode` to `auto` with an
        // error where the plan, the model or fast mode rules auto mode out.
        let (mut session, _dir) = started(
            "read -r initialize\nread -r mode\nprintf '%s\\n' '{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"niobe-2\",\"error\":\"Cannot set permission mode to auto: auto mode is unavailable for your plan\"}}'\nexec sleep 30\n",
        );

        session.set_mode(Mode::Auto).expect("the request is queued");
        let events = drained_until(&mut session, |event| {
            matches!(event, Event::ModeSelected { .. })
        });

        assert!(
            matches!(events.as_slice(), [.., Event::Error { message, fatal: false }, Event::ModeSelected { mode: Mode::Ask }]
                if message.contains("auto mode is unavailable")),
            "{events:#?}"
        );
        assert_eq!(session.next.mode, Mode::Ask);
    }

    #[cfg(unix)]
    #[test]
    fn a_turn_the_cli_does_not_read_in_time_is_said_to_be_waiting() {
        let (mut session, _dir) = started("exec sleep 30\n");
        session.stalled_after = Duration::from_millis(200);

        session
            .send(&a_long_paste(), &[])
            .expect("the turn is queued");
        let events = drained_until(&mut session, |event| {
            matches!(event, Event::Error { fatal: false, .. })
        });

        let said = events
            .iter()
            .filter(|event| matches!(event, Event::Error { .. }))
            .collect::<Vec<_>>();
        assert!(
            matches!(said.as_slice(), [Event::Error { message, fatal: false }]
                if message.contains("has not read the turn")),
            "{events:#?}"
        );
        let later = session.drain();
        assert!(
            !later
                .iter()
                .any(|event| matches!(event, Event::Error { .. })),
            "a stall is said once: {later:#?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_turn_the_cli_leaves_without_reading_is_reported_as_not_sent() {
        let (mut session, _dir) = started("exec sleep 1\n");

        session
            .send(&a_long_paste(), &[])
            .expect("the turn is queued");
        let events = drained_until(
            &mut session,
            |event| matches!(event, Event::Error { message, .. } if message.contains("could not be sent")),
        );

        assert!(
            events.iter().any(|event| matches!(event,
                Event::Error { message, fatal: false }
                    if message.starts_with("the turn could not be sent to the `claude` session"))),
            "{events:#?}"
        );
    }

    #[test]
    fn the_spawn_line_carries_the_mode_and_the_budget_the_session_runs_under() {
        let mut options = options();
        options.mode = Mode::Plan;
        options.budget_usd = Some(0.5);

        let argv = options.argv();

        let mode = argv
            .iter()
            .position(|a| a == "--permission-mode")
            .expect("the mode");
        assert_eq!(argv[mode + 1], "plan");
        let budget = argv
            .iter()
            .position(|a| a == "--max-budget-usd")
            .expect("the budget");
        assert_eq!(argv[budget + 1], "0.5");
    }

    #[test]
    fn a_session_with_no_budget_passes_no_budget_flag() {
        assert!(!options().argv().iter().any(|a| a == "--max-budget-usd"));
    }

    #[test]
    fn every_mode_the_shell_offers_is_spelt_the_way_the_cli_takes_it() {
        // The CLI accepts `acceptEdits`, `auto`, `bypassPermissions`,
        // `default`, `dontAsk` and `plan`; these three are the ones Niobe
        // models, and it never sends a spelling the CLI would refuse.
        assert_eq!(spelt(Mode::Plan), "plan");
        assert_eq!(spelt(Mode::Ask), "default");
        assert_eq!(spelt(Mode::Auto), "auto");
    }

    #[test]
    fn changing_the_mode_and_the_model_are_requests_the_cli_answers_by_id() {
        let mode = control_request(
            "niobe-1",
            serde_json::json!({
                "subtype": "set_permission_mode",
                "mode": spelt(Mode::Plan),
            }),
        );
        let model = control_request(
            "niobe-2",
            serde_json::json!({
                "subtype": "set_model",
                "model": "haiku",
            }),
        );

        assert_eq!(
            mode,
            serde_json::json!({
                "type": "control_request",
                "request_id": "niobe-1",
                "request": { "subtype": "set_permission_mode", "mode": "plan" },
            })
        );
        assert_eq!(model["request"]["model"], "haiku");
        assert_eq!(model["request_id"], "niobe-2");
    }

    #[test]
    fn each_prompt_is_sent_with_a_random_uuid_of_its_own() {
        let first = prompt_id();
        let second = prompt_id();

        assert_ne!(first, second);
        for id in [&first, &second] {
            let groups: Vec<&str> = id.split('-').collect();
            assert_eq!(
                groups.iter().map(|group| group.len()).collect::<Vec<_>>(),
                [8, 4, 4, 4, 12],
                "{id}"
            );
            assert!(groups[2].starts_with('4'), "a version 4 UUID: {id}");
            assert!(
                matches!(groups[3].chars().next(), Some('8' | '9' | 'a' | 'b')),
                "the RFC 4122 variant: {id}"
            );
        }
    }

    #[test]
    fn a_prompt_is_named_by_its_first_line_cut_short() {
        assert_eq!(
            label_of("  fix the parser\nand the tests"),
            "fix the parser"
        );
        let long = "x".repeat(SENT_LABEL + 5);
        assert_eq!(label_of(&long), format!("{}…", "x".repeat(SENT_LABEL)));
    }

    /// What the stand-in `claude` found `CLAUDE_CODE_DISABLE_CRON` set to as
    /// it started under the options `configure` leaves.
    #[cfg(unix)]
    fn scheduler_switch(configure: impl FnOnce(&mut Options)) -> String {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let seen = scratch.path().join("seen");
        let (session, _dir) = started_with(
            &format!(
                "printf '%s' \"$CLAUDE_CODE_DISABLE_CRON\" > '{seen}.part'\n\
                 mv '{seen}.part' '{seen}'\nread -r rest\n",
                seen = seen.display()
            ),
            configure,
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while !seen.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(session);
        std::fs::read_to_string(&seen).expect("the stand-in wrote what it was started with")
    }

    /// [`scheduler_switch`] for a CLI whose profile sets the switch to `0`,
    /// with the options `configure` leaves.
    ///
    /// The profile always sets it, so that what the stand-in finds is known
    /// whatever the environment the test runs in holds — a Niobe session
    /// hands its own commands `CLAUDE_CODE_DISABLE_CRON=1` — and reads `1`
    /// only where the driver forced it over the profile's `0`.
    #[cfg(unix)]
    fn scheduler_under(configure: impl FnOnce(&mut Options)) -> String {
        scheduler_switch(|options| {
            options
                .env
                .insert("CLAUDE_CODE_DISABLE_CRON".to_owned(), "0".to_owned());
            configure(options);
        })
    }

    /// The CLI rereads `.claude/scheduled_tasks.json` while it runs and fires
    /// each task in it as a turn nobody typed, so a task a pull or a checkout
    /// brings in mid-session would fire unasked: unless the operator let it
    /// schedule, every CLI starts with its scheduler off, trusted or not, and
    /// whatever the profile set.
    #[cfg(unix)]
    #[test]
    fn a_cli_starts_with_its_scheduler_off_unless_the_operator_let_it_schedule() {
        for project_settings in [true, false] {
            assert_eq!(
                scheduler_under(|options| options.project_settings = project_settings),
                "1",
                "project settings {project_settings}"
            );
        }
    }

    /// The CLI reads the repository's scheduled tasks whatever
    /// `--setting-sources` says, so a CLI started without the repository's
    /// settings has its scheduler off even where the operator let it
    /// schedule.
    #[cfg(unix)]
    #[test]
    fn a_cli_the_operator_let_schedule_has_it_off_while_the_repositorys_settings_are_withheld() {
        assert_eq!(
            scheduler_under(|options| {
                options.scheduled_tasks = true;
                options.project_settings = false;
            }),
            "1"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_the_operator_let_schedule_on_trusted_settings_has_it_as_the_profile_does() {
        assert_eq!(
            scheduler_under(|options| options.scheduled_tasks = true),
            "0"
        );
    }

    /// A stand-in that answers as Claude Code 2.1.309 did: a dry run that
    /// says the file can go back, then the rewind itself.
    #[cfg(unix)]
    #[test]
    fn a_rewind_asks_a_dry_run_then_puts_the_files_back_before_the_prompt_named() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let seen = scratch.path().join("seen");
        let (mut session, _dir) = started(&format!(
            r#"read -r init
read -r turn
printf '%s\n' "$CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING" "$turn" > '{seen}'
read -r dry
printf '%s\n' "$dry" >> '{seen}'
id=$(printf '%s' "$dry" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
printf '%s\n' '{{"type":"control_response","response":{{"subtype":"success","request_id":"'"$id"'","response":{{"canRewind":true,"filesChanged":["'"$(dirname "$0")"'/stats.py"],"insertions":0,"deletions":2}}}}}}'
read -r real
printf '%s\n' "$real" >> '{seen}'
id=$(printf '%s' "$real" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
printf '%s\n' '{{"type":"control_response","response":{{"subtype":"success","request_id":"'"$id"'","response":{{"canRewind":true}}}}}}'
read -r rest
"#,
            seen = seen.display()
        ));

        session
            .send("make mean() return 0", &[])
            .expect("the stand-in is reading");
        session.rewind(0).expect("a prompt was sent");
        let events = drained_until(&mut session, |event| matches!(event, Event::Notice { .. }));

        let notice = events.iter().find_map(|event| match event {
            Event::Notice { message } => Some(message.as_str()),
            _ => None,
        });
        assert_eq!(
            notice,
            Some(
                "Files put back as they were before \"make mean() return 0\": stats.py \
                 (+0 −2). What a shell command changed in a file the agent's edit tools never \
                 touched is not kept by the CLI and stays as it is. The conversation keeps \
                 everything said since."
            )
        );
        let seen = std::fs::read_to_string(&seen).expect("the stand-in kept what it read");
        let lines: Vec<&str> = seen.lines().collect();
        assert_eq!(lines[0], "1", "the CLI is started keeping the files");
        let line = |at: usize| -> serde_json::Value {
            serde_json::from_str(lines[at]).expect("a line of the protocol")
        };
        let prompt = line(1)["uuid"].clone();
        assert!(prompt.is_string(), "{}", lines[1]);
        for (at, dry_run) in [(2, true), (3, false)] {
            assert_eq!(line(at)["request"]["subtype"], "rewind_files");
            assert_eq!(line(at)["request"]["user_message_id"], prompt);
            assert_eq!(line(at)["request"]["dry_run"], dry_run);
        }
    }

    /// A stand-in that answers a side question as Claude Code 2.1.358 was
    /// recorded answering one against a stand-in API: a progress line, then
    /// the answer, which is the operator's question and the model's words and
    /// nothing of the conversation, and owes for its request until a bill.
    #[cfg(unix)]
    #[test]
    fn a_side_question_is_asked_with_its_history_and_answered_beside_the_conversation() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let seen = scratch.path().join("seen");
        let (mut session, _dir) = started(&format!(
            r#"read -r init
read -r asked
printf '%s\n' "$asked" > '{seen}'
id=$(printf '%s' "$asked" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
printf '%s\n' '{{"type":"system","subtype":"control_request_progress","request_id":"'"$id"'","status":"started"}}'
printf '%s\n' '{{"type":"control_response","response":{{"subtype":"success","request_id":"'"$id"'","response":{{"response":"It is in src/lib.rs.","synthetic":false}}}}}}'
read -r again
id=$(printf '%s' "$again" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
printf '%s\n' '{{"type":"control_response","response":{{"subtype":"success","request_id":"'"$id"'","response":{{"response":"(No answer available for this side question.)","synthetic":true}}}}}}'
read -r rest
"#,
            seen = seen.display()
        ));
        let history = [("Which crate?".to_owned(), "niobe-core.".to_owned())];
        session
            .side_question("Where is the fold?", &history)
            .expect("the stand-in is reading");
        let events = drained_until(&mut session, |event| {
            matches!(event, Event::SideAnswered { .. })
        });
        let answered: Vec<&Event> = events
            .iter()
            .filter(|event| matches!(event, Event::SideAnswered { .. }))
            .collect();
        assert_eq!(
            answered,
            [&Event::SideAnswered {
                question: "Where is the fold?".to_owned(),
                answer: niobe_core::event::SideAnswer::Said("It is in src/lib.rs.".to_owned()),
            }]
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Usage(usage) if usage.cost_usd.is_none())),
            "the request is owed for until a bill holds it: {events:?}"
        );
        let asked: serde_json::Value = serde_json::from_str(
            std::fs::read_to_string(&seen)
                .expect("the stand-in kept what it read")
                .trim(),
        )
        .expect("a line of the protocol");
        assert_eq!(asked["request"]["subtype"], "side_question");
        assert_eq!(asked["request"]["question"], "Where is the fold?");
        assert_eq!(
            asked["request"]["history"],
            serde_json::json!([{ "question": "Which crate?", "response": "niobe-core." }])
        );

        session
            .side_question("And why?", &[])
            .expect("the stand-in is reading");
        let events = drained_until(&mut session, |event| {
            matches!(event, Event::SideAnswered { .. })
        });
        assert!(events.contains(&Event::SideAnswered {
            question: "And why?".to_owned(),
            answer: niobe_core::event::SideAnswer::Unanswered(
                "(No answer available for this side question.)".to_owned()
            ),
        }));
    }

    /// A stand-in that answers a stop as Claude Code 2.1.333 was recorded
    /// answering one asked with `cancel_queued`: the prompt sent while the
    /// turn ran is cancelled before the interrupt is answered, rather than
    /// started as the next turn once the stopped one ends.
    #[cfg(unix)]
    #[test]
    fn a_stop_withdraws_the_prompts_queued_behind_the_turn() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let seen = scratch.path().join("seen");
        let (mut session, _dir) = started(&format!(
            r#"read -r init
said() {{ printf '{{"type":"command_lifecycle","command_uuid":"%s","state":"%s"}}\n' "$1" "$2"; }}
uuid() {{ printf '%s' "$1" | sed 's/.*"uuid":"\([^"]*\)".*/\1/'; }}
read -r first
a=$(uuid "$first")
said "$a" queued
said "$a" started
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"s-1","model":"opus-5"}}'
read -r second
b=$(uuid "$second")
said "$b" queued
read -r stop
printf '%s\n' "$stop" > '{seen}'
id=$(printf '%s' "$stop" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
said "$b" cancelled
printf '%s\n' '{{"type":"control_response","response":{{"subtype":"success","request_id":"'"$id"'","response":{{"still_queued":[],"cancelled":["'"$b"'"]}}}}}}'
printf '%s\n' '{{"type":"user","message":{{"role":"user","content":[{{"type":"text","text":"[Request interrupted by user for tool use]"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_tools","queued_turn_count":0}}'
said "$a" cancelled
read -r rest
"#,
            seen = seen.display()
        ));

        session
            .send("run the slow test", &[])
            .expect("the stand-in is reading");
        drained_until(&mut session, |event| matches!(event, Event::SessionMeta(_)));
        session
            .send("then the fast one", &[])
            .expect("the stand-in is reading");
        session.interrupt().expect("the stand-in is reading");
        let events = drained_until(&mut session, |event| matches!(event, Event::TurnEnded));

        let stop: serde_json::Value = serde_json::from_str(
            std::fs::read_to_string(&seen)
                .expect("the stand-in kept the stop")
                .trim_end(),
        )
        .expect("a line of the protocol");
        assert_eq!(stop["request"]["subtype"], "interrupt");
        assert_eq!(stop["request"]["cancel_queued"], true);
        let withdrawn = events
            .iter()
            .filter(|event| matches!(event, Event::PromptWithdrawn))
            .count();
        assert_eq!(withdrawn, 1, "{events:#?}");
        assert!(!events.contains(&Event::TurnFollows), "{events:#?}");
    }

    #[test]
    fn a_rewind_before_a_prompt_never_sent_is_refused() {
        let mut options = options();
        options.binary = PathBuf::from("/bin/echo");
        options.cwd = std::env::temp_dir();
        let mut session = Session::spawn(&options).expect("`/bin/echo` is on every unix");

        let refused = session.rewind(0).expect_err("nothing was sent");

        assert!(refused.to_string().contains("no prompt 1"), "{refused}");
    }

    #[test]
    fn each_request_is_addressed_by_an_id_of_its_own() {
        let mut options = options();
        options.binary = PathBuf::from("/bin/echo");
        options.cwd = std::env::temp_dir();
        let mut session = Session::spawn(&options).expect("`/bin/echo` is on every unix");

        // `/bin/echo` reads nothing, so what matters here is only that two
        // requests are never addressed the same way: an answer to one would
        // otherwise be read as the answer to the other.
        let first = session.next_request_id();
        let second = session.next_request_id();

        assert_ne!(first, second);
        assert!(first.starts_with("niobe-"), "{first}");
    }

    #[test]
    fn a_cut_through_a_character_leaves_the_character_out_rather_than_misreading_it() {
        let mut tail = Tail::default();
        // A run of two-byte characters and then one byte, so the cut at
        // [`SAID`] from the end falls between the two bytes of a character.
        tail.add("é".repeat(SAID).as_bytes());
        tail.add(b"x");

        let said = tail.said();

        let text = said
            .split_once("] ")
            .map(|(_, text)| text)
            .expect("the cut is said");
        assert!(!text.contains('\u{fffd}'), "{said}");
        assert!(text.ends_with("éx"), "{said}");
        assert_eq!(text.len(), SAID - 1, "{said}");
        let written = 2 * SAID + 1;
        // What is left out is what is not shown, the byte of the character the
        // cut went through included.
        assert!(
            said.starts_with(&format!(
                "[the first {} of {written} bytes it wrote are left out]",
                written - text.len()
            )),
            "{}",
            &said[..80]
        );
    }

    #[test]
    fn what_fits_is_kept_whole_with_nothing_said_about_a_cut() {
        let mut tail = Tail::default();
        tail.add(b"Error: not signed in\n");

        assert_eq!(tail.said(), "Error: not signed in");
    }

    #[test]
    fn a_session_that_says_nothing_about_signing_in_is_reported_as_it_stands() {
        assert!(!looks_logged_out(
            "Error: EACCES: permission denied, open '/etc/hosts'"
        ));
        assert!(looks_logged_out("Invalid API key · Please run /login"));
        assert!(looks_logged_out("OAuth token has expired"));
    }
    /// The opening of a turn and its end, as the CLI writes them, for a
    /// stand-in to say once it has read the turn: the conversation is `s-9`,
    /// gated in plan mode.
    #[cfg(unix)]
    const ONE_TURN: &str = r#"printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"plan"}' '{"type":"result","subtype":"success","is_error":false,"session_id":"s-9"}'"#;

    /// Starts a stand-in whose caller carries a session on past a stop
    /// between turns, sends it a turn, and drains it until the turn has ended.
    #[cfg(unix)]
    fn carried_on(body: &str, carry_on: bool) -> (Session, Vec<Event>, tempfile::TempDir) {
        carried_on_under(body, carry_on, &[])
    }

    /// [`carried_on`], under a profile that passes the CLI `args`.
    #[cfg(unix)]
    fn carried_on_under(
        body: &str,
        carry_on: bool,
        args: &[&str],
    ) -> (Session, Vec<Event>, tempfile::TempDir) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a scratch directory");
        let script = dir.path().join("claude");
        std::fs::write(&script, format!("#!/bin/sh\n{body}")).expect("the stand-in is written");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in is made executable");
        let mut options = options();
        options.binary = script;
        options.cwd = dir.path().to_path_buf();
        options.carry_on = carry_on;
        options.args = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut session = spawn_written(&options);
        session
            .send("list the files", &[])
            .expect("the turn is queued");
        let events = drained_until(&mut session, |event| {
            matches!(event, Event::TurnEnded | Event::Error { fatal: true, .. })
        });
        (session, events, dir)
    }

    /// Drains `session` until it has reported its end.
    #[cfg(unix)]
    fn drained_to_the_end(session: &mut Session) -> Vec<Event> {
        let started = Instant::now();
        let mut events = Vec::new();
        while !session.reported {
            assert!(
                started.elapsed() < PATIENCE,
                "the stand-in never ended: {events:#?}"
            );
            events.extend(session.drain());
            std::thread::sleep(Duration::from_millis(5));
        }
        events
    }

    /// A CLI that leaves between turns the way `leave` does, after the
    /// operator asked for another model, and what its end said.
    #[cfg(unix)]
    fn stopped_between_turns(leave: &str) -> (Session, Vec<Event>) {
        let (mut session, _, _dir) = carried_on(
            &format!("read -r initialize\nread -r turn\n{ONE_TURN}\nread -r model\n{leave}\n"),
            true,
        );
        session.set_model("haiku").expect("the request is queued");
        let events = drained_to_the_end(&mut session);
        (session, events)
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_stopped_between_turns_is_a_notice_and_carries_on_with_its_conversation() {
        // The way Node leaves on a SIGTERM it handles: an exit status of its
        // own, 128 and the signal's number, rather than death by the signal.
        let (session, events) = stopped_between_turns("exit 143");

        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { fatal: true, .. })),
            "{events:#?}"
        );
        assert!(
            matches!(events.last(), Some(Event::Notice { message })
                if message == "the `claude` CLI was stopped by SIGTERM (exit status 143) while no turn was running. The conversation is kept: the next prompt starts the CLI again on it."),
            "{events:#?}"
        );
        let next = session.next().expect("the session can carry on");
        assert_eq!(next.resume.as_deref(), Some("s-9"));
        assert_eq!(next.mode, Mode::Plan);
        assert_eq!(next.model.as_deref(), Some("haiku"));
        assert!(next.spent.is_empty(), "the spend is the caller's to read");
    }

    /// The effort the operator picks is sent to the CLI as its `/effort`
    /// command, which sets it for the process that reads it; the CLI started
    /// again would otherwise start at the effort the session began with.
    #[cfg(unix)]
    #[test]
    fn an_effort_chosen_in_the_session_is_the_one_a_cli_started_again_starts_at() {
        let (mut session, _, _dir) = carried_on(
            &format!(
                "read -r initialize\nread -r turn\n{ONE_TURN}\nread -r effort\n{ONE_TURN}\nexit 143\n"
            ),
            true,
        );
        session
            .send("/effort low", &[])
            .expect("the line is queued");
        drained_to_the_end(&mut session);

        let next = session.next().expect("the session can carry on");
        assert_eq!(next.effort, Some(Effort::Level("low".to_owned())));
    }

    /// `/effort auto` puts the CLI back on the model's own default, which
    /// no `--effort` names: a CLI started again after it is started with
    /// none, rather than at the level picked before it.
    #[cfg(unix)]
    #[test]
    fn an_effort_put_back_on_auto_is_not_the_one_a_cli_started_again_starts_at() {
        let (mut session, _, _dir) = carried_on(
            &format!(
                "read -r initialize\nread -r turn\n{ONE_TURN}\nread -r effort\n{ONE_TURN}\nread -r effort\n{ONE_TURN}\nexit 143\n"
            ),
            true,
        );
        session
            .send("/effort max", &[])
            .expect("the line is queued");
        drained_until(&mut session, |event| matches!(event, Event::TurnEnded));
        session
            .send("/effort auto", &[])
            .expect("the line is queued");
        drained_to_the_end(&mut session);

        let next = session.next().expect("the session can carry on");
        assert_eq!(next.effort, Some(Effort::ModelDefault));
        assert_eq!(taken(&next.argv(), "--effort"), None);
    }

    /// The profile's own `--effort` is not the model's default either: a CLI
    /// started again after `/effort auto` is started with neither the level
    /// picked before it nor the one the profile names.
    #[cfg(unix)]
    #[test]
    fn an_effort_put_back_on_auto_is_not_the_profiles_either() {
        let (mut session, _, _dir) = carried_on_under(
            &format!(
                "read -r initialize\nread -r turn\n{ONE_TURN}\nread -r effort\n{ONE_TURN}\nread -r effort\n{ONE_TURN}\nexit 143\n"
            ),
            true,
            &["--effort", "high", "--add-dir", "/other"],
        );
        session
            .send("/effort max", &[])
            .expect("the line is queued");
        drained_until(&mut session, |event| matches!(event, Event::TurnEnded));
        session
            .send("/effort auto", &[])
            .expect("the line is queued");
        drained_to_the_end(&mut session);

        let argv = session.next().expect("the session can carry on").argv();
        assert_eq!(taken(&argv, "--effort"), None, "{argv:?}");
        assert_eq!(&argv[argv.len() - 2..], ["--add-dir", "/other"]);
    }

    /// A level picked in the session is passed over the profile's, which is
    /// left out.
    #[cfg(unix)]
    #[test]
    fn an_effort_chosen_in_the_session_is_started_at_over_the_profiles() {
        let (mut session, _, _dir) = carried_on_under(
            &format!(
                "read -r initialize\nread -r turn\n{ONE_TURN}\nread -r effort\n{ONE_TURN}\nexit 143\n"
            ),
            true,
            &["--effort", "high"],
        );
        session
            .send("/effort max", &[])
            .expect("the line is queued");
        drained_to_the_end(&mut session);

        let argv = session.next().expect("the session can carry on").argv();
        assert_eq!(taken(&argv, "--effort"), Some("max"), "{argv:?}");
        assert_eq!(argv.iter().filter(|arg| *arg == "--effort").count(), 1);
    }

    #[test]
    fn only_an_effort_the_cli_takes_is_kept_for_a_cli_started_again() {
        for (prompt, kept) in [
            ("/effort max", Some(Effort::Level("max".to_owned()))),
            ("  /effort xhigh  ", Some(Effort::Level("xhigh".to_owned()))),
            ("/effort auto", Some(Effort::ModelDefault)),
            ("/effort", None),
            ("/effort fast", None),
            ("/effort low please", None),
            ("/efforts low", None),
            ("tell me about /effort low", None),
        ] {
            assert_eq!(effort_set_by(prompt), kept, "{prompt:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_killed_by_a_signal_between_turns_carries_on_too() {
        let (session, events) = stopped_between_turns("kill -TERM $$");

        assert!(
            matches!(events.last(), Some(Event::Notice { message })
                if message.starts_with("the `claude` CLI was stopped by SIGTERM while no turn was running.")),
            "{events:#?}"
        );
        assert!(session.next().is_some());
    }

    /// A CLI started again carries on reading as short every model the one
    /// before it read so, from the reading of the session's first line on:
    /// otherwise its first settlement would read the session's figure as
    /// whole.
    #[cfg(unix)]
    #[test]
    fn a_cli_started_again_reads_as_short_what_the_one_before_it_did() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a scratch directory");
        let script = dir.path().join("claude");
        let body = format!("read -r initialize\nread -r turn\n{BACKGROUND_AGENT}\nkill -TERM $$\n");
        std::fs::write(&script, format!("#!/bin/sh\n{body}")).expect("the stand-in is written");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in is made executable");
        let mut options = options();
        options.binary = script;
        options.cwd = dir.path().to_path_buf();
        options.carry_on = true;
        options.short = BTreeSet::from(["claude-sonnet-5".to_owned()]);
        let mut session = spawn_written(&options);
        session
            .send("list the files", &[])
            .expect("the turn is queued");
        drained_to_the_end(&mut session);

        let next = session.next().expect("the CLI is started again");
        assert_eq!(next.short, BTreeSet::from(["claude-sonnet-5".to_owned()]));
    }

    /// A turn that launches a sub-agent in the background and ends while it
    /// works, as the CLI writes it: the `Agent` call, its result saying the
    /// agent was launched, and the turn's end.
    #[cfg(unix)]
    const BACKGROUND_AGENT: &str = r#"printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_bg","name":"Agent","input":{"subagent_type":"deep-reasoner","description":"Review catalog/fetch.py","prompt":"Review catalog/fetch.py for bugs."}}]}}' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_bg","content":[{"type":"text","text":"Async agent launched successfully."}]}]},"tool_use_result":{"isAsync":true,"status":"async_launched","agentId":"a1","description":"Review catalog/fetch.py"}}' '{"type":"result","subtype":"success","is_error":false,"session_id":"s-9"}'"#;

    /// A sub-agent the CLI ran in the background runs inside it, and ends
    /// with it: it will send no word of its end, so the session
    /// is told it was cancelled before it is told the CLI carries on.
    #[cfg(unix)]
    #[test]
    fn a_cli_stopped_between_turns_cancels_the_agents_it_left_running() {
        let (mut session, mut events, _dir) = carried_on(
            &format!("read -r initialize\nread -r turn\n{BACKGROUND_AGENT}\nkill -TERM $$\n"),
            true,
        );
        events.extend(drained_to_the_end(&mut session));

        let exits: Vec<&Event> = events
            .iter()
            .filter(|event| matches!(event, Event::AgentExit { .. }))
            .collect();
        assert_eq!(
            exits,
            [&Event::AgentExit {
                id: "toolu_bg".into(),
                outcome: AgentOutcome::Cancelled,
            }],
            "{events:#?}"
        );
        assert!(
            matches!(events.last(), Some(Event::Notice { .. })),
            "{events:#?}"
        );
        let state = niobe_core::session::SessionState::replay(&events);
        assert!(state.running_agents().is_empty(), "{events:#?}");
        assert!(session.next().is_some());
    }

    /// A CLI stopped between turns took with it whatever no bill of its had
    /// reached — the background agent's work, a guess at the next prompt —
    /// and the CLI started again bills from the totals it restores, so the
    /// session is told the process ended, after the agents it cancelled and
    /// before the notice, however the signal stopped it. A session that ends
    /// instead is told so by its end.
    #[cfg(unix)]
    #[test]
    fn a_cli_stopped_between_turns_says_its_process_ended() {
        for leave in ["kill -TERM $$", "kill -KILL $$"] {
            let (mut session, mut events, _dir) = carried_on(
                &format!("read -r initialize\nread -r turn\n{BACKGROUND_AGENT}\n{leave}\n"),
                true,
            );
            events.extend(drained_to_the_end(&mut session));

            let ended: Vec<usize> = events
                .iter()
                .enumerate()
                .filter(|(_, event)| **event == Event::ProcessEnded)
                .map(|(at, _)| at)
                .collect();
            assert_eq!(ended, [events.len() - 2], "{leave}: {events:#?}");
            assert!(
                matches!(&events[ended[0] - 1], Event::AgentExit { .. }),
                "{leave}: {events:#?}"
            );
            let state = niobe_core::session::SessionState::replay(&events);
            assert!(state.fatal_error().is_none(), "{leave}: {events:#?}");
        }

        let (mut session, mut events, _dir) = carried_on(
            &format!("read -r initialize\nread -r turn\n{BACKGROUND_AGENT}\nkill -TERM $$\n"),
            false,
        );
        events.extend(drained_to_the_end(&mut session));
        assert!(!events.contains(&Event::ProcessEnded), "{events:#?}");
    }

    /// A turn that moves a shell command to the background and ends while it
    /// runs, in the shapes `background-commands.jsonl` recorded from 2.1.309.
    #[cfg(unix)]
    const BACKGROUND_COMMAND: &str = r#"printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_cmd","name":"Bash","input":{"command":"cargo test","run_in_background":true}}]}}' '{"type":"user","message":{"content":[{"tool_use_id":"toolu_cmd","type":"tool_result","is_error":false,"content":"Command running in background with ID: b1. You will be notified when it completes."}]},"tool_use_result":{"stdout":"","stderr":"","interrupted":false,"isImage":false,"noOutputExpected":false,"backgroundTaskId":"b1"}}' '{"type":"result","subtype":"success","is_error":false,"session_id":"s-9"}'"#;

    /// A CLI stopped with SIGTERM between turns ends the shell commands it
    /// moved to the background on its way out, and leaves with 143, as the
    /// CLI does: no word of the command's end will come, so the session is
    /// told it was stopped with the CLI, and that it has ended, before it is
    /// told the CLI carries on. Told nothing, it would show the command
    /// running for good.
    #[cfg(unix)]
    #[test]
    fn a_cli_stopped_between_turns_ends_the_background_commands_it_left_running() {
        let (mut session, mut events, _dir) = carried_on(
            &format!(
                "trap 'exit 143' TERM\nread -r initialize\nread -r turn\n{BACKGROUND_COMMAND}\nkill -TERM $$\n"
            ),
            true,
        );
        events.extend(drained_to_the_end(&mut session));

        let ended = events
            .iter()
            .position(|event| {
                matches!(event, Event::BackgroundCommandEnded { id, .. } if id.as_str() == "toolu_cmd")
            })
            .expect("the command's end is reported");
        assert!(
            matches!(&events[ended - 1], Event::Notice { message }
                if message == "the background command `cargo test` was stopped with the \
                               `claude` CLI"),
            "{events:#?}"
        );
        assert!(
            matches!(events.last(), Some(Event::Notice { message })
                if message.starts_with("the `claude` CLI was stopped by SIGTERM (exit status 143) while no turn was running.")),
            "{events:#?}"
        );
        assert_eq!(ended, events.len() - 3, "{events:#?}");
        assert_eq!(events[ended + 1], Event::ProcessEnded, "{events:#?}");
        let state = niobe_core::session::SessionState::replay(&events);
        assert!(state.background_commands().is_empty(), "{events:#?}");
        assert!(session.next().is_some());
    }

    /// A CLI killed outright between turns wrote no `cost-state`, so nothing
    /// says whether the CLI started after it restores the transcript's last
    /// one or nothing: what it carries on from is unknown, and its first bill
    /// is its base rather than measured from a record that may not be it. One
    /// that left on the signal wrote its record, which is read as before.
    #[cfg(unix)]
    #[test]
    fn a_cli_killed_outright_between_turns_is_carried_on_with_its_spend_unknown() {
        for (leave, known) in [
            ("trap 'exit 143' TERM\nkill -TERM $$", true),
            ("kill -KILL $$", false),
        ] {
            let (mut session, mut events, _dir) = carried_on(
                &format!("read -r initialize\nread -r turn\n{ONE_TURN}\n{leave}\n"),
                true,
            );
            events.extend(drained_to_the_end(&mut session));

            let next = session.next().expect("the session can carry on");
            assert_eq!(next.spent.is_known(), known, "{leave}: {events:#?}");
            assert_eq!(next.resume.as_deref(), Some("s-9"), "{leave}");
        }
    }

    /// A CLI killed outright between turns ran no way out, and the shell
    /// commands it moved to the background run outside its group, so they
    /// are not said to have stopped with it: the session is told one may
    /// still be running and that nothing will report its end, and stops
    /// showing it as at work, since nothing follows it any more.
    #[cfg(unix)]
    #[test]
    fn a_cli_killed_outright_between_turns_says_its_background_commands_may_still_run() {
        let (mut session, mut events, _dir) = carried_on(
            &format!("read -r initialize\nread -r turn\n{BACKGROUND_COMMAND}\nkill -KILL $$\n"),
            true,
        );
        events.extend(drained_to_the_end(&mut session));

        let ended = events
            .iter()
            .position(|event| {
                matches!(event, Event::BackgroundCommandEnded { id, .. } if id.as_str() == "toolu_cmd")
            })
            .expect("the command is no longer followed");
        assert!(
            matches!(&events[ended - 1], Event::Notice { message }
                if message == "the `claude` CLI was stopped by SIGKILL before it could end the \
                               background command `cargo test`, which may still be running; \
                               nothing will report its end"),
            "{events:#?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Notice { message }
                if message.contains("was stopped with the `claude` CLI"))),
            "{events:#?}"
        );
        assert!(session.next().is_some());
    }

    /// A CLI that leaves of itself, with an exit status of 0, while work it
    /// ran in the background is still going has not ended cleanly: the CLI
    /// ended that work on its way out, and no word of its end can come. Read as a clean end, the session would show it working for good
    /// and `niobe -p` would wait on it for ever.
    #[cfg(unix)]
    #[test]
    fn a_cli_that_exits_cleanly_with_work_in_the_background_ends_the_session_with_that_work() {
        for background in [BACKGROUND_AGENT, BACKGROUND_COMMAND] {
            for carry_on in [false, true] {
                let (mut session, mut events, _dir) = carried_on(
                    &format!("read -r initialize\nread -r turn\n{background}\nexit 0\n"),
                    carry_on,
                );
                events.extend(drained_to_the_end(&mut session));

                assert!(
                    matches!(events.last(), Some(Event::Error { message, fatal: true })
                        if message == "the `claude` session ended while work it ran in the \
                                       background was still going, and said nothing."),
                    "{events:#?}"
                );
                let state = niobe_core::session::SessionState::replay(&events);
                assert!(state.running_agents().is_empty(), "{events:#?}");
                assert!(state.background_commands().is_empty(), "{events:#?}");
                assert!(session.next().is_none());
            }
        }
    }

    /// The CLI starting a turn of its own once the background agent of the
    /// turn before has ended, as Claude Code 2.1.309 was recorded doing in
    /// `tests/fixtures/background-commands.jsonl`: the end, then an `init`
    /// and the main agent answering it, with no prompt sent.
    #[cfg(unix)]
    const TURN_OF_ITS_OWN: &str = r#"printf '%s\n' '{"type":"system","subtype":"task_notification","tool_use_id":"toolu_bg","status":"completed","summary":"fetch.py retries forever on a 404."}' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}' '{"type":"assistant","message":{"model":"claude-sonnet-5","content":[{"type":"text","text":"The review found that fetch.py retries forever on a 404."}]}}'"#;

    /// A turn the CLI started of itself is a turn running like any other:
    /// stopped under it, the CLI took it with it, so the session ends under
    /// that turn rather than carrying on as though nothing were running —
    /// which would leave the turn open on screen with nothing to end it.
    #[cfg(unix)]
    #[test]
    fn a_cli_stopped_while_a_turn_it_started_itself_runs_ends_the_session_under_it() {
        let (mut session, mut events, _dir) = carried_on(
            &format!(
                "read -r initialize\nread -r turn\n{BACKGROUND_AGENT}\n{TURN_OF_ITS_OWN}\nkill -TERM $$\n"
            ),
            true,
        );
        events.extend(drained_to_the_end(&mut session));

        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message })
                if message == "the `claude` session was stopped by SIGTERM and said nothing."),
            "{events:#?}"
        );
        let mut all = vec![Event::UserMessage {
            text: "list the files".to_owned(),
        }];
        all.extend(events);
        let state = niobe_core::session::SessionState::replay(&all);
        assert!(!state.turn_running(), "{all:#?}");
        assert!(session.next().is_none());
    }

    /// The opening of a turn the CLI started of itself as far as the model's
    /// narration of its work: a thinking block with words, the message the
    /// CLI writes before the call the model is still writing.
    #[cfg(unix)]
    const TURN_OF_ITS_OWN_NARRATED: &str = r#"printf '%s\n' '{"type":"system","subtype":"task_notification","tool_use_id":"toolu_bg","status":"completed","summary":"fetch.py retries forever on a 404."}' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}' '{"type":"assistant","message":{"model":"claude-sonnet-5","id":"msg_n","content":[{"type":"thinking","thinking":"Writing the fix for fetch.py next.","signature":"c2ln"}]}}'"#;

    /// The narration opens the turn as the agent's reply or call does: the
    /// fold opens it there, so a CLI stopped under it took that turn with it.
    #[cfg(unix)]
    #[test]
    fn a_cli_stopped_while_a_turn_it_started_itself_has_only_narrated_ends_the_session_under_it() {
        let (mut session, mut events, _dir) = carried_on(
            &format!(
                "read -r initialize\nread -r turn\n{BACKGROUND_AGENT}\n{TURN_OF_ITS_OWN_NARRATED}\nkill -TERM $$\n"
            ),
            true,
        );
        events.extend(drained_to_the_end(&mut session));

        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Narration { agent: None, .. })),
            "{events:#?}"
        );
        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message })
                if message == "the `claude` session was stopped by SIGTERM and said nothing."),
            "{events:#?}"
        );
        let mut all = vec![Event::UserMessage {
            text: "list the files".to_owned(),
        }];
        all.extend(events);
        let state = niobe_core::session::SessionState::replay(&all);
        assert!(!state.turn_running(), "{all:#?}");
        assert!(session.next().is_none());
    }

    /// A turn that launches two sub-agents in the background, the second of
    /// which reports its end before the turn ends where `under_the_turn`,
    /// and after it otherwise.
    #[cfg(unix)]
    fn two_background_agents(under_the_turn: bool) -> String {
        let opened = r#"'{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_bg","name":"Agent","input":{"subagent_type":"deep-reasoner","description":"Review catalog/fetch.py","prompt":"Review it."}},{"type":"tool_use","id":"toolu_done","name":"Agent","input":{"subagent_type":"deep-reasoner","description":"Check the docs","prompt":"Check them."}}]}}' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_bg","content":[{"type":"text","text":"Async agent launched successfully."}]},{"type":"tool_result","tool_use_id":"toolu_done","content":[{"type":"text","text":"Async agent launched successfully."}]}]},"tool_use_result":{"isAsync":true,"status":"async_launched","agentId":"a1","description":"Review"}}'"#;
        let done = r#"'{"type":"system","subtype":"task_notification","tool_use_id":"toolu_done","status":"completed","summary":"The docs are right."}'"#;
        let ended =
            r#"'{"type":"result","subtype":"success","is_error":false,"session_id":"s-9"}'"#;
        match under_the_turn {
            true => format!("printf '%s\\n' {opened} {done} {ended}"),
            false => format!("printf '%s\\n' {opened} {ended} {done}"),
        }
    }

    /// An agent that exited before the stop is not cancelled by it as well:
    /// its exit was already reported, and a second one would be counted
    /// against the agents' figures. It ends between turns, so that the stop
    /// is one between turns too: see the test after this one.
    #[cfg(unix)]
    #[test]
    fn an_agent_that_exited_before_the_stop_is_not_cancelled_by_it() {
        let (mut session, mut events, _dir) = carried_on(
            &format!(
                "read -r initialize\nread -r turn\n{}\nkill -TERM $$\n",
                two_background_agents(false)
            ),
            true,
        );
        events.extend(drained_to_the_end(&mut session));

        let exits: Vec<(String, AgentOutcome)> = events
            .iter()
            .filter_map(|event| match event {
                Event::AgentExit { id, outcome } => Some((id.to_string(), *outcome)),
                _ => None,
            })
            .collect();
        assert_eq!(
            exits,
            [
                ("toolu_done".to_owned(), AgentOutcome::Completed),
                ("toolu_bg".to_owned(), AgentOutcome::Cancelled),
            ],
            "{events:#?}"
        );
        assert!(session.next().is_some());
    }

    /// An agent that ends under a turn after the turn's last request took
    /// such news in is told of in a turn the CLI starts of itself once that
    /// turn ends, which the end says follows: a CLI stopped before that turn
    /// says anything took it with it, and the session ends under it, as it
    /// does under a turn the CLI started of itself that has begun.
    #[cfg(unix)]
    #[test]
    fn a_cli_stopped_before_the_turn_it_owes_on_work_that_ended_under_the_last_ends_the_session() {
        let (mut session, mut events, _dir) = carried_on(
            &format!(
                "read -r initialize\nread -r turn\n{}\nkill -TERM $$\n",
                two_background_agents(true)
            ),
            true,
        );
        events.extend(drained_to_the_end(&mut session));

        assert!(events.contains(&Event::TurnFollows), "{events:#?}");
        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message })
                if message == "the `claude` session was stopped by SIGTERM and said nothing."),
            "{events:#?}"
        );
        assert!(session.next().is_none());
    }

    /// Where the session ends instead of carrying on, its end says for itself
    /// that nothing it ran is running: no exit is made up for an agent.
    #[cfg(unix)]
    #[test]
    fn a_cli_that_ends_the_session_cancels_no_agent_in_its_name() {
        let (mut session, mut events, _dir) = carried_on(
            &format!("read -r initialize\nread -r turn\n{BACKGROUND_AGENT}\nkill -TERM $$\n"),
            false,
        );
        events.extend(drained_to_the_end(&mut session));

        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::AgentExit { .. })),
            "{events:#?}"
        );
        assert!(session.next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_that_fails_between_turns_without_a_signal_still_ends_the_session() {
        let (session, events) = stopped_between_turns("echo broke >&2\nexit 1");

        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message })
                if message == "the `claude` session ended with exit status: 1: broke"),
            "{events:#?}"
        );
        assert!(session.next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_stopped_while_a_turn_runs_ends_the_session_and_names_the_signal() {
        let (session, events, _dir) =
            carried_on("read -r initialize\nread -r turn\nexit 143\n", true);

        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message })
                if message == "the `claude` session was stopped by SIGTERM (exit status 143) and said nothing."),
            "{events:#?}"
        );
        assert!(session.next().is_none());
    }

    /// A prompt sent while a turn runs waits in the CLI's queue, and the
    /// turn's `result` counts it in `queued_turn_count`: the CLI starts it
    /// as the next turn as soon as it has written that end. Stopped then, the
    /// CLI took that turn with it, so the session ends under it rather than
    /// being carried on as though nothing were running.
    #[cfg(unix)]
    #[test]
    fn a_cli_stopped_while_a_queued_prompt_runs_ends_the_session_under_that_turn() {
        let first_ended = r#"printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}' '{"type":"result","subtype":"success","is_error":false,"session_id":"s-9","queued_turn_count":1}'"#;
        let (mut session, _dir) = started_with(
            &format!(
                "read -r initialize\nread -r first\nread -r second\n{first_ended}\nexit 143\n"
            ),
            |options| options.carry_on = true,
        );
        session
            .send("list the files", &[])
            .expect("the turn is queued");
        session
            .send("and count them", &[])
            .expect("the second turn is queued");
        let events = drained_to_the_end(&mut session);

        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::TurnEnded))
                .count(),
            1,
            "{events:#?}"
        );
        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message })
                if message == "the `claude` session was stopped by SIGTERM (exit status 143) and said nothing."),
            "{events:#?}"
        );
        assert!(session.next().is_none());
    }

    /// A prompt the CLI said it queued behind the message it is busy with is
    /// the next turn even where the turn's `result` counts none queued, as a
    /// compaction's does (`queued-prompts.jsonl`): the end says a turn
    /// follows, and a CLI stopped before that turn says anything took it
    /// with it, so the session ends under it rather than carrying on as
    /// though the prompt had been answered.
    #[cfg(unix)]
    #[test]
    fn a_cli_stopped_before_a_prompt_it_held_starts_ends_the_session_under_that_turn() {
        let said = |id: &str, state: &str| {
            format!(r#"{{"type":"command_lifecycle","command_uuid":"{id}","state":"{state}"}}"#)
        };
        let init = r#"{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}"#;
        let ended = r#"{"type":"result","subtype":"success","is_error":false,"session_id":"s-9","queued_turn_count":0}"#;
        let (mut session, _dir) = started_with(
            &format!(
                "read -r initialize\nread -r first\nprintf '%s\\n' '{}' '{}' '{init}'\n\
                 read -r second\nprintf '%s\\n' '{}' '{ended}' '{}'\nkill -TERM $$\n",
                said("a", "queued"),
                said("a", "started"),
                said("p", "queued"),
                said("a", "completed"),
            ),
            |options| options.carry_on = true,
        );
        session
            .send("list the files", &[])
            .expect("the turn is queued");
        let mut events = drained_until(
            &mut session,
            |event| matches!(event, Event::SessionMeta(meta) if meta.backend_session.is_some()),
        );
        session
            .send("plum", &[])
            .expect("the second turn is queued");
        events.extend(drained_to_the_end(&mut session));

        let follows = events
            .iter()
            .position(|event| matches!(event, Event::TurnFollows));
        let last_end = events
            .iter()
            .rposition(|event| matches!(event, Event::TurnEnded));
        assert!(
            matches!((follows, last_end), (Some(follows), Some(end)) if follows < end),
            "{events:#?}"
        );
        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message })
                if message == "the `claude` session was stopped by SIGTERM and said nothing."),
            "{events:#?}"
        );
        assert!(session.next().is_none());
    }

    /// A prompt sent after the reader read the last turn's end, but before
    /// the drain handed that end on, starts a turn of its own: the CLI wrote
    /// the end before the prompt could reach it, so the end neither closed
    /// it nor counted it as queued. Stopped under that turn, the CLI took it
    /// with it, and the session ends under it rather than carrying on as
    /// though nothing were running.
    #[cfg(unix)]
    #[test]
    fn a_prompt_sent_after_the_last_end_was_read_and_before_it_was_drained_runs_a_turn() {
        let first_ended = r#"printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}' '{"type":"result","subtype":"success","is_error":false,"session_id":"s-9","queued_turn_count":0}'"#;
        let second_starts = r#"printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}'"#;
        let (mut session, _dir) = started_with(
            &format!(
                "read -r initialize\nread -r first\n{first_ended}\nread -r second\n{second_starts}\nexit 143\n"
            ),
            |options| options.carry_on = true,
        );
        session
            .send("list the files", &[])
            .expect("the turn is queued");
        // No drain until the reader has read the first turn's end, so the
        // second prompt goes out between the two, every time.
        let started = Instant::now();
        while session.ends_read.load(Ordering::Acquire) == 0 {
            assert!(started.elapsed() < PATIENCE, "the first turn never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        session
            .send("and count them", &[])
            .expect("the second turn is queued");
        let events = drained_to_the_end(&mut session);

        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message })
                if message == "the `claude` session was stopped by SIGTERM (exit status 143) and said nothing."),
            "{events:#?}"
        );
        assert!(session.next().is_none());
    }

    /// The CLI can read a turn, answer it and end it, and the reader count
    /// that end, before the thread that sent the turn runs again — on a
    /// loaded machine it is not run for seconds. That end is the turn's own
    /// and closes it, so a CLI that then exits cleanly left between turns.
    #[cfg(unix)]
    #[test]
    fn a_turn_the_cli_ends_before_its_send_returns_is_closed_by_that_end() {
        let ended = r#"printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}' '{"type":"result","subtype":"success","is_error":false,"session_id":"s-9","queued_turn_count":0}'"#;
        let (mut session, _dir) = started_with(
            &format!("read -r initialize\nread -r turn\n{ended}\nexit 0\n"),
            |_| {},
        );
        let ends_read = Arc::clone(&session.ends_read);
        WHEN_A_TURN_IS_QUEUED.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                let started = Instant::now();
                while ends_read.load(Ordering::Acquire) == 0 {
                    assert!(started.elapsed() < PATIENCE, "the turn never ended");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }));
        });
        let sent = session.send("list the files", &[]);
        WHEN_A_TURN_IS_QUEUED.with(|hook| hook.borrow_mut().take());
        sent.expect("the turn is queued");
        let events = drained_to_the_end(&mut session);

        assert!(
            matches!(events.last(), Some(Event::Notice { message })
                if message == "the `claude` session ended."),
            "{events:#?}"
        );
    }

    /// The count is what says a turn follows, not that two prompts were
    /// sent: a prompt the CLI took into the turn already running is not
    /// queued, and the turn's end, counting none, is the end of both.
    #[cfg(unix)]
    #[test]
    fn a_prompt_taken_into_the_running_turn_leaves_nothing_running_after_its_end() {
        let both_ended = r#"printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}' '{"type":"result","subtype":"success","is_error":false,"session_id":"s-9","queued_turn_count":0}'"#;
        let (mut session, _dir) = started_with(
            &format!(
                "read -r initialize\nread -r first\nread -r second\n{both_ended}\nread -r model\nexit 143\n"
            ),
            |options| options.carry_on = true,
        );
        session
            .send("list the files", &[])
            .expect("the turn is queued");
        session
            .send("and count them", &[])
            .expect("the second turn is queued");
        drained_until(&mut session, |event| matches!(event, Event::TurnEnded));
        session.set_model("haiku").expect("the request is queued");
        let events = drained_to_the_end(&mut session);

        assert!(
            matches!(events.last(), Some(Event::Notice { message })
                if message.starts_with("the `claude` CLI was stopped by SIGTERM (exit status 143) while no turn was running.")),
            "{events:#?}"
        );
        assert!(session.next().is_some());
    }

    /// A CLI that leaves with a turn under way, however quietly, has ended
    /// the session under that turn: nothing will end the turn now, and an
    /// end read as a clean one leaves the shell saying it is working for
    /// ever on a CLI that has gone.
    #[cfg(unix)]
    #[test]
    fn a_cli_that_leaves_cleanly_while_a_turn_runs_ends_the_session_under_the_turn() {
        let init = r#"{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"default"}"#;
        let (mut session, _dir) = started(&format!(
            "read -r initialize\nread -r turn\nprintf '%s\\n' '{init}'\nexit 0\n"
        ));
        session
            .send("list the files", &[])
            .expect("the turn is queued");
        let mut events = vec![Event::UserMessage {
            text: "list the files".to_owned(),
        }];
        events.extend(drained_to_the_end(&mut session));

        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message })
                if message == "the `claude` session ended while a turn was running, and said nothing."),
            "{events:#?}"
        );
        let state = niobe_core::session::SessionState::replay(&events);
        assert!(!state.turn_running(), "{events:#?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_stop_between_turns_ends_the_session_where_nothing_will_start_it_again() {
        let (mut session, mut events, _dir) = carried_on(
            &format!("read -r initialize\nread -r turn\n{ONE_TURN}\nexit 143\n"),
            false,
        );
        events.extend(drained_to_the_end(&mut session));

        assert!(
            matches!(events.last(), Some(Event::Error { fatal: true, message })
                if message == "the `claude` session was stopped by SIGTERM (exit status 143) and said nothing."),
            "{events:#?}"
        );
        assert!(session.next().is_none());
    }

    /// A CLI the profile put in a mode Niobe has no word for, stopped between
    /// turns, with `mode_change` asked of it before the stop.
    #[cfg(unix)]
    fn stopped_in_a_profiles_mode(mode_change: Option<Mode>) -> Options {
        let init = r#"printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"acceptEdits"}' '{"type":"result","subtype":"success","is_error":false,"session_id":"s-9"}'"#;
        let mode = r#"printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"niobe-2"}}'"#;
        let after = match mode_change {
            Some(_) => format!("read -r mode\n{mode}\n"),
            None => String::new(),
        };
        let (mut session, _dir) = started_with(
            &format!("read -r initialize\nread -r turn\n{init}\n{after}kill -TERM $$\n"),
            |options| {
                options.carry_on = true;
                options.args = ["--permission-mode", "acceptEdits"]
                    .map(str::to_owned)
                    .to_vec();
            },
        );
        session
            .send("list the files", &[])
            .expect("the turn is queued");
        drained_until(&mut session, |event| matches!(event, Event::TurnEnded));
        if let Some(mode) = mode_change {
            session.set_mode(mode).expect("the request is queued");
        }
        let events = drained_to_the_end(&mut session);
        session
            .next()
            .unwrap_or_else(|| panic!("the session can carry on: {events:#?}"))
    }

    /// The CLI said it gates calls as `acceptEdits`, which the profile asked
    /// for and Niobe has no mode for: the conversation was in that mode, so
    /// the CLI started again on it is started in it too, rather than in the
    /// mode Niobe started the first one in, which the profile's flag undid.
    #[cfg(unix)]
    #[test]
    fn a_conversation_in_a_mode_niobe_does_not_model_carries_on_in_it() {
        let next = stopped_in_a_profiles_mode(None);

        let argv = next.argv();
        assert_eq!(next.resume.as_deref(), Some("s-9"));
        assert_eq!(
            taken(&argv, "--permission-mode"),
            Some("acceptEdits"),
            "{argv:?}"
        );
    }

    /// Once the operator moves the conversation to a mode Niobe models, that
    /// mode is the one it carries on in, over the profile's.
    #[cfg(unix)]
    #[test]
    fn a_conversation_moved_out_of_the_profiles_mode_carries_on_where_it_was_moved() {
        let next = stopped_in_a_profiles_mode(Some(Mode::Plan));

        let argv = next.argv();
        assert_eq!(taken(&argv, "--permission-mode"), Some("plan"), "{argv:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_model_the_cli_refused_is_not_the_one_it_is_started_again_on() {
        let refused = r#"printf '%s\n' '{"type":"control_response","response":{"subtype":"error","request_id":"niobe-2","error":"model refuse is not available"}}'"#;
        let (mut session, _, _dir) = carried_on(
            &format!(
                "read -r initialize\nread -r turn\n{ONE_TURN}\nread -r model\n{refused}\nexit 143\n"
            ),
            true,
        );
        session.set_model("refuse").expect("the request is queued");
        let events = drained_to_the_end(&mut session);

        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::ModelRefused { .. })),
            "{events:#?}"
        );
        assert_eq!(session.next().expect("it can carry on").model, None);
    }

    /// Two changes asked for before either is answered, both refused: the
    /// model to carry on with is the one before either, which the second was
    /// to go back to only through the first.
    #[cfg(unix)]
    #[test]
    fn two_refused_model_changes_carry_on_with_the_model_before_both() {
        let refused = |id: &str| {
            format!(
                r#"printf '%s\n' '{{"type":"control_response","response":{{"subtype":"error","request_id":"{id}","error":"model is not available"}}}}'"#
            )
        };
        let (mut session, _, _dir) = carried_on(
            &format!(
                "read -r initialize\nread -r turn\n{ONE_TURN}\nread -r first\nread -r second\n{}\n{}\nexit 143\n",
                refused("niobe-2"),
                refused("niobe-3"),
            ),
            true,
        );
        session.set_model("bad-one").expect("the request is queued");
        session.set_model("bad-two").expect("the request is queued");
        drained_to_the_end(&mut session);

        assert_eq!(session.next().expect("it can carry on").model, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_model_change_followed_by_one_taken_carries_on_with_the_one_taken() {
        let refused = r#"printf '%s\n' '{"type":"control_response","response":{"subtype":"error","request_id":"niobe-2","error":"model bad is not available"}}'"#;
        let taken = r#"printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"niobe-3"}}'"#;
        let (mut session, _, _dir) = carried_on(
            &format!(
                "read -r initialize\nread -r turn\n{ONE_TURN}\nread -r first\nread -r second\n{refused}\n{taken}\nexit 143\n"
            ),
            true,
        );
        session.set_model("bad").expect("the request is queued");
        session.set_model("good").expect("the request is queued");
        let events = drained_to_the_end(&mut session);

        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::ModelRefused { .. })),
            "{events:#?}"
        );
        assert_eq!(
            session.next().expect("it can carry on").model.as_deref(),
            Some("good")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_model_change_refused_after_a_taken_one_carries_on_with_the_one_taken() {
        let taken = r#"printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"niobe-2"}}'"#;
        let refused = r#"printf '%s\n' '{"type":"control_response","response":{"subtype":"error","request_id":"niobe-3","error":"model bad is not available"}}'"#;
        let (mut session, _, _dir) = carried_on(
            &format!(
                "read -r initialize\nread -r turn\n{ONE_TURN}\nread -r first\nread -r second\n{taken}\n{refused}\nexit 143\n"
            ),
            true,
        );
        session.set_model("good").expect("the request is queued");
        session.set_model("bad").expect("the request is queued");
        let events = drained_to_the_end(&mut session);

        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::ModelRefused { .. })),
            "{events:#?}"
        );
        assert_eq!(
            session.next().expect("it can carry on").model.as_deref(),
            Some("good")
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_exit_status_past_128_is_read_as_the_signal_it_names_and_others_as_they_stand() {
        use std::os::unix::process::ExitStatusExt;
        let exited = |code: i32| std::process::ExitStatus::from_raw(code << 8);

        assert_eq!(
            how_it_ended(exited(143)),
            "was stopped by SIGTERM (exit status 143)"
        );
        assert_eq!(
            how_it_ended(exited(130)),
            "was stopped by SIGINT (exit status 130)"
        );
        assert_eq!(
            how_it_ended(std::process::ExitStatus::from_raw(9)),
            "was stopped by SIGKILL"
        );
        assert_eq!(how_it_ended(exited(1)), "ended with exit status: 1");
        assert_eq!(how_it_ended(exited(200)), "ended with exit status: 200");
    }
}
