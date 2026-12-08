// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A folded session, printed: what `replay` and `--resume` show when standard
//! output is not a terminal.
//!
//! Every figure is read off the same fold the shell's panes read, and the cost
//! carries the same label the Usage pane gives it — but where nothing said how
//! the session is billed: the pane shows no figure then, and this prints it
//! with a billing line saying it may be money spent or what a plan's work
//! would have cost, since an imported transcript names no billing and its
//! recorded cost would otherwise be lost.

use niobe_core::session::SessionState;
use niobe_tui::Billed;
use niobe_tui::app::App;

/// The lines describing a folded session, without a header.
pub fn lines(app: &App) -> Vec<String> {
    let session = app.session();
    vec![
        format!("tokens      {}", tokens(session)),
        format!("cost        {}", cost(session, app.prices())),
        format!("billing     {}", billing(session)),
        format!("tool calls  {}", tool_calls(session)),
        format!(
            "messages    {} from you · {} from the agent",
            grouped(session.user_messages()),
            grouped(session.assistant_messages())
        ),
        format!("files       {}", files(session)),
        format!("errors      {}", grouped(session.errors())),
        format!("transcript  {} entries", app.entries().len()),
    ]
}

/// The session's tokens, and what kind they were.
///
/// Reasoning is named only where some record counted it: a backend that
/// bills it as output, as the `claude` CLI does, reports none apart, and a
/// zero there would read as a session that did no reasoning.
fn tokens(session: &SessionState) -> String {
    let t = session.totals();
    if !t.measured() {
        return "—".to_owned();
    }
    let mut line = format!(
        "{} — {} in · {} out · {} cache read · {}",
        grouped(t.tokens()),
        grouped(t.input),
        grouped(t.output),
        grouped(t.cache_read),
        cache_write(t.cache_write, t.cache_write_1h, t.cache_write_unsplit)
    );
    if t.reasoning > 0 {
        line.push_str(&format!(" · {} reasoning", grouped(t.reasoning)));
    }
    line
}

/// A cache-write total and how long its tokens were bought for, which every
/// printed total says the same way.
///
/// The hour is billed at a dearer rate than five minutes, so a total alone
/// cannot be read against a bill; and writes no record split are said to be
/// unsplit, rather than read as five-minute ones nobody said they were.
pub(crate) fn cache_write(total: u64, one_hour: u64, unsplit: u64) -> String {
    let written = format!("{} cache write", grouped(total));
    if total == 0 {
        return written;
    }
    let split = total.saturating_sub(unsplit);
    match (split, unsplit) {
        (_, 0) => format!("{written} ({} for an hour)", grouped(one_hour)),
        (0, _) => format!("{written} (lifetime not reported)"),
        (_, _) => format!(
            "{written} ({} for an hour, {} lifetime not reported)",
            grouped(one_hour),
            grouped(unsplit)
        ),
    }
}

/// The pane's label, and the reason a figure is an estimate, a floor or
/// missing.
///
/// On a plan there is no figure, as the pane draws none; a session billed
/// both ways costs what its metered part did, named as the pane names it.
fn cost(session: &SessionState, prices: Option<&dyn niobe_tui::Prices>) -> String {
    let billed = Billed::of(session);
    let t = match billed {
        Billed::Plan => return "—".to_owned(),
        Billed::Metered | Billed::Both | Billed::Unknown => {
            billed.spent(session).unwrap_or(session.totals())
        }
    };
    let figure = niobe_tui::cost_of(t, prices);
    let label = match billed.qualifier() {
        Some(qualifier) if t.measured() => format!("{qualifier} {figure}"),
        Some(_) | None => figure,
    };
    if !t.measured() || t.cost_fully_reported() {
        return label;
    }
    let mut owed = label;
    if t.records_unsettled > 0 {
        owed = format!(
            "{owed} — {} of {} usage records no reported cost covers",
            grouped(t.records_unsettled),
            grouped(t.records)
        );
    }
    if t.agent_work_unbilled {
        owed = format!("{owed} — a sub-agent worked after the last reported cost");
    }
    if !t.settlement_unrecorded() {
        return owed;
    }
    format!(
        "{owed} ({}: its records do not say what a reported cost settles, so some \
         of them were quite possibly billed)",
        niobe_tui::OLDER_RECORDING
    )
}

/// How the session is billed, and what that makes the cost line above it.
///
/// Printed where the pane has no room to: the pane shows no dollar figure for
/// a session nothing described, and this says why and what would.
fn billing(session: &SessionState) -> String {
    match Billed::of(session) {
        Billed::Plan => "plan — a plan is limited by its usage windows, not by money, so no \
                         cost is shown"
            .to_owned(),
        Billed::Metered => "metered — every token is billed, so the cost is money spent".to_owned(),
        Billed::Both => "plan and metered — part of the session was billed on a plan and part \
                         by use, and the cost is the money the metered part spent"
            .to_owned(),
        Billed::Unknown => {
            "not known — the backend did not say and the profile does not set `billing`, \
             so the cost may be money spent or what a plan's work would have cost"
                .to_owned()
        }
    }
}

/// The files the session changed and by how much, with the same floor marks
/// the changes pane gives them: a figure no call stated is an em dash, and one
/// only some of them stated reads "at least".
fn files(session: &SessionState) -> String {
    let changed = session.files();
    if changed.is_empty() {
        return "—".to_owned();
    }

    let added = side(
        changed.iter().map(|file| file.added),
        changed
            .iter()
            .any(|file| file.changes > file.added_unstated),
    );
    let removed = side(
        changed.iter().map(|file| file.removed),
        changed
            .iter()
            .any(|file| file.changes > file.removed_unstated),
    );
    let unstated = changed
        .iter()
        .filter(|file| !file.added_stated() || !file.removed_stated())
        .count();

    let mut line = format!(
        "{} changed — +{added} −{removed}",
        grouped(changed.len() as u64)
    );
    if unstated > 0 {
        line.push_str(&format!(
            " (a floor: {} of them changed by an amount the backend did not state)",
            grouped(unstated as u64)
        ));
    }
    line
}

/// One side of the files' figure: the lines the calls that stated them add
/// up to, or an em dash where no call stated any — a sum of nothing stated is
/// not a zero.
fn side(lines: impl Iterator<Item = u64>, stated: bool) -> String {
    match stated {
        true => grouped(lines.fold(0, u64::saturating_add)),
        false => "—".to_owned(),
    }
}

fn tool_calls(session: &SessionState) -> String {
    let tools = session.tools();
    let mut parts = vec![
        format!("{} finished", grouped(tools.finished)),
        format!("{} failed", grouped(tools.failed)),
        format!("{} denied", grouped(tools.denied)),
    ];
    if tools.unmatched_ends > 0 {
        parts.push(format!("{} without a start", grouped(tools.unmatched_ends)));
    }
    parts.join(" · ")
}

/// A count with thousands separated, so a token total reads at a glance.
pub(crate) fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use niobe_core::Billing;
    use niobe_core::event::{Event, Usage};
    use niobe_tui::app::Repo;

    fn usage(cost_usd: Option<f64>) -> Event {
        Event::Usage(Usage {
            input: 1_200,
            output: 300,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: "opus-5".to_owned(),
            cost_usd,
            settles_model: Some(false),
            fast: false,
        })
    }

    fn folded(events: &[Event]) -> App {
        let mut app = App::new(Repo::default());
        app.extend(events);
        app
    }

    #[test]
    fn files_nobody_stated_a_count_for_read_as_dashes_not_zeros() {
        let app = folded(&[changed("a.txt", None, None), changed("b.txt", None, None)]);

        assert_eq!(
            files(app.session()),
            "2 changed — +— −— (a floor: 2 of them changed by an amount the backend did not \
             state)"
        );
    }

    #[test]
    fn files_some_of_which_stated_a_count_read_as_a_floor() {
        let app = folded(&[
            changed("a.txt", Some(4), Some(2)),
            changed("b.txt", None, None),
        ]);

        assert_eq!(
            files(app.session()),
            "2 changed — +4 −2 (a floor: 1 of them changed by an amount the backend did not \
             state)"
        );
    }

    #[test]
    fn counts_are_grouped_in_thousands() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(122_554), "122,554");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }

    #[test]
    fn a_session_without_usage_shows_dashes_not_zeros() {
        let summary = lines(&folded(&[]));
        assert_eq!(summary[0], "tokens      —");
        assert_eq!(summary[1], "cost        —");
    }

    /// A request the backend owes for until its next bill — a title, a guess
    /// at the next prompt — is folded as a record of no tokens and no cost,
    /// which measured no tokens: they are a dash, not a row of zeros.
    #[test]
    fn a_session_whose_only_record_measured_nothing_shows_a_dash_for_its_tokens() {
        let owed = Event::Usage(Usage {
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: Some(0),
            reasoning: 0,
            model: "opus-5".to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        });
        let summary = lines(&folded(&[owed]));
        assert_eq!(summary[0], "tokens      —");
    }

    /// The same record measured no cost either: the line is a dash, whatever
    /// the session is billed as, and not `unpriced` with the record counted
    /// as one no reported cost covers. Beside a reported cost it leaves that
    /// cost a floor, and says why.
    #[test]
    fn a_session_whose_only_record_owes_for_a_request_shows_a_dash_for_its_cost() {
        let mut owed = usage(None);
        if let Event::Usage(usage) = &mut owed {
            (usage.input, usage.output) = (0, 0);
        }
        for billing in [None, Some(Billing::Metered)] {
            let events: Vec<Event> = billing
                .map(billed)
                .into_iter()
                .chain([owed.clone()])
                .collect();
            assert_eq!(lines(&folded(&events))[1], "cost        —", "{billing:?}");
        }

        let with_a_bill = lines(&folded(&[
            billed(Billing::Metered),
            usage(Some(0.25)),
            owed,
        ]));
        assert_eq!(
            with_a_bill[1],
            "cost        ≥$0.25 — 1 of 2 usage records no reported cost covers"
        );
    }

    #[test]
    fn a_partly_reported_cost_says_why_it_is_a_floor() {
        let summary = lines(&folded(&[usage(Some(0.25)), usage(None)]));
        assert_eq!(
            summary[1],
            "cost        ≥$0.25 — 1 of 2 usage records no reported cost covers"
        );
        assert_eq!(
            summary[0],
            "tokens      3,000 — 2,400 in · 600 out · 0 cache read · 0 cache write"
        );
    }

    #[test]
    fn a_sub_agent_at_work_after_the_last_bill_makes_the_cost_a_floor_and_says_so() {
        let worked = Event::AssistantMessage {
            text: "still reading".to_owned(),
            agent: Some(niobe_core::event::AgentId::new("toolu_agent")),
        };
        let summary = lines(&folded(&[usage(Some(0.25)), worked]));
        assert_eq!(
            summary[1],
            "cost        ≥$0.25 — a sub-agent worked after the last reported cost"
        );
        // The next bill takes in what the agent spent.
        let mut bill = usage(Some(0.5));
        if let Event::Usage(usage) = &mut bill {
            usage.settles_model = Some(true);
        }
        let billed = lines(&folded(&[
            usage(Some(0.25)),
            Event::AssistantMessage {
                text: "done".to_owned(),
                agent: Some(niobe_core::event::AgentId::new("toolu_agent")),
            },
            bill,
        ]));
        assert_eq!(billed[1], "cost        $0.75");
    }

    #[test]
    fn a_floor_an_older_recording_left_says_it_is_one() {
        let mut turn = usage(Some(0.25));
        if let Event::Usage(usage) = &mut turn {
            usage.settles_model = None;
        }
        let summary = lines(&folded(&[usage(None), turn]));
        assert_eq!(
            summary[1],
            "cost        ≥$0.25 — 1 of 2 usage records no reported cost covers (older \
             recording: its records do not say what a reported cost settles, so some of them \
             were quite possibly billed)"
        );
    }

    #[test]
    fn reasoning_is_counted_only_where_the_backend_reported_it_apart() {
        let mut thought = usage(Some(0.25));
        if let Event::Usage(usage) = &mut thought {
            usage.reasoning = 2_000;
        }
        let summary = lines(&folded(&[thought, usage(Some(0.5))]));
        assert_eq!(
            summary[0],
            "tokens      5,000 — 2,400 in · 600 out · 0 cache read · 0 cache write · 2,000 \
             reasoning"
        );
    }

    /// Prices `opus-5` at a tenth of a cent per thousand tokens and nothing
    /// else, so the figure below is worked out by hand.
    #[derive(Debug)]
    struct OnlyOpus;

    impl niobe_tui::Prices for OnlyOpus {
        fn estimate(&self, usage: &Usage) -> Option<f64> {
            (usage.model == "opus-5").then(|| usage.tokens() as f64 / 1_000.0 * 0.001)
        }
    }

    #[test]
    fn a_floor_part_of_which_is_estimated_carries_the_panes_label() {
        let mut haiku = usage(None);
        if let Event::Usage(usage) = &mut haiku {
            usage.model = "haiku-4-5".to_owned();
        }
        // $0.25 reported, 1,500 opus tokens owed ($0.0015), haiku unpriced.
        let app = folded(&[usage(Some(0.25)), usage(None), haiku]).with_prices(Box::new(OnlyOpus));
        assert_eq!(
            lines(&app)[1],
            "cost        ≥~$0.25 — 2 of 3 usage records no reported cost covers"
        );
    }

    fn changed(path: &str, added: Option<u64>, removed: Option<u64>) -> Event {
        Event::FileChange {
            path: path.to_owned(),
            added,
            removed,
            hunks: Vec::new(),
            scope: niobe_core::event::ChangeScope::Project,
        }
    }

    #[test]
    fn a_session_that_changed_nothing_says_so_with_a_dash() {
        assert_eq!(lines(&folded(&[]))[5], "files       —");
    }

    #[test]
    fn the_files_line_adds_up_what_the_backend_stated_and_marks_what_it_did_not() {
        let summary = lines(&folded(&[
            changed("src/fetch.rs", Some(38), Some(9)),
            changed("notes.md", Some(1), None),
        ]));
        assert_eq!(
            summary[5],
            "files       2 changed — +39 −9 (a floor: 1 of them changed by an amount the \
             backend did not state)"
        );
    }

    #[test]
    fn a_session_whose_every_change_was_stated_gives_the_bare_figures() {
        let summary = lines(&folded(&[changed("src/fetch.rs", Some(38), Some(9))]));
        assert_eq!(summary[5], "files       1 changed — +38 −9");
    }

    fn billed(billing: Billing) -> Event {
        Event::Billing { billing }
    }

    #[test]
    fn a_cache_write_total_says_how_much_of_it_was_bought_for_an_hour() {
        assert_eq!(cache_write(0, 0, 0), "0 cache write");
        assert_eq!(
            cache_write(82_887, 40_054, 0),
            "82,887 cache write (40,054 for an hour)"
        );
        assert_eq!(cache_write(50, 0, 0), "50 cache write (0 for an hour)");
    }

    #[test]
    fn cache_writes_no_record_split_are_said_to_be_unsplit_not_five_minute() {
        assert_eq!(
            cache_write(300, 0, 300),
            "300 cache write (lifetime not reported)"
        );
        assert_eq!(
            cache_write(1_300, 400, 300),
            "1,300 cache write (400 for an hour, 300 lifetime not reported)"
        );
    }

    #[test]
    fn the_billing_mode_is_printed_with_the_cost_it_explains() {
        let plan = lines(&folded(&[billed(Billing::Plan), usage(Some(0.25))]));
        assert_eq!(plan[1], "cost        —");
        assert!(plan[2].starts_with("billing     plan — "), "{}", plan[2]);

        let metered = lines(&folded(&[billed(Billing::Metered), usage(Some(0.25))]));
        assert_eq!(metered[1], "cost        $0.25");
        assert!(
            metered[2].starts_with("billing     metered — "),
            "{}",
            metered[2]
        );

        let unsaid = lines(&folded(&[usage(Some(0.25))]));
        assert!(
            unsaid[2].starts_with("billing     not known — "),
            "{}",
            unsaid[2]
        );
    }

    #[test]
    fn a_session_billed_both_ways_costs_what_it_spent_by_use_and_says_so() {
        for ([first, then], spent) in [
            ([Billing::Plan, Billing::Metered], "$0.50"),
            ([Billing::Metered, Billing::Plan], "$0.25"),
        ] {
            let summary = lines(&folded(&[
                billed(first),
                usage(Some(0.25)),
                billed(then),
                usage(Some(0.5)),
            ]));
            assert_eq!(summary[1], format!("cost        metered part {spent}"));
            assert!(
                summary[2].starts_with("billing     plan and metered — "),
                "{}",
                summary[2]
            );
        }
    }

    #[test]
    fn a_plan_session_prints_no_dollar_figure() {
        let summary = lines(&folded(&[
            billed(Billing::Plan),
            usage(Some(0.25)),
            usage(None),
        ]));
        for line in &summary {
            assert!(!line.contains('$'), "{line}");
            assert!(!line.contains("API"), "{line}");
        }
        assert_eq!(summary[1], "cost        —");
    }

    #[test]
    fn a_fully_reported_cost_is_the_bare_figure() {
        let summary = lines(&folded(&[usage(Some(0.25)), usage(Some(0.5))]));
        assert_eq!(summary[1], "cost        $0.75");
    }
}
