// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The sub-agents a session spawned, and which call the CLI reports each
//! one's work under.
//!
//! The CLI knows an agent by a task id of its own and reports it by the call
//! that set it to work: its steps and its end name that call. The first is
//! the call that spawned it, which is the id the agent goes by here. A
//! message sent to an agent that has finished sets it to work again, and the
//! CLI then reports it under the call that sent the message — a
//! `system`/`task_started` joins the two by the task id — while the agent's
//! own messages go on naming the call that spawned it. Read by the call
//! alone, an agent at work again is one nothing was ever heard of.

use std::collections::BTreeMap;

use niobe_core::event::{AgentId, Event};

/// What a sub-agent was spawned as, which is said again whenever it is set
/// to work again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Spawned {
    pub(crate) parent: Option<AgentId>,
    pub(crate) kind: Option<String>,
    pub(crate) label: String,
}

impl Spawned {
    /// The event that says the agent spawned by call `id` is at work.
    pub(crate) fn event(&self, id: &str) -> Event {
        Event::AgentSpawn {
            id: AgentId::new(id.to_owned()),
            parent: self.parent.clone(),
            kind: self.kind.clone(),
            label: self.label.clone(),
        }
    }
}

/// One sub-agent.
#[derive(Debug)]
struct Agent {
    spawned: Spawned,
    /// The call the CLI reports its present work under, or `None` once it
    /// has ended.
    under: Option<String>,
}

/// A sub-agent set to work again whose spawn this process never saw: an
/// earlier process of the session spawned it, and which call did is said
/// only by the agent's own messages.
#[derive(Debug)]
struct Unplaced {
    call: String,
    spawned: Spawned,
}

/// The sub-agents of a session, by the id of the call that spawned each.
#[derive(Debug, Default)]
pub(crate) struct Agents {
    agents: BTreeMap<String, Agent>,
    /// The agent each of the CLI's task ids names.
    tasks: BTreeMap<String, String>,
    /// The agent each call that set one to work again was about, kept past
    /// its end so that the same news read twice sets nothing to work twice.
    again: BTreeMap<String, String>,
    /// The agents set to work again whose spawning call is not known yet, by
    /// the CLI's task id.
    unplaced: BTreeMap<String, Unplaced>,
}

impl Agents {
    /// Notes the agent call `id` spawns, at work from now.
    pub(crate) fn spawn(&mut self, id: &str, spawned: Spawned) {
        self.agents.insert(
            id.to_owned(),
            Agent {
                spawned,
                under: Some(id.to_owned()),
            },
        );
    }

    /// Whether the agent call `id` spawned is at work.
    pub(crate) fn is_running(&self, id: &str) -> bool {
        self.agents
            .get(id)
            .is_some_and(|agent| agent.under.is_some())
    }

    /// The agent call `call` spawned or set to work again, running or not.
    pub(crate) fn of(&self, call: &str) -> Option<&str> {
        self.agents
            .get_key_value(call)
            .map(|(id, _)| id)
            .or_else(|| self.again.get(call))
            .map(String::as_str)
    }

    /// The agent whose present work the CLI reports under `call`: none for
    /// one that has ended, or that has been set to work by another call
    /// since, whose end a notification of the first read again is not.
    pub(crate) fn at_work_under(&self, call: &str) -> Option<&str> {
        self.of(call).filter(|id| {
            self.agents
                .get(*id)
                .is_some_and(|agent| agent.under.as_deref() == Some(call))
        })
    }

    /// Notes that the agent call `id` spawned has ended.
    pub(crate) fn end(&mut self, id: &str) {
        if let Some(agent) = self.agents.get_mut(id) {
            agent.under = None;
        }
    }

    /// Takes in that the CLI's task `task` is at work under `call`, where it
    /// is `spawned` as far as the CLI says: the launch of an agent already
    /// known by that call, or a finished one set to work again, whose id is
    /// handed back.
    pub(crate) fn at_work(&mut self, task: &str, call: &str, spawned: Spawned) -> Option<String> {
        if self.agents.contains_key(call) {
            self.tasks
                .entry(task.to_owned())
                .or_insert_with(|| call.to_owned());
            return None;
        }
        if self.again.contains_key(call) {
            return None;
        }
        let Some(id) = self.tasks.get(task).cloned() else {
            self.unplaced.insert(
                task.to_owned(),
                Unplaced {
                    call: call.to_owned(),
                    spawned,
                },
            );
            return None;
        };
        self.set_to_work(&id, call)
    }

    /// Takes in a message of the agent the CLI calls `task`, which names the
    /// call `id` that spawned it: where it was set to work again before its
    /// spawning call was known, it is known from here, and its id is handed
    /// back.
    pub(crate) fn heard(&mut self, task: &str, id: &str) -> Option<String> {
        let Unplaced { call, spawned } = self.unplaced.remove(task)?;
        // Reported under the call its messages name, it is an agent at work
        // for the first time, and no call to the agent tool spawned it.
        if call == id {
            return None;
        }
        self.tasks.insert(task.to_owned(), id.to_owned());
        self.agents.entry(id.to_owned()).or_insert(Agent {
            spawned,
            under: None,
        });
        self.set_to_work(id, &call)
    }

    /// Puts the agent `id` to work under `call`, handing its id back where it
    /// had ended.
    fn set_to_work(&mut self, id: &str, call: &str) -> Option<String> {
        self.again.insert(call.to_owned(), id.to_owned());
        let agent = self.agents.get_mut(id)?;
        let ended = agent.under.is_none();
        agent.under = Some(call.to_owned());
        ended.then(|| id.to_owned())
    }

    /// The agent the CLI's task `task` is, by the call that spawned it,
    /// where its start was seen.
    pub(crate) fn by_task(&self, task: &str) -> Option<&str> {
        self.tasks.get(task).map(String::as_str)
    }

    /// What the agent call `id` spawned was spawned as.
    pub(crate) fn spawned(&self, id: &str) -> Option<&Spawned> {
        self.agents.get(id).map(|agent| &agent.spawned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(label: &str) -> Spawned {
        Spawned {
            label: label.to_owned(),
            ..Spawned::default()
        }
    }

    /// An agent spawned by call `a`, launched as task `t`, that has ended.
    fn finished() -> Agents {
        let mut agents = Agents::default();
        agents.spawn("a", named("review"));
        assert_eq!(agents.at_work("t", "a", Spawned::default()), None);
        agents.end("a");
        agents
    }

    #[test]
    fn a_finished_agent_is_at_work_again_under_the_call_that_messaged_it() {
        let mut agents = finished();
        assert!(!agents.is_running("a"));

        assert_eq!(
            agents.at_work("t", "m", Spawned::default()).as_deref(),
            Some("a")
        );

        assert!(agents.is_running("a"));
        assert_eq!(agents.at_work_under("m"), Some("a"));
        assert_eq!(agents.spawned("a"), Some(&named("review")));
    }

    #[test]
    fn an_end_of_its_first_work_read_again_is_not_the_end_of_its_second() {
        let mut agents = finished();
        agents.at_work("t", "m", Spawned::default());
        assert_eq!(agents.at_work_under("a"), None);
        assert_eq!(agents.of("a"), Some("a"), "it is still that agent's call");
    }

    #[test]
    fn the_message_read_again_after_its_work_ended_sets_nothing_to_work() {
        let mut agents = finished();
        agents.at_work("t", "m", Spawned::default());
        agents.end("a");
        assert_eq!(agents.at_work("t", "m", Spawned::default()), None);
        assert!(!agents.is_running("a"));
    }

    #[test]
    fn an_agent_nobody_saw_spawned_is_placed_by_its_own_first_message() {
        let mut agents = Agents::default();
        assert_eq!(agents.at_work("t", "m", named("review")), None);
        assert_eq!(agents.at_work_under("m"), None, "whose work it is, not yet");

        assert_eq!(agents.heard("t", "a").as_deref(), Some("a"));
        assert_eq!(agents.heard("t", "a"), None, "placed once");
        assert_eq!(agents.at_work_under("m"), Some("a"));
        assert_eq!(agents.spawned("a"), Some(&named("review")));
    }

    #[test]
    fn work_reported_under_the_call_its_messages_name_is_no_agent_at_work_again() {
        let mut agents = Agents::default();
        agents.at_work("t", "skill", named("a forked skill"));
        assert_eq!(agents.heard("t", "skill"), None);
        assert_eq!(agents.of("skill"), None);
    }
}
