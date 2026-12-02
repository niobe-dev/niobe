// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The goal the operator set, in words: what the rule above the composer
//! says of it while it is set, and what the transcript keeps once a check
//! found it met.
//!
//! Every word of a verdict is the backend's: the checks and their reasons
//! come from the model it asked, and none is reached here.

use crate::theme::Theme;
use niobe_core::goal::{Goal, Standing};
use ratatui::style::Style;
use ratatui::text::Span;

/// What the rule above the composer says of `goal`, on one line: the mark
/// that names it, in the colour of where it stands, and the rest of what is
/// said of it, dim.
///
/// Nothing is bold and only the mark is in colour: the rule sits right above
/// the prompt, and a sentence of the checking model's in the warning colour
/// read as part of the box the operator types in.
pub(crate) fn status(goal: &Goal, theme: &Theme) -> (Span<'static>, Span<'static>) {
    let condition = one_line(goal.condition());
    let checks = checks(goal.checks());
    let (mark, colour, rest) = match goal.standing() {
        Standing::Pursued { last: None } => ("◎ goal", theme.title, condition),
        Standing::Pursued { last: Some(reason) } => (
            "◎ goal",
            theme.title,
            format!("not met after {checks}: {}", unechoed(&one_line(reason))),
        ),
        Standing::Met { .. } => (
            "✓ goal",
            theme.add,
            format!("met after {checks}: {condition}"),
        ),
        Standing::Cleared => ("goal", theme.dim, format!("cleared: {condition}")),
    };
    (
        Span::styled(mark, Style::new().fg(colour)),
        Span::styled(format!(" · {rest}"), Style::new().fg(theme.dim)),
    )
}

/// The opening a checking model often gives its reason, which the rule has
/// already said.
const ECHO: &str = "goal not met";

/// `reason` without an opening that says again that the goal is not met,
/// where something follows it, since the rule says so just before it.
fn unechoed(reason: &str) -> &str {
    let (Some(opening), Some(after)) = (reason.get(..ECHO.len()), reason.get(ECHO.len()..)) else {
        return reason;
    };
    if !opening.eq_ignore_ascii_case(ECHO) {
        return reason;
    }
    let rest = after
        .trim_start()
        .trim_start_matches([':', '.', '—', '–', '-'])
        .trim_start();
    // "Goal not metered" is not the echo: the opening must end where a word does.
    let ended = rest.len() < after.len();
    match ended && !rest.is_empty() {
        true => rest,
        false => reason,
    }
}

/// What the transcript keeps of `goal` once a check found it met: the
/// condition, how many checks it took, and why the last one found it met,
/// where the backend recorded that.
pub(crate) fn met(goal: &Goal) -> String {
    let reached = format!(
        "Goal met after {}: {}",
        checks(goal.checks()),
        goal.condition()
    );
    match goal.standing() {
        Standing::Met {
            reason: Some(reason),
        } => format!("{reached}\n\n{reason}"),
        Standing::Met { reason: None } | Standing::Pursued { .. } | Standing::Cleared => reached,
    }
}

/// `count` checks, in words.
fn checks(count: u64) -> String {
    match count {
        1 => "1 check".to_owned(),
        count => format!("{count} checks"),
    }
}

/// `text` with every run of whitespace, line breaks included, made one
/// space, so a condition written over several lines reads on the rule.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use niobe_core::goal::GoalReport;

    fn goal(reports: &[GoalReport]) -> Goal {
        reports
            .iter()
            .fold(None, Goal::after)
            .expect("the reports set a goal")
    }

    fn set() -> GoalReport {
        GoalReport::Set {
            condition: "the tests\npass".to_owned(),
        }
    }

    fn not_met() -> GoalReport {
        GoalReport::NotMet {
            reason: "two\n  fail".to_owned(),
        }
    }

    /// What the rule says of `goal`, as one run of text.
    fn said(goal: &Goal) -> String {
        let (mark, rest) = status(goal, &Theme::default());
        format!("{}{}", mark.content, rest.content)
    }

    #[test]
    fn the_rule_says_the_goal_until_a_check_and_then_the_last_checks_reason() {
        assert_eq!(said(&goal(&[set()])), "◎ goal · the tests pass");
        assert_eq!(
            said(&goal(&[set(), not_met()])),
            "◎ goal · not met after 1 check: two fail"
        );
        assert_eq!(
            said(&goal(&[set(), not_met(), not_met()])),
            "◎ goal · not met after 2 checks: two fail"
        );
    }

    #[test]
    fn the_rule_says_how_the_goal_ended() {
        let met = goal(&[set(), not_met(), GoalReport::Met { reason: None }]);
        assert_eq!(said(&met), "✓ goal · met after 2 checks: the tests pass");
        let cleared = goal(&[set(), GoalReport::Cleared]);
        assert_eq!(said(&cleared), "goal · cleared: the tests pass");
    }

    #[test]
    fn a_reason_that_opens_by_saying_the_goal_is_not_met_is_not_said_twice() {
        for opening in [
            "Goal not met: ",
            "goal not met. ",
            "Goal not met — ",
            "GOAL NOT MET:",
        ] {
            let echoed = goal(&[
                set(),
                GoalReport::NotMet {
                    reason: format!("{opening}only 4 of 20 are done"),
                },
            ]);
            assert_eq!(
                said(&echoed),
                "◎ goal · not met after 1 check: only 4 of 20 are done",
                "{opening:?}"
            );
        }
        let only_the_echo = goal(&[
            set(),
            GoalReport::NotMet {
                reason: "Goal not met.".to_owned(),
            },
        ]);
        assert_eq!(
            said(&only_the_echo),
            "◎ goal · not met after 1 check: Goal not met."
        );
        let goal_not_met_inside = goal(&[
            set(),
            GoalReport::NotMet {
                reason: "Goal not metered yet".to_owned(),
            },
        ]);
        assert_eq!(
            said(&goal_not_met_inside),
            "◎ goal · not met after 1 check: Goal not metered yet"
        );
    }

    #[test]
    fn only_the_mark_is_in_colour_and_nothing_is_bold() {
        let theme = Theme::default();
        let pursued = goal(&[set(), not_met()]);
        let (mark, rest) = status(&pursued, &theme);
        assert_eq!(mark.style, Style::new().fg(theme.title));
        assert_eq!(rest.style, Style::new().fg(theme.dim));
        let met = goal(&[set(), GoalReport::Met { reason: None }]);
        let (mark, rest) = status(&met, &theme);
        assert_eq!(mark.style, Style::new().fg(theme.add));
        assert_eq!(rest.style, Style::new().fg(theme.dim));
    }

    #[test]
    fn the_transcript_keeps_why_the_goal_was_met_where_the_backend_said() {
        let said = goal(&[
            set(),
            GoalReport::Met {
                reason: Some("all 41 pass".to_owned()),
            },
        ]);
        assert_eq!(
            met(&said),
            "Goal met after 1 check: the tests\npass\n\nall 41 pass"
        );
        let unsaid = goal(&[set(), GoalReport::Met { reason: None }]);
        assert_eq!(met(&unsaid), "Goal met after 1 check: the tests\npass");
    }
}
