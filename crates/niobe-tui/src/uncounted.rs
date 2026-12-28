// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The agents the session's work started in processes of their own — a
//! `claude -p`, a `codex exec`, a `niobe -p` one of its shell commands ran —
//! which bill the account while none of their tokens cross the session's
//! stream, so the Usage pane's figures leave them out.
//!
//! Each is seen at the foot of the transcript only while it runs. Kept here,
//! counted by its program and the model its command line named, each once by
//! its process id and the moment it started, the pane can say what its total
//! does not hold after they end, rather than leave it out silently.

use std::collections::{BTreeMap, HashSet};
use std::time::SystemTime;

use niobe_core::resources::AgentProcess;

/// The most processes told apart by their ids: past it a process not seen
/// before is not counted, and the counts read as at least what they say.
const REMEMBERED: usize = 100_000;

/// The agent processes seen since the conversation began.
#[derive(Debug, Default)]
pub(crate) struct Uncounted {
    /// Each process seen, by its id and when it started, since an id is used
    /// again once its process ends.
    seen: HashSet<(u32, SystemTime)>,
    /// How many of them there were of each program and model.
    kinds: BTreeMap<Kind, u64>,
    /// Whether a process went uncounted for [`REMEMBERED`].
    floor: bool,
}

/// What an agent process is counted under.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Kind {
    /// The program it is: `claude`, `codex`, `niobe`.
    pub(crate) program: String,
    /// The model its command line named, where it named one.
    pub(crate) model: Option<String>,
}

impl Uncounted {
    /// Counts each of `agents`, the processes at work now, not seen before.
    pub(crate) fn saw(&mut self, agents: &[AgentProcess]) {
        for agent in agents {
            let id = (agent.pid, agent.since);
            if self.seen.contains(&id) {
                continue;
            }
            if self.seen.len() >= REMEMBERED {
                self.floor = true;
                continue;
            }
            self.seen.insert(id);
            let kind = Kind {
                program: agent.program.clone(),
                model: agent.model.clone(),
            };
            let count = self.kinds.entry(kind).or_insert(0);
            *count = count.saturating_add(1);
        }
    }

    /// Starts counting for a new conversation: what ran in the one before is
    /// its spend, and a process still at work is not counted again.
    pub(crate) fn start_over(&mut self) {
        self.kinds.clear();
        self.floor = false;
    }

    /// Each program and model with how many processes of it were seen, the
    /// most first, ties by name.
    pub(crate) fn kinds(&self) -> Vec<(&Kind, u64)> {
        let mut kinds: Vec<(&Kind, u64)> = self
            .kinds
            .iter()
            .map(|(kind, count)| (kind, *count))
            .collect();
        kinds.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        kinds
    }

    /// Whether some process was not counted, so the counts are a floor.
    pub(crate) fn floor(&self) -> bool {
        self.floor
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn agent(pid: u32, started: u64, program: &str, model: Option<&str>) -> AgentProcess {
        AgentProcess {
            pid,
            program: program.to_owned(),
            task: None,
            model: model.map(str::to_owned),
            since: SystemTime::UNIX_EPOCH + Duration::from_secs(started),
        }
    }

    fn counted(uncounted: &Uncounted) -> Vec<(String, Option<String>, u64)> {
        uncounted
            .kinds()
            .into_iter()
            .map(|(kind, count)| (kind.program.clone(), kind.model.clone(), count))
            .collect()
    }

    #[test]
    fn each_process_is_counted_once_however_many_readings_see_it() {
        let mut uncounted = Uncounted::default();
        let first = agent(10, 1, "niobe", Some("sonnet"));
        let second = agent(11, 2, "niobe", Some("sonnet"));
        uncounted.saw(std::slice::from_ref(&first));
        uncounted.saw(&[first, second.clone()]);
        uncounted.saw(&[second]);
        uncounted.saw(&[agent(12, 3, "claude", None)]);
        assert_eq!(
            counted(&uncounted),
            [
                ("niobe".to_owned(), Some("sonnet".to_owned()), 2),
                ("claude".to_owned(), None, 1),
            ]
        );
        assert!(!uncounted.floor());
    }

    #[test]
    fn an_id_used_again_by_a_later_process_counts_it() {
        let mut uncounted = Uncounted::default();
        uncounted.saw(&[agent(10, 1, "codex", None)]);
        uncounted.saw(&[agent(10, 9, "codex", None)]);
        assert_eq!(counted(&uncounted), [("codex".to_owned(), None, 2)]);
    }

    #[test]
    fn a_new_conversation_counts_none_of_the_last_ones_processes() {
        let mut uncounted = Uncounted::default();
        let running = agent(10, 1, "niobe", None);
        uncounted.saw(std::slice::from_ref(&running));
        uncounted.start_over();
        uncounted.saw(&[running, agent(11, 2, "niobe", None)]);
        assert_eq!(counted(&uncounted), [("niobe".to_owned(), None, 1)]);
    }

    #[test]
    fn past_the_processes_it_remembers_the_counts_read_as_a_floor() {
        let mut uncounted = Uncounted::default();
        let many: Vec<AgentProcess> = (0..=REMEMBERED as u32)
            .map(|pid| agent(pid, 1, "claude", None))
            .collect();
        uncounted.saw(&many);
        assert_eq!(
            counted(&uncounted),
            [("claude".to_owned(), None, REMEMBERED as u64)]
        );
        assert!(uncounted.floor());
    }
}
