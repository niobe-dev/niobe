// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The clock the shell draws by: the wall clock in the menu row, the moment an
//! entry happened, and how long ago that was.
//!
//! The draw never reads the time. The event loop reads it once per tick and
//! hands it in, so a test draws the same frame every time and the frame budget
//! is not spent on a system call — and so that a [`Stamp`] already carries the
//! time of day it resolves to, rather than resolving a timezone under the draw.
//! Where the machine has no timezone to read, there is no local time to show
//! and the shell shows none — a UTC clock presented as the operator's own would
//! be a figure nobody measured, which is the one thing the shell never draws.
//!
//! [`niobe_core::event::Event`] carries no time and this module does not give
//! it one. A live session is stamped as the shell takes an event off the
//! channel; a recorded one is stamped from what the store wrote beside each
//! row, so a session read back off disk shows the times it actually ran at. A
//! log that recorded no times — a JSON Lines log is one — leaves every stamp
//! absent, and the rows that would carry a clock carry none.
//!
//! The two renderings of a duration both live here so that no two panes can
//! disagree about the same figure: [`spent`] for how long something has been
//! running, [`ago`] for how long ago it happened.

use std::fmt;
use std::time::{Duration, SystemTime};

/// A local time of day, to the minute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalTime {
    hour: u8,
    minute: u8,
}

impl LocalTime {
    /// The time, or `None` when it is not a time of day.
    pub fn new(hour: u8, minute: u8) -> Option<Self> {
        (hour < 24 && minute < 60).then_some(Self { hour, minute })
    }

    /// The hour, on a twenty-four hour clock.
    pub fn hour(self) -> u8 {
        self.hour
    }

    /// The minute.
    pub fn minute(self) -> u8 {
        self.minute
    }
}

impl fmt::Display for LocalTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.hour, self.minute)
    }
}

/// A day of the week, so a moment further off than today can be named by one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[allow(
    missing_docs,
    reason = "the variants are the days of the week, which their names say whole"
)]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    /// The weekday `day` days after 1 January 1970, which was a Thursday.
    ///
    /// Taken from the day number rather than asked of the calendar, so that a
    /// moment carries one number and cannot disagree with itself about which
    /// day of the week it is.
    pub fn on(day: i64) -> Self {
        match (day + 3).rem_euclid(7) {
            0 => Self::Monday,
            1 => Self::Tuesday,
            2 => Self::Wednesday,
            3 => Self::Thursday,
            4 => Self::Friday,
            5 => Self::Saturday,
            _ => Self::Sunday,
        }
    }

    /// `Mon`: the three letters a pane names a day by, because a pane that is
    /// forty columns wide has no room for `Monday` beside a time.
    pub fn short(self) -> &'static str {
        match self {
            Self::Monday => "Mon",
            Self::Tuesday => "Tue",
            Self::Wednesday => "Wed",
            Self::Thursday => "Thu",
            Self::Friday => "Fri",
            Self::Saturday => "Sat",
            Self::Sunday => "Sun",
        }
    }
}

/// Where a moment falls on the machine's own calendar and clock: which local
/// day, and the time of day on it.
///
/// The day is what tells `16:40` today apart from `16:40` tomorrow, which is
/// the whole difference between a window that comes back before lunch and one
/// that does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalMoment {
    day: i64,
    time: LocalTime,
}

impl LocalMoment {
    /// A moment at `time` on `day`, which counts days from 1 January 1970 in
    /// the machine's own timezone.
    pub fn new(day: i64, time: LocalTime) -> Self {
        Self { day, time }
    }

    /// The same, from the two halves of a time of day, or `None` when they are
    /// not one.
    pub fn at(day: i64, hour: u8, minute: u8) -> Option<Self> {
        LocalTime::new(hour, minute).map(|time| Self::new(day, time))
    }

    /// Which local day, counted from 1 January 1970.
    pub fn day(self) -> i64 {
        self.day
    }

    /// The time of day.
    pub fn time(self) -> LocalTime {
        self.time
    }

    /// The day of the week this falls on.
    pub fn weekday(self) -> Weekday {
        Weekday::on(self.day)
    }
}

/// The moment something happened, and the time of day that was.
///
/// The time of day is resolved once, when the stamp is made, because resolving
/// it needs the machine's timezone and the draw may not go looking for it. The
/// instant underneath is kept too: a time of day cannot say how long ago
/// something was, and `13:41` twice over is two different moments on two
/// different days.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Stamp {
    at: SystemTime,
    local: Option<LocalMoment>,
}

impl Stamp {
    /// A stamp for a moment whose time of day is already known.
    ///
    /// [`Clock`] is how one is normally made; this is for a caller that has
    /// both halves already, and for tests that need a fixed clock.
    pub fn new(at: SystemTime, local: Option<LocalMoment>) -> Self {
        Self { at, local }
    }

    /// The time of day, where the machine said which timezone it is in.
    pub fn local(self) -> Option<LocalTime> {
        self.local.map(LocalMoment::time)
    }

    /// The local day and time of day, where the machine said which timezone it
    /// is in. What tells one `09:00` from another.
    pub fn moment(self) -> Option<LocalMoment> {
        self.local
    }

    /// The moment itself.
    pub fn at(self) -> SystemTime {
        self.at
    }

    /// How long after `earlier` this stamp is, or `None` when it is not after
    /// it at all.
    ///
    /// A clock that went backwards between two stamps — the operator changed
    /// it, or the machine woke up and was corrected — leaves a duration nobody
    /// can defend, and the shell draws nothing rather than a negative age
    /// rendered as a positive one.
    pub fn since(self, earlier: Stamp) -> Option<Duration> {
        self.at.duration_since(earlier.at).ok()
    }
}

/// Reads the wall clock, in the timezone the machine says it is in.
///
/// The machine's timezone is asked for at every reading rather than once when
/// the clock is made: a session stays open while the operator flies east or
/// changes the zone in the system's settings, and a clock that kept the zone
/// it started in would draw the wall clock and every reset time hours off from
/// the one on their wall. Asking is cheap — the timezone library keeps the
/// answer for a few minutes and only then looks at the disk again — so the
/// event loop's ten readings a second cost a lock each.
#[derive(Clone)]
pub struct Clock {
    zone: Zone,
}

/// Where a clock gets the timezone a reading is resolved in.
#[derive(Clone)]
enum Zone {
    /// The machine's own, asked for again at every reading.
    System,
    /// One offset from UTC, which never moves.
    Fixed(jiff::tz::TimeZone),
    /// Whatever the test's function answers at the moment of the reading.
    #[cfg(test)]
    Asked(std::sync::Arc<dyn Fn() -> Option<jiff::tz::TimeZone> + Send + Sync>),
}

impl Zone {
    /// The timezone a reading made now is resolved in, where there is one.
    fn now(&self) -> Option<jiff::tz::TimeZone> {
        match self {
            Self::System => jiff::tz::TimeZone::try_system().ok(),
            Self::Fixed(zone) => Some(zone.clone()),
            #[cfg(test)]
            Self::Asked(ask) => ask(),
        }
    }
}

impl fmt::Debug for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let zone = match &self.zone {
            Zone::System => "system",
            Zone::Fixed(_) => "fixed",
            #[cfg(test)]
            Zone::Asked(_) => "asked",
        };
        f.debug_struct("Clock").field("zone", &zone).finish()
    }
}

impl Clock {
    /// A clock in the machine's own timezone, where it names one, and in the
    /// one it names at the moment of each reading.
    pub fn system() -> Self {
        Self { zone: Zone::System }
    }

    /// A clock at a fixed offset from UTC, in seconds east of it, or `None`
    /// when that is not an offset any place on earth keeps.
    ///
    /// Unlike [`Clock::system`] it never moves for daylight saving, which is
    /// what makes it the clock a test draws the same frame by on every
    /// machine.
    pub fn fixed(offset_seconds: i32) -> Option<Self> {
        let offset = jiff::tz::Offset::from_seconds(offset_seconds).ok()?;
        Some(Self {
            zone: Zone::Fixed(jiff::tz::TimeZone::fixed(offset)),
        })
    }

    /// A clock in whichever timezone `ask` answers with, for a test that
    /// moves the machine to another zone mid-session.
    #[cfg(test)]
    fn asking(ask: impl Fn() -> Option<jiff::tz::TimeZone> + Send + Sync + 'static) -> Self {
        Self {
            zone: Zone::Asked(std::sync::Arc::new(ask)),
        }
    }

    /// Whether the machine names a timezone now, and so whether stamps from
    /// this clock carry a time of day.
    pub fn knows_the_zone(&self) -> bool {
        self.zone.now().is_some()
    }

    /// A stamp for now.
    ///
    /// Called from the event loop and never from a draw.
    pub fn now(&self) -> Stamp {
        self.at(SystemTime::now())
    }

    /// A stamp for a moment something else recorded — the time the store wrote
    /// beside an event, read back.
    pub fn at(&self, at: SystemTime) -> Stamp {
        Stamp {
            at,
            local: self.local(at),
        }
    }

    /// The local day and time of day of an instant.
    ///
    /// Both come from one number — the instant moved by the offset the zone
    /// keeps at that instant — so the day and the clock cannot disagree, and
    /// so a moment either side of a daylight-saving change is put on the day
    /// the machine's own calendar puts it on rather than on one counted from
    /// today's offset.
    fn local(&self, at: SystemTime) -> Option<LocalMoment> {
        let zone = self.zone.now()?;
        let seconds =
            i64::try_from(at.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs()).ok()?;
        let offset = zone.to_offset(jiff::Timestamp::from_second(seconds).ok()?);
        let local = seconds.checked_add(i64::from(offset.seconds()))?;
        let day = local.div_euclid(86_400);
        let into_the_day = local.rem_euclid(86_400);
        LocalMoment::at(
            day,
            u8::try_from(into_the_day / 3_600).ok()?,
            u8::try_from((into_the_day % 3_600) / 60).ok()?,
        )
    }
}

/// `12s`, `1m 15s`, `2h 03m`: how long something has been running.
///
/// Seconds are kept for the first hour because this is what a figure that ticks
/// on screen is rendered with, and a counter that drops its seconds looks
/// stopped.
pub fn spent(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, (seconds % 3600) / 60),
    }
}

/// `0.3s`, `12s`, `2m 05s`, `25h 00m`: how long something that has finished
/// took.
///
/// A call and the turn it ran in are both drawn with this, so the same span
/// cannot read two ways and a part cannot read longer than its whole: every
/// figure is cut down, never rounded up — 999 ms is `0.9s`, not `1.0s`. Under
/// ten seconds it keeps its tenths, which is where most calls end, and under
/// a tenth it says so rather than drawing a span that happened as none.
/// From ten seconds on it reads as [`spent`] does.
pub fn took(duration: Duration) -> String {
    let tenths = duration.as_millis() / 100;
    match tenths {
        0 => "<0.1s".to_owned(),
        1..=99 => format!("{}.{}s", tenths / 10, tenths % 10),
        _ => spent(duration),
    }
}

/// `4.2s`, `38s`, `12m`, `1h`, `2d`: how long ago something happened.
///
/// One unit, and coarser the older it gets: an age sits in a narrow column
/// beside the thing it dates, and `12m` there says everything `12m 04s` would.
/// Under ten seconds it keeps its tenths, because that is the range where the
/// operator is asking whether something *just* happened, and cuts them down
/// as [`took`] does, so 9.96 s ago reads `9.9s` and never a `10.0s` the next
/// unit would have drawn `10s`.
pub fn ago(duration: Duration) -> String {
    let seconds = duration.as_secs_f64();
    match seconds {
        ..10.0 => {
            let tenths = duration.as_millis() / 100;
            format!("{}.{}s", tenths / 10, tenths % 10)
        }
        ..60.0 => format!("{}s", duration.as_secs()),
        ..3600.0 => format!("{}m", duration.as_secs() / 60),
        ..86_400.0 => format!("{}h", duration.as_secs() / 3600),
        _ => format!("{}d", duration.as_secs() / 86_400),
    }
}

/// `4d 6h`, `2h 14m`, `47m`: how long is left before something comes around,
/// in the two coarsest units that say anything.
///
/// Seconds are left out — a window is hours wide, and a countdown to the
/// second in a pane is a number that redraws for nothing — and every unit is
/// cut down, never rounded up, so what is left never reads as more than it is.
pub fn left(duration: Duration) -> String {
    let minutes = duration.as_secs() / 60;
    match (minutes / 1_440, (minutes / 60) % 24, minutes % 60) {
        (0, 0, m) => format!("{m}m"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

/// `16:40`, `Tue 09:00`: when something still to come comes around.
///
/// Today's is a clock time alone — a window four hours out is read against
/// the clock on the wall, and a weekday beside it would be a word the
/// operator has to discard. Any other day carries its weekday, which is as
/// much calendar as a pane forty columns wide has room for and as much as a
/// window a week wide needs. A moment a whole week out reads as the weekday it
/// is, which is today's: nothing the shell draws is that far ahead.
///
/// `None` where there is nothing to say. A machine that named no timezone has
/// no local time to render, and a moment that is not still to come is not
/// upcoming: a recorded session is read back long after the window it reported
/// came around, and `16:40` for a reset that has already happened is a figure
/// that lies about the present.
pub fn upcoming(now: Stamp, at: Stamp) -> Option<String> {
    at.since(now)?;
    let (now, at) = (now.moment()?, at.moment()?);
    Some(match at.day() == now.day() {
        true => at.time().to_string(),
        false => format!("{} {}", at.weekday().short(), at.time()),
    })
}

/// `14:02`, `Tue 14:02`, `12d ago`: when something that has happened did.
///
/// The mirror of [`upcoming`]: earlier today is a clock time, earlier this
/// week carries its weekday, and anything older, or on a machine that named
/// no timezone, is how long ago it was, since a weekday more than a week back
/// names the wrong week. `None` for a moment that has not happened yet.
pub fn past(now: Stamp, at: Stamp) -> Option<String> {
    let gone = now.since(at)?;
    let days = match (now.moment(), at.moment()) {
        (Some(now), Some(at)) => Some((now.day() - at.day(), at)),
        _ => None,
    };
    Some(match days {
        Some((0, at)) => at.time().to_string(),
        Some((1..=6, at)) => format!("{} {}", at.weekday().short(), at.time()),
        _ => format!("{} ago", ago(gone)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_of_day_is_two_digits_and_two_digits() {
        assert_eq!(
            LocalTime::new(9, 5).map(|t| t.to_string()).as_deref(),
            Some("09:05")
        );
        assert_eq!(
            LocalTime::new(14, 7).map(|t| t.to_string()).as_deref(),
            Some("14:07")
        );
        assert_eq!(
            LocalTime::new(0, 0).map(|t| t.to_string()).as_deref(),
            Some("00:00")
        );
    }

    #[test]
    fn time_left_reads_in_the_two_units_that_say_anything() {
        let left = |seconds| left(Duration::from_secs(seconds));
        assert_eq!(left(0), "0m");
        assert_eq!(left(59), "0m");
        assert_eq!(left(2 * 3_600 + 14 * 60), "2h 14m");
        assert_eq!(left(2 * 86_400 + 12 * 3_600 + 59 * 60), "2d 12h");
        assert_eq!(left(4 * 86_400 + 6 * 3_600 + 30 * 60), "4d 6h");
    }

    #[test]
    fn an_hour_or_a_minute_off_the_clock_is_no_time_at_all() {
        assert_eq!(LocalTime::new(24, 0), None);
        assert_eq!(LocalTime::new(0, 60), None);
    }

    /// A moment in the middle of a minute, so that a minute added to it does
    /// not land on a boundary, and far from any daylight-saving change.
    const A_MOMENT: Duration = Duration::from_secs(1_789_000_020);

    /// A machine with no timezone makes the two tests below prove nothing;
    /// a CI runner always has one, so there it is a failure rather than a
    /// quiet pass.
    fn a_zone_where_ci_runs(clock: &Clock) {
        assert!(
            clock.knows_the_zone() || std::env::var_os("CI").is_none(),
            "this machine names no timezone, so a time of day cannot be tested"
        );
    }

    #[test]
    fn a_stamp_has_a_time_of_day_exactly_when_the_machine_named_a_timezone() {
        let clock = Clock::system();
        a_zone_where_ci_runs(&clock);
        let stamp = clock.at(SystemTime::UNIX_EPOCH + A_MOMENT);

        assert_eq!(stamp.local().is_some(), clock.knows_the_zone());
    }

    #[test]
    fn a_stamp_a_minute_later_reads_a_minute_later_on_the_clock() {
        let clock = Clock::system();
        a_zone_where_ci_runs(&clock);
        let at = SystemTime::UNIX_EPOCH + A_MOMENT;
        let (Some(first), Some(later)) = (
            clock.at(at).local(),
            clock.at(at + Duration::from_secs(60)).local(),
        ) else {
            assert!(
                !clock.knows_the_zone(),
                "a zone resolved one time and not the other"
            );
            return;
        };

        // Minutes into the day, so that the assertion holds in a timezone
        // whose offset is not a whole hour, and across midnight.
        let minutes = |t: LocalTime| u32::from(t.hour()) * 60 + u32::from(t.minute());
        assert_eq!((minutes(later) + 1440 - minutes(first)) % 1440, 1);
    }

    #[test]
    fn how_long_apart_two_stamps_are_is_how_long_the_later_one_waited() {
        let clock = Clock::system();
        let first = clock.at(SystemTime::UNIX_EPOCH + Duration::from_secs(100));
        let later = clock.at(SystemTime::UNIX_EPOCH + Duration::from_secs(142));
        assert_eq!(later.since(first), Some(Duration::from_secs(42)));
    }

    #[test]
    fn a_stamp_earlier_than_the_one_it_is_measured_from_is_no_duration_at_all() {
        let clock = Clock::system();
        let first = clock.at(SystemTime::UNIX_EPOCH + Duration::from_secs(100));
        let later = clock.at(SystemTime::UNIX_EPOCH + Duration::from_secs(142));
        assert_eq!(first.since(later), None);
    }

    #[test]
    fn a_finished_span_keeps_its_tenths_and_never_rounds_up() {
        assert_eq!(took(Duration::from_millis(0)), "<0.1s");
        assert_eq!(took(Duration::from_millis(40)), "<0.1s");
        assert_eq!(took(Duration::from_millis(300)), "0.3s");
        assert_eq!(took(Duration::from_millis(999)), "0.9s");
        assert_eq!(took(Duration::from_millis(9_999)), "9.9s");
        assert_eq!(took(Duration::from_millis(12_600)), "12s");
        assert_eq!(took(Duration::from_secs(125)), "2m 05s");
        assert_eq!(took(Duration::from_secs(25 * 3_600)), "25h 00m");
    }

    /// A call is part of its turn, so the one formatter both are drawn with
    /// must never draw the part longer than the whole.
    #[test]
    fn a_longer_span_never_reads_shorter() {
        let mut last = Duration::ZERO;
        for ms in (0..200_000)
            .step_by(7)
            .chain([999, 9_999, 59_999, 3_599_999])
        {
            let now = Duration::from_millis(ms);
            if now < last {
                continue;
            }
            let (shorter, longer) = (took(last), took(now));
            assert!(
                seconds_of(&shorter) <= seconds_of(&longer),
                "{last:?} reads {shorter} and {now:?} reads {longer}"
            );
            last = now;
        }
    }

    fn seconds_of(said: &str) -> f64 {
        let said = said.trim_start_matches('<');
        if let Some((h, m)) = said.split_once("h ") {
            let (h, m): (f64, f64) = (
                h.parse()
                    .expect("the drawn duration holds a number of hours"),
                m.trim_end_matches('m')
                    .parse()
                    .expect("the drawn duration holds a number of minutes"),
            );
            return h * 3_600.0 + m * 60.0;
        }
        if let Some((m, s)) = said.split_once("m ") {
            let (m, s): (f64, f64) = (
                m.parse()
                    .expect("the drawn duration holds a number of minutes"),
                s.trim_end_matches('s')
                    .parse()
                    .expect("the drawn duration holds a number of seconds"),
            );
            return m * 60.0 + s;
        }
        said.trim_end_matches('s')
            .parse()
            .expect("the drawn duration holds a number of seconds")
    }

    #[test]
    fn a_duration_reads_as_seconds_then_minutes_then_hours() {
        assert_eq!(spent(Duration::from_secs(0)), "0s");
        assert_eq!(spent(Duration::from_secs(38)), "38s");
        assert_eq!(spent(Duration::from_secs(59)), "59s");
        assert_eq!(spent(Duration::from_secs(72)), "1m 12s");
        assert_eq!(spent(Duration::from_secs(3599)), "59m 59s");
        assert_eq!(spent(Duration::from_secs(7380)), "2h 03m");
    }

    #[test]
    fn an_age_is_one_unit_and_gets_coarser_as_it_gets_older() {
        assert_eq!(ago(Duration::from_millis(4200)), "4.2s");
        assert_eq!(ago(Duration::from_secs(38)), "38s");
        assert_eq!(ago(Duration::from_secs(720)), "12m");
        assert_eq!(ago(Duration::from_secs(3600)), "1h");
        assert_eq!(ago(Duration::from_secs(172_800)), "2d");
    }

    #[test]
    fn an_age_under_ten_seconds_keeps_its_tenths_and_one_over_it_does_not() {
        assert_eq!(ago(Duration::from_millis(9900)), "9.9s");
        assert_eq!(ago(Duration::from_millis(10_100)), "10s");
    }

    #[test]
    fn an_age_is_cut_down_to_its_tenth_as_a_span_is() {
        assert_eq!(ago(Duration::from_millis(9_960)), "9.9s");
        assert_eq!(ago(Duration::from_millis(999)), "0.9s");
        assert_eq!(ago(Duration::from_millis(40)), "0.0s");
    }
    /// A stamp in a timezone the test names, so the rendering can be asserted
    /// without the machine's own zone reaching it.
    fn moment(day: i64, hour: u8, minute: u8) -> Stamp {
        let seconds =
            day.unsigned_abs() * 86_400 + u64::from(hour) * 3_600 + u64::from(minute) * 60;
        Stamp::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(seconds),
            LocalMoment::at(day, hour, minute),
        )
    }

    #[test]
    fn the_first_day_of_1970_was_a_thursday_and_the_week_runs_on_from_it() {
        assert_eq!(Weekday::on(0), Weekday::Thursday);
        assert_eq!(Weekday::on(1), Weekday::Friday);
        assert_eq!(Weekday::on(4), Weekday::Monday);
        assert_eq!(Weekday::on(7), Weekday::Thursday);
        assert_eq!(Weekday::on(-1), Weekday::Wednesday);
        assert_eq!(Weekday::Tuesday.short(), "Tue");
    }

    #[test]
    fn something_coming_around_later_today_reads_as_a_clock_time() {
        assert_eq!(
            upcoming(moment(20_000, 13, 41), moment(20_000, 16, 40)).as_deref(),
            Some("16:40")
        );
    }

    #[test]
    fn something_coming_around_on_another_day_carries_the_weekday() {
        // Day 20_003 is a Monday, so the day after it is a Tuesday.
        assert_eq!(
            upcoming(moment(20_003, 13, 41), moment(20_004, 9, 0)).as_deref(),
            Some("Tue 09:00")
        );
    }

    #[test]
    fn something_that_has_already_come_around_is_not_upcoming() {
        assert_eq!(upcoming(moment(20_000, 13, 41), moment(20_000, 9, 0)), None);
    }

    #[test]
    fn something_earlier_today_reads_as_a_clock_time_and_earlier_this_week_with_its_weekday() {
        assert_eq!(
            past(moment(20_000, 13, 41), moment(20_000, 13, 2)).as_deref(),
            Some("13:02")
        );
        // Day 20_004 is a Tuesday.
        assert_eq!(
            past(moment(20_006, 8, 0), moment(20_004, 9, 0)).as_deref(),
            Some("Tue 09:00")
        );
    }

    #[test]
    fn something_more_than_a_week_back_or_on_no_clock_reads_as_how_long_ago() {
        assert_eq!(
            past(moment(20_012, 9, 0), moment(20_000, 9, 0)).as_deref(),
            Some("12d ago")
        );
        let then = Stamp::new(SystemTime::UNIX_EPOCH + Duration::from_secs(100), None);
        let now = Stamp::new(SystemTime::UNIX_EPOCH + Duration::from_secs(400), None);
        assert_eq!(past(now, then).as_deref(), Some("5m ago"));
        assert_eq!(past(then, now), None, "a moment to come is not past");
    }

    #[test]
    fn a_machine_that_named_no_timezone_has_nothing_to_render() {
        let now = Stamp::new(SystemTime::UNIX_EPOCH + Duration::from_secs(100), None);
        let later = Stamp::new(SystemTime::UNIX_EPOCH + Duration::from_secs(200), None);
        assert_eq!(upcoming(now, later), None);
    }

    /// The machine moved: the operator flew east with the session open, or
    /// changed the zone in the system's settings. A clock that kept the zone
    /// it started in would draw the wall clock, and every reset time, hours
    /// off from the one on the operator's wall.
    #[test]
    fn a_reading_after_the_machine_changes_its_timezone_is_in_the_new_one() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let moved = Arc::new(AtomicBool::new(false));
        let clock = Clock::asking({
            let moved = Arc::clone(&moved);
            move || {
                let hours = match moved.load(Ordering::SeqCst) {
                    false => 1,
                    true => 9,
                };
                let offset = jiff::tz::Offset::from_seconds(hours * 3_600).ok()?;
                Some(jiff::tz::TimeZone::fixed(offset))
            }
        });
        // Noon UTC on the first day of 1970.
        let noon = SystemTime::UNIX_EPOCH + Duration::from_secs(12 * 3_600);
        let before = clock.at(noon).local().map(|time| time.to_string());
        moved.store(true, Ordering::SeqCst);
        let after = clock.at(noon).local().map(|time| time.to_string());

        assert_eq!(before.as_deref(), Some("13:00"));
        assert_eq!(
            after.as_deref(),
            Some("21:00"),
            "read in the zone the machine left"
        );
    }

    #[test]
    fn a_clock_at_a_fixed_offset_resolves_the_day_the_offset_puts_it_on() {
        let clock = Clock::fixed(2 * 3_600).expect("two hours east is an offset");
        // 23:00 UTC on the first day of 1970 is one in the morning on the
        // second, two hours east of it.
        let stamp = clock.at(SystemTime::UNIX_EPOCH + Duration::from_secs(23 * 3_600));
        let local = stamp.moment().expect("a fixed clock always names a zone");

        assert_eq!(local.day(), 1);
        assert_eq!(local.time().to_string(), "01:00");
        assert_eq!(local.weekday(), Weekday::Friday);
    }
}
