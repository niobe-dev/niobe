// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The agents at work in processes of their own: an agent's command line run
//! by one of the session's shell commands, `claude -p "…"` in the background
//! of a Bash call, rather than by the backend's own agent tool.
//!
//! The backend knows nothing of such an agent but the command that started
//! it, which may have ended minutes ago, and the session would say nothing
//! of it but the loop that waits for it. So it is found where it is: among
//! the processes the session's work is made of, by its command line.
//!
//! What `ps` prints of a command line is its arguments joined by spaces,
//! with nothing saying where one ended, so what is read is a guess made to
//! be right for the way these programs are run: the prompt is the words
//! after `-p`, or the first words no option takes, up to the next option
//! known here. A prompt holding one of those is cut short there, which is
//! what a row shows of it anyway. Nothing is decided on it but what a row
//! says.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, SystemTime};

use niobe_core::resources::AgentProcess;

/// The most agents listed at once.
const MOST: usize = 64;

/// The most of a prompt kept, in bytes: enough to tell apart prompts that
/// share a long opening.
const PROMPT_MOST: usize = 2048;

/// The most of a model's name kept, in characters. A longer word is not one.
const MODEL_MOST: usize = 64;

/// The options that take the word after them, of every program read here.
const VALUED: &[&str] = &[
    "--add-dir",
    "--agent",
    "--agents",
    "--allow",
    "--allowed-tools",
    "--allowedTools",
    "--append-system-prompt",
    "--budget",
    "--cd",
    "--config",
    "--disallowed-tools",
    "--disallowedTools",
    "--effort",
    "--fallback-model",
    "--input-format",
    "--json-schema",
    "--max-budget-usd",
    "--max-turns",
    "--mcp-config",
    "--model",
    "--output-format",
    "--output-last-message",
    "--output-schema",
    "--permission-mode",
    "--plugin-dir",
    "--profile",
    "--resume",
    "--sandbox",
    "--session-id",
    "--setting-sources",
    "--settings",
    "--system-prompt",
    "--terse",
    "--theme",
    "--tools",
    "-C",
    "-m",
    "-o",
    "-r",
    "-s",
];

/// The options that take none.
const BARE: &[&str] = &[
    "--bare",
    "--continue",
    "--dangerously-bypass-approvals-and-sandbox",
    "--dangerously-skip-permissions",
    "--ephemeral",
    "--fork-session",
    "--full-auto",
    "--include-partial-messages",
    "--json",
    "--no-session-persistence",
    "--print",
    "--safe-mode",
    "--skip-git-repo-check",
    "--strict-mcp-config",
    "--verbose",
    "-p",
];

/// What an agent's command line says of it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    program: &'static str,
    task: Option<String>,
    model: Option<String>,
}

/// What the command line `line`, as `ps` prints one, asks of the agent it
/// runs, or `None` where it runs none without a terminal of its own.
fn asked(line: &str) -> Option<Asked> {
    let line = unescaped(line);
    let words: Vec<&str> = line.split_whitespace().collect();
    let (program, words) = program(&words)?;
    let prints = |words: &[&str]| {
        words
            .iter()
            .position(|word| matches!(*word, "-p" | "--print"))
    };
    let (words, after) = match program {
        "codex" => {
            let at = words
                .iter()
                .position(|word| matches!(*word, "exec" | "e"))?;
            (words.get(at + 1..)?, None)
        }
        // Niobe runs each of the agent's commands under itself, the command
        // its one argument, so only one that opens with an option is a
        // command line of its own.
        "niobe" if !words.first().is_some_and(|word| word.starts_with('-')) => return None,
        _ => (words, Some(prints(words)? + 1)),
    };
    let said = after
        .and_then(|at| words.get(at..))
        .and_then(opening_words)
        .or_else(|| first_words(words));
    Some(Asked {
        program,
        task: said.map(|words| bounded(&words.join(" "))),
        model: model(words),
    })
}

/// The agent's program `words` run, and the words after it.
fn program<'w, 'a>(words: &'w [&'a str]) -> Option<(&'static str, &'w [&'a str])> {
    let name = |word: &str| word.rsplit('/').next().unwrap_or(word).to_owned();
    let (first, rest) = words.split_first()?;
    let (script, rest) = match name(first).as_str() {
        "node" | "bun" => {
            let at = rest.iter().position(|word| !word.starts_with('-'))?;
            (*rest.get(at)?, rest.get(at + 1..)?)
        }
        _ => (*first, rest),
    };
    let program = match name(script).as_str() {
        "claude" => "claude",
        "cli.js" if script.contains("claude-code") => "claude",
        "codex" | "codex.js" => "codex",
        "niobe" => "niobe",
        _ => return None,
    };
    Some((program, rest))
}

/// `words` up to the first option, where they open with a word that is none
/// and is not the `-` that says the prompt is on the standard input.
fn opening_words<'w, 'a>(words: &'w [&'a str]) -> Option<&'w [&'a str]> {
    let end = words
        .iter()
        .position(|word| is_option(word))
        .unwrap_or(words.len());
    words.get(..end).filter(|said| !matches!(said, [] | ["-"]))
}

/// The first of `words` no option is or takes, up to the next option.
fn first_words<'w, 'a>(words: &'w [&'a str]) -> Option<&'w [&'a str]> {
    let mut at = 0;
    while let Some(word) = words.get(at) {
        match (is_option(word), word.starts_with("--")) {
            (true, _) => at += 1 + usize::from(VALUED.contains(word)),
            (false, true) => at += 1,
            (false, false) => return opening_words(words.get(at..)?),
        }
    }
    None
}

/// Whether `word` is an option known here, with its value or without.
fn is_option(word: &str) -> bool {
    let name = match word.starts_with("--") {
        true => word.split('=').next().unwrap_or(word),
        false => word,
    };
    VALUED.contains(&name) || BARE.contains(&name)
}

/// The model `words` ask for, where what stands there can be a model's name.
fn model(words: &[&str]) -> Option<String> {
    let named = |word: &str| {
        let plain = |c: char| c.is_ascii_alphanumeric() || "-._:/@[]".contains(c);
        let fits = !word.is_empty() && word.len() <= MODEL_MOST && !word.starts_with('-');
        (fits && word.chars().all(plain)).then(|| word.to_owned())
    };
    words
        .iter()
        .enumerate()
        .find_map(|(at, word)| match (*word, word.strip_prefix("--model=")) {
            (_, Some(model)) => named(model),
            ("--model" | "-m", None) => words.get(at + 1).and_then(|word| named(word)),
            _ => None,
        })
}

/// `line` with the line breaks and tabs macOS's `ps` writes as octal a space
/// each.
pub(crate) fn unescaped(line: &str) -> String {
    ["\\012", "\\011", "\\015"]
        .iter()
        .fold(line.to_owned(), |line, escape| line.replace(escape, " "))
}

/// The first [`PROMPT_MOST`] bytes of `text`, cut at a character.
pub(crate) fn bounded(text: &str) -> String {
    let end = (0..=PROMPT_MOST.min(text.len()))
        .rev()
        .find(|&at| text.is_char_boundary(at))
        .unwrap_or(0);
    text.get(..end).unwrap_or_default().to_owned()
}

/// A line of `ps -o pid=,etime=,args=`: the process, how long it has run
/// and its command line.
pub(crate) fn described(line: &str) -> Option<(u32, Duration, &str)> {
    let (pid, rest) = line.trim_start().split_once(' ')?;
    let (elapsed, args) = rest.trim_start().split_once(' ')?;
    Some((
        pid.parse().ok()?,
        crate::sampler::cpu_time(elapsed)?,
        args.trim(),
    ))
}

/// The agents found so far that are still at work.
#[derive(Debug, Default)]
pub(crate) struct AgentProcesses {
    found: BTreeMap<u32, AgentProcess>,
}

impl AgentProcesses {
    /// The agents among the processes `printed` describes, the one started
    /// first first: `parents` is each listed process's parent, and `now` when
    /// they were listed.
    ///
    /// An agent started by another one found is that one's work, as the
    /// `claude` under a `niobe -p` is, and is left to its row. One seen
    /// before keeps the start it was first given, since `ps` says how long a
    /// process has run in whole seconds and the moment worked out from it
    /// moves by one from reading to reading.
    pub(crate) fn read(
        &mut self,
        printed: &str,
        parents: &HashMap<u32, u32>,
        now: SystemTime,
    ) -> Vec<AgentProcess> {
        let found: BTreeMap<u32, (Duration, Asked)> = printed
            .lines()
            .filter_map(described)
            .filter_map(|(pid, elapsed, args)| Some((pid, (elapsed, asked(args)?))))
            .collect();
        let under_another = |pid: u32| {
            // Bounded by the processes listed, so a loop in what `ps`
            // printed cannot hold the reading up.
            std::iter::successors(parents.get(&pid), |up| parents.get(*up))
                .take(parents.len())
                .any(|up| *up != pid && found.contains_key(up))
        };
        let before = std::mem::take(&mut self.found);
        self.found = found
            .iter()
            .filter(|(pid, _)| !under_another(**pid))
            .take(MOST)
            .map(|(pid, (elapsed, asked))| {
                let agent = AgentProcess {
                    pid: *pid,
                    program: asked.program.to_owned(),
                    task: asked.task.clone(),
                    model: asked.model.clone(),
                    since: now.checked_sub(*elapsed).unwrap_or(now),
                };
                let agent = match before.get(pid) {
                    Some(seen) if same(seen, &agent) => seen.clone(),
                    Some(_) | None => agent,
                };
                (*pid, agent)
            })
            .collect();
        let mut listed: Vec<AgentProcess> = self.found.values().cloned().collect();
        listed.sort_by_key(|agent| (agent.since, agent.pid));
        listed
    }
}

/// Whether two sightings of one process id are of one agent.
fn same(one: &AgentProcess, other: &AgentProcess) -> bool {
    one.program == other.program && one.task == other.task && one.model == other.model
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(line: &str) -> Option<(&'static str, Option<String>, Option<String>)> {
        asked(line).map(|asked| (asked.program, asked.task, asked.model))
    }

    fn agent(
        program: &'static str,
        task: &str,
        model: Option<&str>,
    ) -> Option<(&'static str, Option<String>, Option<String>)> {
        Some((
            program,
            (!task.is_empty()).then(|| task.to_owned()),
            model.map(str::to_owned),
        ))
    }

    #[test]
    fn an_agents_command_line_says_its_prompt_and_its_model() {
        for (line, expected) in [
            (
                "claude -p You are a playtester. Read brief-1.md --allowedTools Bash Read",
                agent("claude", "You are a playtester. Read brief-1.md", None),
            ),
            (
                "/opt/homebrew/bin/claude --model opus -p Review the fetcher",
                agent("claude", "Review the fetcher", Some("opus")),
            ),
            (
                "claude --print --model=claude-opus-5-5 --output-format json Review the fetcher",
                agent("claude", "Review the fetcher", Some("claude-opus-5-5")),
            ),
            (
                "claude Review the fetcher -p --verbose",
                agent("claude", "Review the fetcher", None),
            ),
            (
                "node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js -p Play",
                agent("claude", "Play", None),
            ),
            (
                "codex exec -m gpt-5 --full-auto Fix the bug",
                agent("codex", "Fix the bug", Some("gpt-5")),
            ),
            (
                "niobe --json -p Fix the bug --allow Bash",
                agent("niobe", "Fix the bug", None),
            ),
        ] {
            assert_eq!(said(line), expected, "{line}");
        }
    }

    #[test]
    fn a_prompt_of_several_lines_reads_as_one() {
        assert_eq!(
            said("claude -p You are a playtester.\\012\\012\\011Play --model opus"),
            agent("claude", "You are a playtester. Play", Some("opus"))
        );
    }

    /// `claude -p < brief.md` and `codex exec -` are handed it there.
    #[test]
    fn a_prompt_on_the_standard_input_is_not_made_up() {
        assert_eq!(said("claude -p"), agent("claude", "", None));
        assert_eq!(
            said("claude -p --model opus --max-turns 4"),
            agent("claude", "", Some("opus"))
        );
        assert_eq!(said("codex exec -"), agent("codex", "", None));
    }

    /// The wrapper Niobe runs the agent's commands under is `niobe` with the
    /// whole command as its one argument, which may itself run an agent.
    #[test]
    fn what_is_not_an_agent_at_work_is_none() {
        for line in [
            "",
            "claude",
            "claude mcp serve",
            "codex login",
            "codex mcp-server",
            "/bin/zsh -c claude -p Play",
            "/opt/niobe /bin/zsh -c source snapshot.sh && claude -p Play",
            "/opt/niobe source snapshot.sh && eval 'claude -p Play'",
            "niobe sessions",
            "node server.js -p 8080",
            "vim claude -p",
            "grep -p claude",
        ] {
            assert_eq!(said(line), None, "{line}");
        }
    }

    #[test]
    fn a_command_line_of_any_length_is_kept_to_its_bound() {
        let line = format!(
            "claude -p {} --model {}",
            "漢字 ".repeat(40_000),
            "m".repeat(4000)
        );
        let asked = asked(&line).expect("it is an agent's");
        let task = asked.task.expect("its prompt is on it");
        assert!(task.len() <= PROMPT_MOST && task.len() > PROMPT_MOST - 4);
        assert_eq!(asked.model, None, "no model is named so");
    }

    /// Two agents a command put in the background, whose own parent is gone,
    /// and a `niobe -p` with the CLI it drives under it.
    #[test]
    fn each_agent_at_work_is_listed_once_from_when_it_started() {
        let printed = "  300  01:31:00 claude -p Play brief two\n\
                       \x20 200  01:31:05 claude -p Play brief one --model opus\n\
                       \x20 400     00:10 niobe -p Fix the bug\n\
                       \x20 401     00:09 claude -p --input-format stream-json\n\
                       \x20 500     00:01 sleep 60\n\
                       not a process\n";
        let parents = HashMap::from([(200, 1), (300, 1), (400, 1), (401, 400), (500, 1)]);
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100_000);
        let mut agents = AgentProcesses::default();
        let listed = agents.read(printed, &parents, now);
        let rows: Vec<(u32, Option<&str>, u64)> = listed
            .iter()
            .map(|agent| {
                let ran = now.duration_since(agent.since).expect("it has started");
                (agent.pid, agent.task.as_deref(), ran.as_secs())
            })
            .collect();
        assert_eq!(
            rows,
            [
                (200, Some("Play brief one"), 5465),
                (300, Some("Play brief two"), 5460),
                (400, Some("Fix the bug"), 10),
            ]
        );

        // Two seconds on `ps` may say three have passed, and a process gone
        // is gone; the id of one can come round again as another's.
        let later = "200  01:31:08 claude -p Play brief one --model opus\n\
                     300     00:01 claude -p Review the fetcher\n";
        let again = agents.read(later, &parents, now + Duration::from_secs(2));
        assert_eq!(again.len(), 2);
        assert_eq!(again[0], listed[0], "it started when it started");
        assert_eq!(again[1].task.as_deref(), Some("Review the fetcher"));
        assert_eq!(again[1].since, now + Duration::from_secs(1));
    }

    #[test]
    fn a_loop_of_parents_does_not_hold_the_reading_up() {
        let parents = HashMap::from([(200, 300), (300, 200)]);
        let listed = AgentProcesses::default().read(
            "200 00:01 claude -p Play",
            &parents,
            SystemTime::UNIX_EPOCH,
        );
        assert_eq!(listed.len(), 1);
    }
}
