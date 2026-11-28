// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Quick open: the repository's files narrowed by a few letters of a path.
//!
//! The letters are matched in order, anywhere in the path, ignoring case: `apprs`
//! finds `crates/niobe-tui/src/app.rs`. Among the paths they match, one whose
//! file name holds them together ranks first, then one whose path does, then
//! one they are only scattered through, and in each the shorter path, which is
//! nearer to being what was named. A query that opens with `:` is a line to go
//! to in the file open, not a path.

/// The most paths the list shows: past this the operator types another
/// letter rather than reads on.
pub(crate) const SHOWN: usize = 50;

/// What the operator typed into quick open, read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asked<'a> {
    /// Letters of a path.
    Path(&'a str),
    /// A line to go to, counted from 1, in the file open; `None` while what
    /// follows the `:` is not yet a number.
    Line(Option<usize>),
}

/// What `query` asks for.
pub(crate) fn asked(query: &str) -> Asked<'_> {
    match query.strip_prefix(':') {
        Some(number) => Asked::Line(number.trim().parse().ok().filter(|line| *line > 0)),
        None => Asked::Path(query.trim()),
    }
}

/// `path` lowercased, as [`matching`] is handed every path: once, when the
/// repository's list changes, rather than on every key.
pub(crate) fn lowered(path: &str) -> String {
    match path.is_ascii() {
        true => path.to_ascii_lowercase(),
        false => path.to_lowercase(),
    }
}

/// What a query matched among the paths.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Matched {
    /// The places of every path it matched, in the order of the list, which
    /// a query that only grows is matched among: one that matches a longer
    /// query matches this one. `None` where it matched every path.
    pub(crate) all: Option<Vec<usize>>,
    /// The places of those shown, best first, no more than [`SHOWN`].
    pub(crate) shown: Vec<usize>,
}

/// What `query`, [`lowered`], matches of `paths`, each [`lowered`]: among
/// the places `among` names where it names any, and every path otherwise.
/// An empty query matches every path, shown in the order they came.
///
/// Only the best [`SHOWN`] are put in order, so a key typed over fifty
/// thousand paths sorts fifty of them.
pub(crate) fn matching(paths: &[String], among: Option<&[usize]>, query: &str) -> Matched {
    if query.is_empty() {
        return Matched {
            all: None,
            shown: (0..paths.len().min(SHOWN)).collect(),
        };
    }
    let scored_at = |at: usize| {
        let path = paths.get(at)?;
        rank(path, query).map(|rank| (rank, path.len(), at))
    };
    let mut scored: Vec<(Rank, usize, usize)> = match among {
        Some(among) => among.iter().filter_map(|at| scored_at(*at)).collect(),
        None => (0..paths.len()).filter_map(scored_at).collect(),
    };
    let all = scored.iter().map(|(_, _, at)| *at).collect();
    if scored.len() > SHOWN {
        scored.select_nth_unstable(SHOWN - 1);
        scored.truncate(SHOWN);
    }
    scored.sort_unstable();
    Matched {
        all: Some(all),
        shown: scored.into_iter().map(|(_, _, at)| at).collect(),
    }
}

/// How well a query matches a path: the lower, the better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    /// The file's name holds the query whole.
    InName,
    /// The path holds the query whole.
    InPath,
    /// The query's letters are in the path, in order, with others between.
    Scattered,
}

/// How `query` matches `path`, both lowercased, where it does.
fn rank(path: &str, query: &str) -> Option<Rank> {
    let name = path.rsplit_once('/').map_or(path, |(_, name)| name);
    if name.contains(query) {
        return Some(Rank::InName);
    }
    if path.contains(query) {
        return Some(Rank::InPath);
    }
    let mut wanted = query.chars();
    let mut next = wanted.next();
    for c in path.chars() {
        if next == Some(c) {
            next = wanted.next();
            if next.is_none() {
                break;
            }
        }
    }
    next.is_none().then_some(Rank::Scattered)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|path| (*path).to_owned()).collect()
    }

    fn found<'a>(list: &'a [String], query: &str) -> Vec<&'a str> {
        let lowered: Vec<String> = list.iter().map(|path| lowered(path)).collect();
        matching(&lowered, None, &super::lowered(query))
            .shown
            .into_iter()
            .map(|at| list[at].as_str())
            .collect()
    }

    #[test]
    fn a_file_named_by_the_query_ranks_above_a_path_that_holds_it_and_a_scattered_match() {
        let list = paths(&[
            "docs/apps/readme.md",
            "crates/niobe-tui/src/app.rs",
            "a/p/p.rs",
            "src/app.rs",
            "Cargo.toml",
        ]);
        assert_eq!(
            found(&list, "app"),
            [
                "src/app.rs",
                "crates/niobe-tui/src/app.rs",
                "docs/apps/readme.md",
                "a/p/p.rs"
            ]
        );
    }

    #[test]
    fn the_letters_match_in_order_ignoring_case_and_nothing_else_matches() {
        let list = paths(&["crates/niobe-tui/src/app.rs", "README.md"]);
        assert_eq!(found(&list, "APPRS"), ["crates/niobe-tui/src/app.rs"]);
        assert_eq!(found(&list, "appq"), Vec::<&str>::new());
        assert_eq!(
            found(&list, "dr"),
            Vec::<&str>::new(),
            "README.md has them out of order"
        );
        assert_eq!(found(&list, "readme"), ["README.md"]);
    }

    #[test]
    fn an_empty_query_lists_the_paths_in_their_order_up_to_the_most_shown() {
        let list: Vec<String> = (0..SHOWN + 10).map(|n| format!("f{n}")).collect();
        let shown = matching(&list, None, "").shown;
        assert_eq!(shown.len(), SHOWN);
        assert_eq!(shown[..3], [0, 1, 2]);
    }

    #[test]
    fn a_query_that_grew_is_matched_among_what_it_matched_and_ranks_the_same() {
        let list: Vec<String> = (0..500)
            .map(|n| format!("src/part{n}/file{n}.rs"))
            .collect();
        let lowered: Vec<String> = list.iter().map(|path| lowered(path)).collect();
        let first = matching(&lowered, None, "file1");
        let among = first.all.as_deref();
        let grown = matching(&lowered, among, "file12");
        assert_eq!(grown, matching(&lowered, None, "file12"));
        assert!(grown.shown.len() < first.shown.len());
        assert_eq!(
            grown.shown.first().map(|at| list[*at].as_str()),
            Some("src/part12/file12.rs")
        );
    }

    #[test]
    fn a_path_outside_ascii_is_matched_by_its_letters_lowercased() {
        let list = paths(&["docs/Ünïcode/Straße.md", "src/über.rs", "README.md"]);
        assert_eq!(found(&list, "straße"), ["docs/Ünïcode/Straße.md"]);
        assert_eq!(found(&list, "ÜBER"), ["src/über.rs"]);
        assert_eq!(found(&list, "ünïc"), ["docs/Ünïcode/Straße.md"]);
    }

    #[test]
    fn a_query_opening_with_a_colon_is_a_line_to_go_to() {
        assert_eq!(asked(":42"), Asked::Line(Some(42)));
        assert_eq!(asked(": 7 "), Asked::Line(Some(7)));
        assert_eq!(asked(":"), Asked::Line(None));
        assert_eq!(asked(":0"), Asked::Line(None));
        assert_eq!(asked(":x"), Asked::Line(None));
        assert_eq!(asked(" app "), Asked::Path("app"));
    }
}
