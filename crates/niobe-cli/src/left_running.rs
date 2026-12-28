// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The processes a shell command of the agent's left running once it ended:
//! `(node sim.ts &)` from a call that came back at once.
//!
//! Each command the CLI runs leads a process group of its own, its first
//! process — niobe's wrapper, or the shell where the wrapper is off — the
//! group's leader. A group that still holds processes once its leader is
//! gone is a command over that left work behind, which neither the backend,
//! which counts the command finished, nor the session's figures say
//! anything of. A command still running leads its group, so its own
//! processes are not listed here: the backend already says it runs, and so
//! does an MCP server's or a language server's leader for as long as it
//! serves.
//!
//! What is listed is what an operator would call the work: a shell that put
//! its children in the background gives way to them, a bare `sleep` is
//! nobody's work, a process under one listed is that one's, and an agent in
//! a process of its own is left to its own row ([`crate::agent_processes`]).
//! A process is listed once it was seen left in two readings running, so a
//! command's children that end a moment after it never flicker a row.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, SystemTime};

use niobe_core::resources::LeftRunning;

use crate::agent_processes::{bounded, described, unescaped};

/// The most listed at once.
const MOST: usize = 64;

/// The programs that are a shell, which give way to their children.
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "fish", "-sh", "-bash", "-zsh",
];

/// A process as the reading lists it: its id, its parent's and its group's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Member {
    pub(crate) pid: u32,
    pub(crate) parent: u32,
    pub(crate) group: u32,
}

/// The processes found left running so far.
#[derive(Debug, Default)]
pub(crate) struct LeftBehind {
    /// The processes the last reading found left, listed or not yet.
    seen: BTreeSet<u32>,
    /// When each listed one started, as first worked out.
    since: BTreeMap<u32, SystemTime>,
}

impl LeftBehind {
    /// The processes left running among `started`, the processes in the
    /// groups the CLI's commands led, the one started first first: `listed`
    /// is every process the reading listed, `printed` what `ps` said of each
    /// of `started` — `pid etime args` a line — `agents` the agents in
    /// processes of their own, and `now` when they were listed.
    pub(crate) fn read(
        &mut self,
        started: &[Member],
        listed: &HashSet<u32>,
        printed: &str,
        agents: &[u32],
        now: SystemTime,
    ) -> Vec<LeftRunning> {
        let lines: HashMap<u32, (Duration, String)> = printed
            .lines()
            .filter_map(described)
            .map(|(pid, elapsed, args)| (pid, (elapsed, unescaped(args))))
            .collect();
        let parents: HashMap<u32, u32> = started
            .iter()
            .map(|member| (member.pid, member.parent))
            .collect();
        let ancestors = |pid: u32| {
            // Bounded by the processes read, so a loop in what `ps` printed
            // cannot hold the reading up.
            std::iter::successors(parents.get(&pid).copied(), |up| parents.get(up).copied())
                .take(parents.len())
                .filter(move |up| *up != pid)
        };
        let agents: HashSet<u32> = agents.iter().copied().collect();
        let left: HashSet<u32> = started
            .iter()
            .filter(|member| !listed.contains(&member.group))
            .map(|member| member.pid)
            .filter(|pid| !agents.contains(pid) && !ancestors(*pid).any(|up| agents.contains(&up)))
            .collect();
        let program = |pid: u32| lines.get(&pid).map(|(_, args)| program_of(args));
        let is_shell = |pid: u32| program(pid).is_some_and(|name| SHELLS.contains(&name.as_str()));
        let has_child_left = |pid: u32| left.iter().any(|other| parents.get(other) == Some(&pid));
        let before = std::mem::take(&mut self.seen);
        self.seen = left.iter().copied().collect();
        let mut rows: Vec<LeftRunning> = left
            .iter()
            .copied()
            .filter(|pid| before.contains(pid))
            .filter(|pid| program(*pid).is_some_and(|name| name != "sleep"))
            .filter(|pid| !(is_shell(*pid) && has_child_left(*pid)))
            .filter(|pid| !ancestors(*pid).any(|up| left.contains(&up) && !is_shell(up)))
            .filter_map(|pid| {
                let (elapsed, args) = lines.get(&pid)?;
                Some(LeftRunning {
                    pid,
                    command: bounded(&named(args)),
                    since: now.checked_sub(*elapsed).unwrap_or(now),
                })
            })
            .collect();
        rows.sort_by_key(|row| (row.since, row.pid));
        rows.truncate(MOST);
        let since = std::mem::take(&mut self.since);
        for row in &mut rows {
            if let Some(first) = since.get(&row.pid) {
                row.since = *first;
            }
        }
        self.since = rows.iter().map(|row| (row.pid, row.since)).collect();
        rows
    }
}

/// The file name of the program `args` runs: `node` for
/// `/usr/local/bin/node sim.ts`.
fn program_of(args: &str) -> String {
    let first = args.split_whitespace().next().unwrap_or_default();
    first.rsplit('/').next().unwrap_or(first).to_owned()
}

/// `args` with its program named by its file name alone, the rest as `ps`
/// gave it, one space between each word.
fn named(args: &str) -> String {
    let mut words = args.split_whitespace();
    let program = words
        .next()
        .map(|first| first.rsplit('/').next().unwrap_or(first));
    program
        .into_iter()
        .chain(words)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(pid: u32, parent: u32, group: u32) -> Member {
        Member { pid, parent, group }
    }

    fn commands(rows: &[LeftRunning]) -> Vec<&str> {
        rows.iter().map(|row| row.command.as_str()).collect()
    }

    /// Three runs a subshell put in the background of a command that came
    /// back at once: the subshell gone, each run reparented, the group's
    /// leader gone. Listed from the second reading that finds them left.
    #[test]
    fn runs_a_command_put_in_the_background_are_listed_once_seen_left_twice() {
        let started = [member(31, 1, 20), member(32, 1, 20), member(33, 1, 20)];
        let printed = "31 01:02 /usr/local/bin/node tools/sim.ts --seed 1\n\
                       32 01:02 /usr/local/bin/node tools/sim.ts --seed 2\n\
                       33 01:01 node tools/sim.ts --seed 3\n";
        let listed: HashSet<u32> = [10, 31, 32, 33].into();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let mut left = LeftBehind::default();

        assert!(left.read(&started, &listed, printed, &[], now).is_empty());
        let rows = left.read(&started, &listed, printed, &[], now);
        assert_eq!(
            commands(&rows),
            [
                "node tools/sim.ts --seed 1",
                "node tools/sim.ts --seed 2",
                "node tools/sim.ts --seed 3"
            ]
        );
        assert_eq!(rows[0].since, now - Duration::from_secs(62));
    }

    /// A command still running leads its group: what it runs is not left.
    #[test]
    fn the_processes_of_a_command_still_running_are_not_left() {
        let started = [member(20, 10, 20), member(21, 20, 20)];
        let printed = "20 00:10 niobe eval\n21 00:09 node server.js\n";
        let listed: HashSet<u32> = [10, 20, 21].into();
        let mut left = LeftBehind::default();
        let now = SystemTime::UNIX_EPOCH;
        left.read(&started, &listed, printed, &[], now);
        assert!(left.read(&started, &listed, printed, &[], now).is_empty());
    }

    /// A shell left waiting on its children gives way to them, a bare
    /// `sleep` is nobody's work, a process under one listed is its, and an
    /// agent in a process of its own is left to its own row.
    #[test]
    fn a_shell_gives_way_to_its_children_and_sleep_and_agents_are_not_listed() {
        let started = [
            member(40, 1, 20),
            member(41, 40, 20),
            member(42, 41, 20),
            member(43, 40, 20),
            member(50, 1, 20),
            member(51, 50, 20),
        ];
        let printed = "40 00:30 /bin/zsh -c -l source snap && eval 'x'\n\
                       41 00:30 cargo watch -x test\n\
                       42 00:05 rustc --edition 2024\n\
                       43 00:30 sleep 600\n\
                       50 00:20 claude -p Review\n\
                       51 00:20 node cli.js\n";
        let listed: HashSet<u32> = [10, 40, 41, 42, 43, 50, 51].into();
        let mut left = LeftBehind::default();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        left.read(&started, &listed, printed, &[50], now);
        let rows = left.read(&started, &listed, printed, &[50], now);
        assert_eq!(commands(&rows), ["cargo watch -x test"]);
    }

    /// One gone between readings is no longer listed, and one still there
    /// keeps the start it was first given.
    #[test]
    fn a_process_that_ended_goes_and_one_that_runs_keeps_its_start() {
        let started = [member(31, 1, 20), member(32, 1, 20)];
        let listed: HashSet<u32> = [31, 32].into();
        let mut left = LeftBehind::default();
        let at = |secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        let printed = "31 00:10 tail -f a\n32 00:10 tail -f b\n";
        left.read(&started, &listed, printed, &[], at(100));
        let first = left.read(&started, &listed, printed, &[], at(100));
        assert_eq!(first.len(), 2);

        let later = left.read(
            &started[..1],
            &[31].into(),
            "31 00:13 tail -f a\n",
            &[],
            at(102),
        );
        assert_eq!(commands(&later), ["tail -f a"]);
        assert_eq!(later[0].since, first[0].since);
    }
}
