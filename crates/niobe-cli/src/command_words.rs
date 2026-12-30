// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The words of a shell command, or of a shell script, as a shell reads them:
//! what [`crate::config`] finds in them is what a repository's commands run,
//! and so what the operator is asked to trust. What is dropped here is asked
//! about nowhere, so anything not plainly a comment or a `case`'s pattern is
//! kept.

use std::collections::VecDeque;
use std::iter::Peekable;
use std::str::Chars;

/// The shell's words before a command, and `export`, whose assignments hold
/// for the commands after it.
pub const KEYWORDS: [&str; 14] = [
    "if", "then", "else", "elif", "do", "while", "until", "!", "{", "time", "fi", "done", "}",
    "export",
];

/// The word [`shell_words`] puts where output was redirected.
pub const REDIRECT: &str = ">";

/// The word [`shell_words`] puts where a command ended.
pub const SEPARATOR: &str = ";";

/// The words of the shell command `command` as a shell reads them: split at
/// unquoted blanks and the characters that end a command or start a
/// redirection, with the quotes and escapes that hold a word together taken
/// out, a line continued with a backslash joined, and `$'…'` decoded. A
/// no-break space or a colon is part of a word, as it is to a shell. A
/// string handed to `sh -c` or to `eval` is a command of its own, whose
/// words follow it, two deep, and so is what an unquoted `$(…)`, `` `…` ``,
/// subshell or function body holds. A comment is no word of it, and neither
/// is what a `case` matches its word against ([`Nesting`]).
pub fn shell_words(command: &str) -> Vec<String> {
    nested_words(command, 0)
}

fn nested_words(command: &str, depth: usize) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for word in split_words(command) {
        let nested = depth < 2 && words.last().is_some_and(|last| runs_next(last.as_str()));
        let inner = nested.then(|| nested_words(&word, depth + 1));
        words.push(word);
        if let Some(inner) = inner {
            words.push(SEPARATOR.to_owned());
            words.extend(inner);
        }
    }
    words
}

/// Whether the word `word` makes the next one a command of its own: `eval`,
/// or a shell's `-c` alone or among other one-letter flags, as `-lc` is.
fn runs_next(word: &str) -> bool {
    word == "eval"
        || word.strip_prefix('-').is_some_and(|flags| {
            !flags.starts_with('-')
                && flags.contains('c')
                && flags.chars().all(|c| c.is_ascii_alphabetic())
        })
}

/// What is open around a word of a command: the parentheses, backquotes and
/// `case`s it is inside, innermost last.
///
/// Followed so that a `case`'s patterns are told from its commands. Nothing
/// runs a pattern, and read as a program `*)` was every file in the
/// repository's root: each was asked about whenever it changed, and one that
/// is not text kept the CLI off its settings for good. Only a pattern list
/// written as a shell takes one is left out; at anything else the `case` is
/// given up and its words stay, so text that only looks like one hides no
/// command.
#[derive(Default)]
struct Nesting {
    open: Vec<Open>,
}

/// How deep what is open around a word is followed. No script nests so far,
/// and past it nothing more is opened, which only leaves words in: what is
/// open is looked through again and again, and a script of nothing but
/// parentheses and comments took seconds to read.
const DEEPEST: usize = 128;

/// One thing open around a word ([`Nesting`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    Parenthesis,
    Backquote,
    Case(Arm),
}

/// How far into a `case` a word is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Arm {
    /// Before its `in`, where what it matches is named.
    Subject,
    /// Where an arm's patterns are: the place of the first among the words,
    /// once there is one, and how many groups, `@(a|b)`, are open in it.
    Patterns { first: Option<usize>, groups: usize },
    /// In an arm's commands.
    Commands,
}

impl Arm {
    const PATTERNS: Self = Self::Patterns {
        first: None,
        groups: 0,
    };

    /// Where the `case` stands after the unquoted character `c`, between
    /// `before` and `next`, the patterns it closes taken out of `words`.
    /// `None` where `c` says nothing of the `case`: in an arm's commands, it
    /// is theirs, and anywhere else no `case` holds it.
    fn after(
        self,
        c: char,
        (before, next): (Option<char>, Option<char>),
        words: &mut Vec<String>,
    ) -> Option<Self> {
        match (self, c) {
            // `;;`, `;&` and `;;&` end an arm; zsh's is `;|`.
            (Self::Commands, ';') if matches!(next, Some(';' | '&' | '|')) => Some(Self::PATTERNS),
            (Self::Commands | Self::Subject, _) => None,
            // What is left of the arm before, blank lines and the
            // parenthesis an arm may open with.
            (Self::Patterns { first: None, .. }, ';' | '&' | '|' | '\n' | '(') => Some(self),
            (Self::Patterns { first: None, .. }, _) => None,
            (Self::Patterns { .. }, '|') => Some(self),
            (Self::Patterns { first, groups }, '(')
                if matches!(before, Some('@' | '?' | '*' | '+' | '!')) =>
            {
                Some(Self::Patterns {
                    first,
                    groups: groups.saturating_add(1),
                })
            }
            (
                Self::Patterns {
                    first: Some(first),
                    groups: 0,
                },
                ')',
            ) => {
                words.truncate(first);
                Some(Self::Commands)
            }
            (Self::Patterns { first, groups }, ')') => Some(Self::Patterns {
                first,
                groups: groups.saturating_sub(1),
            }),
            (Self::Patterns { .. }, _) => None,
        }
    }
}

impl Nesting {
    /// Takes in `word`, about to follow `words`; `bare` where none of it was
    /// quoted or escaped, which a keyword never is.
    fn word(&mut self, words: &[String], word: &str, bare: bool) {
        match self.open.last_mut() {
            Some(Open::Case(arm @ Arm::Subject)) => {
                if bare && word == "in" {
                    *arm = Arm::PATTERNS;
                }
            }
            Some(Open::Case(Arm::Patterns { first: Some(_), .. })) => {}
            Some(Open::Case(Arm::Patterns { first, .. })) => {
                if bare && word == "esac" {
                    self.open.pop();
                } else {
                    *first = Some(words.len());
                }
            }
            Some(Open::Case(Arm::Commands)) if bare && word == "esac" && opens_a_command(words) => {
                self.open.pop();
            }
            Some(Open::Case(Arm::Commands) | Open::Parenthesis | Open::Backquote) | None => {
                if bare && word == "case" && opens_a_command(words) {
                    self.push(Open::Case(Arm::Subject));
                }
            }
        }
    }

    /// Takes in the unquoted character `c` that ended a word, straight after
    /// `before` and with `next` after it, and takes the patterns an arm
    /// closes with it out of `words`.
    fn delimiter(
        &mut self,
        c: char,
        (before, next): (Option<char>, Option<char>),
        words: &mut Vec<String>,
    ) {
        if matches!(c, ' ' | '\t' | '\r' | '\u{c}') {
            return;
        }
        if let Some(Open::Case(arm)) = self.open.last_mut() {
            match arm.after(c, (before, next), words) {
                Some(next) => {
                    *arm = next;
                    return;
                }
                // `case $(uname) in` is still waiting for its `in`.
                None if *arm == Arm::Subject && matches!(c, '(' | '`') => {}
                None if *arm == Arm::Commands => {}
                None => {
                    self.open.pop();
                }
            }
        }
        self.nest(c);
    }

    /// Opens or closes what the unquoted character `c` does, a `case` left
    /// open inside it closed with it.
    fn nest(&mut self, c: char) {
        let closed = match c {
            '(' => {
                self.push(Open::Parenthesis);
                return;
            }
            ')' => Open::Parenthesis,
            '`' => Open::Backquote,
            _ => return,
        };
        match self.open.iter().rposition(|open| *open == closed) {
            Some(at) => self.open.truncate(at),
            None if closed == Open::Backquote => self.push(closed),
            None => {}
        }
    }

    /// Opens `open`, where it is not past [`DEEPEST`].
    fn push(&mut self, open: Open) {
        if self.open.len() < DEEPEST {
            self.open.push(open);
        }
    }

    /// Whether a backquote is open, which ends a comment inside it, or may
    /// be, past where what is open is followed.
    fn in_backquotes(&self) -> bool {
        self.open.len() >= DEEPEST || self.open.contains(&Open::Backquote)
    }
}

/// Whether the word after `words` is where a shell looks for a keyword: it
/// starts a command.
fn opens_a_command(words: &[String]) -> bool {
    words
        .last()
        .is_none_or(|last| last == SEPARATOR || KEYWORDS.contains(&last.as_str()))
}

/// The here-documents of a command: which are still to come, and whether the
/// line being read is one's text.
///
/// Their text is read for words as code is, since a shell may be handed it
/// and expands `$(…)` in it, but it holds no comment, `case` or quote: `# as
/// of $(./x.sh)` in one runs `./x.sh`, and an apostrophe in one hides
/// nothing.
#[derive(Default)]
struct HereDocuments {
    /// Between a `<<` and the word after it, whether it was `<<-`.
    named_next: Option<bool>,
    /// Those whose text is not over, first to come first.
    pending: VecDeque<HereDocument>,
    /// Whether the line being read is the first one's text.
    reading: bool,
}

/// A here-document whose end is still to come.
struct HereDocument {
    /// The line that ends it.
    end: String,
    /// Whether it was opened with `<<-`, which takes the tabs off its lines.
    tabbed: bool,
}

impl HereDocuments {
    /// Takes in the rest of the redirection a `<` opens, the characters
    /// after it still in `chars`: `<<` and `<<-` open a here-document, and
    /// `<<<` hands over a word.
    fn redirected(&mut self, chars: &mut Peekable<Chars<'_>>) {
        if self.reading || chars.next_if_eq(&'<').is_none() || chars.next_if_eq(&'<').is_some() {
            return;
        }
        self.named_next = Some(chars.next_if_eq(&'-').is_some());
    }

    /// Takes in `word`, which ends the here-document it is the name of.
    fn word(&mut self, word: &str) {
        if let Some(tabbed) = self.named_next.take() {
            self.pending.push_back(HereDocument {
                end: word.to_owned(),
                tabbed,
            });
        }
    }

    /// Takes in the start of a line, all of it still in `chars`: the text of
    /// the first here-document pending, or the line that ends it, which is
    /// taken out of `chars`.
    fn line(&mut self, chars: &mut Peekable<Chars<'_>>) {
        self.reading = !self.pending.is_empty();
        let Some(first) = self.pending.front() else {
            return;
        };
        let mut rest = chars.clone();
        if first.tabbed {
            while rest.next_if_eq(&'\t').is_some() {}
        }
        let ends = first.end.chars().all(|c| rest.next_if_eq(&c).is_some())
            && rest.peek().is_none_or(|&c| c == '\n');
        if ends {
            *chars = rest;
            self.pending.pop_front();
            self.reading = false;
        }
    }
}

/// A command read into its words, one character after another.
#[derive(Default)]
struct Splitter {
    words: Vec<String>,
    /// The word being read.
    word: String,
    /// Whether any of it was quoted or escaped: it is then a word even while
    /// empty, and no keyword.
    quoted: bool,
    /// The quote it is inside, where it is: `'`, `"`, or `$` for `$'…'`.
    quote: Option<char>,
    nesting: Nesting,
    documents: HereDocuments,
}

fn split_words(command: &str) -> Vec<String> {
    let mut splitter = Splitter::default();
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match splitter.quote {
            Some(quote) => splitter.in_quotes(quote, c, &mut chars),
            None => splitter.unquoted(c, &mut chars),
        }
        if c == '\n' && splitter.quote.is_none() {
            splitter.documents.line(&mut chars);
        }
    }
    splitter.end_word();
    splitter.words
}

impl Splitter {
    /// Takes in `c`, inside `quote`, what it escapes still in `chars`.
    fn in_quotes(&mut self, quote: char, c: char, chars: &mut Peekable<Chars<'_>>) {
        match (quote, c) {
            ('$', '\'') => self.quote = None,
            ('$', '\\') => match chars.next() {
                Some('n') => self.word.push('\n'),
                Some('t') => self.word.push('\t'),
                Some(escaped) => self.word.push(escaped),
                None => {}
            },
            (quote, c) if quote != '$' && c == quote => self.quote = None,
            ('"', '\\') => self.escaped(chars),
            (_, c) => self.word.push(c),
        }
    }

    /// Takes in `c`, outside any quote, what follows it still in `chars`.
    fn unquoted(&mut self, c: char, chars: &mut Peekable<Chars<'_>>) {
        match c {
            '\\' => self.escaped(chars),
            '"' | '\'' if self.documents.reading => {}
            '$' if !self.documents.reading && chars.next_if_eq(&'\'').is_some() => {
                self.open_quote('$')
            }
            '"' | '\'' => self.open_quote(c),
            '#' if self.word.is_empty() && !self.quoted && !self.documents.reading => {
                self.comment(chars);
            }
            c if c.is_ascii_whitespace() || ";|&()<>`".contains(c) => self.delimiter(c, chars),
            c => self.word.push(c),
        }
    }

    fn open_quote(&mut self, quote: char) {
        self.quote = Some(quote);
        self.quoted = true;
    }

    /// Takes in what a backslash escapes: one before a line break continues
    /// the line.
    fn escaped(&mut self, chars: &mut Peekable<Chars<'_>>) {
        if let Some(escaped) = chars.next().filter(|&c| c != '\n') {
            self.word.push(escaped);
            self.quoted = true;
        }
    }

    /// Passes over the comment a `#` that starts a word opens, to the end of
    /// its line or of the backquotes it is in. Read as code, the apostrophe
    /// of a "doesn't" hid every command up to the next one.
    fn comment(&self, chars: &mut Peekable<Chars<'_>>) {
        let in_backquotes = self.nesting.in_backquotes();
        while chars
            .next_if(|&c| c != '\n' && !(c == '`' && in_backquotes))
            .is_some()
        {}
    }

    /// Ends the word being read, where there is one.
    fn end_word(&mut self) {
        let word = std::mem::take(&mut self.word);
        let quoted = std::mem::take(&mut self.quoted);
        if word.is_empty() && !quoted {
            return;
        }
        self.documents.word(&word);
        if word.is_empty() {
            return;
        }
        if !self.documents.reading {
            self.nesting.word(&self.words, &word, !quoted);
        }
        self.words.push(word);
    }

    /// Takes in `c`, a character that ends a word, what follows it still in
    /// `chars`.
    fn delimiter(&mut self, c: char, chars: &mut Peekable<Chars<'_>>) {
        let around = (self.word.chars().next_back(), chars.peek().copied());
        self.end_word();
        if !self.documents.reading {
            self.nesting.delimiter(c, around, &mut self.words);
        }
        // A redirection names what the command writes or reads, and a
        // separator ends a command: each is kept as a word of its own
        // that no path is, once however many characters spell it.
        // What `<` names is what the command reads, which `sh < x.sh`
        // runs, so only what `>` names is left out.
        // A parenthesis or a backquote opens or closes a command of
        // its own: `$(./x.sh)` runs `./x.sh`, and so does a
        // function's body, `f() { ./x.sh; }`.
        // `>(./x.sh)` is a process substitution, a command of its own
        // whatever redirection writes to it: `2> >(./x.sh)` runs
        // `./x.sh`.
        let substitution = c == '>' && around.1 == Some('(');
        if substitution && self.words.last().map(String::as_str) == Some(REDIRECT) {
            self.words.pop();
        }
        let marker = match c {
            '>' if substitution => SEPARATOR,
            '>' => REDIRECT,
            ';' | '|' | '&' | '\n' | '(' | ')' | '`' => SEPARATOR,
            '<' => return self.documents.redirected(chars),
            _ => return,
        };
        if self.words.last().map(String::as_str) != Some(marker) {
            self.words.push(marker.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The longest script the config reads.
    const LONGEST: usize = 64 * 1024;

    /// A `case`'s patterns are no words of a command, in any of the ways an
    /// arm is opened and closed, and neither is a comment; what is no
    /// well-formed `case` keeps every word it holds.
    #[test]
    fn a_cases_patterns_and_a_comment_are_no_words_of_a_command() {
        let globs = |text: &str| -> Vec<String> {
            split_words(text)
                .into_iter()
                .filter(|word| word.contains('*'))
                .collect()
        };
        for text in [
            "case $f in *.rs) ;; *) exit ;; esac",
            "case $f\tin\n\n(*.rs | *.c)\ntrue\n;;\n*) esac",
            "case $f in a) true ;& *) true ;;& *.b) true; esac",
            "case $f in @(*.a|+(*.b))*) true ;; *) esac",
            "case $(uname -s) in *) esac",
            "case `uname -s` in *) esac",
            "if true; then case $f in *) esac; fi",
            "x=$(case $f in *) esac)",
            "case $a in b) case $c in *) ;; esac ;; *) esac",
            "case $f in 'a b'*|\"*\") esac",
            "true # ls *",
            "# *\n#*",
            "case $f in # it's *\n # *)\n a) ;; # *)\n *) esac",
        ] {
            assert_eq!(globs(text), [""; 0], "{text}");
        }
        for text in [
            "case $f in * true",
            "case $f in *\n) true",
            "case $f in *; ./x) true",
            "echo case $f in *)",
            "'case' $f in *)",
            "case $f in a) esac; *)",
            "true#*",
            "''#*",
            "\\#*",
            "cat <<E\n# *\nE\n",
            "cat <<E\ncase $f in *) esac\nE\n",
        ] {
            assert_eq!(globs(text).len(), 1, "{text}");
        }
    }

    /// What a shell runs in or after a `case`, a comment or a here-document
    /// is a word where a program stands, and so is what follows text that
    /// only looks like one of them.
    #[test]
    fn what_a_script_runs_around_its_cases_comments_and_documents_is_kept() {
        for script in [
            "case $1 in\n*.rs) ./tools/step.sh ;;\nesac\n",
            "case $1 in (a|b) true ;; (*) ./tools/step.sh; esac\n",
            "case $1 in\na) true ;&\nb) true ;;&\n*)\n./tools/step.sh\nesac\n",
            "case $1 in a) case $2 in *) true ;; esac ;; *) ./tools/step.sh ;; esac\n",
            "case $(uname -s) in Darwin) true ;; esac\n./tools/step.sh\n",
            "case $1 in $(./tools/step.sh)) true ;; esac\n",
            "case $1 in *) true ;; esac; (./tools/step.sh)\n",
            "x=$(case $1 in *) echo a ;; esac)\n(./tools/step.sh)\n",
            "# it doesn't matter\n./tools/step.sh\n",
            "true # it doesn't matter\n./tools/step.sh\n",
            "x=`true # why`; ./tools/step.sh\n",
            "echo a#b; ./tools/step.sh\n",
            "''#; ./tools/step.sh\n",
            "# so: in this; case x in\n./tools/step.sh\n",
            "cat <<E\ncase x in\nE\n./tools/step.sh\n",
            "cat <<E\ncase x in\nE\n(./tools/step.sh)\n",
            "cat <<E\ncase closed\nE\n./tools/step.sh\n",
            "echo case x in; (./tools/step.sh)\n",
            // A `#` in a here-document is its text, which is expanded, and
            // may be a script; its quotes end with it.
            "cat <<E\n# as of $(./tools/step.sh)\nE\n",
            "cat <<-'E' >&2\n\tit's\n\tE\n./tools/step.sh\n",
            "cat <<A <<B\nit's\nA\n# $(./tools/step.sh)\nB\n",
            "sh <<''\n# a\ncase x in\n\n(./tools/step.sh)\n",
            "cat <<<E\n# it's\n./tools/step.sh\n",
            "cat <<E 'a\nE\nb'\nit's\nE\n./tools/step.sh\n",
        ] {
            let words = split_words(script);
            let at = words.iter().position(|word| word == "./tools/step.sh");
            let before = at.map(|at| words[..at].last().map(String::as_str));
            // An arm's command follows the marker its patterns left.
            assert!(
                matches!(before, Some(None | Some(SEPARATOR))),
                "{script}: {words:?}"
            );
        }
    }

    /// What is open around a word is looked through at a comment and at each
    /// closing parenthesis, so a script as long as one may be that only opens
    /// things is still read at once.
    #[test]
    fn a_script_nested_as_deep_as_it_is_long_is_read_at_once() {
        let filled = |open: &str, then: &str| {
            let half = LONGEST / 2;
            open.repeat(half / open.len()) + &then.repeat(half / then.len())
        };
        for text in [
            filled("(", "#\n"),
            filled("case x in a) ", ")"),
            filled("case x in a) `", "#\n"),
            filled("<<a ", "\na"),
        ] {
            let took = |_| {
                let started = std::time::Instant::now();
                split_words(&text);
                started.elapsed()
            };
            let fastest = (0..3).map(took).min().expect("three readings");
            assert!(
                fastest < std::time::Duration::from_secs(1),
                "{fastest:?} for {:?}…",
                &text[..14]
            );
        }
    }
    /// Past where nesting is followed, a comment that a backquote may end
    /// still ends there: what follows is run.
    #[test]
    fn a_comment_past_the_deepest_nesting_hides_nothing_after_its_backquotes() {
        let script = "(".repeat(DEEPEST) + "x=`true # why`; ./tools/step.sh";
        let words = split_words(&script);
        assert_eq!(words.last().map(String::as_str), Some("./tools/step.sh"));
    }

    #[test]
    fn a_commands_words_are_split_as_a_shell_splits_them() {
        assert_eq!(
            split_words("sh 'a b' \"c d\" e\\ f $'g$h' i\\\nj"),
            ["sh", "a b", "c d", "e f", "g$h", "ij"]
        );
        assert_eq!(
            shell_words("bash -c 'cd s; ./x.sh'"),
            [
                "bash",
                "-c",
                "cd s; ./x.sh",
                SEPARATOR,
                "cd",
                "s",
                SEPARATOR,
                "./x.sh"
            ]
        );
    }
}
