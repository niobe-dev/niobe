// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The line arithmetic every backend's file changes are counted with.
//!
//! A bridge knows what its CLI replaced with what; it does not get to decide
//! what a changed line is. Both bridges count through this module, so a
//! session cannot report one figure on one backend and another figure on the
//! other for the same edit.
//!
//! The counts are the ones `git diff --numstat` prints for the same
//! replacement: the minimal number of lines that have to be removed and added
//! to turn one text into the other, a line being its text and its terminator
//! both. That is the longest common subsequence of the two line sequences,
//! which is what a diff's own minimality means — so the pane's `+2 −1` is a
//! figure the operator can check against `git`.
//!
//! A [`Hunk`] is the other half: not how many lines changed but which, as the
//! backend reported them. It is kept here rather than in a bridge so that the
//! transcript draws one shape of diff whichever backend made the change. A
//! [`Mark`] is where a change's lines sit once later changes have moved them,
//! carried from hunk to hunk by [`rebased`], so an editor can mark the
//! session's own lines in the file as it is now.

use std::ops::Range;

use serde::{Deserialize, Serialize};

/// Lines added and removed by replacing `before` with `after`, as
/// `(added, removed)`, where the two are the whole of a file before and after.
///
/// A line is compared with its terminator, as `git` compares it: a line whose
/// `\r\n` became `\n` is a line removed and a line added, and so is a last
/// line that gained or lost its newline. A trailing newline still ends the
/// last line rather than starting another, so `"a\nb\n"` and `"a\nb"` are
/// both two lines.
///
/// `None` where either text is binary by git's reading — a nul in its first
/// 8000 bytes — since git states no line counts for one either, and where the
/// two differ too much to compare within a redraw. A caller reports either as
/// a change of an unstated size — an estimate here would be a number nobody
/// could check.
pub fn lines_changed(before: &str, after: &str) -> Option<(u64, u64)> {
    if is_binary(before) || is_binary(after) {
        return None;
    }
    let before: Vec<&str> = before.split_inclusive('\n').collect();
    let after: Vec<&str> = after.split_inclusive('\n').collect();

    // The lines that match at either end are common to both texts whatever the
    // middle does, so trimming them is free and leaves the diff with only the
    // part that actually differs.
    let head = common_prefix(&before, &after);
    let tail = common_suffix(&before[head..], &after[head..]);
    let before = &before[head..before.len() - tail];
    let after = &after[head..after.len() - tail];

    let common = common_lines(before, after)?;
    Some((
        (after.len() - common) as u64,
        (before.len() - common) as u64,
    ))
}

/// Lines added and removed by replacing `old` with `new` somewhere inside a
/// file, as `(added, removed)`: what an edit that names the text it replaced
/// changes.
///
/// Whatever follows the replaced text in the file follows both sides alike, so
/// the last line of each is continued by the same text rather than ended where
/// the argument ends. It is counted as a line the file ends with a newline,
/// which is exact wherever the replacement stops at the end of a line — the
/// usual case, since an edit is usually of whole lines. Where it stops
/// mid-line and the new text adds a line, the rest of the file's line moves
/// onto the new last line, which is a change these two strings cannot show;
/// a diff of the file's whole lines, where there is one, is the better count.
///
/// An empty `old` replaced nothing: `new` went in where there was no text,
/// and removed no line. No transcript on the machine this was written on
/// held an `Edit` with an empty `old_string`, and the CLI once created files
/// that way; counted as a blank line replaced, it would read as a line
/// removed that never existed.
pub fn replacement_changed(old: &str, new: &str) -> Option<(u64, u64)> {
    if old.is_empty() {
        return match new.is_empty() {
            true => Some((0, 0)),
            // The last line of `new` ends where the text does, as the lines it
            // is drawn as do: a newline it already ends with is not another
            // line, which a newline added unconditionally would make it.
            false if new.ends_with('\n') => lines_changed("", new),
            false => lines_changed("", &format!("{new}\n")),
        };
    }
    lines_changed(&format!("{old}\n"), &format!("{new}\n"))
}

/// The lines of replacing `old` with `new` somewhere inside a file, as a
/// diff shows them: the lines both share as context, and each run of changed
/// lines as what it removed and then what it added.
///
/// Read as [`replacement_changed`] reads the pair — each side's last line
/// continued by the same rest of the file — so the removed and added lines
/// here are the lines it counts. A side ending in a newline continues onto
/// that rest of the file on both sides alike, which is no line of the
/// replacement and is not shown.
///
/// No line here is numbered: the arguments say what is replaced, not where
/// in the file it is.
///
/// `None` where [`replacement_changed`] has no count: either side binary, or
/// the two too different to compare within a redraw.
pub fn replacement_lines(old: &str, new: &str) -> Option<Vec<Line>> {
    // Nothing replaced is text put where there was none: every line of it is
    // added, and a newline it ends with ends its last line.
    if old.is_empty() {
        return Some(new.lines().map(|l| Line::Added(l.to_owned())).collect());
    }
    let (before, after) = (format!("{old}\n"), format!("{new}\n"));
    if is_binary(&before) || is_binary(&after) {
        return None;
    }
    let before: Vec<&str> = before.split_inclusive('\n').collect();
    let after: Vec<&str> = after.split_inclusive('\n').collect();
    let head = common_prefix(&before, &after);
    let tail = common_suffix(&before[head..], &after[head..]);
    let middle = (
        &before[head..before.len() - tail],
        &after[head..after.len() - tail],
    );
    let script = edit_script(middle.0, middle.1)?;

    let mut lines: Vec<Line> = before[..head].iter().map(|l| context(l)).collect();
    let (mut removed, mut added) = (middle.0.iter(), middle.1.iter());
    let mut run: (Vec<Line>, Vec<Line>) = (Vec::new(), Vec::new());
    for step in script {
        match step {
            Step::Keep => {
                lines.append(&mut run.0);
                lines.append(&mut run.1);
                added.next();
                lines.extend(removed.next().map(|l| context(l)));
            }
            Step::Remove => run.0.extend(removed.next().map(|l| Line::Removed(bare(l)))),
            Step::Add => run.1.extend(added.next().map(|l| Line::Added(bare(l)))),
        }
    }
    lines.append(&mut run.0);
    lines.append(&mut run.1);
    lines.extend(before[before.len() - tail..].iter().map(|l| context(l)));
    if old.ends_with('\n') && new.ends_with('\n') {
        lines.pop_if(|line| *line == Line::Context(String::new()));
    }
    Some(lines)
}

fn context(line: &str) -> Line {
    Line::Context(bare(line))
}

/// A line without its terminator, as [`str::lines`] gives it.
fn bare(line: &str) -> String {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line).to_owned()
}

/// One step of turning one sequence of lines into another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Keep,
    Remove,
    Add,
}

/// The fewest steps that turn `before` into `after`, or `None` where finding
/// them would take more than [`MAX_STEPS`].
///
/// [`common_lines`]' search, keeping how far each diagonal reached at every
/// script length so the script can be walked back from the end. Only the
/// diagonals a length can reach are kept for it, so what is kept grows with
/// the square of how much the two differ, which [`MAX_STEPS`] already bounds.
fn edit_script(before: &[&str], after: &[&str]) -> Option<Vec<Step>> {
    let (n, m) = (before.len(), after.len());
    if n == 0 || m == 0 {
        let mut script = vec![Step::Remove; n];
        script.extend(vec![Step::Add; m]);
        return Some(script);
    }
    let offset = n + m;
    let mut furthest = vec![0usize; 2 * offset + 2];
    let mut trace: Vec<Vec<usize>> = Vec::new();
    let mut steps = 0usize;
    for d in 0..=offset {
        for k in (offset - d..=offset + d).step_by(2) {
            let down = k == offset - d || (k != offset + d && furthest[k - 1] < furthest[k + 1]);
            let mut x = match down {
                true => furthest[k + 1],
                false => furthest[k - 1] + 1,
            };
            let mut y = (x + offset).checked_sub(k)?;
            while x < n && y < m && before[x] == after[y] {
                x += 1;
                y += 1;
                steps += 1;
            }
            furthest[k] = x;
            if x >= n && y >= m {
                trace.push(furthest[offset - d..=offset + d].to_vec());
                return Some(walk_back(&trace, n, m, offset));
            }
            steps += 1;
            if steps > MAX_STEPS {
                return None;
            }
        }
        trace.push(furthest[offset - d..=offset + d].to_vec());
    }
    None
}

/// The script [`edit_script`]'s search found, walked back from the end of
/// both sequences through how far each diagonal reached at each length.
fn walk_back(trace: &[Vec<usize>], n: usize, m: usize, offset: usize) -> Vec<Step> {
    let mut script = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (1..trace.len()).rev() {
        // The previous length's diagonals start at `offset - (d - 1)`.
        let reached = |k: usize| trace[d - 1][k + d - 1 - offset];
        let k = x + offset - y;
        let down = k == offset - d || (k != offset + d && reached(k - 1) < reached(k + 1));
        let from = match down {
            true => k + 1,
            false => k - 1,
        };
        let from_x = reached(from);
        let from_y = from_x + offset - from;
        let step_x = match down {
            true => from_x,
            false => from_x + 1,
        };
        while x > step_x {
            script.push(Step::Keep);
            x -= 1;
        }
        script.push(match down {
            true => Step::Add,
            false => Step::Remove,
        });
        (x, y) = (from_x, from_y);
    }
    script.extend(std::iter::repeat_n(Step::Keep, x));
    script.reverse();
    script
}

/// How far into a text `git` looks for a nul before calling it binary.
const BINARY_PROBE: usize = 8_000;

fn is_binary(text: &str) -> bool {
    text.as_bytes()
        .iter()
        .take(BINARY_PROBE)
        .any(|&byte| byte == 0)
}

/// The most steps the diff may take before the change is refused.
///
/// A step is one diagonal tried or one matching line followed, so the budget
/// grows with how much the texts differ times how long they are, not with the
/// size of the file alone: a two-line change in a fifty-thousand-line file is
/// a few hundred thousand steps, and seven hundred lines replaced by seven
/// hundred others are just inside the million. Measured in a release build on
/// an Apple M2 Pro, a million steps — those seven hundred lines, or a thousand
/// lines reversed — took 4 to 5 milliseconds on an idle machine and 10 to 17
/// on one busy with other builds: at worst about one frame, which a
/// replacement made between two frames can afford. Above it the change is
/// reported as one whose size the backend did not state, because a redraw
/// that waits on a diff is a redraw the operator watches stall.
const MAX_STEPS: usize = 1_000_000;

/// How many lines the two sequences have in common, in order, or `None`
/// where finding out would take more than [`MAX_STEPS`].
///
/// Myers' greedy diff: it finds the fewest lines that must be removed and
/// added, `d`, by trying every edit script of length 0, 1, 2 … in turn, so
/// its work grows with `d` rather than with the product of the lengths. The
/// longest common subsequence is what the two lengths share once those `d`
/// lines are set aside.
fn common_lines(before: &[&str], after: &[&str]) -> Option<usize> {
    let (n, m) = (before.len(), after.len());
    if n == 0 || m == 0 {
        return Some(0);
    }

    // Diagonal `k` holds the points where the line of `before` minus the line
    // of `after` is `k - offset`; the shift keeps it an index. `furthest[k]`
    // is how far along `before` the best script of the current length
    // reaches on that diagonal.
    let offset = n + m;
    let mut furthest = vec![0usize; 2 * offset + 2];
    let mut steps = 0usize;
    for d in 0..=offset {
        for k in (offset - d..=offset + d).step_by(2) {
            let down = k == offset - d || (k != offset + d && furthest[k - 1] < furthest[k + 1]);
            let mut x = match down {
                true => furthest[k + 1],
                false => furthest[k - 1] + 1,
            };
            let mut y = (x + offset).checked_sub(k)?;
            while x < n && y < m && before[x] == after[y] {
                x += 1;
                y += 1;
                steps += 1;
            }
            furthest[k] = x;
            if x >= n && y >= m {
                return Some((n + m - d) / 2);
            }
            steps += 1;
            if steps > MAX_STEPS {
                return None;
            }
        }
    }
    None
}

fn common_prefix(before: &[&str], after: &[&str]) -> usize {
    before.iter().zip(after).take_while(|(a, b)| a == b).count()
}

fn common_suffix(before: &[&str], after: &[&str]) -> usize {
    before
        .iter()
        .rev()
        .zip(after.iter().rev())
        .take_while(|(a, b)| a == b)
        .count()
}

/// One line of a [`Hunk`], and which side of the change it is on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Line {
    /// Unchanged: in the file before the change and after it.
    Context(String),
    /// In the file before the change and not after it.
    Removed(String),
    /// In the file after the change and not before it.
    Added(String),
}

impl Line {
    /// The line's text, without its terminator.
    pub fn text(&self) -> &str {
        match self {
            Self::Context(text) | Self::Removed(text) | Self::Added(text) => text,
        }
    }
}

/// A run of changed lines and the unchanged lines around them, placed in the
/// file: what a unified diff prints under one `@@` header.
///
/// Built only from what a backend reported about the change. A backend that
/// did not send the lines produces no hunk at all — never one rebuilt from the
/// file on disk, which by the time anyone reads it may hold a later edit.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Hunk {
    old_start: u64,
    new_start: u64,
    lines: Vec<Line>,
}

impl Hunk {
    /// A hunk whose lines agree with the counts its header states, or `None`
    /// where they do not.
    ///
    /// `old_start` and `new_start` are one-based line numbers, as a unified
    /// diff writes them; `old_len` and `new_len` are how many lines the hunk
    /// says it spans on each side. A header and a body that disagree mean the
    /// report was cut or misread, and a diff drawn from it would number lines
    /// that are not where it says — so it is refused rather than drawn.
    pub fn checked(
        old_start: u64,
        old_len: u64,
        new_start: u64,
        new_len: u64,
        lines: Vec<Line>,
    ) -> Option<Self> {
        let hunk = Self {
            old_start,
            new_start,
            lines,
        };
        let (old, new) = hunk.spans();
        (old == old_len && new == new_len).then_some(hunk)
    }

    /// The whole of a file that did not exist before, as one hunk of added
    /// lines. `None` for an empty file, which has no line to show.
    pub fn created(content: &str) -> Option<Self> {
        let lines: Vec<Line> = content.lines().map(|l| Line::Added(l.to_owned())).collect();
        (!lines.is_empty()).then_some(Self {
            old_start: 0,
            new_start: 1,
            lines,
        })
    }

    /// The first line the hunk covers in the file before the change.
    pub fn old_start(&self) -> u64 {
        self.old_start
    }

    /// The first line the hunk covers in the file after the change.
    pub fn new_start(&self) -> u64 {
        self.new_start
    }

    /// The lines, in the order a unified diff prints them.
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// How many lines the hunk spans before the change and after it.
    fn spans(&self) -> (u64, u64) {
        self.lines
            .iter()
            .fold((0u64, 0u64), |(old, new), line| match line {
                Line::Context(_) => (old.saturating_add(1), new.saturating_add(1)),
                Line::Removed(_) => (old.saturating_add(1), new),
                Line::Added(_) => (old, new.saturating_add(1)),
            })
    }
}

/// Lines added and removed across `hunks`, as `(added, removed)`.
///
/// A hunk is already a diff, so its own markers are the count: a line the
/// backend removed and added again differs in something the hunk's text does
/// not carry — its terminator, or the newline a last line gained or lost —
/// and that is a change `git` counts too.
///
/// `None` where there are no hunks.
pub fn hunks_changed(hunks: &[Hunk]) -> Option<(u64, u64)> {
    if hunks.is_empty() {
        return None;
    }
    Some(hunks.iter().flat_map(Hunk::lines).fold(
        (0u64, 0u64),
        |(added, removed), line| match line {
            Line::Context(_) => (added, removed),
            Line::Removed(_) => (added, removed.saturating_add(1)),
            Line::Added(_) => (added.saturating_add(1), removed),
        },
    ))
}

/// Where a session's own change sits in a file, numbered as the file is now:
/// what an editor marks beside the lines.
///
/// Kept from the hunks the backend reported and carried through each later
/// change to the file by [`rebased`], so a mark follows its lines as other
/// edits move them. Never read off the file on disk, which may hold edits
/// nobody reported — and since it may, each line the session added carries
/// a [`line_hash`] of what it wrote there, so an editor marks a line of the
/// file as the session's only where it still holds that, and can tell that a
/// change nobody reported — a `sed -i`, a formatter, a checkout — moved the
/// lines from where the marks say, where a moved line's text differs. Where
/// it does not, it cannot: a file shifted by an unreported edit can hold
/// the same text — a blank line, a `}` — at the line a mark names, and that
/// line is marked the session's though the session did not write it there.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Mark {
    /// Lines the session added, one-based from `start`: what it wrote,
    /// including what it wrote in place of lines it removed. `lines` holds
    /// the [`line_hash`] of each, in order, so the mark covers
    /// `start..start + lines.len()`.
    Added {
        /// The first line.
        start: u64,
        /// What the session wrote on each line, hashed.
        lines: Vec<u64>,
    },
    /// Lines the session removed with nothing written in their place, which
    /// stood just above this line — one past the last line where they were
    /// the file's end.
    RemovedAbove(u64),
}

impl Mark {
    /// The lines an added mark covers, `start..end`; `None` for a removal.
    pub fn added(&self) -> Option<Range<u64>> {
        match self {
            Mark::Added { start, lines } => Some(*start..end_of(*start, lines)),
            Mark::RemovedAbove(_) => None,
        }
    }

    /// The [`line_hash`] of what the session wrote on line `line`, where
    /// this is an added mark that covers it.
    pub fn wrote(&self, line: u64) -> Option<u64> {
        match self {
            Mark::Added { start, lines } => {
                let at = usize::try_from(line.checked_sub(*start)?).ok()?;
                lines.get(at).copied()
            }
            Mark::RemovedAbove(_) => None,
        }
    }

    /// Where the mark sits, for ordering: a removal above a line comes before
    /// the line.
    pub fn place(&self) -> (u64, bool) {
        match self {
            Mark::RemovedAbove(line) => (*line, false),
            Mark::Added { start, .. } => (*start, true),
        }
    }
}

/// One past the last line of a run of `lines` from `start`.
fn end_of(start: u64, lines: &[u64]) -> u64 {
    start.saturating_add(u64::try_from(lines.len()).unwrap_or(u64::MAX))
}

/// What a [`Mark::Added`] keeps of a line's text: its 64-bit FNV-1a hash,
/// over the line's UTF-8 bytes without its terminator, a carriage return
/// before the line break left out with it.
///
/// FNV-1a rather than the standard library's hasher, whose keys are random
/// per process and whose algorithm may change between releases: a session
/// read back folds its marks again, and they must say what they said live.
/// A carriage return is left out because a file's lines are read without
/// their endings whichever way they end, and a backend may report a CRLF
/// file's lines either way.
///
/// A hash says what a line holds, not which line it is: two lines of
/// different text hash alike one time in 2⁶⁴, but two of the same text
/// always do, so a line checked against what the session wrote at its
/// number passes wherever it holds that text — the session's own line, or a
/// blank line or a `}` an edit nobody reported moved there ([`Mark`]).
pub fn line_hash(text: &str) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let text = text.strip_suffix('\r').unwrap_or(text);
    text.bytes().fold(OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    })
}

/// `marks`, numbered as a file was, carried through the change `hunks` made
/// to it, with that change's own marks added: a run of added lines as
/// [`Mark::Added`], and a run of removed lines with none added among them as
/// [`Mark::RemovedAbove`].
///
/// A marked line the change kept moves to where it now stands, with the
/// hash of what the session wrote there; one it removed is no longer marked.
/// Runs that touch are one run. A removal of lines that were all the
/// session's own is not marked, since those lines were never the file's; one
/// that took any of the file's own lines is, wherever it now stands — between
/// two of the session's lines too. The result is in the file's order. Hunks
/// that carry no lines change nothing, so `marks` come back as they were.
///
/// `None` where the hunks are not one change to one file: out of the file's
/// order, overlapping, or numbered so that the lines between them, or before
/// the first, would have changed. Nothing can be carried through such a
/// change, and a caller holds no marks rather than marks in the wrong place.
pub fn rebased(marks: &[Mark], hunks: &[Hunk]) -> Option<Vec<Mark>> {
    let change = Change::of(hunks)?;
    let mut carried: Vec<Mark> = marks.iter().flat_map(|mark| change.carry(mark)).collect();
    let written = Written::of(marks);
    carried.extend(change.made);
    carried.extend(
        change
            .removed
            .into_iter()
            .filter(|(_, lines)| !written.holds(lines))
            .map(|(above, _)| Mark::RemovedAbove(above)),
    );
    Some(tidied(carried))
}

/// The lines a file's marks say the session wrote, in runs in the file's
/// order, numbered as the file was before a change.
struct Written(Vec<Range<u64>>);

impl Written {
    fn of(marks: &[Mark]) -> Self {
        let mut runs: Vec<Range<u64>> = marks.iter().filter_map(Mark::added).collect();
        runs.sort_by_key(|lines| lines.start);
        Self(runs)
    }

    /// Whether every one of `lines` is one the session wrote.
    fn holds(&self, lines: &Range<u64>) -> bool {
        let mut from = lines.start;
        let at = self.0.partition_point(|run| run.end <= from);
        for run in self.0.get(at..).unwrap_or_default() {
            if from >= lines.end || run.start > from {
                break;
            }
            from = from.max(run.end);
        }
        from >= lines.end
    }
}

/// One change to a file, read as where each line it kept went and what it
/// marked itself.
struct Change {
    /// Every line the change kept, in runs: before, between, inside and
    /// after its hunks, the last run reaching the end of the numbering.
    kept: Vec<Kept>,
    /// The change's own added runs, numbered as it left the file.
    made: Vec<Mark>,
    /// Each run of lines the change removed with none added in their
    /// place: the line they stood above as it left the file, and the lines
    /// they were as the file was.
    removed: Vec<(u64, Range<u64>)>,
}

/// A run of lines a change kept: `old` as the file was, starting at `new`
/// as the change left it.
struct Kept {
    old: Range<u64>,
    new: u64,
}

impl Kept {
    /// Where line `old`, inside this run, now stands.
    fn moved(&self, old: u64) -> u64 {
        self.new.saturating_add(old.saturating_sub(self.old.start))
    }
}

impl Change {
    fn of(hunks: &[Hunk]) -> Option<Self> {
        let mut change = Change {
            kept: Vec::new(),
            made: Vec::new(),
            removed: Vec::new(),
        };
        let (mut old, mut new) = (1u64, 1u64);
        for hunk in hunks {
            let (old_len, new_len) = hunk.spans();
            let old_first = first_line(hunk.old_start, old_len);
            let new_first = first_line(hunk.new_start, new_len);
            let unchanged = old_first.checked_sub(old)?;
            if new.checked_add(unchanged)? != new_first {
                return None;
            }
            change.keep(old..old_first, new);
            (old, new) = change.walk(hunk, old_first, new_first);
        }
        change.keep(old..u64::MAX, new);
        Some(change)
    }

    /// Walks `hunk`'s lines from `old` and `new`, keeping its context lines
    /// and marking each run of changed lines; where the walk ends.
    fn walk(&mut self, hunk: &Hunk, mut old: u64, mut new: u64) -> (u64, u64) {
        let mut run = Run::default();
        for line in hunk.lines() {
            match line {
                Line::Context(_) => {
                    self.ended(std::mem::take(&mut run), new);
                    self.keep(old..old.saturating_add(1), new);
                    old = old.saturating_add(1);
                    new = new.saturating_add(1);
                }
                Line::Removed(_) => {
                    let first = run.removed.as_ref().map_or(old, |lines| lines.start);
                    old = old.saturating_add(1);
                    run.removed = Some(first..old);
                }
                Line::Added(text) => {
                    let (_, lines) = run.added.get_or_insert_with(|| (new, Vec::new()));
                    // A line numbered past the last the numbering can end a
                    // run at cannot be marked.
                    if new < u64::MAX {
                        lines.push(line_hash(text));
                    }
                    new = new.saturating_add(1);
                }
            }
        }
        self.ended(run, new);
        (old, new)
    }

    /// Records the mark `run` leaves, where the next line kept stands at
    /// `next`: its added lines where it added any, and otherwise the lines
    /// it removed, above `next`.
    fn ended(&mut self, run: Run, next: u64) {
        match (run.added, run.removed) {
            (Some((start, lines)), _) => self.made.push(Mark::Added { start, lines }),
            (None, Some(lines)) => self.removed.push((next, lines)),
            (None, None) => {}
        }
    }

    /// Records `old` as kept from `new` on, joined to the run before it
    /// where it carries straight on from it.
    fn keep(&mut self, old: Range<u64>, new: u64) {
        if old.is_empty() {
            return;
        }
        match self.kept.last_mut() {
            Some(last) if last.old.end == old.start && last.moved(old.start) == new => {
                last.old.end = old.end;
            }
            _ => self.kept.push(Kept { old, new }),
        }
    }

    /// `mark` as the change left the file: an added run split around the
    /// lines removed from it, or the removal at the line that kept its place.
    fn carry(&self, mark: &Mark) -> Vec<Mark> {
        match mark {
            Mark::Added { start, lines } => {
                let end = end_of(*start, lines);
                let from = self.kept.partition_point(|kept| kept.old.end <= *start);
                self.kept
                    .get(from..)
                    .unwrap_or_default()
                    .iter()
                    .take_while(|kept| kept.old.start < end)
                    .map(|kept| {
                        let first = (*start).max(kept.old.start);
                        let last = end.min(kept.old.end);
                        Mark::Added {
                            start: kept.moved(first),
                            lines: slice(
                                lines,
                                first.saturating_sub(*start),
                                last.saturating_sub(*start),
                            )
                            .to_vec(),
                        }
                    })
                    .collect()
            }
            Mark::RemovedAbove(line) => {
                let at = self.kept.partition_point(|kept| kept.old.end <= *line);
                self.kept
                    .get(at)
                    .map(|kept| Mark::RemovedAbove(kept.moved((*line).max(kept.old.start))))
                    .into_iter()
                    .collect()
            }
        }
    }
}

/// A run of changed lines in a hunk: the lines it removed, as the file
/// was, and the line the first one added stands at with the hash of each
/// added.
#[derive(Default)]
struct Run {
    removed: Option<Range<u64>>,
    added: Option<(u64, Vec<u64>)>,
}

/// `lines` from the `from`th to before the `to`th.
fn slice(lines: &[u64], from: u64, to: u64) -> &[u64] {
    let (Ok(from), Ok(to)) = (usize::try_from(from), usize::try_from(to)) else {
        return &[];
    };
    lines.get(from..to).unwrap_or_default()
}

/// The first line a side of a hunk covers. A side of no lines is numbered by
/// the line before it, as a unified diff numbers it — `git`'s and the CLI's
/// patches alike, and [`Hunk::created`] — so the line it is placed above is
/// the one after.
fn first_line(start: u64, len: u64) -> u64 {
    match len {
        0 => start.saturating_add(1),
        _ => start,
    }
}

/// `marks` in the file's order, with no empty run, runs that touch joined —
/// a line two runs both claim keeping the first one's hash — and each
/// removal said once.
fn tidied(marks: Vec<Mark>) -> Vec<Mark> {
    let mut added: Vec<(u64, Vec<u64>)> = Vec::new();
    let mut removed: Vec<u64> = Vec::new();
    for mark in marks {
        match mark {
            Mark::Added { lines, .. } if lines.is_empty() => {}
            Mark::Added { start, lines } => added.push((start, lines)),
            Mark::RemovedAbove(line) => removed.push(line),
        }
    }
    added.sort_by_key(|(start, _)| *start);
    let mut joined: Vec<(u64, Vec<u64>)> = Vec::with_capacity(added.len());
    for (start, lines) in added {
        match joined.last_mut() {
            Some((last_start, last)) if start <= end_of(*last_start, last) => {
                let held = end_of(*last_start, last).saturating_sub(start);
                last.extend(
                    lines
                        .iter()
                        .skip(usize::try_from(held).unwrap_or(usize::MAX)),
                );
            }
            _ => joined.push((start, lines)),
        }
    }
    removed.sort_unstable();
    removed.dedup();
    let mut tidied: Vec<Mark> = joined
        .into_iter()
        .map(|(start, lines)| Mark::Added { start, lines })
        .chain(removed.into_iter().map(Mark::RemovedAbove))
        .collect();
    tidied.sort_by_key(Mark::place);
    tidied
}

/// The hunks of a file that held `before` and holds `after`: one hunk over
/// the lines from the first that differs to the last, each line between
/// that both share as context, numbered as git numbers a hunk — a side
/// with no lines starts at the line before it. Empty where nothing differs.
///
/// `None` where either text is binary, or the two differ too much to
/// compare in a moment, as [`lines_changed`] says.
pub fn file_hunks(before: &str, after: &str) -> Option<Vec<Hunk>> {
    if is_binary(before) || is_binary(after) {
        return None;
    }
    let old: Vec<&str> = before.split_inclusive('\n').collect();
    let new: Vec<&str> = after.split_inclusive('\n').collect();
    let head = common_prefix(&old, &new);
    let tail = common_suffix(&old[head..], &new[head..]);
    let middle = (&old[head..old.len() - tail], &new[head..new.len() - tail]);
    if middle.0.is_empty() && middle.1.is_empty() {
        return Some(Vec::new());
    }
    let script = edit_script(middle.0, middle.1)?;
    let (mut removed, mut added) = (middle.0.iter(), middle.1.iter());
    let mut lines = Vec::new();
    let mut run: (Vec<Line>, Vec<Line>) = (Vec::new(), Vec::new());
    for step in script {
        match step {
            Step::Keep => {
                lines.append(&mut run.0);
                lines.append(&mut run.1);
                added.next();
                lines.extend(removed.next().map(|l| context(l)));
            }
            Step::Remove => run.0.extend(removed.next().map(|l| Line::Removed(bare(l)))),
            Step::Add => run.1.extend(added.next().map(|l| Line::Added(bare(l)))),
        }
    }
    lines.append(&mut run.0);
    lines.append(&mut run.1);
    let head = head as u64;
    let (old_len, new_len) = (middle.0.len() as u64, middle.1.len() as u64);
    let start = |len: u64| match len {
        0 => head,
        _ => head.saturating_add(1),
    };
    Hunk::checked(start(old_len), old_len, start(new_len), new_len, lines).map(|hunk| vec![hunk])
}

/// `marks` carried through a change to the file that was not the session's
/// own — the operator's save — `hunks` its lines: each line a mark covers
/// that the change kept moved to where it now stands, one it removed no
/// longer marked, and none of the change's own lines marked, since the
/// session wrote none of them.
///
/// `None` where the hunks are not one change to one file, as [`rebased`]
/// says.
pub fn carried(marks: &[Mark], hunks: &[Hunk]) -> Option<Vec<Mark>> {
    let change = Change::of(hunks)?;
    Some(tidied(
        marks.iter().flat_map(|mark| change.carry(mark)).collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(text: &str) -> Line {
        Line::Context(text.to_owned())
    }
    fn removed(text: &str) -> Line {
        Line::Removed(text.to_owned())
    }
    fn added(text: &str) -> Line {
        Line::Added(text.to_owned())
    }

    #[test]
    fn a_hunk_whose_lines_match_its_header_is_kept() {
        let hunk = Hunk::checked(
            1,
            2,
            1,
            2,
            vec![context("alpha"), removed("beta"), added("gamma")],
        )
        .expect("two lines each side, as the header says");
        assert_eq!(hunk.old_start(), 1);
        assert_eq!(hunk.new_start(), 1);
        assert_eq!(hunk.lines().len(), 3);
    }

    /// A body cut short would number every line after the cut wrongly.
    #[test]
    fn a_hunk_whose_lines_disagree_with_its_header_is_refused() {
        assert_eq!(
            Hunk::checked(
                1,
                3,
                1,
                2,
                vec![context("alpha"), removed("beta"), added("gamma")]
            ),
            None
        );
        assert_eq!(
            Hunk::checked(
                1,
                2,
                1,
                1,
                vec![context("alpha"), removed("beta"), added("gamma")]
            ),
            None
        );
    }

    #[test]
    fn a_created_file_is_one_hunk_of_added_lines_and_an_empty_one_is_none() {
        let hunk = Hunk::created("one\ntwo\n").expect("two lines");
        assert_eq!(hunk.old_start(), 0);
        assert_eq!(hunk.new_start(), 1);
        assert_eq!(hunk.lines(), &[added("one"), added("two")]);
        assert_eq!(Hunk::created(""), None);
    }

    /// The same edit counts the same whether the backend sent the two texts
    /// or the hunks, which is what lets a replacement made everywhere in a
    /// file be counted at all.
    #[test]
    fn hunks_are_counted_by_the_same_arithmetic_as_two_texts() {
        let hunks = [
            Hunk::checked(
                5,
                3,
                5,
                3,
                vec![context("a"), removed("old()"), added("new()"), context("b")],
            )
            .expect("the hunk's counts match its lines"),
            Hunk::checked(
                20,
                1,
                20,
                2,
                vec![removed("old()"), added("new()"), added("more()")],
            )
            .expect("the hunk's counts match its lines"),
        ];
        assert_eq!(hunks_changed(&hunks), Some((3, 2)));
        assert_eq!(hunks_changed(&[]), None);
    }

    #[test]
    fn a_line_replaced_by_two_reads_as_two_added_and_one_removed() {
        assert_eq!(lines_changed("gamma", "gamma one\ngamma two"), Some((2, 1)));
    }

    #[test]
    fn a_trailing_newline_terminates_the_last_line_rather_than_starting_one() {
        assert_eq!(lines_changed("", "one line\n"), Some((1, 0)));
        assert_eq!(lines_changed("one line", ""), Some((0, 1)));
        assert_eq!(lines_changed("a\nb\n", "a\nb\nc\n"), Some((1, 0)));
    }

    /// Each row was measured with `git diff --no-index --numstat` on two files
    /// holding exactly these bytes; `None` is the `-  -` git prints for a
    /// binary file.
    #[test]
    fn line_ending_final_newline_and_binary_changes_count_as_git_counts_them() {
        let cases = [
            ("crlf to lf", "a\r\nb\r\nc\r\n", "a\nb\nc\n", Some((3, 3))),
            ("lf to crlf", "a\nb\n", "a\r\nb\r\n", Some((2, 2))),
            ("final newline dropped", "a\nb\n", "a\nb", Some((1, 1))),
            ("final newline added", "a\nb", "a\nb\n", Some((1, 1))),
            ("content with a nul", "a\nb\n", "a\n\0b\n", None),
        ];
        for (case, before, after, git) in cases {
            assert_eq!(lines_changed(before, after), git, "{case}");
        }
    }

    /// A nul past the first 8000 bytes is not where git looks, so the file is
    /// still text to it.
    #[test]
    fn a_nul_past_where_git_looks_leaves_the_file_text() {
        // Bytes 0..7999 are the 8000 git looks at; the nul is byte 8000, the
        // first it does not.
        let before = format!("{}\n", "x".repeat(7_999));
        let after = format!("{before}\0\n");
        assert_eq!(after.find('\0'), Some(8_000));
        assert_eq!(lines_changed(&before, &after), Some((1, 0)));
    }

    /// The 8000th byte is the last git looks at, so a nul there makes the
    /// file binary.
    #[test]
    fn a_nul_in_the_last_byte_git_looks_at_makes_the_file_binary() {
        let before = format!("{}\n", "x".repeat(7_999));
        let after = format!("{}\0\n", "x".repeat(7_999));
        assert_eq!(lines_changed(&before, &after), None);
    }

    /// Two changes far apart leave the whole file between them to compare, and
    /// that is still cheap when the files are mostly the same.
    #[test]
    fn two_changes_far_apart_in_a_large_file_are_counted() {
        let before: String = (0..50_000).map(|i| format!("line {i}\n")).collect();
        let after = before.replacen("line 0\n", "line zero\n", 1).replacen(
            "line 49999\n",
            "line last\n",
            1,
        );
        assert_eq!(lines_changed(&before, &after), Some((2, 2)));
    }

    /// An edit's two texts sit in a file whose text after them is the same on
    /// both sides, so their last lines are not told apart by a terminator the
    /// file supplies.
    #[test]
    fn a_replacement_inside_a_file_reads_its_last_lines_as_continued_by_the_file() {
        assert_eq!(replacement_changed("a\nb", "a\nb\nc"), Some((1, 0)));
        assert_eq!(
            replacement_changed("gamma", "gamma one\ngamma two"),
            Some((2, 1))
        );
        assert_eq!(replacement_changed("drop me\n", ""), Some((0, 1)));
        assert_eq!(replacement_changed("a\r\nb", "a\nb"), Some((1, 1)));
        assert_eq!(replacement_changed("a\n\0", "a\n"), None);
    }

    /// The patch's own markers are the diff: a line removed and added again
    /// with only its terminator changed is a change git counts.
    #[test]
    fn a_hunk_that_rewrites_a_line_unchanged_but_for_its_end_counts_it() {
        let hunk = Hunk::checked(1, 2, 1, 2, vec![context("a"), removed("b"), added("b")])
            .expect("the hunk's counts match its lines");
        assert_eq!(hunks_changed(&[hunk]), Some((1, 1)));
    }

    #[test]
    fn unchanged_text_changes_nothing() {
        assert_eq!(lines_changed("a\nb\nc", "a\nb\nc"), Some((0, 0)));
        assert_eq!(lines_changed("", ""), Some((0, 0)));
    }

    /// The point of the longest common subsequence: a replacement that keeps
    /// lines in the middle is not counted as replacing all of them.
    #[test]
    fn lines_kept_in_the_middle_are_not_counted_as_changed() {
        assert_eq!(
            lines_changed("keep\ndrop\nkeep too", "keep\nkeep too"),
            Some((0, 1))
        );
        assert_eq!(
            lines_changed("one\ntwo\nthree", "one\ninserted\ntwo\nthree"),
            Some((1, 0))
        );
    }

    /// The longest common subsequence by the whole table, which is too slow
    /// to ship and too plain to be wrong.
    fn common_by_table(before: &[&str], after: &[&str]) -> usize {
        let mut table = vec![vec![0usize; after.len() + 1]; before.len() + 1];
        for (i, b) in before.iter().enumerate() {
            for (j, a) in after.iter().enumerate() {
                table[i + 1][j + 1] = match b == a {
                    true => table[i][j] + 1,
                    false => table[i][j + 1].max(table[i + 1][j]),
                };
            }
        }
        table[before.len()][after.len()]
    }

    /// Every pair of short sequences over three lines, which covers each way
    /// a script can run into the edge of the grid.
    #[test]
    fn the_diff_finds_the_same_common_lines_as_the_whole_table() {
        let alphabet = ["a", "b", "c"];
        let sequences: Vec<Vec<&str>> = (0..=4u32)
            .flat_map(|len| {
                (0..3usize.pow(len)).map(move |mut code| {
                    (0..len)
                        .map(|_| {
                            let line = alphabet[code % 3];
                            code /= 3;
                            line
                        })
                        .collect()
                })
            })
            .collect();
        for before in &sequences {
            for after in &sequences {
                assert_eq!(
                    common_lines(before, after),
                    Some(common_by_table(before, after)),
                    "{before:?} against {after:?}"
                );
            }
        }
    }

    #[test]
    fn a_moved_line_is_one_removal_and_one_addition() {
        assert_eq!(lines_changed("a\nb\nc\n", "b\nc\na\n"), Some((1, 1)));
    }

    #[test]
    fn a_replacement_too_large_to_compare_exactly_is_refused_not_guessed() {
        let before: String = (0..3_000)
            .map(|i| format!("before {i}\n"))
            .collect::<String>();
        let after: String = (0..3_000)
            .map(|i| format!("after {i}\n"))
            .collect::<String>();
        assert_eq!(lines_changed(&before, &after), None);
    }

    /// The trim is what keeps a large file with a small edit inside the cap,
    /// so a big file is not reported as a change of unstated size.
    #[test]
    fn a_small_edit_inside_a_large_file_is_still_counted() {
        let before: String = (0..5_000).map(|i| format!("line {i}\n")).collect();
        let after = before.replace("line 2500\n", "line 2500\nline 2500b\n");
        assert_eq!(lines_changed(&before, &after), Some((1, 0)));
    }

    #[test]
    fn replacing_nothing_is_a_pure_insertion() {
        assert_eq!(replacement_changed("", "line1\nline2"), Some((2, 0)));
        assert_eq!(replacement_changed("", "x\ny\n"), Some((2, 0)));
        assert_eq!(replacement_changed("", "x"), Some((1, 0)));
        assert_eq!(replacement_changed("", ""), Some((0, 0)));
    }

    fn removed_lines(lines: &[Line]) -> u64 {
        lines
            .iter()
            .filter(|l| matches!(l, Line::Removed(_)))
            .count() as u64
    }

    fn added_lines(lines: &[Line]) -> u64 {
        lines.iter().filter(|l| matches!(l, Line::Added(_))).count() as u64
    }

    /// The side of a replacement its lines say it had, before or after.
    fn side(lines: &[Line], before: bool) -> Vec<&str> {
        lines
            .iter()
            .filter(|line| match line {
                Line::Context(_) => true,
                Line::Removed(_) => before,
                Line::Added(_) => !before,
            })
            .map(Line::text)
            .collect()
    }

    #[test]
    fn a_replaced_line_reads_as_removed_then_added_between_what_is_kept() {
        assert_eq!(
            replacement_lines("a\nb\nc", "a\nx\nc"),
            Some(vec![context("a"), removed("b"), added("x"), context("c")])
        );
        assert_eq!(
            replacement_lines("beta", "gamma"),
            Some(vec![removed("beta"), added("gamma")])
        );
    }

    /// Nothing replaced is text put where there was none, and the lines it is
    /// drawn as are the lines it is counted as, whether or not it ends in a
    /// newline: a count that added a blank line for one read one more than
    /// `git diff --numstat` and the diff beside it.
    #[test]
    fn an_insertion_is_counted_as_the_lines_it_is_drawn_as() {
        for new in ["x", "x\ny", "x\ny\n", "a\n", "\n", "a\n\n", "a\n\nb"] {
            let lines = replacement_lines("", new).expect("small texts are compared");
            assert_eq!(
                replacement_changed("", new),
                Some((added_lines(&lines), 0)),
                "{new:?}"
            );
        }
    }

    #[test]
    fn replacement_lines_agree_with_the_count_and_rebuild_both_sides() {
        let texts = [
            "a",
            "a\nb",
            "a\nb\nc",
            "b\nc\na",
            "a\nx\nb\ny\nc",
            "x\ny",
            "a\n\nb",
            "a\r\nb",
            "c\nb\na",
            "a\nb\nc\nd\ne\nf",
        ];
        for old in texts {
            for new in texts {
                let lines = replacement_lines(old, new).expect("small texts are compared");
                assert_eq!(
                    Some((added_lines(&lines), removed_lines(&lines))),
                    replacement_changed(old, new),
                    "{old:?} → {new:?}"
                );
                assert_eq!(side(&lines, true), old.lines().collect::<Vec<_>>());
                assert_eq!(side(&lines, false), new.lines().collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn each_run_of_changes_reads_as_its_removals_and_then_its_additions() {
        let lines = replacement_lines("a\nb\nc\nd", "x\nb\ny\nz")
            .expect("a change this small is within the comparison budget");
        assert_eq!(
            lines,
            [
                removed("a"),
                added("x"),
                context("b"),
                removed("c"),
                removed("d"),
                added("y"),
                added("z"),
            ]
        );
    }

    #[test]
    fn replacing_nothing_reads_as_every_new_line_added() {
        assert_eq!(
            replacement_lines("", "one\ntwo"),
            Some(vec![added("one"), added("two")])
        );
        assert_eq!(replacement_lines("", "one\n"), Some(vec![added("one")]));
        assert_eq!(replacement_lines("", ""), Some(vec![]));
    }

    #[test]
    fn a_binary_or_too_different_replacement_has_no_lines_rather_than_a_guess() {
        assert_eq!(replacement_lines("a\0", "b"), None);
        let before: String = (0..3_000).map(|i| format!("before {i}\n")).collect();
        let after: String = (0..3_000).map(|i| format!("after {i}\n")).collect();
        assert_eq!(replacement_lines(&before, &after), None);
    }

    #[test]
    fn a_small_edit_inside_a_large_replacement_is_still_drawn() {
        let before: String = (0..5_000).map(|i| format!("line {i}\n")).collect();
        let after = before.replace("line 2500\n", "line 2500b\n");
        let lines = replacement_lines(&before, &after).expect("trimmed to the change");
        assert_eq!((added_lines(&lines), removed_lines(&lines)), (1, 1));
        assert_eq!(side(&lines, true), before.lines().collect::<Vec<_>>());
        assert_eq!(side(&lines, false), after.lines().collect::<Vec<_>>());
    }

    /// Twelve hundred lines each, none alike, take about three million steps
    /// to tell apart: more than the budget, and less than ten times it, so a
    /// budget made larger lets it through.
    #[test]
    fn a_change_that_takes_more_than_the_step_budget_has_no_count() {
        let before: String = (0..1_200).map(|i| format!("before {i}\n")).collect();
        let after: String = (0..1_200).map(|i| format!("after {i}\n")).collect();

        assert_eq!(lines_changed(&before, &after), None);
        assert_eq!(replacement_lines(&before, &after), None);
    }

    #[test]
    fn a_replacement_where_only_one_side_ends_a_line_keeps_the_context_line_after_it() {
        assert_eq!(
            replacement_lines("a\n", ""),
            Some(vec![removed("a"), Line::Context(String::new())])
        );
    }

    fn hunk(old_start: u64, old_len: u64, new_start: u64, new_len: u64, lines: Vec<Line>) -> Hunk {
        Hunk::checked(old_start, old_len, new_start, new_len, lines)
            .expect("each test's header counts the lines its body holds")
    }

    /// The session's lines `texts`, written from line `start` on.
    fn wrote(start: u64, texts: &[&str]) -> Mark {
        Mark::Added {
            start,
            lines: texts.iter().map(|text| line_hash(text)).collect(),
        }
    }

    fn marked(marks: &[Mark], hunks: &[Hunk]) -> Vec<Mark> {
        rebased(marks, hunks).expect("the hunks are in the file's order")
    }

    /// `a b c` becomes `a b x c`: the one line added is the fourth's place
    /// less one, line 3.
    #[test]
    fn a_line_inserted_is_marked_where_it_now_stands() {
        let insert = hunk(
            1,
            3,
            1,
            4,
            vec![context("a"), context("b"), added("x"), context("c")],
        );
        assert_eq!(marked(&[], &[insert]), [wrote(3, &["x"])]);
    }

    /// `a b c` becomes `a y c`: a line replaced is a line added, and the one
    /// it replaced is not said removed as well.
    #[test]
    fn a_line_replaced_is_marked_as_added() {
        let replace = hunk(
            1,
            3,
            1,
            3,
            vec![context("a"), removed("b"), added("y"), context("c")],
        );
        assert_eq!(marked(&[], &[replace]), [wrote(2, &["y"])]);
    }

    /// `a b c d` becomes `a b d`: nothing stands where `c` was, so the mark
    /// is the place, above `d`, now line 3.
    #[test]
    fn lines_removed_with_nothing_in_their_place_mark_where_they_were() {
        let remove = hunk(
            1,
            4,
            1,
            3,
            vec![context("a"), context("b"), removed("c"), context("d")],
        );
        assert_eq!(marked(&[], &[remove]), [Mark::RemovedAbove(3)]);
    }

    /// `a b c` becomes `a b`: the place is past the last line, line 3 of a
    /// file of two.
    #[test]
    fn the_last_line_removed_is_marked_below_the_end() {
        let remove = hunk(1, 3, 1, 2, vec![context("a"), context("b"), removed("c")]);
        assert_eq!(marked(&[], &[remove]), [Mark::RemovedAbove(3)]);
    }

    #[test]
    fn a_file_created_is_added_whole() {
        let created = Hunk::created("one\ntwo\n").expect("two lines");
        assert_eq!(marked(&[], &[created]), [wrote(1, &["one", "two"])]);
    }

    /// Lines 5 and 6 were the session's; two lines put above line 1 move
    /// them to 7 and 8, and a removal above line 4 to above line 6.
    #[test]
    fn an_edit_above_moves_what_was_marked_below_it() {
        let top = hunk(1, 1, 1, 3, vec![added("n1"), added("n2"), context("l1")]);
        assert_eq!(
            marked(&[Mark::RemovedAbove(4), wrote(5, &["l5", "l6"])], &[top]),
            [
                wrote(1, &["n1", "n2"]),
                Mark::RemovedAbove(6),
                wrote(7, &["l5", "l6"])
            ]
        );
    }

    /// Lines 2 and 3 were the session's; line 9 replaced moves nothing above it.
    #[test]
    fn an_edit_below_leaves_what_was_marked_above_it() {
        let below = hunk(
            8,
            3,
            8,
            3,
            vec![context("l8"), removed("l9"), added("y"), context("l10")],
        );
        assert_eq!(
            marked(&[wrote(2, &["l2", "l3"])], &[below]),
            [wrote(2, &["l2", "l3"]), wrote(9, &["y"])]
        );
    }

    /// Lines 2 to 4 were the session's and line 3 goes: 2 stays, 4 becomes 3,
    /// and the two are one run again with no removal inside the session's own
    /// lines, which were never the file's.
    #[test]
    fn a_marked_line_removed_goes_and_the_lines_around_it_close_up() {
        let remove = hunk(
            2,
            3,
            2,
            2,
            vec![context("l2"), removed("l3"), context("l4")],
        );
        assert_eq!(
            marked(&[wrote(2, &["l2", "l3", "l4"])], &[remove]),
            [wrote(2, &["l2", "l4"])]
        );
    }

    #[test]
    fn a_marked_line_replaced_is_still_marked() {
        let replace = hunk(
            2,
            3,
            2,
            3,
            vec![context("l2"), removed("l3"), added("y"), context("l4")],
        );
        assert_eq!(
            marked(&[wrote(2, &["l2", "l3", "l4"])], &[replace]),
            [wrote(2, &["l2", "y", "l4"])]
        );
    }

    /// Ten lines: one put after line 1, and line 8 removed, its hunk numbered
    /// against the file the first one left. Line 5, the session's, is now 6;
    /// the removal is above what was line 9, now line 9.
    #[test]
    fn each_hunk_of_one_change_moves_what_follows_it() {
        let first = hunk(1, 2, 1, 3, vec![context("l1"), added("x"), context("l2")]);
        let second = hunk(
            7,
            3,
            8,
            2,
            vec![context("l7"), removed("l8"), context("l9")],
        );
        assert_eq!(
            marked(&[wrote(5, &["l5"])], &[first, second]),
            [wrote(2, &["x"]), wrote(6, &["l5"]), Mark::RemovedAbove(9)]
        );
    }

    /// A side of no lines is numbered as `git` and the CLI number it, by the
    /// line before: `-3,1 +2,0` removes line 3, and `-2,0 +3,1` puts a line
    /// after line 2.
    #[test]
    fn a_hunk_with_no_context_is_placed_by_the_line_before_an_empty_side() {
        let remove = hunk(3, 1, 2, 0, vec![removed("c")]);
        assert_eq!(
            marked(&[wrote(4, &["l4"])], &[remove]),
            [Mark::RemovedAbove(3), wrote(3, &["l4"])]
        );
        let insert = hunk(2, 0, 3, 1, vec![added("x")]);
        assert_eq!(
            marked(&[wrote(3, &["l3"])], &[insert]),
            [wrote(3, &["x", "l3"])]
        );
    }

    #[test]
    fn marks_said_twice_or_touching_are_one_run() {
        let nothing = hunk(1, 1, 1, 1, vec![context("a")]);
        assert_eq!(
            marked(
                &[
                    wrote(4, &["d", "e"]),
                    wrote(2, &["b", "c"]),
                    Mark::RemovedAbove(9),
                    Mark::RemovedAbove(9)
                ],
                &[nothing]
            ),
            [wrote(2, &["b", "c", "d", "e"]), Mark::RemovedAbove(9)]
        );
    }

    /// Lines 2 and 4 were the session's, line 3 the file's own, and line 3
    /// goes: the session's two lines now touch, at lines 2 and 3, and the
    /// file's line that went from between them stood above what is now
    /// line 3 — a removal the session made, which is marked.
    #[test]
    fn a_line_of_the_files_own_removed_between_two_of_the_sessions_is_marked() {
        let remove = hunk(
            2,
            3,
            2,
            2,
            vec![context("l2"), removed("l3"), context("l4")],
        );
        assert_eq!(
            marked(&[wrote(2, &["l2"]), wrote(4, &["l4"])], &[remove]),
            [wrote(2, &["l2", "l4"]), Mark::RemovedAbove(3)]
        );
    }

    /// Hunks of one change are in the file's order and the lines between
    /// them unchanged; ones that are not describe no file, and nothing is
    /// carried through them.
    #[test]
    fn hunks_out_of_order_or_overlapping_carry_nothing() {
        let late = hunk(8, 1, 8, 1, vec![context("l8")]);
        let early = hunk(2, 1, 2, 1, vec![context("l2")]);
        assert_eq!(rebased(&[], &[late.clone(), early]), None);

        let overlapping = hunk(8, 1, 8, 1, vec![context("l8")]);
        assert_eq!(rebased(&[], &[late.clone(), overlapping]), None);

        // The lines before the first hunk are unchanged, so it starts on the
        // same line on both sides.
        let shifted = hunk(3, 1, 5, 1, vec![context("l3")]);
        assert_eq!(rebased(&[], &[shifted]), None);
    }

    /// A line past the last number a line can have cannot be marked, and
    /// is left out rather than numbered from the start again.
    #[test]
    fn a_hunk_at_the_end_of_the_numbering_does_not_wrap() {
        let far = hunk(
            u64::MAX - 1,
            1,
            u64::MAX - 1,
            2,
            vec![context("a"), added("b")],
        );
        assert_eq!(
            marked(&[wrote(1, &["a1", "a2"])], &[far]),
            [wrote(1, &["a1", "a2"])]
        );
    }

    /// The session's own line removed with nothing in its place leaves the
    /// file as it was before the session wrote it there: nothing to mark.
    #[test]
    fn a_line_the_session_wrote_removed_again_leaves_no_mark() {
        let remove = hunk(
            2,
            3,
            2,
            2,
            vec![context("l2"), removed("mine"), context("l4")],
        );
        assert_eq!(marked(&[wrote(3, &["mine"])], &[remove]), []);
    }

    /// FNV-1a's own published values: the offset basis for nothing, and
    /// the hashes of `a` and `foobar`.
    #[test]
    fn a_line_is_hashed_with_fnv_1a_over_its_bytes_without_a_carriage_return() {
        assert_eq!(line_hash(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(line_hash("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(line_hash("foobar"), 0x8594_4171_f739_67e8);
        assert_eq!(line_hash("a\r"), line_hash("a"));
        assert_ne!(line_hash("a "), line_hash("a"));
    }

    #[test]
    fn an_added_mark_says_what_the_session_wrote_on_each_of_its_lines() {
        let mark = wrote(3, &["x", "y"]);
        assert_eq!(mark.wrote(2), None);
        assert_eq!(mark.wrote(3), Some(line_hash("x")));
        assert_eq!(mark.wrote(4), Some(line_hash("y")));
        assert_eq!(mark.wrote(5), None);
        assert_eq!(Mark::RemovedAbove(3).wrote(3), None);
    }

    #[test]
    fn the_hunk_of_two_whole_texts_is_numbered_as_git_numbers_it_and_counts_as_it_counts() {
        let before = "a\nb\nc\nd\ne\n";
        let after = "a\nB\nc\nd\nx\ne\n";
        let hunks = file_hunks(before, after).expect("comparable");
        assert_eq!(hunks.len(), 1);
        assert_eq!((hunks[0].old_start(), hunks[0].new_start()), (2, 2));
        assert_eq!(hunks_changed(&hunks), lines_changed(before, after));
        assert_eq!(hunks_changed(&hunks), Some((2, 1)));
        assert_eq!(file_hunks(before, before), Some(Vec::new()));

        let appended = file_hunks("a\n", "a\nb\n").expect("comparable");
        assert_eq!((appended[0].old_start(), appended[0].new_start()), (1, 2));
        let emptied = file_hunks("a\n", "").expect("comparable");
        assert_eq!((emptied[0].old_start(), emptied[0].new_start()), (1, 0));
        assert_eq!(file_hunks("a\0", "b"), None, "binary");
    }

    #[test]
    fn marks_carried_through_someone_elses_change_move_and_mark_none_of_its_lines() {
        let session = vec![Mark::Added {
            start: 4,
            lines: vec![line_hash("d")],
        }];
        let before = "a\nb\nc\nd\n";
        let after = "top\na\nb\nc\nd\n";
        let hunks = file_hunks(before, after).expect("comparable");
        assert_eq!(
            carried(&session, &hunks),
            Some(vec![Mark::Added {
                start: 5,
                lines: vec![line_hash("d")],
            }]),
            "the session's line moved down; the line put in above is not marked"
        );
        let rewrote = file_hunks(before, "a\nb\nc\nD\n").expect("comparable");
        assert_eq!(
            carried(&session, &rewrote),
            Some(Vec::new()),
            "rewritten, no longer the session's"
        );
    }
}
