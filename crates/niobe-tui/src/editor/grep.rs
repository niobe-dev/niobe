// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Searching every file of the repository, and replacing what was found.
//!
//! Ctrl+E opens a dialog over the Editor. What is typed is the query, which
//! Enter hands the files seam to search for ([`crate::files::Files::search`])
//! — never on the loop, since a repository of thousands of files takes longer
//! than a frame — and the lines found are listed once the answer is in, a
//! search asked for before the last one passed over. With the query as it was
//! searched, Enter opens the file of the line under the cursor at that line.
//!
//! Tab writes what the query is to be replaced with, and the list then shows
//! each line as it would read. Ctrl+R replaces every occurrence in every file
//! listed, by [`niobe_core::literal`]'s rule, which the list was shown by: each
//! file only where it is still the version it was searched in, so a file the
//! agent changed since is left as the agent left it and said so, and never one
//! open here with edits of its own, which the replacement would be written
//! under. A file open here and written is read again.

use std::collections::HashMap;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::files::{Replace, Replaced, Search, Searched, Version};

use super::buffer::push_capped;
use super::{Editor, Side};

/// Which line of the dialog takes what is typed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Field {
    /// What is searched for.
    #[default]
    Query,
    /// What it is replaced with.
    With,
}

/// The search of the repository, while its dialog is up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Grep {
    query: String,
    with: Option<String>,
    field: Field,
    /// The search asked for last, and the query it was asked with.
    asked: Option<(u64, String)>,
    /// What that search found, once it is in.
    found: Option<Searched>,
    cursor: usize,
}

impl Grep {
    /// What is searched for.
    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    /// What it is replaced with, once Tab asked for a replacement.
    pub(crate) fn with(&self) -> Option<&str> {
        self.with.as_deref()
    }

    /// Which line takes what is typed.
    pub(crate) fn field(&self) -> Field {
        self.field
    }

    /// Whether a search is on its way.
    pub(crate) fn searching(&self) -> bool {
        self.asked.is_some() && self.found.is_none()
    }

    /// What the last search found, where it is in and was for the query as
    /// it stands.
    pub(crate) fn found(&self) -> Option<&Searched> {
        let (_, asked) = self.asked.as_ref()?;
        self.found.as_ref().filter(|_| *asked == self.query)
    }

    /// Which line found the cursor is on.
    pub(crate) fn cursor(&self) -> usize {
        self.cursor
    }

    fn typed_into(&mut self) -> &mut String {
        match self.field {
            Field::Query => &mut self.query,
            Field::With => self.with.get_or_insert_with(String::new),
        }
    }
}

/// A replacement on its way: how many files are still to answer, and what
/// those that have said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Replacing {
    waiting: usize,
    files: usize,
    occurrences: usize,
    refused: Vec<(String, String)>,
}

impl Editor {
    /// Ctrl+E: the dialog that searches the repository, opened afresh.
    pub(super) fn open_grep(&mut self) {
        self.grep = Some(Grep::default());
        self.quick = None;
        self.find = None;
    }

    /// One key while the search's dialog is up. It takes every key, so that
    /// nothing reaches the file behind it.
    pub(super) fn on_grep_key(&mut self, key: KeyEvent) -> bool {
        let Some(grep) = self.grep.as_mut() else {
            return false;
        };
        let rows = grep.found().map_or(0, |found| match &found.matches {
            Ok(matches) => matches.len(),
            Err(_) => 0,
        });
        match key.code {
            KeyCode::Esc => self.grep = None,
            KeyCode::Up => grep.cursor = grep.cursor.saturating_sub(1),
            KeyCode::Down => grep.cursor = (grep.cursor + 1).min(rows.saturating_sub(1)),
            KeyCode::Tab | KeyCode::BackTab => {
                grep.field = match grep.field {
                    Field::Query => {
                        grep.with.get_or_insert_with(String::new);
                        Field::With
                    }
                    Field::With => Field::Query,
                };
            }
            KeyCode::Backspace => {
                grep.typed_into().pop();
            }
            KeyCode::Enter => self.enter_grep(),
            KeyCode::Char('r') if key.modifiers == KeyModifiers::CONTROL => self.replace_found(),
            KeyCode::Char(c) if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => {
                push_capped(grep.typed_into(), c.encode_utf8(&mut [0; 4]));
            }
            _ => {}
        }
        true
    }

    /// What is pasted while the dialog is up: its first line, into the line
    /// that takes what is typed, the bar saying what of the rest was left
    /// out.
    pub(super) fn paste_into_grep(&mut self, pasted: &str) -> bool {
        let Some(grep) = self.grep.as_mut() else {
            return false;
        };
        push_capped(grep.typed_into(), pasted.lines().next().unwrap_or_default());
        self.say_lines_left_out(pasted);
        true
    }

    /// Enter: the query searched for, where it is not what was searched last;
    /// otherwise the line under the cursor opened.
    fn enter_grep(&mut self) {
        let Some(grep) = self.grep.as_mut() else {
            return;
        };
        if grep.query.is_empty() {
            return;
        }
        let searched = grep
            .asked
            .as_ref()
            .is_some_and(|(_, query)| *query == grep.query);
        if !searched {
            self.searched_last = self.searched_last.wrapping_add(1);
            let id = self.searched_last;
            grep.asked = Some((id, grep.query.clone()));
            grep.found = None;
            grep.cursor = 0;
            self.searches.push(Search {
                id,
                query: grep.query.clone(),
            });
            return;
        }
        let Some(Ok(matches)) = grep.found().map(|found| &found.matches) else {
            return;
        };
        let Some(chosen) = matches.get(grep.cursor) else {
            return;
        };
        let (path, line) = (chosen.path.clone(), chosen.line);
        self.grep = None;
        self.open_at(&path, line.saturating_sub(1));
    }

    /// Opens the file at `path` with the cursor at line `line`, counted from
    /// 0: at once where it is read, and once it is otherwise.
    fn open_at(&mut self, path: &str, line: usize) {
        self.open(path);
        self.side = Side::Buffer;
        let read = self
            .buffers
            .get(self.current)
            .is_some_and(|buffer| buffer.path == path && buffer.content().is_some());
        match read {
            true => self.go_to_line(line),
            false => {
                self.lines_on_reading.insert(path.to_owned(), line);
            }
        }
    }

    /// Where the file just read at `path` was asked to open at, put there.
    pub(super) fn go_where_asked(&mut self, path: &str) {
        let Some(line) = self.lines_on_reading.remove(path) else {
            return;
        };
        if let Some(buffer) = self.buffers.iter_mut().find(|buffer| buffer.path == path) {
            buffer.go_to(line);
        }
    }

    /// Ctrl+R: every occurrence of the query in every file found made what
    /// Tab wrote, for the loop to hand the files seam: each file over the
    /// version it was searched in, and none open here with edits unsaved.
    fn replace_found(&mut self) {
        let Some(grep) = self.grep.as_ref() else {
            return;
        };
        let (Some(with), Some(found)) = (grep.with.clone(), grep.found()) else {
            self.said =
                Some("Tab writes what to replace it with, once a search found it".to_owned());
            return;
        };
        let unsaved: Vec<&str> = self.unsaved();
        let mut files: Vec<(String, Version)> = Vec::new();
        let mut refused = Vec::new();
        for (path, version) in &found.files {
            match (version, unsaved.contains(&path.as_str())) {
                (_, true) => refused.push((path.clone(), "it has unsaved edits here".to_owned())),
                (None, false) => refused.push((path.clone(), "it was not read whole".to_owned())),
                (Some(version), false) => files.push((path.clone(), version.clone())),
            }
        }
        let query = grep.query.clone();
        self.replacing = Some(Replacing {
            waiting: files.len(),
            refused,
            ..Replacing::default()
        });
        if files.is_empty() {
            self.finish_replacing();
        } else {
            self.replaces.push(Replace { query, with, files });
            self.said = Some("Replacing…".to_owned());
        }
        self.grep = None;
    }

    /// The searches asked for since the loop last asked.
    pub(crate) fn take_searches(&mut self) -> Vec<Search> {
        std::mem::take(&mut self.searches)
    }

    /// The replacements asked for since the loop last asked.
    pub(crate) fn take_replaces(&mut self) -> Vec<Replace> {
        std::mem::take(&mut self.replaces)
    }

    /// What a search found: listed where it is the last asked for and the
    /// dialog is still up, passed over otherwise.
    pub(crate) fn searched(&mut self, searched: Searched) {
        let Some(grep) = self.grep.as_mut() else {
            return;
        };
        if grep
            .asked
            .as_ref()
            .is_some_and(|(id, _)| *id == searched.id)
        {
            grep.found = Some(searched);
            grep.cursor = 0;
        }
    }

    /// What became of one file of a replacement: a file open here and
    /// written is read again, and once every file has answered the bar says
    /// what was replaced and what was not, and why.
    pub(crate) fn replaced(&mut self, replaced: Replaced) {
        let Some(replacing) = self.replacing.as_mut() else {
            return;
        };
        replacing.waiting = replacing.waiting.saturating_sub(1);
        match replaced.outcome {
            Ok(0) => {}
            Ok(count) => {
                replacing.files += 1;
                replacing.occurrences = replacing.occurrences.saturating_add(count);
                if let Some(buffer) = self.buffer_mut(&replaced.path) {
                    buffer.owe_reread(false);
                }
            }
            Err(why) => replacing.refused.push((replaced.path, why)),
        }
        if self
            .replacing
            .as_ref()
            .is_some_and(|replacing| replacing.waiting == 0)
        {
            self.finish_replacing();
        }
    }

    fn finish_replacing(&mut self) {
        let Some(done) = self.replacing.take() else {
            return;
        };
        let mut said = format!(
            "Replaced {} in {} {}",
            done.occurrences,
            done.files,
            match done.files {
                1 => "file",
                _ => "files",
            }
        );
        let mut refused: HashMap<String, Vec<String>> = HashMap::new();
        for (path, why) in done.refused {
            refused.entry(why).or_default().push(path);
        }
        let mut reasons: Vec<(String, Vec<String>)> = refused.into_iter().collect();
        reasons.sort();
        for (why, paths) in reasons {
            said.push_str(&format!("; not {}: {why}", paths.join(", ")));
        }
        self.said = Some(crate::text::controls_shown(&said).into_owned());
    }
}
