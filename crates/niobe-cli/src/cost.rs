// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What `niobe cost` prints: each session the store holds, with the tokens it
//! spent and the money its backend reported, as a table, as JSON or as CSV,
//! or the tokens of each day's sessions summed by profile, with `--by-day`, or
//! of each turn, with `--by-turn`. Every
//! figure is folded from the stored events, so a session recorded before
//! the day table existed is counted in it.
//!
//! The JSON is the shape `schema/cost.schema.json` publishes, so that
//! something else can depend on it. Nothing here prices anything: the money
//! is what the backend reported, and the records it does not cover are
//! counted rather than valued, so an export never carries an estimate a
//! reader could take for a bill. A session billed on a plan has no money at
//! all, as the shell shows none: a plan is limited by its windows.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use niobe_core::session::{SessionState, Totals};
use niobe_tui::{Billed, OLDER_RECORDING, cost_of};
use serde_json::{Map, Value, json};

use crate::args::Narrowing;
use crate::overview::{Folded, none_kept};
use crate::sessions::civil_from_days;
use crate::summary::grouped;

/// The version of the JSON's shape, which `schema/cost.schema.json` names. It
/// moves only when a field changes meaning or goes away; one added does not.
/// It is 2 since a session no usage record reached has null for its tokens,
/// where version 1 wrote zeros nothing measured.
pub const SCHEMA_VERSION: u64 = 2;

/// How `niobe cost` prints.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Format {
    /// A table to read.
    #[default]
    Table,
    /// One JSON document, in the published shape.
    Json,
    /// One row per session under a header row.
    Csv,
    /// A table of the sessions started on each day under each profile, with
    /// their tokens.
    Days,
    /// A table of each session's turns with the tokens each spent, and the
    /// tokens no turn's figure holds.
    Turns,
}

/// The columns of the CSV, in order.
const CSV_HEADER: &str = "id,started_at,billing,input,output,cache_read,cache_write,\
                          cache_write_1h,cache_write_unsplit,reasoning,tokens,reported_usd,cost_complete,\
                          records,records_uncovered,older_recording";

/// What `sessions` print as, one line per element: those `narrowing` kept
/// of the sessions recorded, which a table with none to list says.
pub fn lines(
    repository: &str,
    sessions: &[Folded],
    narrowing: Narrowing,
    format: Format,
) -> Vec<String> {
    match format {
        Format::Table | Format::Days | Format::Turns if sessions.is_empty() => {
            vec![none_kept(narrowing)]
        }
        Format::Table => table(sessions),
        Format::Days => days(sessions),
        Format::Turns => turns(sessions),
        Format::Json => vec![crate::printable::json(&document(repository, sessions))],
        Format::Csv => std::iter::once(CSV_HEADER.to_owned())
            .chain(sessions.iter().map(csv_row))
            .collect(),
    }
}

/// The word the export calls a session's billing by.
fn billing(billed: Billed) -> &'static str {
    match billed {
        Billed::Plan => "plan",
        Billed::Metered => "metered",
        Billed::Both => "both",
        Billed::Unknown => "unknown",
    }
}

/// The totals whose money is the session's cost, as the shell's is: all of
/// it billed by use, the metered part of a session billed both ways, and none
/// on a plan or where nothing said how it was billed, since the figure there
/// may be what the work would have cost on the API, which nobody paid.
fn money(session: &SessionState) -> Option<&Totals> {
    Billed::of(session).spent(session)
}

/// A moment as RFC 3339 in UTC, to the second.
pub(crate) fn rfc3339(at: SystemTime) -> String {
    let secs = at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let second = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        second / 3_600,
        second / 60 % 60,
        second % 60
    )
}

/// Every token `totals` spent, where a usage record measured any usage at
/// all: `None` for a session none did, as `niobe replay` reads it, rather
/// than a zero nothing measured.
fn tokens(totals: &Totals) -> Option<u64> {
    totals.measured().then(|| totals.tokens())
}

/// A token count as the tables print it, an em dash where there is none.
fn tokens_cell(tokens: Option<u64>) -> String {
    tokens.map_or_else(|| "—".to_owned(), grouped)
}

/// The money of `totals` where a backend reported any, `None` where none did.
fn reported(totals: &Totals) -> Option<f64> {
    (!totals.reported_cost_by_model.is_empty()).then_some(totals.reported_cost_usd)
}

fn document(repository: &str, sessions: &[Folded]) -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "repository": repository,
        "sessions": sessions.iter().map(session_json).collect::<Vec<_>>(),
    })
}

fn session_json(folded: &Folded) -> Value {
    let mut session = figures(&folded.state);
    session.insert("id".to_owned(), json!(folded.id.get()));
    session.insert("started_at".to_owned(), json!(rfc3339(folded.started_at)));
    Value::Object(session)
}

/// What `session` spent, in the fields every published shape names a
/// session's spend by: its billing, its tokens per kind and per model, and the
/// money its backend reported.
pub(crate) fn figures(session: &SessionState) -> Map<String, Value> {
    let t = session.totals();
    let cost = money(session).map(|m| {
        json!({
            "reported_usd": reported(m),
            "complete": m.cost_fully_reported(),
            "records": m.records,
            "records_uncovered": m.records_unsettled,
            "older_recording": m.settlement_unrecorded(),
        })
    });
    // A session no usage record measured anything of has nothing to give,
    // so its tokens are null, as its row in the table is a dash, not an
    // object of zeros; and a model that spent no token has no entry, as the
    // Usage pane gives it no row, which leaves a session of none no models.
    let models: BTreeMap<&str, u64> = t.models_spent().collect();
    let tokens = t.measured().then(|| {
        json!({
            "input": t.input,
            "output": t.output,
            "cache_read": t.cache_read,
            "cache_write": t.cache_write,
            "cache_write_1h": t.cache_write_1h,
            "cache_write_unsplit": t.cache_write_unsplit,
            "reasoning": t.reasoning,
            "total": t.tokens(),
        })
    });
    Map::from_iter([
        ("billing".to_owned(), json!(billing(Billed::of(session)))),
        ("tokens".to_owned(), json!(tokens)),
        ("models".to_owned(), json!(models)),
        ("cost".to_owned(), json!(cost)),
    ])
}

/// A field of the CSV: empty where there is no figure, never a zero.
fn field<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(String::new, |value| value.to_string())
}

fn csv_row(folded: &Folded) -> String {
    let session = &folded.state;
    let t = session.totals();
    let m = money(session);
    // A session no usage record measured anything of has no token fields
    // to give, as its row in the table is a dash, not a row of zeros.
    let measured = t.measured().then_some(t);
    let count = |kind: fn(&Totals) -> u64| field(measured.map(kind));
    [
        folded.id.get().to_string(),
        rfc3339(folded.started_at),
        billing(Billed::of(session)).to_owned(),
        count(|t| t.input),
        count(|t| t.output),
        count(|t| t.cache_read),
        count(|t| t.cache_write),
        count(|t| t.cache_write_1h),
        count(|t| t.cache_write_unsplit),
        count(|t| t.reasoning),
        count(Totals::tokens),
        field(m.and_then(reported)),
        field(m.map(Totals::cost_fully_reported)),
        field(m.map(|m| m.records)),
        field(m.map(|m| m.records_unsettled)),
        field(m.map(Totals::settlement_unrecorded)),
    ]
    .join(",")
}

fn table(sessions: &[Folded]) -> Vec<String> {
    let id_width = sessions
        .iter()
        .map(|s| s.id.to_string().len())
        .max()
        .unwrap_or(0)
        .max("ID".len());
    let mut lines = vec![format!(
        "{:>id_width$}  {:<20}  {:<7}  {:>12}  COST",
        "ID", "STARTED (UTC)", "BILLING", "TOKENS"
    )];
    lines.extend(sessions.iter().map(|s| {
        let session = &s.state;
        let cost = money(session).map_or_else(|| "—".to_owned(), labelled);
        format!(
            "{:>id_width$}  {:<20}  {:<7}  {:>12}  {cost}",
            s.id,
            rfc3339(s.started_at),
            billing(Billed::of(session)),
            tokens_cell(tokens(session.totals())),
        )
    }));
    lines.push(String::new());
    lines.push(
        "The cost is the money each backend reported: `≥` where some of a session's records \
         carry none or a sub-agent worked after the last reported cost, `older recording` \
         where they do not say what a reported cost covers, \
         and `—` on a plan, or where nothing said how a session was billed."
            .to_owned(),
    );
    lines
}

/// The sessions summed by the UTC day each started on and the profile it
/// ran under, oldest day first. Tokens only: a day's money would add a
/// plan's nothing to a metered bill, which is a figure nobody was charged.
/// A session that never said its profile is counted under `—`, and a day
/// none of whose sessions reported any usage has `—` for its tokens.
fn days(sessions: &[Folded]) -> Vec<String> {
    let mut by_day: BTreeMap<(String, String), (u64, Option<u64>)> = BTreeMap::new();
    for folded in sessions {
        let day = rfc3339(folded.started_at)
            .get(..10)
            .unwrap_or_default()
            .to_owned();
        let profile = folded
            .state
            .meta()
            .map_or_else(|| "—".to_owned(), |meta| meta.profile.clone());
        let (count, sum) = by_day.entry((day, profile)).or_default();
        *count = count.saturating_add(1);
        // A day is a sum of what its sessions reported: one that reported
        // nothing adds nothing, and a day where none did has no figure.
        if let Some(spent) = tokens(folded.state.totals()) {
            *sum = Some(sum.map_or(spent, |sum| sum.saturating_add(spent)));
        }
    }
    let profile_width = by_day
        .keys()
        .map(|(_, profile)| profile.chars().count())
        .max()
        .unwrap_or(0)
        .max("PROFILE".len());
    let mut lines = vec![format!(
        "{:<10}  {:<profile_width$}  {:>8}  {:>12}",
        "DAY", "PROFILE", "SESSIONS", "TOKENS"
    )];
    lines.extend(by_day.iter().map(|((day, profile), (count, tokens))| {
        format!(
            "{day:<10}  {profile:<profile_width$}  {count:>8}  {:>12}",
            tokens_cell(*tokens)
        )
    }));
    lines.push(String::new());
    lines.push(
        "Each day is the UTC day a session started on, and its tokens are every token \
         that day's sessions reported under that profile, wherever they were billed."
            .to_owned(),
    );
    lines
}

/// Each session's turns, oldest session first, with the tokens each turn
/// spent, then one row for the tokens that no turn's figure holds — spent
/// before the first prompt or between turns — so that a session's rows add
/// up to its total and nothing is left unattributed.
fn turns(sessions: &[Folded]) -> Vec<String> {
    let id_width = sessions
        .iter()
        .map(|s| s.id.to_string().len())
        .max()
        .unwrap_or(0)
        .max("SESSION".len());
    let row = |id: &str, turn: &str, tokens: &str, note: &str| {
        format!("{id:>id_width$}  {turn:>4}  {tokens:>12}  {note}")
            .trim_end()
            .to_owned()
    };
    let mut lines = vec![row("SESSION", "TURN", "TOKENS", "")];
    for folded in sessions {
        let id = folded.id.to_string();
        let mut in_turns: u64 = 0;
        for record in folded.state.turns() {
            in_turns = in_turns.saturating_add(record.tokens.unwrap_or_default());
            let note = match (record.tokens, record.compacted, record.cut) {
                (None, _, _) => "no usage reported",
                (Some(_), Some(_), _) => "compacted",
                (Some(_), None, true) => "cut off",
                (Some(_), None, false) => "",
            };
            let tokens = record.tokens.map_or_else(|| "—".to_owned(), grouped);
            lines.push(row(&id, &record.number.to_string(), &tokens, note));
        }
        let rest = folded.state.totals().tokens().saturating_sub(in_turns);
        if rest > 0 {
            lines.push(row(&id, "—", &grouped(rest), "not in an ended turn"));
        }
    }
    lines.push(String::new());
    lines.push(
        "Each turn's tokens are the session's total when it ended less its total when \
         it began; the rest of a session's tokens are on its `—` row, so each \
         session's rows add up to its total."
            .to_owned(),
    );
    lines
}

/// What `totals` cost as the shell labels it, with no estimate beside it,
/// and the mark the Usage pane gives a floor an older recording left.
fn labelled(totals: &Totals) -> String {
    let cost = cost_of(totals, None);
    if totals.settlement_unrecorded() {
        format!("{cost} · {OLDER_RECORDING}")
    } else {
        cost
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use niobe_core::event::{Backend, Event, SessionMeta, Usage};
    use std::time::Duration;

    fn session(id: u32, started: u64, input: u64) -> Folded {
        let mut state = SessionState::new();
        state.apply(&Event::Usage(Usage {
            input,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: "opus-5".to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        }));
        Folded {
            id: id.to_string().parse().expect("a number is a session id"),
            started_at: UNIX_EPOCH + Duration::from_secs(started),
            state,
            decided_at: Vec::new(),
            cleared: false,
            left: None,
            running: false,
        }
    }

    #[test]
    fn the_days_table_sums_each_utc_days_sessions_by_profile_oldest_first() {
        // 1_789_732_800 is 2026-09-18T12:00:00Z; 43_199 s later is the day's
        // last second, and 43_200 s later the next day's first.
        let mut on_max = session(4, 1_789_732_800 + 60, 7);
        on_max.state.apply(&Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: Some("opus-5".to_owned()),
            backend_session: None,
        }));
        let sessions = [
            session(1, 1_789_732_800, 1_000),
            session(2, 1_789_732_800 + 43_199, 2_500),
            session(3, 1_789_732_800 + 43_200, 40),
            on_max,
        ];

        assert_eq!(
            lines("repo", &sessions, Narrowing::default(), Format::Days),
            [
                "DAY         PROFILE  SESSIONS        TOKENS",
                "2026-09-18  max             1             7",
                "2026-09-18  —               2         3,500",
                "2026-09-19  —               1            40",
                "",
                "Each day is the UTC day a session started on, and its tokens are every token \
                 that day's sessions reported under that profile, wherever they were billed.",
            ]
        );
    }

    fn turn(state: &mut SessionState, input: Option<u64>) {
        state.apply(&Event::UserMessage {
            text: "go on".to_owned(),
        });
        if let Some(input) = input {
            state.apply(&Event::Usage(Usage {
                input,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: Some(0),
                reasoning: 0,
                model: "opus-5".to_owned(),
                cost_usd: None,
                settles_model: Some(false),
                fast: false,
            }));
        }
        state.apply(&Event::TurnEnded);
    }

    #[test]
    fn the_turns_table_gives_every_token_a_row_and_sums_to_each_sessions_total() {
        // 500 spent before the first prompt, 1,000 and 2,000 in two turns and
        // a third turn that reported nothing.
        let mut first = session(1, 1_789_732_800, 500);
        turn(&mut first.state, Some(1_000));
        turn(&mut first.state, Some(2_000));
        turn(&mut first.state, None);
        let sessions = [first, session(12, 1_789_732_900, 40)];

        assert_eq!(
            lines("repo", &sessions, Narrowing::default(), Format::Turns),
            [
                "SESSION  TURN        TOKENS",
                "      1     1         1,000",
                "      1     2         2,000",
                "      1     3             —  no usage reported",
                "      1     —           500  not in an ended turn",
                "     12     —            40  not in an ended turn",
                "",
                "Each turn's tokens are the session's total when it ended less its total when \
                 it began; the rest of a session's tokens are on its `—` row, so each \
                 session's rows add up to its total.",
            ]
        );
    }

    #[test]
    fn the_turns_table_of_no_sessions_says_so() {
        assert_eq!(
            lines("repo", &[], Narrowing::default(), Format::Turns),
            ["No sessions recorded in this repository."]
        );
    }

    #[test]
    fn the_days_table_of_no_sessions_says_so() {
        assert_eq!(
            lines("repo", &[], Narrowing::default(), Format::Days),
            ["No sessions recorded in this repository."]
        );
    }

    #[test]
    fn a_table_narrowed_to_no_session_says_what_kept_them_out() {
        let since = niobe_ledger::Date::new(2026, 10, 1).expect("a real day");
        let narrowing = Narrowing {
            last: Some(3),
            since: Some(since),
        };
        for format in [Format::Table, Format::Days, Format::Turns] {
            assert_eq!(
                lines("repo", &[], narrowing, format),
                [
                    "No session recorded in this repository is among the newest 3 sessions \
                  started on 2026-10-01 or later."
                ],
                "{format:?}"
            );
        }
        assert_eq!(
            lines("repo", &[], narrowing, Format::Csv),
            [CSV_HEADER],
            "a CSV of none is its header"
        );
    }

    #[test]
    fn a_moment_is_written_in_rfc_3339_utc_to_the_second() {
        // Checked against Python's `datetime.fromtimestamp(s, UTC).isoformat()`.
        let at = |secs| UNIX_EPOCH + Duration::from_secs(secs);
        assert_eq!(rfc3339(at(0)), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(at(1_789_732_800)), "2026-09-18T12:00:00Z");
        assert_eq!(rfc3339(at(1_789_779_659)), "2026-09-19T01:00:59Z");
    }

    #[test]
    fn a_missing_figure_is_an_empty_field_not_a_zero() {
        assert_eq!(field::<u64>(None), "");
        assert_eq!(field(Some(0)), "0");
    }

    /// A session that reported no usage at all: opened and closed before a
    /// turn spent anything.
    fn unreported(id: u32, started: u64) -> Folded {
        Folded {
            id: id.to_string().parse().expect("a number is a session id"),
            started_at: UNIX_EPOCH + Duration::from_secs(started),
            state: SessionState::new(),
            decided_at: Vec::new(),
            cleared: false,
            left: None,
            running: false,
        }
    }

    #[test]
    fn a_session_that_reported_no_usage_has_a_dash_for_its_tokens_not_a_zero() {
        let sessions = [unreported(1, 1_789_732_800), session(2, 1_789_732_900, 0)];
        let table = lines("repo", &sessions, Narrowing::default(), Format::Table);
        // The first reported no record; the second only a record of no tokens
        // and no cost, as a request owed for until the next bill is, which
        // measured nothing either.
        assert_eq!(
            table[1],
            " 1  2026-09-18T12:00:00Z  unknown             —  —"
        );
        assert_eq!(
            table[2],
            " 2  2026-09-18T12:01:40Z  unknown             —  —"
        );
    }

    #[test]
    fn a_csv_row_of_a_session_that_reported_no_usage_leaves_its_tokens_empty_not_zero() {
        let sessions = [unreported(1, 1_789_732_800), session(2, 1_789_732_900, 0)];
        let csv = lines("repo", &sessions, Narrowing::default(), Format::Csv);
        // Neither measured anything, so neither has a figure to give: the
        // second reported only a record of no tokens and no cost, as a request
        // owed for until the next bill is.
        assert_eq!(csv[1], "1,2026-09-18T12:00:00Z,unknown,,,,,,,,,,,,,");
        assert_eq!(csv[2], "2,2026-09-18T12:01:40Z,unknown,,,,,,,,,,,,,");
    }

    #[test]
    fn the_json_of_a_session_that_reported_no_usage_has_no_tokens_not_zeros() {
        let sessions = [unreported(1, 1_789_732_800), session(2, 1_789_732_900, 0)];
        let document = document("repo", &sessions);
        // Neither measured anything, so neither has counts to give: the second
        // reported only a record of no tokens and no cost, as a request owed
        // for until the next bill is.
        for session in 0..2 {
            assert_eq!(document["sessions"][session]["tokens"], Value::Null);
            assert_eq!(document["sessions"][session]["models"], json!({}));
        }
    }

    /// A record of no tokens and no cost, as a request owed for until the
    /// next bill is.
    fn owed(model: &str) -> Event {
        Event::Usage(Usage {
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: model.to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        })
    }

    #[test]
    fn a_metered_session_of_only_requests_owed_for_has_a_dash_for_its_cost_not_unpriced() {
        let mut metered = session(1, 1_789_732_800, 0);
        metered.state.apply(&Event::Billing {
            billing: niobe_core::Billing::Metered,
        });
        let table = lines("repo", &[metered], Narrowing::default(), Format::Table);
        assert_eq!(
            table[1],
            " 1  2026-09-18T12:00:00Z  metered             —  —"
        );
    }

    /// The Usage pane gives a model that spent no token no row; the export
    /// gives it no entry either, and what is left still adds up to the total.
    #[test]
    fn the_json_leaves_out_a_model_whose_only_record_owes_for_a_request() {
        let mut spent = session(1, 1_789_732_800, 1_000);
        spent.state.apply(&owed("haiku-4-5"));
        let document = document("repo", &[spent]);
        assert_eq!(document["sessions"][0]["tokens"]["total"], 1_000);
        assert_eq!(document["sessions"][0]["models"], json!({"opus-5": 1_000}));
    }

    #[test]
    fn a_day_whose_sessions_reported_no_usage_has_a_dash_for_its_tokens() {
        let sessions = [
            unreported(1, 1_789_732_800),
            unreported(2, 1_789_732_900),
            unreported(3, 1_789_732_800 + 43_200),
            session(4, 1_789_732_800 + 43_300, 40),
        ];
        assert_eq!(
            lines("repo", &sessions, Narrowing::default(), Format::Days)[1..3],
            [
                "2026-09-18  —               2             —",
                "2026-09-19  —               2            40",
            ]
        );
    }
}
