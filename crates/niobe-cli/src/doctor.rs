// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! `niobe doctor`: what a first session needs, one row each, and the fix for
//! what is missing.
//!
//! The rows are a function of [`Facts`], which are gathered once and apart, so
//! that what each row says is tested without a machine that has, or lacks, a
//! CLI. Login state is asked of the CLIs' own status commands and never read
//! from the files they keep it in.
//!
//! The report is meant to be pasted into an issue: no path under the home
//! directory is shown beyond `~`, and no value of a profile's environment, a
//! token or an account name is read, so none can be printed.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use niobe_core::session::SessionState;
use niobe_ledger::{Date, PriceTable};
use serde_json::{Value, json};

use crate::reaping::{end_and_reap, has_ended, own_group};

/// How long a CLI's version or status command is given. A status command
/// that has not answered by then is reported as not answering, rather than
/// held on to.
///
/// Long enough that only a hang reaches it: endpoint security can hold a
/// program's first start for seconds on a loaded Mac, and a program just
/// installed — `niobe`, `logos`, a CLI updated in place — is on its first
/// start when the doctor asks it, and answers once let go. Ctrl+C ends a
/// probe at once whatever is left of it.
const PROBE_DEADLINE: Duration = Duration::from_secs(20);

/// Where to read how to install the `claude` CLI.
const CLAUDE_INSTALL: &str = "https://docs.claude.com/en/docs/claude-code/setup";

/// Where Logos is installed from.
const LOGOS_INSTALL: &str = "https://github.com/niobe-dev/logos";

/// The line that installs niobe, and logos of the same version beside it.
const NIOBE_INSTALL_LINE: &str =
    "curl -fsSL https://github.com/niobe-dev/niobe/releases/latest/download/install.sh | sh";

/// How a row stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Nothing to do.
    Ok,
    /// Works, and something the operator should know.
    Warn,
    /// A session cannot run until it is fixed.
    Fail,
}

impl Status {
    fn word(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

/// One line of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// What was checked.
    pub name: &'static str,
    /// How it stands.
    pub status: Status,
    /// What was found.
    pub detail: String,
    /// What to do about it, for a row that is not [`Status::Ok`].
    pub fix: Option<String>,
}

impl Row {
    fn ok(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Ok,
            detail: detail.into(),
            fix: None,
        }
    }

    fn problem(
        name: &'static str,
        status: Status,
        detail: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            name,
            status,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }
}

/// Whether a CLI says it is signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Login {
    /// Signed in, by the way the CLI's own status names.
    SignedIn(String),
    /// The CLI says it is not.
    SignedOut,
    /// The status command could not be run or read, and why.
    Unknown(String),
}

/// A CLI found on `PATH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    /// The file `PATH` found.
    pub path: PathBuf,
    /// What `--version` printed first, where it ran.
    pub version: Result<String, String>,
    /// Whether the release is one the recordings cover, for the CLI that has
    /// recordings.
    pub recorded: Option<bool>,
    /// Whether it is signed in.
    pub login: Login,
}

/// A program found on `PATH` that a session starts beside the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    /// The file `PATH` found.
    pub path: PathBuf,
    /// What `--version` printed first, where it ran.
    pub version: Result<String, String>,
}

/// A config file looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFile {
    /// Where it is, or would be.
    pub path: PathBuf,
    /// Whether it exists.
    pub exists: bool,
}

/// Everything the report is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// This binary's version.
    pub niobe: &'static str,
    /// The `claude` CLI, where `PATH` has one.
    pub claude: Option<Tool>,
    /// The `codex` CLI, where `PATH` has one.
    pub codex: Option<Tool>,
    /// Logos' `logos`, where `PATH` has one.
    pub logos: Option<Program>,
    /// Whether the config has the agent handed recorded decisions, which
    /// without `logos` does nothing.
    pub hand_decisions: bool,
    /// The config files looked in, the user's first.
    pub config: Vec<ConfigFile>,
    /// Whether the config files load together. Where they do not, the rest
    /// of the report is still gathered, since a broken config is one of the
    /// things it is run to find, and [`Facts::shapes`] says which file does
    /// not read.
    pub loads: bool,
    /// The repository's config, where it sets what only a trusted file may
    /// and has not been trusted.
    pub untrusted: Option<PathBuf>,
    /// Whether no config file says which profile runs, so that the implied
    /// `claude` profile does.
    pub implied: bool,
    /// `TERM`.
    pub term: Option<String>,
    /// `COLORTERM`.
    pub colorterm: Option<String>,
    /// Columns and rows of the terminal standard output is, where it is one.
    pub size: Option<(u16, u16)>,
    /// Whether the session is inside tmux.
    pub tmux: bool,
    /// Whether the session is over SSH.
    pub ssh: bool,
    /// The home directory, which no path is shown under: as `HOME` spells
    /// it, and as it resolves where that is another path. A path read back
    /// from the system, as the working directory is, names the home directory
    /// the second way where `HOME` goes through a link.
    pub homes: Vec<PathBuf>,
    /// The operating system and architecture this binary was built for.
    pub target: String,
    /// What each config file sets, by key and never by value.
    pub shapes: Vec<Shape>,
    /// How many errors the newest recorded session reported, where there is
    /// one and it could be read.
    pub newest_session_errors: Option<u64>,
    /// The models the newest recorded session named, and what the price
    /// table knows of each.
    pub models: Models,
    /// What updates this niobe, and what it says the newest release is.
    pub update: Update,
}

/// What updates this niobe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// The updater install.sh left beside it, with the version it says the
    /// newest release is, or why it could not say.
    ByInstaller(Result<String, String>),
    /// Homebrew, with `brew upgrade niobe`.
    ByHomebrew,
    /// Nothing: built from source, or installed some other way.
    Nothing,
}

/// What one config file sets: the keys, never the values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shape {
    /// Where the file is.
    pub path: PathBuf,
    /// What was found there.
    pub state: ShapeState,
}

/// How a config file reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShapeState {
    /// There is no such file.
    Absent,
    /// It is there and does not read as a config. Why is not kept: the
    /// reason quotes the text it stopped at.
    Unreadable,
    /// It is the repository's config and a link to a file outside the
    /// repository, which is not read: a clone chose where it leads, and it
    /// can lead to a file of the operator's, a CLI's credentials among them.
    Outside,
    /// It reads, and sets these.
    Set {
        /// The top-level keys it sets.
        keys: Vec<&'static str>,
        /// The profiles it defines, each with the keys it sets.
        profiles: Vec<ProfileShape>,
    },
}

/// One profile of a config file, by key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileShape {
    /// The name the file gives it.
    pub name: String,
    /// The backend it runs.
    pub backend: String,
    /// Which of `env`, `args`, `models`, `billing`, `settings` and
    /// `auth_refresh` it sets.
    pub keys: Vec<&'static str>,
}

/// The keys `config` sets, and which each profile sets, with no value.
fn shape_of(config: &niobe_config::Config) -> ShapeState {
    let mut keys = Vec::new();
    if config.select(None).ok().flatten().is_some() {
        keys.push("default_profile");
    }
    if !config.allowed().is_empty() {
        keys.push("permissions");
    }
    if config.theme().is_some() {
        keys.push("theme");
    }
    if !config.keys().is_empty() {
        keys.push("keys");
    }
    let profiles = config
        .profiles()
        .iter()
        .map(|(name, profile)| {
            let set = [
                ("env", !profile.env().is_empty()),
                ("args", !profile.args().is_empty()),
                ("models", !profile.models().is_empty()),
                ("billing", profile.billing().is_some()),
                ("settings", profile.settings().is_some()),
                ("auth_refresh", profile.auth_refresh().is_some()),
            ];
            ProfileShape {
                name: name.clone(),
                backend: profile.backend().to_string(),
                keys: set
                    .into_iter()
                    .filter_map(|(key, set)| set.then_some(key))
                    .collect(),
            }
        })
        .collect();
    ShapeState::Set { keys, profiles }
}

/// The report for `facts`, in the order it is read.
pub fn rows(facts: &Facts) -> Vec<Row> {
    let mut rows = vec![Row::ok("niobe", facts.niobe)];
    rows.extend(claude_rows(facts));
    rows.extend(codex_rows(facts));
    rows.push(logos_row(facts));
    rows.extend(config_rows(facts));
    rows.push(models_row(facts));
    rows.push(terminal_row(facts));
    rows.push(update_row(facts));
    rows
}

/// Whether a release newer than this one is out, as the updater beside niobe
/// says. Never a failure: an older niobe still runs a session.
fn update_row(facts: &Facts) -> Row {
    match &facts.update {
        Update::ByInstaller(Ok(newest)) => {
            let newer = crate::update::Version::parse(newest)
                .zip(crate::update::Version::parse(facts.niobe))
                .is_some_and(|(newest, this)| newest > this);
            match newer {
                true => Row::problem(
                    "update",
                    Status::Warn,
                    format!("niobe {newest} is out"),
                    "`niobe update` installs it, and a shell installs it once a day unless updates are off",
                ),
                false => Row::ok("update", format!("{} is the newest release", facts.niobe)),
            }
        }
        Update::ByInstaller(Err(why)) => Row::problem(
            "update",
            Status::Warn,
            format!("the newest release could not be asked for: {why}"),
            "check the connection to github.com, then run `niobe update`",
        ),
        Update::ByHomebrew => Row::ok(
            "update",
            "installed by Homebrew, which updates it with `brew upgrade niobe`",
        ),
        Update::Nothing => Row::ok(
            "update",
            "not installed by install.sh, so nothing beside it updates it",
        ),
    }
}

fn claude_rows(facts: &Facts) -> Vec<Row> {
    let Some(tool) = &facts.claude else {
        return vec![Row::problem(
            "claude",
            Status::Fail,
            "not on PATH",
            format!(
                "install Claude Code ({CLAUDE_INSTALL}), then sign in with `claude auth login`"
            ),
        )];
    };
    let shown = shown_path(&tool.path, &facts.homes);
    let mut rows = Vec::new();
    match &tool.version {
        Ok(version) => {
            rows.push(Row::ok("claude", format!("{shown} {version}")));
            rows.push(match tool.recorded {
                Some(false) => Row::problem(
                    "claude release",
                    Status::Warn,
                    format!("{version} is not a release Niobe's reading was recorded from"),
                    "check the figures against `claude`'s own; anything unrecognised is reported \
                     in the session rather than counted",
                ),
                Some(true) => Row::ok("claude release", format!("{version} was recorded")),
                None => Row::ok("claude release", "not checked"),
            });
        }
        Err(why) => rows.push(Row::problem(
            "claude",
            Status::Fail,
            format!("{shown} did not report a version: {why}"),
            "run `claude --version` in this terminal and fix what it says",
        )),
    }
    rows.push(login_row("claude login", &tool.login, "claude auth login"));
    rows
}

fn codex_rows(facts: &Facts) -> Vec<Row> {
    let Some(tool) = &facts.codex else {
        return vec![Row::ok(
            "codex",
            "not on PATH; only the codex backend needs it",
        )];
    };
    let shown = shown_path(&tool.path, &facts.homes);
    let version = tool.version.clone().unwrap_or_else(|why| why);
    vec![
        Row::ok("codex", format!("{shown} {version}")),
        // A signed-out codex is a warning and not a failure: no backend of
        // Niobe's drives it yet, so no session waits on it.
        match &tool.login {
            Login::SignedOut => Row::problem(
                "codex login",
                Status::Warn,
                "not signed in",
                "sign in with `codex login`",
            ),
            other => login_row("codex login", other, "codex login"),
        },
    ]
}

/// Whether the `logos` a session would start is there and which release it
/// is, a warning where that is not niobe's own: install.sh installs the two at
/// one version. Never a failure: a session runs without Logos, and only the
/// Logos view and the decisions told to it need it.
fn logos_row(facts: &Facts) -> Row {
    let Some(logos) = &facts.logos else {
        if facts.hand_decisions {
            return Row::problem(
                "logos",
                Status::Warn,
                "not on PATH, and hand_decisions is on, so the agent is told of no decision",
                format!("install it from {LOGOS_INSTALL}, or turn hand_decisions off"),
            );
        }
        return Row::ok(
            "logos",
            format!(
                "not on PATH; only the Logos view, its records and hand_decisions need it \
                 ({LOGOS_INSTALL})"
            ),
        );
    };
    let shown = shown_path(&logos.path, &facts.homes);
    match &logos.version {
        // The version line reads `logos 0.1.0`.
        Ok(version) => {
            let release = version.strip_prefix("logos ").unwrap_or(version);
            let niobe = env!("CARGO_PKG_VERSION");
            if release == niobe {
                Row::ok("logos", format!("{shown} {release}"))
            } else {
                Row::problem(
                    "logos",
                    Status::Warn,
                    format!("{shown} {release}, not {niobe} as niobe is"),
                    format!(
                        "install niobe again, which installs logos of its own version: {NIOBE_INSTALL_LINE}"
                    ),
                )
            }
        }
        Err(why) => Row::problem(
            "logos",
            Status::Warn,
            format!("{shown} did not report a version: {why}"),
            "run `logos --version` in this terminal and fix what it says",
        ),
    }
}

fn login_row(name: &'static str, login: &Login, command: &str) -> Row {
    match login {
        Login::SignedIn(how) => Row::ok(name, format!("signed in ({how})")),
        Login::SignedOut => Row::problem(
            name,
            Status::Fail,
            "not signed in",
            format!("sign in with `{command}`"),
        ),
        Login::Unknown(why) => Row::problem(
            name,
            Status::Warn,
            format!("could not tell: {why}"),
            format!("run `{command}` if the first prompt asks you to sign in"),
        ),
    }
}

fn config_rows(facts: &Facts) -> Vec<Row> {
    let mut rows: Vec<Row> = facts
        .config
        .iter()
        .map(|file| {
            let shown = shown_path(&file.path, &facts.homes);
            if state_is(facts, &file.path, &ShapeState::Outside) {
                return Row::problem(
                    "config",
                    Status::Fail,
                    format!(
                        "{shown} links outside the repository; niobe reads a repository's \
                         config only from inside it"
                    ),
                    "put the config itself at that path in place of the link",
                );
            }
            match (
                file.exists,
                state_is(facts, &file.path, &ShapeState::Unreadable),
            ) {
                (_, true) => Row::problem(
                    "config",
                    Status::Fail,
                    format!("{shown} does not read as a config"),
                    UNREADABLE_FIX,
                ),
                (true, false) => Row::ok("config", shown),
                (false, false) => Row::ok("config", format!("{shown} (not there)")),
            }
        })
        .collect();
    if !facts.loads && !rows.iter().any(|row| row.status == Status::Fail) {
        rows.push(Row::problem(
            "config",
            Status::Fail,
            "the config files do not load together",
            UNREADABLE_FIX,
        ));
    }
    if facts.implied {
        rows.push(Row::ok(
            "profile",
            "no config file names a profile, so the implied `claude` profile runs",
        ));
    }
    if let Some(path) = &facts.untrusted {
        rows.push(Row::problem(
            "trust",
            Status::Warn,
            format!(
                "{} sets what only a trusted file may, and is not trusted",
                shown_path(path, &facts.homes)
            ),
            "`niobe trust` shows what it sets, values included, and asks before it puts it in force",
        ));
    }
    rows
}

/// What to do about a config that does not load. Why it does not is left to
/// `niobe profiles` to say: the reason quotes the file's text, which may be a
/// value this report must not hold.
const UNREADABLE_FIX: &str = "`niobe profiles` names the line and key it stops at; fix it there";

/// Whether the config file at `path` was found in `state`.
fn state_is(facts: &Facts, path: &Path, state: &ShapeState) -> bool {
    facts
        .shapes
        .iter()
        .any(|shape| shape.path == path && shape.state == *state)
}

/// A model the newest recorded session named, and what the price table holds
/// of it on the day the report is made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelKnown {
    /// The id as the backend reported it.
    pub id: String,
    /// Whether the table prices it.
    pub priced: bool,
    /// Whether the table gives its context window.
    pub windowed: bool,
}

/// What the report knows of the models the backend runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Models {
    /// No session is recorded here to read them from.
    Unrecorded,
    /// The price table did not read, for the reason given.
    TableUnread(String),
    /// The models the newest session named, sorted, and where the operator's
    /// price file is looked for, if anywhere.
    Named {
        /// What the table holds of each.
        models: Vec<ModelKnown>,
        /// The operator's price file, laid over the bundled table.
        file: Option<PathBuf>,
    },
}

/// The exact models `state` says the backend ran or would run: each that
/// spent a token and each release an offered alias resolves to. An alias
/// with no release named is passed over, since no table lists an alias.
fn named_models(state: &SessionState) -> BTreeSet<String> {
    state
        .totals()
        .models_spent()
        .map(|(model, _)| model.to_owned())
        .chain(
            state
                .models()
                .iter()
                .filter_map(|offered| offered.resolves_to.clone()),
        )
        .filter(|model| !model.is_empty())
        .collect()
}

/// What `table` holds on `today` of each of `models`.
fn known(models: BTreeSet<String>, table: &PriceTable, today: Date) -> Vec<ModelKnown> {
    models
        .into_iter()
        .map(|id| ModelKnown {
            priced: table.price(&id, today).is_some(),
            windowed: table.context_window(&id, today).is_some(),
            id,
        })
        .collect()
}

/// Whether the price table knows each model the newest session named. Never
/// a failure: a session runs on a model the table does not know, its cost
/// unpriced and its window the backend's own.
fn models_row(facts: &Facts) -> Row {
    match &facts.models {
        Models::Unrecorded => Row::ok("models", "no session recorded here names one yet"),
        Models::TableUnread(why) => Row::problem(
            "models",
            Status::Warn,
            format!("the price table did not read: {why}"),
            "fix the price file where that says; `niobe prices` reads it the same way",
        ),
        Models::Named { models, file } => {
            let unknown: Vec<String> = models.iter().filter_map(gap).collect();
            if unknown.is_empty() {
                let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
                return Row::ok(
                    "models",
                    match ids.is_empty() {
                        true => "the newest session named none".to_owned(),
                        false => format!("the price table knows {}", ids.join(", ")),
                    },
                );
            }
            let file = file.as_ref().map_or_else(
                || "a price file".to_owned(),
                |path| shown_path(path, &facts.homes),
            );
            Row::problem(
                "models",
                Status::Warn,
                format!("not in the price table: {}", unknown.join(", ")),
                format!(
                    "a metered cost of it reads unpriced and the context meter waits on the \
                     backend's window; add it to {file} with the provider's published rates, \
                     window and the day they took effect (`niobe prices` lists the table)"
                ),
            )
        }
    }
}

/// What the table lacks of `model`, where it lacks anything.
fn gap(model: &ModelKnown) -> Option<String> {
    let lacks = match (model.priced, model.windowed) {
        (true, true) => return None,
        (false, false) => "no price, no window",
        (false, true) => "no price",
        (true, false) => "no window",
    };
    Some(format!("{} ({lacks})", model.id))
}

fn terminal_row(facts: &Facts) -> Row {
    let term = facts.term.as_deref().unwrap_or("unset");
    let mut parts = vec![format!("TERM={term}")];
    if let Some(colorterm) = &facts.colorterm {
        parts.push(format!("COLORTERM={colorterm}"));
    }
    if let Some((columns, rows)) = facts.size {
        parts.push(format!("{columns}x{rows}"));
    }
    if facts.tmux {
        parts.push("tmux".to_owned());
    }
    if facts.ssh {
        parts.push("ssh".to_owned());
    }
    let detail = parts.join(" · ");
    match term {
        "unset" | "dumb" => Row::problem(
            "terminal",
            Status::Warn,
            detail,
            "the shell needs a terminal that draws with escape sequences; run it from one",
        ),
        _ => Row::ok("terminal", detail),
    }
}

/// `path`, with the home directory it is under, by any of the spellings in
/// `homes`, written as `~`.
fn shown_path(path: &Path, homes: &[PathBuf]) -> String {
    let under = homes
        .iter()
        .filter(|home| !home.as_os_str().is_empty())
        .find_map(|home| path.strip_prefix(home).ok());
    match under {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// The home directory `home` names, as written and, where it goes through a
/// link, as it resolves.
fn homes(home: Option<PathBuf>) -> Vec<PathBuf> {
    let Some(home) = home.filter(|home| !home.as_os_str().is_empty()) else {
        return Vec::new();
    };
    let resolved = std::fs::canonicalize(&home)
        .ok()
        .filter(|resolved| *resolved != home);
    std::iter::once(home).chain(resolved).collect()
}

/// The report as the terminal reads it: a row each, the fix under the row it
/// is for.
pub fn text(rows: &[Row]) -> Vec<String> {
    let width = rows.iter().map(|row| row.name.len()).max().unwrap_or(0);
    let mut lines = Vec::new();
    for row in rows {
        lines.push(format!(
            "{:<4}  {:<width$}  {}",
            row.status.word(),
            row.name,
            row.detail
        ));
        if let Some(fix) = &row.fix {
            lines.push(format!("{:<4}  {:<width$}  fix: {fix}", "", ""));
        }
    }
    lines
}

/// The report as JSON, for an issue: the rows, and the facts a maintainer
/// would otherwise ask for — the target, the shapes of the config files and
/// how the newest session fared.
pub fn json(rows: &[Row], facts: &Facts) -> Value {
    let homes = &facts.homes;
    let shapes: Vec<Value> = facts
        .shapes
        .iter()
        .map(|shape| {
            let path = shown_path(&shape.path, homes);
            match &shape.state {
                ShapeState::Absent => json!({"path": path, "state": "absent"}),
                ShapeState::Unreadable => json!({"path": path, "state": "does not parse"}),
                ShapeState::Outside => json!({"path": path, "state": "outside the repository"}),
                ShapeState::Set { keys, profiles } => json!({
                    "path": path,
                    "state": "set",
                    "keys": keys,
                    "profiles": profiles.iter().map(|profile| json!({
                        "name": profile.name,
                        "backend": profile.backend,
                        "keys": profile.keys,
                    })).collect::<Vec<_>>(),
                }),
            }
        })
        .collect();
    json!({
        "niobe": niobe_core::VERSION,
        "target": facts.target,
        "ok": rows.iter().all(|row| row.status != Status::Fail),
        "config": shapes,
        "newest_session_errors": facts.newest_session_errors,
        "rows": rows.iter().map(|row| json!({
            "name": row.name,
            "status": row.status.word(),
            "detail": row.detail,
            "fix": row.fix,
        })).collect::<Vec<_>>(),
    })
}

/// Whether the report has a row that stops a session.
pub fn failed(rows: &[Row]) -> bool {
    rows.iter().any(|row| row.status == Status::Fail)
}

/// What `command` printed and whether it exited successfully, or why it could
/// not be run. Started with no terminal, in a process group of its own that
/// is ended whole once it has answered, [`PROBE_DEADLINE`] has passed or
/// `stopped` says whoever asked was told to stop, and its output read no
/// later than that deadline.
///
/// Its own group is out of reach of the interrupt a terminal sends its
/// foreground group, which `niobe doctor` is in: so the doctor, asked to
/// stop, ends it here rather than leaving it running.
///
/// Run from the filesystem's root rather than where niobe was started: the
/// `claude` CLI reads the `.claude/settings.json` of the directory it runs
/// in, so asked from an untrusted clone it would report a sign-in the
/// clone's `apiKeyHelper` names as the operator's own. Not the temporary
/// directory, which on Linux is `/tmp`, where any user may make a
/// `.claude/settings.json`; only the system's owner can make one at the root.
fn probe(
    program: &Path,
    args: &[&str],
    stopped: &dyn Fn() -> bool,
) -> Result<(bool, String), String> {
    probe_within(program, args, stopped, PROBE_DEADLINE)
}

/// [`probe`], given `deadline` rather than [`PROBE_DEADLINE`].
fn probe_within(
    program: &Path,
    args: &[&str],
    stopped: &dyn Fn() -> bool,
    deadline: Duration,
) -> Result<(bool, String), String> {
    if stopped() {
        return Err(STOPPED.to_owned());
    }
    let mut command = crate::program::command(program);
    command
        .args(args)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    own_group(&mut command);
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let until = Instant::now() + deadline;
    let printed = pieces_of(child.stdout.take());
    let ended = ended_by(&mut child, until, stopped);
    // Ended or not, nothing it started outlives the probe: something left in
    // the background holding its output would hold the read up until it
    // ended, which a server or a `sleep` never does.
    let reaped = end_and_reap(&mut child);
    if !ended.map_err(|error| error.to_string())? {
        return Err(match stopped() {
            true => STOPPED,
            false => "it did not answer in time",
        }
        .to_owned());
    }
    let status = reaped.map_err(|error| error.to_string())?;
    let out = String::from_utf8(read_by(&printed, until)).unwrap_or_default();
    Ok((status.success(), out))
}

/// The most of a probed program's output that is read: a status line is
/// short, and anything past a mebibyte is not one.
const PRINTED_BYTES: u64 = 1 << 20;

/// Said of a probe not made, or given up on, because whoever asked for it
/// was told to stop.
const STOPPED: &str = "the doctor was asked to stop";

/// Whether `child` has ended by `until`, or before `stopped` says to stop
/// waiting, looked at without reaping it.
fn ended_by(
    child: &mut Child,
    until: Instant,
    stopped: &dyn Fn() -> bool,
) -> std::io::Result<bool> {
    loop {
        if has_ended(child)? {
            return Ok(true);
        }
        if Instant::now() >= until || stopped() {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What `stdout` carries, up to [`PRINTED_BYTES`], read on a thread of its
/// own and sent a piece at a time as it is read, so that whoever waits on it
/// can stop waiting at a deadline with what came by then. Nothing is sent
/// where no thread could be started.
fn pieces_of(stdout: Option<ChildStdout>) -> Receiver<Vec<u8>> {
    let (send, pieces) = channel();
    if let Some(stdout) = stdout {
        let _ = std::thread::Builder::new()
            .name("probe".to_owned())
            .spawn(move || send_pieces(stdout.take(PRINTED_BYTES), &send));
    }
    pieces
}

/// Reads `output` to its end, sending each piece read to `send` until nobody
/// is left to take them.
fn send_pieces(mut output: impl Read, send: &Sender<Vec<u8>>) {
    let mut piece = [0_u8; 8192];
    loop {
        match output.read(&mut piece) {
            Ok(0) => return,
            Ok(read) => {
                if send.send(piece[..read].to_vec()).is_err() {
                    return;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// The pieces `pieces` brings until its sender is gone or `until` comes,
/// whichever is first, and never less than [`SETTLE`] from now: what left the
/// program's group can hold its output open after everything in the group is
/// ended, and a program that ended right at the deadline printed its answer
/// into a pipe the reading thread may not have read yet.
fn read_by(pieces: &Receiver<Vec<u8>>, until: Instant) -> Vec<u8> {
    let until = Instant::now()
        .checked_add(SETTLE)
        .map_or(until, |settled| until.max(settled));
    let mut read = Vec::new();
    while let Ok(piece) = pieces.recv_timeout(until.saturating_duration_since(Instant::now())) {
        read.extend(piece);
    }
    read
}

/// How long a probe's output is still read for once it is asked for: what is
/// in the pipe already is read in a moment, and a group ended whole leaves
/// nothing holding the pipe open, so only output held from outside the group
/// waits this long.
const SETTLE: Duration = Duration::from_millis(250);

/// The first file named `name` in a directory `path` names by an absolute
/// path, found as a session finds the CLI it starts
/// ([`niobe_bridge_claude::found_on_path`]): niobe is mostly started in a
/// repository, where an empty or relative entry would find a program the
/// clone commits, which the probe would run.
fn find_on_path(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    niobe_bridge_claude::found_on_path(Path::new(name), path?)
}

fn version_of(path: &Path, stopped: &dyn Fn() -> bool) -> Result<String, String> {
    match probe(path, &["--version"], stopped)? {
        (true, out) => out
            .lines()
            .next()
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .ok_or_else(|| "it printed nothing".to_owned()),
        (false, _) => Err("it exited with an error".to_owned()),
    }
}

/// The `claude` CLI's own account of how it is signed in, from
/// `claude auth status`, which names a method and a provider and nothing a
/// person is called by.
fn claude_login(path: &Path, stopped: &dyn Fn() -> bool) -> Login {
    match probe(path, &["auth", "status", "--json"], stopped) {
        Err(why) => Login::Unknown(why),
        Ok((_, out)) => match serde_json::from_str::<Value>(&out) {
            Err(_) => Login::Unknown("its status was not JSON".to_owned()),
            Ok(status) => match status.get("loggedIn").and_then(Value::as_bool) {
                Some(true) => {
                    let named = |key: &str| {
                        status
                            .get(key)
                            .and_then(Value::as_str)
                            .filter(|value| !value.is_empty())
                    };
                    let how: Vec<&str> = [named("authMethod"), named("apiProvider")]
                        .into_iter()
                        .flatten()
                        .collect();
                    Login::SignedIn(match how.is_empty() {
                        true => "as the CLI reports".to_owned(),
                        false => how.join(", "),
                    })
                }
                Some(false) => Login::SignedOut,
                None => Login::Unknown("its status did not say".to_owned()),
            },
        },
    }
}

/// `codex login status`, which exits successfully only where signed in.
fn codex_login(path: &Path, stopped: &dyn Fn() -> bool) -> Login {
    match probe(path, &["login", "status"], stopped) {
        Err(why) => Login::Unknown(why),
        Ok((true, _)) => Login::SignedIn("as the CLI reports".to_owned()),
        Ok((false, _)) => Login::SignedOut,
    }
}

/// What this machine and this repository say, gathered once. `config` is the
/// config as it loaded, or `None` where it did not, which is reported as a row
/// that fails rather than in place of the report. Once `stopped` says the
/// gathering was asked to stop, a CLI being asked is ended and none is asked
/// after it.
pub fn gather(
    config: Option<&crate::config::Loaded>,
    root: &Path,
    recorded: impl Fn(&str) -> bool,
    stopped: &dyn Fn() -> bool,
) -> Facts {
    let newest = newest_session(root);
    let today = Date::of(std::time::SystemTime::now());
    let searched = match config {
        Some(loaded) => loaded.searched.clone(),
        None => crate::config::searched(root),
    };
    let path_var = std::env::var_os("PATH");
    let claude = find_on_path("claude", path_var.as_deref()).map(|path| {
        let version = version_of(&path, stopped);
        // The version line reads `2.1.296 (Claude Code)`.
        let recorded = version
            .as_ref()
            .ok()
            .and_then(|line| line.split_whitespace().next())
            .map(&recorded);
        let login = claude_login(&path, stopped);
        Tool {
            path,
            version,
            recorded,
            login,
        }
    });
    let codex = find_on_path("codex", path_var.as_deref()).map(|path| Tool {
        version: version_of(&path, stopped),
        recorded: None,
        login: codex_login(&path, stopped),
        path,
    });
    let logos = find_on_path("logos", path_var.as_deref()).map(|path| Program {
        version: version_of(&path, stopped),
        path,
    });
    Facts {
        niobe: niobe_core::VERSION,
        claude,
        codex,
        logos,
        hand_decisions: config.is_some_and(|loaded| loaded.config.hand_decisions()),
        config: searched
            .iter()
            .map(|path| ConfigFile {
                path: path.clone(),
                exists: path.exists(),
            })
            .collect(),
        loads: config.is_some(),
        untrusted: config.and_then(|loaded| {
            loaded
                .untrusted
                .as_ref()
                .map(crate::config::Untrusted::shown)
        }),
        implied: config.is_some_and(|loaded| loaded.implied),
        term: std::env::var("TERM").ok().filter(|term| !term.is_empty()),
        colorterm: std::env::var("COLORTERM")
            .ok()
            .filter(|term| !term.is_empty()),
        size: terminal_size(),
        tmux: std::env::var_os("TMUX").is_some(),
        ssh: std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some(),
        homes: homes(std::env::var_os("HOME").map(PathBuf::from)),
        target: format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS),
        shapes: searched
            .iter()
            .map(|path| Shape {
                path: path.clone(),
                state: shape_at(path, root),
            })
            .collect(),
        newest_session_errors: newest.as_ref().map(SessionState::errors),
        models: models_of(newest.as_ref(), crate::prices::load(), today),
        update: update_of(stopped),
    }
}

/// What updates this niobe, the updater beside it asked which release is the
/// newest.
fn update_of(stopped: &dyn Fn() -> bool) -> Update {
    let Some(binary) = crate::update::this_binary() else {
        return Update::Nothing;
    };
    match crate::update::installed(&binary) {
        crate::update::Installed::ByHomebrew => Update::ByHomebrew,
        crate::update::Installed::Otherwise => Update::Nothing,
        crate::update::Installed::ByInstaller(updater) => Update::ByInstaller(
            match probe_within(&updater, &["latest"], stopped, UPDATE_DEADLINE) {
                Ok((true, out)) => crate::update::Version::parse(out.trim_end())
                    .map(|newest| newest.to_string())
                    .ok_or_else(|| format!("{} named no version", crate::update::UPDATER)),
                Ok((false, _)) => Err(format!("{} exited with an error", crate::update::UPDATER)),
                Err(why) => Err(why),
            },
        ),
    }
}

/// How long the updater may take to say which release is the newest.
const UPDATE_DEADLINE: Duration = Duration::from_secs(30);

/// How the config file at `path` reads, for the repository rooted at `root`.
///
/// The repository's own file is read only where it stays inside the
/// repository, as a session reads it: a link a clone planted there would
/// otherwise choose which of the operator's files this reads.
fn shape_at(path: &Path, root: &Path) -> ShapeState {
    if path == crate::repo::config_path(root) && crate::repo::inside(root, path).is_err() {
        return ShapeState::Outside;
    }
    match niobe_config::Config::read(path) {
        Ok(None) => ShapeState::Absent,
        Ok(Some(config)) => shape_of(&config),
        Err(_) => ShapeState::Unreadable,
    }
}

/// The newest session recorded in the repository at `root`, folded, where
/// there is a store and a session in it.
fn newest_session(root: &Path) -> Option<SessionState> {
    let store = crate::repo::read_existing_store(root).ok().flatten()?;
    let newest = store.sessions().ok()?.into_iter().next()?;
    let events = store.events(newest.id).ok()?;
    Some(SessionState::replay(
        events.iter().map(|stored| &stored.event),
    ))
}

/// What the price table `loaded` knows on `today` of the models `newest`
/// named.
fn models_of(
    newest: Option<&SessionState>,
    loaded: Result<crate::prices::Loaded, String>,
    today: Date,
) -> Models {
    let Some(state) = newest else {
        return Models::Unrecorded;
    };
    match loaded {
        Ok(loaded) => Models::Named {
            models: known(named_models(state), &loaded.table, today),
            file: loaded.user_file,
        },
        Err(why) => Models::TableUnread(why),
    }
}

/// The report as a block to paste into an issue, gathered now for the
/// repository at `root`: the same JSON `niobe doctor --json` prints. Once
/// `stopped` says the session is ending, a CLI being asked is ended, its
/// group with it, and none is asked after it.
pub fn block(root: &Path, recorded: impl Fn(&str) -> bool, stopped: &dyn Fn() -> bool) -> String {
    let loaded = crate::config::load(root).ok();
    let facts = gather(loaded.as_ref(), root, recorded, stopped);
    let rows = rows(&facts);
    serde_json::to_string_pretty(&json(&rows, &facts)).unwrap_or_else(|_| "{}".to_owned())
}

/// The columns and rows of the terminal standard output is, where it is one.
pub(crate) fn terminal_size() -> Option<(u16, u16)> {
    let size = rustix::termios::tcgetwinsize(std::io::stdout()).ok()?;
    (size.ws_col > 0 && size.ws_row > 0).then_some((size.ws_col, size.ws_row))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(version: &str, login: Login) -> Tool {
        Tool {
            path: PathBuf::from("/home/me/.local/bin/claude"),
            version: Ok(version.to_owned()),
            recorded: Some(true),
            login,
        }
    }

    fn facts() -> Facts {
        Facts {
            niobe: "0.16.0",
            claude: Some(tool(
                "2.1.296 (Claude Code)",
                Login::SignedIn("third_party, bedrock".to_owned()),
            )),
            codex: None,
            logos: None,
            hand_decisions: false,
            config: vec![
                ConfigFile {
                    path: PathBuf::from("/home/me/.config/niobe/config.toml"),
                    exists: true,
                },
                ConfigFile {
                    path: PathBuf::from("/home/me/repo/.niobe/config.toml"),
                    exists: false,
                },
            ],
            loads: true,
            untrusted: None,
            implied: false,
            term: Some("xterm-256color".to_owned()),
            colorterm: Some("truecolor".to_owned()),
            size: Some((120, 40)),
            tmux: false,
            ssh: false,
            homes: vec![PathBuf::from("/home/me")],
            target: "aarch64-macos".to_owned(),
            shapes: Vec::new(),
            newest_session_errors: None,
            models: Models::Unrecorded,
            update: Update::Nothing,
        }
    }

    fn named<'a>(rows: &'a [Row], name: &str) -> &'a Row {
        rows.iter()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("no row named {name}: {rows:?}"))
    }

    #[test]
    fn a_machine_with_everything_has_no_row_that_is_not_ok() {
        let rows = rows(&facts());

        assert!(rows.iter().all(|row| row.status == Status::Ok), "{rows:?}");
        assert!(!failed(&rows));
    }

    #[test]
    fn a_machine_with_no_claude_is_told_to_install_it_and_sign_in() {
        let rows = rows(&Facts {
            claude: None,
            ..facts()
        });

        let claude = named(&rows, "claude");
        assert_eq!(claude.status, Status::Fail);
        assert_eq!(claude.detail, "not on PATH");
        let fix = claude.fix.as_deref().expect("a failure has a fix");
        assert!(fix.contains(CLAUDE_INSTALL), "{fix}");
        assert!(fix.contains("claude auth login"), "{fix}");
        assert!(failed(&rows));
    }

    #[test]
    fn a_claude_that_is_not_signed_in_names_the_command_that_signs_it_in() {
        let rows = rows(&Facts {
            claude: Some(tool("2.1.296 (Claude Code)", Login::SignedOut)),
            ..facts()
        });

        let login = named(&rows, "claude login");
        assert_eq!(login.status, Status::Fail);
        assert!(
            login
                .fix
                .as_deref()
                .is_some_and(|fix| fix.contains("`claude auth login`")),
            "{login:?}"
        );
    }

    #[test]
    fn a_release_nobody_recorded_is_a_warning_and_not_a_failure() {
        let mut unrecorded = tool("9.9.9 (Claude Code)", Login::SignedOut);
        unrecorded.login = Login::SignedIn("claude.ai".to_owned());
        unrecorded.recorded = Some(false);
        let rows = rows(&Facts {
            claude: Some(unrecorded),
            ..facts()
        });

        assert_eq!(named(&rows, "claude release").status, Status::Warn);
        assert!(!failed(&rows));
    }

    #[test]
    fn a_status_that_could_not_be_read_is_a_warning_because_the_cli_may_still_work() {
        let rows = rows(&Facts {
            claude: Some(tool(
                "2.1.296 (Claude Code)",
                Login::Unknown("it did not answer in time".to_owned()),
            )),
            ..facts()
        });

        assert_eq!(named(&rows, "claude login").status, Status::Warn);
        assert!(!failed(&rows));
    }

    #[test]
    fn an_absent_codex_is_fine_and_a_signed_out_one_is_a_warning() {
        let absent = rows(&facts());
        assert_eq!(named(&absent, "codex").status, Status::Ok);

        let signed_out = rows(&Facts {
            codex: Some(Tool {
                path: PathBuf::from("/usr/local/bin/codex"),
                version: Ok("codex-cli 0.146.0".to_owned()),
                recorded: None,
                login: Login::SignedOut,
            }),
            ..facts()
        });
        assert_eq!(named(&signed_out, "codex login").status, Status::Warn);
        assert!(!failed(&signed_out));
    }

    #[test]
    fn a_newer_release_is_a_warning_that_names_what_installs_it() {
        let rows = rows(&Facts {
            update: Update::ByInstaller(Ok("0.17.0".to_owned())),
            ..facts()
        });

        let update = named(&rows, "update");
        assert_eq!(update.status, Status::Warn);
        assert_eq!(update.detail, "niobe 0.17.0 is out");
        assert!(
            update
                .fix
                .as_deref()
                .is_some_and(|fix| fix.contains("niobe update")),
            "{update:?}"
        );
        assert!(!failed(&rows));
    }

    #[test]
    fn this_release_being_the_newest_is_fine() {
        for newest in ["0.16.0", "0.15.9"] {
            let rows = rows(&Facts {
                update: Update::ByInstaller(Ok(newest.to_owned())),
                ..facts()
            });

            let update = named(&rows, "update");
            assert_eq!(update.status, Status::Ok, "{newest}");
            assert_eq!(update.detail, "0.16.0 is the newest release");
        }
    }

    #[test]
    fn a_newest_release_that_could_not_be_asked_for_is_a_warning_saying_why() {
        let rows = rows(&Facts {
            update: Update::ByInstaller(Err("it did not answer in time".to_owned())),
            ..facts()
        });

        let update = named(&rows, "update");
        assert_eq!(update.status, Status::Warn);
        assert!(
            update.detail.contains("it did not answer in time"),
            "{update:?}"
        );
    }

    #[test]
    fn a_niobe_nothing_beside_updates_says_what_does() {
        let brewed = rows(&Facts {
            update: Update::ByHomebrew,
            ..facts()
        });
        let built = rows(&facts());

        assert_eq!(named(&brewed, "update").status, Status::Ok);
        assert!(
            named(&brewed, "update")
                .detail
                .contains("brew upgrade niobe")
        );
        assert_eq!(named(&built, "update").status, Status::Ok);
        assert!(
            named(&built, "update")
                .detail
                .contains("not installed by install.sh")
        );
    }

    #[test]
    fn an_absent_logos_is_fine_and_says_what_needs_it_and_where_it_comes_from() {
        let rows = rows(&facts());

        let logos = named(&rows, "logos");
        assert_eq!(logos.status, Status::Ok);
        assert!(logos.detail.starts_with("not on PATH"), "{logos:?}");
        assert!(logos.detail.contains(LOGOS_INSTALL), "{logos:?}");
    }

    #[test]
    fn an_absent_logos_is_a_warning_where_the_config_hands_over_decisions() {
        let rows = rows(&Facts {
            hand_decisions: true,
            ..facts()
        });

        let logos = named(&rows, "logos");
        assert_eq!(logos.status, Status::Warn);
        assert!(logos.detail.contains("hand_decisions is on"), "{logos:?}");
    }

    #[test]
    fn an_installed_logos_is_named_by_its_path_under_home_and_its_release() {
        let niobe = env!("CARGO_PKG_VERSION");
        let rows = rows(&Facts {
            logos: Some(Program {
                path: PathBuf::from("/home/me/.local/bin/logos"),
                version: Ok(format!("logos {niobe}")),
            }),
            ..facts()
        });

        let logos = named(&rows, "logos");
        assert_eq!(logos.status, Status::Ok);
        assert_eq!(logos.detail, format!("~/.local/bin/logos {niobe}"));
    }

    #[test]
    fn a_logos_of_another_release_than_niobe_is_a_warning_and_not_a_failure() {
        let rows = rows(&Facts {
            logos: Some(Program {
                path: PathBuf::from("/home/me/.local/bin/logos"),
                version: Ok("logos 0.0.1".to_owned()),
            }),
            ..facts()
        });

        let logos = named(&rows, "logos");
        assert_eq!(logos.status, Status::Warn);
        assert_eq!(
            logos.detail,
            format!(
                "~/.local/bin/logos 0.0.1, not {} as niobe is",
                env!("CARGO_PKG_VERSION")
            )
        );
        assert!(
            logos
                .fix
                .as_deref()
                .is_some_and(|fix| fix.contains("install.sh | sh")),
            "{logos:?}"
        );
        assert!(!failed(&rows));
    }

    #[test]
    fn a_logos_that_reports_no_version_is_a_warning_and_not_a_failure() {
        let rows = rows(&Facts {
            logos: Some(Program {
                path: PathBuf::from("/usr/local/bin/logos"),
                version: Err("it exited with an error".to_owned()),
            }),
            ..facts()
        });

        let logos = named(&rows, "logos");
        assert_eq!(logos.status, Status::Warn);
        assert!(
            logos.detail.contains("it exited with an error"),
            "{logos:?}"
        );
        assert!(
            logos
                .fix
                .as_deref()
                .is_some_and(|fix| fix.contains("logos --version")),
            "{logos:?}"
        );
        assert!(!failed(&rows));
    }

    #[test]
    fn a_repository_config_that_is_not_trusted_says_how_to_read_it() {
        let rows = rows(&Facts {
            untrusted: Some(PathBuf::from("/home/me/repo/.niobe/config.toml")),
            ..facts()
        });

        let trust = named(&rows, "trust");
        assert_eq!(trust.status, Status::Warn);
        assert!(trust.detail.starts_with("~/repo/.niobe/config.toml"));
        assert!(
            trust
                .fix
                .as_deref()
                .is_some_and(|fix| fix.contains("`niobe trust`"))
        );
    }

    #[test]
    fn with_no_config_file_the_report_says_the_implied_profile_runs() {
        let mut none = facts();
        for file in &mut none.config {
            file.exists = false;
        }
        none.implied = true;

        let rows = rows(&none);

        assert!(named(&rows, "profile").detail.contains("implied"));
    }

    #[test]
    fn a_config_file_that_does_not_read_fails_its_row_and_names_where_to_learn_why() {
        let mut broken = facts();
        broken.loads = false;
        broken.shapes = vec![Shape {
            path: PathBuf::from("/home/me/.config/niobe/config.toml"),
            state: ShapeState::Unreadable,
        }];

        let rows = rows(&broken);

        let config: Vec<&Row> = rows.iter().filter(|row| row.name == "config").collect();
        assert_eq!(config.len(), 2, "{rows:?}");
        assert_eq!(config[0].status, Status::Fail);
        assert_eq!(
            config[0].detail,
            "~/.config/niobe/config.toml does not read as a config"
        );
        assert!(
            config[0]
                .fix
                .as_deref()
                .is_some_and(|fix| fix.contains("`niobe profiles`")),
            "{rows:?}"
        );
        assert_eq!(config[1].status, Status::Ok);
        assert!(failed(&rows));
    }

    #[test]
    fn a_config_that_does_not_load_for_another_reason_still_fails_a_row() {
        let rows = rows(&Facts {
            loads: false,
            ..facts()
        });

        let failing: Vec<&Row> = rows
            .iter()
            .filter(|row| row.name == "config" && row.status == Status::Fail)
            .collect();
        assert_eq!(failing.len(), 1, "{rows:?}");
        assert_eq!(failing[0].detail, "the config files do not load together");
    }

    #[test]
    fn a_terminal_that_is_dumb_or_unset_is_a_warning() {
        for term in [None, Some("dumb".to_owned())] {
            let rows = rows(&Facts { term, ..facts() });
            assert_eq!(named(&rows, "terminal").status, Status::Warn);
        }
    }

    #[test]
    fn the_terminal_row_says_tmux_and_ssh_and_the_size() {
        let rows = rows(&Facts {
            tmux: true,
            ssh: true,
            ..facts()
        });

        let detail = &named(&rows, "terminal").detail;
        assert_eq!(
            detail,
            "TERM=xterm-256color · COLORTERM=truecolor · 120x40 · tmux · ssh"
        );
    }

    #[test]
    fn no_path_under_the_home_directory_is_shown_beyond_a_tilde() {
        let rows = rows(&facts());
        let report = format!("{}\n{}", text(&rows).join("\n"), json(&rows, &facts()));

        assert!(!report.contains("/home/me"), "{report}");
        assert!(report.contains("~/.local/bin/claude"), "{report}");
        assert!(report.contains("~/.config/niobe/config.toml"), "{report}");
    }

    #[test]
    fn a_path_under_either_spelling_of_the_home_directory_is_shown_under_a_tilde() {
        let homes = [PathBuf::from("/home/me"), PathBuf::from("/usr/home/me")];
        assert_eq!(
            shown_path(Path::new("/usr/home/me/repo/.niobe/config.toml"), &homes),
            "~/repo/.niobe/config.toml"
        );
        assert_eq!(
            shown_path(Path::new("/home/me/bin/claude"), &homes),
            "~/bin/claude"
        );
        assert_eq!(shown_path(Path::new("/usr/home/me"), &homes), "~");
        assert_eq!(shown_path(Path::new("/opt/claude"), &homes), "/opt/claude");
    }

    #[cfg(unix)]
    #[test]
    fn a_home_directory_through_a_link_is_known_by_where_it_leads_too() {
        let scratch = tempfile::tempdir().expect("a temporary directory can be created");
        let real = std::fs::canonicalize(scratch.path()).expect("the directory resolves");
        let home = real.join("home");
        std::fs::create_dir(&home).expect("a home directory");
        let link = real.join("link");
        std::os::unix::fs::symlink(&home, &link).expect("a link to it");

        assert_eq!(homes(Some(link.clone())), vec![link, home.clone()]);
        assert_eq!(homes(Some(home.clone())), vec![home]);
        assert_eq!(homes(Some(PathBuf::new())), Vec::<PathBuf>::new());
        assert_eq!(homes(None), Vec::<PathBuf>::new());
    }

    #[test]
    fn the_json_carries_each_row_with_its_status_and_fix() {
        let facts = Facts {
            claude: None,
            ..facts()
        };
        let rows = rows(&facts);

        let report = json(&rows, &facts);

        assert_eq!(report["ok"], json!(false));
        assert_eq!(report["niobe"], json!(niobe_core::VERSION));
        let claude = report["rows"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["name"] == "claude"))
            .expect("the claude row is there");
        assert_eq!(claude["status"], json!("fail"));
        assert!(claude["fix"].is_string());
    }

    /// A config that sets a secret in every place a value could leak from:
    /// the report names the keys and holds none of what they were set to.
    #[test]
    fn a_config_is_reported_by_its_keys_and_none_of_its_values() {
        let text = "default_profile = \"work\"\n\
            [profiles.work]\nbackend = \"claude\"\n\
            env = { AWS_SECRET_ACCESS_KEY = \"hunter2-secret-value\" }\n\
            args = [\"--model\", \"secret-model-name\"]\n\
            settings = \"/home/me/private/secret-settings.json\"\n\
            auth_refresh = \"aws sso login --profile secret-profile\"\n";
        let config = niobe_config::Config::parse(text, Path::new("/home/me/config.toml"))
            .expect("the config is valid");
        let facts = Facts {
            shapes: vec![Shape {
                path: PathBuf::from("/home/me/.config/niobe/config.toml"),
                state: shape_of(&config),
            }],
            ..facts()
        };

        let report = json(&rows(&facts), &facts).to_string();

        for value in [
            "hunter2",
            "secret-model-name",
            "secret-settings",
            "secret-profile",
            "aws sso login",
            "AWS_SECRET_ACCESS_KEY",
        ] {
            assert!(!report.contains(value), "{value} leaked: {report}");
        }
        let shape = &json(&rows(&facts), &facts)["config"][0];
        assert_eq!(shape["state"], json!("set"));
        assert_eq!(shape["keys"], json!(["default_profile"]));
        assert_eq!(shape["profiles"][0]["name"], json!("work"));
        assert_eq!(
            shape["profiles"][0]["keys"],
            json!(["env", "args", "settings", "auth_refresh"])
        );
    }

    #[test]
    fn a_file_that_does_not_parse_is_reported_as_that_and_not_quoted() {
        let facts = Facts {
            shapes: vec![Shape {
                path: PathBuf::from("/home/me/repo/.niobe/config.toml"),
                state: ShapeState::Unreadable,
            }],
            ..facts()
        };

        let report = json(&rows(&facts), &facts);

        assert_eq!(report["config"][0]["state"], json!("does not parse"));
        assert_eq!(
            report["config"][0]["path"],
            json!("~/repo/.niobe/config.toml")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_repository_config_is_read_only_where_it_stays_inside_the_repository() {
        let scratch = tempfile::tempdir().expect("a temporary directory can be created");
        let root = scratch.path().join("repo");
        std::fs::create_dir_all(root.join(".niobe")).expect("a .niobe directory");
        let config = crate::repo::config_path(&root);
        let profile = "[profiles.p]\nbackend = \"claude\"\n";

        let outside = scratch.path().join("elsewhere.toml");
        std::fs::write(&outside, profile).expect("the file is written");
        std::os::unix::fs::symlink(&outside, &config).expect("the link is made");
        assert_eq!(shape_at(&config, &root), ShapeState::Outside);

        std::fs::remove_file(&config).expect("the link is removed");
        std::fs::write(root.join("shared.toml"), profile).expect("the file is written");
        std::os::unix::fs::symlink(root.join("shared.toml"), &config).expect("the link is made");
        assert!(
            matches!(shape_at(&config, &root), ShapeState::Set { .. }),
            "a link that stays inside is read as a session reads it"
        );
    }

    #[test]
    fn a_repository_config_that_links_outside_fails_its_row_by_its_shown_path() {
        let repo = PathBuf::from("/home/me/repo/.niobe/config.toml");
        let facts = Facts {
            loads: false,
            shapes: vec![Shape {
                path: repo.clone(),
                state: ShapeState::Outside,
            }],
            ..facts()
        };

        let rows = rows(&facts);
        let row = rows
            .iter()
            .find(|row| row.name == "config" && row.status == Status::Fail)
            .expect("the config row fails");
        assert_eq!(
            row.detail,
            "~/repo/.niobe/config.toml links outside the repository; niobe reads a \
             repository's config only from inside it"
        );
        assert_eq!(
            rows.iter().filter(|row| row.status == Status::Fail).count(),
            1,
            "{rows:?}"
        );
        let report = json(&rows, &facts);
        assert_eq!(
            report["config"][0]["state"],
            json!("outside the repository")
        );
    }

    #[test]
    fn the_target_and_the_newest_sessions_errors_are_in_the_block() {
        let facts = Facts {
            newest_session_errors: Some(3),
            ..facts()
        };

        let report = json(&rows(&facts), &facts);

        assert_eq!(report["target"], json!("aarch64-macos"));
        assert_eq!(report["newest_session_errors"], json!(3));
    }

    #[test]
    fn the_text_puts_each_fix_under_its_row() {
        let lines = text(&rows(&Facts {
            claude: None,
            ..facts()
        }));

        let at = lines
            .iter()
            .position(|line| line.starts_with("fail  claude"))
            .expect("the failed row is listed");
        assert!(
            lines[at + 1].contains("fix: install Claude Code"),
            "{lines:?}"
        );
    }

    #[test]
    fn a_program_that_does_not_exist_is_a_reason_and_not_a_panic() {
        let said = probe(Path::new("/nonexistent/claude"), &["--version"], &|| false);

        assert!(said.is_err(), "{said:?}");
    }

    /// Run where niobe was started, the `claude` CLI would read that
    /// directory's `.claude/settings.json` — a clone's `apiKeyHelper` among it
    /// — and report a sign-in that is the clone's rather than the operator's.
    #[cfg(unix)]
    #[test]
    fn a_cli_is_asked_from_the_root_and_not_from_where_niobe_runs() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let script = dir.path().join("claude");
        std::fs::write(&script, "#!/bin/sh\npwd -P\n").expect("the stand-in is written");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in is made executable");

        let (ok, out) = probe(&script, &["auth", "status", "--json"], &|| false)
            .expect("the stand-in runs and answers");

        let ran_in = PathBuf::from(out.trim());
        assert!(ok);
        assert_eq!(ran_in, PathBuf::from("/"));
    }

    #[test]
    fn a_program_that_never_answers_is_stopped_at_the_deadline() {
        let deadline = Duration::from_secs(1);
        let started = Instant::now();

        let said = probe_within(Path::new("/bin/sleep"), &["60"], &|| false, deadline);

        assert_eq!(said, Err("it did not answer in time".to_owned()));
        assert!(started.elapsed() < deadline + Duration::from_secs(5));
    }

    /// Endpoint security can hold a program's first start for seconds on a
    /// loaded Mac, as it holds a freshly installed `niobe` or `logos`; the
    /// program answers once let go, and reads as answering.
    #[cfg(unix)]
    #[test]
    fn a_program_whose_first_start_is_held_for_seconds_still_answers() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let started_once = dir.path().join("started");
        let script = stand_in(
            dir.path(),
            &format!(
                "[ -e '{0}' ] || {{ : > '{0}'; sleep 7; }}\necho 1.0",
                started_once.display()
            ),
        );

        let said = probe(&script, &["--version"], &|| false);

        assert_eq!(said, Ok((true, "1.0\n".to_owned())));
    }

    /// A program that ended right at the deadline printed its answer before
    /// it ended, into a pipe the reading thread may not have read yet: what
    /// is read in the moment after is the answer, and not nothing.
    #[test]
    fn what_was_printed_by_a_program_that_ended_at_the_deadline_is_still_read() {
        let (send, pieces) = channel();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            let _ = send.send(b"1.0\n".to_vec());
        });

        let read = read_by(&pieces, Instant::now());

        assert_eq!(read, b"1.0\n");
    }

    /// A stand-in CLI in `dir` running `body`.
    #[cfg(unix)]
    fn stand_in(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("claude");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).expect("the stand-in is written");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("the stand-in is made executable");
        script
    }

    /// The number `path` holds once the stand-in has written it.
    #[cfg(unix)]
    fn written_pid(path: &Path) -> rustix::process::Pid {
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(pid) = std::fs::read_to_string(path)
                .ok()
                .and_then(|read| read.trim().parse().ok())
                .and_then(rustix::process::Pid::from_raw)
            {
                return pid;
            }
            assert!(
                Instant::now() < until,
                "the stand-in never wrote its number"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A wrapper that answers and leaves something in the background holding
    /// its output open is read up to its answer, and what it left is ended
    /// with it, rather than waited on: `niobe doctor`, and the diagnostics
    /// of a report, would otherwise hang until it ended.
    #[cfg(unix)]
    #[test]
    fn what_a_cli_leaves_holding_its_output_is_ended_with_it() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let group = dir.path().join("group");
        let script = stand_in(
            dir.path(),
            &format!(
                "(sleep 60 &)\necho $$ > '{0}.new'; mv '{0}.new' '{0}'\necho 1.0",
                group.display()
            ),
        );
        let started = Instant::now();

        let said = probe(&script, &["--version"], &|| false);

        assert_eq!(said, Ok((true, "1.0\n".to_owned())));
        assert!(started.elapsed() < PROBE_DEADLINE + Duration::from_secs(5));
        let group = written_pid(&group);
        let until = Instant::now() + Duration::from_secs(60);
        while rustix::process::test_kill_process_group(group) != Err(rustix::io::Errno::SRCH) {
            assert!(
                Instant::now() < until,
                "what the CLI left outlived the probe"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Something that left the CLI's process group and holds its output open
    /// is not waited on past the deadline: what was printed by then is the
    /// answer.
    #[cfg(unix)]
    #[test]
    fn an_output_held_open_from_outside_the_group_is_read_until_the_deadline() {
        // `perl` is what leaves the group here, which macOS has no `setsid`
        // command for; a machine without it has nothing to run this with.
        let perl = std::process::Command::new("perl")
            .arg("-e1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !perl.is_ok_and(|status| status.success()) {
            return;
        }
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let escaped = dir.path().join("escaped");
        let script = stand_in(
            dir.path(),
            &format!(
                "[ \"$1\" = --version ] || exit 0\n\
                 perl -MPOSIX -e 'POSIX::setsid(); open(my $f, \">\", \"{0}.new\"); \
                 print $f $$; close($f); rename(\"{0}.new\", \"{0}\"); sleep 30' &\n\
                 until [ -e '{0}' ]; do sleep 0.05; done\n\
                 echo 1.0",
                escaped.display()
            ),
        );
        // Endpoint security can hold a script's first start for seconds on a
        // loaded Mac, which would time the machine rather than the probe: the
        // script is started once, answering nothing, before the probe is.
        let first = std::process::Command::new(&script)
            .stdout(Stdio::null())
            .status();
        assert!(first.is_ok_and(|status| status.success()));
        let deadline = Duration::from_secs(5);
        let started = Instant::now();

        let said = probe_within(&script, &["--version"], &|| false, deadline);

        let took = started.elapsed();
        // An answer means the script saw the escaped process's number written;
        // without one, whatever escaped ends with its own `sleep`.
        assert_eq!(said, Ok((true, "1.0\n".to_owned())));
        let _ = rustix::process::kill_process(written_pid(&escaped), rustix::process::Signal::KILL);
        assert!(took < deadline + Duration::from_secs(5), "{took:?}");
    }

    /// An empty executable file at `path`, which the lookup takes for a
    /// program, as it takes only a file that is executable.
    fn executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, "").expect("a file is written");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("the mode can be set");
    }

    #[test]
    fn the_first_file_on_path_wins() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let first = dir.path().join("a");
        let second = dir.path().join("b");
        for d in [&first, &second] {
            std::fs::create_dir(d).expect("a directory is made");
            executable(&d.join("claude"));
        }
        let path = std::env::join_paths([&first, &second]).expect("paths join");

        assert_eq!(
            find_on_path("claude", Some(&path)),
            Some(first.join("claude"))
        );
        assert_eq!(find_on_path("claude", None), None);
    }

    /// The doctor runs the CLI it finds, and niobe is mostly started in a
    /// repository, where an empty or relative entry of `PATH` would find a
    /// `claude` the clone commits: such an entry is passed over, as the
    /// session's own lookup passes it over, and the next absolute one found.
    #[test]
    fn a_cli_only_a_relative_or_empty_path_entry_finds_is_not_run() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        executable(&dir.path().join("claude"));
        let here = std::env::current_dir().expect("the tests run somewhere");
        let up = "../".repeat(here.components().count().saturating_sub(1));
        let relative = PathBuf::from(format!(
            "{up}{}",
            dir.path()
                .strip_prefix("/")
                .expect("a temporary directory is absolute")
                .display()
        ));
        assert!(relative.is_relative());
        assert!(relative.join("claude").is_file(), "the entry finds it");
        let absolute = tempfile::tempdir().expect("a temporary directory can be created");
        executable(&absolute.path().join("claude"));

        assert_eq!(find_on_path("claude", Some(relative.as_os_str())), None);
        let path = std::env::join_paths([relative.as_path(), Path::new(""), absolute.path()])
            .expect("paths join");
        assert_eq!(
            find_on_path("claude", Some(&path)),
            Some(absolute.path().join("claude"))
        );
    }

    fn model(id: &str, priced: bool, windowed: bool) -> ModelKnown {
        ModelKnown {
            id: id.to_owned(),
            priced,
            windowed,
        }
    }

    fn with_models(models: Models) -> Facts {
        Facts { models, ..facts() }
    }

    #[test]
    fn a_model_the_price_table_does_not_know_is_a_warning_that_names_it_and_where_to_add_it() {
        let rows = rows(&with_models(Models::Named {
            models: vec![
                model("claude-opus-5-6", true, true),
                model("claude-opus-9-9", false, false),
                model("claude-sonnet-9-9", true, false),
            ],
            file: Some(PathBuf::from("/home/me/.config/niobe/prices.toml")),
        }));
        let row = named(&rows, "models");
        assert_eq!(row.status, Status::Warn);
        assert_eq!(
            row.detail,
            "not in the price table: claude-opus-9-9 (no price, no window), \
             claude-sonnet-9-9 (no window)"
        );
        let fix = row.fix.as_deref().expect("a warning carries its fix");
        assert!(fix.contains("~/.config/niobe/prices.toml"), "{fix}");
        assert!(!failed(&rows), "a model the table lacks stops no session");
    }

    #[test]
    fn models_the_price_table_knows_are_named_in_an_ok_row() {
        let rows = rows(&with_models(Models::Named {
            models: vec![model("claude-opus-5-6", true, true)],
            file: None,
        }));
        let row = named(&rows, "models");
        assert_eq!(row.status, Status::Ok);
        assert_eq!(row.detail, "the price table knows claude-opus-5-6");
    }

    #[test]
    fn a_price_table_that_does_not_read_is_a_warning_with_its_reason() {
        let rows = rows(&with_models(Models::TableUnread(
            "prices.toml:3: `input` is not a number".to_owned(),
        )));
        let row = named(&rows, "models");
        assert_eq!(row.status, Status::Warn);
        assert!(row.detail.contains("prices.toml:3"), "{}", row.detail);
    }

    #[test]
    fn with_no_session_recorded_the_models_row_says_so_and_is_ok() {
        let row = rows(&with_models(Models::Unrecorded))
            .into_iter()
            .find(|row| row.name == "models")
            .expect("the models row is there");
        assert_eq!(row.status, Status::Ok);
        assert_eq!(row.detail, "no session recorded here names one yet");
    }

    #[test]
    fn the_models_named_are_those_that_spent_and_the_releases_offered_aliases_run_on() {
        let events: Vec<niobe_core::event::Event> = [
            r#"{"type":"models","models":[{"id":"opus","resolves_to":"claude-opus-5-6"},{"id":"default"}]}"#,
            r#"{"type":"usage","input":3,"output":5,"cache_read":0,"cache_write":0,"reasoning":0,"model":"claude-haiku-9-9","cost_usd":null}"#,
        ]
        .iter()
        .map(|line| serde_json::from_str(line).expect("the event parses"))
        .collect();
        let state = SessionState::replay(&events);
        let named: Vec<String> = named_models(&state).into_iter().collect();
        assert_eq!(named, ["claude-haiku-9-9", "claude-opus-5-6"]);
    }

    #[test]
    fn a_model_is_known_by_its_price_and_its_window_on_the_day_asked() {
        let table = PriceTable::parse(
            r#"
[[model]]
ids = ["future-model"]

[[model.price]]
from = 2027-01-01
input = 1
output = 2
cache_read = 0.1
cache_write = 1.25
"#,
            niobe_ledger::Origin::Bundled,
        )
        .expect("the table parses");
        let day = |year, month, day| Date::new(year, month, day).expect("a real date");
        let models: BTreeSet<String> = ["future-model".to_owned(), "other".to_owned()].into();
        assert_eq!(
            known(models.clone(), &table, day(2026, 12, 28)),
            [
                model("future-model", false, false),
                model("other", false, false)
            ]
        );
        assert_eq!(
            known(models, &table, day(2027, 1, 2)),
            [
                model("future-model", true, false),
                model("other", false, false)
            ]
        );
    }
}
