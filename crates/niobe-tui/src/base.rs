// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What every request of a fresh conversation carries, laid out for the page
//! `b` opens from a side pane: the total, then each part and each memory file
//! with its tokens, the most first, so the files that make the base are the
//! ones read first.
//!
//! Every figure is the backend's count, which Claude Code takes from the
//! provider's token counter or, where that fails, estimates itself without
//! saying which, so each is drawn as an estimate (`~`).

use niobe_core::event::BaseContext;

use crate::detail::Tone;
use crate::ui::compact;

/// What the page is drawn under.
pub(crate) const TITLE: &str = "Base context";

/// What the bar says where `b` is pressed before the backend has said what a
/// fresh conversation carries, or where it cannot say.
pub(crate) const UNKNOWN: &str = "the backend has not said what a fresh conversation carries";

/// A line of the page, in pieces of the tones they are drawn in.
type Toned = Vec<(String, Tone)>;

/// How far a memory file is indented under its heading.
const INDENT: &str = "  ";

/// The page's lines for `base`.
pub(crate) fn lines(base: &BaseContext) -> Vec<Toned> {
    let figure = |tokens: u64| format!("~{}", compact(tokens));
    let column = base
        .parts
        .iter()
        .map(|part| part.tokens)
        .chain(base.files.iter().map(|file| file.tokens))
        .chain([base.total])
        .map(|tokens| figure(tokens).chars().count())
        .max()
        .unwrap_or(0);
    let row = |tokens: u64, indent: &str, what: &str, tone: Tone| {
        vec![
            (format!("{indent}{:>column$}  ", figure(tokens)), Tone::Hint),
            (what.to_owned(), tone),
        ]
    };

    let mut lines = vec![
        vec![(
            "What every request of a fresh conversation carries before a word of it is said, \
             as the CLI counted it before any turn. Each count is the CLI's, which it takes \
             from the provider's token counter or, where that fails, estimates without saying \
             which: read them as estimates."
                .to_owned(),
            Tone::Dim,
        )],
        Vec::new(),
        row(base.total, "", "in all", Tone::Strong),
        Vec::new(),
    ];
    let mut parts: Vec<_> = base.parts.iter().collect();
    parts.sort_by_key(|part| std::cmp::Reverse(part.tokens));
    lines.extend(
        parts
            .into_iter()
            .map(|part| row(part.tokens, "", &part.name, Tone::Plain)),
    );
    if !base.files.is_empty() {
        lines.push(Vec::new());
        lines.push(vec![("Memory files, each".to_owned(), Tone::Strong)]);
        let mut files: Vec<_> = base.files.iter().collect();
        files.sort_by_key(|file| std::cmp::Reverse(file.tokens));
        for file in files {
            let mut line = row(file.tokens, INDENT, &file.path, Tone::Plain);
            if let Some(scope) = &file.scope {
                line.push((format!("  {scope}"), Tone::Dim));
            }
            lines.push(line);
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use niobe_core::event::{ContextFile, ContextPart};

    fn text(line: &Toned) -> String {
        line.iter().map(|(piece, _)| piece.as_str()).collect()
    }

    /// The parts and the files are listed the most first, each count in one
    /// column marked as an estimate, a file with where the backend found it.
    #[test]
    fn the_parts_and_files_are_listed_the_most_first_each_marked_an_estimate() {
        let base = BaseContext {
            total: 95_368,
            parts: vec![
                ContextPart {
                    name: "System prompt".to_owned(),
                    tokens: 3_053,
                },
                ContextPart {
                    name: "Memory files".to_owned(),
                    tokens: 63_211,
                },
            ],
            files: vec![
                ContextFile {
                    path: "CLAUDE.md".to_owned(),
                    scope: Some("Project".to_owned()),
                    tokens: 16,
                },
                ContextFile {
                    path: "AGENTS.md".to_owned(),
                    scope: None,
                    tokens: 57_785,
                },
            ],
        };
        let drawn: Vec<String> = lines(&base).iter().map(text).collect();
        let at = |what: &str| {
            drawn
                .iter()
                .position(|line| line.ends_with(what) || line.contains(&format!("{what}  ")))
                .unwrap_or_else(|| panic!("{what} is listed: {drawn:#?}"))
        };
        assert!(drawn.contains(&" ~95k  in all".to_owned()), "{drawn:#?}");
        assert!(
            drawn.contains(&" ~63k  Memory files".to_owned()),
            "{drawn:#?}"
        );
        assert!(
            drawn.contains(&"~3053  System prompt".to_owned()),
            "{drawn:#?}"
        );
        assert!(at("Memory files") < at("System prompt"));
        assert!(
            drawn.contains(&"   ~58k  AGENTS.md".to_owned()),
            "{drawn:#?}"
        );
        assert!(
            drawn.contains(&"    ~16  CLAUDE.md  Project".to_owned()),
            "{drawn:#?}"
        );
        assert!(at("AGENTS.md") < at("CLAUDE.md"));
    }

    /// With no memory files the page has no heading for them.
    #[test]
    fn a_base_with_no_memory_files_has_no_heading_for_them() {
        let base = BaseContext {
            total: 10,
            parts: vec![ContextPart {
                name: "System prompt".to_owned(),
                tokens: 10,
            }],
            files: Vec::new(),
        };
        let drawn: Vec<String> = lines(&base).iter().map(text).collect();
        assert!(!drawn.iter().any(|line| line.contains("Memory files")));
    }
}
