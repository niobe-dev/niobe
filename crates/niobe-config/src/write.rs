// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Adding a standing answer to a config file.
//!
//! The file belongs to the operator: it has their profiles in it, their
//! comments and their ordering, and Niobe writes one array in it and touches
//! nothing else. So the document is not re-rendered from the parsed config —
//! that would return a file with the comments gone and the keys sorted — but
//! spliced: the rule is written into the `allow` array just before its
//! closing bracket, at the byte offset the parser gives, and every other byte
//! of the file survives — the rules already there, a narrower one a broader
//! one covers included, and the comments between them.
//!
//! Three cases, and the third is the one that refuses:
//!
//! * There is no `permissions` table: a new one is appended at the end.
//! * There is a `permissions.allow` array: the rule is added as its last
//!   element, on a line of its own where the array is written one to a line.
//! * There is a `permissions` table written in some other shape: nothing is
//!   written, and the failure says what is in the way. Guessing where the rule
//!   belongs in a file this code does not understand is how an operator's
//!   config gets broken by a program they asked to remember one thing.

use std::io::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};

use niobe_core::permission::Rule;
use toml::Spanned;
use toml::de::{DeTable, DeValue};

use crate::{Config, ConfigError, replace};

/// Indentation of one rule in the array Niobe writes.
const INDENT: &str = "    ";

/// Adds `rule` to the config file at `path`, creating the file and its
/// directory if this is the first rule kept there.
///
/// A rule the file already lists is not written again: the operator answering
/// "always" twice must not grow the file twice. One a broader rule in the file
/// covers is written all the same, because whether that broader rule is in
/// force depends on the file being trusted, which this does not know: in a
/// file nobody trusted it answers nothing, and trusting the file would grant
/// it rather than the narrower rule the operator chose.
///
/// Says what the file held when the lock was taken and what it holds when it
/// is let go, both read under it: whoever decides whether the new text is
/// trusted decides about exactly these, and not about whatever a later read
/// finds once another writer has had its turn.
///
/// Waits a few seconds at most for another writer to let go of the file's
/// directory, and fails saying another process holds it where one still does.
pub fn remember(path: &Path, rule: &Rule) -> Result<Remembered, ConfigError> {
    remember_then(path, rule, Remembered::clone)
}

/// [`remember`], with `then` handed what the file held either side of the
/// write while the lock on its directory is still held, and what it returns
/// handed back.
///
/// For what must follow the write in the order the writes were made: the
/// record that the new text is trusted. Made after the lock is let go, a
/// second writer could add its rule in between and judge its own text against
/// a record that does not have the first one's yet, and the two records would
/// land the wrong way round — the file left trusted at a text it no longer
/// holds.
pub fn remember_then<T>(
    path: &Path,
    rule: &Rule,
    then: impl FnOnce(&Remembered) -> T,
) -> Result<T, ConfigError> {
    remember_checked_then(path, rule, |_| Ok(()), then)
}

/// [`remember_then`], with `check` asked of where the file's path leads — the
/// file's real path, links followed, or where it is not there yet its
/// directory's real path with its name — once the lock on its directory is held and
/// before anything is read or written, a refusal it gives refusing the write,
/// and the write refused where the path leads elsewhere than it did when the
/// lock was asked for.
///
/// For a caller that writes only where the path still leads where it did:
/// between a check made before the lock and the write, which can wait on the
/// lock for seconds, whoever can write beside the file can swap the directory
/// for a link that leads elsewhere.
pub fn remember_checked_then<T>(
    path: &Path,
    rule: &Rule,
    check: impl FnOnce(&Path) -> Result<(), String>,
    then: impl FnOnce(&Remembered) -> T,
) -> Result<T, ConfigError> {
    remember_with(path, rule, |file, bytes| file.write_all(bytes), check, then)
}

/// Where `path` really leads, for comparing two readings of it: the file
/// itself where it is there, links followed, and otherwise its directory's
/// real path with the file's name, so that a file another writer creates
/// between two readings reads as the same place either side.
fn settled(path: &Path) -> std::io::Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(real) => Ok(real),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let dir = std::fs::canonicalize(replace::parent(path))?;
            Ok(match path.file_name() {
                Some(name) => dir.join(name),
                None => dir,
            })
        }
        Err(error) => Err(error),
    }
}

/// The config file's text either side of [`remember`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remembered {
    /// What the file held before, or `None` where there was no file.
    pub before: Option<String>,
    /// What it holds now: the text written, or the text as it was where the
    /// rule was already listed and nothing was.
    pub after: String,
}

/// [`remember`], with the write of the new text handed in so that a test can
/// make it fail partway through.
///
/// The file is read, checked and written under a lock on its directory, so
/// two sessions answering "always" at once each add their rule to what the
/// other wrote rather than to what both read; and it is replaced whole, so a
/// write that fails or a process that dies inside it leaves the file as it was.
fn remember_with<T>(
    path: &Path,
    rule: &Rule,
    write: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
    check: impl FnOnce(&Path) -> Result<(), String>,
    then: impl FnOnce(&Remembered) -> T,
) -> Result<T, ConfigError> {
    let failed = |error| ConfigError::Write {
        path: path.to_path_buf(),
        error,
    };
    let first = replace::resolved(path).map_err(failed)?;
    std::fs::create_dir_all(replace::parent(&first)).map_err(failed)?;
    let target = settled(path).map_err(failed)?;
    let dir = replace::parent(&target);
    let _lock = replace::Lock::directory(dir).map_err(failed)?;
    // Asked of where the write goes, resolved again under the lock: a path
    // that led elsewhere when it was first resolved, and leads back by the
    // time the lock is held, would otherwise pass a check of the path while
    // the write went where it led before. Both are settled the same way, so
    // a file another writer created meanwhile is the same place.
    let now = settled(path).map_err(failed)?;
    if now != target {
        return Err(failed(std::io::Error::other(format!(
            "{} led to {} and now leads to {} while its lock was waited for",
            path.display(),
            target.display(),
            now.display()
        ))));
    }
    check(&target).map_err(|why| failed(std::io::Error::other(why)))?;

    let before = match crate::read::text(&target) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(ConfigError::Read {
                path: path.to_path_buf(),
                error,
            });
        }
    };
    let text = before.clone().unwrap_or_default();

    // Parsed before anything is written, so a rule is never added to a file
    // that would not load afterwards.
    let config = Config::parse(&text, path)?;
    if lists(&text, rule) {
        return Ok(then(&Remembered {
            before,
            after: text,
        }));
    }

    let written = splice(&text, path, &rule.to_string())?;
    reads_back(&written, path, config, rule)?;
    replace::replace_with(&target, written.as_bytes(), write).map_err(failed)?;
    Ok(then(&Remembered {
        before,
        after: written,
    }))
}

/// Checks that `written` is a config the next session will load, and that it
/// loads as `before`, the file as it was read, with `rule` added and nothing
/// else changed.
///
/// The text is trusted on the strength of this: where the operator trusted
/// the file before, the rule's text is trusted after, so a splice that let a
/// target's characters reach past its string — or a file grown past what a
/// config is read up to, which would take every profile and rule in it away
/// from the next session — must leave the file as it was rather than be
/// written and blessed.
fn reads_back(written: &str, path: &Path, before: Config, rule: &Rule) -> Result<(), ConfigError> {
    let size = u64::try_from(written.len()).unwrap_or(u64::MAX);
    if size > crate::read::LIMIT {
        return Err(ConfigError::Write {
            path: path.to_path_buf(),
            error: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "the rule would take the file past the {} MiB a config is read up to",
                    crate::read::LIMIT / (1024 * 1024)
                ),
            ),
        });
    }
    let differs = || {
        unwritable(
            path,
            1,
            "would not read back as the file it was and the one rule, so it was left as it was",
        )
    };
    let after = Config::parse(written, path).map_err(|_| differs())?;
    // Compared without the lines values were written on: the rule's own line
    // moves what is under the array down one, which says nothing different.
    match after.without_lines() == with_rule(before, rule, path).without_lines() {
        true => Ok(()),
        false => Err(differs()),
    }
}

/// `config`, read from the file at `path`, as it reads with `rule` added to
/// its `allow` array: as a file is read, a rule a broader one covers kept.
fn with_rule(mut config: Config, rule: &Rule, path: &Path) -> Config {
    config.allowed.add(rule.clone());
    if !config.allowed.is_empty() {
        config.rules_from = Some(path.to_path_buf());
    }
    config
}

/// Whether the `permissions.allow` array of `text`, a config that parses,
/// holds `rule` itself.
///
/// Read from the array as written rather than from the parsed allowlist,
/// which a file nobody trusted adds nothing to: a rule in the file is there
/// all the same, and writing it again would grow the file on every
/// "always".
fn lists(text: &str, rule: &Rule) -> bool {
    let Ok(document) = DeTable::parse(text) else {
        return false;
    };
    let root = document.get_ref();
    let Some(DeValue::Table(table)) = root.get("permissions").map(|value| value.get_ref()) else {
        return false;
    };
    let Some(DeValue::Array(items)) = table.get("allow").map(|value| value.get_ref()) else {
        return false;
    };
    items.iter().any(|item| match item.get_ref() {
        DeValue::String(listed) => Rule::parse(listed).is_ok_and(|listed| listed == *rule),
        _ => false,
    })
}

/// The file's text with `rule` added to its `permissions.allow` array.
fn splice(text: &str, path: &Path, rule: &str) -> Result<String, ConfigError> {
    let document = DeTable::parse(text).map_err(|_| unwritable(path, 1, "is not valid TOML"))?;
    let root = document.get_ref();

    let Some((key, value)) = root.get_key_value("permissions") else {
        return Ok(append_permissions(text, rule));
    };

    let (items, span) = allow_array(key.span(), value, text, path)?;
    let last_end = items.last().map(|item| item.span().end);
    splice_into_array(text, path, rule, span, last_end)
}

/// Appends a new `[permissions]` table and `allow` array to a file that lacks one.
fn append_permissions(text: &str, rule: &str) -> String {
    let mut written = text.to_owned();
    if !written.is_empty() && !written.ends_with('\n') {
        written.push('\n');
    }
    if !written.is_empty() {
        written.push('\n');
    }
    written.push_str("[permissions]\nallow = ");
    written.push_str(&array(&[rule]));
    written.push('\n');
    written
}

/// Extracts the slice of items and byte span of `permissions.allow`, or returns a descriptive error.
fn allow_array<'t, 'i>(
    key_span: Range<usize>,
    value: &'t Spanned<DeValue<'i>>,
    text: &str,
    path: &Path,
) -> Result<(&'t [Spanned<DeValue<'i>>], Range<usize>), ConfigError> {
    let DeValue::Table(table) = value.get_ref() else {
        return Err(unwritable(
            path,
            line(text, key_span.start),
            "is not a table, so Niobe cannot add a rule to it",
        ));
    };
    let Some(allow) = table.get("allow") else {
        return Err(unwritable(
            path,
            line(text, key_span.start),
            "has no `allow` array for Niobe to add a rule to; add `allow = []` to it",
        ));
    };
    let DeValue::Array(items) = allow.get_ref() else {
        return Err(unwritable(
            path,
            line(text, allow.span().start),
            "is not an array, so Niobe cannot add a rule to it",
        ));
    };
    Ok((items, allow.span()))
}

/// Safely extracts a string slice from `text` if `start` and `end` are within bounds and on UTF-8 char boundaries.
fn safe_slice(text: &str, start: usize, end: usize) -> Option<&str> {
    if start <= end
        && end <= text.len()
        && text.is_char_boundary(start)
        && text.is_char_boundary(end)
    {
        Some(&text[start..end])
    } else {
        None
    }
}

/// Splices `rule` into the array at `span`, preserving formatting and comments.
fn splice_into_array(
    text: &str,
    path: &Path,
    rule: &str,
    span: Range<usize>,
    last_end: Option<usize>,
) -> Result<String, ConfigError> {
    let invalid = || {
        unwritable(
            path,
            line(text, span.start),
            "has an array that cannot be edited",
        )
    };

    let close = span.end.saturating_sub(1);
    if span.start > close || close > text.len() {
        return Err(invalid());
    }

    let within_span = safe_slice(text, span.start, close).ok_or_else(invalid)?;
    let before_close = safe_slice(text, 0, close).ok_or_else(invalid)?;

    let open_a_line = within_span.contains('\n')
        && before_close
            .rfind('\n')
            .is_some_and(|at| safe_slice(text, at + 1, close).is_some_and(|s| s.trim().is_empty()));

    let mut written = String::with_capacity(text.len() + rule.len() + INDENT.len() + 4);
    let mut from = 0;

    // The element before the new one needs its comma, where it has none.
    if let Some(end) = last_end {
        let between = safe_slice(text, end, close).ok_or_else(invalid)?;
        if !comma_after(between) {
            let prefix = safe_slice(text, 0, end).ok_or_else(invalid)?;
            written.push_str(prefix);
            written.push(',');
            from = end;
        }
    }

    match open_a_line {
        // One to a line: the rule goes on a line of its own, above the one
        // the bracket closes on and below whatever comment ends the array.
        true => {
            let at = before_close.rfind('\n').map_or(close, |at| at + 1);
            let head = safe_slice(text, from, at).ok_or_else(invalid)?;
            let tail = safe_slice(text, at, text.len()).ok_or_else(invalid)?;
            written.push_str(head);
            written.push_str(INDENT);
            written.push_str(&quoted(rule));
            written.push_str(",\n");
            written.push_str(tail);
        }
        false => {
            let head = safe_slice(text, from, close).ok_or_else(invalid)?;
            let tail = safe_slice(text, close, text.len()).ok_or_else(invalid)?;
            written.push_str(head);
            if last_end.is_some() {
                written.push(' ');
            }
            written.push_str(&quoted(rule));
            written.push_str(tail);
        }
    }
    Ok(written)
}

/// Whether `between`, the text from the end of an array's last element to its
/// closing bracket, holds the comma that separates another element from it,
/// outside any comment.
fn comma_after(between: &str) -> bool {
    between
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default())
        .any(|code| code.contains(','))
}

/// A `permissions` table Niobe will not write into.
fn unwritable(path: &Path, line: usize, message: &str) -> ConfigError {
    ConfigError::Invalid {
        path: path.to_path_buf(),
        line,
        key: Some("permissions".to_owned()),
        message: message.to_owned(),
    }
}

/// The rules as a TOML array, one to a line so that a file with a dozen of
/// them still reads down the page and a diff of it shows the rule that was
/// added rather than the whole line.
fn array(rules: &[&str]) -> String {
    let mut out = String::from("[\n");
    for rule in rules {
        out.push_str(INDENT);
        out.push_str(&quoted(rule));
        out.push_str(",\n");
    }
    out.push(']');
    out
}

/// `text` as a TOML basic string, the one way this crate writes a string,
/// a key's included.
///
/// A rule's target is whatever a call acts on, and a profile's name or a
/// repository's path whatever the operator called it, so any of them can hold
/// a quote, a backslash, a newline or another control character; every one of
/// those is escaped here, because a string written unescaped would be a file
/// the next session cannot read.
pub(crate) fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The line, counted from 1, a byte offset falls on.
fn line(text: &str, at: usize) -> usize {
    text.as_bytes()[..at.min(text.len())]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count()
        + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_control_character_in_a_rule_is_written_escaped_delete_included() {
        assert_eq!(quoted("a\u{7f}b\u{1}c"), "\"a\\u007Fb\\u0001c\"");
    }

    use std::path::PathBuf;

    fn path() -> PathBuf {
        PathBuf::from("/configs/repo/config.toml")
    }

    /// The text `rule` splices into `text`, or the failure as the operator
    /// reads it.
    fn spliced(text: &str, rule: &str) -> Result<String, String> {
        splice(text, &path(), rule).map_err(|error| error.to_string())
    }

    #[test]
    fn a_file_with_no_permissions_table_gets_one_at_the_end() {
        let written = spliced(
            "# my profiles\n[profiles.max]\nbackend = \"claude\"\n",
            "Bash(cargo test)",
        )
        .expect("the file takes a new table");

        assert_eq!(
            written,
            "# my profiles\n[profiles.max]\nbackend = \"claude\"\n\n\
             [permissions]\nallow = [\n    \"Bash(cargo test)\",\n]\n"
        );
    }

    #[test]
    fn a_file_that_does_not_end_its_last_line_gets_the_table_on_a_line_of_its_own() {
        let written = spliced("[profiles.max]\nbackend = \"claude\"", "Read")
            .expect("the file takes a new table");

        assert_eq!(
            written,
            "[profiles.max]\nbackend = \"claude\"\n\n[permissions]\nallow = [\n    \"Read\",\n]\n"
        );
    }

    #[test]
    fn an_empty_file_is_written_without_a_blank_line_at_the_top() {
        let written = spliced("", "Read").expect("an empty file takes a table");

        assert_eq!(written, "[permissions]\nallow = [\n    \"Read\",\n]\n");
    }

    #[test]
    fn everything_but_the_array_survives_being_written() {
        let before = "\
default_profile = \"max\"  # the one I use

[permissions]
# added by hand
allow = [\"Read\"]

[profiles.max]
backend = \"claude\"
";
        let written = spliced(before, "Bash(cargo test)").expect("the array is spliced");

        assert_eq!(
            written,
            "\
default_profile = \"max\"  # the one I use

[permissions]
# added by hand
allow = [\"Read\", \"Bash(cargo test)\"]

[profiles.max]
backend = \"claude\"
"
        );
    }

    /// The rules already written, the narrower one a broader one covers
    /// included, and the comments between them are the operator's: the new
    /// rule is one line added, and nothing else moves.
    #[test]
    fn a_rule_is_added_to_an_array_without_touching_what_is_in_it() {
        let before = "\
[permissions]
allow = [
 \"Bash\", # everything
 \"Bash(cargo test)\",
 # \"Write\", disabled
]
";
        let written = spliced(before, "Read").expect("the array is spliced");

        assert_eq!(
            written,
            "\
[permissions]
allow = [
 \"Bash\", # everything
 \"Bash(cargo test)\",
 # \"Write\", disabled
    \"Read\",
]
"
        );
    }

    #[test]
    fn a_last_element_with_no_comma_is_given_one() {
        assert_eq!(
            spliced("[permissions]\nallow = [\n  \"Bash\" # all\n]\n", "Read")
                .expect("the text in this test is an allow array the splice reads"),
            "[permissions]\nallow = [\n  \"Bash\", # all\n    \"Read\",\n]\n"
        );
        assert_eq!(
            spliced("[permissions]\nallow = []\n", "Read")
                .expect("the text in this test is an allow array the splice reads"),
            "[permissions]\nallow = [\"Read\"]\n"
        );
    }

    #[test]
    fn a_comma_in_the_comment_after_the_last_element_is_not_taken_for_its_comma() {
        let written = spliced("[permissions]\nallow = [\"Bash(ls)\" # a, b\n]\n", "Read")
            .expect("the array is spliced");

        assert_eq!(
            written,
            "[permissions]\nallow = [\"Bash(ls)\", # a, b\n    \"Read\",\n]\n"
        );
        let config = Config::parse(&written, &path()).expect("what was written reads back");
        assert_eq!(
            config.allowed().rules(),
            [Rule::targeted("Bash", "ls"), Rule::tool("Read")]
        );
    }

    #[test]
    fn a_rule_that_would_not_read_back_is_escaped() {
        let written =
            spliced("", r#"Bash(echo "one" \ two)"#).expect("the rule is written escaped");

        let config = Config::parse(&written, &path()).expect("what was written reads back");
        assert_eq!(
            config.allowed().rules()[0],
            Rule::targeted("Bash", r#"echo "one" \ two"#)
        );
    }

    #[test]
    fn a_permissions_table_niobe_does_not_understand_is_left_alone() {
        let said = spliced("[permissions]\n", "Read").expect_err("there is no array");
        assert!(said.contains("no `allow` array"), "{said}");
        assert!(said.contains("config.toml:1"), "{said}");

        let said = spliced("permissions = \"none\"\n", "Read").expect_err("not a table");
        assert!(said.contains("is not a table"), "{said}");
    }

    #[test]
    fn an_inline_permissions_table_is_spliced_like_any_other() {
        let written = spliced("permissions = { allow = [] }\n", "Read")
            .expect("an inline table holds an array too");

        let config = Config::parse(&written, &path()).expect("what was written reads back");
        assert_eq!(config.allowed().rules().len(), 1);
    }

    #[test]
    fn a_rule_already_in_the_file_is_not_written_again() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "[permissions]\nallow = [\"Read\"]\n").expect("the file is written");

        remember(&file, &Rule::tool("Read")).expect("nothing to do");

        assert_eq!(
            std::fs::read_to_string(&file).expect("the file is still there"),
            "[permissions]\nallow = [\"Read\"]\n"
        );
    }

    /// The broader rule may be in a file nobody has trusted, where it answers
    /// nothing; the narrower one is what the operator granted.
    #[test]
    fn a_rule_a_broader_one_in_the_file_covers_is_still_written() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "[permissions]\nallow = [\"Bash\"]\n").expect("the file is written");

        remember(&file, &Rule::targeted("Bash", "cargo test")).expect("the rule is written");

        assert_eq!(
            std::fs::read_to_string(&file).expect("the file is still there"),
            "[permissions]\nallow = [\"Bash\", \"Bash(cargo test)\"]\n"
        );
    }

    #[test]
    fn a_rule_listed_after_a_broader_one_is_not_written_again() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");
        let text = "[permissions]\nallow = [\"Bash\", \"Bash(cargo test)\"]\n";
        std::fs::write(&file, text).expect("the file is written");

        remember(&file, &Rule::targeted("Bash", "cargo test")).expect("nothing to do");

        assert_eq!(
            std::fs::read_to_string(&file).expect("the file is still there"),
            text
        );
    }

    #[test]
    fn a_first_rule_creates_the_file_and_its_directory() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join(".niobe").join("config.toml");

        remember(&file, &Rule::targeted("Bash", "cargo test")).expect("the file is created");
        remember(&file, &Rule::tool("Read")).expect("the file is added to");

        let config = Config::read(&file)
            .expect("what was written reads back")
            .expect("the file is there");
        assert_eq!(
            config.allowed().rules(),
            [Rule::targeted("Bash", "cargo test"), Rule::tool("Read")]
        );
    }

    #[test]
    fn a_config_that_does_not_load_is_not_written_to() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "[profiles.max]\nbackend = \"nothing\"\n")
            .expect("the temporary directory is writable");

        let said = remember(&file, &Rule::tool("Read"))
            .expect_err("the file does not load")
            .to_string();

        assert!(said.contains("is not a backend"), "{said}");
        assert_eq!(
            std::fs::read_to_string(&file).expect("the file is still there"),
            "[profiles.max]\nbackend = \"nothing\"\n",
            "a rule was added to a config that will not load"
        );
    }

    #[test]
    fn a_write_that_fails_halfway_leaves_the_file_as_it_was() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");
        let before = "# mine\n[profiles.max]\nbackend = \"claude\"\n";
        std::fs::write(&file, before).expect("the file is written");

        let failed = remember_with(
            &file,
            &Rule::tool("Read"),
            |out, bytes| {
                out.write_all(&bytes[..bytes.len() / 2])?;
                Err(std::io::Error::other("the disk is full"))
            },
            |_| Ok(()),
            Remembered::clone,
        )
        .expect_err("the write failed");

        assert!(failed.to_string().contains("the disk is full"), "{failed}");
        assert_eq!(
            std::fs::read_to_string(&file).expect("the file is still there"),
            before,
            "a failed write changed the operator's config"
        );
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .expect("the directory lists")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(left, ["config.toml"], "a failed write left a file behind");
    }

    /// A path that led outside when it was first read and leads back inside
    /// by the time the lock is held is refused, not written where it led
    /// first: the lock on the outside directory is held while `.niobe` is
    /// swapped back, and the writer waiting on it then finds the path moved.
    #[cfg(unix)]
    #[test]
    fn a_path_swapped_back_while_the_lock_was_waited_for_is_not_written() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).expect("made");
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).expect("made");
        let niobe = repo.join(".niobe");
        std::os::unix::fs::symlink(&outside, &niobe).expect("linked");
        let file = niobe.join("config.toml");
        let held = replace::Lock::directory(&outside).expect("the lock is taken");

        let refused = std::thread::scope(|scope| {
            let writer = scope.spawn(|| remember(&file, &Rule::tool("Read")));
            // The writer reads the path, finds it outside and waits on the
            // lock held here; the swap is made while it waits.
            std::thread::sleep(std::time::Duration::from_millis(300));
            std::fs::remove_file(&niobe).expect("the link is removed");
            std::fs::create_dir(&niobe).expect("a directory in its place");
            drop(held);
            writer.join().expect("the writer ends")
        });

        let refused = refused.expect_err("the moved path is not written");
        assert!(
            refused
                .to_string()
                .contains("while its lock was waited for"),
            "{refused}"
        );
        assert!(
            !outside.join("config.toml").exists(),
            "nothing written outside"
        );
        assert!(!niobe.join("config.toml").exists(), "nor inside");
    }

    /// The check is asked of where the write goes — the path resolved, links
    /// followed — not of the path as written, so a path through a link is
    /// judged by the directory it really writes in.
    #[cfg(unix)]
    #[test]
    fn the_check_is_asked_of_where_the_write_goes() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let real = dir.path().join("real");
        std::fs::create_dir(&real).expect("made");
        std::fs::write(real.join("config.toml"), "").expect("written");
        std::os::unix::fs::symlink(&real, dir.path().join("link")).expect("linked");
        let asked = std::cell::RefCell::new(None);

        remember_checked_then(
            &dir.path().join("link").join("config.toml"),
            &Rule::tool("Read"),
            |path| {
                asked.replace(Some(path.to_path_buf()));
                Ok(())
            },
            Remembered::clone,
        )
        .expect("written");

        let real = real.canonicalize().expect("resolves").join("config.toml");
        assert_eq!(asked.into_inner(), Some(real));
    }

    /// A check refused once the lock is held writes nothing: the file keeps
    /// what it held, and the refusal is what the caller is told.
    #[test]
    fn a_check_refused_under_the_lock_writes_nothing() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "[permissions]\nallow = []\n").expect("written");

        let refused = remember_checked_then(
            &file,
            &Rule::tool("Read"),
            |_| Err("it now leads outside the repository".to_owned()),
            Remembered::clone,
        )
        .expect_err("the check refused");

        assert!(
            refused.to_string().contains("outside the repository"),
            "{refused}"
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            "[permissions]\nallow = []\n"
        );
    }

    // Only where the directory can be locked: elsewhere a writer goes
    // unlocked, as `replace::Lock` says.
    #[cfg(unix)]
    #[test]
    fn two_sessions_answering_always_at_once_both_keep_their_rule() {
        for round in 0..100 {
            let dir = tempfile::tempdir().expect("a temporary directory");
            let file = dir.path().join("config.toml");
            std::fs::write(&file, "[profiles.max]\nbackend = \"claude\"\n")
                .expect("the temporary directory is writable");
            let start = std::sync::Barrier::new(2);

            std::thread::scope(|scope| {
                for rule in [Rule::targeted("Bash", "cargo test"), Rule::tool("Read")] {
                    let (file, start) = (&file, &start);
                    scope.spawn(move || {
                        start.wait();
                        remember(file, &rule).expect("the rule is written");
                    });
                }
            });

            let config = Config::read(&file)
                .expect("what was written reads back")
                .expect("the file is there");
            let rules = config.allowed().rules();
            assert!(
                rules.contains(&Rule::targeted("Bash", "cargo test"))
                    && rules.contains(&Rule::tool("Read")),
                "round {round} lost a rule: {rules:?}"
            );
        }
    }

    /// Two sessions answering "always" at once where there is no config yet,
    /// in a repository reached through a link: the first creates the file,
    /// and the second, which found nothing there, still writes into it rather
    /// than refusing it as a path that moved.
    #[cfg(unix)]
    #[test]
    fn two_sessions_answering_always_at_once_on_a_fresh_config_both_keep_their_rule() {
        for round in 0..50 {
            let dir = tempfile::tempdir().expect("a temporary directory");
            let real = dir.path().join("real");
            std::fs::create_dir(&real).expect("made");
            std::os::unix::fs::symlink(&real, dir.path().join("repo")).expect("linked");
            let file = dir.path().join("repo").join(".niobe").join("config.toml");
            let start = std::sync::Barrier::new(2);

            std::thread::scope(|scope| {
                for rule in [Rule::targeted("Bash", "cargo test"), Rule::tool("Read")] {
                    let (file, start) = (&file, &start);
                    scope.spawn(move || {
                        start.wait();
                        remember(file, &rule).expect("the rule is written");
                    });
                }
            });

            let config = Config::read(&file)
                .expect("what was written reads back")
                .expect("the file is there");
            let rules = config.allowed().rules();
            assert!(
                rules.contains(&Rule::targeted("Bash", "cargo test"))
                    && rules.contains(&Rule::tool("Read")),
                "round {round} lost a rule: {rules:?}"
            );
        }
    }

    /// A rule on a line of its own moves every line under the array down by
    /// one, and with it the line a profile's `settings` or a `theme` is
    /// reported at; that is not a change to what the file says, and the rule
    /// is kept.
    #[test]
    fn a_rule_is_kept_above_a_settings_path_or_a_theme_it_moves_down_a_line() {
        for before in [
            "[permissions]\nallow = [\n  \"Read\",\n]\n\n\
             [profiles.max]\nbackend = \"claude\"\nsettings = \"/max.json\"\n",
            "permissions.allow = [\n  \"Read\",\n]\ntheme = \"classic\"\n\
             default_profile = \"max\"\n[profiles.max]\nbackend = \"claude\"\n",
        ] {
            let dir = tempfile::tempdir().expect("a temporary directory");
            let file = dir.path().join("config.toml");
            std::fs::write(&file, before).expect("the file is written");

            remember(&file, &Rule::targeted("Bash", "cargo test"))
                .unwrap_or_else(|error| panic!("{before:?}: {error}"));

            let config = Config::read(&file)
                .expect("what was written reads back")
                .expect("the file is there");
            assert_eq!(
                config.allowed().rules(),
                [Rule::tool("Read"), Rule::targeted("Bash", "cargo test")],
                "{before:?}"
            );
        }
    }

    /// A long command answered "always" in a file near the size a config is
    /// read up to would leave a file the next session refuses to load, and
    /// with it every profile and rule the operator wrote by hand.
    #[test]
    fn a_rule_that_would_take_the_file_past_what_a_config_is_read_up_to_is_not_written() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = dir.path().join("config.toml");
        let limit = usize::try_from(crate::read::LIMIT).expect("a mebibyte fits a usize");
        let head = "[profiles.max]\nbackend = \"claude\"\n# ";
        let before = format!("{head}{}\n", "x".repeat(limit - head.len() - 100));
        std::fs::write(&file, &before).expect("the file is written");

        let said = remember(&file, &Rule::targeted("Bash", "y".repeat(200)))
            .expect_err("the file would not load afterwards")
            .to_string();

        assert!(said.contains("MiB"), "{said}");
        assert_eq!(
            std::fs::read_to_string(&file).expect("the file is still there"),
            before,
            "a rule was written that leaves the config unreadable"
        );
        Config::read(&file).expect("the config still loads");
    }

    /// A splice that changed anything but the one rule is refused before it
    /// reaches the file, so its text is never trusted in place of the old.
    #[test]
    fn a_splice_that_reads_back_as_more_than_the_rule_is_refused() {
        let before = "[permissions]\nallow = []\n";
        let config = Config::parse(before, &path()).expect("the file loads");
        let rule = Rule::tool("Read");

        reads_back(
            "[permissions]\nallow = [\"Read\"]\n",
            &path(),
            config.clone(),
            &rule,
        )
        .expect("the file and the rule");
        for wrong in [
            "[permissions]\nallow = [\"Read\"]\n[profiles.x]\nbackend = \"claude\"\n",
            "default_profile = \"x\"\n[permissions]\nallow = [\"Read\"]\n",
            "[permissions]\nallow = [\"Read\", \"Bash\"]\n",
            "[permissions]\nallow = [\"Bash\"]\n",
            "[permissions]\nallow = [\"Read\"\n",
        ] {
            let said = reads_back(wrong, &path(), config.clone(), &rule)
                .expect_err("more than the rule changed")
                .to_string();
            assert!(said.contains("would not read back"), "{wrong:?}: {said}");
        }
    }

    /// Whatever shape the array is written in, what is spliced reads back as
    /// the config it was and the one rule, and nothing else: a rule whose
    /// target closes the string and the array and opens a profile of its own
    /// is a rule, not a profile.
    #[test]
    fn every_shape_of_allow_array_reads_back_as_the_config_it_was_and_the_rule() {
        let shapes = [
            "permissions.allow = [\"a\"]\n[profiles.x]\nbackend = \"claude\"\n",
            "[permissions]\nallow = [\"a\",]\n",
            "[permissions]\r\nallow = [\r\n  \"a\",\r\n]\r\n",
            "[permissions]\nallow = ['a']\n",
            "[permissions]\nallow = [\"\"\"a\"\"\"]\n",
            "[permissions]\nallow = [\n\"a\" ,\n# c, d\n]\n",
            "[permissions]\nallow = [ # c\n \"a\" ]\n",
            "[permissions]\nallow = [\"a\" # c\n\n  ]\n",
            "[permissions]\nallow = [\"a\"\n\n,\n]\n",
            "permissions = { allow = [\n\"a\",\n] }\n",
            "permissions = {\n allow = [\"a\"] # x\n}\n",
            "\u{feff}[permissions]\nallow = [\n  \"a\",\n]\n",
            "\"permissions\".'allow' = []\n",
        ];
        let rules = [
            Rule::tool("Read"),
            Rule::targeted(
                "Bash",
                "x\"]\n[profiles.y]\nbackend = \"claude\"\nenv = { A = \"1\" } #",
            ),
            Rule::targeted("Bash", "a\u{2028}b\\'''\"\"\"\u{0}\u{1b}\u{85}\u{feff}"),
        ];
        for shape in shapes {
            let before = Config::parse(shape, &path()).expect("each shape loads");
            for rule in &rules {
                let written = spliced(shape, &rule.to_string()).expect("the array is spliced");
                let after = Config::parse(&written, &path()).expect("what was written reads back");
                let mut expected = before.clone();
                expected.allowed.insert(rule.clone());
                assert_eq!(
                    after.allowed, expected.allowed,
                    "{shape:?} with {rule}:\n{written}"
                );
                assert_eq!(
                    (after.profiles, after.default_profile),
                    (before.profiles.clone(), before.default_profile.clone()),
                    "{shape:?} with {rule}:\n{written}"
                );
            }
        }
    }

    #[test]
    fn a_multibyte_utf8_comment_before_array_closing_bracket_does_not_panic() {
        let before = "[permissions]\nallow = [\n  \"Bash\" # 🦀 crab\n]\n";
        let written = spliced(before, "Read").expect("spliced without panic");
        assert!(written.contains("\"Read\""));
    }

    #[test]
    fn an_empty_or_invalid_array_span_does_not_panic_splice_into_array() {
        let text = "[permissions]\nallow = []";
        // span 10..10 -> close = 9, so span.start (10) > close (9)
        let res = splice_into_array(text, &path(), "Read", 10..10, None);
        assert!(res.is_err(), "returns typed error instead of panicking");
    }

    /// Another process — the agent's shell, say — holding the directory's
    /// lock must not hold the writer for ever: the session's quit waits on
    /// it, and a writer that never returns is a rule that never says why.
    #[cfg(unix)]
    #[test]
    fn a_rule_is_refused_saying_so_while_another_process_holds_the_directory() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("config.toml");
        let held = std::fs::File::open(dir.path()).expect("the directory opens");
        rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive)
            .expect("the directory is locked as another process would lock it");

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(remember(&path, &Rule::tool("Read")).map(|_| ()));
        });
        let said = finished
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the write gave up rather than wait for ever")
            .expect_err("the directory is held, so nothing is written")
            .to_string();

        assert!(said.contains("another process"), "{said}");
        assert!(!dir.path().join("config.toml").exists());
    }
}
