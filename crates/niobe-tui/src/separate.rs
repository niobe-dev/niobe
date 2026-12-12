// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The agents at work in processes of their own, as their rows at the foot
//! of the transcript name them: by the program each is, and by its prompt.
//!
//! Such agents are started together more often than not, each on the same
//! instructions with another ending — `You are a playtester. Read brief-1.md`
//! and the same with `brief-2.md` — and a row has room for an opening that
//! says nothing about which is which. So where one's prompt opens as
//! another's does, its row starts at the word the two part at.

use niobe_core::resources::AgentProcess;

use crate::clock::Stamp;

/// What stands for the prompt of an agent whose command line does not hold
/// it.
const NO_PROMPT: &str = "prompt not on its command line";

/// The least two prompts share, in characters, for either to be drawn
/// without it: less, and it costs a row little.
const SHARED_LEAST: usize = 16;

/// One agent at work in a process of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Separate {
    /// The program it is, which its row is tagged with.
    pub(crate) tag: String,
    /// What it was asked, from where that tells it from the others.
    pub(crate) task: String,
    /// The model its command line asked for, where it named one.
    pub(crate) model: Option<String>,
    /// When it started.
    pub(crate) since: Stamp,
}

/// `agents` as their rows name them, in the order given.
pub(crate) fn listed(agents: &[AgentProcess]) -> Vec<Separate> {
    let prompts: Vec<&str> = agents
        .iter()
        .map(|agent| agent.task.as_deref().unwrap_or(NO_PROMPT))
        .collect();
    agents
        .iter()
        .zip(&prompts)
        .map(|(agent, prompt)| Separate {
            tag: agent.program.clone(),
            task: told_apart(prompt, &prompts),
            model: agent.model.clone(),
            since: Stamp::new(agent.since, None),
        })
        .collect()
}

/// `prompt` from the word it parts at from the one of `all` most like it,
/// after a `…`, or whole where it shares too little with any.
fn told_apart(prompt: &str, all: &[&str]) -> String {
    let shared = all
        .iter()
        .filter(|other| **other != prompt)
        .map(|other| shared_words(prompt, other))
        .max()
        .unwrap_or(0);
    let (opening, rest) = prompt.split_at(shared);
    match opening.chars().count() >= SHARED_LEAST && !rest.is_empty() {
        true => format!("…{rest}"),
        false => prompt.to_owned(),
    }
}

/// How many bytes of `prompt` it shares with `other`, up to the start of the
/// word they part in.
fn shared_words(prompt: &str, other: &str) -> usize {
    let alike = prompt
        .char_indices()
        .zip(other.chars())
        .find(|((_, one), another)| one != another)
        .map_or(prompt.len().min(other.len()), |((at, _), _)| at);
    prompt
        .get(..alike)
        .and_then(|alike| alike.char_indices().rfind(|(_, c)| c.is_whitespace()))
        .map_or(0, |(at, space)| at + space.len_utf8())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tasks(prompts: &[Option<&str>]) -> Vec<String> {
        let agents: Vec<AgentProcess> = (1..)
            .zip(prompts)
            .map(|(pid, prompt)| AgentProcess {
                pid,
                program: "claude".to_owned(),
                task: prompt.map(str::to_owned),
                model: None,
                since: std::time::UNIX_EPOCH,
            })
            .collect();
        listed(&agents)
            .into_iter()
            .map(|agent| agent.task)
            .collect()
    }

    #[test]
    fn prompts_that_open_alike_are_drawn_from_where_they_part() {
        assert_eq!(
            tasks(&[
                Some("You are a playtester. Read /tmp/brief-1.md and play."),
                Some("You are a playtester. Read /tmp/brief-2.md and play."),
                Some("Review the fetcher."),
            ]),
            [
                "…/tmp/brief-1.md and play.",
                "…/tmp/brief-2.md and play.",
                "Review the fetcher.",
            ]
        );
    }

    #[test]
    fn a_short_opening_two_prompts_share_is_kept() {
        assert_eq!(
            tasks(&[Some("Review the fetcher."), Some("Review the cache.")]),
            ["Review the fetcher.", "Review the cache."]
        );
    }

    #[test]
    fn prompts_alike_to_the_last_word_are_whole() {
        let prompt = "You are a playtester. Play the game.";
        assert_eq!(tasks(&[Some(prompt), Some(prompt)]), [prompt, prompt]);
    }

    #[test]
    fn a_prompt_another_goes_on_from_is_drawn_from_its_last_word() {
        assert_eq!(
            tasks(&[
                Some("Play the whole game, twice"),
                Some("Play the whole game, twice and report"),
            ]),
            ["…twice", "…twice and report"]
        );
    }

    /// The space between the words is three bytes wide and so is each
    /// character, and the cut falls on one.
    #[test]
    fn a_prompt_is_cut_at_a_whole_character_whatever_its_width() {
        let opening = "漢字漢字漢字漢字漢字漢字漢字漢字漢字\u{3000}";
        assert_eq!(
            tasks(&[
                Some(&format!("{opening}試験")),
                Some(&format!("{opening}試合")),
            ]),
            ["…試験", "…試合"]
        );
    }

    #[test]
    fn an_agent_whose_prompt_is_elsewhere_says_so() {
        assert_eq!(tasks(&[None, None]), [NO_PROMPT, NO_PROMPT]);
    }
}
