// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The questions an agent puts to the operator in its replies, rather than
//! through the backend's question tool, and the prompt that answers one.
//!
//! A question asked in prose is a line of a reply the turn moves past: the
//! agent goes on with other work, and when it says later that it is still
//! waiting, what it waits on is far up the transcript. So the binary asks
//! the agent to ask with the tool, and to put any question it asks in prose
//! on a line of its own that opens with [`MARKER`], which is read as a
//! decision is ([`crate::decision::marked`]). Such a question is the agent's
//! own account of what it waits on, never a fact Niobe checked.
//!
//! No backend carries an answer to a question asked in prose: the operator
//! answers it in a prompt. [`answer`] writes that prompt and [`answered`]
//! reads it back, the one form both are made by, so the session's fold
//! knows which question a prompt answered, live and read back alike.

/// The word a reply's line opens with to ask the operator something, colon
/// included.
pub const MARKER: &str = "QUESTION:";

/// What opens a prompt that answers a question asked in prose, followed by
/// the question.
const ASKED: &str = "Your question: ";

/// What opens the line after the question, followed by the answer.
const ANSWERED: &str = "My answer: ";

/// What the shell writes before an `@` in words it sends on the operator's
/// behalf, so the backend does not read a file mention there. A question
/// quoted back may carry it; it is no part of the question.
const DEFUSER: char = '\u{200b}';

/// Every question `reply` asks the operator, in the order it asks them.
pub fn questions(reply: &str) -> Vec<String> {
    crate::decision::marked(reply, MARKER)
}

/// The prompt that answers `question` with `answer`, in the operator's
/// words: the question on its line, then the answer.
pub fn answer(question: &str, answer: &str) -> String {
    format!("{ASKED}{question}\n{ANSWERED}{answer}")
}

/// The question `prompt` answers, where it is written as [`answer`] writes
/// one, with every [`DEFUSER`] left out; `None` for any other prompt.
pub fn answered(prompt: &str) -> Option<String> {
    let (question, rest) = prompt.strip_prefix(ASKED)?.split_once('\n')?;
    rest.starts_with(ANSWERED)
        .then(|| question.trim().replace(DEFUSER, ""))
        .filter(|question| !question.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_opening_with_the_marker_is_a_question_and_the_rest_of_the_reply_is_not() {
        let reply = "Fixed the parser.\n\
                     QUESTION: keep the old flag, or drop it (I recommend dropping it)?\n\
                     Moving on to the exporter.";

        assert_eq!(
            questions(reply),
            ["keep the old flag, or drop it (I recommend dropping it)?"]
        );
    }

    #[test]
    fn a_question_is_read_past_markdown_and_never_out_of_code() {
        let reply = "- **QUESTION:** option A, B or C?\n\
                     ```\nQUESTION: not asked, a log line\n```\n\
                     QUESTION:\n";

        assert_eq!(questions(reply), ["option A, B or C?"]);
    }

    #[test]
    fn a_decision_is_no_question_and_a_question_no_decision() {
        let reply = "DECISION: kept the cache\nQUESTION: ship it today?";

        assert_eq!(questions(reply), ["ship it today?"]);
        assert_eq!(crate::decision::decisions(reply), ["kept the cache"]);
    }

    #[test]
    fn the_prompt_an_answer_is_sent_in_is_read_back_as_answering_its_question() {
        let prompt = answer("option A, B or C?", "C, as you recommend");

        assert_eq!(
            prompt,
            "Your question: option A, B or C?\nMy answer: C, as you recommend"
        );
        assert_eq!(answered(&prompt).as_deref(), Some("option A, B or C?"));
    }

    #[test]
    fn an_answer_written_on_several_lines_still_answers_its_question() {
        let prompt = answer("which port?", "8080\nand keep 8443 for TLS");

        assert_eq!(answered(&prompt).as_deref(), Some("which port?"));
    }

    #[test]
    fn a_question_quoted_back_with_its_mentions_defused_is_the_question_asked() {
        let prompt = "Your question: read \u{200b}@notes.md first?\nMy answer: yes";

        assert_eq!(answered(prompt).as_deref(), Some("read @notes.md first?"));
    }

    #[test]
    fn a_prompt_in_any_other_form_answers_nothing() {
        for prompt in [
            "C, please",
            "Your question: which port?",
            "Your question: which port?\nI think 8080",
            "Your question: \nMy answer: yes",
            "about your question: which port?\nMy answer: 8080",
        ] {
            assert_eq!(answered(prompt), None, "{prompt:?}");
        }
    }
}
