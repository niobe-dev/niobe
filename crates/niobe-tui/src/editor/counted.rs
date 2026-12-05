// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The lines the working tree adds and removes under each directory, which a
//! folded directory of the Editor's tree says beside its name.
//!
//! The tree of every file the repository lists does not hang its directories
//! where the working tree's own tree does — a directory holding nothing but
//! another is joined with it in one and not the other — so the sums are
//! asked by a directory's path, of any directory. They are kept as the
//! changed paths sorted, with the counts summed along them: the paths under
//! a directory sit together in that order, so what they add up to is two
//! searches and a subtraction, not a walk of every file under it, and
//! nothing is kept per directory, which a path of `n` directories would
//! make `n` copies of.

use crate::app::WorkingFile;

/// The working tree's changed files, sorted by path, with their counts
/// summed along them: see the module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Counted {
    /// Each changed path, sorted.
    paths: Vec<String>,
    /// Before each path, and after the last, what the paths before it add
    /// up to. One longer than `paths`.
    sums: Vec<Sum>,
}

/// What a run of changed files adds up to on each side.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Sum {
    /// Lines added, summed wide enough that no run of `u64` counts wraps.
    added: u128,
    /// Lines removed, on the same terms.
    removed: u128,
    /// How many of the files said no lines added: a binary one.
    added_unsaid: usize,
    /// How many said no lines removed.
    removed_unsaid: usize,
}

/// One side of what the files under a directory change: the lines summed,
/// and whether every one of them said, as [`crate::tree::Dir`] keeps it.
pub(crate) type Side = (u64, bool);

impl Counted {
    /// The sums of `working`'s files.
    pub(crate) fn of(working: &[WorkingFile]) -> Self {
        let mut files: Vec<&WorkingFile> = working.iter().collect();
        files.sort_unstable_by(|one, other| one.path.cmp(&other.path));
        let mut sums = Vec::with_capacity(files.len() + 1);
        let mut sum = Sum::default();
        sums.push(sum);
        for file in &files {
            sum = Sum {
                added: sum
                    .added
                    .saturating_add(u128::from(file.added.unwrap_or(0))),
                removed: sum
                    .removed
                    .saturating_add(u128::from(file.removed.unwrap_or(0))),
                added_unsaid: sum.added_unsaid + usize::from(file.added.is_none()),
                removed_unsaid: sum.removed_unsaid + usize::from(file.removed.is_none()),
            };
            sums.push(sum);
        }
        Self {
            paths: files.into_iter().map(|file| file.path.clone()).collect(),
            sums,
        }
    }

    /// The changed paths under the directory `dir`, slash-ended, as the
    /// range of [`Counted::paths`] they sit in: empty where none is, or
    /// where `dir` does not end in `/` and so names no directory.
    fn range(&self, dir: &str) -> std::ops::Range<usize> {
        if !dir.ends_with('/') {
            return 0..0;
        }
        let from = self.paths.partition_point(|path| path.as_str() < dir);
        let to = self
            .paths
            .partition_point(|path| path.as_str() < dir || path.starts_with(dir));
        from..to.max(from)
    }

    /// What the files the working tree changed under `dir`, slash-ended, add
    /// and remove, where it changed any: each side its lines and whether
    /// every file said, a figure past `u64` held at its largest.
    pub(crate) fn under(&self, dir: &str) -> Option<(Side, Side)> {
        let range = self.range(dir);
        if range.is_empty() {
            return None;
        }
        let (before, after) = (self.sums.get(range.start)?, self.sums.get(range.end)?);
        let lines = |wide: u128| u64::try_from(wide).unwrap_or(u64::MAX);
        Some((
            (
                lines(after.added.saturating_sub(before.added)),
                after.added_unsaid == before.added_unsaid,
            ),
            (
                lines(after.removed.saturating_sub(before.removed)),
                after.removed_unsaid == before.removed_unsaid,
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, added: Option<u64>, removed: Option<u64>) -> WorkingFile {
        WorkingFile {
            path: path.to_owned(),
            was: None,
            added,
            removed,
            new: false,
        }
    }

    #[test]
    fn a_directory_adds_up_every_file_under_it_at_any_depth_and_nothing_beside_it() {
        let counted = Counted::of(&[
            file("src/a/b.rs", Some(3), Some(1)),
            file("web/x.ts", Some(100), Some(100)),
            file("src/lib.rs", Some(10), Some(2)),
            file("src-old/c.rs", Some(7), Some(7)),
        ]);
        assert_eq!(counted.under("src/"), Some(((13, true), (3, true))));
        assert_eq!(counted.under("src/a/"), Some(((3, true), (1, true))));
        assert_eq!(counted.under("src-old/"), Some(((7, true), (7, true))));
        assert_eq!(counted.under("docs/"), None);
        assert!(counted.under("web/").is_some());
        assert_eq!(counted.under("src/a/b.rs"), None);
        assert_eq!(counted.under("src"), None, "a path not slash-ended");
    }

    #[test]
    fn a_file_with_no_counts_makes_its_directory_a_floor_on_that_side() {
        let counted = Counted::of(&[
            file("img/logo.png", None, None),
            file("img/notes.md", Some(4), Some(0)),
        ]);
        assert_eq!(counted.under("img/"), Some(((4, false), (0, false))));
    }

    #[test]
    fn counts_past_what_a_u64_holds_are_held_at_its_largest_rather_than_wrapped() {
        let counted = Counted::of(&[
            file("a/x", Some(u64::MAX), Some(1)),
            file("a/y", Some(u64::MAX), Some(1)),
        ]);
        assert_eq!(counted.under("a/"), Some(((u64::MAX, true), (2, true))));
    }

    #[test]
    fn nothing_changed_holds_nothing() {
        let counted = Counted::of(&[]);
        assert_eq!(counted.under("src/"), None);
    }
}
