// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What a sub-agent's call is doing, in the few words its row at the foot of
//! the transcript has room for: `reading ui.rs`, `cargo test · tail`. A
//! program is named alone, since everything listed there is running.
//!
//! The call's own row in the transcript says it whole; this is the glance a
//! row shared with the agent's tag, task, model and clock can give it, so a
//! file is named by its last component and a shell call by the programs it
//! ran rather than by its command line. The row says it only where the agent
//! wrote no words of its own to say instead (`App::agent_focus`).

use crate::app::Call;
use niobe_core::work::{Deed, deed};

/// What the call `call` to the tool its transcript row heads as `head` is
/// doing, while it runs.
pub(crate) fn brief(head: &str, call: &Call) -> String {
    if call.asked {
        return "waiting on a question".to_owned();
    }
    if let Some(programs) = &call.programs {
        return programs.clone();
    }
    let what = call.what.as_str();
    let said = match deed(head) {
        Some(Deed::Read) => ("reading", file_name(what)),
        Some(Deed::Edited) => ("editing", file_name(what)),
        Some(Deed::Searched) => ("searching", what),
        Some(Deed::Listed) => ("listing", file_name(what)),
        Some(Deed::Fetched) => ("fetching", what),
        Some(Deed::SearchedWeb) => return "searching the web".to_owned(),
        None => return format!("using {head}"),
    };
    match said {
        (verb, "") => verb.to_owned(),
        (verb, object) => format!("{verb} {object}"),
    }
}

/// What the backend said an agent was doing, `said`, worded as [`brief`]
/// words a call: without the `Running` that everything on the list is, and
/// with the verb it opens with — `Reading catalog/cache.py` — in lower case.
/// Words that open with neither are the agent's own and are left as they are.
pub(crate) fn observed(said: &str) -> String {
    if let Some(what) = said.strip_prefix("Running ") {
        return what.trim_start().to_owned();
    }
    let verb = said.split(' ').next().unwrap_or_default();
    match verb.strip_suffix("ing") {
        Some(stem) if stem.chars().all(char::is_alphabetic) => {
            let (opening, rest) = said.split_at(stem.len());
            format!("{}{rest}", opening.to_lowercase())
        }
        _ => said.to_owned(),
    }
}

/// A path's last component, which is what tells one file from another at a
/// glance: the directories are the same for most of what an agent reads.
fn file_name(path: &str) -> &str {
    let path = path.trim_end_matches('/');
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(what: &str) -> Call {
        Call::started(what.to_owned(), None)
    }

    #[test]
    fn a_shell_call_is_named_by_the_programs_it_runs_not_its_command_line() {
        let mut shell = call(r#"echo "== mcp"; grep -rli --include='*.ts' mcp src"#);
        shell.programs = Some("echo · grep".to_owned());
        assert_eq!(brief("Bash", &shell), "echo · grep");
    }

    #[test]
    fn a_step_the_backend_worded_reads_as_a_calls_own_words_do() {
        assert_eq!(observed("Running Echo the word one"), "Echo the word one");
        assert_eq!(
            observed("Reading tests/stream.rs"),
            "reading tests/stream.rs"
        );
        assert_eq!(observed("Searching for etag"), "searching for etag");
        assert_eq!(observed("Found two bugs"), "Found two bugs");
        assert_eq!(observed("Nothing"), "nothing");
        assert_eq!(observed(""), "");
    }

    #[test]
    fn a_file_is_named_by_its_last_component() {
        assert_eq!(
            brief("Read", &call("crates/niobe-tui/src/ui.rs")),
            "reading ui.rs"
        );
        assert_eq!(brief("Edit", &call("src/app.rs")), "editing app.rs");
        assert_eq!(brief("Write", &call("notes.md")), "editing notes.md");
    }

    #[test]
    fn a_search_says_what_it_looks_for() {
        assert_eq!(
            brief("Grep", &call("fn main in crates")),
            "searching fn main in crates"
        );
        assert_eq!(brief("WebSearch", &call("ratatui")), "searching the web");
        assert_eq!(
            brief("WebFetch", &call("https://example.com/a")),
            "fetching https://example.com/a"
        );
    }

    #[test]
    fn any_other_tool_is_named_as_the_transcript_names_it() {
        assert_eq!(brief("Notion·search", &call("q")), "using Notion·search");
    }

    #[test]
    fn a_call_waiting_on_a_question_says_so_rather_than_that_it_runs() {
        let mut asked = call("src/app.rs");
        asked.asked = true;
        assert_eq!(brief("Edit", &asked), "waiting on a question");
    }

    #[test]
    fn a_call_with_nothing_said_of_it_is_named_by_its_tool_alone() {
        assert_eq!(brief("Read", &call("")), "reading");
    }
}
