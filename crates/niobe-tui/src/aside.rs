// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A side question: `/btw <question>`, put to the backend beside the
//! conversation and answered from it as it stands, while a turn runs or
//! not, without stopping or steering the agent.
//!
//! Neither the question nor the answer becomes part of the conversation:
//! the answer is read in a dialog of its own, and only the operator sends it
//! on, by putting it in the prompt with `p` and sending that. The side
//! questions asked before go with each new one, so it can follow on from
//! them, as the CLI's own `/btw` does.

use niobe_core::event::SideAnswer;

use crate::detail::Tone;

/// The command, typed at the start of a prompt with the question after it.
pub const COMMAND: &str = "btw";

/// What the dialog the answer is read in is titled, by which the shell knows
/// the page open is a side answer's.
pub const TITLE: &str = "Side question";

/// What the bar says to `/btw` typed with no question where none was asked
/// of this conversation yet.
pub const USAGE: &str = "/btw <question> asks the agent a side question without stopping it";

/// What the bar says to a side question asked where there is no backend.
pub const DETACHED: &str = "no backend is attached to answer a side question";

/// What the bar says once an answer comes while its dialog is closed.
pub const ANSWERED: &str = "the side question was answered: /btw shows it";

/// What the dialog says while the answer is still to come.
const ASKING: &str = "Asking. The agent goes on with its work meanwhile.";

/// What the dialog's last line offers.
const KEYS: &str = "p puts the question and answer in the prompt to send on · Esc closes";

/// `/btw` as the list under a `/` offers it beside the backend's commands,
/// with the question it takes after it.
pub(crate) fn command() -> niobe_core::event::SlashCommand {
    niobe_core::event::SlashCommand {
        name: COMMAND.to_owned(),
        description: "Ask the agent a side question without stopping it".to_owned(),
        argument_hint: Some("<question>".to_owned()),
        mid_prompt: false,
    }
}

/// The question `prompt` asks where it is `/btw` and a question; `Some("")`
/// for `/btw` alone; `None` for any other prompt.
pub fn asked(prompt: &str) -> Option<&str> {
    let rest = prompt
        .trim_start()
        .strip_prefix('/')?
        .strip_prefix(COMMAND)?;
    match rest.chars().next() {
        None => Some(""),
        Some(next) if next.is_whitespace() => Some(rest.trim()),
        Some(_) => None,
    }
}

/// The side questions asked with `/btw` of those the fold keeps, oldest
/// first: not the ones the operator asked about a question put to them,
/// which are drawn with that question ([`niobe_core::clarified`]).
fn own(asides: &[(String, SideAnswer)]) -> impl DoubleEndedIterator<Item = &(String, SideAnswer)> {
    asides
        .iter()
        .filter(|(question, _)| niobe_core::clarified(question).is_none())
}

/// The side question asked last with `/btw`, and what became of it.
pub(crate) fn last(asides: &[(String, SideAnswer)]) -> Option<&(String, SideAnswer)> {
    own(asides).next_back()
}

/// The side questions answered before, oldest first, as the backend is
/// handed them to follow on from: those it had no answer for are left out,
/// since there is nothing in them to follow on from.
pub fn history(asides: &[(String, SideAnswer)]) -> Vec<(String, String)> {
    own(asides)
        .filter_map(|(question, answer)| match answer {
            SideAnswer::Said(said) => Some((question.clone(), said.clone())),
            SideAnswer::Unanswered(_) => None,
        })
        .collect()
}

/// The dialog's lines for `question` and its `answer`, `None` while it is
/// still to come.
pub(crate) fn lines(question: &str, answer: Option<&SideAnswer>) -> Vec<Vec<(String, Tone)>> {
    let mut lines = vec![
        vec![
            ("Q  ".to_owned(), Tone::Dim),
            (question.to_owned(), Tone::Strong),
        ],
        Vec::new(),
    ];
    let (text, tone) = match answer {
        Some(SideAnswer::Said(said)) => (said.as_str(), Tone::Plain),
        Some(SideAnswer::Unanswered(why)) => (why.as_str(), Tone::Failed),
        None => (ASKING, Tone::Dim),
    };
    lines.extend(text.lines().map(|line| vec![(line.to_owned(), tone)]));
    lines.push(Vec::new());
    let keys = match answer {
        Some(SideAnswer::Said(_)) => KEYS,
        Some(SideAnswer::Unanswered(_)) | None => "Esc closes",
    };
    lines.push(vec![(keys.to_owned(), Tone::Hint)]);
    lines
}

/// What `p` puts in the prompt for an answered side question: the question
/// and the answer, then an empty line for the operator to say what the
/// agent is to do with them. Nothing is sent until they send it.
pub fn prompt(question: &str, said: &str) -> String {
    format!("Side question: {question}\nAnswer: {said}\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_side_question_is_the_words_after_btw_and_btw_alone_asks_none() {
        assert_eq!(
            asked("/btw which file holds the fold?"),
            Some("which file holds the fold?")
        );
        assert_eq!(asked("  /btw   why?  "), Some("why?"));
        assert_eq!(asked("/btw\nwhy?"), Some("why?"));
        assert_eq!(asked("/btw"), Some(""));
        assert_eq!(asked("/btw   "), Some(""));
        assert_eq!(asked("/btwx why"), None);
        assert_eq!(asked("btw why"), None);
        assert_eq!(asked("why /btw"), None);
    }

    #[test]
    fn only_answered_side_questions_are_handed_on_to_follow_from() {
        let asides = [
            ("a?".to_owned(), SideAnswer::Said("A.".to_owned())),
            (
                "b?".to_owned(),
                SideAnswer::Unanswered("No answer.".to_owned()),
            ),
            ("c?".to_owned(), SideAnswer::Said("C.".to_owned())),
        ];
        assert_eq!(
            history(&asides),
            [
                ("a?".to_owned(), "A.".to_owned()),
                ("c?".to_owned(), "C.".to_owned())
            ]
        );
    }

    #[test]
    fn a_question_about_a_question_put_to_the_operator_is_no_side_question_of_btw() {
        let question = niobe_core::Question {
            header: None,
            text: "Ship it?".to_owned(),
            options: Vec::new(),
            multiple: false,
        };
        let about = niobe_core::clarifying(&question, "Why?");
        let asides = [
            ("a?".to_owned(), SideAnswer::Said("A.".to_owned())),
            (about, SideAnswer::Said("Because.".to_owned())),
        ];
        assert_eq!(history(&asides), [("a?".to_owned(), "A.".to_owned())]);
        assert_eq!(
            last(&asides).map(|(question, _)| question.as_str()),
            Some("a?")
        );
    }

    #[test]
    fn the_dialog_says_the_question_then_the_answer_or_that_it_is_still_coming() {
        let text = |lines: Vec<Vec<(String, Tone)>>| -> Vec<String> {
            lines
                .into_iter()
                .map(|line| line.into_iter().map(|(text, _)| text).collect())
                .collect()
        };
        let said = SideAnswer::Said("In session.rs.\nSee apply.".to_owned());
        assert_eq!(
            text(lines("Where?", Some(&said))),
            ["Q  Where?", "", "In session.rs.", "See apply.", "", KEYS]
        );
        assert_eq!(
            text(lines("Where?", None)),
            ["Q  Where?", "", ASKING, "", "Esc closes"]
        );
        let failed = lines("Where?", Some(&SideAnswer::Unanswered("busy".to_owned())));
        assert_eq!(failed[2], [("busy".to_owned(), Tone::Failed)]);
    }

    #[test]
    fn the_prompt_built_from_an_answer_leaves_a_line_for_what_to_do_with_it() {
        assert_eq!(
            prompt("Where?", "In session.rs."),
            "Side question: Where?\nAnswer: In session.rs.\n\n"
        );
    }
}
