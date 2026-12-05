// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Naming a file in a prompt with `@`.
//!
//! The shell reads no directory: the files it completes from are the ones the
//! binary listed from the repository and handed over in [`crate::app::Repo`].
//! What is here is the part that needs no filesystem — which word of the
//! prompt is being completed, and which of the listed files it could be.
//!
//! An `@` begins a file only where it begins a word, at the start of a line or
//! after a space, which is what keeps an address such as `ops@example.com`
//! from opening a list.
//!
//! The CLI reads such an `@` the same way in whatever it is sent, so the words
//! Niobe sends on the operator's behalf have theirs defused ([`defused`]).

/// The `@` word the cursor is in, after its `@`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mention {
    /// The line of the prompt it is on.
    pub(crate) row: usize,
    /// The column of its `@`, in characters.
    pub(crate) at: usize,
    /// What has been typed after the `@`, up to the cursor: what the files
    /// are ranked by.
    pub(crate) typed: String,
    /// The rest of the word, after the cursor, which a file picked for it
    /// replaces along with what was typed.
    pub(crate) after: String,
}

/// The `@` word the cursor at `cursor` — a line and a column in characters —
/// is in, after its `@`.
pub(crate) fn at_cursor(lines: &[String], cursor: (usize, usize)) -> Option<Mention> {
    let (row, column) = cursor;
    let line = lines.get(row)?;
    let (before, after) = line.split_at_checked(byte_of_column(line, column)?)?;
    let word = before.rsplit(char::is_whitespace).next()?;
    let typed = word.strip_prefix('@')?;
    Some(Mention {
        row,
        at: column - word.chars().count(),
        typed: typed.to_owned(),
        after: rest_of_word(after).to_owned(),
    })
}

/// What of `after`, the text after a cursor, is still the word the cursor
/// is in: up to the first blank.
pub(crate) fn rest_of_word(after: &str) -> &str {
    after.split(char::is_whitespace).next().unwrap_or_default()
}

/// A listed path as it goes in after the `@`, in the form Claude Code reads
/// it: bare where the CLI reads the bare path back whole, and otherwise
/// quoted, `@"dir with space/file.txt"`, which the CLI reads as it stands.
///
/// The CLI's own completion quotes only a path that holds a space, but that
/// is not all that cuts a bare mention short: the CLI ends one at any blank
/// JavaScript's `\s` matches and drops every character at its end that is not
/// an ASCII letter, digit or `_`, so bare, `notes~` would name `notes` and
/// `docs/café` would name `docs/caf`. A path that neither form names whole
/// is not offered ([`nameable`]).
pub(crate) fn written(path: &str) -> String {
    match reads_whole_bare(path) {
        true => path.to_owned(),
        false => format!("\"{path}\""),
    }
}

/// A mention of lines `first` to `last`, counted from one, of the file at
/// `path`, as Claude Code reads one: `@path#L3-4`, or `@path#L3` for one
/// line, inside the quotes where the path is written quoted,
/// `@"dir with space/a.rs#L3-4"` — the CLI (2.1.332) reads the range off
/// what the quotes hold, and attaches those lines alone. `None` where no
/// form of mention names the path whole ([`nameable`]).
pub(crate) fn of_lines(path: &str, first: usize, last: usize) -> Option<String> {
    if !nameable(path) {
        return None;
    }
    let lines = match first == last {
        true => format!("#L{first}"),
        false => format!("#L{first}-{last}"),
    };
    Some(format!("@{}", written(&format!("{path}{lines}"))))
}

/// Whether `c` is a blank where the CLI reads a mention: one JavaScript's
/// `\s` matches, which is Rust's whitespace and the byte order mark, or
/// U+0085, which Rust counts as whitespace and `\s` does not. Taking that one
/// as a blank too is safe on both sides it is asked on: a bare path holding
/// it is written quoted, which the CLI still reads whole, and an `@` after
/// it is defused although the CLI would not have read it.
fn blank(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// What [`defused`] puts before an `@` the CLI would read as opening a
/// mention: the zero-width space, U+200B. It has been a format character
/// rather than a space since Unicode 4.0.1, so JavaScript's `\s` does not
/// match it and the `@` after it no longer opens a word; it changes no
/// character the model reads, as a backslash or a quote would. The words it
/// goes into are never drawn as sent: the transcript says how many bytes a
/// hand-off of commands was, and keeps a prompt as typed, without the words
/// about saves that rode after it.
const DEFUSER: char = '\u{200b}';

/// The full-width marks the CLI (2.1.333) also lets open a mention after, as
/// it does a blank: the ideographic full stop and comma and the full-width
/// question and exclamation marks, which end a sentence with no space after
/// them in Chinese and Japanese.
const OPENS_AFTER: [char; 4] = ['\u{3002}', '\u{3001}', '\u{ff1f}', '\u{ff01}'];

/// `text` with every `@` the CLI would read as opening a file mention — at
/// the start of the text, or after a [`blank`], line breaks among them, or
/// one of [`OPENS_AFTER`] — put after a [`DEFUSER`], and every other
/// character as it was.
///
/// The CLI (2.1.333) reads `(?:^|[\s。、？！])@` anywhere in a prompt as a
/// mention, bare or quoted, inside fenced code too, and reads the file it names into the request with
/// no permission asked. So words Niobe writes on the operator's behalf from
/// what it did not get from their typing — what a `!` command printed, a
/// path the operator saved — go through here: an output that says
/// `see @.env` would otherwise send `.env` to the model. A prompt the
/// operator typed does not, since a mention there is what they asked for.
pub(crate) fn defused(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut opens = true;
    for c in text.chars() {
        if c == '@' && opens {
            out.push(DEFUSER);
        }
        out.push(c);
        opens = blank(c) || OPENS_AFTER.contains(&c);
    }
    out
}

/// Whether the CLI reads `@` and `path`, bare, as `path` and nothing less.
/// It passes over a bare mention that opens with `"`, which it leaves to
/// its reading of a quoted one.
fn reads_whole_bare(path: &str) -> bool {
    !path.starts_with('"')
        && !path.chars().any(blank)
        && path
            .chars()
            .next_back()
            .is_some_and(|last| last.is_ascii_alphanumeric() || last == '_')
}

/// Whether the CLI reads `@"path"` as `path`. Claude Code (2.1.317) reads a
/// quoted mention through `@"([^"]+)"`, so a `"` in the path ends it early,
/// and passes over one that ends ` (agent)`, which names an agent instead.
fn reads_whole_quoted(path: &str) -> bool {
    !path.contains('"') && !path.ends_with(" (agent)")
}

/// Whether a listed path can be named at all. A line break ends a mention in
/// every form the CLI reads, and in the prompt it would start a new line of
/// the message, so a file whose name holds one is not offered. Nor is one
/// the CLI would read as a shorter path at a `#` ([`cut_at_hash`]), which
/// neither form of mention escapes, nor one that neither the bare nor the
/// quoted form reads whole, as `notes"` or `say "hi".txt`: offered, it would
/// put a mention of another file in the prompt.
fn nameable(path: &str) -> bool {
    !path.contains(['\n', '\r'])
        && !cut_at_hash(path)
        && (reads_whole_bare(path) || reads_whole_quoted(path))
}

/// Whether the CLI reads a mention of `path` as only what comes before its
/// first `#`. Claude Code (2.1.316) reads every mention, bare or quoted,
/// through `^([^#]+)(?:#L(\d+)(?:-(\d+))?)?(?:#[^#]*)?$`, taking the first
/// group as the file and what follows as a line range or a fragment; where
/// the pattern does not match the mention, it reads it whole.
fn cut_at_hash(path: &str) -> bool {
    let Some(hash) = path.find('#') else {
        return false;
    };
    if hash == 0 {
        return false;
    }
    let rest = &path[hash + 1..];
    let fragment =
        |rest: &str| rest.is_empty() || rest.strip_prefix('#').is_some_and(|f| !f.contains('#'));
    !rest.contains('#')
        || rest
            .strip_prefix('L')
            .and_then(after_lines)
            .is_some_and(fragment)
}

/// What follows a line range `\d+(?:-\d+)?` at the start of `text`, where one
/// is there.
fn after_lines(text: &str) -> Option<&str> {
    let rest = after_digits(text)?;
    Some(
        rest.strip_prefix('-')
            .and_then(after_digits)
            .unwrap_or(rest),
    )
}

/// What follows the ASCII digits `text` opens with, where it opens with one.
fn after_digits(text: &str) -> Option<&str> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    (end > 0).then(|| &text[end..])
}

/// Where in `line` the character at `column` starts, or its end where
/// `column` is just past its last character; `None` further out.
///
/// Asked on every key typed into the prompt, so a line of plain ASCII, where
/// a column is a byte, is answered without walking its characters; nothing
/// here copies the line, which would cost its length in allocations for
/// every key typed into it.
pub(crate) fn byte_of_column(line: &str, column: usize) -> Option<usize> {
    if line.is_ascii() {
        return (column <= line.len()).then_some(column);
    }
    line.char_indices()
        .map(|(byte, _)| byte)
        .chain(std::iter::once(line.len()))
        .nth(column)
}

/// Each of `files` lowercased, with where its name starts in it.
pub(crate) fn lowered(files: &[String]) -> Vec<(String, usize)> {
    files
        .iter()
        .map(|path| {
            let lower = path.to_lowercase();
            let name = lower.rfind('/').map_or(0, |slash| slash + 1);
            (lower, name)
        })
        .collect()
}

/// The listed files, lowercased once, and the last list ranked from them.
///
/// A repository can list hundreds of thousands of files, and the list under
/// an `@` word is asked for on every key and drawn on every frame; lowering
/// every path and ranking them all each time cost 70 ms a key over 200,000
/// paths. So the lowercased paths are made when the listing changes, and a
/// ranking is kept for the text it was ranked for, which is what a frame
/// with nothing newly typed asks for again.
#[derive(Debug, Default)]
pub(crate) struct Files {
    /// Each file's path lowercased, and where its name starts in it.
    lowered: std::sync::Arc<Vec<(String, usize)>>,
    /// The text last ranked for, and what it ranked: indices into the files.
    ranked: std::cell::RefCell<Option<(String, Vec<usize>)>>,
}

impl Files {
    /// The index of `files`.
    pub(crate) fn new(files: &[String]) -> Self {
        Self::of_lowered(std::sync::Arc::new(lowered(files)))
    }

    /// The index whose paths, lowercased, are `lowered`: what [`lowered`]
    /// made of the files.
    pub(crate) fn of_lowered(lowered: std::sync::Arc<Vec<(String, usize)>>) -> Self {
        Self {
            lowered,
            ranked: std::cell::RefCell::new(None),
        }
    }

    /// Up to `limit` of `files` — the ones this index was made of — that
    /// `typed` could name, the likeliest first, ranked as [`candidates`]
    /// ranks them.
    pub(crate) fn candidates<'a>(
        &self,
        files: &'a [String],
        typed: &str,
        limit: usize,
    ) -> Vec<&'a str> {
        let mut ranked = self.ranked.borrow_mut();
        let fresh = match ranked.as_ref() {
            Some((was, _)) => was != typed,
            None => true,
        };
        if fresh {
            *ranked = Some((typed.to_owned(), self.rank(files, typed, limit)));
        }
        ranked
            .as_ref()
            .map(|(_, at)| {
                at.iter()
                    .filter_map(|at| files.get(*at).map(String::as_str))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn rank(&self, files: &[String], typed: &str, limit: usize) -> Vec<usize> {
        let typed = typed.to_lowercase();
        let mut ranked: Vec<(u8, usize, usize, &str, usize)> = self
            .lowered
            .iter()
            .zip(files)
            .enumerate()
            .filter(|(_, (_, path))| nameable(path))
            .filter_map(|(at, ((lower, name), path))| {
                let rank = match_rank(&lower[*name..], lower, &typed)?;
                let depth = path.matches('/').count();
                Some((rank, depth, path.chars().count(), path.as_str(), at))
            })
            .collect();
        ranked.sort_unstable();
        ranked.into_iter().take(limit).map(|(.., at)| at).collect()
    }
}

/// How well a file named `name`, at `path`, both lowercased, matches `typed`:
/// its name starting with it, holding it, or its directories holding it.
fn match_rank(name: &str, path: &str, typed: &str) -> Option<u8> {
    if name.starts_with(typed) {
        Some(0)
    } else if name.contains(typed) {
        Some(1)
    } else if path.contains(typed) {
        Some(2)
    } else {
        None
    }
}

/// Up to `limit` of `files` that `typed` could name, the likeliest first,
/// ranked from scratch: the plain statement of the ranking, which [`Files`]
/// is held to agree with.
///
/// A file matches when its path holds what was typed, ignoring case, and
/// can be named at all ([`nameable`]). A file
/// whose name starts with it comes first, then one whose name holds it, then
/// one whose directories do; within each, the shallower file and then the
/// shorter path first, since the operator reaching for a deep file keeps
/// typing.
#[cfg(test)]
pub(crate) fn candidates<'a>(files: &'a [String], typed: &str, limit: usize) -> Vec<&'a str> {
    let typed = typed.to_lowercase();
    let mut ranked: Vec<(u8, usize, usize, &str)> = files
        .iter()
        .filter(|path| nameable(path))
        .filter_map(|path| {
            let lower = path.to_lowercase();
            let name = lower.rsplit('/').next().unwrap_or(&lower);
            let rank = match_rank(name, &lower, &typed)?;
            let depth = path.matches('/').count();
            Some((rank, depth, path.chars().count(), path.as_str()))
        })
        .collect();
    ranked.sort_unstable();
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, _, _, path)| path)
        .collect()
}

/// Whether the CLI reads a file mention anywhere in `text`: an `@` at its
/// start or after a character JavaScript's `\s` matches or one of the four
/// full-width marks the CLI adds to it, written out here — `\s` from the
/// ECMAScript list: the tab, the line feed, the vertical tab, the form feed,
/// the carriage return, the space, U+00A0, U+1680, U+2000 to U+200A, U+2028,
/// U+2029, U+202F, U+205F, U+3000 and U+FEFF — rather than from what
/// [`defused`] treats as opening one, so the two cannot agree by sharing a
/// mistake.
#[cfg(test)]
pub(crate) fn reads_a_mention(text: &str) -> bool {
    const JS_BLANKS: &str =
        "\t\n\u{b}\u{c}\r \u{a0}\u{1680}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";
    const CLI_MARKS: &str = "\u{3002}\u{3001}\u{ff1f}\u{ff01}";
    let opener = |c: char| {
        JS_BLANKS.contains(c) || ('\u{2000}'..='\u{200a}').contains(&c) || CLI_MARKS.contains(c)
    };
    let mut before = None;
    text.chars().any(|c| {
        let opens = c == '@' && before.is_none_or(opener);
        before = Some(c);
        opens
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn an_at_after_anything_the_cli_opens_a_mention_after_is_defused_and_nothing_else_moves() {
        let openers = [
            '\t', '\n', '\u{b}', '\u{c}', '\r', ' ', '\u{a0}', '\u{1680}', '\u{2000}', '\u{2005}',
            '\u{200a}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}', '\u{feff}',
            '\u{3002}', '\u{3001}', '\u{ff1f}', '\u{ff01}',
        ];
        let text: String = openers.iter().map(|opener| format!("{opener}@a")).collect();
        let text = format!("@.env {text} ops@example.com @@x `@y`");
        let out = defused(&text);
        assert!(reads_a_mention(&text));
        assert!(!reads_a_mention(&out), "{out:?}");
        assert_eq!(out.replace(DEFUSER, ""), text, "only the defuser is added");
        assert_eq!(
            out.matches(DEFUSER).count(),
            openers.len() + 2,
            "the first `@`, one after each opener and the `@@`'s first: {out:?}"
        );
        assert_eq!(defused("no mention here"), "no mention here");
    }

    #[test]
    fn an_at_that_begins_a_word_is_a_file_being_named() {
        assert_eq!(
            at_cursor(&lines("look at @src/ma"), (0, 15)),
            Some(Mention {
                row: 0,
                at: 8,
                typed: "src/ma".to_owned(),
                after: String::new(),
            })
        );
        assert_eq!(
            at_cursor(&lines("@"), (0, 1)),
            Some(Mention {
                row: 0,
                at: 0,
                typed: String::new(),
                after: String::new(),
            })
        );
        assert_eq!(
            at_cursor(&lines("first\nthen @x"), (1, 7)).map(|m| (m.row, m.at)),
            Some((1, 5))
        );
    }

    #[test]
    fn an_at_inside_a_word_or_behind_the_cursor_is_not() {
        assert_eq!(at_cursor(&lines("ops@example.com"), (0, 15)), None);
        assert_eq!(at_cursor(&lines("@src done"), (0, 9)), None);
        assert_eq!(at_cursor(&lines("no at here"), (0, 10)), None);
        assert_eq!(
            at_cursor(&lines("@src"), (0, 9)),
            None,
            "a cursor past the end of the line"
        );
    }

    #[test]
    fn columns_count_characters_not_bytes() {
        assert_eq!(
            at_cursor(&lines("café\u{3000}@ünï then"), (0, 9)),
            Some(Mention {
                row: 0,
                at: 5,
                typed: "ünï".to_owned(),
                after: String::new(),
            })
        );
        assert_eq!(
            at_cursor(&lines("@über more"), (0, 3)).map(|m| (m.typed, m.after)),
            Some(("üb".to_owned(), "er".to_owned())),
            "the rest of the word after the cursor is read up to its blank"
        );
        assert_eq!(at_cursor(&lines("@é"), (0, 3)), None, "past the line");
    }

    #[test]
    fn a_file_whose_name_starts_with_what_was_typed_comes_first() {
        let files: Vec<String> = [
            "crates/app/src/ui.rs",
            "docs/build.md",
            "build.rs",
            "crates/build/lib.rs",
            "README.md",
        ]
        .map(str::to_owned)
        .to_vec();

        assert_eq!(
            candidates(&files, "BUILD", 10),
            ["build.rs", "docs/build.md", "crates/build/lib.rs"]
        );
        assert_eq!(candidates(&files, "build", 1), ["build.rs"]);
        assert_eq!(candidates(&files, "nothing", 10), Vec::<&str>::new());
    }

    /// Claude Code reads a mention up to the first blank unless it is
    /// quoted, and its own completion (2.1.285) quotes a path that holds a
    /// space as `@"…"`.
    #[test]
    fn a_path_with_a_space_is_written_quoted_as_the_cli_writes_it() {
        assert_eq!(
            written("dir with space/file name.txt"),
            r#""dir with space/file name.txt""#
        );
        assert_eq!(written("src/main.rs"), "src/main.rs");
    }

    /// Claude Code (2.1.310) reads a bare mention up to the first character
    /// JavaScript's `\s` matches, and then drops every character at its end
    /// that is not an ASCII letter, digit or `_`: bare, `@notes~` names
    /// `notes` and `@docs/café` names `docs/caf`. Quoted, it reads the path
    /// whole.
    #[test]
    fn a_path_the_cli_would_cut_short_bare_is_written_quoted() {
        for path in [
            "notes~",
            "docs/café",
            "draft(1)",
            "dir\tname/file.rs",
            "a\u{a0}b.rs",
            "\u{65e5}\u{3000}\u{8a18}.md",
            "bom\u{feff}.rs",
        ] {
            assert_eq!(written(path), format!("\"{path}\""), "{path:?}");
        }
        for path in ["src/main.rs", "Makefile", "a_b/c_", "v2/x9"] {
            assert_eq!(written(path), path, "{path:?}");
        }
    }

    /// No form of mention carries a line break: the CLI's reads stop at one,
    /// and in the prompt it would start a new line of the message.
    #[test]
    fn a_file_whose_name_holds_a_line_break_is_not_offered() {
        let files: Vec<String> = ["new\nline.txt", "newer.txt", "cr\rname.txt"]
            .map(str::to_owned)
            .to_vec();

        assert_eq!(candidates(&files, "", 10), ["newer.txt"]);
        assert_eq!(Files::new(&files).candidates(&files, "", 10), ["newer.txt"]);
    }

    /// Claude Code (2.1.316) reads every mention, bare or quoted, through
    /// `^([^#]+)(?:#L(\d+)(?:-(\d+))?)?(?:#[^#]*)?$`, the file being the
    /// first group: `@"C#/Program.cs"` names `C`, `@notes#1.md` names
    /// `notes`, and `@"a#L5#b"` names `a` from its fifth line. Where the
    /// pattern does not match, it reads the mention whole.
    #[test]
    fn a_file_the_cli_would_read_up_to_a_hash_is_not_offered() {
        let files: Vec<String> = [
            "C#/Program.cs",
            "notes#1.md",
            "a#L5#b",
            "x#L5-9",
            "#autosave#",
            "#top",
            "a#b#c",
            "a#L5-#b",
            "plain.md",
        ]
        .map(str::to_owned)
        .to_vec();
        let named = ["#autosave#", "#top", "a#L5-#b", "a#b#c", "plain.md"];

        let mut offered = candidates(&files, "", 20);
        offered.sort_unstable();
        assert_eq!(offered, named);
        let mut indexed = Files::new(&files).candidates(&files, "", 20);
        indexed.sort_unstable();
        assert_eq!(indexed, named);
    }

    /// Claude Code (2.1.317) reads a quoted mention through
    /// `(^|[\s。、？！])@"([^"]+)"`, passing over one that ends ` (agent)`,
    /// and a bare one as the blank-free word after the `@`, its end cut back
    /// to an ASCII letter, digit or `_`, passing over one that opens with
    /// `"`. So a file holding a `"` that cannot go bare cannot be named:
    /// `@"say "hi".txt` names `say `, bare `@notes"` names `notes`, and
    /// `@"q".rs` names `q`. Nor can `x (agent)`, which is read as an agent.
    #[test]
    fn a_file_no_mention_would_name_whole_is_not_offered() {
        let files: Vec<String> = [
            "say \"hi\".txt",
            "notes\"",
            "\"q\".rs",
            "\"open.rs",
            "x (agent)",
            "a\"b.rs",
            "plain.md",
        ]
        .map(str::to_owned)
        .to_vec();
        let named = ["a\"b.rs", "plain.md"];

        let mut offered = candidates(&files, "", 20);
        offered.sort_unstable();
        assert_eq!(offered, named);
        let mut indexed = Files::new(&files).candidates(&files, "", 20);
        indexed.sort_unstable();
        assert_eq!(indexed, named);
        assert_eq!(written("a\"b.rs"), "a\"b.rs");
    }

    #[test]
    fn nothing_typed_offers_the_shallowest_files() {
        let files: Vec<String> = ["a/b/c.rs", "top.rs", "a/mid.rs"]
            .map(str::to_owned)
            .to_vec();

        assert_eq!(candidates(&files, "", 2), ["top.rs", "a/mid.rs"]);
    }

    #[test]
    fn the_index_ranks_as_the_plain_ranking_does_and_keeps_its_last_answer() {
        let files: Vec<String> = [
            "src/Main.rs",
            "src/app/main_menu.rs",
            "docs/main/readme.md",
            "tests/domain.rs",
            "README.md",
        ]
        .iter()
        .map(|path| (*path).to_owned())
        .collect();
        let index = Files::new(&files);

        for typed in ["", "main", "MAIN", "ma", "readme", "zzz", "src/"] {
            assert_eq!(
                index.candidates(&files, typed, 3),
                candidates(&files, typed, 3),
                "{typed:?}"
            );
            // Asked again, as a frame with nothing newly typed asks.
            assert_eq!(
                index.candidates(&files, typed, 3),
                candidates(&files, typed, 3)
            );
        }
    }
}
