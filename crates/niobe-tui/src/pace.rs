// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! How fast a plan's usage window is being used, and whether it lasts.
//!
//! The arithmetic behind the line under each window in the Usage pane, apart
//! from the drawing so that each figure can be asserted rather than read off a
//! picture.
//!
//! No backend reports a pace. What one reports is a share of the window and
//! the moment the window starts over, and a window starts its span before that
//! reset: the five-hour window five hours before, the seven-day one a week
//! before. The pace is the share over the time since the window began — its
//! average so far — taken at the moment the share was read, not at the moment
//! the pane is drawn, since nothing has measured the share since. Where that
//! pace would use the rest of the window before it resets is when the window
//! would run out. Both are estimates, and the pane marks them so.

use niobe_core::event::UsageWindow;

/// How long the rolling five-hour window is.
pub const FIVE_HOURS: u64 = 5 * HOUR;

/// How long the seven-day window is. It comes back at the same moment every
/// week.
pub const SEVEN_DAYS: u64 = 7 * DAY;

const HOUR: u64 = 3_600;
const DAY: u64 = 86_400;

/// The share of its span a window has to have run before its pace is worth
/// reading: a twentieth, fifteen minutes of the five-hour window. A percent
/// used in the first minute of a window is a pace that empties it in under
/// two hours, which says nothing about how the rest of it will go.
const SETTLED: u64 = 20;

/// The fastest pace the pane writes out, in percent per unit: a share
/// reported far past the whole would otherwise be hundreds of digits.
const FASTEST_SHOWN: f64 = 999.0;

/// What a window's pace says it comes to before it resets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outlook {
    /// At this pace the window lasts until it starts over.
    Lasts,
    /// At this pace the window is used up at this moment, in seconds since
    /// the Unix epoch, before it starts over.
    RunsOut(u64),
    /// The window is used up already.
    Spent,
}

/// How fast a window has been used since it began, and what that comes to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pace {
    /// The share of the window used per second, on average since it began.
    per_second: f64,
    /// How long the window is, which picks the unit the pace is read in.
    span: u64,
    outlook: Outlook,
}

impl Pace {
    /// What the pace comes to before the window resets.
    pub fn outlook(&self) -> Outlook {
        self.outlook
    }

    /// The pace as the pane writes it, marked as an estimate: `~31%/h` for a
    /// window a day long or shorter, `~6.1%/d` for a longer one, since a week
    /// read by the hour is a column of fractions. Under ten percent it keeps
    /// a tenth, and a pace above nothing that rounds to nothing reads
    /// `<0.1%`, as a share that rounds to nothing reads `<1%`.
    pub fn rate(&self) -> String {
        let (unit, name) = match self.span <= DAY {
            true => (HOUR, "h"),
            false => (DAY, "d"),
        };
        let percent = self.per_second * unit as f64 * 100.0;
        let figure = if percent > FASTEST_SHOWN {
            format!(">{FASTEST_SHOWN:.0}")
        } else if percent == 0.0 {
            "0".to_owned()
        } else if percent < 0.05 {
            "<0.1".to_owned()
        } else if percent < 9.95 {
            format!("{percent:.1}")
        } else {
            format!("{percent:.0}")
        };
        format!("~{figure}%/{name}")
    }
}

/// The pace of `window`, a window `span` seconds long whose share was read at
/// `read_at`, in seconds since the Unix epoch.
///
/// `None` where there is no pace to read: the share is not a number or is
/// below nothing, the backend named no reset, the window had reset by the
/// time the share was read, the reset is further off than the window is long
/// (so the share was read before the window began), or too little of the
/// window had run for its pace to mean anything (see [`SETTLED`]).
pub fn pace(window: UsageWindow, span: u64, read_at: u64) -> Option<Pace> {
    let used = window.utilization;
    if !used.is_finite() || used < 0.0 {
        return None;
    }
    let resets_at = window.resets_at.filter(|&at| at > read_at)?;
    let began = resets_at.checked_sub(span)?;
    let elapsed = read_at.checked_sub(began)?;
    if elapsed < span / SETTLED || elapsed == 0 {
        return None;
    }
    let per_second = used / elapsed as f64;
    Some(Pace {
        per_second,
        span,
        outlook: outlook(used, elapsed, read_at, resets_at),
    })
}

/// Where a window used `used` of itself in its first `elapsed` seconds would
/// be by `resets_at`, at that pace.
fn outlook(used: f64, elapsed: u64, read_at: u64, resets_at: u64) -> Outlook {
    if used >= 1.0 {
        return Outlook::Spent;
    }
    if used == 0.0 {
        return Outlook::Lasts;
    }
    let to_empty = elapsed as f64 * (1.0 - used) / used;
    let to_reset = resets_at - read_at;
    match to_empty < to_reset as f64 {
        // Below `to_reset`, so the seconds fit and the sum stays before it.
        true => Outlook::RunsOut(read_at + to_empty as u64),
        false => Outlook::Lasts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// When the window under test was read: any moment well past the epoch.
    const READ: u64 = 1_790_000_000;

    /// A window `ran` seconds into its `span`, with `used` of it gone.
    fn into(used: f64, ran: u64, span: u64) -> (UsageWindow, u64) {
        let window = UsageWindow {
            utilization: used,
            resets_at: Some(READ - ran + span),
        };
        (window, span)
    }

    fn paced(used: f64, ran: u64, span: u64) -> Option<Pace> {
        let (window, span) = into(used, ran, span);
        pace(window, span, READ)
    }

    #[test]
    fn a_window_half_gone_in_two_hours_runs_out_two_hours_later() {
        let pace = paced(0.5, 2 * HOUR, FIVE_HOURS).expect("two hours in is settled");
        assert_eq!(pace.rate(), "~25%/h");
        assert_eq!(pace.outlook(), Outlook::RunsOut(READ + 2 * HOUR));
    }

    #[test]
    fn a_window_whose_pace_outlasts_its_reset_lasts() {
        let pace = paced(0.2, 2 * HOUR, FIVE_HOURS).expect("two hours in is settled");
        assert_eq!(pace.rate(), "~10%/h");
        assert_eq!(pace.outlook(), Outlook::Lasts);
    }

    #[test]
    fn a_window_that_would_run_out_as_it_resets_lasts() {
        // 40% in two hours empties it in exactly the three hours left.
        let pace = paced(0.4, 2 * HOUR, FIVE_HOURS).expect("two hours in is settled");
        assert_eq!(pace.outlook(), Outlook::Lasts);
    }

    #[test]
    fn an_untouched_window_lasts_at_no_pace() {
        let pace = paced(0.0, 2 * HOUR, FIVE_HOURS).expect("two hours in is settled");
        assert_eq!(pace.rate(), "~0%/h");
        assert_eq!(pace.outlook(), Outlook::Lasts);
    }

    #[test]
    fn a_window_used_up_is_spent_whatever_its_pace() {
        for used in [1.0, 1.4] {
            let pace = paced(used, 2 * HOUR, FIVE_HOURS).expect("two hours in is settled");
            assert_eq!(pace.outlook(), Outlook::Spent);
        }
    }

    #[test]
    fn the_seven_day_window_is_read_by_the_day() {
        let pace = paced(0.18, 3 * DAY, SEVEN_DAYS).expect("three days in is settled");
        assert_eq!(pace.rate(), "~6.0%/d");
        assert_eq!(pace.outlook(), Outlook::Lasts);
    }

    #[test]
    fn a_window_just_begun_has_no_pace_yet() {
        assert_eq!(paced(0.01, 14 * 60, FIVE_HOURS), None);
        assert!(paced(0.01, 15 * 60, FIVE_HOURS).is_some());
        assert_eq!(paced(0.01, 8 * HOUR, SEVEN_DAYS), None);
    }

    #[test]
    fn a_share_that_is_not_one_has_no_pace() {
        for used in [f64::NAN, f64::INFINITY, -0.1] {
            assert_eq!(paced(used, 2 * HOUR, FIVE_HOURS), None, "{used}");
        }
    }

    #[test]
    fn a_window_with_no_reset_or_one_already_come_has_no_pace() {
        let unreset = UsageWindow {
            utilization: 0.5,
            resets_at: None,
        };
        assert_eq!(pace(unreset, FIVE_HOURS, READ), None);
        for resets_at in [READ, READ - 1, 0] {
            let reset = UsageWindow {
                utilization: 0.5,
                resets_at: Some(resets_at),
            };
            assert_eq!(pace(reset, FIVE_HOURS, READ), None, "{resets_at}");
        }
    }

    #[test]
    fn a_share_read_before_its_window_began_has_no_pace() {
        let ahead = UsageWindow {
            utilization: 0.5,
            resets_at: Some(READ + FIVE_HOURS + 1),
        };
        assert_eq!(pace(ahead, FIVE_HOURS, READ), None);
        let at_the_epoch = UsageWindow {
            utilization: 0.5,
            resets_at: Some(HOUR),
        };
        assert_eq!(pace(at_the_epoch, FIVE_HOURS, 0), None);
    }

    #[test]
    fn a_pace_keeps_a_tenth_under_ten_percent_and_says_less_than_one() {
        let rate = |used: f64| {
            paced(used, 4 * HOUR, FIVE_HOURS)
                .expect("four hours in is settled")
                .rate()
        };
        assert_eq!(rate(0.38), "~9.5%/h");
        assert_eq!(rate(0.398), "~10%/h");
        assert_eq!(rate(0.0001), "~<0.1%/h");
        assert_eq!(rate(1e300), "~>999%/h");
    }

    #[test]
    fn a_run_out_moment_is_read_from_when_the_share_was_read() {
        let (window, span) = into(0.5, 2 * HOUR, FIVE_HOURS);
        let later = pace(window, span, READ + HOUR).expect("three hours in is settled");
        // Half in three hours: the other half in three more, past the reset.
        assert_eq!(later.outlook(), Outlook::Lasts);
        assert_eq!(later.rate(), "~17%/h");
    }
}
