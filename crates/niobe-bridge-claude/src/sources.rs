// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Which of its settings files the `claude` CLI loads, as its
//! `--setting-sources` flag says.
//!
//! Read once here and handed both to the command line a session starts the
//! CLI with and to the lookup of the memory files that CLI gives its agent,
//! so the two cannot disagree about what the agent was given.

/// The CLI's flag for which of its settings files it loads.
pub(crate) const FLAG: &str = "--setting-sources";

/// The names the flag's value is made of, in the order the CLI lists them.
const NAMES: [&str; 3] = ["user", "project", "local"];

/// Which of the CLI's three settings sources it loads, each with what it
/// brings beside its settings — Claude Code 2.1.333 loads the memory files
/// of a source only where it loads the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingSources {
    /// The user's own: `settings.json` in the CLI's configuration directory,
    /// with the user's `CLAUDE.md` and rules beside it.
    pub user: bool,
    /// The repository's committed `.claude/settings.json`, with every
    /// `CLAUDE.md`, `.claude/CLAUDE.md` and `.claude/rules` from the root down
    /// to where the session runs.
    pub project: bool,
    /// The repository's `.claude/settings.local.json`, with each
    /// `CLAUDE.local.md` from the root down.
    pub local: bool,
}

impl SettingSources {
    /// All three, which is what the CLI loads where no flag names any.
    pub const ALL: Self = Self {
        user: true,
        project: true,
        local: true,
    };

    /// None of them, which a flag the CLI refuses is read as.
    const NONE: Self = Self {
        user: false,
        project: false,
        local: false,
    };

    /// What the CLI loads started with `args` — a profile's own arguments —
    /// with the repository's two left out unless `project_settings`.
    ///
    /// The CLI takes the last `--setting-sources`, given as `--flag value` or
    /// `--flag=value`, before any `--`, and reads its value as names split on
    /// commas with the space about each trimmed. A name it does not know, on
    /// which it refuses to start, is read here as loading nothing, so that a
    /// CLI started with [`SettingSources::flag`] in its place never loads
    /// more than the profile's own flag could have had it load.
    pub fn of(args: &[String], project_settings: bool) -> Self {
        let named = last_value(args).map_or(Self::ALL, Self::named);
        Self {
            project: named.project && project_settings,
            local: named.local && project_settings,
            ..named
        }
    }

    /// The flag that starts the CLI loading these and no others, in the
    /// one-word spelling the CLI hands the copies of itself it starts. None
    /// is `--setting-sources=`, which Claude Code 2.1.333 reads as loading
    /// no settings file at all.
    pub fn flag(self) -> String {
        let named: Vec<&str> = NAMES
            .into_iter()
            .zip([self.user, self.project, self.local])
            .filter_map(|(name, on)| on.then_some(name))
            .collect();
        format!("{FLAG}={}", named.join(","))
    }

    /// What `value`, the flag's, names: nothing where it is empty, as the
    /// CLI reads it, and nothing where it holds a name the CLI refuses — an
    /// empty one between two commas among them.
    fn named(value: &str) -> Self {
        let names: Vec<&str> = value.split(',').map(str::trim).collect();
        if !names.iter().all(|name| NAMES.contains(name)) {
            return Self::NONE;
        }
        let has = |source: &str| names.contains(&source);
        Self {
            user: has("user"),
            project: has("project"),
            local: has("local"),
        }
    }
}

/// The value of the last `--setting-sources` in `args` before any `--`; the
/// empty string for one that ends them with no value, on which the CLI
/// refuses to start.
fn last_value(args: &[String]) -> Option<&str> {
    let mut value = None;
    let mut at = args.iter();
    while let Some(arg) = at.next() {
        if arg == "--" {
            break;
        }
        if arg == FLAG {
            value = Some(at.next().map_or("", String::as_str));
        } else if let Some(given) = arg
            .strip_prefix(FLAG)
            .and_then(|rest| rest.strip_prefix('='))
        {
            value = Some(given);
        }
    }
    value
}
