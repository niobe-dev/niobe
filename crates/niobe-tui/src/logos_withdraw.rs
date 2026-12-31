// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A decision taken back from the Logos view: `w` puts the question in the
//! panel in place of the part's facets, over the part's decisions, one of
//! them chosen; Enter has Logos withdraw it and Esc keeps it. What Logos did,
//! or why it did not, is said over the facets until the next key.
//!
//! The question names the decision by its record and never by where it stands
//! in the list, so a list read again under it cannot put another decision
//! where the operator chose one: a record the list no longer holds closes the
//! question.

use std::ops::Range;

use ratatui::crossterm::event::KeyCode;
use ratatui::style::Style;
use ratatui::text::Line;

use crate::logos::{Decided, Facets, Whose, Withdrawn};
use crate::logos_facets::{decided_lines, dim, unlisted};
use crate::text;
use crate::theme::Theme;

/// The keys of the question, said where the view says its own.
pub(crate) const KEYS: &str = " ↑↓ another · Enter withdraws it · Esc keeps it · PgUp PgDn scroll ";

/// What is said where the part chosen has no decision to withdraw.
const NOTHING: &str = "No decision is listed here to withdraw.";

/// Where a withdrawal is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Withdrawing {
    #[default]
    No,
    /// The operator is asked about the decision `record` holds.
    Asking {
        /// The part whose decisions are listed.
        part: String,
        record: String,
        /// Whether the list is to show the decision chosen, as it is until it
        /// is scrolled away from it.
        follows: bool,
    },
    /// Logos was asked to withdraw it, and has not said what became of it.
    Sent,
    /// What became of the last, said until the next key.
    Said(String),
}

/// What a key pressed while the operator is asked did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Did {
    /// The question has it, and there is nothing more to do.
    Taken,
    /// The list is to be scrolled by so many rows, up where negative.
    Scrolled(isize),
    /// The operator said to withdraw the decision this record holds.
    Withdraw(String),
}

impl Withdrawing {
    /// Asks about the first of `facets`' decisions, where there is one and no
    /// other withdrawal is under way.
    pub(crate) fn ask(&mut self, facets: Option<&Facets>) {
        if *self == Self::Sent {
            return;
        }
        *self = match facets.and_then(|facets| Some((facets, facets.decisions.first()?))) {
            Some((facets, first)) => Self::Asking {
                part: facets.part.clone(),
                record: first.record.clone(),
                follows: true,
            },
            None => Self::Said(NOTHING.to_owned()),
        };
    }

    /// The decision asked about in `facets`, where it still lists it.
    fn asked<'a>(&self, facets: &'a Facets) -> Option<(usize, &'a Decided)> {
        let Self::Asking { part, record, .. } = self else {
            return None;
        };
        if *part != facets.part {
            return None;
        }
        let mut decisions = facets.decisions.iter().enumerate();
        decisions.find(|(_, decided)| decided.record == *record)
    }

    /// Whether the operator is asked about one of `facets`' decisions.
    pub(crate) fn asks_of(&self, facets: &Facets) -> bool {
        self.asked(facets).is_some()
    }

    /// Handles `code` while the operator is asked about one of `facets`'
    /// decisions; `None` where they are not, and the key is the view's. The
    /// question has every key meanwhile, so none moves the view under it.
    pub(crate) fn on_key(&mut self, code: KeyCode, facets: Option<&Facets>) -> Option<Did> {
        if !matches!(self, Self::Asking { .. }) {
            // What was said last has been read by now.
            if matches!(self, Self::Said(_)) {
                *self = Self::No;
            }
            return None;
        }
        let Some((facets, (at, decided))) =
            facets.and_then(|facets| Some((facets, self.asked(facets)?)))
        else {
            *self = Self::No;
            return None;
        };
        let to = match code {
            KeyCode::Up => at.checked_sub(1),
            KeyCode::Down => at.checked_add(1),
            KeyCode::PageUp => return Some(self.scrolled(-5)),
            KeyCode::PageDown => return Some(self.scrolled(5)),
            KeyCode::Enter => {
                *self = Self::Sent;
                return Some(Did::Withdraw(decided.record.clone()));
            }
            KeyCode::Esc => {
                *self = Self::No;
                return Some(Did::Taken);
            }
            _ => None,
        };
        if let Some(next) = to.and_then(|to| facets.decisions.get(to)) {
            *self = Self::Asking {
                part: facets.part.clone(),
                record: next.record.clone(),
                follows: true,
            };
        }
        Some(Did::Taken)
    }

    fn scrolled(&mut self, by: isize) -> Did {
        if let Self::Asking { follows, .. } = self {
            *follows = false;
        }
        Did::Scrolled(by)
    }

    /// Takes in what became of the decision sent to be withdrawn.
    pub(crate) fn answered(&mut self, done: Result<Withdrawn, String>) {
        *self = Self::Said(match done {
            Ok(done) => {
                let mut said = "Withdrawn".to_owned();
                for one in &done.said {
                    said.push_str(": ");
                    said.push_str(one);
                }
                said.push('.');
                if done.stands_again {
                    said.push_str(" The decision it had superseded stands again.");
                }
                said
            }
            Err(why) => why,
        });
    }

    /// What is said of the last withdrawal over the panel, `width` cells
    /// wide: that it is under way, or what became of it.
    pub(crate) fn said(&self, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let said = match self {
            Self::No | Self::Asking { .. } => return Vec::new(),
            Self::Sent => "Withdrawing it…",
            Self::Said(said) => said,
        };
        wrapped(said, width, Style::default().fg(theme.warn))
    }

    /// The question as the panel draws it, where it is of one of `facets`'
    /// decisions.
    pub(crate) fn question(
        &self,
        facets: &Facets,
        width: usize,
        theme: &Theme,
    ) -> Option<Question> {
        let (chosen, decided) = self.asked(facets)?;
        let mut list = Vec::new();
        let mut rows = 0..0;
        for (at, one) in facets.decisions.iter().enumerate() {
            let from = list.len();
            decided_lines(&mut list, one, true, width, theme);
            if at == chosen {
                rows = from..list.len();
                for line in &mut list[from..] {
                    *line = marked(line, width, theme);
                }
            }
        }
        list.extend(unlisted(facets, width, theme));
        let mut asked = wrapped("Withdraw it?", width, Style::default().fg(theme.warn));
        for row in text::wrap(becomes(decided), width.max(1)) {
            asked.push(dim(&row, width, theme));
        }
        let follows = matches!(self, Self::Asking { follows: true, .. });
        Some(Question {
            list,
            chosen: follows.then_some(rows),
            asked,
        })
    }
}

/// The question drawn: the decisions, and under them what is asked of the one
/// chosen.
pub(crate) struct Question {
    pub(crate) list: Vec<Line<'static>>,
    /// The rows of the decision chosen, where they are to be on screen.
    pub(crate) chosen: Option<Range<usize>>,
    pub(crate) asked: Vec<Line<'static>>,
}

/// The first row of a list to draw so that `chosen` is in the `rows` there
/// are, moved from `scroll` as little as that takes; its first row where it
/// is longer than they are.
pub(crate) fn showing(scroll: usize, chosen: &Range<usize>, rows: usize) -> usize {
    scroll
        .max(chosen.end.saturating_sub(rows))
        .min(chosen.start)
}

/// `line` as the one chosen, across the whole row.
fn marked(line: &Line<'static>, width: usize, theme: &Theme) -> Line<'static> {
    let words: String = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    Line::styled(
        text::pad(&words, width),
        Style::default().bg(theme.cursor_bg).fg(theme.cursor_fg),
    )
}

/// What withdrawing `decided` does to the file it is kept in, in words said
/// before it is done. A file staged for a commit is told apart only by Logos,
/// as it withdraws it.
const fn becomes(decided: &Decided) -> &'static str {
    match (decided.committed, decided.whose) {
        (true, _) => {
            "A commit holds its file, which is left as it is: a withdrawal is recorded beside it."
        }
        (false, Whose::ThisMachine) => "Its file is on this machine alone, and is deleted.",
        (false, Whose::NotCommitted) => {
            "No commit holds its file, which is deleted, or, where it is staged for one, left as \
             it is with a withdrawal recorded beside it."
        }
        (false, Whose::Yours | Whose::SomeoneElse | Whose::NotKnown) => {
            "No commit holds its file, which is deleted."
        }
    }
}

fn wrapped(words: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    text::wrap(&text::controls_shown(words), width.max(1))
        .into_iter()
        .map(|row| Line::styled(row, style))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logos::Edits;

    fn decided(record: &str) -> Decided {
        Decided {
            record: record.to_owned(),
            what: format!("What {record} holds."),
            why: None,
            by: "a person".to_owned(),
            at: "2026-12-27T07:24:38.196Z".to_owned(),
            whose: Whose::Yours,
            committed: true,
            superseded_by_others: 0,
        }
    }

    fn facets(records: &[&str]) -> Facets {
        Facets {
            part: "src/a.rs".to_owned(),
            kind: "file".to_owned(),
            decisions: records.iter().map(|record| decided(record)).collect(),
            decisions_total: records.len(),
            work: Vec::new(),
            commits_read: 0,
            commits_in_all: 0,
            work_unread: None,
            tokens: Vec::new(),
            tokens_unread: None,
            agents: Edits::default(),
        }
    }

    fn asking(of: &Facets) -> Withdrawing {
        let mut withdrawing = Withdrawing::No;
        withdrawing.ask(Some(of));
        withdrawing
    }

    fn text_of(lines: &[Line<'_>]) -> String {
        let rows = lines.iter().map(|line| {
            let spans = line.spans.iter();
            spans.map(|span| span.content.as_ref()).collect::<String>()
        });
        rows.collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn enter_withdraws_the_decision_the_arrows_chose_and_asks_nothing_more() {
        let listed = facets(&["a", "b", "c"]);
        let mut withdrawing = asking(&listed);

        for code in [KeyCode::Up, KeyCode::Down, KeyCode::Down, KeyCode::Down] {
            assert_eq!(withdrawing.on_key(code, Some(&listed)), Some(Did::Taken));
        }
        assert_eq!(
            withdrawing.on_key(KeyCode::Enter, Some(&listed)),
            Some(Did::Withdraw("c".to_owned())),
            "neither end of the list is stepped past"
        );
        assert_eq!(withdrawing.on_key(KeyCode::Enter, Some(&listed)), None);

        withdrawing.ask(Some(&listed));
        assert_eq!(withdrawing, Withdrawing::Sent, "one at a time");
    }

    #[test]
    fn esc_keeps_the_decision_and_no_other_key_reaches_the_view_meanwhile() {
        let listed = facets(&["a"]);
        let mut withdrawing = asking(&listed);
        for code in [KeyCode::Char('r'), KeyCode::Char('w'), KeyCode::Left] {
            assert_eq!(withdrawing.on_key(code, Some(&listed)), Some(Did::Taken));
        }
        assert_eq!(
            withdrawing.on_key(KeyCode::Esc, Some(&listed)),
            Some(Did::Taken)
        );
        assert_eq!(withdrawing, Withdrawing::No);
        assert_eq!(withdrawing.on_key(KeyCode::Enter, Some(&listed)), None);
    }

    #[test]
    fn a_list_read_again_never_puts_another_decision_under_the_question() {
        let mut withdrawing = asking(&facets(&["a", "b"]));

        let moved = facets(&["new", "a", "b"]);
        assert_eq!(
            withdrawing.clone().on_key(KeyCode::Enter, Some(&moved)),
            Some(Did::Withdraw("a".to_owned()))
        );

        let gone = facets(&["b"]);
        assert_eq!(withdrawing.on_key(KeyCode::Enter, Some(&gone)), None);
        assert_eq!(withdrawing, Withdrawing::No, "the question is closed");
    }

    #[test]
    fn the_question_says_what_becomes_of_the_file_before_it_is_done() {
        let theme = Theme::default();
        for (committed, whose, said) in [
            (true, Whose::Yours, "a withdrawal is recorded beside it"),
            (true, Whose::SomeoneElse, "a withdrawal is recorded"),
            (false, Whose::ThisMachine, "on this machine alone, and is"),
            (
                false,
                Whose::NotCommitted,
                "deleted, or, where it is staged",
            ),
            (false, Whose::NotKnown, "No commit holds its file, which is"),
        ] {
            let mut listed = facets(&["a"]);
            listed.decisions[0].committed = committed;
            listed.decisions[0].whose = whose;
            let question = asking(&listed)
                .question(&listed, 40, &theme)
                .expect("it is asked");
            let asked = text_of(&question.asked);
            assert!(asked.contains(said), "{whose:?}: {asked}");
        }
    }

    #[test]
    fn a_part_with_no_decision_says_there_is_none_to_withdraw() {
        for none in [None, Some(facets(&[]))] {
            let mut withdrawing = Withdrawing::No;
            withdrawing.ask(none.as_ref());
            let said = text_of(&withdrawing.said(60, &Theme::default()));
            assert_eq!(said, NOTHING);
            assert_eq!(withdrawing.on_key(KeyCode::Down, none.as_ref()), None);
            assert_eq!(withdrawing, Withdrawing::No, "said until the next key");
        }
    }

    #[test]
    fn the_decision_chosen_alone_is_drawn_in_the_cursors_colours() {
        let listed = facets(&["a", "b", "c"]);
        let mut withdrawing = asking(&listed);
        withdrawing.on_key(KeyCode::Down, Some(&listed));
        let theme = Theme::default();
        let question = withdrawing
            .question(&listed, 40, &theme)
            .expect("it is asked");
        let marked: Vec<usize> = (0..question.list.len())
            .filter(|at| question.list[*at].style.bg == Some(theme.cursor_bg))
            .collect();
        assert_eq!(marked, [2, 3], "each decision here is two rows");
        assert_eq!(question.chosen, Some(2..4));
    }

    #[test]
    fn what_logos_did_is_said_and_that_an_older_decision_stands_again() {
        let mut withdrawing = Withdrawing::Sent;
        withdrawing.answered(Ok(Withdrawn {
            said: vec!["in no commit, so its file is deleted".to_owned()],
            stands_again: true,
        }));
        assert_eq!(
            text_of(&withdrawing.said(200, &Theme::default())),
            "Withdrawn: in no commit, so its file is deleted. The decision it had superseded \
             stands again."
        );
        withdrawing.answered(Err("Logos did not withdraw it: it is a link".to_owned()));
        assert_eq!(
            text_of(&withdrawing.said(200, &Theme::default())),
            "Logos did not withdraw it: it is a link"
        );
    }

    #[test]
    fn the_list_moves_as_little_as_shows_the_one_chosen() {
        assert_eq!(showing(0, &(2..5), 10), 0, "it shows already");
        assert_eq!(showing(0, &(8..12), 10), 2);
        assert_eq!(showing(9, &(3..5), 10), 3);
        assert_eq!(showing(0, &(4..40), 10), 4, "a long one from its first row");
        assert_eq!(showing(7, &(4..5), 0), 4, "with no room at all");
    }
}
