// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A config file's text, walked into a [`Config`].
//!
//! The document is parsed into TOML's spanned tables and walked by hand, not
//! deserialized: every key and value keeps the byte range it came from, so an
//! error can name the dotted key and the line, and the messages are written
//! for someone editing a config rather than for someone debugging a type.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;

use niobe_core::keys::{Bindable, Chord, Keymap, KeymapError};
use niobe_core::permission::{Allowlist, Rule};
use niobe_core::{Backend, Billing};
use toml::Spanned;
use toml::de::{DeString, DeTable, DeValue};

use crate::{Config, ConfigError, DefaultProfile, Notify, Profile, Settings, ThemeName, Titles};

/// What `backend` may be, in the order an error lists them.
const BACKENDS: [Backend; 3] = [Backend::Claude, Backend::Codex, Backend::Native];

/// Parses the config file at `path`.
pub(crate) fn config(text: &str, path: &Path) -> Result<Config, ConfigError> {
    let file = File::new(text, path);
    let root = DeTable::parse(text).map_err(|error| file.syntax(&error))?;
    file.root(root.get_ref())
}

type Entry<'t, 'i> = (&'t Spanned<DeString<'i>>, &'t Spanned<DeValue<'i>>);

/// The file being walked, which every error is reported against.
struct File<'a> {
    text: &'a str,
    path: &'a Path,
    /// Where each line break of `text` is, so that a line is found without
    /// counting the breaks before it again: a config of tens of thousands of
    /// profiles asks for a line for each.
    breaks: Vec<usize>,
}

impl<'a> File<'a> {
    fn new(text: &'a str, path: &'a Path) -> Self {
        let breaks = text.match_indices('\n').map(|(at, _)| at).collect();
        Self { text, path, breaks }
    }
}

impl File<'_> {
    fn root(&self, root: &DeTable<'_>) -> Result<Config, ConfigError> {
        let mut config = Config::default();
        for (key, value) in in_file_order(root) {
            let at = Key::root(key.get_ref());
            match key.get_ref().as_ref() {
                "default_profile" => {
                    config.default_profile = Some(self.default_profile(value, &at)?)
                }
                "theme" => config.theme = Some(self.theme(value, &at)?),
                "titles" => config.titles = Some(self.titles(value, &at)?),
                "terse" => config.terse = Some(self.boolean(value, &at)?),
                "decisions" => config.decisions = Some(self.boolean(value, &at)?),
                "resources" => config.resources = Some(self.boolean(value, &at)?),
                "hand_commands" => config.hand_commands = Some(self.boolean(value, &at)?),
                "hand_edits" => config.hand_edits = Some(self.boolean(value, &at)?),
                "hand_decisions" => config.hand_decisions = Some(self.boolean(value, &at)?),
                "suggestions" => config.suggestions = Some(self.boolean(value, &at)?),
                "trim" => config.trim = Some(self.boolean(value, &at)?),
                // The switch for the desktop's animation, which the shell no
                // longer has. A file written to turn it off still loads.
                "effects" => {}
                // The sheet of what happened while the operator was away,
                // which the shell no longer has. A file that set it still loads.
                "catch_up" => {}
                "permissions" => config.allowed = self.permissions(value, &at)?,
                "keys" => config.keys = self.keys(value, &at)?,
                "notify" => config.notify = self.notify(value, &at)?,
                "changes" => config.pull_requests = self.changes(value, &at)?,
                "claude" => config.scheduled_tasks = self.claude(value, &at)?,
                "update" => config.auto_update = self.update(value, &at)?,
                "profiles" => config.profiles.extend(self.profiles(value, &at)?),
                _ => {
                    return Err(self.invalid(
                        &key.span(),
                        &at,
                        "unknown key; expected `default_profile`, `theme`, `titles`, `terse`, \
                         `decisions`, `resources`, `hand_commands`, `hand_edits`, \
                         `hand_decisions`, `suggestions`, `trim`, `profiles`, `permissions`, \
                         `keys`, `notify`, `changes`, `claude` or `update`",
                    ));
                }
            }
        }
        Ok(config)
    }

    /// The profile a session runs under when none is named, which must be
    /// a name and not an empty one.
    fn default_profile(
        &self,
        value: &Spanned<DeValue<'_>>,
        at: &Key,
    ) -> Result<DefaultProfile, ConfigError> {
        let name = self.non_empty_string(value, at)?;
        Ok(DefaultProfile {
            name: name.to_owned(),
            path: self.path.to_path_buf(),
            line: self.line(&value.span()),
        })
    }

    fn theme(&self, value: &Spanned<DeValue<'_>>, at: &Key) -> Result<ThemeName, ConfigError> {
        Ok(ThemeName {
            name: self.non_empty_string(value, at)?.to_owned(),
            path: self.path.to_path_buf(),
            line: self.line(&value.span()),
        })
    }

    fn titles(&self, value: &Spanned<DeValue<'_>>, at: &Key) -> Result<Titles, ConfigError> {
        let name = self.string(value, at)?;
        [Titles::Model, Titles::FirstPrompt]
            .into_iter()
            .find(|titles| titles.as_str() == name)
            .ok_or_else(|| {
                self.invalid(
                    &value.span(),
                    at,
                    &format!(
                        "`{name}` is not a way to title a session; expected `model` or \
                         `first-prompt`"
                    ),
                )
            })
    }

    /// The keys the F-key bar's actions have been given other than their own.
    ///
    /// A name that is no action, a key that cannot be bound, and two actions
    /// on one key are each reported at the line that made them: a binding
    /// dropped quietly is a key that does nothing when pressed.
    fn keys(&self, value: &Spanned<DeValue<'_>>, at: &Key) -> Result<Keymap, ConfigError> {
        let mut bindings: Vec<(Bindable, Chord)> = Vec::new();
        let mut made_at: Vec<(Bindable, Range<usize>, Key)> = Vec::new();
        for (name, chord) in in_file_order(self.table(value, at)?) {
            let at = at.child(name.get_ref());
            let Some(action) = Bindable::from_name(name.get_ref()) else {
                let names: Vec<&str> = Bindable::ALL.iter().map(|action| action.name()).collect();
                // F4 once picked a model, and F5 once opened every cut diff;
                // a file written then is told where each went rather than
                // only that the name is gone.
                let retired = match name.get_ref().as_ref() {
                    "model" => "; the model list has no key of its own, `/model` opens it",
                    "diff" => {
                        "; Diff has no key of its own, Ctrl+T opens it, and F5 is the Terminal view"
                    }
                    _ => "",
                };
                return Err(self.invalid(
                    &name.span(),
                    &at,
                    &format!("unknown action{retired}; expected {}", names.join(", ")),
                ));
            };
            let text = self.string(chord, &at)?;
            let chord_value =
                Chord::parse(text).map_err(|error| self.invalid(&chord.span(), &at, &error))?;
            bindings.push((action, chord_value));
            // Two actions on one key are checked as each is made, so the
            // error names the second line and not the first of the table.
            // Taking another action's own F-key is not: a later line may
            // move that action off it, as the error for it advises.
            if let Err(error @ KeymapError::Same { .. }) = Keymap::new(bindings.iter().copied()) {
                return Err(self.invalid(&chord.span(), &at, &error.to_string()));
            }
            made_at.push((action, chord.span(), at));
        }
        Keymap::new(bindings).map_err(|error| {
            let action = match &error {
                KeymapError::Same { second, .. } => *second,
                KeymapError::Takes { bound, .. } => *bound,
            };
            match made_at.iter().find(|(made, _, _)| *made == action) {
                Some((_, span, key)) => self.invalid(span, key, &error.to_string()),
                None => self.invalid(&value.span(), at, &error.to_string()),
            }
        })
    }

    fn profiles(
        &self,
        value: &Spanned<DeValue<'_>>,
        at: &Key,
    ) -> Result<Vec<(String, Profile)>, ConfigError> {
        let mut profiles = Vec::new();
        for (name, profile) in in_file_order(self.table(value, at)?) {
            let at = at.child(name.get_ref());
            if name.get_ref().is_empty() {
                return Err(self.invalid(&name.span(), &at, "a profile name cannot be empty"));
            }
            let profile = self.profile(name, profile, &at)?;
            profiles.push((name.get_ref().to_string(), profile));
        }
        Ok(profiles)
    }

    /// The switch for niobe updating itself: whether it does, where the table
    /// says.
    fn update(&self, value: &Spanned<DeValue<'_>>, at: &Key) -> Result<Option<bool>, ConfigError> {
        let mut auto = None;
        for (key, value) in in_file_order(self.table(value, at)?) {
            let at = at.child(key.get_ref());
            match key.get_ref().as_ref() {
                "auto" => auto = Some(self.boolean(value, &at)?),
                _ => {
                    return Err(self.invalid(&key.span(), &at, "unknown key; expected `auto`"));
                }
            }
        }
        Ok(auto)
    }

    /// The switches for what the Changes pane shows: whether it lists the
    /// pull requests, where the table says.
    fn changes(&self, value: &Spanned<DeValue<'_>>, at: &Key) -> Result<Option<bool>, ConfigError> {
        let mut pull_requests = None;
        for (key, value) in in_file_order(self.table(value, at)?) {
            let at = at.child(key.get_ref());
            match key.get_ref().as_ref() {
                "pull_requests" => pull_requests = Some(self.boolean(value, &at)?),
                _ => {
                    return Err(self.invalid(
                        &key.span(),
                        &at,
                        "unknown key; expected `pull_requests`",
                    ));
                }
            }
        }
        Ok(pull_requests)
    }

    /// The switches for what the `claude` CLI may do by itself: whether it
    /// runs its scheduler, where the table says.
    fn claude(&self, value: &Spanned<DeValue<'_>>, at: &Key) -> Result<Option<bool>, ConfigError> {
        let mut scheduled_tasks = None;
        for (key, value) in in_file_order(self.table(value, at)?) {
            let at = at.child(key.get_ref());
            match key.get_ref().as_ref() {
                "scheduled_tasks" => scheduled_tasks = Some(self.boolean(value, &at)?),
                _ => {
                    return Err(self.invalid(
                        &key.span(),
                        &at,
                        "unknown key; expected `scheduled_tasks`",
                    ));
                }
            }
        }
        Ok(scheduled_tasks)
    }

    /// The switches for calling the operator back.
    fn notify(&self, value: &Spanned<DeValue<'_>>, at: &Key) -> Result<Notify, ConfigError> {
        let mut notify = Notify::default();
        for (key, value) in in_file_order(self.table(value, at)?) {
            let at = at.child(key.get_ref());
            match key.get_ref().as_ref() {
                "bell" => notify.bell = Some(self.boolean(value, &at)?),
                "notification" => notify.notification = Some(self.boolean(value, &at)?),
                "title" => notify.title = Some(self.boolean(value, &at)?),
                _ => {
                    return Err(self.invalid(
                        &key.span(),
                        &at,
                        "unknown key; expected `bell`, `notification` or `title`",
                    ));
                }
            }
        }
        Ok(notify)
    }

    /// The standing answers to permission prompts, as the shell will match
    /// them.
    ///
    /// A rule that is not one is reported at its line: a config that silently
    /// dropped one would leave the operator expecting a prompt not to come
    /// back when it will.
    fn permissions(
        &self,
        value: &Spanned<DeValue<'_>>,
        at: &Key,
    ) -> Result<Allowlist, ConfigError> {
        let mut allowed = Allowlist::new();
        for (key, value) in in_file_order(self.table(value, at)?) {
            let at = at.child(key.get_ref());
            match key.get_ref().as_ref() {
                "allow" => {
                    let DeValue::Array(items) = value.get_ref() else {
                        return Err(self.wrong_type(value, &at, "an array of rules"));
                    };
                    for (index, item) in items.iter().enumerate() {
                        let at = at.index(index);
                        let text = self.string(item, &at)?;
                        let rule = Rule::parse(text)
                            .map_err(|error| self.invalid(&item.span(), &at, &error.to_string()))?;
                        allowed.add(rule);
                    }
                }
                _ => {
                    return Err(self.invalid(&key.span(), &at, "unknown key; expected `allow`"));
                }
            }
        }
        Ok(allowed)
    }

    fn profile(
        &self,
        name: &Spanned<DeString<'_>>,
        value: &Spanned<DeValue<'_>>,
        at: &Key,
    ) -> Result<Profile, ConfigError> {
        let mut backend = None;
        let mut env = BTreeMap::new();
        let mut args = Vec::new();
        let mut models = Vec::new();
        let mut billing = None;
        let mut settings = None;
        let mut auth_refresh = None;

        for (key, value) in in_file_order(self.table(value, at)?) {
            let at = at.child(key.get_ref());
            match key.get_ref().as_ref() {
                "backend" => backend = Some(self.backend(value, &at)?),
                "env" => env = self.env(value, &at)?,
                "args" => args = self.strings(value, &at)?,
                "models" => models = self.non_empty_strings(value, &at)?,
                "billing" => billing = Some(self.billing(value, &at)?),
                "settings" => {
                    settings = Some(Settings {
                        path: self.non_empty_string(value, &at)?.to_owned(),
                        line: self.line(&value.span()),
                    });
                }
                "auth_refresh" => {
                    auth_refresh = Some(self.non_empty_string(value, &at)?.to_owned());
                }
                _ => {
                    return Err(self.invalid(
                        &key.span(),
                        &at,
                        "unknown key; expected `backend`, `env`, `args`, `models`, \
                         `billing`, `settings` or `auth_refresh`",
                    ));
                }
            }
        }

        let backend = backend.ok_or_else(|| {
            self.invalid(
                &name.span(),
                at,
                &format!("no `backend`; expected {}", backend_list()),
            )
        })?;
        Ok(Profile {
            backend,
            env,
            args,
            models,
            billing,
            settings,
            auth_refresh,
            source: self.path.to_path_buf(),
            withheld: None,
            shadowed_by: None,
        })
    }

    fn backend(&self, value: &Spanned<DeValue<'_>>, at: &Key) -> Result<Backend, ConfigError> {
        let name = self.string(value, at)?;
        BACKENDS
            .into_iter()
            .find(|backend| backend.as_str() == name)
            .ok_or_else(|| {
                self.invalid(
                    &value.span(),
                    at,
                    &format!("`{name}` is not a backend; expected {}", backend_list()),
                )
            })
    }

    fn billing(&self, value: &Spanned<DeValue<'_>>, at: &Key) -> Result<Billing, ConfigError> {
        let name = self.string(value, at)?;
        [Billing::Plan, Billing::Metered]
            .into_iter()
            .find(|billing| billing.as_str() == name)
            .ok_or_else(|| {
                self.invalid(
                    &value.span(),
                    at,
                    &format!("`{name}` is not a billing mode; expected `plan` or `metered`"),
                )
            })
    }

    /// The variables of a profile. Each must be settable in a child process's
    /// environment, which is checked here so that a bad name fails at its line
    /// in the config rather than when the backend is spawned.
    fn env(
        &self,
        value: &Spanned<DeValue<'_>>,
        at: &Key,
    ) -> Result<BTreeMap<String, String>, ConfigError> {
        let mut env = BTreeMap::new();
        for (name, value) in in_file_order(self.table(value, at)?) {
            let at = at.child(name.get_ref());
            let problem = if name.get_ref().is_empty() {
                Some("a variable name cannot be empty")
            } else if name.get_ref().contains('=') {
                Some("a variable name cannot contain `=`")
            } else if name.get_ref().contains('\0') {
                Some("a variable name cannot contain a NUL character")
            } else {
                None
            };
            if let Some(problem) = problem {
                return Err(self.invalid(&name.span(), &at, problem));
            }

            let text = self.string(value, &at)?;
            if text.contains('\0') {
                return Err(self.invalid(
                    &value.span(),
                    &at,
                    "a value cannot contain a NUL character",
                ));
            }
            env.insert(name.get_ref().to_string(), text.to_owned());
        }
        Ok(env)
    }

    fn strings(&self, value: &Spanned<DeValue<'_>>, at: &Key) -> Result<Vec<String>, ConfigError> {
        let DeValue::Array(items) = value.get_ref() else {
            return Err(self.wrong_type(value, at, "an array of strings"));
        };
        items
            .iter()
            .enumerate()
            .map(|(index, item)| self.string(item, &at.index(index)).map(str::to_owned))
            .collect()
    }

    /// An array of strings, each of which has to say something: a model named
    /// as blank space is a mistake in the file, not a model.
    fn non_empty_strings(
        &self,
        value: &Spanned<DeValue<'_>>,
        at: &Key,
    ) -> Result<Vec<String>, ConfigError> {
        let DeValue::Array(items) = value.get_ref() else {
            return Err(self.wrong_type(value, at, "an array of strings"));
        };
        items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                self.non_empty_string(item, &at.index(index))
                    .map(str::to_owned)
            })
            .collect()
    }

    fn table<'t, 'i>(
        &self,
        value: &'t Spanned<DeValue<'i>>,
        at: &Key,
    ) -> Result<&'t DeTable<'i>, ConfigError> {
        match value.get_ref() {
            DeValue::Table(table) => Ok(table),
            _ => Err(self.wrong_type(value, at, "a table")),
        }
    }

    fn boolean(&self, value: &Spanned<DeValue<'_>>, at: &Key) -> Result<bool, ConfigError> {
        match value.get_ref() {
            DeValue::Boolean(on) => Ok(*on),
            _ => Err(self.wrong_type(value, at, "a boolean")),
        }
    }

    fn string<'t>(
        &self,
        value: &'t Spanned<DeValue<'_>>,
        at: &Key,
    ) -> Result<&'t str, ConfigError> {
        match value.get_ref() {
            DeValue::String(text) => Ok(text),
            _ => Err(self.wrong_type(value, at, "a string")),
        }
    }

    /// A string that says something. Whitespace alone is empty: a command or a
    /// name of only spaces is a mistake, not a choice.
    fn non_empty_string<'t>(
        &self,
        value: &'t Spanned<DeValue<'_>>,
        at: &Key,
    ) -> Result<&'t str, ConfigError> {
        let text = self.string(value, at)?;
        if text.trim().is_empty() {
            return Err(self.invalid(&value.span(), at, "is empty"));
        }
        Ok(text)
    }

    fn wrong_type(&self, value: &Spanned<DeValue<'_>>, at: &Key, expected: &str) -> ConfigError {
        self.invalid(
            &value.span(),
            at,
            &format!("expected {expected}, found {}", kind(value.get_ref())),
        )
    }

    fn invalid(&self, span: &Range<usize>, at: &Key, message: &str) -> ConfigError {
        ConfigError::Invalid {
            path: self.path.to_path_buf(),
            line: self.line(span),
            key: Some(at.0.clone()),
            message: message.to_owned(),
        }
    }

    /// A document that is not TOML. The parser's message is kept, since it
    /// says what it expected at that point, and so is the text it stopped at
    /// when that is short enough to quote — for a duplicate key it is the key.
    /// The parser's rendering of the source around the error is not kept: the
    /// line number already points there.
    fn syntax(&self, error: &toml::de::Error) -> ConfigError {
        let span = error.span();
        let mut message = error.message().trim().to_owned();
        if let Some(quoted) = span.as_ref().and_then(|span| self.quotable(span)) {
            message = format!("{message}: `{quoted}`");
        }
        ConfigError::Invalid {
            path: self.path.to_path_buf(),
            line: span.map_or(1, |span| self.line(&span)),
            key: None,
            message,
        }
    }

    /// The text of a span, if it is on one line and short enough to put in a
    /// message.
    fn quotable(&self, span: &Range<usize>) -> Option<&str> {
        const LONGEST: usize = 40;
        let text = self.text.get(span.clone())?.trim();
        let fits = !text.is_empty() && text.len() <= LONGEST && !text.contains('\n');
        fits.then_some(text)
    }

    /// The line, counted from 1, that a span starts on.
    fn line(&self, span: &Range<usize>) -> usize {
        let start = span.start.min(self.text.len());
        self.breaks.partition_point(|&at| at < start) + 1
    }
}

/// The dotted path of a key, spelt the way it would be written in TOML.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key(String);

impl Key {
    fn root(name: &str) -> Self {
        Self(quoted(name))
    }

    fn child(&self, name: &str) -> Self {
        Self(format!("{}.{}", self.0, quoted(name)))
    }

    fn index(&self, index: usize) -> Self {
        Self(format!("{}[{index}]", self.0))
    }
}

/// The dotted key of a profile's `settings`, the way the config file spells
/// it, so that a path that cannot be used is reported at the key that named
/// it.
pub(crate) fn settings_key(profile: &str) -> String {
    Key::root("profiles").child(profile).child("settings").0
}

/// The dotted key of a profile's `args`, the way the config file spells it.
pub(crate) fn args_key(profile: &str) -> String {
    Key::root("profiles").child(profile).child("args").0
}

/// The dotted key of the variable `name` in a profile's `env`, the way the
/// config file spells it.
pub(crate) fn env_key(profile: &str, name: &str) -> String {
    Key::root("profiles")
        .child(profile)
        .child("env")
        .child(name)
        .0
}

/// A key as TOML would need it written: bare when it can be, and otherwise
/// the basic string every value is written as, since a name may hold a line
/// break or another control character that a basic string must escape.
pub(crate) fn quoted(name: &str) -> String {
    let bare = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if bare {
        return name.to_owned();
    }
    crate::write::quoted(name)
}

/// A table's entries in the order they appear in the file. The parsed table is
/// sorted by key, and the first error reported should be the first one an
/// operator reading the file from the top would reach.
fn in_file_order<'t, 'i>(table: &'t DeTable<'i>) -> Vec<Entry<'t, 'i>> {
    let mut entries: Vec<_> = table.iter().collect();
    entries.sort_by_key(|(key, _)| key.span().start);
    entries
}

fn backend_list() -> String {
    let names: Vec<String> = BACKENDS
        .iter()
        .map(|backend| format!("`{backend}`"))
        .collect();
    match names.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// What a value is, as an error names it.
fn kind(value: &DeValue<'_>) -> &'static str {
    match value {
        DeValue::String(_) => "a string",
        DeValue::Integer(_) => "an integer",
        DeValue::Float(_) => "a float",
        DeValue::Boolean(_) => "a boolean",
        DeValue::Datetime(_) => "a date-time",
        DeValue::Array(_) => "an array",
        DeValue::Table(_) => "a table",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_quoted_only_when_it_could_not_be_written_bare() {
        assert_eq!(quoted("AWS_PROFILE"), "AWS_PROFILE");
        assert_eq!(quoted("my-work"), "my-work");
        assert_eq!(quoted("a.b"), "\"a.b\"");
        assert_eq!(quoted(""), "\"\"");
        assert_eq!(quoted("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(quoted("a\nb\u{1b}\u{7f}"), "\"a\\nb\\u001B\\u007F\"");
    }

    #[test]
    fn a_syntax_error_quotes_the_text_it_stopped_at_when_that_is_short() {
        let error = config(
            "[profiles.work]\nbackend = \"claude\"\nbackend = \"codex\"\n",
            Path::new("c.toml"),
        )
        .expect_err("a duplicate key");
        assert_eq!(error.to_string(), "c.toml:3: duplicate key: `backend`");
    }

    #[test]
    fn lines_count_from_one() {
        let file = File::new("a\nb\n\nc", Path::new("x"));
        assert_eq!(file.line(&(0..1)), 1);
        assert_eq!(file.line(&(2..3)), 2);
        assert_eq!(file.line(&(5..6)), 4);
        assert_eq!(file.line(&(99..100)), 4);
    }

    #[test]
    fn a_settings_key_is_spelt_the_way_the_file_spells_it() {
        assert_eq!(settings_key("max"), "profiles.max.settings");
        assert_eq!(settings_key("my work"), "profiles.\"my work\".settings");
    }

    #[test]
    fn the_backends_are_listed_the_way_a_sentence_lists_them() {
        assert_eq!(backend_list(), "`claude`, `codex` or `native`");
    }
}
