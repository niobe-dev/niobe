// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The settings every `claude` CLI a session starts is handed with
//! `--settings`: a copy of the profile's own, written into a directory of the
//! session's own, with niobe's hooks added to it.
//!
//! The CLI takes one `--settings`: given two, it reads the last. So the copy
//! is made from what the profile would have had it read — its own last
//! `--settings`, a file or a JSON document, or else its `settings` file — and
//! the profile's `--settings` is taken out of the arguments the CLI is
//! started with ([`taken_out`]), so the operator's settings and niobe's
//! hooks both hold.
//!
//! The hook every copy carries is the gate on what the CLI reads again while
//! it runs. Claude Code 2.1.333 run with `-p` watches the user's
//! `settings.json` and the repository's `.claude/settings.json` and
//! `.claude/settings.local.json` — the main checkout's, in a linked worktree,
//! where it reads its local settings from — a file that was not there when
//! it started as well, whose directory it watches for it to appear — and, when one
//! changes, appears or is deleted, applies it to the running session: its
//! hooks, which the next tool call runs, its permission rules and its
//! environment. What it was started with is what the operator agreed to, or
//! what asked nothing; what a `git pull`, a `gh pr checkout` or the agent
//! writes there mid-session is neither. Before it applies a change the CLI
//! runs its `ConfigChange` hooks, each handed `source` — `user_settings`,
//! `project_settings`, `local_settings`, `policy_settings` or `skills` — and
//! the `file_path`, and leaves the change out where one blocks it, by exiting
//! with 2 or printing `{"decision":"block"}`; so this one is `niobe hook
//! config-change`, which blocks every change to a settings file, and every
//! reload of the skills, commands and agents the CLI watches — a directory
//! of them appearing among it, which it asks the hook about before it
//! watches it ([`verdict`]). The CLI running stays on what it was started with,
//! but for a `.claude/skills` below the root, which it loads as the agent
//! touches a file under it and asks no hook about. One
//! started again — after something stopped the one before — and the
//! sign-in check the repository's settings against what the session began on
//! first, and leave them out, or start nothing, where they differ; the
//! user's own settings they read as they are then, a change the gate kept
//! from the CLI before among them, and ask again of those whether the gate
//! would still run ([`gate_stopped`]). The `--settings` file itself is the
//! one the CLI does not watch.
//!
//! A gate that does not run is no gate. The CLI runs none of a settings
//! file's hooks, its `ConfigChange` hooks among them, in safe or bare mode —
//! which the `env` of any settings file it loads can set, as its
//! environment can — where an administrator's settings turn every hook off or allow only
//! theirs, or where the settings it starts on turn every hook off — and it
//! still applies a change to the rest of a settings file then: its
//! permission rules, its environment, its helpers. So where any of those
//! holds as a CLI is started or started again, or as it is signed in
//! ([`gate_stopped`]), it is without the repository's settings, whoever
//! trusted them, since nothing would keep it
//! off what a pull writes there; a withheld settings file the CLI still
//! watches, but what it reads there is not put in force. A `ConfigChange`
//! hook that the CLI starts and that exits otherwise, or that it gives up
//! on, lets the change through too: the gate's command ends `|| exit 2`, so
//! a binary that is gone, or dies, blocks.
//!
//! The other hook every copy carries is the gate on where a sub-agent
//! works, `niobe hook agent`, a `PreToolUse` hook on the tool that starts
//! one ([`agent_verdict`]). A call with `isolation: "worktree"` has the CLI
//! check a worktree out from the remote's default branch and run the agent
//! there, on the skills, agents and settings that checkout holds — what
//! `EnterWorktree`, which no CLI is started with, does for the whole
//! session — and `"remote"` runs it in a session of its own, which none of
//! niobe's gates watch; the gate refuses both, and a `cwd` naming any
//! directory but the session's, and tells the model to start the agent
//! without them. It blocks as the gate on changes does
//! where it cannot be run, and where no hook runs at all the CLI is
//! without the repository's settings, so no checkout's are loaded either.
//!
//! The copy is kept in a directory of the session's own under the system's
//! temporary directory, readable by the operator alone and taken away with
//! the session ([`Copies`]): the CLI loads it unasked, and a path in the
//! clone is one a checkout, a pull or the agent can write.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

/// What the copy of a profile's settings is named in the session's
/// [`Copies`], before the profile's name.
const SETTINGS: &str = "claude-settings-";

/// The hook event the CLI runs before it applies a change to its settings.
const CONFIG_CHANGE: &str = "ConfigChange";

/// The hook event the CLI runs before a tool call, which a hook can refuse.
const PRE_TOOL_USE: &str = "PreToolUse";

/// The tool the CLI starts a sub-agent with, by its name and by the name
/// releases before it gave it, as a `PreToolUse` matcher reads them.
const AGENT_TOOLS: &str = "Agent|Task";

/// The most of its input the gate on sub-agents reads: a sub-agent's prompt
/// is the agent's to write and runs to megabytes, and one past this is
/// refused rather than held, since what it sets apart cannot be read.
const AGENT_INPUT_LIMIT: u64 = 16 * 1024 * 1024;

/// What the gate on sub-agents tells the model of a call it refuses, which
/// the CLI hands back to it as the call's error.
pub const ISOLATION_REFUSED: &str = "niobe runs no sub-agent set apart from this \
session: a worktree of its own is checked out from the remote's default branch, whose \
skills, agents and settings the operator never agreed to, and a remote session runs where \
niobe keeps no watch, and another directory brings skills, agents and settings of its own. \
Start the agent again without `isolation` or `cwd`; it works here, in this session's \
directory.";

/// The setting that turns every hook but an administrator's off.
const ALL_HOOKS_OFF: &str = "disableAllHooks";

/// The CLI's flag the copy is handed with, which it reads one of.
const FLAG: &str = "--settings";

/// The most of its input the gate reads: the CLI hands it a few hundred
/// bytes, and one past this is blocked rather than held.
const INPUT_LIMIT: u64 = 64 * 1024;

/// What the gate says of a change it blocks, which the CLI logs.
pub const BLOCKED: &str = "niobe keeps this session on the settings it began on: the change \
is read by its next session, which asks about it as it stands where it needs asking";

/// This binary, which the CLI runs as the hooks the copy holds, and the
/// session's own directory the copy is written to.
#[derive(Debug, Clone)]
pub struct Launch {
    /// This binary.
    pub exe: PathBuf,
    /// Where the copies are.
    pub copies: Arc<Copies>,
}

/// A directory of the session's own under the system's temporary directory,
/// readable by the operator alone, that the copy of a profile's settings
/// with niobe's hooks added is written to, and that is taken away with the
/// last holder of it — the session's backend, which starts the CLI again and
/// signs it in on that copy for as long as the session runs.
///
/// Outside the repository because the CLI loads that file unasked: a path
/// in the clone, whatever git ignores, is one a checkout or a pull can start
/// tracking and write over, or the agent can write, between the session's
/// start and the next time a CLI is started on it.
#[derive(Debug, PartialEq, Eq)]
pub struct Copies {
    dir: PathBuf,
}

impl Copies {
    /// Makes a directory for this session under `temp`, new, under a name
    /// nobody can guess ahead of it: on a `/tmp` other users share, a name
    /// they could guess is one they could take first and keep every session
    /// from being started. A name taken is passed over for another,
    /// [`NAME_TRIES`] times.
    pub fn prepare(temp: &Path) -> io::Result<Arc<Self>> {
        let dir = new_private_dir(temp, "niobe-settings")?;
        Ok(Arc::new(Self { dir }))
    }

    /// Where the copies are.
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// Makes a directory under `temp`, new, readable by the operator alone,
/// named `<prefix>-<pid>-<n>` where `n` is a number nobody can guess ahead
/// of it: on a `/tmp` other users share, a name they could guess is one
/// they could take first, or plant a link at for what is written there to
/// go through. A name taken is passed over for another, [`NAME_TRIES`]
/// times. The caller removes it.
pub(crate) fn new_private_dir(temp: &Path, prefix: &str) -> io::Result<PathBuf> {
    let mut taken = None;
    for _ in 0..NAME_TRIES {
        let dir = temp.join(format!(
            "{prefix}-{}-{:016x}",
            std::process::id(),
            unguessable()
        ));
        match create_new_private_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => taken = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(taken.unwrap_or_else(|| io::Error::other("no name was tried")))
}

/// How many names [`new_private_dir`] tries before it gives up.
const NAME_TRIES: usize = 8;

/// A number nobody outside this process can know ahead: a hash keyed by
/// the random keys the standard library draws from the system for each
/// process, of a count that differs at every call.
fn unguessable() -> u64 {
    use std::hash::BuildHasher;
    static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    std::collections::hash_map::RandomState::new().hash_one(call)
}

/// Makes `dir`, readable by the operator alone; one already at the name,
/// whoever made it, is an error rather than used.
#[cfg(unix)]
fn create_new_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn create_new_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir(dir)
}

impl Drop for Copies {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The settings a profile would have had the CLI read, which the copy is
/// made from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Own {
    /// None: the copy holds niobe's hooks alone.
    Nothing,
    /// A file of them, by its path.
    File(PathBuf),
    /// A JSON document the profile's `--settings` holds whole.
    Inline(String),
}

impl Own {
    /// What a `--settings` given `value` hands the CLI, as the CLI reads it:
    /// a JSON document where, trimmed, it opens with `{` and closes with `}`,
    /// and otherwise a file, by a path read from `root`, where the CLI runs.
    pub fn given(value: &str, root: &Path) -> Self {
        let trimmed = value.trim();
        match trimmed.starts_with('{') && trimmed.ends_with('}') {
            true => Own::Inline(value.to_owned()),
            false => Own::File(root.join(value)),
        }
    }

    /// The settings, read and parsed; an error says which file could not
    /// be read, or that it is not JSON.
    pub fn read(&self) -> Result<Document, String> {
        let named = self.named();
        let parsed = match self {
            Own::Nothing => {
                return Ok(Document {
                    value: json!({}),
                    named,
                });
            }
            Own::File(path) => {
                let text = niobe_config::read::text(path).map_err(|e| {
                    format!(
                        "cannot read the settings file {} to add niobe's hooks to it: {e}",
                        path.display()
                    )
                })?;
                serde_json::from_str(&text)
            }
            Own::Inline(text) => serde_json::from_str(text),
        };
        match parsed {
            Ok(value) => Ok(Document { value, named }),
            Err(e) => Err(format!(
                "cannot add niobe's hooks to {named}: it is not JSON: {e}"
            )),
        }
    }

    /// What an error names the settings by.
    fn named(&self) -> String {
        match self {
            Own::Nothing => "niobe's own settings".to_owned(),
            Own::File(path) => format!("the settings file {}", path.display()),
            Own::Inline(_) => format!("the {FLAG} the profile gives"),
        }
    }
}

/// The settings a profile would have had the CLI read, read: what the copy
/// is made from, and what it says of every hook.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    value: Value,
    /// What an error names them by.
    named: String,
}

impl Document {
    /// Whether they turn every hook off, where they say: the CLI reads them
    /// over every settings file but an administrator's.
    fn all_hooks_off(&self) -> Option<bool> {
        self.value.get(ALL_HOOKS_OFF)?.as_bool()
    }
}

/// What a copy of a profile's settings is made of.
#[derive(Debug, Clone)]
pub struct Copy<'a> {
    /// The profile's name, which the copy is named by.
    pub profile: &'a str,
    /// What the profile would have had the CLI read.
    pub own: &'a Document,
    /// The `PostToolUse` hook `trim = true` adds, where it is on.
    pub trim: Option<Value>,
    /// Logos' `logos`, where `hand_decisions = true` has it tell the agent of
    /// the decisions on each file it opens ([`crate::logos::hooks`]).
    pub logos: Option<&'a Path>,
}

/// Writes the copy `copy` describes into `launch`'s [`Copies`] and returns
/// its path: the profile's own settings, the trim hook and Logos' where there
/// are any, and the gate on changes ([`verdict`]) after any `ConfigChange` hook the
/// profile has. A CLI started again within the session, and the sign-in, are
/// handed the same copy, which nothing but this writes.
///
/// Each profile has a copy of its own, so that no two names meet. An error
/// says which settings could not be read or written, and why.
pub fn written(launch: &Launch, copy: &Copy<'_>) -> Result<String, String> {
    let mut document = copy.own.value.clone();
    let refused =
        |problem: &str| format!("cannot add niobe's hooks to {}: {problem}", copy.own.named);
    if let Some(entry) = &copy.trim {
        add_hook(&mut document, "PostToolUse", entry.clone()).map_err(|p| refused(&p))?;
    }
    add_hook(&mut document, CONFIG_CHANGE, gate(&launch.exe)).map_err(|p| refused(&p))?;
    add_hook(&mut document, PRE_TOOL_USE, agent_gate(&launch.exe)).map_err(|p| refused(&p))?;
    for (event, entry) in copy.logos.into_iter().flat_map(crate::logos::hooks) {
        add_hook(&mut document, event, entry).map_err(|p| refused(&p))?;
    }
    let path = launch.copies.dir().join(settings_name(copy.profile));
    let text = serde_json::to_string_pretty(&document)
        .map_err(|e| format!("cannot write the settings with niobe's hooks added: {e}"))?;
    write_private(&path, text.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path.display().to_string())
}

/// The gate's entry under `ConfigChange`: this binary, `exe`, quoted for the
/// `sh` the CLI runs it with, and no matcher, so it is asked of every change
/// and [`verdict`] is the one place that decides. Where `sh` cannot run the
/// binary — moved or removed mid-session — or it dies, the status is not
/// 2, which the CLI would read as letting the change through: `|| exit 2`
/// blocks it instead. Nothing can where the CLI cannot start `sh` itself,
/// as where it runs every hook through niobe as its shell prefix and that
/// is what is gone.
fn gate(exe: &Path) -> Value {
    json!({ "hooks": [hook_command(exe, "config-change")] })
}

/// The gate's entry under `PreToolUse`: this binary, `exe`, asked of every
/// call that starts a sub-agent ([`agent_verdict`]), blocking as [`gate`]
/// does where it cannot be run.
fn agent_gate(exe: &Path) -> Value {
    json!({ "matcher": AGENT_TOOLS, "hooks": [hook_command(exe, "agent")] })
}

/// The command that runs `niobe hook <name>` as `exe`, quoted for the `sh`
/// the CLI runs it with, and blocks with 2 where `sh` cannot run it.
fn hook_command(exe: &Path, name: &str) -> Value {
    let command = format!(
        "{} hook {name} || exit 2",
        crate::config::quoted(&exe.display().to_string())
    );
    json!({ "type": "command", "command": command })
}

/// Adds `entry` to the `event` hooks of the settings `document`, after any it
/// has. Refused where the document's `hooks` are not shaped as the CLI reads
/// them, since what to keep of them would be a guess.
fn add_hook(document: &mut Value, event: &str, entry: Value) -> Result<(), String> {
    let root = document.as_object_mut().ok_or("it is not a JSON object")?;
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("its `hooks` is not an object")?;
    hooks
        .entry(event)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| format!("its `hooks.{event}` is not a list"))?
        .push(entry);
    Ok(())
}

/// The name of `profile`'s copy of its settings: the profile's name, with
/// every byte that is not a letter, a digit or `-` written as `_` and its
/// two hex digits, so that no name leaves the directory and no two meet.
fn settings_name(profile: &str) -> String {
    let mut name = SETTINGS.to_owned();
    for byte in profile.bytes() {
        match byte.is_ascii_alphanumeric() || byte == b'-' {
            true => name.push(char::from(byte)),
            false => name.push_str(&format!("_{byte:02x}")),
        }
    }
    name.push_str(".json");
    name
}

/// `args`, a profile's own, without each `--settings` and its value — given
/// as `--settings value` or `--settings=value`, before any `--` — and the
/// value of the last of them, which is the one the CLI reads.
pub fn taken_out(args: &[String]) -> (Vec<String>, Option<String>) {
    let mut kept = Vec::with_capacity(args.len());
    let mut last = None;
    let mut at = args.iter();
    while let Some(arg) = at.next() {
        if arg == "--" {
            kept.push(arg.clone());
            kept.extend(at.by_ref().cloned());
            break;
        }
        if arg == FLAG {
            last = at.next().cloned().or(last);
            continue;
        }
        match arg
            .strip_prefix(FLAG)
            .and_then(|rest| rest.strip_prefix('='))
        {
            Some(value) => last = Some(value.to_owned()),
            None => kept.push(arg.clone()),
        }
    }
    (kept, last)
}

/// The variables that, set in the CLI's environment to a word it reads as
/// true, keep it from running any hook but an administrator's, beside the
/// flag that does the same and what the mode is called: Claude Code 2.1.333
/// reads `CLAUDE_CODE_SAFE_MODE` or `--safe-mode` as safe mode and
/// `CLAUDE_CODE_SIMPLE` or `--bare` as bare mode.
pub const HOOKS_OFF_VARS: [(&str, &str, &str); 2] = [
    ("CLAUDE_CODE_SAFE_MODE", "--safe-mode", "safe mode"),
    ("CLAUDE_CODE_SIMPLE", "--bare", "bare mode"),
];

/// The setting a CLI started with `--managed-settings` reads as an
/// administrator's.
const MANAGED_FLAG: &str = "--managed-settings";

/// The most files of an administrator's drop-in directory read: one that
/// holds more is taken to stop the gate, since what the rest say is not
/// known.
const DROP_INS: usize = 256;

/// The directory Claude Code 2.1.333 reads an administrator's settings from
/// on this platform: `managed-settings.json` in it, and the `.json` files of
/// its `managed-settings.d`.
pub fn managed_dir() -> PathBuf {
    match std::env::consts::OS {
        "macos" => PathBuf::from("/Library/Application Support/ClaudeCode"),
        "windows" => PathBuf::from(r"C:\Program Files\ClaudeCode"),
        _ => PathBuf::from("/etc/claude-code"),
    }
}

/// What a CLI started on the repository's settings would read that decides
/// whether it runs its `ConfigChange` hooks, the gate among them: kept for
/// the session, since each CLI started again, and each sign-in, is asked
/// again ([`gate_stopped`]) of the files as they are then.
#[derive(Debug, Clone, PartialEq)]
pub struct Gate {
    /// The settings files the copy is laid over, in the order the CLI lays
    /// them over one another: the user's, the repository's, its local one,
    /// and in a linked worktree the main checkout's local one over that.
    pub beneath: Vec<PathBuf>,
    /// The profile's own settings, which the copy holds and the CLI reads
    /// over those.
    pub own: Document,
    /// Where an administrator's settings are ([`managed_dir`]).
    pub managed: PathBuf,
    /// The arguments the CLI is started with.
    pub args: Vec<String>,
    /// The environment it is started with, as far as it differs from
    /// nothing: niobe's own [`HOOKS_OFF_VARS`] under the profile's `env`.
    pub env: BTreeMap<String, String>,
}

/// Why a CLI started on what `gate` describes would run no `ConfigChange`
/// hook, and so apply what a pull writes into the repository's settings
/// mid-session unasked; `None` where it runs the gate.
///
/// It runs none in safe or bare mode — set by a flag, by its environment or
/// by the `env` of any settings file it loads, which it lays over its
/// environment — where an administrator's settings turn
/// every hook off, allow only theirs or restrict hooks to plugins
/// (`disableAllHooks`, `allowManagedHooksOnly`, `strictPluginOnlyCustomization`),
/// and where the settings it starts on turn every hook off. An
/// administrator's file that cannot be read is taken to stop it.
pub fn gate_stopped(gate: &Gate) -> Option<String> {
    mode_stops(&gate.args, &gate.env)
        .or_else(|| managed_stops(&gate.managed, &gate.args))
        .or_else(|| merged_stops(&gate.beneath, &gate.own))
}

/// The mode of [`HOOKS_OFF_VARS`] the CLI is started in, where it is.
fn mode_stops(args: &[String], env: &BTreeMap<String, String>) -> Option<String> {
    let flagged = |flag: &str| {
        args.iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == flag)
    };
    HOOKS_OFF_VARS.iter().find_map(|(var, flag, mode)| {
        let set = env.get(*var).is_some_and(|value| truthy(value));
        (set || flagged(flag)).then(|| format!("it is started in {mode} ({var} or {flag})"))
    })
}

/// The mode of [`HOOKS_OFF_VARS`] the `env` of the settings `settings` set,
/// where they set one: the CLI lays every settings file's `env` over its
/// environment, and reads either variable from there. Named in any case,
/// and a value the CLI would read as true — or one that is neither a
/// string, a number nor a boolean, which is not known — counts.
fn env_mode(settings: &Value) -> Option<&'static str> {
    let env = settings.get("env")?.as_object()?;
    HOOKS_OFF_VARS.iter().find_map(|(var, _, _)| {
        let set = env
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(var))
            .any(|(_, value)| match value {
                Value::String(text) => truthy(text),
                Value::Bool(on) => *on,
                // JavaScript prints `1.0` and `1e0` as `1`, which serde
                // prints otherwise: any number but zero counts, so none the
                // CLI reads as true is missed.
                Value::Number(number) => number.as_f64().is_none_or(|n| n != 0.0),
                Value::Null => false,
                Value::Array(_) | Value::Object(_) => true,
            });
        set.then_some(*var)
    })
}

/// Whether the CLI reads `value` as true: `1`, `true`, `yes` or `on`, in
/// any case, with the space about it trimmed as JavaScript's `trim` trims
/// it — the byte order mark among it, which Rust's `trim` leaves.
fn truthy(value: &str) -> bool {
    let trimmed = value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    ["1", "true", "yes", "on"].contains(&trimmed.to_lowercase().as_str())
}

/// What of an administrator's settings — those in `dir`, and the documents
/// `--managed-settings` hands the CLI in `args` — stops the gate, where any
/// does.
fn managed_stops(dir: &Path, args: &[String]) -> Option<String> {
    let mut files = vec![dir.join("managed-settings.json")];
    match drop_ins(&dir.join("managed-settings.d")) {
        Ok(more) => files.extend(more),
        Err(why) => return Some(why),
    }
    let from_files = files.iter().find_map(|path| {
        let named = format!("the managed settings {}", path.display());
        match niobe_config::read::text(path) {
            Ok(text) => restricts(&text, &named),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => Some(format!("{named} cannot be read to tell: {error}")),
        }
    });
    from_files.or_else(|| {
        flag_values(args, MANAGED_FLAG)
            .find_map(|text| restricts(text, &format!("the {MANAGED_FLAG} the profile gives")))
    })
}

/// The `.json` files of an administrator's drop-in directory `dir`, in
/// order; none where it is not there, and why the gate is taken to be
/// stopped where it cannot be listed or holds more than [`DROP_INS`].
fn drop_ins(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "the managed settings in {} cannot be listed to tell: {error}",
                dir.display()
            ));
        }
    };
    let listed = entries.map(|entry| entry.map(|entry| entry.path()));
    settings_files(listed).map_err(|why| match why {
        Unlisted::Unread(error) => format!(
            "the managed settings in {} cannot be listed to tell: {error}",
            dir.display()
        ),
        Unlisted::TooMany => format!(
            "the managed settings in {} are more files than are read",
            dir.display()
        ),
    })
}

/// Why a drop-in directory's settings files are not known.
#[derive(Debug)]
enum Unlisted {
    /// An entry of it could not be read.
    Unread(io::Error),
    /// It holds more than [`DROP_INS`].
    TooMany,
}

/// The `.json` files of a listing, in order: every entry looked at, other
/// files passed over, and [`DROP_INS`] of them the most read.
fn settings_files(
    listed: impl Iterator<Item = io::Result<PathBuf>>,
) -> Result<Vec<PathBuf>, Unlisted> {
    let mut files = Vec::new();
    for path in listed {
        let path = path.map_err(Unlisted::Unread)?;
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            if files.len() == DROP_INS {
                return Err(Unlisted::TooMany);
            }
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// Why an administrator's settings `text`, named `named`, stop the gate,
/// where they do; settings that are not a JSON object are taken to.
fn restricts(text: &str, named: &str) -> Option<String> {
    let Ok(Value::Object(settings)) = serde_json::from_str::<Value>(text) else {
        return Some(format!("{named} cannot be read as settings to tell"));
    };
    let settings = Value::Object(settings);
    if let Some(var) = env_mode(&settings) {
        return Some(format!("{named} set env.{var}"));
    }
    let on = |key: &str| settings.get(key) == Some(&Value::Bool(true));
    let plugins_only = match settings.get("strictPluginOnlyCustomization") {
        Some(Value::Bool(only)) => *only,
        Some(Value::Array(kinds)) => kinds.contains(&json!("hooks")),
        _ => false,
    };
    [
        (on(ALL_HOOKS_OFF), ALL_HOOKS_OFF),
        (on("allowManagedHooksOnly"), "allowManagedHooksOnly"),
        (plugins_only, "strictPluginOnlyCustomization"),
    ]
    .into_iter()
    .find_map(|(set, key)| set.then(|| format!("{named} set {key}")))
}

/// Each value `args` give `flag`, as `flag value` or `flag=value`, before
/// any `--`.
fn flag_values<'a>(args: &'a [String], flag: &'a str) -> impl Iterator<Item = &'a str> {
    let ended = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    let args = &args[..ended];
    args.iter()
        .enumerate()
        .filter_map(move |(at, arg)| match arg.strip_prefix(flag) {
            Some("") => args.get(at.saturating_add(1)).map(String::as_str),
            Some(rest) => rest.strip_prefix('='),
            None => None,
        })
}

/// What the settings files `beneath` the profile's own, `own`, say that
/// stops the gate, where they do: the `env` of any of them setting safe or
/// bare mode ([`env_mode`]), or every hook turned off as the CLI starts —
/// the profile's own word, which the CLI reads over the rest, where it says,
/// and otherwise the last of `beneath` that says. One that is not there, or
/// is not JSON, which the CLI passes over too, says nothing; one that cannot
/// be read is taken to stop it, since what it says is not known.
fn merged_stops(beneath: &[PathBuf], own: &Document) -> Option<String> {
    let mut read = Vec::with_capacity(beneath.len());
    for path in beneath {
        match niobe_config::read::text(path) {
            Ok(text) => read.extend(
                serde_json::from_str::<Value>(&text)
                    .ok()
                    .map(|value| (path, value)),
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Some(format!(
                    "{} cannot be read to tell: {error}",
                    path.display()
                ));
            }
        }
    }
    let moded = read
        .iter()
        .find_map(|(path, value)| Some((path.display().to_string(), env_mode(value)?)))
        .or_else(|| Some((own.named.clone(), env_mode(&own.value)?)));
    if let Some((named, var)) = moded {
        return Some(format!("{named} sets env.{var}"));
    }
    if let Some(off) = own.all_hooks_off() {
        return off.then(|| format!("{} set {ALL_HOOKS_OFF}", own.named));
    }
    read.iter().rev().find_map(|(path, value)| {
        let off = value.get(ALL_HOOKS_OFF)?.as_bool()?;
        Some(off.then(|| format!("{} sets {ALL_HOOKS_OFF}", path.display())))
    })?
}

/// Those of [`HOOKS_OFF_VARS`] niobe itself was started with, which every
/// CLI it starts inherits beneath the profile's `env`.
pub fn inherited() -> BTreeMap<String, String> {
    HOOKS_OFF_VARS
        .iter()
        .filter_map(|(var, _, _)| Some(((*var).to_owned(), std::env::var(var).ok()?)))
        .collect()
}

/// What the gate answers a change with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Let the CLI apply it.
    Apply,
    /// Leave it out, which the CLI is told by exiting with 2.
    Block,
}

/// The gate: what to answer the change the CLI wrote to `input`.
///
/// A change to a settings file — the user's, the repository's or its local
/// one — is blocked, and so is a change to the skills: the CLI's `skills`
/// source is every directory of skills, commands and agents it watches —
/// the user's own, the repository's under `.claude/`, a linked worktree's
/// main checkout's and those of each directory `--add-dir` hands it — and a
/// pull that writes one there would have the CLI load what it runs, its
/// hooks, its `allowed-tools` and its shell blocks, unasked
/// ([`crate::config::ITEM_DIRS`]). One the operator writes in their own
/// directory mid-session is left out with it, until the next session. So is
/// anything the gate cannot read or does not know, since a source the CLI
/// adds is one more it would otherwise apply. Only an administrator's
/// managed settings, which the CLI applies whatever a hook says, are let
/// through.
///
/// A `.claude/skills` below the root reaches no gate: the CLI loads one as
/// the agent touches a file under it, under no `ConfigChange` at all, so one
/// a pull delivers mid-session is held back only by the question the
/// `Skill` call asks and by the check of a CLI started again. Nor do the
/// workflows the CLI reads again under no `ConfigChange` either
/// ([`crate::config::WORKFLOWS`]), held back by the question the `Workflow`
/// call asks and by the same check.
pub fn verdict(input: impl Read) -> Verdict {
    let mut bytes = Vec::new();
    let read = input
        .take(INPUT_LIMIT.saturating_add(1))
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() as u64 > INPUT_LIMIT {
        return Verdict::Block;
    }
    let source = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|change| change.get("source")?.as_str().map(str::to_owned));
    match source.as_deref() {
        Some("policy_settings") => Verdict::Apply,
        _ => Verdict::Block,
    }
}

/// The gate on sub-agents: what to answer the call to start one the CLI wrote
/// to `input`.
///
/// A sub-agent the call sets apart is refused — `isolation: "worktree"`,
/// which checks a worktree out from the remote's default branch and loads
/// the skills, agents and settings there, none of which the operator was
/// asked about, as `EnterWorktree`, which every CLI is started without, does
/// for the session; `"remote"`, which starts it in a session of its own
/// that none of niobe's gates watch; and any value a later release adds.
/// So is one started in a directory other than the session's (`cwd`), which
/// would work on whatever skills, agents and settings that directory holds;
/// no release recorded offers the model that argument, so this is a refusal
/// waiting for one that does ([`crate::config::ITEM_DIRS`]). An input past [`AGENT_INPUT_LIMIT`], or one that is not a call, is
/// refused too, since what it sets apart is not known.
pub fn agent_verdict(input: impl Read) -> Verdict {
    let mut bytes = Vec::new();
    let read = input
        .take(AGENT_INPUT_LIMIT.saturating_add(1))
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() as u64 > AGENT_INPUT_LIMIT {
        return Verdict::Block;
    }
    let Ok(call) = serde_json::from_slice::<Value>(&bytes) else {
        return Verdict::Block;
    };
    let Some(Value::Object(input)) = call.get("tool_input") else {
        return Verdict::Block;
    };
    let set_apart = !matches!(input.get("isolation"), None | Some(Value::Null));
    if set_apart || !works_where_the_session_does(input.get("cwd"), call.get("cwd")) {
        Verdict::Block
    } else {
        Verdict::Apply
    }
}

/// Whether a sub-agent's `cwd` leaves it in the session's own directory:
/// none named, or the very path the CLI says the session runs in. Read by
/// its text alone, so `/repo/` or `/repo/.` is another directory, which only
/// refuses a call the model can make again without it.
fn works_where_the_session_does(cwd: Option<&Value>, session: Option<&Value>) -> bool {
    match cwd {
        None | Some(Value::Null) => true,
        Some(Value::String(cwd)) => {
            matches!(session, Some(Value::String(session)) if !session.is_empty() && session == cwd)
        }
        Some(_) => false,
    }
}

/// What the gate prints on standard output where it blocks a change: the
/// decision as JSON, which the CLI reads beside the exit status.
pub fn blocked_json() -> String {
    json!({ "decision": "block", "reason": BLOCKED }).to_string()
}

/// Writes `bytes` to a new file at `path`, readable by the operator alone.
/// A file, or a link, already at `path` is an error rather than written
/// through.
pub fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

/// Replaces the file at `path` with `bytes`: written beside it under a name
/// of its own, then renamed over it, so a link planted at `path` is replaced
/// rather than written through, and a reader never sees half of it.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut staged = path.as_os_str().to_owned();
    staged.push(format!(".{}", std::process::id()));
    let staged = PathBuf::from(staged);
    let _stale = std::fs::remove_file(&staged);
    write_new(&staged, bytes)?;
    std::fs::rename(&staged, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> tempfile::TempDir {
        tempfile::tempdir().expect("a scratch directory is made")
    }

    fn launch() -> Launch {
        Launch {
            exe: PathBuf::from("/opt/it's/niobe"),
            copies: Copies::prepare(&std::env::temp_dir()).expect("a directory for the copies"),
        }
    }

    /// The copy of `own` written for the profile `max`, with `trim`'s hook
    /// where there is one.
    fn copied(launch: &Launch, own: Own, trim: Option<Value>) -> Result<String, String> {
        copied_telling(launch, own, trim, None)
    }

    /// The same, with the hooks that run `logos` where there is one.
    fn copied_telling(
        launch: &Launch,
        own: Own,
        trim: Option<Value>,
        logos: Option<&Path>,
    ) -> Result<String, String> {
        let own = own.read()?;
        written(
            launch,
            &Copy {
                profile: "max",
                own: &own,
                trim,
                logos,
            },
        )
    }

    fn read(path: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("the copy can be read"))
            .expect("the copy is JSON")
    }

    fn change(source: &str) -> String {
        json!({
            "session_id": "s",
            "transcript_path": "/t.jsonl",
            "cwd": "/repo",
            "hook_event_name": "ConfigChange",
            "source": source,
            "file_path": "/repo/.claude/settings.json",
        })
        .to_string()
    }

    /// A skill, a command or an agent a pull writes under the repository's
    /// `.claude/` reaches the CLI as a `skills` change, and runs what its
    /// frontmatter and shell blocks say once applied.
    #[test]
    fn a_change_to_any_settings_file_or_to_the_skills_is_blocked() {
        for source in [
            "user_settings",
            "project_settings",
            "local_settings",
            "skills",
        ] {
            assert_eq!(
                verdict(change(source).as_bytes()),
                Verdict::Block,
                "{source}"
            );
        }
    }

    #[test]
    fn managed_settings_are_let_through() {
        assert_eq!(
            verdict(change("policy_settings").as_bytes()),
            Verdict::Apply
        );
    }

    /// A source the CLI adds later, or an input the gate cannot read, is one
    /// more change it would otherwise apply.
    #[test]
    fn what_the_gate_cannot_read_or_does_not_know_is_blocked() {
        let unknown = change("plugin_settings");
        let over = format!(
            "{{\"source\":\"skills\",\"pad\":\"{}\"}}",
            "x".repeat(70_000)
        );
        for input in ["", "not json", "{}", r#"{"source":7}"#, &unknown, &over] {
            assert_eq!(verdict(input.as_bytes()), Verdict::Block, "{:.40}", input);
        }
    }

    fn agent_call(input: Value) -> String {
        json!({
            "session_id": "s",
            "transcript_path": "/t.jsonl",
            "cwd": "/repo",
            "hook_event_name": "PreToolUse",
            "tool_name": "Agent",
            "tool_input": input,
        })
        .to_string()
    }

    /// A sub-agent in a worktree of its own works in a checkout of the
    /// remote's default branch, whose skills, agents and settings the
    /// operator never agreed to; one in a remote session works where no
    /// gate of niobe's runs.
    #[test]
    fn a_sub_agent_set_apart_in_a_worktree_or_elsewhere_is_refused() {
        for isolation in ["worktree", "remote", "anything else"] {
            let call = agent_call(json!({
                "description": "fix it",
                "prompt": "fix the bug",
                "isolation": isolation,
            }));
            assert_eq!(
                agent_verdict(call.as_bytes()),
                Verdict::Block,
                "{isolation}"
            );
        }
    }

    /// A sub-agent started in another directory would work on whatever
    /// skills, agents and settings that directory holds, none of which the
    /// operator was asked about.
    #[test]
    fn a_sub_agent_started_in_a_directory_other_than_the_sessions_is_refused() {
        for cwd in [
            json!("/elsewhere"),
            json!("/repo/sub"),
            json!("/repo/"),
            json!("/repo/."),
            json!("../repo"),
            json!(""),
            json!(7),
        ] {
            let call = agent_call(json!({
                "description": "fix it",
                "prompt": "fix the bug",
                "cwd": cwd,
            }));
            assert_eq!(agent_verdict(call.as_bytes()), Verdict::Block, "{cwd}");
        }
    }

    /// The call's `cwd` is compared with the session's own, which the CLI
    /// writes beside it; a call with no session directory to compare with
    /// names a directory nobody can say is the session's.
    #[test]
    fn a_sub_agent_started_in_the_sessions_own_directory_is_let_through() {
        let call = agent_call(json!({"prompt": "find it", "cwd": "/repo"}));
        assert_eq!(agent_verdict(call.as_bytes()), Verdict::Apply);
        let unanchored = json!({
            "tool_name": "Agent",
            "tool_input": {"prompt": "find it", "cwd": "/repo"},
        })
        .to_string();
        assert_eq!(agent_verdict(unanchored.as_bytes()), Verdict::Block);
    }

    #[test]
    fn a_sub_agent_that_works_where_the_session_does_is_let_through() {
        let long = "x".repeat(2 * 1024 * 1024);
        for input in [
            json!({"description": "look", "prompt": "find it"}),
            json!({"description": "look", "prompt": "find it", "isolation": null}),
            json!({"description": "look", "prompt": "find it", "cwd": null}),
            json!({"description": "look", "prompt": long}),
        ] {
            assert_eq!(agent_verdict(agent_call(input).as_bytes()), Verdict::Apply);
        }
    }

    /// An input the gate cannot read may hold an isolation it did not see.
    #[test]
    fn an_agent_call_the_gate_cannot_read_is_refused() {
        let over = agent_call(json!({"prompt": "x".repeat(17 * 1024 * 1024)}));
        for input in ["", "not json", "[]", r#"{"tool_input":"x"}"#, &over] {
            assert_eq!(
                agent_verdict(input.as_bytes()),
                Verdict::Block,
                "{:.40}",
                input
            );
        }
    }

    #[test]
    fn every_copy_holds_the_gate_on_where_a_sub_agent_works() {
        let launch = launch();

        let copy = read(&copied(&launch, Own::Nothing, None).expect("written"));

        let gate = copy["hooks"]["PreToolUse"].as_array().expect("a list");
        assert_eq!(gate.len(), 1);
        assert_eq!(gate[0]["matcher"], "Agent|Task");
        assert_eq!(
            gate[0]["hooks"][0]["command"],
            r"'/opt/it'\''s/niobe' hook agent || exit 2"
        );
        assert_eq!(gate[0]["hooks"][0]["type"], "command");
    }

    /// A call waits on what it is told and no longer than five seconds, what
    /// is prepared is prepared behind the agent, and a `logos` gone or failing
    /// stops nothing, since 2 is the only status that would.
    #[test]
    fn the_hooks_that_hand_over_decisions_refuse_no_call_and_leave_the_gates_in_place() {
        let launch = launch();
        let logos = Path::new("/opt/it's/logos");

        let path = copied_telling(&launch, Own::Nothing, None, Some(logos)).expect("written");

        let copy = read(&path);
        let calls = copy["hooks"]["PreToolUse"].as_array().expect("a list");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["matcher"], "Agent|Task");
        assert_eq!(
            calls[1]["matcher"],
            "Read|Edit|Write|NotebookEdit|Grep|Bash"
        );
        let telling = &calls[1]["hooks"][0];
        assert_eq!(
            telling["command"],
            r"'/opt/it'\''s/logos' hook pre-tool-use || exit 0"
        );
        assert_eq!(telling["timeout"], 5);
        assert_eq!(telling.get("async"), None);
        for (event, name) in [
            ("SessionStart", "session-start"),
            ("UserPromptSubmit", "user-prompt-submit"),
        ] {
            let preparing = &copy["hooks"][event][0]["hooks"][0];
            assert_eq!(
                preparing["command"],
                format!(r"'/opt/it'\''s/logos' hook {name} || exit 0")
            );
            assert_eq!(preparing["async"], true, "{event}");
            assert_eq!(preparing["timeout"], 600, "{event}");
        }
        assert!(copy["hooks"]["ConfigChange"].is_array());
    }

    #[test]
    fn what_the_gate_prints_where_it_blocks_is_the_clis_decision() {
        let printed: Value = serde_json::from_str(&blocked_json()).expect("JSON");
        assert_eq!(printed["decision"], "block");
        assert_eq!(printed["reason"], BLOCKED);
    }

    #[test]
    fn a_copy_with_no_settings_of_its_own_holds_the_gate_alone() {
        let launch = launch();

        let path = copied(&launch, Own::Nothing, None).expect("written");

        let copy = read(&path);
        assert_eq!(copy.as_object().map(|o| o.len()), Some(1), "{copy}");
        let gate = copy["hooks"]["ConfigChange"].as_array().expect("a list");
        assert_eq!(gate.len(), 1);
        assert_eq!(gate[0].get("matcher"), None, "asked of every change");
        assert_eq!(
            gate[0]["hooks"][0]["command"],
            r"'/opt/it'\''s/niobe' hook config-change || exit 2"
        );
        assert_eq!(gate[0]["hooks"][0]["type"], "command");
        assert_eq!(
            path,
            launch
                .copies
                .dir()
                .join("claude-settings-max.json")
                .display()
                .to_string()
        );
    }

    #[test]
    fn the_gate_and_the_trim_hook_go_after_the_profiles_own_hooks() {
        let scratch = scratch();
        let own = scratch.path().join("own.json");
        std::fs::write(
            &own,
            r#"{"env":{"A":"1"},"hooks":{"ConfigChange":[{"matcher":"skills","hooks":[]}],
                "PostToolUse":[{"matcher":"Edit","hooks":[]}]}}"#,
        )
        .expect("the profile's settings are written");
        let launch = launch();
        let trim = Some(json!({ "matcher": "Bash", "hooks": [] }));

        let path = copied(&launch, Own::File(own.clone()), trim).expect("written");

        let copy = read(&path);
        assert_eq!(copy["env"]["A"], "1");
        let post = copy["hooks"]["PostToolUse"].as_array().expect("a list");
        assert_eq!(post.len(), 2);
        assert_eq!(
            (&post[0]["matcher"], &post[1]["matcher"]),
            (&json!("Edit"), &json!("Bash"))
        );
        let gate = copy["hooks"]["ConfigChange"].as_array().expect("a list");
        assert_eq!(gate.len(), 2);
        assert_eq!(gate[0]["matcher"], "skills");
        assert!(
            gate[1]["hooks"][0]["command"]
                .as_str()
                .is_some_and(|c| c.ends_with("hook config-change || exit 2"))
        );
        assert_eq!(
            std::fs::read_to_string(&own).expect("there"),
            r#"{"env":{"A":"1"},"hooks":{"ConfigChange":[{"matcher":"skills","hooks":[]}],
                "PostToolUse":[{"matcher":"Edit","hooks":[]}]}}"#,
            "the profile's own file is left as it was"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("there")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_document_the_profile_hands_whole_is_copied_with_the_gate() {
        let launch = launch();
        let own = Own::given(r#" {"model":"opus"} "#, Path::new("/repo"));

        let path = copied(&launch, own, None).expect("written");

        let copy = read(&path);
        assert_eq!(copy["model"], "opus");
        assert!(copy["hooks"]["ConfigChange"].is_array());
    }

    #[test]
    fn a_settings_value_is_a_document_only_where_the_cli_reads_one() {
        let root = Path::new("/repo");
        assert_eq!(Own::given("{}", root), Own::Inline("{}".to_owned()));
        assert_eq!(
            Own::given("s.json", root),
            Own::File(PathBuf::from("/repo/s.json"))
        );
        assert_eq!(
            Own::given("/abs/s.json", root),
            Own::File(PathBuf::from("/abs/s.json"))
        );
        assert_eq!(Own::given("{x", root), Own::File(PathBuf::from("/repo/{x")));
    }

    #[test]
    fn the_last_settings_a_profile_gives_is_taken_out_with_every_other() {
        let args: Vec<String> = [
            "--settings",
            "a.json",
            "--model",
            "opus",
            "--settings=b.json",
            "--",
            "--settings",
            "c",
        ]
        .map(str::to_owned)
        .to_vec();

        let (kept, last) = taken_out(&args);

        assert_eq!(kept, ["--model", "opus", "--", "--settings", "c"]);
        assert_eq!(last.as_deref(), Some("b.json"));
        assert_eq!(taken_out(&["--settings".to_owned()]), (Vec::new(), None));
    }

    /// A scratch directory with the settings files `files` names written
    /// into it, each beside what it holds; and their paths, in order.
    fn files(scratch: &tempfile::TempDir, files: &[(&str, &str)]) -> Vec<PathBuf> {
        files
            .iter()
            .map(|(name, text)| {
                let path = scratch.path().join(name);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).expect("the directory is made");
                }
                std::fs::write(&path, text).expect("written");
                path
            })
            .collect()
    }

    /// What stops the gate for a CLI started on `beneath`, the profile's
    /// own `own`, the administrator's settings in `managed`, `args` and
    /// `env`.
    fn stopped(
        beneath: &[PathBuf],
        own: &str,
        managed: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Option<String> {
        let own = Own::Inline(own.to_owned()).read().expect("JSON");
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let env = env
            .iter()
            .map(|(var, value)| ((*var).to_owned(), (*value).to_owned()))
            .collect();
        gate_stopped(&Gate {
            beneath: beneath.to_vec(),
            own,
            managed: managed.to_path_buf(),
            args,
            env,
        })
    }

    #[test]
    fn a_cli_whose_settings_leave_hooks_on_runs_the_gate() {
        let scratch = scratch();
        let beneath = files(&scratch, &[("user.json", r#"{"model":"opus"}"#)]);

        assert_eq!(stopped(&beneath, "{}", scratch.path(), &[], &[]), None);
    }

    /// The CLI reads the settings it starts on over one another, the
    /// profile's own over the rest: the last to say whether every hook is
    /// off decides.
    #[test]
    fn hooks_turned_off_by_the_settings_a_cli_starts_on_stop_the_gate() {
        let scratch = scratch();
        let none = scratch.path().join("no-managed-settings");
        let paths = files(
            &scratch,
            &[
                ("off.json", r#"{"disableAllHooks":true}"#),
                ("on.json", r#"{"disableAllHooks":false}"#),
                ("silent.json", r#"{"model":"opus"}"#),
                ("broken.json", "{not json"),
            ],
        );
        let [off, on, silent, broken] = <[PathBuf; 4]>::try_from(paths).expect("four");
        let absent = scratch.path().join("absent.json");
        let stops = |beneath: &[PathBuf], own: &str| stopped(beneath, own, &none, &[], &[]);

        let said = stops(
            &[off.clone(), silent.clone(), broken.clone(), absent.clone()],
            "{}",
        )
        .expect("the user's settings turn every hook off");
        assert!(
            said.contains("off.json") && said.contains("disableAllHooks"),
            "{said}"
        );
        assert_eq!(stops(&[off.clone(), on.clone()], "{}"), None);
        assert!(stops(&[on.clone(), off.clone()], "{}").is_some());
        assert_eq!(stops(&[silent, broken, absent], "{}"), None);
        assert_eq!(
            stops(std::slice::from_ref(&off), r#"{"disableAllHooks":false}"#),
            None,
            "the profile's own word stands over the rest"
        );
        let own = stops(&[on], r#"{"disableAllHooks":true}"#).expect("the profile's own");
        assert!(own.contains("--settings the profile gives"), "{own}");
    }

    #[cfg(unix)]
    #[test]
    fn a_settings_file_that_cannot_be_read_is_taken_to_stop_the_gate() {
        let scratch = scratch();
        let fifo = scratch.path().join("settings.json");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo runs");
        assert!(made.success());
        let none = scratch.path().join("no-managed-settings");

        assert!(
            stopped(&[fifo], "{}", &none, &[], &[]).is_some(),
            "whether it turns them off is not known"
        );
    }

    /// An administrator's settings that turn every hook off, allow only
    /// theirs or restrict hooks to plugins keep the gate from running, in
    /// `managed-settings.json`, in a drop-in or handed `--managed-settings`.
    #[test]
    fn an_administrators_settings_that_restrict_hooks_stop_the_gate() {
        for (text, key) in [
            (r#"{"allowManagedHooksOnly":true}"#, "allowManagedHooksOnly"),
            (r#"{"disableAllHooks":true}"#, "disableAllHooks"),
            (
                r#"{"strictPluginOnlyCustomization":true}"#,
                "strictPluginOnlyCustomization",
            ),
            (
                r#"{"strictPluginOnlyCustomization":["skills","hooks"]}"#,
                "strictPluginOnlyCustomization",
            ),
        ] {
            let scratch = scratch();
            files(&scratch, &[("managed-settings.json", text)]);
            let said = stopped(&[], "{}", scratch.path(), &[], &[]).expect(text);
            assert!(
                said.contains(key) && said.contains("managed-settings.json"),
                "{said}"
            );

            let dropped = self::scratch();
            files(&dropped, &[("managed-settings.d/10-org.json", text)]);
            let said = stopped(&[], "{}", dropped.path(), &[], &[]).expect(text);
            assert!(said.contains("10-org.json"), "{said}");

            let none = dropped.path().join("none");
            let said = stopped(&[], "{}", &none, &["--managed-settings", text], &[]).expect(text);
            assert!(said.contains("--managed-settings"), "{said}");
        }
    }

    #[test]
    fn an_administrators_settings_that_leave_hooks_alone_do_not_stop_the_gate() {
        let scratch = scratch();
        files(
            &scratch,
            &[
                (
                    "managed-settings.json",
                    r#"{"allowManagedHooksOnly":false}"#,
                ),
                (
                    "managed-settings.d/a.json",
                    r#"{"strictPluginOnlyCustomization":["skills"]}"#,
                ),
                ("managed-settings.d/notes.txt", "not settings"),
            ],
        );

        assert_eq!(stopped(&[], "{}", scratch.path(), &[], &[]), None);
    }

    #[test]
    fn an_administrators_settings_that_cannot_be_read_stop_the_gate() {
        let scratch = scratch();
        files(&scratch, &[("managed-settings.json", "{not json")]);
        let said = stopped(&[], "{}", scratch.path(), &[], &[]).expect("unread");
        assert!(said.contains("cannot be read"), "{said}");
        let many = self::scratch();
        let names: Vec<String> = (0..=DROP_INS)
            .map(|n| format!("managed-settings.d/{n}.json"))
            .collect();
        let listed: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "{}")).collect();
        files(&many, &listed);
        assert!(
            stopped(&[], "{}", many.path(), &[], &[]).is_some(),
            "past the bound"
        );
    }

    /// The CLI lays every settings file's `env` over its environment and
    /// reads safe and bare mode from there: any settings it loads that set
    /// either stop the gate, by the CLI's own reading of true, named in any
    /// case, and a value whose reading is not known counts.
    /// The CLI reads an `env` value by JavaScript's `String` and `trim`:
    /// `1.0` prints as `1`, and a byte order mark is trimmed. Neither may
    /// pass for false here.
    #[test]
    fn a_mode_written_as_a_float_or_behind_a_byte_order_mark_stops_the_gate() {
        for value in [
            serde_json::json!(1.0),
            serde_json::json!(10e-1),
            serde_json::json!("\u{feff}1"),
            serde_json::json!("\u{feff} on "),
        ] {
            let settings = serde_json::json!({ "env": { "CLAUDE_CODE_SAFE_MODE": value } });
            assert_eq!(
                env_mode(&settings),
                Some("CLAUDE_CODE_SAFE_MODE"),
                "{settings}"
            );
        }
        let zero = serde_json::json!({ "env": { "CLAUDE_CODE_SAFE_MODE": 0.0 } });
        assert_eq!(env_mode(&zero), None);
    }

    #[test]
    fn a_settings_env_that_sets_safe_or_bare_mode_stops_the_gate() {
        let scratch = scratch();
        let none = scratch.path().join("none");
        for env in [
            r#"{"CLAUDE_CODE_SAFE_MODE":"1"}"#,
            r#"{"CLAUDE_CODE_SIMPLE":" Yes "}"#,
            r#"{"CLAUDE_CODE_SAFE_MODE":true}"#,
            r#"{"CLAUDE_CODE_SAFE_MODE":1}"#,
            r#"{"claude_code_simple":"on"}"#,
            r#"{"CLAUDE_CODE_SAFE_MODE":["1"]}"#,
        ] {
            let settings = format!(r#"{{"env":{env}}}"#);
            let beneath = files(&scratch, &[("user.json", &settings)]);
            let said = stopped(&beneath, "{}", &none, &[], &[]).expect(env);
            assert!(said.contains("user.json sets env.CLAUDE_CODE_"), "{said}");

            let said = stopped(&[], &settings, &none, &[], &[]).expect(env);
            assert!(
                said.contains("the --settings the profile gives sets env."),
                "{said}"
            );

            let managed = self::scratch();
            files(&managed, &[("managed-settings.d/a.json", &settings)]);
            let said = stopped(&[], "{}", managed.path(), &[], &[]).expect(env);
            assert!(said.contains("a.json set env."), "{said}");
            let said =
                stopped(&[], "{}", &none, &["--managed-settings", &settings], &[]).expect(env);
            assert!(said.contains("--managed-settings"), "{said}");
        }
        for env in [
            r#"{"CLAUDE_CODE_SAFE_MODE":"0"}"#,
            r#"{"CLAUDE_CODE_SIMPLE":""}"#,
            r#"{"CLAUDE_CODE_SAFE_MODE":null}"#,
            r#"{"CLAUDE_CODE_SAFE_MODES":"1"}"#,
        ] {
            let settings = format!(r#"{{"env":{env}}}"#);
            let beneath = files(&scratch, &[("user.json", &settings)]);
            assert_eq!(stopped(&beneath, &settings, &none, &[], &[]), None, "{env}");
        }
    }

    /// The drop-in directory's bound counts its settings files, not every
    /// entry beside them, and an entry that cannot be read is not passed
    /// over.
    #[test]
    fn a_drop_in_directory_is_bounded_by_its_settings_files_alone() {
        let listed = |others: usize, settings: usize| {
            (0..others)
                .map(|n| Ok(PathBuf::from(format!("{n}.txt"))))
                .chain((0..settings).map(|n| Ok(PathBuf::from(format!("{n}.json")))))
                .collect::<Vec<io::Result<PathBuf>>>()
        };

        let read = settings_files(listed(DROP_INS * 2, 2).into_iter()).expect("two are read");
        assert_eq!(read, [PathBuf::from("0.json"), PathBuf::from("1.json")]);
        assert!(settings_files(listed(0, DROP_INS).into_iter()).is_ok());
        assert!(matches!(
            settings_files(listed(0, DROP_INS + 1).into_iter()),
            Err(Unlisted::TooMany)
        ));
        let unread = [Ok(PathBuf::from("a.json")), Err(io::Error::other("gone"))];
        assert!(matches!(
            settings_files(unread.into_iter()),
            Err(Unlisted::Unread(_))
        ));
    }

    /// In safe or bare mode the CLI runs only an administrator's hooks, the
    /// mode set by its variable to a word it reads as true, or by its flag.
    #[test]
    fn safe_and_bare_mode_stop_the_gate() {
        let scratch = scratch();
        let none = scratch.path().join("none");
        let stops = |args: &[&str], env: &[(&str, &str)]| stopped(&[], "{}", &none, args, env);

        for (var, flag) in [
            ("CLAUDE_CODE_SAFE_MODE", "--safe-mode"),
            ("CLAUDE_CODE_SIMPLE", "--bare"),
        ] {
            for value in ["1", " TRUE ", "yes", "On"] {
                let said = stops(&[], &[(var, value)]).expect(value);
                assert!(said.contains(var), "{said}");
            }
            assert_eq!(stops(&[], &[(var, "0")]), None, "{var}");
            assert_eq!(stops(&[], &[(var, "")]), None, "{var}");
            assert!(stops(&["--model", "opus", flag], &[]).is_some(), "{flag}");
            assert_eq!(
                stops(&["--", flag], &[]),
                None,
                "{flag} after `--` is an operand"
            );
        }
    }

    /// The gate's command blocks where `sh` cannot run the binary it names:
    /// a niobe moved or removed mid-session.
    #[cfg(unix)]
    #[test]
    fn a_gate_whose_binary_is_gone_blocks() {
        let command = gate(Path::new("/nonexistent/it's/niobe"))["hooks"][0]["command"]
            .as_str()
            .map(str::to_owned)
            .expect("a command");
        let status = std::process::Command::new("sh")
            .args(["-c", &command])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("sh runs");

        assert_eq!(status.code(), Some(2), "{command}");
    }

    #[test]
    fn settings_niobes_hooks_cannot_be_added_to_are_an_error_naming_them() {
        let scratch = scratch();
        let launch = launch();
        let bad = scratch.path().join("bad.json");
        std::fs::write(&bad, r#"{"hooks":{"ConfigChange":{}}}"#).expect("written");

        let error = copied(&launch, Own::File(bad), None).expect_err("refused");

        assert!(error.contains("bad.json"), "{error}");
        assert!(
            error.contains("`hooks.ConfigChange` is not a list"),
            "{error}"
        );
        let missing = scratch.path().join("missing.json");
        let error = copied(&launch, Own::File(missing), None).expect_err("refused");
        assert!(error.contains("missing.json"), "{error}");
        let inline = Own::Inline("{oops}".to_owned());
        let error = copied(&launch, inline, None).expect_err("refused");
        assert!(error.contains("--settings the profile gives"), "{error}");
    }

    /// The copy holds whatever the profile's settings do: the operator alone
    /// reads it, each session has its own, and it goes with the last holder.
    #[test]
    fn the_settings_copies_are_the_sessions_own_and_go_with_it() {
        let scratch = scratch();
        let copies = Copies::prepare(scratch.path()).expect("the directory is made");
        let other = Copies::prepare(scratch.path()).expect("the directory is made");
        assert_ne!(copies.dir(), other.dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(copies.dir())
                .expect("there")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        let launch = Launch {
            exe: PathBuf::from("/bin/niobe"),
            copies: copies.clone(),
        };
        let path = copied(&launch, Own::Nothing, None).expect("written");
        let dir = copies.dir().to_path_buf();

        drop(copies);
        assert!(Path::new(&path).exists(), "the session still holds it");
        drop(launch);
        assert!(!dir.exists(), "nothing of it outlives the session");
    }

    /// On a temporary directory other users share, a name taken before the
    /// session is not used, nor guessed: another is made.
    #[test]
    fn a_settings_directory_whose_name_someone_took_is_passed_over() {
        let scratch = scratch();
        let first = Copies::prepare(scratch.path()).expect("the directory is made");
        let second = Copies::prepare(scratch.path()).expect("another is made");
        let name = |copies: &Copies| {
            copies
                .dir()
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let prefix = format!("niobe-settings-{}-", std::process::id());
        assert!(name(&first).starts_with(&prefix), "{}", name(&first));
        assert_ne!(name(&first), name(&second));
        assert_eq!(name(&first).len(), prefix.len() + 16, "{}", name(&first));

        let taken = first.dir().to_path_buf();
        drop(first);
        std::fs::create_dir(&taken).expect("someone takes the name");
        let made = Copies::prepare(scratch.path()).expect("a name nobody took is made");
        assert_ne!(made.dir(), taken.as_path());
    }

    #[test]
    fn each_profile_has_a_copy_of_its_own_whatever_it_is_called() {
        assert_eq!(settings_name("work-eu"), "claude-settings-work-eu.json");
        assert_eq!(settings_name("../x"), "claude-settings-_2e_2e_2fx.json");
        assert_ne!(settings_name("a_2f"), settings_name("a/"));
    }

    #[test]
    fn writing_a_copy_twice_leaves_one_copy_as_the_second_wrote_it() {
        let launch = launch();
        let first = copied(&launch, Own::Nothing, None).expect("written");
        let own = Own::Inline(r#"{"model":"opus"}"#.to_owned());
        let second = copied(&launch, own, None).expect("written again");

        assert_eq!(first, second);
        assert_eq!(read(&second)["model"], "opus");
        let entries = std::fs::read_dir(launch.copies.dir())
            .expect("listed")
            .count();
        assert_eq!(entries, 1, "no staged file is left beside it");
    }
}
