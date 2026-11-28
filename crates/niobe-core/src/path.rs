// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A path as the operator reads it: relative to where the session runs,
//! which is how `git` and the shell's tree of the repository name the same
//! file.
//!
//! Read lexically, by its `/`-separated parts, and never against the disk: a
//! backend names a path at the moment it acts, and the file may have moved,
//! gone or never existed by the time anyone reads the name. So a link is not
//! followed, and a `..` after one folds as if it were a directory, which is
//! what a person reading the name does too.

/// `path` as it reads from `cwd`, where a backend gave it absolute or
/// relative to the directory the session runs in.
///
/// - A path inside `cwd` loses `cwd` and reads relative to it — `src/lib.rs`,
///   never `./src/lib.rs` — with `.` parts and doubled or trailing slashes
///   left out and every `..` that stays inside folded into the part before
///   it. So a directory reads as `src`, without the trailing slash a tree
///   that lists directories may draw it with.
/// - `cwd` itself reads as `.`: an empty name would read as no path at all.
/// - A relative path that climbs out of `cwd` keeps its climb, `../x`, and an
///   absolute one outside it stays absolute, `/etc/hosts`, so a reader tells
///   a path outside the session's directory by its first part alone.
///
/// A `cwd` that is not absolute names no place an absolute path could be
/// inside, so an absolute `path` reads as itself, folded the same way.
pub fn relative_to(cwd: &str, path: &str) -> String {
    let parts = folded(path);
    let inside = match (is_absolute(path), is_absolute(cwd)) {
        (false, _) => Some(parts.as_slice()),
        (true, true) => parts.strip_prefix(folded(cwd).as_slice()),
        (true, false) => None,
    };
    match inside {
        Some([]) => ".".to_owned(),
        Some(inside) => inside.join("/"),
        None => format!("/{}", parts.join("/")),
    }
}

/// Whether `path`, named as [`relative_to`] names a path, is a place below
/// the directory it is read from: not the directory itself (`.`, or empty),
/// not a climb out of it (`..`, `../x`) and not absolute.
///
/// Read off the name, as [`relative_to`] is, so it says what the name says
/// and nothing about the disk: `link/../x` folds to `x`, which is inside,
/// though `link` may lead elsewhere and the real `x` with it. That is right
/// for what a name is shown as and which row of a tree it marks; whatever
/// reads the file resolves the path first and checks where it really is.
pub fn is_inside(path: &str) -> bool {
    let climbs = path == ".." || path.starts_with("../");
    !(path.is_empty() || path == "." || climbs || is_absolute(path))
}

fn is_absolute(path: &str) -> bool {
    path.starts_with('/')
}

/// The parts of `path` with every `.` and empty part left out and every
/// `..` folded into the part before it. A `..` with no part before it is
/// kept where `path` is relative, as a climb out of where it is read from,
/// and dropped where it is absolute, since nothing is above the root.
fn folded(path: &str) -> Vec<&str> {
    let absolute = is_absolute(path);
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => match parts.last() {
                Some(&last) if last != ".." => {
                    parts.pop();
                }
                _ if absolute => {}
                _ => parts.push(part),
            },
            _ => parts.push(part),
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_under_the_directory_is_named_from_it() {
        assert_eq!(relative_to("/repo", "/repo/src/lib.rs"), "src/lib.rs");
    }

    #[test]
    fn a_directory_given_with_a_trailing_slash_strips_the_same() {
        assert_eq!(relative_to("/repo/", "/repo/src/lib.rs"), "src/lib.rs");
    }

    #[test]
    fn the_directory_itself_reads_as_a_dot() {
        assert_eq!(relative_to("/repo", "/repo"), ".");
        assert_eq!(relative_to("/repo", "/repo/"), ".");
        assert_eq!(relative_to("/repo/", "/repo/."), ".");
    }

    #[test]
    fn a_directory_inside_reads_without_its_trailing_slash() {
        assert_eq!(relative_to("/repo", "/repo/src/"), "src");
    }

    #[test]
    fn dots_and_doubled_slashes_are_left_out() {
        assert_eq!(relative_to("/repo", "/repo/./src//lib.rs"), "src/lib.rs");
        assert_eq!(relative_to("/repo/./", "/repo/src/./lib.rs"), "src/lib.rs");
    }

    #[test]
    fn a_climb_that_stays_inside_is_folded() {
        assert_eq!(
            relative_to("/repo", "/repo/src/../tests/a.rs"),
            "tests/a.rs"
        );
        assert_eq!(relative_to("/repo", "/repo/src/.."), ".");
    }

    #[test]
    fn a_sibling_whose_name_starts_with_the_directory_is_outside() {
        assert_eq!(relative_to("/repo", "/repository/x.rs"), "/repository/x.rs");
    }

    #[test]
    fn an_absolute_path_outside_stays_absolute() {
        assert_eq!(relative_to("/repo", "/etc/hosts"), "/etc/hosts");
        assert_eq!(relative_to("/repo", "/repo/../etc/hosts"), "/etc/hosts");
        assert_eq!(relative_to("/repo", "/"), "/");
    }

    #[test]
    fn a_path_already_relative_is_taken_from_the_directory() {
        assert_eq!(relative_to("/repo", "src/lib.rs"), "src/lib.rs");
        assert_eq!(relative_to("/repo", "./src/lib.rs"), "src/lib.rs");
        assert_eq!(relative_to("/repo", "src/../lib.rs"), "lib.rs");
        assert_eq!(relative_to("/repo", "."), ".");
        assert_eq!(relative_to("/repo", ""), ".");
    }

    #[test]
    fn a_relative_path_climbing_out_keeps_its_climb() {
        assert_eq!(relative_to("/repo", "../x"), "../x");
        assert_eq!(relative_to("/repo", "src/../../x"), "../x");
        assert_eq!(relative_to("/repo", "../../a/./b"), "../../a/b");
    }

    #[test]
    fn a_climb_past_the_root_stays_at_the_root() {
        assert_eq!(relative_to("/repo", "/../etc"), "/etc");
    }

    #[test]
    fn the_root_as_the_directory_names_everything_from_it() {
        assert_eq!(relative_to("/", "/etc/hosts"), "etc/hosts");
        assert_eq!(relative_to("/", "/"), ".");
    }

    #[test]
    fn a_directory_that_is_not_absolute_strips_only_a_relative_path() {
        assert_eq!(relative_to("repo", "/repo/x"), "/repo/x");
        assert_eq!(relative_to("", "/repo/x"), "/repo/x");
    }

    #[test]
    fn a_path_below_the_directory_is_inside_and_the_directory_or_a_climb_out_is_not() {
        for path in ["src", "src/lib.rs", "..rc", ".github/ci.yml", "a/..b"] {
            assert!(is_inside(path), "{path}");
        }
        for path in ["", ".", "..", "../a", "../../a/b", "/etc/hosts", "/"] {
            assert!(!is_inside(path), "{path}");
        }
    }

    #[test]
    fn what_relative_to_names_inside_is_inside() {
        for path in ["/repo/src/lib.rs", "src/../tests/a.rs", "./x"] {
            assert!(is_inside(&relative_to("/repo", path)), "{path}");
        }
        for path in ["/repo", "/etc/hosts", "../x", "src/../../x", "/repo/.."] {
            assert!(!is_inside(&relative_to("/repo", path)), "{path}");
        }
    }
}
