// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A file's counts of lines, as every pane that says what the session
//! changed writes them: the Usage pane's rows, a call's row, the summed-up
//! line between replies and the Editor's tree.

/// One side of a file's counts: `+38`, `+≥38` where a call that changed the
/// file did not say how much it added, or an em dash where none of them did.
///
/// The three readings are the Usage pane's: a bare figure is the whole of it,
/// `≥` means at least this much, and an em dash means nothing was reported. A
/// zero here would say the session left that side of the file alone, which is
/// a different claim from not knowing.
pub(crate) fn count(sign: char, lines: u64, stated: bool) -> String {
    count_in(sign, lines, stated, |lines| lines.to_string())
}

/// One side of a file's counts as [`count`] reads it, the figure written by
/// `figure`: the Editor's tree writes a large one in thousands.
pub(crate) fn count_in(
    sign: char,
    lines: u64,
    stated: bool,
    figure: impl Fn(u64) -> String,
) -> String {
    match (stated, lines) {
        (true, lines) => format!("{sign}{}", figure(lines)),
        (false, 0) => "—".to_owned(),
        (false, lines) => format!("{sign}≥{}", figure(lines)),
    }
}
