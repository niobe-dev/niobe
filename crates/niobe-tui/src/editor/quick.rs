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

/// The places in `paths`, each [`lowered`], of the paths `query` matches, the
/// best first and no more than [`SHOWN`] of them. An empty query matches
/// every path, in the order they came.
pub(crate) fn matching(paths: &[String], query: &str) -> Vec<usize> {
    let query = lowered(query);
    if query.is_empty() {
        return (0..paths.len().min(SHOWN)).collect();
    }
    let mut scored: Vec<(Rank, usize, usize)> = paths
        .iter()
        .enumerate()
        .filter_map(|(at, path)| rank(path, &query).map(|rank| (rank, path.len(), at)))
        .collect();
    scored.sort_unstable();
    scored
        .into_iter()
        .take(SHOWN)
        .map(|(_, _, at)| at)
        .collect()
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
        matching(&lowered, query)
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
        let shown = matching(&list, "");
        assert_eq!(shown.len(), SHOWN);
        assert_eq!(shown[..3], [0, 1, 2]);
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
