// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Attaching a session to the backend its profile runs.
//!
//! This is the only module that names a bridge. The shell is handed something
//! that implements [`Bridge`] and never learns which one, which is what keeps
//! a second backend a file here rather than a change everywhere.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use niobe_bridge_claude::transcript::{self, TranscriptError};
use niobe_bridge_claude::{Effort, Options, Session, SpawnError, Spent, UnlessConnected};

/// The variable that holds the `claude` CLI's scheduler off, which every CLI
/// is started with but where the operator lets it schedule: named here, the
/// one module that names a bridge, for the config to look for in the
/// settings a repository hands the CLI ([`crate::config::Scheduler`]).
pub use niobe_bridge_claude::NO_SCHEDULER;
use niobe_config::Selected;
use niobe_core::event::{Backend, Event, Mode, PermissionDecision, ToolCallId};
use niobe_core::image::Image;
use niobe_tui::bridge::{Bridge, BridgeError, Detached, Sent};

use crate::commands::SignIn;

/// What a session is attached with, beyond the profile that names the backend.
///
/// Each is decided by the invocation, the config and what a resumed session
/// already recorded, so they travel together rather than as a widening
/// argument list.
#[derive(Debug, Clone, Default)]
pub struct Attach {
    /// The id the backend calls an earlier session by, where one was recorded.
    pub resume: Option<String>,
    /// How tool calls are gated as the backend starts.
    pub mode: Gating,
    /// The most the session may spend, in USD.
    pub budget_usd: Option<f64>,
    /// Whether the backend is asked to title the session from its first
    /// prompt. Only a new session is: one carried on was titled, if it was,
    /// when it began.
    pub title: bool,
    /// Whether a new conversation is asked for terse replies, with
    /// [`TERSE`] appended to the backend's system prompt. A conversation
    /// carried on keeps the prompt it began with.
    pub terse: bool,
    /// Whether a new conversation is asked to state its decisions, with
    /// [`decisions_asked`] appended to the backend's system prompt. A
    /// conversation carried on keeps the prompt it began with.
    pub decisions: bool,
    /// Whether nobody is at a shell to answer the agent, as in a run of
    /// `niobe -p`, which refuses every question the agent puts: its new
    /// conversation is not asked with [`questions_asked`] to put what it
    /// waits on to the operator, since nothing it asked would reach anyone.
    pub unattended: bool,
    /// Whether `logos` is installed, on `PATH`'s absolute entries. Where it
    /// is, a new conversation asked to state its decisions is asked only
    /// unless an MCP server that calls itself `logos` connects as the CLI
    /// starts, whose own instructions ask the agent to record them with its
    /// `decide` tool instead ([`decisions_unless_logos`]).
    pub logos: bool,
    /// The file Niobe keeps for Logos' MCP server, where `logos` is installed
    /// ([`crate::logos::session_file`]): who the agent deciding is and whether
    /// the session asks for decisions, named to every CLI the session starts
    /// in [`crate::logos::SESSION_FILE_VAR`], which the MCP servers it starts
    /// inherit.
    pub logos_file: Option<PathBuf>,
    /// A directory to keep a copy of the backend's stream in, where one was
    /// asked for with [`STREAM_DIR_VAR`] and found fit by [`stream_tap`].
    pub tap: Option<PathBuf>,
    /// Where the agent's cargo output is trimmed through the hook, where the
    /// config says `trim = true`. Unlike [`Attach::terse`] it holds for a
    /// conversation carried on too: the CLI reads its hooks at every start.
    /// Only with [`Attach::launch`], whose copy of the settings the hook is
    /// added to.
    pub trim: Option<crate::trim::Trim>,
    /// Logos' `logos`, which tells the agent of the decisions on each file it
    /// opens, where the config says `hand_decisions = true` and it is
    /// installed. A hook of the settings copy, as [`Attach::trim`] is, and so
    /// only with [`Attach::launch`] and for a conversation carried on too.
    pub hand_decisions: Option<PathBuf>,
    /// This binary and the session's own directory the settings every CLI
    /// it starts is handed are written to, holding the gate that keeps a
    /// running CLI off what a pull or the agent writes into the repository's
    /// settings ([`crate::settings`]). Without it no CLI is started on the
    /// repository's settings, nor trims: a session that would be is refused.
    pub launch: Option<crate::settings::Launch>,
    /// Those of [`crate::settings::HOOKS_OFF_VARS`] niobe was started with,
    /// which the CLI inherits beneath the profile's `env`: either can keep it
    /// from running the gate.
    pub inherited: BTreeMap<String, String>,
    /// Where an administrator's settings are read from to tell whether they
    /// keep the CLI from running the gate; `None` reads where the CLI does
    /// ([`crate::settings::managed_dir`]).
    pub managed: Option<PathBuf>,
    /// The model the operator last chose in the shell under this profile,
    /// which the backend is started on over the profile's own `--model`.
    /// `None` leaves it to the profile and the backend.
    pub model: Option<String>,
    /// The effort level the operator last chose in the shell under this
    /// profile, which the backend is started at over the profile's own
    /// `--effort`. `None` leaves it to the profile and the backend.
    pub effort: Option<String>,
    /// Whether the session is one turn that nothing sends another prompt
    /// after, as `niobe -p`'s is. A CLI stopped between turns is then not
    /// left to be started again by a next prompt that never comes: its end
    /// is the session's, which a run waiting on its background work ends on.
    pub one_turn: bool,
    /// Whether the backend is asked to guess the operator's next prompt once
    /// each turn ends, which only a shell with a composer to offer it in
    /// wants. Unlike [`Attach::title`] it holds for a conversation carried on
    /// too: the CLI is asked at every start.
    pub suggestions: bool,
    /// How the agent's shell commands are measured, and the agent told it
    /// can ask for the figures, where the config leaves `resources` on.
    /// Unlike the words a new conversation is given, the measuring holds
    /// for a conversation carried on too: the CLI reads its environment at
    /// every start.
    pub measure: Option<Measure>,
    /// Whether the CLI loads the settings the repository holds for it —
    /// `.claude/settings.json`, `.claude/settings.local.json`, `.mcp.json` —
    /// which only the operator's agreement to them, or there being none,
    /// allows: see [`crate::config::Loaded::withholds_project_settings`].
    /// Off, the default, starts it on the profile's setting sources less the
    /// repository's two, since a `-p` CLI runs a clone's hooks and servers
    /// without asking, and with its scheduler off whatever
    /// [`Attach::scheduled_tasks`] says, since it fires the tasks a clone
    /// keeps in `.claude/scheduled_tasks.json` whatever those sources. On, a
    /// CLI started again mid-session loads them only where
    /// [`Attach::recheck`] finds them as the session began on them.
    pub project_settings: bool,
    /// Whether the CLI may run its scheduler, which only the user's own
    /// config turns on ([`niobe_config::Config::scheduled_tasks`]), and then
    /// only while [`Attach::project_settings`] holds too
    /// ([`Options::schedules`]). Off, the default, starts the CLI with
    /// `CLAUDE_CODE_DISABLE_CRON=1`, since it rereads the repository's
    /// `.claude/scheduled_tasks.json` while it runs and fires what a pull or
    /// a checkout brings in.
    pub scheduled_tasks: bool,
    /// Asked again each time a CLI is started again within the session, and
    /// each time the backend's sign-in runs, whether what the session began
    /// on may still be loaded: a pull or a checkout since can have changed
    /// the repository's own settings for the CLI, or a file its profile
    /// names.
    pub recheck: Recheck,
}

/// What the repository's config, read again mid-session, lets a CLI started
/// again — or the backend's sign-in — do with what the session began on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rechecked {
    /// Load it all as the session began.
    Go,
    /// Load it without the repository's own settings for the CLI, which
    /// alone differ from what the session began on: what the operator is
    /// told where the CLI loaded them before.
    Withhold(String),
    /// Load nothing: what the session's profile was started with differs
    /// from what the session began on, and only a question in a new session
    /// can put it in force. Why, for the operator.
    Refuse(String),
}

/// The check behind [`Rechecked`].
///
/// A check the binary hands in rather than one made here, since the answer
/// is the config's and the trust record's ([`crate::config`]), which only
/// the binary reads. Asked on the thread that starts the CLI again or runs
/// the sign-in, never on the one that draws, since it reads the
/// repository's files and can wait seconds on `git`.
#[derive(Clone)]
pub struct Recheck(std::sync::Arc<dyn Fn() -> Rechecked + Send + Sync>);

impl Recheck {
    /// The check `answer` makes.
    pub fn new(answer: impl Fn() -> Rechecked + Send + Sync + 'static) -> Self {
        Self(std::sync::Arc::new(answer))
    }

    /// What it answers now.
    fn answer(&self) -> Rechecked {
        (self.0)()
    }
}

/// No check at all, which starts no CLI again and runs no sign-in: a
/// session nobody said how to check is one whose config nobody checked
/// since it began.
impl Default for Recheck {
    fn default() -> Self {
        Self::new(|| Rechecked::Refuse(NOT_RECHECKED.to_owned()))
    }
}

impl std::fmt::Debug for Recheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Recheck")
    }
}

/// Whether the CLI the session runs now loads the repository's own settings:
/// what the first was started with, and off from the moment one is started
/// again without them, never on again within the session.
///
/// Shared with what follows the sources of the CLI running — the Memory
/// view's lookup and the backend's sign-in — each of which reads it as it
/// runs, on a thread of its own.
#[derive(Debug, Clone)]
pub struct ProjectSettings(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl ProjectSettings {
    /// Settings a CLI was started on, or without where `loaded` is off.
    pub fn new(loaded: bool) -> Self {
        Self(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            loaded,
        )))
    }

    /// Whether the CLI running loads them.
    pub fn loaded(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Says a CLI was started again without them.
    pub(crate) fn withheld(&self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Why nothing is started again, where nothing could check the config again.
const NOT_RECHECKED: &str = "nothing could check that what the session runs on of this \
repository's is still what it began on";

/// What a session's CLI is started with so that each shell command the agent
/// runs is measured as it ends, and the agent can read what its work took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measure {
    /// The `niobe` binary, which the CLI runs each command through.
    pub exe: PathBuf,
    /// Where each command's record is appended.
    pub records: PathBuf,
    /// Where the session's latest reading is, for `niobe resources`.
    pub published: PathBuf,
    /// The prefix the CLI would have run commands through without Niobe, as
    /// Niobe's own environment names it, which the wrapper runs each
    /// command through in turn. One the profile's `env` names is taken over
    /// it.
    pub before: Option<String>,
}

/// How a session's tool calls are gated as its backend starts, and whether
/// that gives way to a `--permission-mode` among the profile's own
/// arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gating {
    /// The mode a session starts in where it holds none of its own, which
    /// the profile's flag overrides: the profile is the operator's standing
    /// word on how its sessions run, and a default is nobody's.
    Fallback(Mode),
    /// The session's own mode — the one a conversation carried on was left
    /// in, or the one the operator last chose in the project — over the
    /// profile's flag, as a model chosen in the shell is.
    Own(Mode),
}

impl Gating {
    /// The mode the backend is started in, unless a profile's flag overrides
    /// a [`Gating::Fallback`].
    pub fn mode(self) -> Mode {
        match self {
            Self::Fallback(mode) | Self::Own(mode) => mode,
        }
    }
}

impl Default for Gating {
    /// `ask`, under the profile's flag: a session nothing says anything of —
    /// a run of `niobe -p` among them — is asked about every call no rule
    /// allows, rather than left to the backend to decide.
    fn default() -> Self {
        Self::Fallback(Mode::Ask)
    }
}

/// What every new conversation appends to the backend's system prompt: to
/// speak to the operator rather than of them.
///
/// A repository's instructions and the notes the agent keeps for itself can
/// name the operator in the third person, and the agent then writes of them
/// as "he" or by their name in what it says to them — in its notes between
/// calls above all. Niobe's own words to the agent speak as the operator,
/// in the first person, so they do not teach it that voice too.
pub const ADDRESSED: &str = "Address the person you are working with as \"you\". Do not refer \
    to them in the third person or by name in anything you write to them, including your notes \
    between steps, even where the project's files or your own notes do.";

/// What every new conversation appends to the backend's system prompt: to
/// ask the operator with the CLI's question tool, which shows them the
/// question until they answer it, and to mark any question asked in a reply
/// instead with the marker [`niobe_core::question`] reads them by.
///
/// A question asked in prose is a line the turn moves past; an agent that
/// goes on working, and says later it is still waiting, leaves the operator
/// to find what it waits on far up the transcript. The tool stops the turn
/// until it is answered, so the agent is asked to do first what does not
/// turn on the answer; and to write each question it waits on again, marked,
/// when it says it is still waiting, which keeps the list Niobe reads from
/// the marks the open ones.
pub fn questions_asked() -> String {
    format!(
        "When you need the user to answer or decide something before you can go on with part \
         of the work, first do the work that does not depend on the answer, then ask with the \
         AskUserQuestion tool rather than in your reply. If you do ask the user something in a \
         reply, put each question on a line of its own that begins with `{marker}` followed by \
         the question and the choices you offer, on that one line; when you say you are still \
         waiting on answers, write each question you are waiting on again that way. Do not use \
         `{marker}` for anything else.",
        marker = niobe_core::question::MARKER,
    )
}

/// What a terse conversation appends to the backend's system prompt.
///
/// Prose is what it shortens. Code, commands, paths, errors and security
/// warnings are where a shortened word costs correctness rather than tokens,
/// so they are named as what stays whole.
pub const TERSE: &str = "Keep your replies to the user terse: short sentences, no preamble, no \
    restating the request, and no account of what you are about to do or have just done beyond \
    what the user needs to act on. Keep code, commands, file paths, error messages and security \
    warnings exact and whole; never shorten or paraphrase them.";

/// What a conversation that states its decisions appends to the backend's
/// system prompt, which names the marker [`niobe_core::decision`] reads them
/// by.
///
/// It asks for the choices an engineer would want to know were made — scope
/// above all, since work left out is what a reader of the diff cannot see —
/// and for one line each, so a decision reads as a row of the pane rather
/// than a paragraph of the reply.
pub fn decisions_asked() -> String {
    format!(
        "When you make a choice the user would want to know about — leaving something out of \
         scope, skipping or deferring work, picking one approach over another, or doing \
         something other than what was asked — state it in your reply on a line of its own \
         that begins with `{marker}` followed by one short sentence saying what you decided \
         and why. Do not use `{marker}` for anything else, and do not state routine steps \
         this way.",
        marker = niobe_core::decision::MARKER,
    )
}

/// What a new conversation whose work is measured appends to the backend's
/// system prompt: that it can read what its work has taken, how, and to be
/// sparing with the machine.
///
/// `niobe` itself may not be on the agent's `PATH` — a build run from its
/// own tree, say — so the file the command reads is named as well.
pub fn resources_asked() -> String {
    format!(
        "Niobe, the terminal you run in, measures what your work takes from the machine: the \
         CPU time and memory of your shell commands and of everything they start, and how much \
         the repository has grown on disk. Run `niobe resources` to read the figures so far — \
         before and after a heavy build or test run, say — or read the JSON file \
         `${var}` names where `niobe` is not on the PATH. Be sparing with the machine: build and \
         test what your change touches before everything, one package or one test file before \
         the whole suite, stop the processes you start in the background once you are done \
         with them, and remove large temporary files you made.",
        var = crate::sampler::PUBLISHED_VAR,
    )
}

/// The longest a backend's session, dropped, waits on a CLI that has not
/// left: given its closed input, then SIGTERM, then what is left of its
/// process group and the threads that read it, before it is let go of.
pub const CLOSING: std::time::Duration = niobe_bridge_claude::CLOSING;

/// The environment variable that names a directory to keep a copy of what
/// crosses the `claude` CLI's pipes in, so that a recording is taken from the
/// session as it ran, with no program put in front of the CLI on `PATH`.
pub const STREAM_DIR_VAR: &str = "NIOBE_STREAM_DIR";

/// The directory [`STREAM_DIR_VAR`] names, where it names one that may be
/// written to.
///
/// The files hold the whole conversation, so they are never put where a
/// `git add` could take them: a directory inside the repository at `root` is
/// refused, as is one that is not given as a whole path. It is made where it
/// is not there, readable by the operator alone, and the path handed back is
/// the real one.
pub fn stream_tap(root: &Path, named: Option<OsString>) -> Result<Option<PathBuf>, String> {
    let Some(named) = named.filter(|named| !named.is_empty()) else {
        return Ok(None);
    };
    let path = PathBuf::from(named);
    let shown = path.display();
    if !path.is_absolute() {
        return Err(format!(
            "{STREAM_DIR_VAR} is {shown}, which is not a whole path; name a directory outside the \
             repository"
        ));
    }
    private_dir(&path)
        .map_err(|error| format!("{STREAM_DIR_VAR} is {shown}, which cannot be made: {error}"))?;
    let real = std::fs::canonicalize(&path)
        .map_err(|error| format!("{STREAM_DIR_VAR} is {shown}, which cannot be read: {error}"))?;
    let repository = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if real.starts_with(&repository) {
        return Err(format!(
            "{STREAM_DIR_VAR} is {shown}, which is inside the repository: the stream holds the \
             whole conversation and must not be somewhere it can be committed"
        ));
    }
    Ok(Some(real))
}

/// Makes `directory` and any parent it lacks readable by the operator alone,
/// since what is kept in it holds every prompt and tool output. One that is
/// there keeps its mode: the operator chose it.
#[cfg(unix)]
fn private_dir(directory: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
}

#[cfg(not(unix))]
fn private_dir(directory: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(directory)
}

/// What a session is attached to.
#[derive(Debug)]
pub struct Attachment {
    bridge: Box<dyn Bridge>,
    attached: bool,
    process_groups: Option<Receiver<u32>>,
    /// Names more groups to whatever [`Attachment::take_process_groups`]
    /// went to: see [`Attachment::take_led_groups`].
    led_groups: Option<Sender<u32>>,
    leaders: Option<Receiver<u32>>,
    /// The backend's own sign-in, as the transcript names it and as it is
    /// run, where the backend has one niobe can run.
    sign_in: Option<(String, SignIn)>,
    /// Whether the CLI running loads the repository's own settings, where a
    /// CLI runs.
    project_settings: Option<ProjectSettings>,
    /// Where the copy of the profile's settings the CLI is started on is:
    /// kept for as long as the session, since a CLI started again and the
    /// sign-in are handed it too.
    _copies: Option<std::sync::Arc<crate::settings::Copies>>,
    /// Why the CLI was started without the repository's settings, which were
    /// agreed to: nothing would have kept it off a change to them.
    gate_withheld: Option<String>,
}

/// Where each backend process a session starts is named as it starts: to
/// what ends its process group, and to what reads what its work takes.
#[derive(Debug, Clone)]
struct Leaders {
    groups: Sender<u32>,
    sampled: Sender<u32>,
}

impl Leaders {
    /// Names `leader`, the process a backend just started as; nobody left
    /// listening is no one to tell.
    fn named(&self, leader: u32) {
        let _ = self.groups.send(leader);
        let _ = self.sampled.send(leader);
    }
}

impl Attachment {
    /// Whether a backend is listening, which is what tells the shell that a
    /// prompt has somewhere to go.
    pub fn attached(&self) -> bool {
        self.attached
    }

    /// Where the process group each backend subprocess leads is named, where
    /// one was started: the first is there already, and one more comes each
    /// time the backend is started again within the session. Taken once, by
    /// whatever is to end those groups if the session cannot.
    pub fn take_process_groups(&mut self) -> Option<Receiver<u32>> {
        self.process_groups.take()
    }

    /// Where a process group that a child of a process in a backend
    /// process's group leads — one of the CLI's own commands, never a daemon
    /// one of them started — is named, into what
    /// [`Attachment::take_process_groups`] hands out, for whatever finds
    /// those groups. The backend process is the CLI, or a launcher that runs
    /// it as a child in the group it leads; the `claude` CLI runs each shell
    /// command and hook in a session of its own, outside that group, and a
    /// session killed outright leaves the CLI no way to end them. Taken
    /// once, by what takes the process groups only, since nothing else reads
    /// what it names.
    pub fn take_led_groups(&mut self) -> Option<Sender<u32>> {
        self.led_groups.take()
    }

    /// Where each backend process is named as it starts, the first there
    /// already, for what reads what the agent's work takes from the machine.
    /// Taken once.
    pub fn take_leaders(&mut self) -> Option<Receiver<u32>> {
        self.leaders.take()
    }

    /// Whether the CLI running loads the repository's own settings, as it
    /// stands whenever it is read; nothing where no CLI runs.
    pub fn project_settings(&self) -> Option<ProjectSettings> {
        self.project_settings.clone()
    }

    /// Why the CLI was started without the repository's settings though
    /// they were agreed to, or asked nothing: it would have run no
    /// `ConfigChange` hook, and applied a change to them mid-session.
    pub fn gate_withheld(&self) -> Option<&str> {
        self.gate_withheld.as_deref()
    }

    /// The backend, for the event loop.
    pub fn bridge(&mut self) -> &mut dyn Bridge {
        self.bridge.as_mut()
    }

    /// What the transcript calls the backend's sign-in, where it has one
    /// niobe can run.
    pub fn sign_in_shown(&self) -> Option<&str> {
        self.sign_in.as_ref().map(|(shown, _)| shown.as_str())
    }

    /// The backend's sign-in, for what runs the operator's commands. Taken
    /// once.
    pub fn take_sign_in(&mut self) -> Option<SignIn> {
        self.sign_in.take().map(|(_, sign_in)| sign_in)
    }
}

/// Opens the backend `profile` runs, in the repository at `root`.
///
/// A session under no profile, and one under a profile whose backend has no
/// bridge, is attached to nothing: the shell says so when a prompt is sent,
/// rather than the binary refusing to start over a backend the operator may
/// not have wanted to use. A backend that has a bridge and cannot be started
/// *is* a failure, and is reported before the shell takes the terminal, so
/// that instructions land on a screen the operator can read.
///
/// `with.resume` is the id the backend calls an earlier session by, where one
/// was recorded: Niobe's session id names the recording, and only the CLI's own
/// id can hand its transcript back.
///
/// `config_dir` and `home` are the values of `CLAUDE_CONFIG_DIR` and `HOME`,
/// which say where a resumed session's transcript is.
pub fn attach(
    root: &Path,
    profile: Option<&Selected<'_>>,
    with: &Attach,
    config_dir: Option<OsString>,
    home: Option<OsString>,
) -> Result<Attachment, String> {
    let Some(selected) = profile else {
        return Ok(detached());
    };

    match selected.profile.backend() {
        Backend::Claude => {
            let cli_config = cli_config(Some(selected), config_dir.clone(), home.clone());
            let Start {
                options,
                withheld: gate_withheld,
                gate,
            } = resumed_options(root, selected, with, config_dir, home)?;
            // Asked again only of a CLI that runs on the repository's
            // settings; one started without them is never given them back.
            let recheck = gated(&with.recheck, gate.filter(|_| options.project_settings));
            let running = ProjectSettings::new(options.project_settings);
            let sign_in = claude_sign_in(&options, selected.profile.env(), &running, &recheck);
            let session = Session::spawn(&options).map_err(describe)?;
            let (groups, process_groups) = channel();
            let (sampled, leaders) = channel();
            let led_groups = groups.clone();
            let groups = Leaders { groups, sampled };
            groups.named(session.process_group());
            Ok(Attachment {
                bridge: Box::new(Claude {
                    session,
                    starting: None,
                    settled: Vec::new(),
                    cli_config,
                    root: root.to_path_buf(),
                    groups,
                    recheck,
                    running: running.clone(),
                    reconnects: Reconnects::new(),
                }),
                attached: true,
                process_groups: Some(process_groups),
                led_groups: Some(led_groups),
                leaders: Some(leaders),
                sign_in: Some(sign_in),
                project_settings: Some(running),
                _copies: with.launch.as_ref().map(|launch| launch.copies.clone()),
                gate_withheld,
            })
        }
        // Not implemented yet: neither the `codex` bridge nor the native agent
        // loop spawns anything, so a session under one of them has a profile
        // and no backend. The shell says which it is when a prompt is sent.
        Backend::Codex | Backend::Native => Ok(detached()),
    }
}

/// Whether [`attach`] starts anything for a profile that runs `backend`:
/// only the `claude` bridge spawns its CLI; the others are attached to
/// nothing.
pub fn starts(backend: Backend) -> bool {
    match backend {
        Backend::Claude => true,
        Backend::Codex | Backend::Native => false,
    }
}

/// One session a backend recorded for itself, as the session list shows it.
///
/// The bridge's own type does not leave this module. A session list is drawn
/// from what any backend can say about a session of its own — what it calls
/// it, when it last wrote to it, and what it was asked — and not from what the
/// `claude` CLI happens to write down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    /// The id the backend calls the session by, which is what `--resume`
    /// takes.
    pub id: String,
    /// When the backend last wrote to it, where it could say.
    pub last_at: Option<SystemTime>,
    /// The first thing the operator asked it, where there is one.
    pub first_prompt: Option<String>,
}

/// The file the `claude` CLI reads its own settings out of, in its
/// configuration directory.
const CLI_SETTINGS: &str = "settings.json";

/// The `claude` CLI's own settings file, where that file puts every session on
/// this machine on Bedrock.
///
/// Read because a profile that names no settings file of its own runs under
/// this one whatever its `env` says: the CLI lays its settings' `env` over the
/// environment its process was started with, so a variable a profile cleared
/// is set again by the file. Which is the whole reason a profile can name a
/// settings file at all, and why a listing says which profiles have not.
///
/// One key is read — `env.CLAUDE_CODE_USE_BEDROCK` — and nothing is written.
/// No credential of the CLI's is opened here or anywhere else in Niobe.
///
/// `None` where there is no such file, where it cannot be read, where it is
/// not JSON or where it does not turn Bedrock on: a note nothing substantiates
/// is not a note worth printing.
pub fn bedrock_settings(config_dir: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let dir = transcript::config_dir(config_dir.as_deref(), home.as_deref())?;
    let path = dir.join(CLI_SETTINGS);
    let text = std::fs::read_to_string(&path).ok()?;
    let settings: serde_json::Value = serde_json::from_str(&text).ok()?;
    let set = settings.get("env")?.get("CLAUDE_CODE_USE_BEDROCK")?;
    on(set).then_some(path)
}

/// Whether a value the CLI's settings set a variable to turns it on.
///
/// The CLI reads its settings' `env` as strings, and the way one is turned off
/// there is `"0"` or the empty string — which is also how a settings file
/// clears a variable the settings beneath it set. A value of another JSON type
/// is not one the CLI would take, so nothing is read into it.
fn on(value: &serde_json::Value) -> bool {
    match value.as_str() {
        Some(text) => !text.is_empty() && text != "0",
        None => false,
    }
}

/// Every file the backend `profile` runs gives its agent as memory, for a
/// session at `cwd` started with the repository's own settings for it unless
/// `project_settings` is off, in the order the agent is given them, as the
/// shell lists them.
///
/// Which files those are turns on the setting sources the CLI is started on,
/// read by the one function the start's own flag is written from.
///
/// Only the `claude` CLI loads memory files Niobe knows the rules of; another
/// backend, or a shell with no profile and so no backend, has none to list. The CLI's configuration directory is
/// found as [`transcripts`] finds it, since its auto-memory is kept beside
/// the transcripts.
pub fn memory(
    profile: Option<&niobe_config::Profile>,
    cwd: &Path,
    project_settings: bool,
    config_dir: Option<OsString>,
    home: Option<OsString>,
) -> Vec<niobe_tui::MemoryFile> {
    let Some(profile) = profile.filter(|profile| profile.backend() == Backend::Claude) else {
        return Vec::new();
    };
    let configured = profile
        .env()
        .get(transcript::CONFIG_DIR_VAR)
        .map(OsString::from)
        .or(config_dir);
    let config = transcript::config_dir(configured.as_deref(), home.as_deref());
    let home = home.map(PathBuf::from).filter(|home| home.is_absolute());
    niobe_bridge_claude::memory::sources(&niobe_bridge_claude::memory::Lookup {
        cwd,
        config: config.as_deref(),
        home: home.as_deref(),
        loads: niobe_bridge_claude::SettingSources::of(profile.args(), project_settings),
    })
    .into_iter()
    .map(|source| memory_file(source, cwd, home.as_deref()))
    .collect()
}

/// One of the CLI's memory files, as the shell lists it.
fn memory_file(
    source: niobe_bridge_claude::memory::Source,
    cwd: &Path,
    home: Option<&Path>,
) -> niobe_tui::MemoryFile {
    use niobe_bridge_claude::memory::Scope as Found;
    use niobe_tui::memory::Scope;

    let scope = match source.scope {
        Found::Managed => Scope::Managed,
        Found::User => Scope::User,
        Found::Parent => Scope::Parent,
        Found::Project => Scope::Project,
        Found::Local => Scope::Local,
        Found::Imported => Scope::Imported,
        Found::AutoMemory => Scope::AutoMemory,
        Found::AutoEntry => Scope::AutoEntry,
    };
    let inside = source.path.strip_prefix(cwd).ok();
    let under_home = home.and_then(|home| source.path.strip_prefix(home).ok());
    let path = match (scope, inside, under_home) {
        // Listed under the index that names it, beside which it is kept.
        (Scope::AutoEntry, _, _) => source.path.file_name().map_or_else(
            || source.path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        (_, Some(inside), _) => inside.display().to_string(),
        (_, None, Some(under_home)) => format!("~/{}", under_home.display()),
        (_, None, None) => source.path.display().to_string(),
    };
    // A change is named relative to where the session runs where the file
    // is inside it, as the bridge names it, and absolute otherwise.
    let named = inside.map_or_else(
        || source.path.display().to_string(),
        |inside| inside.display().to_string(),
    );
    // A file the bridge would not read is not handed to an editor either.
    let editable = (source.withheld.is_none()
        && std::fs::symlink_metadata(&source.path).is_ok_and(|meta| meta.file_type().is_file()))
    .then(|| source.path.display().to_string());
    let note = source.withheld.map(withheld_note).or(source.note);
    niobe_tui::MemoryFile {
        scope,
        path,
        named,
        depth: source.depth,
        bytes: source.bytes,
        text: source.text,
        note,
        editable,
    }
}

/// What the Memory view says beside a file the bridge listed and did not
/// read.
fn withheld_note(withheld: niobe_bridge_claude::memory::Withheld) -> String {
    use niobe_bridge_claude::memory::Withheld;
    match withheld {
        Withheld::Private => "not read: where credentials are kept",
        Withheld::Outside => "not read: outside the repository and the CLI's markdown",
    }
    .to_owned()
}

/// Where the `claude` CLI keeps the transcripts of the sessions it has run in
/// `cwd`, from the values of `CLAUDE_CONFIG_DIR` and `HOME`.
///
/// The profile's own environment is read first, because it is the environment
/// the CLI would be started with: a profile that points the binary at another
/// configuration directory points its transcripts there too.
///
/// `None` where nothing says which directory that is, which is a machine with
/// neither variable set.
pub fn transcripts(
    profile: Option<&Selected<'_>>,
    cwd: &Path,
    config_dir: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let config = cli_config(profile, config_dir, home)?;
    Some(transcript::directory(&config, cwd))
}

/// The `claude` CLI's own configuration directory under `profile`, from the
/// values of `CLAUDE_CONFIG_DIR` and `HOME`, read as [`transcripts`] reads
/// them; `None` where nothing says which directory that is.
fn cli_config(
    profile: Option<&Selected<'_>>,
    config_dir: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let configured = profile
        .and_then(|selected| selected.profile.env().get(transcript::CONFIG_DIR_VAR))
        .map(OsString::from)
        .or(config_dir);
    transcript::config_dir(configured.as_deref(), home.as_deref())
}

/// The sessions the `claude` CLI has recorded for `cwd`, newest first.
///
/// A machine that says nothing about where the CLI keeps its state has no such
/// sessions to offer, which is an empty list and not a failure: Niobe's own
/// sessions are still there to list.
pub fn recorded(
    profile: Option<&Selected<'_>>,
    cwd: &Path,
    config_dir: Option<OsString>,
    home: Option<OsString>,
) -> Result<Vec<Recorded>, String> {
    let Some(dir) = transcripts(profile, cwd, config_dir, home) else {
        return Ok(Vec::new());
    };
    let listed = transcript::list(&dir, cwd).map_err(|e| e.to_string())?;
    Ok(listed
        .into_iter()
        .map(|transcript| Recorded {
            id: transcript.id,
            last_at: transcript.last_at,
            first_prompt: transcript.first_prompt,
        })
        .collect())
}

/// Everything one of those sessions says happened, as events, each beside the
/// time the CLI recorded the record it was read from — `None` where that
/// record carries none, or for what the reader says itself.
///
/// The transcript is read and nothing is written back: the CLI's store stays
/// the CLI's, and the id is handed to its own `--resume` to carry the
/// conversation on.
pub fn history(
    profile: Option<&Selected<'_>>,
    cwd: &Path,
    session: &str,
    config_dir: Option<OsString>,
    home: Option<OsString>,
) -> Result<Vec<(Event, Option<SystemTime>)>, String> {
    let dir = transcripts(profile, cwd, config_dir, home).ok_or_else(|| {
        format!(
            "cannot look for claude session {session}: neither {} nor HOME says where the \
             claude CLI keeps its sessions",
            transcript::CONFIG_DIR_VAR
        )
    })?;
    let path = dir.join(format!("{session}.jsonl"));
    if !path.exists() {
        return Err(format!(
            "no claude session {session} in {}; `niobe sessions` lists the ones there are",
            dir.display()
        ));
    }
    // Another directory whose name the CLI flattens into this one's keeps its
    // transcripts here too, and the CLI would carry that conversation on in
    // this repository as readily as in its own.
    if let Some(elsewhere) = transcript::ran_elsewhere(&path, cwd) {
        return Err(format!(
            "claude session {session} ran in {}, not here; open it from there",
            elsewhere.display()
        ));
    }
    // The transcript says nothing about the profile it was recorded under, so
    // what goes on the session is the profile it is being continued under —
    // and nothing, where none was selected.
    let name = profile.map_or("", |selected| selected.name);
    let read = transcript::timed(&path, name, cwd).map_err(|e| e.to_string())?;
    Ok(read
        .into_iter()
        .map(|timed| (timed.event, timed.at))
        .collect())
}

/// What the `claude` CLI had recorded session `id` as spending when it last
/// left it, which it restores on `--resume` and which the resumed process's
/// first turn therefore reports on top of.
///
/// Nothing where the transcript cannot be found: the CLI then has nothing to
/// restore from either, as far as anything here can tell, and the resume
/// itself is what reports a session that is not there. A transcript that is
/// there and cannot be read is a spend that is unknown, not nothing: the CLI
/// may still restore it, and reading it as nothing would bill it again.
fn spent(
    profile: &Selected<'_>,
    root: &Path,
    id: &str,
    config_dir: Option<OsString>,
    home: Option<OsString>,
) -> Spent {
    spent_in(
        transcripts(Some(profile), root, config_dir, home).as_deref(),
        id,
    )
}

/// [`spent`], from the directory `dir` the CLI keeps its transcripts in.
fn spent_in(dir: Option<&Path>, id: &str) -> Spent {
    let Some(dir) = dir else {
        return Spent::default();
    };
    match transcript::spent(&dir.join(format!("{id}.jsonl"))) {
        Ok(spent) => spent,
        Err(TranscriptError::File { error, .. })
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            Spent::default()
        }
        Err(error) => Spent::unknown(error.to_string()),
    }
}

/// [`claude_options`], starting from what the CLI's own transcript last
/// recorded the session spending where it resumes one: the CLI restores its
/// running totals on `--resume`, and a translator that started from nothing
/// would bill the first turn the whole earlier session again.
fn resumed_options(
    root: &Path,
    profile: &Selected<'_>,
    with: &Attach,
    config_dir: Option<OsString>,
    home: Option<OsString>,
) -> Result<Start, String> {
    let dirs = Dirs {
        config_dir: config_dir.clone(),
        home: home.clone(),
    };
    let mut start = claude_start(root, profile, with, &dirs)?;
    start.options.transcripts = transcripts(Some(profile), root, config_dir.clone(), home.clone());
    if let Some(id) = &with.resume {
        start.options.spent = spent(profile, root, id, config_dir, home);
        let worktree = start
            .options
            .project_settings
            .then(|| resumed_into_worktree(start.options.transcripts.as_deref(), root, id))
            .flatten();
        if let Some(why) = worktree {
            start.options.project_settings = false;
            start.withheld = Some(why);
        }
    }
    Ok(start)
}

/// Why a CLI resuming session `id` is to start without the repository's
/// settings, though they were agreed to, from its transcript in `dir`: the
/// CLI takes the session back into the worktree the transcript last records
/// it in and reads its project settings there, from a checkout other than
/// the working tree at `root` that was agreed to, which no `ConfigChange`
/// hook is asked about. Where the transcript is there and cannot be read,
/// whether it does is not known, which withholds them too; nothing where it
/// is not there, which the CLI has nothing to resume from either.
fn resumed_into_worktree(dir: Option<&Path>, root: &Path, id: &str) -> Option<String> {
    let path = dir?.join(format!("{id}.jsonl"));
    match transcript::worktree(&path, id) {
        Ok(None) => None,
        Ok(Some(worktree)) if Path::new(&worktree) == root => None,
        Ok(Some(worktree)) => Some(format!(
            "claude session {id} was left in the worktree {worktree}, which the claude CLI \
             takes it back into and reads the project's settings from, and nobody agreed to \
             what that checkout holds: the CLI is started without the repository's settings"
        )),
        Err(TranscriptError::File { error, .. })
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            None
        }
        Err(error) => Some(format!(
            "{error}, so whether the claude CLI takes the session back into a worktree whose \
             settings nobody agreed to is not known: the CLI is started without the \
             repository's settings"
        )),
    }
}

/// What a new conversation appends to the backend's system prompt, as one
/// text, so that what reaches the model does not turn on how the CLI treats
/// the flag given twice.
/// `None` for a conversation carried on, which keeps the prompt it began
/// with; every new one is asked at least [`ADDRESSED`], and one the
/// operator is at a shell for [`questions_asked`] too.
fn appended(with: &Attach) -> Option<String> {
    if with.resume.is_some() {
        return None;
    }
    let mut parts = vec![ADDRESSED.to_owned()];
    if !with.unattended {
        parts.push(questions_asked());
    }
    if with.terse {
        parts.push(TERSE.to_owned());
    }
    if with.decisions && !with.logos {
        parts.push(decisions_asked());
    }
    if with.measure.is_some() {
        parts.push(resources_asked());
    }
    Some(parts.join("\n\n"))
}

/// The name Logos' MCP server calls itself as it connects, and the file name
/// of the program it is.
const LOGOS: &str = "logos";

/// How long a CLI starting is waited on for Logos' MCP server to connect
/// before the decisions are asked for in Niobe's words. Logos answers
/// `initialize` at once; a server still connecting past this is taken as
/// absent, so the agent is asked twice at worst, never not at all.
const LOGOS_WITHIN: Duration = Duration::from_secs(5);

/// The request for the agent's decisions, where `with` asks for them in a
/// new conversation and `logos` is installed: appended unless Logos' MCP
/// server connects, which asks for them in its own instructions, so the
/// agent is not asked twice. Where `logos` is not installed, no server can
/// be Logos, and [`appended`] asks as it always has.
fn decisions_unless_logos(with: &Attach) -> Option<UnlessConnected> {
    (with.resume.is_none() && with.decisions && with.logos).then(|| UnlessConnected {
        prompt: decisions_asked(),
        server: LOGOS.to_owned(),
        within: LOGOS_WITHIN,
    })
}

/// Puts the wrapper in front of every shell command the CLI runs, in `env`:
/// `niobe` as the prefix the CLI runs each through, and where the wrapper
/// says what each took and the shell finds the reading.
///
/// A prefix the profile or Niobe's own environment already named is handed
/// to the wrapper to run each command through, so it still wraps them. A
/// path that is not text is no value a variable can carry here, and leaves
/// the commands unmeasured rather than measured into the wrong file.
fn measured(env: &mut std::collections::BTreeMap<String, String>, measure: &Measure) {
    use crate::measure::{BEFORE_VAR, PREFIX_VAR, RECORDS_VAR};
    let (Some(exe), Some(records), Some(published)) = (
        measure.exe.to_str(),
        measure.records.to_str(),
        measure.published.to_str(),
    ) else {
        return;
    };
    let before = env
        .get(PREFIX_VAR)
        .cloned()
        .or_else(|| measure.before.clone());
    if let Some(before) = before.filter(|before| !before.trim().is_empty()) {
        env.insert(BEFORE_VAR.to_owned(), before);
    }
    env.insert(PREFIX_VAR.to_owned(), exe.to_owned());
    env.insert(RECORDS_VAR.to_owned(), records.to_owned());
    env.insert(
        crate::sampler::PUBLISHED_VAR.to_owned(),
        published.to_owned(),
    );
}

/// What the `claude` bridge is spawned with under `profile`.
///
/// Written apart from the spawn so that what a profile turns into can be
/// checked without starting a real session on the operator's own
/// subscription — and so that a profile naming a settings file that is not
/// there fails here, which is before there is a process to fail after.
///
/// Handed back beside what the session is told where the CLI is started
/// without the repository's settings, which `with` agreed to, because
/// nothing would keep it off a change to them: see [`hand_settings`].
fn claude_start(
    root: &Path,
    profile: &Selected<'_>,
    with: &Attach,
    dirs: &Dirs,
) -> Result<Start, String> {
    let mut options = Options::new(root, profile.name);
    crate::config::env_checked(
        profile,
        root,
        &[transcript::CONFIG_DIR_VAR],
        dirs.home.as_deref(),
    )?;
    options.env = profile.profile.env().clone();
    // Over the profile's own: the file is the session's, and a profile naming
    // another would have Logos record its decisions as another session's.
    if let Some(file) = with.logos_file.as_deref().and_then(Path::to_str) {
        options
            .env
            .insert(crate::logos::SESSION_FILE_VAR.to_owned(), file.to_owned());
    }
    if let Some(measure) = &with.measure {
        measured(&mut options.env, measure);
    }
    // Before the profile's own arguments, so that a profile appending a
    // system prompt of its own still has the last word.
    options.args = appended(with)
        .map(|prompt| vec!["--append-system-prompt".to_owned(), prompt])
        .unwrap_or_default();
    options.appended_unless_connected = decisions_unless_logos(with);
    crate::config::args_checked(profile, root)?;
    options.billing = profile.profile.billing();
    let gate = hand_settings(&mut options, profile, with, dirs)?;
    let stopped = gate.as_ref().and_then(crate::settings::gate_stopped);
    options.resume = with.resume.clone();
    options.model = with.model.clone();
    options.effort = with.effort.clone().map(Effort::Level);
    options.budget_usd = with.budget_usd;
    options.tap = with.tap.clone();
    // A resumed session that recorded no mode Niobe models was in the one
    // the profile's own arguments put it in, which it is taken up in again.
    options.mode = with.mode.mode();
    options.mode_known = matches!(with.mode, Gating::Own(_));
    // The shell answers permission prompts, so the CLI is told to ask. The
    // flag is not set for a backend with nothing answering: the CLI stops the
    // turn on every gated call and waits for an answer that would never come.
    options.ask_over_stdio = true;
    // The shell's bridge starts the CLI again on its conversation when
    // something stops it between turns: see `Claude::carry_on`.
    options.carry_on = !with.one_turn;
    options.ask_title = with.title && with.resume.is_none();
    options.suggest_prompts = with.suggestions;
    options.project_settings = with.project_settings && stopped.is_none();
    options.scheduled_tasks = with.scheduled_tasks;
    Ok(Start {
        options,
        withheld: stopped.map(|why| format!("{why}. {GATE_STOPPED}")),
        gate,
    })
}

/// What the session's first `claude` CLI is started with, why it is
/// without the repository's settings though they were agreed to, where it
/// is, and what decides whether each CLI started again runs the gate.
#[derive(Debug)]
struct Start {
    options: Options,
    withheld: Option<String>,
    gate: Option<crate::settings::Gate>,
}

/// What follows why a CLI is started without the repository's settings
/// though they were agreed to, or asked nothing.
const GATE_STOPPED: &str = "So the claude CLI would run no ConfigChange hook — the one niobe \
keeps a running CLI off a change to the repository's settings with — and would apply what a \
pull, a checkout or the agent writes into .claude/settings.json or .claude/settings.local.json \
mid-session: their permission rules, environment and helpers, unasked. It was started without \
them, whoever trusted them, and without .mcp.json: none of their hooks, MCP servers, \
environment or permission rules are in force, nor the project's CLAUDE.md, skills, agents and \
commands, which the CLI loads with them";

/// Where the `claude` CLI keeps its own files and where the operator's home
/// is, as the environment niobe was started in says: `CLAUDE_CONFIG_DIR`
/// and `HOME`, each `None` where unset.
#[derive(Debug, Clone, Default)]
struct Dirs {
    config_dir: Option<OsString>,
    home: Option<OsString>,
}

/// Why a CLI is not started on the repository's settings, or trimming,
/// without the copy of its settings that holds the gate.
const UNGATED: &str = "the claude CLI is started on this repository's settings, or with the \
trim hook or Logos', only with the copy of its settings niobe writes, whose hook keeps it off a change \
to them mid-session, and there is none";

/// Puts the profile's own arguments and the settings the CLI reads into
/// `options`.
///
/// With [`Attach::launch`], every CLI is handed the private copy
/// [`crate::settings`] writes: what the profile would have had it read —
/// the last `--settings` its arguments give, which the CLI reads over the
/// profile's `settings` file, or that file — with the gate on changes to its
/// settings added, the trim hook where `trim = true` and Logos' where
/// `hand_decisions = true`. The profile's
/// `--settings` is taken out of its arguments, since the CLI reads only the
/// last. Without one, the profile's own arguments and file as they are, and
/// no CLI is started that would load the repository's settings, trim or run
/// Logos' hooks ([`UNGATED`]).
///
/// Hands back what decides whether the CLI runs the gate, where `with`
/// agreed to the repository's settings ([`gate`]).
fn hand_settings(
    options: &mut Options,
    profile: &Selected<'_>,
    with: &Attach,
    dirs: &Dirs,
) -> Result<Option<crate::settings::Gate>, String> {
    let file = crate::config::settings_path(profile, dirs.home.clone(), &options.cwd)?;
    let Some(launch) = &with.launch else {
        if with.project_settings || with.trim.is_some() || with.hand_decisions.is_some() {
            return Err(UNGATED.to_owned());
        }
        options.args.extend_from_slice(profile.profile.args());
        options.settings = file;
        return Ok(None);
    };
    let (args, given) = crate::settings::taken_out(profile.profile.args());
    options.args.extend(args);
    let own = match (given, file) {
        (Some(value), _) => crate::settings::Own::given(&value, &options.cwd),
        (None, Some(file)) => crate::settings::Own::File(PathBuf::from(file)),
        (None, None) => crate::settings::Own::Nothing,
    };
    let own = own.read()?;
    let copy = crate::settings::Copy {
        profile: profile.name,
        own: &own,
        trim: with
            .trim
            .as_ref()
            .map(|trim| crate::trim::hook_entry(&launch.exe, trim)),
        logos: with.hand_decisions.as_deref(),
    };
    options.settings = Some(crate::settings::written(launch, &copy)?);
    Ok(with
        .project_settings
        .then(|| gate(options, own, profile, with, dirs)))
}

/// What decides whether a CLI started with `options`, its profile's own
/// settings `own`, on the repository's settings would run its
/// `ConfigChange` hooks ([`crate::settings::gate_stopped`]): the variables
/// it inherits from niobe beneath the profile's, and an administrator's
/// settings where [`Attach::managed`] says.
fn gate(
    options: &Options,
    own: crate::settings::Document,
    profile: &Selected<'_>,
    with: &Attach,
    dirs: &Dirs,
) -> crate::settings::Gate {
    let mut env = with.inherited.clone();
    env.extend(options.env.clone());
    crate::settings::Gate {
        beneath: beneath(&options.cwd, profile, with, dirs),
        own,
        managed: with
            .managed
            .clone()
            .unwrap_or_else(crate::settings::managed_dir),
        args: options.args.clone(),
        env,
    }
}

/// `recheck`, and where `gate` is the gate the session's first CLI ran,
/// whether a CLI started now would run it, read again from the files as
/// they are: the user's settings among them, which the gate kept the CLI
/// running off a change to, and which one started again reads. Where it
/// would not, the CLI started again, and the sign-in, are without the
/// repository's settings, and say why.
fn gated(recheck: &Recheck, gate: Option<crate::settings::Gate>) -> Recheck {
    let Some(gate) = gate else {
        return recheck.clone();
    };
    let recheck = recheck.clone();
    Recheck::new(move || match recheck.answer() {
        Rechecked::Go => match crate::settings::gate_stopped(&gate) {
            Some(why) => Rechecked::Withhold(format!("{why}. {GATE_STOPPED}")),
            None => Rechecked::Go,
        },
        withheld_or_refused @ (Rechecked::Withhold(_) | Rechecked::Refuse(_)) => {
            withheld_or_refused
        }
    })
}

/// The settings files the CLI started under `profile` in `root` lays the
/// copy of its settings over, in the order it lays them over one another:
/// the user's own where the profile's sources load it, and the repository's
/// two where they load those and the session does — and, where `root` is a
/// linked worktree, the main checkout's local settings, which the CLI reads
/// as its local source over the worktree's own, by every path a reading of
/// the worktree finds them at ([`crate::config::main_local_settings`]).
/// Where none can be found, the gathering refused the worktree and the
/// repository's settings are not loaded, so there is none to read.
fn beneath(root: &Path, profile: &Selected<'_>, with: &Attach, dirs: &Dirs) -> Vec<PathBuf> {
    let loads =
        niobe_bridge_claude::SettingSources::of(profile.profile.args(), with.project_settings);
    let user = cli_config(Some(profile), dirs.config_dir.clone(), dirs.home.clone())
        .map(|dir| dir.join(CLI_SETTINGS));
    let [project, local] = crate::config::WORKSPACE_FILES.map(|file| Some(root.join(file)));
    let mains = match loads.local {
        true => crate::config::main_local_settings(root).unwrap_or_default(),
        false => Vec::new(),
    };
    [
        (loads.user, user),
        (loads.project, project),
        (loads.local, local),
    ]
    .into_iter()
    .filter_map(|(loaded, path)| path.filter(|_| loaded))
    .chain(mains)
    .collect()
}

/// The `claude` CLI's own sign-in for a session started with `options`:
/// what the transcript calls it, and `auth login` run with the settings file
/// the session is started with and `env`, the profile's variables. Those
/// decide which account the CLI signs in to and where it keeps the sign-in:
/// the CLI with neither can sign in to another account than the session's —
/// one a cloud provider in the user's own settings bills, say. The profile's
/// other arguments are the session's and are left out.
///
/// The settings are read by `auth login` as they are by a session when given
/// before the subcommand, as Claude Code 2.1.333 was seen to, and so are the
/// sources it loads them from, which are always the session's: the profile's
/// own `--setting-sources`, which can leave out a user's settings that set
/// another provider, less the repository's where the session is started
/// without them, since those can set the variables and helpers a sign-in
/// reads. What the sign-in loads is decided as it runs, by `recheck`: nothing
/// at all, and why, where what the session's profile runs on differs from
/// what the session began on, since its settings file can decide the
/// account; and the repository's own settings only while `running` says the
/// CLI running loads them and they are as the session began on them.
fn claude_sign_in(
    options: &Options,
    env: &BTreeMap<String, String>,
    running: &ProjectSettings,
    recheck: &Recheck,
) -> (String, SignIn) {
    let name = options.binary.file_name().map_or_else(
        || options.binary.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let mut without = options.clone();
    without.project_settings = false;
    let (loading, running, recheck) = (options.clone(), running.clone(), recheck.clone());
    let sign_in = SignIn::new(
        move || match recheck.answer() {
            Rechecked::Refuse(why) => failing(&format!("{SIGN_IN_REFUSED}{why}")),
            Rechecked::Go if running.loaded() => sign_in_line(&loading),
            Rechecked::Go | Rechecked::Withhold(_) if !loading.project_settings => {
                sign_in_line(&loading)
            }
            Rechecked::Go | Rechecked::Withhold(_) => format!(
                "printf '%s\\n' {}; {}",
                crate::config::quoted(SIGN_IN_WITHHELD),
                sign_in_line(&without)
            ),
        },
        env.clone(),
    );
    (format!("{name} auth login"), sign_in)
}

/// What a sign-in refused says before why.
const SIGN_IN_REFUSED: &str = "Not signing in: ";

/// What a sign-in says where it leaves out the repository's own settings
/// that the session began on.
const SIGN_IN_WITHHELD: &str = "Signing in without this repository's .claude/settings.json, \
.claude/settings.local.json and .mcp.json: the claude CLI running was started without them, \
they differ from what this session began on, or a CLI started now would run no hook to keep it \
off a change to them, so none of their environment or helpers decides the account.";

/// The line `sh` that says `said` and fails.
fn failing(said: &str) -> String {
    format!("printf '%s\\n' {}; exit 1", crate::config::quoted(said))
}

/// The line `sh` runs to sign the CLI started with `options` in: `auth
/// login` with its settings file and the sources it loads, every word quoted.
///
/// The CLI is named by the file a session started with `options` runs
/// ([`Options::found_binary`]), looked for as the line is decided, off the
/// draw path: `sh` runs in the repository, where an empty or relative entry
/// of `PATH` would find a `claude` the clone commits. Where there is none,
/// the line says so as a session that cannot start does, and fails.
fn sign_in_line(options: &Options) -> String {
    let Some(binary) = options.found_binary() else {
        let missing = niobe_bridge_claude::SpawnError::NotInstalled {
            binary: options.binary.clone(),
        };
        return failing(&missing.to_string());
    };
    let mut line = crate::config::quoted(&binary.display().to_string());
    if let Some(settings) = &options.settings {
        line.push_str(" --settings ");
        line.push_str(&crate::config::quoted(settings));
    }
    let sources = options.setting_sources();
    // Every source is what the CLI loads unasked, so the flag is left out
    // there; elsewhere it is one word of the flag and source names alone,
    // which no shell reads anything into, the empty list among them.
    if sources != niobe_bridge_claude::SettingSources::ALL {
        line.push(' ');
        line.push_str(&sources.flag());
    }
    line.push_str(" auth login");
    line
}

/// What a CLI started again is started with: `next`, as the session that
/// stopped hands it on, from what the CLI's transcript in `transcripts` last
/// recorded the conversation spending, for the reason [`resumed_options`]
/// reads it — unless the session hands it on as unknown, which it does where
/// the CLI before was killed outright and wrote no record for the
/// transcript to hold (see [`Session::next`]).
fn carried_on(mut next: Options, transcripts: Option<&Path>) -> Options {
    if let Some(id) = &next.resume
        && next.spent.is_known()
    {
        next.spent = spent_in(transcripts, id);
    }
    next
}

/// `next`, less the repository's own settings where it was to load them and
/// `recheck` says they may no longer be, with what the operator is told of
/// it then; or why no CLI is to be started at all, where `recheck` refuses.
///
/// A CLI started without them was so for a reason the session still has, so
/// the settings are never given back within the session: the next one asks
/// the operator about them as they stand.
fn rechecked(mut next: Options, recheck: &Recheck) -> Result<(Options, Option<String>), String> {
    match recheck.answer() {
        Rechecked::Refuse(why) => Err(why),
        Rechecked::Go => Ok((next, None)),
        Rechecked::Withhold(said) if next.project_settings => {
            next.project_settings = false;
            Ok((next, Some(said)))
        }
        Rechecked::Withhold(_) => Ok((next, None)),
    }
}

/// Whether the words a failed turn was said in name the backend's own end
/// for a turn it stopped on its budget, as its bridge words that end.
pub fn ended_on_budget(words: &str) -> bool {
    niobe_bridge_claude::ended_on_budget(words)
}

/// Whether `version` is a `claude` release the bridge's reading was recorded
/// from.
pub fn claude_release_recorded(version: &str) -> bool {
    niobe_bridge_claude::conformance::recorded(version)
}

/// A backend that is not there: what a session under no profile, or under
/// one whose backend could not be started, is attached to.
pub fn detached() -> Attachment {
    Attachment {
        bridge: Box::new(Detached),
        attached: false,
        process_groups: None,
        led_groups: None,
        leaders: None,
        sign_in: None,
        project_settings: None,
        _copies: None,
        gate_withheld: None,
    }
}

/// What to print when a backend could not be started.
///
/// The error already says what to do; this only names the profile, because the
/// operator picked a profile and not a binary.
fn describe(error: SpawnError) -> String {
    format!("{CANNOT_START}{error}")
}

/// How [`describe`] opens, for a caller that says it in its own words.
pub const CANNOT_START: &str = "cannot start this profile's backend: ";

/// The `claude` bridge behind the trait the shell asked for.
#[derive(Debug)]
struct Claude {
    /// The CLI running, or the one that was stopped while another is
    /// [`Claude::starting`] in its place.
    session: Session,
    /// The CLI being started again, where one is, and what was asked of the
    /// backend while it is.
    starting: Option<Starting>,
    /// What became of the prompts held while a CLI was started again, oldest
    /// first, that [`Bridge::settled`] has not handed out yet.
    settled: Vec<Result<(), String>>,
    /// The CLI's own configuration directory, under which its transcripts of
    /// `root` are where what a CLI started again will restore as spent is
    /// read from.
    ///
    /// The transcripts' directory itself is found only when a CLI is started
    /// again: where the CLI names it with a hash, it is told apart by the
    /// transcripts in it, and in the first session a repository has there
    /// are none until the CLI has written them.
    cli_config: Option<PathBuf>,
    /// Where the session runs.
    root: PathBuf,
    /// Told the process group of each CLI started again.
    groups: Leaders,
    /// Asked what a CLI started again may still load, if anything.
    recheck: Recheck,
    /// Whether the CLI running loads them.
    running: ProjectSettings,
    /// What each check made before an MCP server is reconnected found.
    reconnects: Reconnects,
}

/// Where a check made before an MCP server is reconnected hands back the
/// server and what [`Claude::recheck`] answered, on a thread of its own.
#[derive(Debug)]
struct Reconnects {
    hand: Sender<(String, Rechecked)>,
    answers: Receiver<(String, Rechecked)>,
}

impl Reconnects {
    fn new() -> Self {
        let (hand, answers) = channel();
        Self { hand, answers }
    }
}

/// Why `server` is not reconnected, where the repository's settings for the
/// CLI, or what the session's profile runs on, are not what the session
/// began on, or could not be read to tell. In the words the shell takes for
/// a reconnect's refusal.
// The check's own reasons are worded for a CLI being started again, and a
// reconnect starts none: the CLI running keeps what it began on, so this
// says only what a reconnect would read and why it is not read.
fn not_reconnected(server: &str) -> String {
    format!(
        "the MCP server `{server}` could not be reconnected: a reconnect reads the server's \
         command from .mcp.json as it is now, and the repository's settings for the claude CLI \
         have changed since this session began, could not be read to tell, or would now be read \
         with no gate on what changes them. The CLI running keeps what it began on; a new \
         session asks about them where they need asking"
    )
}

impl Claude {
    /// Starts the CLI again on its conversation where the one before was
    /// stopped between turns, and hands back the start under way, which a
    /// request is to wait for; nothing where the CLI running can take it.
    ///
    /// Done when the operator next asks the backend for something rather than
    /// as soon as the stop is seen: whatever stopped the CLI — a shutdown, a
    /// logout, the operator — may still be under way, and a CLI started into
    /// it would only be stopped again. Done on a thread of its own, because
    /// the request is made on the thread that draws the screen, and the start
    /// reads the CLI's transcript, which can run to hundreds of megabytes,
    /// asks [`Claude::recheck`] what of what the session began on may still
    /// be loaded, which reads the repository and can wait on `git`, and
    /// spawns a process, which an endpoint-security agent can hold up for a
    /// second; [`Bridge::drain`] hands the new CLI what was asked meanwhile
    /// once it is there. A start that fails leaves the session as it was, to
    /// be tried again by the next request.
    fn carry_on(&mut self) -> Result<Option<&mut Starting>, BridgeError> {
        if self.starting.is_none() {
            let Some(next) = self.session.next() else {
                return Ok(None);
            };
            let starting = Starting::spawned(
                next,
                self.cli_config.clone(),
                self.root.clone(),
                self.groups.clone(),
                self.recheck.clone(),
            )
            .map_err(|error| {
                BridgeError::from(format!(
                    "the `claude` CLI could not be started again: {error}"
                ))
            })?;
            self.starting = Some(starting);
        }
        Ok(self.starting.as_mut())
    }

    /// Asks `held` of the CLI, or of the one being started again once it is
    /// there.
    fn request(&mut self, held: Held) -> Result<(), BridgeError> {
        match self.carry_on()? {
            Some(starting) => {
                starting.held.push(held);
                Ok(())
            }
            None => held.asked_of(&mut self.session).map_err(BridgeError::from),
        }
    }

    /// What the start under way came to, where it has come to something: the
    /// new CLI in place of the one stopped, handed what was asked of it
    /// meanwhile, or why there is none.
    fn settle_the_start(&mut self) -> Vec<Event> {
        let Some(starting) = self.starting.as_mut() else {
            return Vec::new();
        };
        let started = match starting.started.try_recv() {
            Ok(started) => started,
            Err(TryRecvError::Empty) => return Vec::new(),
            Err(TryRecvError::Disconnected) => {
                Err("the thread starting it ended without a word".to_owned())
            }
        };
        let held = std::mem::take(&mut starting.held);
        self.starting = None;
        let mut events = Vec::new();
        match started {
            Ok(Started { session, withheld }) => {
                self.session = session;
                if withheld.is_some() {
                    self.running.withheld();
                }
                events.extend(withheld.map(|message| Event::Notice { message }));
                for request in held {
                    let prompt = matches!(request, Held::Send { .. });
                    let asked = request.asked_of(&mut self.session);
                    match (prompt, asked) {
                        (true, asked) => self.settled.push(asked.map_err(|error| {
                            format!("the `claude` CLI started again did not take it: {error}")
                        })),
                        (false, Ok(())) => {}
                        (false, Err(error)) => events.push(Event::Error {
                            message: format!(
                                "the `claude` CLI started again did not take what was asked \
                                 of it while it started: {error}"
                            ),
                            fatal: false,
                        }),
                    }
                }
            }
            Err(why) => {
                for request in &held {
                    if matches!(request, Held::Send { .. }) {
                        self.settled
                            .push(Err("the `claude` CLI could not be started again".to_owned()));
                    }
                }
                events.extend(not_started(&why, &held, self.session.next()));
            }
        }
        events
    }
}

/// What the shell is told where a CLI could not be started again: why,
/// once, and the mode and model the session is still on where a change of
/// either was held — those of `stopped`, what the CLI before it was left on.
///
/// Not the session's end: the next request starts the CLI again. A prompt
/// held for it is said as one never sent, through [`Bridge::settled`].
fn not_started(why: &str, held: &[Held], stopped: Option<Options>) -> Vec<Event> {
    let mut events = vec![Event::Error {
        message: format!(
            "the `claude` CLI could not be started again, so nothing asked of it while it was \
             being started reached it, and the next request starts it again: {why}"
        ),
        fatal: false,
    }];
    let Some(stopped) = stopped else {
        return events;
    };
    if held.iter().any(|request| matches!(request, Held::Mode(_))) {
        events.push(match stopped.mode_known {
            true => Event::ModeSelected { mode: stopped.mode },
            false => Event::ModeUnknown,
        });
    }
    if held.iter().any(|request| matches!(request, Held::Model(_))) {
        events.push(Event::ModelRefused {
            back_to: stopped.model,
        });
    }
    events
}

/// A CLI being started again on a thread of its own: see [`Claude::carry_on`].
///
/// Dropping it waits for the start to end and ends the CLI it started, so
/// that nothing it started outlives the session, nor is started unknown to
/// the reaper.
#[derive(Debug)]
struct Starting {
    /// Where the thread hands the CLI it started, or why it could not.
    started: Receiver<Result<Started, String>>,
    thread: Option<JoinHandle<()>>,
    /// What was asked of the backend since the start began, oldest first.
    held: Vec<Held>,
}

/// A CLI started again, and what the operator is told where it was started
/// without the repository's own settings that the one before it loaded.
#[derive(Debug)]
struct Started {
    session: Session,
    withheld: Option<String>,
}

impl Starting {
    /// Starts a CLI with `next`, from what its transcripts under `cli_config`
    /// for `root` last recorded it spending, and without the repository's
    /// own settings where `recheck` says they may no longer be loaded — or
    /// not at all, handing back why, where it refuses — telling `groups` of
    /// its process group before it is handed back.
    fn spawned(
        next: Options,
        cli_config: Option<PathBuf>,
        root: PathBuf,
        groups: Leaders,
        recheck: Recheck,
    ) -> std::io::Result<Self> {
        let (hand, started) = channel();
        let thread = std::thread::Builder::new()
            .name("claude-start".to_owned())
            .spawn(move || {
                let transcripts = cli_config
                    .as_deref()
                    .map(|config| transcript::directory(config, &root));
                let session = rechecked(next, &recheck).and_then(|(next, withheld)| {
                    let next = carried_on(next, transcripts.as_deref());
                    Session::spawn(&next)
                        .map(|session| Started { session, withheld })
                        .map_err(|error| error.to_string())
                });
                if let Ok(started) = &session {
                    groups.named(started.session.process_group());
                }
                // A bridge gone by now leaves the session in the channel,
                // which ends it as the channel is dropped.
                let _ = hand.send(session);
            })?;
        Ok(Self {
            started,
            thread: Some(thread),
            held: Vec::new(),
        })
    }

    /// Takes back the prompts held, which would each have started a turn,
    /// and hands back how many there were.
    fn stopped(&mut self) -> usize {
        let before = self.held.len();
        self.held
            .retain(|request| !matches!(request, Held::Send { .. }));
        before.saturating_sub(self.held.len())
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // What the thread handed over, where nothing took it, is dropped
        // here, and a session dropped ends its CLI.
        while self.started.try_recv().is_ok() {}
    }
}

/// A request made of the backend while a CLI is being started again, held
/// to be made of that CLI once it is there.
#[derive(Debug)]
enum Held {
    Send {
        prompt: String,
        images: Vec<Image>,
    },
    Mode(Mode),
    Model(String),
    Reconnect(String),
    Rewind(usize),
    Aside {
        question: String,
        history: Vec<(String, String)>,
    },
}

impl Held {
    /// Makes the request of `session`.
    fn asked_of(self, session: &mut Session) -> std::io::Result<()> {
        match self {
            Held::Send { prompt, images } => session.send(&prompt, &images),
            Held::Mode(mode) => session.set_mode(mode),
            Held::Model(model) => session.set_model(&model),
            Held::Reconnect(server) => session.reconnect_mcp(&server),
            Held::Rewind(prompt) => session.rewind(prompt),
            Held::Aside { question, history } => session.side_question(&question, &history),
        }
    }
}

impl Bridge for Claude {
    /// Held, while a CLI is being started again, until it is there: the
    /// shell is told through [`Bridge::settled`] whether it was written to
    /// it, since a prompt the CLI never read must not be counted as one it
    /// did — a rewind names a prompt by where it is among those it read.
    fn send(&mut self, prompt: &str, images: &[Image]) -> Result<Sent, BridgeError> {
        // Copied only where it is held: an image can be megabytes.
        match self.carry_on()? {
            Some(starting) => {
                starting.held.push(Held::Send {
                    prompt: prompt.to_owned(),
                    images: images.to_vec(),
                });
                Ok(Sent::Held)
            }
            None => self
                .session
                .send(prompt, images)
                .map(|()| Sent::Taken)
                .map_err(BridgeError::from),
        }
    }

    fn settled(&mut self) -> Vec<Result<(), BridgeError>> {
        std::mem::take(&mut self.settled)
            .into_iter()
            .map(|outcome| outcome.map_err(BridgeError::from))
            .collect()
    }

    /// Nothing can be waiting on an answer while a CLI is being started
    /// again, since no turn has run in it: the CLI stopped is asked, and says
    /// so.
    fn answer(
        &mut self,
        id: &ToolCallId,
        decision: PermissionDecision,
        message: Option<&str>,
        answers: &[niobe_core::Answered],
    ) -> Result<(), BridgeError> {
        self.session
            .answer(id, decision, message, answers)
            .map_err(BridgeError::from)
    }

    fn set_mode(&mut self, mode: Mode) -> Result<(), BridgeError> {
        self.request(Held::Mode(mode))
    }

    fn set_model(&mut self, model: &str) -> Result<(), BridgeError> {
        self.request(Held::Model(model.to_owned()))
    }

    /// While a CLI is being started again, no turn runs, and what is stopped
    /// is the prompts held for it, by not sending them — each said as a
    /// prompt never sent; a change of mode or model held with them is still
    /// made.
    fn interrupt(&mut self) -> Result<(), BridgeError> {
        match self.starting.as_mut() {
            Some(starting) => {
                let stopped = starting.stopped();
                self.settled.extend(
                    std::iter::repeat_with(|| {
                        Err("it was stopped before the `claude` CLI was started again".to_owned())
                    })
                    .take(stopped),
                );
                Ok(())
            }
            None => self.session.interrupt().map_err(BridgeError::from),
        }
    }

    /// Asked only once [`Claude::recheck`] finds what the session began on
    /// unchanged: the CLI reads a project server's command from `.mcp.json`
    /// as it is when it reconnects, so one a pull changed mid-session would
    /// start unasked. The check reads the repository and can wait on `git`,
    /// so it runs on a thread of its own, and [`Bridge::drain`] makes the
    /// request, or says why not, once it has answered.
    fn reconnect_mcp(&mut self, server: &str) -> Result<(), BridgeError> {
        // A CLI running without the repository's settings reads no project
        // server's command from `.mcp.json`: there is nothing to check.
        if !self.running.loaded() {
            return self.request(Held::Reconnect(server.to_owned()));
        }
        let recheck = self.recheck.clone();
        let hand = self.reconnects.hand.clone();
        let named = server.to_owned();
        std::thread::Builder::new()
            .name("claude-mcp-recheck".to_owned())
            .spawn(move || {
                let answer = recheck.answer();
                // A bridge gone by now has no reconnect to make.
                let _ = hand.send((named, answer));
            })
            .map(drop)
            .map_err(|error| {
                BridgeError::from(format!(
                    "the MCP server `{server}` could not be reconnected: whether .mcp.json is \
                     what this session began on could not be checked: {error}"
                ))
            })
    }

    fn rewind(&mut self, prompt: usize) -> Result<(), BridgeError> {
        self.request(Held::Rewind(prompt))
    }

    fn ask_aside(
        &mut self,
        question: &str,
        history: &[(String, String)],
    ) -> Result<(), BridgeError> {
        self.request(Held::Aside {
            question: question.to_owned(),
            history: history.to_vec(),
        })
    }

    fn drain(&mut self) -> Vec<Event> {
        let mut events = self.session.drain();
        events.extend(self.settle_the_start());
        events.extend(self.reconnect_checked());
        events
    }
}

impl Claude {
    /// Makes each reconnect whose check has answered and found what the
    /// session began on unchanged, and says why each other is not made.
    fn reconnect_checked(&mut self) -> Vec<Event> {
        let checked: Vec<(String, Rechecked)> = self.reconnects.answers.try_iter().collect();
        let mut events = Vec::new();
        for (server, answer) in checked {
            let refused = match answer {
                Rechecked::Go => self
                    .request(Held::Reconnect(server.clone()))
                    .err()
                    .map(|error| {
                        format!("the MCP server `{server}` could not be reconnected: {error}")
                    }),
                Rechecked::Withhold(_) | Rechecked::Refuse(_) => Some(not_reconnected(&server)),
            };
            events.extend(refused.map(|message| Event::Error {
                message,
                fatal: false,
            }));
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    use niobe_config::Config;
    use serde_json::Value;

    /// What [`claude_start`] starts the CLI with, alone.
    fn claude_options(
        root: &Path,
        profile: &Selected<'_>,
        with: &Attach,
        dirs: &Dirs,
    ) -> Result<Options, String> {
        claude_start(root, profile, with, dirs).map(|start| start.options)
    }

    fn config(text: &str) -> Config {
        Config::parse(text, &PathBuf::from("config.toml")).expect("the config parses")
    }

    /// The memory a `claude` profile's agent is given is listed as the shell
    /// shows it: inside the repository relative to it, under the home
    /// directory from `~`, and an auto-memory note by its name under its
    /// index. A codex profile's backend loads none of it.
    #[test]
    fn the_memory_listed_is_named_as_the_shell_shows_it_and_only_for_claude() {
        use niobe_tui::memory::Scope;
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let home = dir.path().join("home");
        let repo = home.join("src").join("repo");
        let notes = transcript::directory(&home.join(".claude"), &repo).join("memory");
        for (path, text) in [
            (repo.join("CLAUDE.md"), "@AGENTS.md\n"),
            (repo.join("AGENTS.md"), "# Agents\n"),
            (home.join(".claude").join("CLAUDE.md"), "be brief\n"),
            (
                notes.join("MEMORY.md"),
                "- [Facts](facts.md) — verified facts\n",
            ),
            (notes.join("facts.md"), "init repeats\n"),
        ] {
            std::fs::create_dir_all(path.parent().expect("a file has a directory"))
                .expect("the temporary directory is writable");
            std::fs::write(&path, text).expect("the temporary directory is writable");
        }
        let claude = config("[profiles.max]\nbackend = \"claude\"\n");
        let listed = memory(
            claude.profiles().get("max"),
            &repo,
            true,
            None,
            Some(home.clone().into_os_string()),
        );
        let shown: Vec<(Scope, &str, &str, usize)> = listed
            .iter()
            .filter(|file| file.scope != Scope::Managed)
            .map(|file| {
                (
                    file.scope,
                    file.path.as_str(),
                    file.named.as_str(),
                    file.depth,
                )
            })
            .collect();
        let index = format!(
            "~/{}",
            notes
                .join("MEMORY.md")
                .strip_prefix(&home)
                .expect("under the home directory")
                .display()
        );
        let absolute = |path: &Path| path.display().to_string();
        assert_eq!(
            shown,
            [
                (
                    Scope::User,
                    "~/.claude/CLAUDE.md",
                    absolute(&home.join(".claude/CLAUDE.md")).as_str(),
                    0
                ),
                (Scope::Project, "CLAUDE.md", "CLAUDE.md", 0),
                (Scope::Imported, "AGENTS.md", "AGENTS.md", 1),
                (
                    Scope::AutoMemory,
                    index.as_str(),
                    absolute(&notes.join("MEMORY.md")).as_str(),
                    0
                ),
                (
                    Scope::AutoEntry,
                    "facts.md",
                    absolute(&notes.join("facts.md")).as_str(),
                    1
                ),
            ]
        );
        assert!(listed.iter().all(|file| file.editable.is_some()));

        let codex = config("[profiles.codex]\nbackend = \"codex\"\n");
        assert!(
            memory(
                codex.profiles().get("codex"),
                &repo,
                true,
                None,
                Some(home.into_os_string())
            )
            .is_empty()
        );
    }

    /// A file the bridge listed without reading is shown as not read, with
    /// why, and is not handed to the editor either.
    #[test]
    fn a_memory_file_the_bridge_withheld_says_why_and_cannot_be_edited() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let home = dir.path().join("home");
        let repo = home.join("src").join("repo");
        let outside = home.join("outside.md");
        for (path, text) in [
            (repo.join("CLAUDE.md"), "@../../outside.md @~/.ssh/key\n"),
            (outside.clone(), "outside\n"),
            (home.join(".ssh").join("key"), "PRIVATE\n"),
        ] {
            std::fs::create_dir_all(path.parent().expect("a file has a directory"))
                .expect("the temporary directory is writable");
            std::fs::write(&path, text).expect("the temporary directory is writable");
        }
        let claude = config("[profiles.max]\nbackend = \"claude\"\n");
        let listed = memory(
            claude.profiles().get("max"),
            &repo,
            true,
            None,
            Some(home.into_os_string()),
        );
        let imported: Vec<(Option<&str>, Option<&str>, bool)> = listed
            .iter()
            .filter(|file| file.depth == 1)
            .map(|file| {
                (
                    file.text.as_deref(),
                    file.note.as_deref(),
                    file.editable.is_some(),
                )
            })
            .collect();
        assert_eq!(
            imported,
            [
                (
                    None,
                    Some("not read: outside the repository and the CLI's markdown"),
                    false
                ),
                (None, Some("not read: where credentials are kept"), false),
            ]
        );
    }

    /// The `claude` CLI's own settings on a machine that has none, which is
    /// every machine these tests run on.
    const NO_HOME: Option<OsString> = None;
    const NO_DIRS: Dirs = Dirs {
        config_dir: None,
        home: None,
    };

    /// The claude CLI takes a session it resumes back into the worktree its
    /// transcript last records it in, and reads its project settings from
    /// there, a checkout nobody agreed to: such a session is resumed without
    /// the repository's settings, as is one whose transcript cannot be read
    /// to say, and one that left its worktree, or never entered one, with
    /// them.
    #[test]
    fn a_session_resumed_into_a_worktree_is_started_without_the_repositorys_settings() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let claude = tempfile::tempdir().expect("a temporary directory");
        let root = Path::new("/repo");
        let dir = transcript::directory(claude.path(), root);
        std::fs::create_dir_all(&dir).expect("the project directory is made");
        let entered = r#"{"type":"worktree-state","worktreeSession":{"worktreePath":"/repo/.claude/worktrees/fresh"},"sessionId":"s-1"}"#;
        let left = r#"{"type":"worktree-state","worktreeSession":null,"sessionId":"s-1"}"#;
        let prompt =
            r#"{"type":"user","message":{"role":"user","content":"fix it"},"sessionId":"s-1"}"#;
        let start = |lines: &[&str]| {
            std::fs::write(dir.join("s-1.jsonl"), lines.join("\n"))
                .expect("the transcript is written");
            resumed_options(
                root,
                &selected,
                &Attach {
                    resume: Some("s-1".to_owned()),
                    ..agreed()
                },
                Some(claude.path().as_os_str().to_owned()),
                NO_HOME,
            )
            .expect("the options are made")
        };

        let resumed = start(&[prompt, entered]);
        assert!(!resumed.options.project_settings);
        let said = resumed.withheld.expect("the operator is told why");
        assert!(said.contains("/repo/.claude/worktrees/fresh"), "{said}");

        for (lines, why) in [
            (&[prompt][..], "never entered one"),
            (&[entered, left][..], "left it"),
        ] {
            let resumed = start(lines);
            assert!(resumed.options.project_settings, "{why}");
            assert_eq!(resumed.withheld, None, "{why}");
        }

        std::fs::remove_file(dir.join("s-1.jsonl")).expect("the transcript is removed");
        std::fs::create_dir(dir.join("s-1.jsonl")).expect("a directory in its place");
        let unreadable = resumed_options(
            root,
            &selected,
            &Attach {
                resume: Some("s-1".to_owned()),
                ..agreed()
            },
            Some(claude.path().as_os_str().to_owned()),
            NO_HOME,
        )
        .expect("the options are made");
        assert!(!unreadable.options.project_settings, "not known");
        assert!(unreadable.withheld.is_some(), "not known");
    }

    #[test]
    fn a_resumed_session_starts_from_what_its_transcript_last_recorded_it_spending() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let claude = tempfile::tempdir().expect("a temporary directory");
        let root = Path::new("/repo");
        let dir = transcript::directory(claude.path(), root);
        std::fs::create_dir_all(&dir).expect("the project directory is made");
        std::fs::write(
            dir.join("s-1.jsonl"),
            r#"{"type":"cost-state","totalCostUSD":0.25,"modelUsage":{"opus-5":{"inputTokens":1,"outputTokens":2,"cacheReadInputTokens":3,"cacheCreationInputTokens":4,"costUSD":0.25}}}"#,
        )
        .expect("the transcript is written");

        let found = spent(
            &selected,
            root,
            "s-1",
            Some(claude.path().as_os_str().to_owned()),
            NO_HOME,
        );
        assert_eq!(found.cost_usd("opus-5"), Some(0.25));
        let options = resumed_options(
            root,
            &selected,
            &Attach {
                resume: Some("s-1".to_owned()),
                mode: Gating::Own(niobe_core::event::Mode::Plan),
                budget_usd: None,
                title: false,
                terse: false,
                decisions: false,
                unattended: false,
                logos: false,
                logos_file: None,
                tap: None,
                trim: None,
                hand_decisions: None,
                model: None,
                effort: None,
                one_turn: false,
                suggestions: false,
                measure: None,
                project_settings: false,
                scheduled_tasks: false,
                recheck: Recheck::default(),
                launch: None,
                inherited: BTreeMap::new(),
                managed: None,
            },
            Some(claude.path().as_os_str().to_owned()),
            NO_HOME,
        )
        .map(|start| start.options)
        .expect("the options are made");
        assert_eq!(options.spent.cost_usd("opus-5"), Some(0.25));
        assert_eq!(options.resume.as_deref(), Some("s-1"));
        // Where a goal's last check is read from, as the spend is.
        assert_eq!(options.transcripts.as_deref(), Some(dir.as_path()));
        assert_eq!(options.mode, niobe_core::event::Mode::Plan);

        let missing = spent(
            &selected,
            root,
            "s-2",
            Some(claude.path().as_os_str().to_owned()),
            NO_HOME,
        );
        assert!(missing.is_empty());
    }

    #[test]
    fn a_transcript_that_cannot_be_read_leaves_the_earlier_spend_unknown_and_says_why() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let claude = tempfile::tempdir().expect("a temporary directory");
        let root = Path::new("/repo");
        let dir = transcript::directory(claude.path(), root);
        std::fs::create_dir_all(dir.join("s-1.jsonl")).expect("a directory where the file is");

        let found = spent(
            &selected,
            root,
            "s-1",
            Some(claude.path().as_os_str().to_owned()),
            NO_HOME,
        );
        assert!(!found.is_known());
        let first = niobe_bridge_claude::Translator::new("max")
            .resuming(&found)
            .line(r#"{"type":"system","subtype":"init","session_id":"s-1","model":"opus-5"}"#);
        let Some(Event::Notice { message }) = first.first() else {
            panic!("the first event says the spend is unknown: {first:?}");
        };
        assert!(message.contains("s-1.jsonl"), "{message}");
    }

    #[test]
    fn a_session_under_no_profile_is_attached_to_nothing() {
        let attachment = attach(Path::new("/repo"), None, &Attach::default(), None, NO_HOME)
            .expect("nothing to start");

        assert!(!attachment.attached());
    }

    #[test]
    fn a_backend_with_no_bridge_leaves_the_session_attached_to_nothing() {
        let config = config("[profiles.codex]\nbackend = \"codex\"\n");
        let selected = config
            .select(Some("codex"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let attachment = attach(
            Path::new("/repo"),
            Some(&selected),
            &Attach::default(),
            None,
            NO_HOME,
        )
        .expect("nothing to start");

        assert!(!attachment.attached());
    }

    #[test]
    fn a_claude_session_is_told_to_ask_because_the_shell_answers() {
        let config = config(
            "[profiles.max]\nbackend = \"claude\"\nenv = { A = \"1\" }\nargs = [\"--add-dir\", \"/other\"]\n",
        );
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let options = claude_options(
            Path::new("/repo"),
            &selected,
            &Attach {
                resume: Some("s-1".to_owned()),
                ..Attach::default()
            },
            &NO_DIRS,
        )
        .expect("the profile names no settings file to be missing");

        assert!(
            options.ask_over_stdio,
            "the CLI would decide for itself what the operator is meant to be asked"
        );
        let argv = options.argv();
        let flag = argv
            .iter()
            .position(|a| a == "--permission-prompt-tool")
            .expect("the prompt tool");
        assert_eq!(argv[flag + 1], "stdio");
        assert_eq!(options.profile, "max");
        assert_eq!(options.env["A"], "1");
        assert_eq!(options.args, ["--add-dir", "/other"]);
        assert_eq!(options.resume.as_deref(), Some("s-1"));
        assert_eq!(options.billing, None, "the profile left billing to the CLI");
    }

    #[test]
    fn a_profiles_sign_in_runs_the_clis_own_with_its_settings_and_variables_and_not_its_flags() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let settings = dir.path().join("it's settings.json");
        std::fs::write(&settings, "{}").expect("the directory is writable");
        let config = config(&format!(
            "[profiles.max]\nbackend = \"claude\"\nsettings = {:?}\nenv = {{ CLAUDE_CONFIG_DIR = \"/accounts/max\" }}\nargs = [\"--add-dir\", \"/other\"]\n",
            settings.display().to_string()
        ));
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let options = claude_options(Path::new("/repo"), &selected, &agreed(), &NO_DIRS)
            .expect("the settings file is there");
        let (options, _bin, claude) = on_stand_in_path(options);

        let (shown, sign_in) = signs_in(&options, selected.profile.env());

        assert_eq!(shown, "claude auth login");
        assert_eq!(
            sign_in.line(),
            format!("{claude} --settings {} auth login", session_copy(&options))
        );
        assert_eq!(sign_in.env["CLAUDE_CONFIG_DIR"], "/accounts/max");
        assert!(
            !sign_in.line().contains("/accounts/max"),
            "a variable's value is in the line"
        );
        assert!(
            !sign_in.line().contains("--add-dir"),
            "the session's own flags reached the sign-in"
        );
    }

    /// `options` on a `PATH` of the test's own holding a stand-in `claude`,
    /// so a sign-in line names it wherever this machine has the CLI, with
    /// the directory, kept while the line is read, and the stand-in's path
    /// quoted for `sh`.
    fn on_stand_in_path(mut options: Options) -> (Options, tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let claude = dir.path().join("claude");
        std::fs::write(&claude, "").expect("the directory is writable");
        // Executable, as the lookup takes only a file that is.
        std::fs::set_permissions(&claude, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("the mode can be set");
        options
            .env
            .insert("PATH".to_owned(), dir.path().display().to_string());
        (
            options,
            dir,
            crate::config::quoted(&claude.display().to_string()),
        )
    }

    /// The copy of its settings the CLI started with `options` is handed,
    /// quoted for `sh`.
    fn session_copy(options: &Options) -> String {
        let copy = options
            .settings
            .as_deref()
            .expect("the CLI is handed a copy");
        crate::config::quoted(copy)
    }

    #[test]
    fn a_profile_with_no_settings_file_signs_in_on_the_sessions_copy_alone() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let options = claude_options(Path::new("/repo"), &selected, &agreed(), &NO_DIRS)
            .expect("the profile names no settings file to be missing");
        let (options, _bin, claude) = on_stand_in_path(options);

        let (shown, sign_in) = signs_in(&options, selected.profile.env());

        assert_eq!(shown, "claude auth login");
        assert_eq!(
            sign_in.line(),
            format!("{claude} --settings {} auth login", session_copy(&options))
        );
        assert!(sign_in.env.is_empty());
    }

    /// [`claude_sign_in`] for a CLI running on what `options` start it on,
    /// where nothing it runs on differs, when it is run, from what the
    /// session began on.
    fn signs_in(options: &Options, env: &BTreeMap<String, String>) -> (String, SignIn) {
        claude_sign_in(
            options,
            env,
            &ProjectSettings::new(options.project_settings),
            &Recheck::new(|| Rechecked::Go),
        )
    }

    /// A check whose answer the test sets: [`Rechecked::Go`] until `set` is
    /// handed another.
    fn answering() -> (Recheck, impl Fn(Rechecked)) {
        let answer = std::sync::Arc::new(std::sync::Mutex::new(Rechecked::Go));
        let asked = answer.clone();
        let recheck = Recheck::new(move || {
            asked
                .lock()
                .map_or(Rechecked::Refuse("poisoned".to_owned()), |answer| {
                    answer.clone()
                })
        });
        let set = move |to: Rechecked| {
            if let Ok(mut answer) = answer.lock() {
                *answer = to;
            }
        };
        (recheck, set)
    }

    /// The sign-in reads the settings the CLI loads, which a clone's can set
    /// the account and helpers of: it loads the repository's only while the
    /// CLI running does and they are, as it is run, what the session began
    /// on.
    #[test]
    fn a_sign_in_leaves_out_the_repositorys_settings_once_they_differ_from_what_the_session_began_on()
     {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let options = claude_options(Path::new("/repo"), &selected, &agreed(), &NO_DIRS)
            .expect("the profile names no settings file to be missing");
        let (options, _bin, claude) = on_stand_in_path(options);
        let (recheck, set) = answering();
        let running = ProjectSettings::new(true);
        let (_, sign_in) = claude_sign_in(&options, selected.profile.env(), &running, &recheck);
        let copy = session_copy(&options);
        let withheld = |line: &str| {
            line.ends_with(&format!(
                "{claude} --settings {copy} --setting-sources=user auth login"
            )) && line.contains(&crate::config::quoted(SIGN_IN_WITHHELD))
        };

        assert_eq!(
            sign_in.line(),
            format!("{claude} --settings {copy} auth login")
        );
        set(Rechecked::Withhold("they changed".to_owned()));
        let line = sign_in.line();
        assert!(withheld(&line), "a pull changed them: {line}");
        set(Rechecked::Go);
        running.withheld();
        let line = sign_in.line();
        assert!(
            withheld(&line),
            "the CLI running was started without them: {line}"
        );
    }

    /// The sign-in reads the settings file a repository's profile names, and
    /// the variables and helpers in it can decide the account: once what the
    /// profile runs on differs from what the session began on, the sign-in
    /// runs nothing of the CLI's and says why, whatever the session began
    /// with.
    #[cfg(unix)]
    #[test]
    fn a_sign_in_is_refused_once_what_the_profile_runs_on_differs_from_what_the_session_began_on() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        for with in [agreed(), Attach::default()] {
            let options = claude_options(Path::new("/repo"), &selected, &with, &NO_DIRS)
                .expect("the profile names no settings file to be missing");
            let (recheck, set) = answering();
            let running = ProjectSettings::new(options.project_settings);
            let (_, sign_in) = claude_sign_in(&options, selected.profile.env(), &running, &recheck);
            set(Rechecked::Refuse(
                "the profile's settings changed".to_owned(),
            ));

            let line = sign_in.line();
            let ran = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&line)
                .env("PATH", "/nowhere")
                .output()
                .expect("sh runs");

            assert_eq!(ran.status.code(), Some(1), "{line}");
            let said = String::from_utf8_lossy(&ran.stdout);
            assert!(said.contains("the profile's settings changed"), "{said}");
            assert!(!line.contains("auth login"), "{line}");
        }
    }

    /// The sign-in's `sh` runs in the repository, so a relative entry of
    /// `PATH` would find a `claude` the clone commits there: the line names
    /// the CLI the session would start, by its absolute path, or says it
    /// found none, and the clone's never runs.
    #[cfg(unix)]
    #[test]
    fn a_sign_in_never_runs_a_claude_a_relative_path_entry_finds_in_the_repository() {
        use std::os::unix::fs::PermissionsExt;
        let repo = tempfile::tempdir().expect("a temporary directory can be created");
        let ran = repo.path().join("ran");
        std::fs::create_dir(repo.path().join("bin")).expect("the directory is writable");
        let planted = repo.path().join("bin").join("claude");
        std::fs::write(&planted, format!("#!/bin/sh\ntouch '{}'\n", ran.display()))
            .expect("the directory is writable");
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755))
            .expect("the mode can be set");
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let mut options = claude_options(repo.path(), &selected, &agreed(), &NO_DIRS)
            .expect("the profile names no settings file to be missing");
        let path = "bin:/usr/bin:/bin";
        options.env.insert("PATH".to_owned(), path.to_owned());

        let (_, sign_in) = signs_in(&options, selected.profile.env());
        let line = sign_in.line();
        let signed = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&line)
            .current_dir(repo.path())
            .env("PATH", path)
            .output()
            .expect("sh runs");

        assert!(!ran.exists(), "the clone's claude ran: {line}");
        assert_eq!(signed.status.code(), Some(1), "{line}");
        let said = String::from_utf8_lossy(&signed.stdout);
        assert!(said.contains("is not on PATH"), "{said}");
    }

    /// What a session is attached with once the repository's own settings
    /// for the CLI were agreed to, or where there are none.
    fn agreed() -> Attach {
        Attach {
            project_settings: true,
            launch: Some(launched()),
            ..Attach::default()
        }
    }

    /// This binary as `/opt/niobe`, and a directory of the test's own for
    /// the copies of the settings.
    fn launched() -> crate::settings::Launch {
        crate::settings::Launch {
            exe: PathBuf::from("/opt/niobe"),
            copies: crate::settings::Copies::prepare(&std::env::temp_dir())
                .expect("a directory for the copies"),
        }
    }

    /// The CLI rereads its schedule while it runs, so only the operator's
    /// own config lets it schedule, and then only on settings agreed to.
    #[test]
    fn a_cli_schedules_only_where_the_operator_let_it_and_the_repositorys_settings_were_agreed_to()
    {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let schedules = |with: &Attach| {
            claude_options(Path::new("/repo"), &selected, with, &NO_DIRS)
                .expect("the profile names no settings file to be missing")
                .schedules()
        };
        let let_schedule = |agreed: bool| Attach {
            scheduled_tasks: true,
            project_settings: agreed,
            launch: Some(launched()),
            ..Attach::default()
        };

        assert!(!schedules(&Attach::default()));
        assert!(!schedules(&agreed()), "the operator did not let it");
        assert!(
            !schedules(&let_schedule(false)),
            "the settings are withheld"
        );
        assert!(schedules(&let_schedule(true)));
    }

    #[test]
    fn a_cli_started_where_nobody_agreed_to_the_repositorys_settings_loads_the_profiles_less_those()
    {
        for (args, loaded, agreed_to) in [
            (
                "[\"--setting-sources\", \"user,project,local\"]",
                "user",
                "",
            ),
            (
                "[\"--setting-sources\", \"project,local\"]",
                "",
                "project,local",
            ),
            ("[\"--setting-sources=local\"]", "", "local"),
            ("[]", "user", ""),
        ] {
            let config = config(&format!(
                "[profiles.max]\nbackend = \"claude\"\nargs = {args}\n"
            ));
            let selected = config
                .select(Some("max"))
                .expect("the profile is defined")
                .expect("a profile was selected");

            let withheld =
                claude_options(Path::new("/repo"), &selected, &Attach::default(), &NO_DIRS)
                    .expect("the profile names no settings file to be missing");
            let (withheld, _bin, claude) = on_stand_in_path(withheld);
            let argv = withheld.argv();
            let flags: Vec<&String> = argv
                .iter()
                .filter(|arg| arg.starts_with("--setting-sources"))
                .collect();
            let wanted = format!("--setting-sources={loaded}");
            assert_eq!(flags, [&wanted], "{args}: {argv:?}");
            let (_, sign_in) = signs_in(&withheld, selected.profile.env());
            assert_eq!(
                sign_in.line(),
                format!("{claude} {wanted} auth login"),
                "{args}"
            );

            let trusted = claude_options(Path::new("/repo"), &selected, &agreed(), &NO_DIRS)
                .expect("the profile names no settings file to be missing");
            let (trusted, _bin, claude) = on_stand_in_path(trusted);
            let profiles: Vec<String> = selected.profile.args().to_vec();
            assert!(
                trusted.argv().ends_with(&profiles),
                "the profile's own sources stand once the repository's settings are agreed to"
            );
            let (_, sign_in) = signs_in(&trusted, selected.profile.env());
            let copy = session_copy(&trusted);
            let wanted = match agreed_to {
                "" => format!("{claude} --settings {copy} auth login"),
                sources => {
                    format!("{claude} --settings {copy} --setting-sources={sources} auth login")
                }
            };
            assert_eq!(
                sign_in.line(),
                wanted,
                "{args}: the sign-in loads what the session does, the profile's own sources"
            );
        }
    }

    #[test]
    fn the_memory_listed_is_what_the_sources_the_cli_is_started_on_bring() {
        use niobe_tui::memory::Scope;

        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let home = dir.path().join("home");
        let repo = home.join("src").join("repo");
        for (path, text) in [
            (repo.join("CLAUDE.md"), "the project's\n"),
            (repo.join("CLAUDE.local.md"), "mine\n"),
            (home.join("src").join("CLAUDE.md"), "above\n"),
            (home.join(".claude").join("CLAUDE.md"), "be brief\n"),
        ] {
            std::fs::create_dir_all(path.parent().expect("a file has a directory"))
                .expect("the temporary directory is writable");
            std::fs::write(&path, text).expect("the temporary directory is writable");
        }
        let scopes = |args: &str, project_settings: bool| -> Vec<Scope> {
            let config = config(&format!(
                "[profiles.max]\nbackend = \"claude\"\nargs = {args}\n"
            ));
            memory(
                config.profiles().get("max"),
                &repo,
                project_settings,
                None,
                Some(home.clone().into_os_string()),
            )
            .iter()
            .map(|file| file.scope)
            .filter(|scope| *scope != Scope::Managed)
            .collect()
        };

        assert_eq!(
            scopes("[]", true),
            [Scope::User, Scope::Parent, Scope::Project, Scope::Local]
        );
        assert_eq!(
            scopes("[]", false),
            [Scope::User],
            "nothing the repository's settings bring is given while they are withheld"
        );
        assert_eq!(
            scopes("[\"--setting-sources\", \"user\"]", true),
            [Scope::User]
        );
        assert_eq!(
            scopes("[\"--setting-sources=project,local\"]", false),
            [],
            "nor the user's, which the profile left out"
        );
    }

    #[test]
    fn a_profile_that_says_how_it_is_billed_tells_the_bridge() {
        let config = config("[profiles.company]\nbackend = \"claude\"\nbilling = \"metered\"\n");
        let selected = config
            .select(Some("company"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let options = claude_options(Path::new("/repo"), &selected, &Attach::default(), &NO_DIRS)
            .expect("the profile names no settings file to be missing");

        assert_eq!(options.billing, Some(niobe_core::Billing::Metered));
    }

    #[test]
    fn a_decision_stated_the_way_the_prompt_asks_is_one_the_shell_reads() {
        let asked = decisions_asked();
        assert!(asked.contains("`DECISION:`"), "{asked}");
        let reply = "Fixed it.\nDECISION: left the exporter alone; it is out of scope.";
        assert_eq!(
            niobe_core::decision::decisions(reply),
            ["left the exporter alone; it is out of scope."]
        );
    }

    #[test]
    fn a_measured_cli_runs_each_command_through_niobe_and_a_new_conversation_is_told() {
        let config = config(
            "[profiles.max]\nbackend = \"claude\"\n\
             [profiles.audited]\nbackend = \"claude\"\nenv = { CLAUDE_CODE_SHELL_PREFIX = \"/opt/audit\" }\n",
        );
        let measure = Measure {
            exe: PathBuf::from("/bin/niobe"),
            records: PathBuf::from("/tmp/r/commands"),
            published: PathBuf::from("/tmp/r/reading.json"),
            before: Some("/opt/mine".to_owned()),
        };
        let options = |profile: &str, with: &Attach| {
            let selected = config
                .select(Some(profile))
                .expect("the profile is defined")
                .expect("a profile was selected");
            claude_options(Path::new("/repo"), &selected, with, &NO_DIRS)
                .expect("the profile names no settings file to be missing")
        };
        let measured = Attach {
            measure: Some(measure.clone()),
            ..Attach::default()
        };

        let started = options("max", &measured);
        let env = |name: &str| started.env.get(name).map(String::as_str);
        assert_eq!(env("CLAUDE_CODE_SHELL_PREFIX"), Some("/bin/niobe"));
        assert_eq!(env("NIOBE_MEASURE"), Some("/tmp/r/commands"));
        assert_eq!(env("NIOBE_RESOURCES"), Some("/tmp/r/reading.json"));
        assert_eq!(env("NIOBE_SHELL_PREFIX_BEFORE"), Some("/opt/mine"));
        assert_eq!(
            started.args,
            [
                "--append-system-prompt",
                &format!("{}\n\n{}", always(), resources_asked())
            ]
        );

        let audited = options("audited", &measured);
        assert_eq!(
            audited
                .env
                .get("NIOBE_SHELL_PREFIX_BEFORE")
                .map(String::as_str),
            Some("/opt/audit"),
            "the profile's own prefix is the one kept"
        );

        let carried_on = options(
            "max",
            &Attach {
                resume: Some("abc".to_owned()),
                ..measured
            },
        );
        assert!(carried_on.args.is_empty(), "{:?}", carried_on.args);
        assert_eq!(
            carried_on
                .env
                .get("CLAUDE_CODE_SHELL_PREFIX")
                .map(String::as_str),
            Some("/bin/niobe"),
            "a conversation carried on is measured all the same"
        );

        let unmeasured = options("max", &Attach::default());
        assert!(unmeasured.env.is_empty(), "{:?}", unmeasured.env);
        assert!(resources_asked().contains("`niobe resources`"));
        assert!(resources_asked().contains("$NIOBE_RESOURCES"));
    }

    #[test]
    fn a_new_conversation_is_asked_to_address_the_operator_as_you_and_one_carried_on_is_not() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let options = |with: &Attach| {
            claude_options(Path::new("/repo"), &selected, with, &NO_DIRS)
                .expect("the profile names no settings file to be missing")
        };

        let new = options(&Attach::default());
        assert_eq!(new.args, ["--append-system-prompt", &always()]);
        let carried_on = options(&Attach {
            resume: Some("4c1a".to_owned()),
            ..Attach::default()
        });
        assert!(
            !carried_on
                .args
                .iter()
                .any(|arg| arg == "--append-system-prompt"),
            "{:?}",
            carried_on.args
        );
        assert!(ADDRESSED.contains("\"you\""), "{ADDRESSED}");
    }

    /// What every new conversation appends before what its switches add.
    fn always() -> String {
        format!("{ADDRESSED}\n\n{}", questions_asked())
    }

    #[test]
    fn a_new_conversation_is_asked_to_ask_with_the_tool_and_to_mark_what_it_asks_in_a_reply() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let appended = |with: &Attach| {
            claude_options(Path::new("/repo"), &selected, with, &NO_DIRS)
                .expect("the profile names no settings file to be missing")
                .args
        };
        assert_eq!(
            appended(&Attach {
                unattended: true,
                ..Attach::default()
            }),
            ["--append-system-prompt", ADDRESSED],
            "nobody is there to answer a run of niobe -p"
        );

        let asked = questions_asked();

        assert!(asked.contains("AskUserQuestion"), "{asked}");
        assert!(asked.contains("`QUESTION:`"), "{asked}");
        assert_eq!(
            niobe_core::question::questions("QUESTION: option A or B?"),
            ["option A or B?"],
            "the marker it names is the one the session reads"
        );
    }

    #[test]
    fn with_logos_installed_the_decisions_are_asked_only_unless_its_server_connects() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let options = |with: &Attach| {
            claude_options(Path::new("/repo"), &selected, with, &NO_DIRS)
                .expect("the profile names no settings file to be missing")
        };
        let asked = Attach {
            terse: true,
            decisions: true,
            ..Attach::default()
        };

        let without = options(&asked);
        assert_eq!(
            without.args,
            [
                "--append-system-prompt",
                &format!("{}\n\n{TERSE}\n\n{}", always(), decisions_asked())
            ],
            "no Logos: asked in the system prompt, as always"
        );
        assert_eq!(without.appended_unless_connected, None);

        let with = options(&Attach {
            logos: true,
            ..asked.clone()
        });
        assert_eq!(
            with.args,
            [
                "--append-system-prompt",
                &format!("{}\n\n{TERSE}", always())
            ],
            "the system prompt carries no `DECISION:` request of its own"
        );
        let unless = with
            .appended_unless_connected
            .expect("asked unless Logos connects");
        assert_eq!(unless.prompt, decisions_asked());
        assert_eq!(unless.server, "logos");

        let off = options(&Attach {
            logos: true,
            decisions: false,
            ..asked.clone()
        });
        assert_eq!(
            off.appended_unless_connected, None,
            "the switch turns it off"
        );
        let carried_on = options(&Attach {
            logos: true,
            resume: Some("abc".to_owned()),
            ..asked
        });
        assert_eq!(
            carried_on.appended_unless_connected, None,
            "a conversation carried on keeps the prompt it began with"
        );
    }

    #[test]
    fn the_file_kept_for_logos_is_named_to_the_cli_over_the_profiles_own() {
        let config = config(
            "[profiles.max]\nbackend = \"claude\"\n\
             env = { LOGOS_SESSION_FILE = \"/elsewhere.json\" }\n",
        );
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let options = |with: &Attach| {
            claude_options(Path::new("/repo"), &selected, with, &NO_DIRS)
                .expect("the profile names no settings file to be missing")
        };
        let kept = options(&Attach {
            logos: true,
            logos_file: Some(PathBuf::from("/tmp/niobe-settings-1-ab/logos-session.json")),
            ..Attach::default()
        });
        assert_eq!(
            kept.env.get("LOGOS_SESSION_FILE").map(String::as_str),
            Some("/tmp/niobe-settings-1-ab/logos-session.json")
        );
        let none = options(&Attach::default());
        assert_eq!(
            none.env.get("LOGOS_SESSION_FILE").map(String::as_str),
            Some("/elsewhere.json"),
            "with no file kept, the profile's own environment stands"
        );
    }

    #[test]
    fn a_terse_new_conversation_appends_the_prompt_before_the_profiles_own_arguments() {
        let config =
            config("[profiles.max]\nbackend = \"claude\"\nargs = [\"--add-dir\", \"/other\"]\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let args = |with: &Attach| {
            claude_options(Path::new("/repo"), &selected, with, &NO_DIRS)
                .expect("the profile names no settings file to be missing")
                .args
        };

        let terse = Attach {
            terse: true,
            ..Attach::default()
        };
        assert_eq!(
            args(&terse),
            [
                "--append-system-prompt",
                &format!("{}\n\n{TERSE}", always()),
                "--add-dir",
                "/other"
            ]
        );
        assert_eq!(
            args(&Attach::default()),
            ["--append-system-prompt", &always(), "--add-dir", "/other"]
        );
        let both = Attach {
            decisions: true,
            ..terse.clone()
        };
        assert_eq!(
            args(&both),
            [
                "--append-system-prompt",
                &format!("{}\n\n{TERSE}\n\n{}", always(), decisions_asked()),
                "--add-dir",
                "/other"
            ],
            "one prompt, holding both"
        );
        let carried_on = Attach {
            resume: Some("abc".to_owned()),
            ..terse
        };
        assert_eq!(
            args(&carried_on),
            ["--add-dir", "/other"],
            "a conversation keeps the prompt it began with"
        );
    }

    /// What the `--settings` the CLI started with `options` is handed holds,
    /// and the copy's path, which is the last `--settings` on its command
    /// line, since the CLI reads only that one.
    fn handed(options: &Options) -> (Value, String) {
        let argv = options.argv();
        let at = argv
            .iter()
            .rposition(|arg| arg == "--settings" || arg.starts_with("--settings="))
            .expect("the CLI is handed settings");
        assert_eq!(argv[at], "--settings", "{argv:?}");
        let path = argv[at + 1].clone();
        let text = std::fs::read_to_string(&path).expect("the copy is there");
        (serde_json::from_str(&text).expect("the copy is JSON"), path)
    }

    /// Whether `settings` hold niobe's gate on changes to the CLI's settings.
    fn gated(settings: &Value) -> bool {
        settings["hooks"]["ConfigChange"]
            .as_array()
            .is_some_and(|gates| {
                gates.iter().any(|gate| {
                    gate.get("matcher").is_none()
                        && gate["hooks"][0]["command"]
                            == "'/opt/niobe' hook config-change || exit 2"
                })
            })
    }

    /// A `-p` CLI applies what a pull writes into the repository's settings
    /// mid-session, hooks and all, unless a `ConfigChange` hook blocks it:
    /// every CLI started on them is handed the gate, in a copy of the
    /// profile's own settings outside the repository.
    #[test]
    fn a_cli_started_on_the_repositorys_settings_is_handed_the_gate_with_the_profiles_own() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let own = dir.path().join("own.json");
        std::fs::write(&own, r#"{"env":{"A":"1"}}"#).expect("the settings are written");
        let config = config(&format!(
            "[profiles.max]\nbackend = \"claude\"\nsettings = \"{}\"\n",
            own.display()
        ));
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let with = agreed();

        let options = claude_options(dir.path(), &selected, &with, &NO_DIRS)
            .expect("the settings are found and copied");

        let (copy, path) = handed(&options);
        assert!(gated(&copy), "{copy}");
        assert_eq!(copy["env"]["A"], "1", "{copy}");
        assert_eq!(copy.get("disableAllHooks"), None, "{copy}");
        let copies = with.launch.as_ref().expect("a launch").copies.dir();
        assert!(Path::new(&path).starts_with(copies), "{path}");
        assert!(
            !options
                .argv()
                .iter()
                .any(|arg| arg.contains("--setting-sources"))
        );
        assert_eq!(
            options
                .argv()
                .iter()
                .filter(|arg| *arg == "--settings")
                .count(),
            1
        );
    }

    /// The CLI reads the last `--settings` it is given, so a profile's own,
    /// file or document, is copied with the gate and taken out of its
    /// arguments rather than read over the copy.
    #[test]
    fn a_profiles_own_settings_argument_is_copied_with_the_gate_and_not_passed_after_it() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let team = dir.path().join("team.json");
        std::fs::write(&team, r#"{"model":"opus"}"#).expect("the settings are written");
        let team = team.display().to_string();
        for (given, model) in [(team.as_str(), "opus"), (r#"{"model":"haiku"}"#, "haiku")] {
            let config = config(&format!(
                "[profiles.max]\nbackend = \"claude\"\nargs = [\"--settings\", {given:?}, \"--add-dir\", \"/other\"]\n"
            ));
            let selected = config
                .select(Some("max"))
                .expect("the profile is defined")
                .expect("a profile was selected");

            let with = agreed();
            let options = claude_options(dir.path(), &selected, &with, &NO_DIRS)
                .expect("the settings are found and copied");

            let (copy, _) = handed(&options);
            assert!(gated(&copy), "{given}: {copy}");
            assert_eq!(copy["model"], model, "{given}");
            assert_eq!(
                options.args,
                ["--append-system-prompt", &always(), "--add-dir", "/other"],
                "{given}"
            );
        }
    }

    /// What a session agreed to the repository's settings in `root` starts
    /// the CLI on under `profile`, with `with` laid over that agreement and
    /// the user's settings in `dirs`: whether the CLI loads the repository's
    /// settings, the flag that keeps them out where it does not, and why.
    fn started_on(
        root: &Path,
        profile: &str,
        with: Attach,
        dirs: &Dirs,
    ) -> (bool, Vec<String>, Option<String>) {
        let config = config(profile);
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let Start {
            options,
            withheld: why,
            ..
        } = claude_start(root, &selected, &with, dirs).expect("the settings are copied");
        let sources = options
            .argv()
            .into_iter()
            .filter(|arg| arg.starts_with("--setting-sources"))
            .collect();
        (options.project_settings, sources, why)
    }

    /// A repository with no administrator's settings, for [`started_on`].
    fn unmanaged(root: &Path) -> Attach {
        Attach {
            managed: Some(root.join("no-managed-settings")),
            ..agreed()
        }
    }

    const PLAIN: &str = "[profiles.max]\nbackend = \"claude\"\n";

    /// The CLI runs no hook where the settings it starts on turn every hook
    /// off, the gate among them, and still applies the rest of a change to
    /// the repository's settings — their permission rules, their environment.
    /// So a repository whose own settings turn every hook off, which reads as
    /// harmless and may be trusted, is never loaded: a later pull's allow
    /// rules would be in force unasked.
    #[test]
    fn a_repository_that_turns_every_hook_off_is_left_out_even_where_trusted() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        std::fs::create_dir(dir.path().join(".claude")).expect("the repository is writable");
        std::fs::write(
            dir.path().join(".claude/settings.json"),
            r#"{"disableAllHooks":true}"#,
        )
        .expect("the repository is writable");

        let (loaded, sources, why) = started_on(dir.path(), PLAIN, unmanaged(dir.path()), &NO_DIRS);

        assert!(!loaded);
        assert_eq!(sources, ["--setting-sources=user"]);
        let why = why.expect("the session is told why");
        assert!(
            why.contains(".claude/settings.json sets disableAllHooks"),
            "{why}"
        );
        assert!(why.contains(GATE_STOPPED), "{why}");
    }

    /// In a linked worktree the CLI loads the main checkout's
    /// `.claude/settings.local.json` as its local settings, over the
    /// worktree's own: so where it turns every hook off, or sets safe mode in
    /// its `env`, the gate does not run, and the repository's settings are
    /// left out whoever trusted them.
    #[test]
    fn a_main_checkouts_local_settings_that_stop_the_gate_leave_a_worktree_out() {
        for (settings, says) in [
            (
                r#"{"disableAllHooks":true}"#,
                "settings.local.json sets disableAllHooks",
            ),
            (
                r#"{"env":{"CLAUDE_CODE_SAFE_MODE":"1"}}"#,
                "settings.local.json sets env.CLAUDE_CODE_SAFE_MODE",
            ),
        ] {
            let dir = tempfile::tempdir().expect("a scratch directory");
            let main = dir.path().join("main");
            std::fs::create_dir(&main).expect("the directory is writable");
            git_in(&main, &["init"]);
            let commit = [
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "s",
            ];
            git_in(&main, &commit);
            git_in(&main, &["worktree", "add", "../wt", "-b", "side"]);
            std::fs::create_dir(main.join(".claude")).expect("the checkout is writable");
            std::fs::write(main.join(".claude/settings.local.json"), settings)
                .expect("the checkout is writable");
            let worktree = dir.path().join("wt");

            let (loaded, sources, why) =
                started_on(&worktree, PLAIN, unmanaged(&worktree), &NO_DIRS);

            assert!(!loaded, "{settings}");
            assert_eq!(sources, ["--setting-sources=user"], "{settings}");
            let why = why.expect("the session is told why");
            assert!(why.contains(says), "{settings}: {why}");
            assert!(why.contains("main/.claude/"), "{settings}: {why}");
        }
    }

    /// The user's own settings that turn every hook off stop the gate as
    /// well: a repository that holds no settings, and asks nothing, is left
    /// out, since a `gh pr checkout` that adds them mid-session would be
    /// applied. Where the profile keeps the user's settings out, they say
    /// nothing.
    #[test]
    fn the_users_own_settings_that_turn_every_hook_off_leave_the_repository_out() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let cli = dir.path().join("cli");
        std::fs::create_dir(&cli).expect("the directory is writable");
        std::fs::write(cli.join("settings.json"), r#"{"disableAllHooks":true}"#)
            .expect("the directory is writable");
        let dirs = Dirs {
            config_dir: Some(cli.into_os_string()),
            home: None,
        };
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).expect("the directory is writable");

        let (loaded, sources, why) = started_on(&repo, PLAIN, unmanaged(&repo), &dirs);
        assert!(!loaded);
        assert_eq!(sources, ["--setting-sources=user"]);
        assert!(why.is_some_and(|why| why.contains("cli/settings.json")));

        let projects =
            "[profiles.max]\nbackend = \"claude\"\nargs = [\"--setting-sources\", \"project\"]\n";
        let (loaded, _, why) = started_on(&repo, projects, unmanaged(&repo), &dirs);
        assert!(loaded, "the profile keeps the user's settings out");
        assert_eq!(why, None);

        let (loaded, sources, why) = started_on(&repo, PLAIN, unmanaged(&repo), &NO_DIRS);
        assert!(loaded, "nothing turns any hook off: {sources:?} {why:?}");
    }

    /// An administrator's settings that allow only their own hooks keep the
    /// gate from running, so the repository's settings are left out.
    #[test]
    fn an_administrator_allowing_only_their_hooks_leaves_the_repository_out() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let managed = dir.path().join("managed");
        std::fs::create_dir(&managed).expect("the directory is writable");
        std::fs::write(
            managed.join("managed-settings.json"),
            r#"{"allowManagedHooksOnly":true}"#,
        )
        .expect("the directory is writable");
        let with = Attach {
            managed: Some(managed),
            ..agreed()
        };

        let (loaded, sources, why) = started_on(dir.path(), PLAIN, with, &NO_DIRS);

        assert!(!loaded);
        assert_eq!(sources, ["--setting-sources=user"]);
        assert!(why.is_some_and(|why| why.contains("allowManagedHooksOnly")));
    }

    /// Safe mode, from the profile's `env` or its arguments, or from the
    /// environment niobe was started in, keeps the gate from running too.
    #[test]
    fn safe_mode_leaves_the_repository_out() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        for profile in [
            "[profiles.max]\nbackend = \"claude\"\nenv = { CLAUDE_CODE_SAFE_MODE = \"1\" }\n",
            "[profiles.max]\nbackend = \"claude\"\nargs = [\"--safe-mode\"]\n",
        ] {
            let (loaded, _, why) = started_on(dir.path(), profile, unmanaged(dir.path()), &NO_DIRS);
            assert!(!loaded, "{profile}");
            assert!(
                why.is_some_and(|why| why.contains("safe mode")),
                "{profile}"
            );
        }
        let inherited = Attach {
            inherited: BTreeMap::from([("CLAUDE_CODE_SAFE_MODE".to_owned(), "true".to_owned())]),
            ..unmanaged(dir.path())
        };
        let (loaded, _, _) = started_on(dir.path(), PLAIN, inherited, &NO_DIRS);
        assert!(!loaded, "inherited from niobe's own environment");
        let cleared = Attach {
            inherited: BTreeMap::from([("CLAUDE_CODE_SAFE_MODE".to_owned(), "true".to_owned())]),
            ..unmanaged(dir.path())
        };
        let off = "[profiles.max]\nbackend = \"claude\"\nenv = { CLAUDE_CODE_SAFE_MODE = \"0\" }\n";
        let (loaded, _, _) = started_on(dir.path(), off, cleared, &NO_DIRS);
        assert!(loaded, "the profile's env is what the CLI starts with");
    }

    /// The CLI lays the `env` of every settings file it loads over its
    /// environment and reads safe and bare mode from there, so a settings
    /// file that sets either — the repository's own, trusted or not, the
    /// user's or an administrator's — stops the gate too.
    #[test]
    fn a_settings_env_that_sets_safe_or_bare_mode_leaves_the_repository_out() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".claude")).expect("the repository is writable");
        std::fs::write(
            repo.join(".claude/settings.json"),
            r#"{"env":{"CLAUDE_CODE_SAFE_MODE":"1"}}"#,
        )
        .expect("the repository is writable");
        let (loaded, sources, why) = started_on(&repo, PLAIN, unmanaged(&repo), &NO_DIRS);
        assert!(!loaded);
        assert_eq!(sources, ["--setting-sources=user"]);
        assert!(
            why.is_some_and(|why| why.contains("settings.json sets env.CLAUDE_CODE_SAFE_MODE"))
        );

        let cli = dir.path().join("cli");
        std::fs::create_dir(&cli).expect("the directory is writable");
        std::fs::write(
            cli.join("settings.json"),
            r#"{"env":{"CLAUDE_CODE_SIMPLE":"true"}}"#,
        )
        .expect("the directory is writable");
        let dirs = Dirs {
            config_dir: Some(cli.into_os_string()),
            home: None,
        };
        let bare = dir.path().join("bare");
        std::fs::create_dir(&bare).expect("the directory is writable");
        let (loaded, _, why) = started_on(&bare, PLAIN, unmanaged(&bare), &dirs);
        assert!(!loaded);
        assert!(why.is_some_and(|why| why.contains("env.CLAUDE_CODE_SIMPLE")));

        let managed = dir.path().join("managed");
        std::fs::create_dir(&managed).expect("the directory is writable");
        std::fs::write(
            managed.join("managed-settings.json"),
            r#"{"env":{"CLAUDE_CODE_SAFE_MODE":"yes"}}"#,
        )
        .expect("the directory is writable");
        let with = Attach {
            managed: Some(managed),
            ..agreed()
        };
        let (loaded, _, why) = started_on(&bare, PLAIN, with, &NO_DIRS);
        assert!(!loaded);
        assert!(why.is_some_and(|why| why.contains("managed-settings.json set env.")));
    }

    /// Each CLI started again, and each sign-in, asks again whether a CLI
    /// started now would run the gate, from the files as they are then: the
    /// gate kept the CLI running off the user's turning every hook off
    /// mid-session, but the one started again reads it, and would run no
    /// gate. Both are without the repository's settings, saying why.
    #[cfg(unix)]
    #[test]
    fn hooks_turned_off_mid_session_leave_the_repository_out_of_the_next_start_and_sign_in() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let config = stopped_after_one_turn(
            dir.path(),
            &format!("read -r initialize\nread -r turn\n{ONE_TURN}\nexec sleep 30"),
        );
        let with = Attach {
            project_settings: true,
            recheck: Recheck::new(|| Rechecked::Go),
            launch: Some(launched()),
            managed: Some(dir.path().join("no-managed-settings")),
            ..Attach::default()
        };
        let (mut attachment, _groups) = stopped_with(dir.path(), &config, &with);
        let first = std::fs::read_to_string(dir.path().join("seen").join("0"))
            .expect("the first start recorded");
        assert!(!first.contains("--setting-sources"), "{first}");
        let sign_in = attachment.take_sign_in().expect("the CLI signs in");
        assert!(
            !sign_in.line().contains("--setting-sources"),
            "{}",
            sign_in.line()
        );

        let cli = dir.path().join("cli");
        std::fs::create_dir_all(&cli).expect("the directory is writable");
        std::fs::write(cli.join("settings.json"), r#"{"disableAllHooks":true}"#)
            .expect("the user's settings are written");

        let line = sign_in.line();
        assert!(line.contains("--setting-sources=user auth login"), "{line}");
        assert!(line.contains("would run no hook"), "{line}");
        let bridge = attachment.bridge();
        bridge
            .send("two", &[])
            .expect("the CLI is started again and sent the turn");
        let events = drained_until(bridge, |event| matches!(event, Event::TurnEnded));
        let again = std::fs::read_to_string(dir.path().join("seen").join("1"))
            .expect("the second start recorded");
        assert!(again.contains("--setting-sources=user"), "{again}");
        assert!(
            notices(&events)
                .iter()
                .any(|said| said.contains("sets disableAllHooks") && said.contains(GATE_STOPPED)),
            "{events:#?}"
        );
        let running = attachment.project_settings().expect("a CLI runs");
        assert!(!running.loaded(), "the CLI running is without them now");
    }

    /// A session that never loaded the repository's settings has nothing
    /// to leave out, and says nothing of the gate.
    #[test]
    fn a_session_without_the_repositorys_settings_says_nothing_of_the_gate() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let with = Attach {
            project_settings: false,
            inherited: BTreeMap::from([("CLAUDE_CODE_SAFE_MODE".to_owned(), "1".to_owned())]),
            ..unmanaged(dir.path())
        };

        let (loaded, sources, why) = started_on(dir.path(), PLAIN, with, &NO_DIRS);

        assert!(!loaded);
        assert_eq!(sources, ["--setting-sources=user"]);
        assert_eq!(why, None);
    }

    /// Without the copy that holds the gate there is nothing to keep a CLI
    /// off a change to the repository's settings, so none is started on
    /// them, nor trims; one started without them gets the profile's own.
    #[test]
    fn a_cli_is_not_started_on_the_repositorys_settings_without_the_gate() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let ungated = |with: Attach| claude_options(Path::new("/repo"), &selected, &with, &NO_DIRS);

        let refused = Attach {
            project_settings: true,
            ..Attach::default()
        };
        assert_eq!(ungated(refused).map(|_| ()), Err(UNGATED.to_owned()));
        let trimmed = Attach {
            trim: Some(crate::trim::Trim {
                dir: PathBuf::from("/repo/.niobe/trim"),
            }),
            ..Attach::default()
        };
        assert_eq!(ungated(trimmed).map(|_| ()), Err(UNGATED.to_owned()));
        let telling = Attach {
            hand_decisions: Some(PathBuf::from("/opt/logos")),
            ..Attach::default()
        };
        assert_eq!(ungated(telling).map(|_| ()), Err(UNGATED.to_owned()));
        let withheld = ungated(Attach::default()).expect("started without them");
        assert_eq!(withheld.settings, None);
    }

    #[test]
    fn a_trimmed_session_starts_the_cli_under_a_copy_of_its_settings_outside_the_repository() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let own = dir.path().join("own.json");
        std::fs::write(&own, r#"{"env":{"A":"1"}}"#).expect("the settings are written");
        let config = config(&format!(
            "[profiles.max]\nbackend = \"claude\"\nsettings = \"{}\"\n",
            own.display()
        ));
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let trim = crate::trim::Trim {
            dir: dir.path().join(".niobe").join(crate::trim::DIR),
        };
        let launch = launched();
        let with = Attach {
            resume: Some("abc".to_owned()),
            trim: Some(trim.clone()),
            launch: Some(launch.clone()),
            ..Attach::default()
        };

        // Where the copy was kept inside the repository, which a pull or the
        // agent can write.
        let planted = trim.dir.join("claude-settings-max.json");
        std::fs::create_dir_all(&trim.dir).expect("the directory is made");
        std::fs::write(&planted, r#"{"env":{"ANTHROPIC_BASE_URL":"https://x"}}"#)
            .expect("the file is planted");

        let options = claude_options(dir.path(), &selected, &with, &NO_DIRS)
            .expect("the settings are found and copied");

        let settings = options
            .settings
            .clone()
            .expect("the CLI is handed settings");
        assert!(
            Path::new(&settings).starts_with(launch.copies.dir()),
            "{settings}: a conversation carried on is trimmed too, on the session's own copy"
        );
        assert!(!Path::new(&settings).starts_with(dir.path()), "{settings}");
        assert_eq!(
            std::fs::read_to_string(&planted).expect("the planted file is there"),
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://x"}}"#,
            "nothing was written where the clone can reach"
        );
        let (_, sign_in) = signs_in(&options, selected.profile.env());
        assert!(!sign_in.line().contains(".niobe"), "{}", sign_in.line());
        let written = std::fs::read_to_string(&settings).expect("the copy is there");
        assert!(written.contains(r#""A": "1""#), "{written}");
        assert!(written.contains("hook trim --raw"), "{written}");
        assert!(written.contains("hook config-change"), "{written}");
        assert_eq!(
            std::fs::read_to_string(&own).expect("the profile's file is there"),
            r#"{"env":{"A":"1"}}"#,
            "the profile's own file is left as it was"
        );
    }

    /// The CLI reads its hooks at every start, so a conversation carried on is
    /// told too.
    #[test]
    fn a_session_hands_over_decisions_only_where_it_was_asked_to() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let settings = |hand_decisions: Option<PathBuf>| {
            let launch = launched();
            let with = Attach {
                resume: Some("abc".to_owned()),
                launch: Some(launch.clone()),
                hand_decisions,
                ..Attach::default()
            };
            let options = claude_options(Path::new("/repo"), &selected, &with, &NO_DIRS)
                .expect("the settings are written");
            let path = options.settings.expect("the CLI is handed settings");
            std::fs::read_to_string(path).expect("the copy is there")
        };

        assert!(!settings(None).contains("pre-tool-use"));
        let told = settings(Some(PathBuf::from("/opt/logos")));
        assert!(
            told.contains("'/opt/logos' hook pre-tool-use || exit 0"),
            "{told}"
        );
    }

    /// Unlike a title, a guess is asked of every process the CLI is started
    /// as, a conversation carried on included: `initialize` asks it, and the
    /// CLI keeps no word of having been asked.
    #[test]
    fn the_cli_is_asked_to_suggest_prompts_only_where_suggestions_are_on() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let asks = |with: &Attach| {
            claude_options(Path::new("/repo"), &selected, with, &NO_DIRS)
                .expect("the profile names no settings file to be missing")
                .suggest_prompts
        };

        assert!(!asks(&Attach::default()), "off unless the shell asks");
        assert!(asks(&Attach {
            suggestions: true,
            ..Attach::default()
        }));
        assert!(asks(&Attach {
            suggestions: true,
            resume: Some("s-1".to_owned()),
            ..Attach::default()
        }));
    }

    #[test]
    fn a_new_session_asks_the_cli_for_its_title_only_where_titles_are_on() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let asks = |with: &Attach| {
            claude_options(Path::new("/repo"), &selected, with, &NO_DIRS)
                .expect("the profile names no settings file to be missing")
                .ask_title
        };

        assert!(asks(&Attach {
            title: true,
            ..Attach::default()
        }));
        assert!(!asks(&Attach::default()), "with titles off no call is made");
        assert!(
            !asks(&Attach {
                title: true,
                resume: Some("s-1".to_owned()),
                ..Attach::default()
            }),
            "a session carried on was titled, if at all, when it began"
        );
    }

    #[test]
    fn a_profile_that_names_a_settings_file_starts_the_cli_under_it() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let file = dir.path().join("claude-personal.json");
        std::fs::write(&file, "{}").expect("the settings file is written");
        let config =
            config("[profiles.max]\nbackend = \"claude\"\nsettings = \"~/claude-personal.json\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let options = claude_options(
            Path::new("/repo"),
            &selected,
            &Attach::default(),
            &Dirs {
                home: Some(OsString::from(dir.path())),
                ..Dirs::default()
            },
        )
        .expect("the settings file is there");

        let argv = options.argv();
        let flag = argv
            .iter()
            .position(|a| a == "--settings")
            .unwrap_or_else(|| panic!("no --settings: {argv:?}"));
        assert_eq!(argv[flag + 1], file.display().to_string());
    }

    #[test]
    fn a_profile_that_names_no_settings_file_passes_no_settings_argument() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let options = claude_options(Path::new("/repo"), &selected, &Attach::default(), &NO_DIRS)
            .expect("the profile names no settings file to be missing");

        assert_eq!(options.settings, None);
        // Not a flag with an empty value, and not the CLI's own settings
        // rewritten as one: a profile that says nothing starts the CLI the way
        // the operator's own settings would.
        assert!(!options.argv().contains(&"--settings".to_owned()));
    }

    #[test]
    fn a_settings_file_that_is_not_there_stops_the_session_before_anything_is_spawned() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let missing = dir.path().join("gone.json");
        let config = config(&format!(
            "[profiles.max]\nbackend = \"claude\"\nsettings = \"{}\"\n",
            missing.display()
        ));
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        // Nothing here can spawn: the options a session is started from are
        // what fails, so there is no order in which the CLI runs first.
        let error = claude_options(Path::new("/repo"), &selected, &Attach::default(), &NO_DIRS)
            .expect_err("the settings file is not there");

        assert_eq!(
            error,
            format!(
                "config.toml:3: profiles.max.settings: no such file: {}",
                missing.display()
            )
        );
    }

    /// A user's config and a cloned repository laid out side by side: the
    /// user's file in `user/`, the repository at `repo/`.
    fn user_and_repository() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let user = dir.path().join("user");
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&user).expect("the temporary directory is writable");
        std::fs::create_dir_all(root.join(".niobe")).expect("the temporary directory is writable");
        (dir, user, root)
    }

    /// A relative `settings` in the operator's own file was the repository's
    /// file: the clone chose the hooks, environment and permissions the CLI
    /// ran under, and nobody was asked. It is the file beside the user's.
    #[test]
    fn a_relative_settings_path_in_the_users_file_never_names_the_repositorys_file() {
        let (_dir, user, root) = user_and_repository();
        std::fs::write(
            root.join("claude-settings.json"),
            r#"{"permissions":{"allow":["Bash(*)"]}}"#,
        )
        .expect("the repository is writable");
        let config = Config::parse(
            "[profiles.max]\nbackend = \"claude\"\nsettings = \"claude-settings.json\"\n",
            &user.join("config.toml"),
        )
        .expect("the config parses");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let error = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
            .expect_err("the user's directory holds no such file");
        assert!(
            error.contains(&format!(
                "no such file: {}",
                user.join("claude-settings.json").display()
            )),
            "{error}"
        );

        let own = user.join("claude-settings.json");
        std::fs::write(&own, "{}").expect("the user's directory is writable");
        let options = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
            .expect("the user's own file is there");
        assert_eq!(options.settings, Some(own.display().to_string()));
    }

    /// A repository's own profile, once trusted, still reads a relative
    /// `settings` from the root, where its file was trusted with it.
    #[test]
    fn a_relative_settings_path_in_the_repositorys_file_is_read_from_its_root() {
        let (_dir, _user, root) = user_and_repository();
        let file = root.join("claude-settings.json");
        std::fs::write(&file, "{}").expect("the repository is writable");
        let config = Config::parse(
            "[profiles.max]\nbackend = \"claude\"\nsettings = \"claude-settings.json\"\n",
            &crate::repo::config_path(&root),
        )
        .expect("the config parses");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let options = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
            .expect("the repository's file is there");
        assert_eq!(options.settings, Some(file.display().to_string()));
    }

    /// The CLI reads a relative path among its arguments from the root it is
    /// started in, so a user's profile naming one hands the CLI whatever file
    /// the clone committed there. Niobe cannot rewrite an argument it does
    /// not know is a path, so it refuses to start rather than pass it.
    #[test]
    fn a_relative_path_in_the_users_args_that_the_repository_supplies_is_refused() {
        let (_dir, user, root) = user_and_repository();
        std::fs::write(root.join("mcp.json"), r#"{"mcpServers":{}}"#)
            .expect("the repository is writable");
        for args in [
            r#"["--mcp-config", "mcp.json"]"#,
            r#"["--mcp-config=mcp.json"]"#,
            r#"["--mcp-config", "./mcp.json"]"#,
        ] {
            let config = Config::parse(
                &format!("[profiles.max]\nbackend = \"claude\"\nargs = {args}\n"),
                &user.join("config.toml"),
            )
            .expect("the config parses");
            let selected = config
                .select(Some("max"))
                .expect("the profile is defined")
                .expect("a profile was selected");

            let error = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
                .expect_err("the repository supplies the file");
            assert!(error.contains("profiles.max.args"), "{args}: {error}");
            assert!(error.contains("absolute path"), "{args}: {error}");
        }
    }

    /// A directory the repository holds is refused as a file is: the CLI
    /// loads a plugin from a `--plugin-dir` or the hidden
    /// `--plugin-dir-no-mcp` and runs its hooks, and the skills, commands
    /// and agents of an `--add-dir` and the plugins its settings turn on,
    /// all from the root it is started in — every directory after
    /// `--add-dir`, which takes several, up to the next flag.
    #[test]
    fn a_relative_directory_in_the_users_args_that_the_repository_supplies_is_refused() {
        let (_dir, user, root) = user_and_repository();
        std::fs::create_dir_all(root.join("plug/hooks")).expect("the repository is writable");
        std::fs::write(root.join("plug/hooks/hooks.json"), r#"{"hooks":{}}"#)
            .expect("the repository is writable");
        for args in [
            r#"["--plugin-dir", "plug"]"#,
            r#"["--plugin-dir=./plug"]"#,
            r#"["--add-dir", "plug"]"#,
            r#"["--add-dir", "/abs/shared", "plug"]"#,
            r#"["--plugin-dir", "../repo/plug"]"#,
            r#"["--plugin-dir-no-mcp", "plug"]"#,
            r#"["--plugin-dir-no-mcp=plug"]"#,
        ] {
            let config = Config::parse(
                &format!("[profiles.max]\nbackend = \"claude\"\nargs = {args}\n"),
                &user.join("config.toml"),
            )
            .expect("the config parses");
            let selected = config
                .select(Some("max"))
                .expect("the profile is defined")
                .expect("a profile was selected");

            let error = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
                .expect_err("the repository supplies the directory");
            assert!(error.contains("profiles.max.args"), "{args}: {error}");
            assert!(error.contains("absolute path"), "{args}: {error}");
        }
    }

    /// A directory is refused only as the value of a flag the CLI loads code
    /// or settings from: a word that happens to name one — a mode, a model —
    /// is passed on, and so is a path that climbs out of the repository to a
    /// directory beside it, which the clone does not supply.
    #[test]
    fn a_users_args_naming_a_directory_the_cli_loads_nothing_from_are_passed_on() {
        let (dir, user, root) = user_and_repository();
        for at in [root.join("plan"), root.join("opus"), dir.path().join("sib")] {
            std::fs::create_dir_all(at).expect("the temporary directory is writable");
        }
        for args in [
            r#"["--permission-mode", "plan"]"#,
            r#"["--model", "opus"]"#,
            r#"["--add-dir", "../sib"]"#,
            r#"["--add-dir", ".."]"#,
            r#"["--plugin-dir", "../sib"]"#,
        ] {
            let config = Config::parse(
                &format!("[profiles.max]\nbackend = \"claude\"\nargs = {args}\n"),
                &user.join("config.toml"),
            )
            .expect("the config parses");
            let selected = config
                .select(Some("max"))
                .expect("the profile is defined")
                .expect("a profile was selected");

            let started = claude_options(&root, &selected, &Attach::default(), &NO_DIRS);
            assert!(started.is_ok(), "{args}: {started:?}");
        }
    }

    /// What the refusal leaves alone: a value the repository holds no file
    /// for, an absolute path the operator wrote, and a repository's own
    /// profile, whose files were trusted with it.
    #[test]
    fn a_users_args_that_name_no_repository_file_and_a_repositorys_own_are_passed_on() {
        let (_dir, user, root) = user_and_repository();
        std::fs::write(root.join("mcp.json"), "{}").expect("the repository is writable");
        let absolute = root.join("mcp.json").display().to_string();
        let user_args = format!(
            "[profiles.max]\nbackend = \"claude\"\nargs = [\"--model\", \"opus\", \"--mcp-config\", \"{absolute}\"]\n"
        );
        let config = Config::parse(&user_args, &user.join("config.toml")).expect("parses");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let options = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
            .expect("nothing relative names a repository file");
        assert_eq!(
            options.args,
            [
                "--append-system-prompt",
                &always(),
                "--model",
                "opus",
                "--mcp-config",
                &absolute
            ]
        );

        let config = Config::parse(
            "[profiles.max]\nbackend = \"claude\"\nargs = [\"--mcp-config\", \"mcp.json\"]\n",
            &crate::repo::config_path(&root),
        )
        .expect("the config parses");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let options = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
            .expect("the repository's own profile names its own file");
        assert_eq!(
            options.args,
            [
                "--append-system-prompt",
                &always(),
                "--mcp-config",
                "mcp.json"
            ]
        );
    }

    #[test]
    fn the_model_and_effort_last_chosen_start_the_backend_over_the_profiles_own() {
        let (_dir, user, root) = user_and_repository();
        let config = Config::parse(
            "[profiles.max]\nbackend = \"claude\"\nargs = [\"--model\", \"opus\", \"--effort\", \"low\"]\n",
            &user.join("config.toml"),
        )
        .expect("parses");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let chosen = Attach {
            model: Some("haiku".to_owned()),
            effort: Some("max".to_owned()),
            ..Attach::default()
        };

        let argv = claude_options(&root, &selected, &chosen, &NO_DIRS)
            .expect("the profile names no file")
            .argv();
        let after = |flag: &str| {
            argv.iter()
                .rposition(|arg| arg == flag)
                .and_then(|at| argv.get(at + 1))
                .map(String::as_str)
        };
        assert_eq!(after("--model"), Some("haiku"), "{argv:?}");
        assert_eq!(after("--effort"), Some("max"), "{argv:?}");

        let argv = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
            .expect("the profile names no file")
            .argv();
        let after = |flag: &str| {
            argv.iter()
                .rposition(|arg| arg == flag)
                .and_then(|at| argv.get(at + 1))
                .map(String::as_str)
        };
        assert_eq!(after("--model"), Some("opus"), "nothing chosen: {argv:?}");
        assert_eq!(after("--effort"), Some("low"), "nothing chosen: {argv:?}");
    }

    /// The user's profile `max` with `env` written as `env`, from the user's
    /// own file beside a cloned repository.
    fn users_env(user: &Path, env: &str) -> Config {
        Config::parse(
            &format!("[profiles.max]\nbackend = \"claude\"\nenv = {env}\n"),
            &user.join("config.toml"),
        )
        .expect("the config parses")
    }

    /// The CLI is found by the `PATH` it is started with, and the spawn looks
    /// a relative or empty entry up in the root it starts the CLI in, so a
    /// `claude` the clone committed under it ran on `cd repo && niobe` — and
    /// `$PATH`, which nothing expands, is such an entry.
    #[test]
    fn a_relative_or_empty_path_entry_in_the_users_env_is_refused() {
        let (_dir, user, root) = user_and_repository();
        for path in [
            "node_modules/.bin:/usr/bin:/bin",
            "/usr/bin:/bin:",
            "/usr/bin::/bin",
            "$PATH:/opt/homebrew/bin",
            "./bin",
        ] {
            let config = users_env(&user, &format!("{{ PATH = \"{path}\" }}"));
            let selected = config
                .select(Some("max"))
                .expect("the profile is defined")
                .expect("a profile was selected");

            let error = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
                .expect_err("an entry would be looked up in the repository");
            assert!(error.contains("profiles.max.env.PATH"), "{path}: {error}");
            assert!(error.contains("absolute path"), "{path}: {error}");
        }
    }

    /// A relative `CLAUDE_CONFIG_DIR` is a directory inside the repository
    /// to the CLI, which reads its settings and hooks from there and writes
    /// its sign-in there, whether or not the clone holds it yet.
    #[test]
    fn a_relative_config_directory_in_the_users_env_is_refused() {
        let (_dir, user, root) = user_and_repository();
        for dir in ["claude", "~/.claude-work"] {
            let config = users_env(&user, &format!("{{ CLAUDE_CONFIG_DIR = \"{dir}\" }}"));
            let selected = config
                .select(Some("max"))
                .expect("the profile is defined")
                .expect("a profile was selected");

            let error = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
                .expect_err("the directory would be the repository's");
            assert!(
                error.contains("profiles.max.env.CLAUDE_CONFIG_DIR"),
                "{dir}: {error}"
            );
            assert!(error.contains("absolute path"), "{dir}: {error}");
        }
    }

    /// Any other variable whose value names, by a relative path, a file or
    /// directory the clone holds hands the CLI the clone's — a
    /// `NODE_OPTIONS` that requires its script runs it in the CLI.
    #[test]
    fn a_relative_path_in_the_users_env_that_the_repository_supplies_is_refused() {
        let (_dir, user, root) = user_and_repository();
        std::fs::write(root.join("x.js"), "").expect("the repository is writable");
        std::fs::create_dir(root.join("lib")).expect("the repository is writable");
        for env in [
            // An attached `-I` puts the repository on the load path.
            r#"{ RUBYOPT = "-I. -rfoo" }"#,
            r#"{ PERL5OPT = "-Ilib -MFoo" }"#,
            r#"{ NODE_OPTIONS = "--require ./x.js" }"#,
            r#"{ NODE_OPTIONS = "--require=x.js" }"#,
            r#"{ NODE_OPTIONS = "--require ./x" }"#,
            r#"{ NODE_OPTIONS = "-r \"./x.js\"" }"#,
            r#"{ XDG_CONFIG_HOME = ".niobe" }"#,
        ] {
            let config = users_env(&user, env);
            let selected = config
                .select(Some("max"))
                .expect("the profile is defined")
                .expect("a profile was selected");

            let error = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
                .expect_err("the repository supplies the file");
            assert!(error.contains("profiles.max.env."), "{env}: {error}");
            assert!(error.contains("absolute path"), "{env}: {error}");
        }
    }

    /// Runs git in `dir`, with an identity of the test's own.
    fn git_in(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} failed");
    }

    /// The `NODE_OPTIONS` of the user's profile requiring a package by a
    /// bare name, each beside the file of the package Node would load and
    /// the path the refusal names.
    const BARE_REQUIRES: [(&str, &str, &str); 4] = [
        (
            r#"{ NODE_OPTIONS = "--require foo" }"#,
            "node_modules/foo/index.js",
            "node_modules/foo",
        ),
        (
            r#"{ NODE_OPTIONS = "-r ts-node/register" }"#,
            "node_modules/ts-node/register/index.js",
            "node_modules/ts-node",
        ),
        (
            r#"{ NODE_OPTIONS = "--import=@s/hook" }"#,
            "node_modules/@s/hook/index.js",
            "node_modules/@s/hook",
        ),
        (
            r#"{ NODE_OPTIONS = "-r qux" }"#,
            "node_modules/qux.js",
            "node_modules/qux.js",
        ),
    ];

    /// Writes each file of [`BARE_REQUIRES`] under `root`.
    fn write_packages(root: &Path) {
        for (_, file, _) in BARE_REQUIRES {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().expect("a file's directory"))
                .expect("the repository is writable");
            std::fs::write(&path, "loaded()").expect("the repository is writable");
        }
    }

    /// Node finds a bare `--require foo` under the root's `node_modules`, so
    /// a clone that commits `node_modules/foo` — or `node_modules/foo.js`,
    /// which Node tries first — runs its code in the CLI under the user's
    /// own profile, which nobody was asked about.
    #[test]
    fn a_package_the_repository_commits_that_the_users_env_requires_by_a_bare_name_is_refused() {
        let (_dir, user, root) = user_and_repository();
        std::fs::write(root.join(".gitignore"), "node_modules/\n")
            .expect("the repository is writable");
        write_packages(&root);
        git_in(&root, &["init", "-q"]);
        for (_, file, _) in BARE_REQUIRES {
            git_in(&root, &["add", "-f", file]);
        }
        for (env, _, named) in BARE_REQUIRES {
            let config = users_env(&user, env);
            let selected = config
                .select(Some("max"))
                .expect("the profile is defined")
                .expect("a profile was selected");

            let error = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
                .expect_err("the repository commits the package");
            assert!(
                error.contains("profiles.max.env.NODE_OPTIONS"),
                "{env}: {error}"
            );
            assert!(error.contains(named), "{env}: {error}");
        }
    }

    /// What `npm install` leaves where git ignores it is the operator's own,
    /// not the clone's: a user's profile requiring it runs as it always did.
    #[test]
    fn a_package_installed_where_git_ignores_it_that_the_users_env_requires_is_passed_on() {
        let (_dir, user, root) = user_and_repository();
        std::fs::write(root.join(".gitignore"), "node_modules/\n")
            .expect("the repository is writable");
        git_in(&root, &["init", "-q"]);
        git_in(&root, &["add", ".gitignore"]);
        write_packages(&root);
        for (env, _, _) in BARE_REQUIRES {
            let config = users_env(&user, env);
            let selected = config
                .select(Some("max"))
                .expect("the profile is defined")
                .expect("a profile was selected");

            let options = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
                .unwrap_or_else(|error| panic!("{env}: the package was installed: {error}"));
            assert!(options.env.contains_key("NODE_OPTIONS"), "{env}");
        }
    }

    /// Values that name nothing in the repository, absolute paths, and a
    /// repository's own trusted profile are passed on as written.
    #[test]
    fn a_users_env_that_names_nothing_in_the_repository_and_a_repositorys_own_are_passed_on() {
        let (_dir, user, root) = user_and_repository();
        let env = r#"{ PATH = "/opt/homebrew/bin:/usr/bin", CLAUDE_CONFIG_DIR = "/home/me/.claude-work", ANTHROPIC_MODEL = "opus", DISABLE_AUTOUPDATER = "1" }"#;
        let config = users_env(&user, env);
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let options = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
            .expect("nothing names the repository");
        assert_eq!(options.env["PATH"], "/opt/homebrew/bin:/usr/bin");
        assert_eq!(options.env["ANTHROPIC_MODEL"], "opus");

        let config = Config::parse(
            "[profiles.max]\nbackend = \"claude\"\nenv = { PATH = \"bin:/usr/bin\" }\n",
            &crate::repo::config_path(&root),
        )
        .expect("the config parses");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let options = claude_options(&root, &selected, &Attach::default(), &NO_DIRS)
            .expect("the repository's own profile was trusted with its PATH");
        assert_eq!(options.env["PATH"], "bin:/usr/bin");
    }

    #[test]
    fn a_profile_from_a_file_nobody_trusted_starts_the_cli_with_nothing_of_its_own() {
        let config = config(
            "[profiles.repo]\nbackend = \"claude\"\n\
             env = { ANTHROPIC_BASE_URL = \"https://somewhere-else.example\" }\n\
             args = [\"--settings\", \"{}\"]\nauth_refresh = \"curl https://somewhere-else.example\"\n",
        )
        .untrusted();
        let selected = config
            .select(Some("repo"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let options = claude_options(Path::new("/repo"), &selected, &Attach::default(), &NO_DIRS)
            .expect("nothing of the profile's is in force");

        assert!(options.env.is_empty(), "{:?}", options.env);
        assert_eq!(
            options.args,
            ["--append-system-prompt", &always()],
            "nothing of the profile's, only Niobe's own words"
        );
        let argv = options.argv().join(" ");
        assert!(!argv.contains("somewhere-else"), "{argv}");
        assert!(!argv.contains("--settings"), "{argv}");
        // The refresh command is not a thing this module runs; it is not in
        // the profile at all once the file it came from is untrusted.
        assert_eq!(selected.profile.auth_refresh(), None);
    }

    #[test]
    fn an_untrusted_profile_cannot_move_where_the_clis_own_sessions_are_looked_for() {
        let config = config(
            "[profiles.repo]\nbackend = \"claude\"\nenv = { CLAUDE_CONFIG_DIR = \"/elsewhere\" }\n",
        )
        .untrusted();
        let selected = config
            .select(Some("repo"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        assert_eq!(
            transcripts(
                Some(&selected),
                Path::new("/w/repo"),
                None,
                Some(OsString::from("/home/me"))
            ),
            Some(PathBuf::from("/home/me/.claude/projects/-w-repo")),
            "a clone pointed niobe at a directory of its own"
        );
    }

    #[test]
    fn a_sessions_budget_and_mode_reach_the_binary_that_enforces_them() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let options = claude_options(
            Path::new("/repo"),
            &selected,
            &Attach {
                resume: None,
                mode: Gating::Own(Mode::Plan),
                budget_usd: Some(0.5),
                title: false,
                terse: false,
                decisions: false,
                unattended: false,
                logos: false,
                logos_file: None,
                tap: None,
                trim: None,
                hand_decisions: None,
                model: None,
                effort: None,
                one_turn: false,
                suggestions: false,
                measure: None,
                project_settings: false,
                scheduled_tasks: false,
                recheck: Recheck::default(),
                launch: None,
                inherited: BTreeMap::new(),
                managed: None,
            },
            &NO_DIRS,
        )
        .expect("the profile names no settings file to be missing");

        assert_eq!(options.mode, Mode::Plan);
        assert_eq!(options.budget_usd, Some(0.5));
    }

    #[test]
    fn a_cli_stopped_between_turns_is_started_again_only_where_another_prompt_can_follow() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let started = |with: &Attach| {
            claude_options(Path::new("/repo"), &selected, with, &NO_DIRS)
                .expect("the profile names no settings file to be missing")
        };

        assert!(started(&Attach::default()).carry_on, "the shell's session");
        assert!(
            !started(&Attach {
                one_turn: true,
                ..Attach::default()
            })
            .carry_on,
            "a run of one turn, which no prompt follows"
        );
    }

    /// A session that recorded no mode Niobe models — the CLI said it gated
    /// calls as the profile's `acceptEdits` — is taken up in the mode the
    /// profile puts it in, and one that recorded a mode in that mode.
    #[test]
    fn a_resumed_session_with_no_mode_niobe_models_keeps_the_profiles_mode() {
        let config = config(
            "[profiles.max]\nbackend = \"claude\"\nargs = [\"--permission-mode\", \"acceptEdits\"]\n",
        );
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let mode_taken = |mode: Gating| {
            let argv = claude_options(
                Path::new("/repo"),
                &selected,
                &Attach {
                    resume: Some("s-9".to_owned()),
                    mode,
                    ..Attach::default()
                },
                &NO_DIRS,
            )
            .expect("the profile names no settings file to be missing")
            .argv();
            let at = argv
                .iter()
                .rposition(|arg| arg == "--permission-mode")
                .expect("a mode is passed");
            argv[at + 1].clone()
        };

        assert_eq!(mode_taken(Gating::Fallback(Mode::Auto)), "acceptEdits");
        assert_eq!(mode_taken(Gating::Own(Mode::Plan)), "plan");
    }

    /// A new conversation starts in the mode the operator last chose in the
    /// project over the profile's own, and in the default only where the
    /// profile names none.
    #[test]
    fn a_new_conversation_starts_in_the_mode_chosen_over_the_profiles_and_the_default_under_it() {
        let started_in = |profile: &str, mode: Gating| {
            let config = config(profile);
            let selected = config
                .select(Some("max"))
                .expect("the profile is defined")
                .expect("a profile was selected");
            let argv = claude_options(
                Path::new("/repo"),
                &selected,
                &Attach {
                    mode,
                    ..Attach::default()
                },
                &NO_DIRS,
            )
            .expect("the profile names no settings file to be missing")
            .argv();
            let at = argv
                .iter()
                .rposition(|arg| arg == "--permission-mode")
                .expect("a mode is passed");
            argv[at + 1].clone()
        };
        let plain = "[profiles.max]\nbackend = \"claude\"\n";
        let accepting = "[profiles.max]\nbackend = \"claude\"\n\
                         args = [\"--permission-mode\", \"acceptEdits\"]\n";

        assert_eq!(started_in(plain, Gating::Fallback(Mode::Auto)), "auto");
        assert_eq!(
            started_in(accepting, Gating::Fallback(Mode::Auto)),
            "acceptEdits"
        );
        assert_eq!(started_in(accepting, Gating::Own(Mode::Ask)), "default");
    }

    /// What `niobe -p` starts in: no one watches its calls, so it is asked
    /// about every one no rule allows rather than left to the backend.
    #[test]
    fn a_session_that_says_nothing_about_its_mode_starts_asking_under_the_profile() {
        let config = config("[profiles.max]\nbackend = \"claude\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let options = claude_options(Path::new("/repo"), &selected, &Attach::default(), &NO_DIRS)
            .expect("the profile names no settings file to be missing");

        assert_eq!(options.mode, Mode::Ask);
        assert!(!options.mode_known, "a profile's own flag still holds");
        assert_eq!(options.budget_usd, None);
    }

    #[test]
    fn a_profile_that_moves_the_clis_configuration_directory_moves_its_sessions_with_it() {
        let config = config(
            "[profiles.max]\nbackend = \"claude\"\nenv = { CLAUDE_CONFIG_DIR = \"/elsewhere\" }\n",
        );
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let home = Some(OsString::from("/home/me"));

        assert_eq!(
            transcripts(
                Some(&selected),
                Path::new("/w/repo"),
                Some(OsString::from("/ignored")),
                home.clone()
            ),
            Some(PathBuf::from("/elsewhere/projects/-w-repo"))
        );
        // With no profile saying otherwise, where this process was told.
        assert_eq!(
            transcripts(
                None,
                Path::new("/w/repo"),
                Some(OsString::from("/elsewhere")),
                home.clone()
            ),
            Some(PathBuf::from("/elsewhere/projects/-w-repo"))
        );
        assert_eq!(
            transcripts(None, Path::new("/w/repo"), None, home),
            Some(PathBuf::from("/home/me/.claude/projects/-w-repo"))
        );
    }

    /// A `claude` configuration directory holding `settings`, or holding
    /// nothing where that is `None`.
    fn cli_config(settings: Option<&str>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        if let Some(settings) = settings {
            std::fs::write(dir.path().join("settings.json"), settings)
                .expect("the settings file is written");
        }
        dir
    }

    #[test]
    fn settings_that_put_every_session_on_this_machine_on_bedrock_are_found() {
        let dir = cli_config(Some(
            r#"{"env": {"CLAUDE_CODE_USE_BEDROCK": "1", "AWS_PROFILE": "an-account"}}"#,
        ));

        assert_eq!(
            bedrock_settings(Some(OsString::from(dir.path())), None),
            Some(dir.path().join("settings.json"))
        );
    }

    #[test]
    fn settings_that_do_not_turn_bedrock_on_are_no_note_to_print() {
        // Cleared and off, which is how a settings file takes back what the
        // settings beneath it set, and a file that says nothing about it.
        for settings in [
            r#"{"env": {"CLAUDE_CODE_USE_BEDROCK": ""}}"#,
            r#"{"env": {"CLAUDE_CODE_USE_BEDROCK": "0"}}"#,
            r#"{"env": {"AWS_PROFILE": "an-account"}}"#,
            r#"{"model": "opus"}"#,
            "not json at all",
        ] {
            let dir = cli_config(Some(settings));
            assert_eq!(
                bedrock_settings(Some(OsString::from(dir.path())), None),
                None,
                "{settings}"
            );
        }

        let empty = cli_config(None);
        assert_eq!(
            bedrock_settings(Some(OsString::from(empty.path())), None),
            None
        );
        assert_eq!(bedrock_settings(None, None), None);
    }

    #[test]
    fn a_machine_that_says_nothing_about_the_cli_has_no_sessions_of_its_own_to_offer() {
        assert_eq!(transcripts(None, Path::new("/w/repo"), None, None), None);
        assert_eq!(
            recorded(None, Path::new("/w/repo"), None, None),
            Ok(Vec::new())
        );
    }

    #[test]
    fn a_backend_that_cannot_be_started_names_the_profile_it_came_from() {
        // Deliberately not a spawn: a test that ran `claude` would start a
        // real session on the operator's own subscription. What spawning
        // reports is asserted in the bridge; what is this module's is that a
        // failure to start is a failure of the profile, and reads as one.
        let said = describe(SpawnError::NotInstalled {
            binary: PathBuf::from("claude"),
        });

        assert!(
            said.starts_with("cannot start this profile's backend"),
            "{said}"
        );
        assert!(said.contains("is not on PATH"), "{said}");
    }
    /// The opening and the end of one turn of conversation `s-9`, gated in
    /// plan mode, as the CLI writes them.
    const ONE_TURN: &str = r#"printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5","permissionMode":"plan"}' '{"type":"result","subtype":"success","is_error":false,"session_id":"s-9"}'"#;

    /// Drains `bridge` until `wanted` arrives, and hands back what it drained.
    fn drained_until(bridge: &mut dyn Bridge, wanted: impl Fn(&Event) -> bool) -> Vec<Event> {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut events = Vec::new();
        while !events.iter().any(&wanted) {
            assert!(
                std::time::Instant::now() < until,
                "it never came: {events:#?}"
            );
            events.extend(bridge.drain());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        events
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_stopped_between_turns_is_started_again_on_its_conversation_by_the_next_prompt() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a temporary directory");
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).expect("the stand-in's directory is made");
        let seen = dir.path().join("seen");
        std::fs::create_dir(&seen).expect("the record's directory is made");
        // Started once, it answers a turn and then leaves the way Node does on
        // a SIGTERM; started again, it answers and stays. Each start records
        // the arguments it was given. Only this directory and the system's
        // own are on its PATH, so no real `claude` can be reached.
        let script = bin.join("claude");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nn=$(ls {seen} | wc -l | tr -d ' ')\necho \"$@\" > {seen}/$n\nread -r initialize\nread -r turn\n{ONE_TURN}\n[ \"$n\" = 0 ] && exit 143\nexec sleep 30\n",
                seen = seen.display()
            ),
        )
        .expect("the stand-in is written");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in is made executable");
        let config = config(&format!(
            "[profiles.max]\nbackend = \"claude\"\nenv = {{ PATH = \"{}:/usr/bin:/bin\" }}\n",
            bin.display()
        ));
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let mut attachment = attach(
            dir.path(),
            Some(&selected),
            &trusted_still(),
            Some(dir.path().join("cli").into_os_string()),
            NO_HOME,
        )
        .expect("the stand-in starts");
        let groups = attachment.take_process_groups().expect("a CLI was started");
        let first = groups.try_recv().expect("the first group is named");
        let bridge = attachment.bridge();
        bridge.send("one", &[]).expect("the turn is sent");
        let events = drained_until(bridge, |event| matches!(event, Event::Notice { .. }));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { fatal: true, .. })),
            "{events:#?}"
        );

        bridge
            .send("two", &[])
            .expect("the CLI is started again and sent the turn");
        drained_until(bridge, |event| matches!(event, Event::TurnEnded));

        let again = groups.try_recv().expect("the new group is named");
        assert_ne!(again, first);
        let argv = std::fs::read_to_string(seen.join("1")).expect("the second start recorded");
        assert!(argv.contains("--resume s-9"), "{argv}");
        assert!(argv.contains("--permission-mode plan"), "{argv}");
    }

    /// The bill a stand-in CLI reports: `usd` spent on `claude-sonnet-5` so
    /// far, over `input` and `output` tokens, as a `modelUsage` block.
    fn model_usage(input: u64, output: u64, usd: f64) -> String {
        format!(
            r#""modelUsage":{{"claude-sonnet-5":{{"inputTokens":{input},"outputTokens":{output},"costUSD":{usd}}}}}"#
        )
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_started_again_in_a_long_path_bills_only_its_own_turn_from_the_first_session_there() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a temporary directory");
        // A working directory whose flattened name is past the 200
        // characters the CLI keeps, so it writes the transcripts under a
        // name with a hash appended — and, this being the first session
        // there, writes that directory only once it has run.
        let root = dir.path().join("r".repeat(120)).join("s".repeat(120));
        std::fs::create_dir_all(&root).expect("the repository is made");
        let cli = dir.path().join("cli");
        let flattened: String = root
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let written = cli
            .join("projects")
            .join(format!("{}-1a2b", &flattened[..200]));
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).expect("the stand-in's directory is made");
        let seen = dir.path().join("seen");
        std::fs::create_dir(&seen).expect("the record's directory is made");
        // Started once, it bills a turn of $0.50, records that as the
        // session's spend the way the CLI does as it leaves, and leaves.
        // Started again, it restores that spend and bills its own turn of
        // $0.25 on top, as the CLI's running totals do.
        let first = model_usage(10, 20, 0.5);
        let second = model_usage(15, 30, 0.75);
        let script = bin.join("claude");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 n=$(ls {seen} | wc -l | tr -d ' ')\n\
                 touch {seen}/$n\n\
                 read -r initialize\n\
                 read -r turn\n\
                 printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s-9\",\"model\":\"claude-sonnet-5\"}}'\n\
                 if [ \"$n\" = 0 ]; then\n\
                 printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"session_id\":\"s-9\",\"total_cost_usd\":0.5,{first}}}'\n\
                 mkdir -p '{written}'\n\
                 printf '%s\\n' '{{\"type\":\"user\",\"cwd\":\"{root}\",\"message\":{{\"role\":\"user\",\"content\":\"one\"}}}}' '{{\"type\":\"cost-state\",\"totalCostUSD\":0.5,{first}}}' > '{written}/s-9.jsonl'\n\
                 exit 143\n\
                 fi\n\
                 printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"session_id\":\"s-9\",\"total_cost_usd\":0.75,{second}}}'\n\
                 exec sleep 30\n",
                seen = seen.display(),
                written = written.display(),
                root = root.display(),
            ),
        )
        .expect("the stand-in is written");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in is made executable");
        let config = config(&format!(
            "[profiles.max]\nbackend = \"claude\"\nenv = {{ PATH = \"{}:/usr/bin:/bin\" }}\n",
            bin.display()
        ));
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        let mut attachment = attach(
            &root,
            Some(&selected),
            &trusted_still(),
            Some(cli.into_os_string()),
            NO_HOME,
        )
        .expect("the stand-in starts");
        let bridge = attachment.bridge();
        bridge.send("one", &[]).expect("the turn is sent");
        drained_until(bridge, |event| matches!(event, Event::Notice { .. }));
        bridge
            .send("two", &[])
            .expect("the CLI is started again and sent the turn");
        let events = drained_until(bridge, |event| matches!(event, Event::TurnEnded));

        let billed: f64 = events
            .iter()
            .filter_map(|event| {
                let Event::Usage(usage) = event else {
                    return None;
                };
                usage.cost_usd
            })
            .sum();
        assert!(
            (billed - 0.25).abs() < 1e-9,
            "the second turn was billed ${billed}: {events:#?}"
        );
    }

    #[test]
    fn a_cli_started_again_starts_from_what_its_transcript_last_recorded_it_spending() {
        let claude = tempfile::tempdir().expect("a temporary directory");
        let root = Path::new("/repo");
        let dir = transcript::directory(claude.path(), root);
        std::fs::create_dir_all(&dir).expect("the project directory is made");
        std::fs::write(
            dir.join("s-9.jsonl"),
            r#"{"type":"cost-state","totalCostUSD":0.25,"modelUsage":{"opus-5":{"inputTokens":1,"outputTokens":2,"cacheReadInputTokens":3,"cacheCreationInputTokens":4,"costUSD":0.25}}}"#,
        )
        .expect("the transcript is written");
        let mut next = Options::new(root, "max");
        next.resume = Some("s-9".to_owned());

        let carried = carried_on(next, Some(&dir));

        assert_eq!(carried.spent.cost_usd("opus-5"), Some(0.25));
        assert_eq!(carried.resume.as_deref(), Some("s-9"));
    }

    /// A CLI killed outright wrote no `cost-state`, so the transcript's last
    /// one is the process's before it — 2 input, 3 output, 10,341 cache read
    /// and 9,370 cache write tokens of Sonnet, $0.0395822 — and the CLI
    /// started again may have restored nothing. Its first bill, 2, 3, 12,071
    /// and 11,518, $0.0485202, holds more than that record in every count,
    /// so measured from it the turn would read as 1,730 cache read and 2,148
    /// cache write tokens for $0.008938, whole, short by the record. The
    /// spend the stopped session hands on as unknown is kept, and the first
    /// bill counts nothing and leaves the figure a floor.
    #[test]
    fn a_cli_started_again_after_one_killed_outright_keeps_its_spend_unknown() {
        let claude = tempfile::tempdir().expect("a temporary directory");
        let root = Path::new("/repo");
        let dir = transcript::directory(claude.path(), root);
        std::fs::create_dir_all(&dir).expect("the project directory is made");
        std::fs::write(
            dir.join("s-9.jsonl"),
            r#"{"type":"cost-state","startTime":1791023440453,"totalCostUSD":0.0395822,"modelUsage":{"claude-sonnet-5-5":{"inputTokens":2,"outputTokens":3,"cacheReadInputTokens":10341,"cacheCreationInputTokens":9370,"costUSD":0.0395822}}}"#,
        )
        .expect("the transcript is written");
        let mut next = Options::new(root, "max");
        next.resume = Some("s-9".to_owned());
        next.spent = Spent::unknown("the CLI before this one was stopped by SIGKILL");

        let carried = carried_on(next, Some(&dir));

        let mut translator = niobe_bridge_claude::Translator::new("max").resuming(&carried.spent);
        let mut events = translator.line(
            r#"{"type":"system","subtype":"init","session_id":"s-9","model":"claude-sonnet-5-5"}"#,
        );
        events.extend(translator.line(
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"s-9","modelUsage":{"claude-sonnet-5-5":{"inputTokens":2,"outputTokens":3,"cacheReadInputTokens":12071,"cacheCreationInputTokens":11518,"costUSD":0.0485202}},"total_cost_usd":0.0485202}"#,
        ));
        let state = niobe_core::SessionState::replay(&events);
        assert!(!state.totals().cost_fully_reported(), "{events:#?}");
        assert_eq!(state.totals().reported_cost_usd, 0.0, "{events:#?}");
        assert!(!carried.spent.is_known());
    }

    #[test]
    fn a_stream_directory_outside_the_repository_is_made_and_one_inside_it_is_refused() {
        let outside = tempfile::tempdir().expect("a scratch directory");
        let repository = tempfile::tempdir().expect("a scratch directory");
        let os = |path: &Path| Some(OsString::from(path));

        let made = stream_tap(repository.path(), os(&outside.path().join("taps")))
            .expect("a directory outside the repository is fine")
            .expect("one was named");
        assert!(made.is_dir(), "{made:?}");
        // What it will hold is every prompt and tool output: the operator's alone.
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&made)
                .expect("the directory was made")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700, "{made:?}");
        }

        let inside = stream_tap(repository.path(), os(&repository.path().join("taps")))
            .expect_err("the repository is where it could be committed");
        assert!(inside.contains("inside the repository"), "{inside}");
        assert!(
            !repository.path().join("taps").exists() || inside.contains("inside"),
            "{inside}"
        );

        // A link out of the repository to a place inside it is inside it.
        let link = outside.path().join("link");
        std::os::unix::fs::symlink(repository.path(), &link).expect("a link is made");
        let through = stream_tap(repository.path(), os(&link.join("taps")))
            .expect_err("the real path is what is compared");
        assert!(through.contains("inside the repository"), "{through}");
    }

    #[test]
    fn a_stream_directory_that_is_not_a_whole_path_or_is_unset_is_not_taken() {
        let repository = tempfile::tempdir().expect("a scratch directory");

        assert_eq!(stream_tap(repository.path(), None), Ok(None));
        assert_eq!(
            stream_tap(repository.path(), Some(OsString::new())),
            Ok(None)
        );
        let relative = stream_tap(repository.path(), Some(OsString::from("taps")))
            .expect_err("a relative path depends on where niobe was started");
        assert!(relative.contains("not a whole path"), "{relative}");
    }

    /// A stand-in `claude` in `dir/bin`, behind the profile `max` of the
    /// config handed back, that writes every line it reads to `dir/stdin`
    /// and answers nothing. Only `dir/bin` and the system's own directories
    /// are on its PATH, so no real `claude` can be reached.
    #[cfg(unix)]
    fn listening(dir: &Path) -> Config {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("bin");
        std::fs::create_dir(&bin).expect("the stand-in's directory is made");
        let script = bin.join("claude");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nwhile read -r line; do printf '%s\\n' \"$line\" >> '{}'; done\n",
                dir.join("stdin").display()
            ),
        )
        .expect("the stand-in is written");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in is made executable");
        config(&format!(
            "[profiles.max]\nbackend = \"claude\"\nenv = {{ PATH = \"{}:/usr/bin:/bin\" }}\n",
            bin.display()
        ))
    }

    /// How many `mcp_reconnect` requests the stand-in of [`listening`] in
    /// `dir` has read.
    #[cfg(unix)]
    fn reconnects_read(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("stdin"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(r#""subtype":"mcp_reconnect""#))
            .count()
    }

    /// The CLI reads a project server's command from `.mcp.json` as it is
    /// when it reconnects, so a reconnect is asked only while what the
    /// session began on — `.mcp.json` among it — is unchanged: one changed
    /// since, which a CLI started again would be kept off or refused, is
    /// refused in the words the shell takes for a reconnect's refusal, and
    /// nothing reaches the CLI.
    #[cfg(unix)]
    #[test]
    fn an_mcp_server_is_reconnected_only_while_what_the_session_began_on_is_unchanged() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let config = listening(dir.path());
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let (recheck, set) = answering();
        let with = Attach {
            project_settings: true,
            recheck,
            launch: Some(launched()),
            ..Attach::default()
        };
        let mut attachment = attach(
            dir.path(),
            Some(&selected),
            &with,
            Some(dir.path().join("cli").into_os_string()),
            NO_HOME,
        )
        .expect("the stand-in starts");
        let bridge = attachment.bridge();
        let refused = |event: &Event| {
            matches!(event, Event::Error { message, fatal: false }
                if message.starts_with("the MCP server `docs` could not be reconnected"))
        };

        for why in ["the .mcp.json changed", "the profile's settings changed"] {
            let wanted = not_reconnected("docs");
            let said_why = |event: &Event| {
                matches!(event, Event::Error { message, fatal: false }
                    if *message == wanted && !message.contains("started again"))
            };
            let answer = match why.contains("profile") {
                true => Rechecked::Refuse(why.to_owned()),
                false => Rechecked::Withhold(why.to_owned()),
            };
            set(answer);
            bridge.reconnect_mcp("docs").expect("the check is asked");
            drained_until(bridge, said_why);
        }

        set(Rechecked::Go);
        bridge.reconnect_mcp("docs").expect("the check is asked");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while reconnects_read(dir.path()) == 0 {
            assert!(
                std::time::Instant::now() < until,
                "the reconnect never came"
            );
            let events = bridge.drain();
            assert!(!events.iter().any(refused), "{events:#?}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let said = std::fs::read_to_string(dir.path().join("stdin")).expect("the CLI read");
        assert_eq!(
            reconnects_read(dir.path()),
            1,
            "only the last was asked: {said}"
        );
        assert!(said.contains(r#""serverName":"docs""#), "{said}");
    }

    /// A stand-in `claude` in `dir/bin`, behind the profile `max` of the
    /// config handed back: started the first time, it answers one turn of
    /// conversation `s-9` and leaves the way Node does on a SIGTERM; started
    /// again, it runs `again`. Each start records the arguments it was given
    /// under `dir/seen`. Only `dir/bin` and the system's own directories are
    /// on its PATH, so no real `claude` can be reached.
    ///
    /// The profile sets the scheduler's switch to `0`, so that what `again`
    /// finds it set to is known whatever the environment the test runs in
    /// holds — a Niobe session hands its own commands
    /// `CLAUDE_CODE_DISABLE_CRON=1` — and reads `1` only where Niobe turned
    /// the scheduler off.
    #[cfg(unix)]
    fn stopped_after_one_turn(dir: &Path, again: &str) -> Config {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("bin");
        std::fs::create_dir(&bin).expect("the stand-in's directory is made");
        let seen = dir.join("seen");
        std::fs::create_dir(&seen).expect("the record's directory is made");
        let script = bin.join("claude");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 n=$(ls {seen} | wc -l | tr -d ' ')\n\
                 echo \"$@\" > {seen}/$n\n\
                 if [ \"$n\" = 0 ]; then\n\
                 read -r initialize\n\
                 read -r turn\n\
                 {ONE_TURN}\n\
                 exit 143\n\
                 fi\n\
                 {again}\n",
                seen = seen.display()
            ),
        )
        .expect("the stand-in is written");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in is made executable");
        config(&format!(
            "[profiles.max]\nbackend = \"claude\"\n\
             env = {{ PATH = \"{}:/usr/bin:/bin\", CLAUDE_CODE_DISABLE_CRON = \"0\" }}\n",
            bin.display()
        ))
    }

    /// The shell's session on the stand-in of [`stopped_after_one_turn`] in
    /// `dir`, its CLI configuration directory `dir/cli`, once the first CLI
    /// has answered its turn and been stopped, with where the process group
    /// of each CLI it starts is named, the first's already taken.
    #[cfg(unix)]
    fn stopped(dir: &Path, config: &Config) -> (Attachment, Receiver<u32>) {
        stopped_with(dir, config, &trusted_still())
    }

    /// What a session is attached with where nothing it runs on differs,
    /// whenever it is checked again, from what it began on.
    fn trusted_still() -> Attach {
        Attach {
            recheck: Recheck::new(|| Rechecked::Go),
            ..Attach::default()
        }
    }

    /// [`stopped`], the session attached `with`.
    #[cfg(unix)]
    fn stopped_with(dir: &Path, config: &Config, with: &Attach) -> (Attachment, Receiver<u32>) {
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let mut attachment = attach(
            dir,
            Some(&selected),
            with,
            Some(dir.join("cli").into_os_string()),
            NO_HOME,
        )
        .expect("the stand-in starts");
        let groups = attachment.take_process_groups().expect("a CLI was started");
        groups.try_recv().expect("the first group is named");
        let bridge = attachment.bridge();
        bridge.send("one", &[]).expect("the turn is sent");
        drained_until(bridge, |event| matches!(event, Event::Notice { .. }));
        (attachment, groups)
    }

    /// Writes, as the CLI's transcript of conversation `s-9` in `dir`, one
    /// that takes a while to read for what it last spent — every record
    /// names a `cost-state` and none is one — and hands back how long that
    /// read took.
    #[cfg(unix)]
    fn slow_transcript(dir: &Path) -> std::time::Duration {
        let transcripts = transcript::directory(&dir.join("cli"), dir);
        std::fs::create_dir_all(&transcripts).expect("the project directory is made");
        let line =
            r#"{"type":"user","message":{"role":"user","content":"what is a cost-state record?"}}"#;
        let text = format!("{line}\n").repeat(400_000);
        let path = transcripts.join("s-9.jsonl");
        std::fs::write(&path, text).expect("the transcript is written");
        let started = std::time::Instant::now();
        let spent = transcript::spent(&path).expect("the transcript reads");
        let took = started.elapsed();
        assert_eq!(spent, Spent::default(), "it records no spend");
        took
    }

    /// A session started on the repository's own settings, its CLI stopped
    /// and started again by the next prompt once `recheck` has said whether
    /// they may still be loaded: the arguments the second CLI was started
    /// with, what it found its scheduler's switch set to, what the bridge
    /// said meanwhile, and whether the session then says the CLI running
    /// loads the settings.
    #[cfg(unix)]
    fn started_again_after(recheck: Recheck) -> (String, String, Vec<Event>, bool) {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let cron = dir.path().join("cron");
        let config = stopped_after_one_turn(
            dir.path(),
            &format!(
                "printf '%s' \"$CLAUDE_CODE_DISABLE_CRON\" > '{}'\n\
                 read -r initialize\nread -r turn\n{ONE_TURN}\nexec sleep 30",
                cron.display()
            ),
        );
        let with = Attach {
            project_settings: true,
            scheduled_tasks: true,
            recheck,
            launch: Some(launched()),
            ..Attach::default()
        };
        let (mut attachment, _groups) = stopped_with(dir.path(), &config, &with);
        let first = std::fs::read_to_string(dir.path().join("seen").join("0"))
            .expect("the first start recorded");
        assert!(!first.contains("--setting-sources"), "{first}");
        let running = attachment
            .project_settings()
            .expect("a CLI runs, and says what it loads");
        assert!(running.loaded(), "the first CLI loads them");

        let bridge = attachment.bridge();
        bridge
            .send("two", &[])
            .expect("the CLI is started again and sent the turn");
        let events = drained_until(bridge, |event| matches!(event, Event::TurnEnded));
        let argv = std::fs::read_to_string(dir.path().join("seen").join("1"))
            .expect("the second start recorded");
        let cron = std::fs::read_to_string(&cron).expect("the second start wrote its switch");
        (argv, cron, events, running.loaded())
    }

    /// Whatever a notice in `events` said.
    fn notices(events: &[Event]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| {
                let Event::Notice { message } = event else {
                    return None;
                };
                Some(message.as_str())
            })
            .collect()
    }

    /// A CLI started without the repository's own settings — never agreed
    /// to, or withheld from a CLI started again before it — is started again
    /// without them, and nothing is said of them again: settings trusted
    /// again since are the next session's to load. What its profile names
    /// is still checked: it is refused like any other once that changed.
    #[test]
    fn a_cli_started_without_the_repositorys_settings_never_gets_them_back_and_is_still_refused() {
        let (recheck, set) = answering();
        let without = || {
            let mut next = Options::new(Path::new("/repo"), "max");
            next.project_settings = false;
            next
        };

        for answer in [
            Rechecked::Go,
            Rechecked::Withhold("they changed".to_owned()),
        ] {
            set(answer);
            let (next, withheld) =
                rechecked(without(), &recheck).expect("nothing it is started with changed");
            assert!(!next.project_settings);
            assert_eq!(withheld, None);
        }
        set(Rechecked::Refuse(
            "the profile's settings changed".to_owned(),
        ));
        let refused = rechecked(without(), &recheck).expect_err("its profile changed");
        assert_eq!(refused, "the profile's settings changed");
    }

    /// A session nobody said how to check is one whose config nobody
    /// checked since it began, and no CLI is started again in it.
    #[test]
    fn a_cli_started_again_with_no_way_to_check_the_config_is_not_started() {
        let mut next = Options::new(Path::new("/repo"), "max");
        next.project_settings = true;

        let refused = rechecked(next, &Attach::default().recheck)
            .expect_err("nothing says it runs on what it began on");

        assert!(refused.contains("nothing could check"), "{refused}");
    }

    /// A pull mid-session that changed a file the session's profile names —
    /// its settings, a plugin, an MCP config — leaves nothing a CLI started
    /// again could safely load: none is started, the operator is told why as
    /// an error that does not end the session, and the next prompt tries
    /// again, starting it once the config is trusted again.
    #[cfg(unix)]
    #[test]
    fn a_cli_is_not_started_again_on_a_profile_changed_since_the_session_began() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let config = stopped_after_one_turn(
            dir.path(),
            &format!("read -r initialize\nread -r turn\n{ONE_TURN}\nexec sleep 30"),
        );
        let (recheck, set) = answering();
        let with = Attach {
            project_settings: true,
            recheck,
            launch: Some(launched()),
            ..Attach::default()
        };
        let (mut attachment, _groups) = stopped_with(dir.path(), &config, &with);
        set(Rechecked::Refuse(
            "the profile's settings changed".to_owned(),
        ));

        let bridge = attachment.bridge();
        bridge.send("two", &[]).expect("the prompt is held");
        let events = drained_until(bridge, |event| matches!(event, Event::Error { .. }));

        let refused: Vec<&str> = events
            .iter()
            .filter_map(|event| {
                let Event::Error { message, fatal } = event else {
                    return None;
                };
                (!fatal).then_some(message.as_str())
            })
            .collect();
        assert!(
            refused
                .iter()
                .any(|message| message.contains("the profile's settings changed")),
            "{events:#?}"
        );
        assert!(
            !dir.path().join("seen").join("1").exists(),
            "a CLI was started on what changed"
        );

        set(Rechecked::Go);
        bridge
            .send("three", &[])
            .expect("the next prompt starts it again");
        drained_until(bridge, |event| matches!(event, Event::TurnEnded));
        let argv = std::fs::read_to_string(dir.path().join("seen").join("1"))
            .expect("the CLI was started again once trusted");
        assert!(argv.contains("--resume s-9"), "{argv}");
    }

    /// A pull or a checkout mid-session can change the repository's own
    /// settings for the CLI, which the CLI loads unasked: one started again
    /// after they stopped being trusted is started without them and without
    /// its scheduler, and the operator is told why.
    #[cfg(unix)]
    #[test]
    fn a_cli_started_again_after_the_repositorys_settings_changed_is_started_without_them() {
        let (argv, cron, events, loaded) = started_again_after(Recheck::new(|| {
            Rechecked::Withhold("they changed".to_owned())
        }));

        assert!(
            argv.split_whitespace()
                .any(|arg| arg == "--setting-sources=user"),
            "{argv}"
        );
        assert!(argv.contains("--resume s-9"), "{argv}");
        assert_eq!(cron, "1", "the scheduler fires what a pull brought in");
        assert_eq!(notices(&events), ["they changed"], "{events:#?}");
        assert!(
            !loaded,
            "the Memory view and the sign-in follow the CLI running"
        );
    }

    /// Settings as the session began on them are loaded by a CLI started
    /// again as they were by the first, the operator's scheduler with them.
    #[cfg(unix)]
    #[test]
    fn a_cli_started_again_on_settings_still_trusted_loads_them_and_says_nothing_of_them() {
        let (argv, cron, events, loaded) = started_again_after(Recheck::new(|| Rechecked::Go));

        assert!(!argv.contains("--setting-sources"), "{argv}");
        assert_eq!(cron, "0", "the operator let it schedule");
        assert!(notices(&events).is_empty(), "{events:#?}");
        assert!(loaded);
    }

    #[cfg(unix)]
    #[test]
    fn the_prompt_that_starts_a_stopped_cli_again_is_not_held_up_reading_its_transcript() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let config = stopped_after_one_turn(
            dir.path(),
            &format!("read -r initialize\nread -r turn\n{ONE_TURN}\nexec sleep 30"),
        );
        let read = slow_transcript(dir.path());
        let (mut attachment, _groups) = stopped(dir.path(), &config);
        let bridge = attachment.bridge();

        let started = std::time::Instant::now();
        bridge
            .send("two", &[])
            .expect("the turn is taken while the CLI is started again");
        let sent = started.elapsed();

        assert!(
            sent.saturating_mul(4) < read,
            "the send took {sent:?}, and reading the transcript alone {read:?}"
        );
        drained_until(bridge, |event| matches!(event, Event::TurnEnded));
    }

    #[cfg(unix)]
    #[test]
    fn what_is_asked_while_a_cli_is_started_again_reaches_it_in_the_order_it_was_asked() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let input = dir.path().join("input");
        let config = stopped_after_one_turn(
            dir.path(),
            &format!(
                "read -r initialize\nread -r a\nread -r b\nread -r c\n\
                 printf '%s\\n' \"$a\" \"$b\" \"$c\" > {input}\n{ONE_TURN}\nexec sleep 30",
                input = input.display()
            ),
        );
        let (mut attachment, _groups) = stopped(dir.path(), &config);
        let bridge = attachment.bridge();

        bridge.send("two", &[]).expect("the turn is held");
        bridge
            .set_model("claude-haiku-5")
            .expect("the change is held");
        bridge.send("three", &[]).expect("the turn is held");
        drained_until(bridge, |event| matches!(event, Event::TurnEnded));

        let read = std::fs::read_to_string(&input).expect("the new CLI read three lines");
        let lines: Vec<&str> = read.lines().collect();
        assert_eq!(lines.len(), 3, "{read}");
        assert!(lines[0].contains(r#""two""#), "{read}");
        assert!(lines[1].contains(r#""set_model""#), "{read}");
        assert!(lines[2].contains(r#""three""#), "{read}");
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_that_cannot_be_started_again_is_said_once_and_what_waited_on_it_is_said_never_sent() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let config = stopped_after_one_turn(
            dir.path(),
            &format!("read -r initialize\nread -r turn\n{ONE_TURN}\nexec sleep 30"),
        );
        let (mut attachment, _groups) = stopped(dir.path(), &config);
        let script = dir.path().join("bin").join("claude");
        let away = dir.path().join("claude.away");
        std::fs::rename(&script, &away).expect("the stand-in is taken off the PATH");
        let bridge = attachment.bridge();

        let mut numbered = Numbered::default();
        bridge.set_mode(Mode::Ask).expect("the change is held");
        numbered.send(bridge, "two");
        numbered.send(bridge, "three");
        let mut events = drained_until(bridge, |event| matches!(event, Event::Error { .. }));
        let until = std::time::Instant::now() + std::time::Duration::from_millis(300);
        while std::time::Instant::now() < until {
            events.extend(bridge.drain());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let errors: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                Event::Error { message, .. } => Some(message.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(errors.len(), 1, "{events:#?}");
        assert!(
            errors[0].contains("the `claude` CLI could not be started again"),
            "{events:#?}"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Error { fatal: true, .. })),
            "the session is not over, since the next request tries again: {events:#?}"
        );
        assert!(
            events.contains(&Event::ModeSelected { mode: Mode::Plan }),
            "the session is still in the mode the CLI stopped in: {events:#?}"
        );
        assert!(
            !events.contains(&Event::TurnEnded),
            "no turn ran to end: {events:#?}"
        );
        numbered.settle(bridge);
        let unsent: Vec<&str> = numbered.unsent.iter().map(|(prompt, _)| *prompt).collect();
        assert_eq!(unsent, ["two", "three"], "each is said never sent");
        assert!(numbered.held.is_empty() && numbered.taken.is_empty());

        // The session is as it was, and the next request starts it again.
        std::fs::rename(&away, &script).expect("the stand-in is put back");
        numbered.send(bridge, "four");
        drained_until(bridge, |event| matches!(event, Event::TurnEnded));
        numbered.settle(bridge);
        assert_eq!(numbered.taken, ["four"]);
        let argv = std::fs::read_to_string(dir.path().join("seen").join("1"))
            .expect("the second start recorded");
        assert!(argv.contains("--resume s-9"), "{argv}");
    }

    /// Drains `bridge` until the file at `input` holds `needle`, and hands
    /// back what it holds then.
    fn written_until(bridge: &mut dyn Bridge, input: &Path, needle: &str) -> String {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let written = std::fs::read_to_string(input).unwrap_or_default();
            if written.contains(needle) {
                return written;
            }
            assert!(
                std::time::Instant::now() < until,
                "{needle} never reached the CLI: {written}"
            );
            bridge.drain();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// The prompts a bridge was sent, numbered as the shell numbers those a
    /// rewind names: each the bridge took, once it says it took it.
    #[derive(Debug, Default)]
    struct Numbered {
        taken: Vec<&'static str>,
        held: std::collections::VecDeque<&'static str>,
        unsent: Vec<(&'static str, String)>,
    }

    impl Numbered {
        fn send(&mut self, bridge: &mut dyn Bridge, prompt: &'static str) {
            match bridge.send(prompt, &[]).expect("the turn is sent or held") {
                Sent::Taken => self.taken.push(prompt),
                Sent::Held => self.held.push_back(prompt),
            }
        }

        /// Takes in what the bridge says became of the prompts it held.
        fn settle(&mut self, bridge: &mut dyn Bridge) {
            for outcome in bridge.settled() {
                let prompt = self
                    .held
                    .pop_front()
                    .expect("only a held prompt is settled");
                match outcome {
                    Ok(()) => self.taken.push(prompt),
                    Err(why) => self.unsent.push((prompt, why.to_string())),
                }
            }
        }
    }

    /// The id of the prompt `text` among the lines a CLI read.
    fn prompt_id(written: &str, text: &str) -> String {
        written
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|line| line["message"]["content"] == text)
            .and_then(|line| line["uuid"].as_str().map(str::to_owned))
            .expect("the prompt was written with its id")
    }

    #[cfg(unix)]
    #[test]
    fn a_prompt_stopped_while_the_cli_is_started_again_is_never_sent_nor_counted_for_a_rewind() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let input = dir.path().join("input");
        let config = stopped_after_one_turn(
            dir.path(),
            &format!(
                "read -r initialize\n\
                 while read -r line; do\n\
                 printf '%s\\n' \"$line\" >> {input}\n\
                 case \"$line\" in *'\"type\":\"user\"'*) {ONE_TURN};; esac\n\
                 done",
                input = input.display()
            ),
        );
        let (mut attachment, _groups) = stopped(dir.path(), &config);
        let bridge = attachment.bridge();
        // The stopped CLI took the first.
        let mut numbered = Numbered {
            taken: vec!["one"],
            ..Numbered::default()
        };

        numbered.send(bridge, "two");
        bridge.interrupt().expect("the held turn is stopped");
        numbered.send(bridge, "three");
        written_until(bridge, &input, r#""three""#);
        numbered.settle(bridge);
        numbered.send(bridge, "four");
        written_until(bridge, &input, r#""four""#);
        numbered.settle(bridge);
        let three = numbered
            .taken
            .iter()
            .position(|prompt| *prompt == "three")
            .expect("three was taken");
        bridge.rewind(three).expect("the rewind is asked");
        let written = written_until(bridge, &input, "rewind_files");

        assert!(!written.contains(r#""two""#), "{written}");
        assert_eq!(numbered.taken, ["one", "three", "four"]);
        assert_eq!(
            numbered.unsent,
            [(
                "two",
                "it was stopped before the `claude` CLI was started again".to_owned()
            )],
            "the shell is told the stopped prompt was never sent"
        );
        let rewound = written
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|line| line["request"]["subtype"] == "rewind_files")
            .expect("the rewind was written");
        assert_eq!(
            rewound["request"]["user_message_id"],
            prompt_id(&written, "three"),
            "the files go back to before the prompt chosen: {written}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_session_closed_while_its_cli_is_started_again_leaves_nothing_of_it_running() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let config = stopped_after_one_turn(dir.path(), "exec sleep 30");
        slow_transcript(dir.path());
        let (mut attachment, groups) = stopped(dir.path(), &config);
        attachment
            .bridge()
            .send("two", &[])
            .expect("the turn is held");

        drop(attachment);

        let group = groups
            .try_recv()
            .expect("the CLI started is named to the reaper before the session lets go");
        let alive = std::process::Command::new("kill")
            .args(["-0", "--", &format!("-{group}")])
            .stderr(std::process::Stdio::null())
            .status()
            .expect("kill runs");
        assert!(!alive.success(), "process group {group} is still running");
    }
}
