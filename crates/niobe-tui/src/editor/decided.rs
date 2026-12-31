// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What Logos holds about the files the Editor shows: the lines of each
//! open file a decision stands on, marked in the gutter and carried through
//! the edits made since, and the card of the part under the cursor.
//!
//! Both are asked of Logos off the draw path and answered on a later tick.
//! A file's marks are asked for as it is read and again once a save is
//! written, since Logos reads the file on disk; an answer for a file with
//! edits not saved is passed over, as the lines of the last commit are,
//! since its lines are not the ones Logos read. Where Logos cannot be asked
//! — not installed — nothing is asked or drawn, and the Editor says so once.

use std::collections::HashMap;

use crate::logos::{Answer, Asked, Facets, FileMarks};

use super::marks::Moved;

/// A line a decision stands on: where a part with decisions starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineMark {
    /// The line, counted from 0.
    pub(crate) line: usize,
    /// Whether every decision on every part starting there may be someone
    /// else's, which speaks for nobody here and is drawn apart.
    pub(crate) theirs: bool,
}

/// The card of the part under the cursor, open beside the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Card {
    /// What it was asked by: `<path>:<line>`, the line counted from 1.
    pub(crate) asked: String,
    /// Logos' answer, once it came.
    pub(crate) read: Option<Result<Facets, String>>,
    /// Whether every decision is listed, rather than the newest few.
    pub(crate) all: bool,
    /// How far it is scrolled.
    pub(crate) scroll: usize,
}

/// What Logos holds about the files the Editor shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Decided {
    /// Each open file's marks, by path, sorted by line.
    marks: HashMap<String, Vec<LineMark>>,
    /// What to ask Logos since the loop last asked.
    wanted: Vec<Asked>,
    /// Why Logos cannot be asked here, where it cannot.
    absent: Option<String>,
    /// Whether the Editor has said once that it cannot.
    said_absent: bool,
    /// The card open, while one is.
    card: Option<Card>,
}

impl Decided {
    /// Says why Logos cannot be asked here, or that it can.
    pub(crate) fn set_absent(&mut self, absent: Option<String>) {
        self.absent = absent;
    }

    /// Asks for the marks of the file at `path`, as the disk holds it now,
    /// where Logos can be asked.
    pub(crate) fn want_marks(&mut self, path: &str) {
        if self.absent.is_none() {
            self.wanted.push(Asked::Marks(path.to_owned()));
        }
    }

    /// The words that say why no decision is marked, the first time this is
    /// asked while Logos cannot be asked, and nothing after.
    pub(crate) fn absent_said(&mut self) -> Option<String> {
        let why = self.absent.as_ref().filter(|_| !self.said_absent)?;
        self.said_absent = true;
        Some(format!("No decisions are marked: {why}"))
    }

    /// What the loop is to ask Logos since it last asked.
    pub(crate) fn take_asks(&mut self) -> Vec<Asked> {
        std::mem::take(&mut self.wanted)
    }

    /// Takes in `answer` where it is the Editor's — the marks of a file, or
    /// the card asked — and hands it back otherwise. `clean` says whether a
    /// file is open with no edits unsaved, which alone takes its marks.
    pub(crate) fn answered(
        &mut self,
        answer: Answer,
        clean: impl Fn(&str) -> bool,
    ) -> Option<Answer> {
        match answer {
            Answer::Marks { path, read } => {
                match (read, clean(&path)) {
                    (Ok(marks), true) => {
                        self.marks.insert(path, lines_of(&marks));
                    }
                    (Ok(_), false) => {}
                    // A file Logos does not read has no marks: what it said
                    // is no news for the operator, file after file.
                    (Err(_), _) => {
                        self.marks.remove(&path);
                    }
                }
                None
            }
            Answer::Part { part, read } => match self.card.as_mut() {
                Some(card) if card.asked == part && card.read.is_none() => {
                    card.read = Some(read);
                    None
                }
                Some(_) | None => Some(Answer::Part { part, read }),
            },
            Answer::Withdrawn { .. } => {
                self.read_card_again();
                Some(answer)
            }
            Answer::Structure { .. } | Answer::Level { .. } => Some(answer),
        }
    }

    /// The marks of `path` carried through `moved`, the edits made since.
    pub(crate) fn moved(&mut self, path: &str, moved: &[Moved]) {
        let Some(marks) = self.marks.get_mut(path) else {
            return;
        };
        for edit in moved {
            for mark in marks.iter_mut() {
                mark.line = carried(mark.line, *edit);
            }
        }
        marks.dedup_by(|later, earlier| {
            let same = later.line == earlier.line;
            if same {
                earlier.theirs &= later.theirs;
            }
            same
        });
    }

    /// Where the lines of `path` decisions stand on are now.
    pub(crate) fn marks(&self, path: &str) -> &[LineMark] {
        self.marks.get(path).map_or(&[], Vec::as_slice)
    }

    /// Forgets `path`, which is no longer open.
    pub(crate) fn forget(&mut self, path: &str) {
        self.marks.remove(path);
    }

    /// Opens the card of the narrowest part holding `line` of the file at
    /// `path`, counted from 0, and asks Logos for it; or why it cannot be
    /// asked, in words for the bar.
    pub(crate) fn open_card(&mut self, path: &str, line: usize) -> Result<(), String> {
        if let Some(why) = &self.absent {
            return Err(format!("No card can be read: {why}"));
        }
        let asked = format!("{path}:{}", line.saturating_add(1));
        self.wanted.push(Asked::Part(asked.clone()));
        self.card = Some(Card {
            asked,
            read: None,
            all: false,
            scroll: 0,
        });
        Ok(())
    }

    /// Asks for the card open again, where one is: a decision was taken back,
    /// and it may list it.
    fn read_card_again(&mut self) {
        if let Some(card) = &mut self.card {
            card.read = None;
            self.wanted.push(Asked::Part(card.asked.clone()));
        }
    }

    /// The card open, where one is.
    pub(crate) const fn card(&self) -> Option<&Card> {
        self.card.as_ref()
    }

    /// The card open, to scroll it or list every decision.
    pub(crate) const fn card_mut(&mut self) -> Option<&mut Card> {
        self.card.as_mut()
    }

    /// Closes the card.
    pub(crate) fn close_card(&mut self) {
        self.card = None;
    }
}

/// The lines `marks` start a part on, sorted, two parts starting on one
/// line one mark — someone else's only where both are.
fn lines_of(marks: &FileMarks) -> Vec<LineMark> {
    let mut lines: Vec<LineMark> = marks
        .parts
        .iter()
        .filter(|part| part.standing.decisions > 0)
        .map(|part| LineMark {
            line: part.first.saturating_sub(1),
            theirs: part.standing.all_theirs(),
        })
        .collect();
    lines.sort_by_key(|mark| (mark.line, mark.theirs));
    lines.dedup_by(|later, earlier| later.line == earlier.line);
    lines
}

/// Where `line`, counted from 0, is after `moved`: above the lines it
/// replaced it stays, below them it moves with them, and on one of them it
/// stays where it was, or on the last line put in their place where fewer
/// were. The counts follow [`Moved`]'s: a change inside one line replaces
/// that one line with one.
fn carried(line: usize, moved: Moved) -> usize {
    let replaced = moved.removed.max(1);
    let put = moved.inserted.max(1);
    match line {
        line if line < moved.first => line,
        line if line >= moved.first.saturating_add(replaced) => {
            line.saturating_sub(replaced).saturating_add(put)
        }
        line => line.min(moved.first.saturating_add(put).saturating_sub(1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logos::{PartMark, Standing};

    fn part(first: usize, decisions: u64, theirs: u64) -> PartMark {
        PartMark {
            part: format!("part at {first}"),
            first,
            last: first + 2,
            standing: Standing {
                decisions,
                rules: 0,
                theirs,
            },
        }
    }

    fn file(parts: Vec<PartMark>) -> FileMarks {
        FileMarks {
            parts,
            ..FileMarks::default()
        }
    }

    fn marks_of(decided: &mut Decided, parts: Vec<PartMark>) {
        decided.want_marks("a.rs");
        let answer = Answer::Marks {
            path: "a.rs".to_owned(),
            read: Ok(file(parts)),
        };
        assert_eq!(decided.answered(answer, |_| true), None);
    }

    #[test]
    fn a_files_marks_are_asked_for_and_kept_by_the_first_line_of_each_part() {
        let mut decided = Decided::default();

        marks_of(
            &mut decided,
            vec![part(6, 2, 0), part(1, 1, 1), part(6, 1, 1)],
        );

        assert_eq!(decided.take_asks(), [Asked::Marks("a.rs".to_owned())]);
        assert_eq!(
            decided.marks("a.rs"),
            [
                LineMark {
                    line: 0,
                    theirs: true
                },
                LineMark {
                    line: 5,
                    theirs: false
                },
            ],
            "two parts on line 6 are one mark, the operator's where one is"
        );
    }

    #[test]
    fn a_decision_withdrawn_has_the_card_open_read_again_and_is_the_views_to_say() {
        let withdrawn = || Answer::Withdrawn {
            record: "aa.md".to_owned(),
            done: Err("Logos did not withdraw it".to_owned()),
        };
        let mut decided = Decided::default();
        assert_eq!(
            decided.answered(withdrawn(), |_| true),
            Some(withdrawn()),
            "with no card open"
        );
        assert_eq!(decided.take_asks(), []);

        decided.open_card("a.rs", 2).expect("logos can be asked");
        let card = || Asked::Part("a.rs:3".to_owned());
        assert_eq!(decided.take_asks(), [card()]);
        let _ = decided.answered(
            Answer::Part {
                part: "a.rs:3".to_owned(),
                read: Err("no part".to_owned()),
            },
            |_| true,
        );
        assert_eq!(decided.answered(withdrawn(), |_| true), Some(withdrawn()));
        assert_eq!(decided.take_asks(), [card()]);
        assert_eq!(decided.card().map(|card| card.read.is_none()), Some(true));
    }

    #[test]
    fn marks_for_a_file_with_unsaved_edits_are_passed_over() {
        let mut decided = Decided::default();
        let answer = Answer::Marks {
            path: "a.rs".to_owned(),
            read: Ok(file(vec![part(3, 1, 0)])),
        };

        assert_eq!(decided.answered(answer, |_| false), None);

        assert_eq!(decided.marks("a.rs"), []);
    }

    #[test]
    fn a_mark_moves_with_the_lines_an_edit_put_above_it_and_stays_above_one_below() {
        let mut decided = Decided::default();
        marks_of(&mut decided, vec![part(3, 1, 0), part(10, 1, 0)]);

        decided.moved(
            "a.rs",
            &[Moved {
                first: 5,
                removed: 1,
                inserted: 4,
            }],
        );

        let lines: Vec<usize> = decided.marks("a.rs").iter().map(|mark| mark.line).collect();
        assert_eq!(
            lines,
            [2, 12],
            "line 3 is above the edit; line 10 moved by 3"
        );
    }

    #[test]
    fn a_mark_on_lines_taken_out_lands_on_the_last_line_left_in_their_place() {
        assert_eq!(
            carried(
                7,
                Moved {
                    first: 5,
                    removed: 4,
                    inserted: 1
                }
            ),
            5
        );
        assert_eq!(
            carried(
                9,
                Moved {
                    first: 5,
                    removed: 4,
                    inserted: 1
                }
            ),
            6,
            "the line after the four taken out is the second after the edit"
        );
        assert_eq!(
            carried(
                5,
                Moved {
                    first: 5,
                    removed: 1,
                    inserted: 1
                }
            ),
            5,
            "typing inside the line leaves its mark on it"
        );
    }

    #[test]
    fn two_marks_an_edit_brings_onto_one_line_are_one() {
        let mut decided = Decided::default();
        marks_of(&mut decided, vec![part(3, 1, 1), part(5, 1, 0)]);

        decided.moved(
            "a.rs",
            &[Moved {
                first: 2,
                removed: 3,
                inserted: 1,
            }],
        );

        assert_eq!(
            decided.marks("a.rs"),
            [LineMark {
                line: 2,
                theirs: false
            }]
        );
    }

    #[test]
    fn where_logos_cannot_be_asked_nothing_is_asked_and_it_is_said_once() {
        let mut decided = Decided::default();
        decided.set_absent(Some("Logos is not installed.".to_owned()));

        decided.want_marks("a.rs");
        let first = decided.absent_said();
        let second = decided.absent_said();

        assert_eq!(
            first.as_deref(),
            Some("No decisions are marked: Logos is not installed.")
        );
        assert_eq!(second, None);
        assert_eq!(decided.take_asks(), []);
        assert!(decided.open_card("a.rs", 0).is_err());
        assert_eq!(decided.card(), None);
    }

    #[test]
    fn the_card_asks_for_the_line_under_the_cursor_and_takes_only_its_own_answer() {
        let mut decided = Decided::default();
        decided
            .open_card("src/a.rs", 41)
            .expect("Logos can be asked");
        assert_eq!(decided.take_asks(), [Asked::Part("src/a.rs:42".to_owned())]);

        let other = Answer::Part {
            part: "src".to_owned(),
            read: Err("not this".to_owned()),
        };
        assert_eq!(
            decided.answered(other.clone(), |_| true),
            Some(other),
            "the Logos view's answer is handed back"
        );
        let own = Answer::Part {
            part: "src/a.rs:42".to_owned(),
            read: Err("Logos stopped".to_owned()),
        };
        assert_eq!(decided.answered(own, |_| true), None);

        assert_eq!(
            decided.card().and_then(|card| card.read.clone()),
            Some(Err("Logos stopped".to_owned()))
        );
    }

    #[test]
    fn a_file_logos_could_not_read_loses_its_marks() {
        let mut decided = Decided::default();
        marks_of(&mut decided, vec![part(3, 1, 0)]);

        let failed = Answer::Marks {
            path: "a.rs".to_owned(),
            read: Err("marks are read for a file logos reads".to_owned()),
        };
        assert_eq!(decided.answered(failed, |_| true), None);

        assert_eq!(decided.marks("a.rs"), []);
    }
}
