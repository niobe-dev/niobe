// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What the CLI started a turn of its own to tell the agent.
//!
//! When background work has news and no turn is running, the CLI starts a
//! turn on it with a `<task-notification>` in the operator's place: a
//! monitor's event, the notice that a monitor expired, a monitor's stream or
//! a background command ending. Its stream says nothing of what that turn
//! was started on — for a monitor's event not a line, recorded on Claude Code
//! 2.1.333 on 1 December 2026 — and the reply that follows reads as an
//! answer to nobody, under the last prompt or alone on a cleared screen,
//! since the monitor outlives `/clear`. The CLI writes each such
//! notification to its transcript as a user record marked
//! `origin.kind: task-notification`, before the turn's `init` reaches the
//! stream (measured at each of three such turns that day), so the live
//! session reads it there, and a transcript read back reads the same record.

use crate::transcript::tag;
use niobe_core::Event;
use serde::Deserialize;

/// The tag each notification of background work opens with, in the turn or
/// the attachment that carries it. Read off the transcripts on the machine
/// this was written on, 1 November 2026: each of the 3,505 that named a call
/// named it inside one.
pub(crate) const NOTIFICATION: &str = "<task-notification>";

/// The `origin.kind` of the turn the CLI writes when background work has
/// news.
///
/// Read off the transcripts on the machine this was written on, 19 September
/// 2026: 1,111 such turns from twenty-two releases between 2.1.231 and
/// 2.1.277, each one a `<task-notification>`. 932 of them name the call that
/// started the work in `<tool-use-id>` and how it ended in `<status>`; the
/// rest — a monitor's events among them — name no call.
pub(crate) const TASK_NOTIFICATION: &str = "task-notification";

/// The most characters of the CLI's summary, or of a monitor's event, a
/// notice carries. A monitor's event is whatever its command printed, which
/// can be any length.
const SAID: usize = 200;

/// One record of the CLI's that opened a turn of its own: its id, by which
/// it is not read twice, and what it told the agent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Opening {
    pub(crate) uuid: Option<String>,
    pub(crate) text: String,
}

/// Each `<task-notification>` element in `text`, from its opening tag on.
/// One turn can hold several, and each is read on its own: a tag read off
/// the whole text would be the first notification's.
pub(crate) fn notifications(text: &str) -> impl Iterator<Item = &str> {
    text.split(NOTIFICATION).skip(1)
}

/// The records of notifications that open the turn the transcript `tail`
/// ends in, oldest first: those after the turn's last reply and after the
/// last prompt or result, and after the record `after`, which was read
/// already.
///
/// Read from the end, so only the turn's own records are parsed; a line the
/// CLI was cut off writing, or of a shape this does not read, is passed over.
pub(crate) fn opening(tail: &str, after: Option<&str>) -> Vec<Opening> {
    let mut opened = Vec::new();
    for line in tail.lines().rev() {
        let Ok(record) = serde_json::from_str::<Record>(line) else {
            continue;
        };
        match record.kind.as_deref() {
            Some("assistant") => break,
            Some("user") => {
                if after.is_some() && record.uuid.as_deref() == after {
                    break;
                }
                match record.notification() {
                    Some(text) => opened.push(Opening {
                        uuid: record.uuid,
                        text,
                    }),
                    None => break,
                }
            }
            _ => {}
        }
    }
    opened.reverse();
    opened
}

/// The notice for one notification, `notification` being its element: what
/// the CLI's summary and, for a monitor, its event say. `None` where it says
/// neither.
pub(crate) fn notice(notification: &str) -> Option<Event> {
    let summary = tag(notification, "summary").and_then(opening_line);
    let event = tag(notification, "event").and_then(opening_line);
    let what = match (summary, event) {
        (Some(summary), Some(event)) => format!("{summary} — {event}"),
        (Some(said), None) | (None, Some(said)) => said,
        (None, None) => return None,
    };
    Some(Event::Notice {
        message: format!("the CLI started this turn to tell the agent: {what}"),
    })
}

/// The first line of `text` with anything in it, cut to [`SAID`]
/// characters, and an ellipsis after it where more follows.
fn opening_line(text: &str) -> Option<String> {
    let mut lines = text
        .lines()
        .map(str::trim)
        .skip_while(|line| line.is_empty());
    let first = lines.next()?;
    let mut said: String = first.chars().take(SAID).collect();
    if said.len() < first.len() {
        said.push('…');
    } else if lines.any(|line| !line.is_empty()) {
        said.push_str(" …");
    }
    Some(said)
}

/// A transcript line, read for whether it is a notification the CLI opened a
/// turn with.
#[derive(Deserialize)]
struct Record {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    uuid: Option<String>,
    /// Where the turn came from, which the CLI writes both as a bare word and
    /// as an object with a `kind`; read as a value so either reads.
    #[serde(default)]
    origin: Option<serde_json::Value>,
    #[serde(default)]
    message: Option<Body>,
}

#[derive(Deserialize)]
struct Body {
    #[serde(default)]
    content: Option<serde_json::Value>,
}

impl Record {
    /// What the record told the agent, where it is a notification of the
    /// CLI's written as a turn of its own.
    fn notification(&self) -> Option<String> {
        let kind = self.origin.as_ref()?.get("kind")?.as_str()?;
        if kind != TASK_NOTIFICATION {
            return None;
        }
        match self.message.as_ref()?.content.as_ref()? {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Array(blocks) => {
                let text: Vec<&str> = blocks
                    .iter()
                    .filter(|block| {
                        block.get("type").and_then(|kind| kind.as_str()) == Some("text")
                    })
                    .filter_map(|block| block.get("text")?.as_str())
                    .collect();
                (!text.is_empty()).then(|| text.join("\n"))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record the CLI wrote, on Claude Code 2.1.333, when a monitor
    /// started before a `/clear` expired, which started a turn of its own.
    const EXPIRED: &str = r#"{"parentUuid":"245957c5","isSidechain":false,"promptId":"27c213bd","type":"user","message":{"role":"user","content":"<task-notification>\n<task-id>bj2u282zx</task-id>\n<summary>Monitor event: \"gate failures or completion in gate.log\"</summary>\n<event>[Monitor expired after 30m with 2 events delivered. Re-arm it if you still need the watch.]</event>\n</task-notification>"},"uuid":"723498d2","timestamp":"2026-12-01T00:12:17.896Z","permissionMode":"auto","origin":{"kind":"task-notification","producer":"session-task"},"promptSource":"system","turnOrigin":"task_notification","sessionId":"s-1","version":"2.1.333"}"#;

    /// A monitor's event, as the CLI wrote it the same day.
    const TICK: &str = r#"{"type":"user","message":{"role":"user","content":"<task-notification>\n<task-id>bqbm975gw</task-id>\n<summary>Monitor event: \"tick events from the 2-step sleep loop\"</summary>\n<event>tick 1</event>\n</task-notification>"},"uuid":"b67dffc8","origin":{"kind":"task-notification","producer":"session-task"},"promptSource":"system","turnOrigin":"task_notification"}"#;

    /// A monitor's command ending, which names the call that started it.
    const ENDED: &str = r#"{"type":"user","message":{"role":"user","content":"<task-notification>\n<task-id>bqbm975gw</task-id>\n<tool-use-id>toolu_01Q5</tool-use-id>\n<output-file>/tmp/bqbm975gw.output</output-file>\n<status>completed</status>\n<summary>Monitor \"tick events from the 2-step sleep loop\" stream ended</summary>\n<event>tick 2</event>\n</task-notification>"},"uuid":"48c59896","origin":{"kind":"task-notification","producer":"session-task","runId":"0mx3y95vl"},"promptSource":"system","turnOrigin":"task_notification"}"#;

    const REPLY: &str = r#"{"type":"assistant","message":{"model":"claude-haiku-5-5","id":"msg_1","role":"assistant","content":[{"type":"text","text":"ok"}]},"uuid":"a1"}"#;
    const PROMPT: &str = r#"{"type":"user","message":{"role":"user","content":"Watch the build."},"uuid":"p1","origin":{"kind":"human"},"turnOrigin":"sdk"}"#;
    const ENQUEUED: &str = r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-01T00:12:17.732Z","content":"<task-notification>\n<task-id>bj2u282zx</task-id>\n</task-notification>"}"#;
    const BOOKKEEPING: &str =
        r#"{"type":"data-flow-records","v":1,"records":[{"response_id":"msg_1"}]}"#;

    fn tail(lines: &[&str]) -> String {
        lines.join("\n") + "\n"
    }

    fn uuids(openings: &[Opening]) -> Vec<Option<&str>> {
        openings
            .iter()
            .map(|opening| opening.uuid.as_deref())
            .collect()
    }

    #[test]
    fn the_notifications_after_the_last_reply_are_what_the_turn_opened_on_oldest_first() {
        let read = opening(
            &tail(&[
                PROMPT,
                REPLY,
                ENQUEUED,
                TICK,
                BOOKKEEPING,
                ENDED,
                BOOKKEEPING,
            ]),
            None,
        );
        assert_eq!(uuids(&read), [Some("b67dffc8"), Some("48c59896")]);
        assert!(read[0].text.contains("<event>tick 1</event>"), "{read:?}");
    }

    #[test]
    fn a_turn_the_operator_opened_opened_on_no_notification() {
        assert_eq!(opening(&tail(&[TICK, REPLY, PROMPT]), None), []);
        assert_eq!(opening(&tail(&[REPLY]), None), []);
        assert_eq!(opening("", None), []);
    }

    #[test]
    fn a_notification_read_already_is_not_read_again() {
        assert_eq!(
            uuids(&opening(&tail(&[REPLY, TICK, ENDED]), Some("b67dffc8"))),
            [Some("48c59896")]
        );
        assert_eq!(opening(&tail(&[REPLY, TICK]), Some("b67dffc8")), []);
    }

    #[test]
    fn a_record_cut_off_or_of_another_shape_is_passed_over() {
        let cut = &EXPIRED[..EXPIRED.len() / 2];
        assert_eq!(
            uuids(&opening(&tail(&[REPLY, EXPIRED, cut, "[1,2]", "{}"]), None)),
            [Some("723498d2")]
        );
    }

    fn said(record: &str) -> String {
        let openings = opening(&tail(&[record]), None);
        let notices: Vec<Event> = openings
            .iter()
            .flat_map(|opening| notifications(&opening.text))
            .filter_map(notice)
            .collect();
        match notices.as_slice() {
            [Event::Notice { message }] => message.clone(),
            other => panic!("one notice, not {other:?}"),
        }
    }

    #[test]
    fn a_monitor_that_expired_is_said_in_the_clis_words() {
        assert_eq!(
            said(EXPIRED),
            "the CLI started this turn to tell the agent: Monitor event: \"gate failures or \
             completion in gate.log\" — [Monitor expired after 30m with 2 events delivered. \
             Re-arm it if you still need the watch.]"
        );
        assert_eq!(
            said(TICK),
            "the CLI started this turn to tell the agent: Monitor event: \"tick events from the \
             2-step sleep loop\" — tick 1"
        );
    }

    #[test]
    fn a_long_or_many_lined_event_is_cut_to_its_opening() {
        let lines = format!("{}\\nsecond line", "é".repeat(SAID + 50));
        let record = TICK.replace("tick 1", &lines);
        let message = said(&record);
        let event = message
            .rsplit(" — ")
            .next()
            .expect("the event follows the summary");
        assert_eq!(event, format!("{}…", "é".repeat(SAID)));

        let record = TICK.replace("tick 1", "\\n\\n  tick 1\\ntick 2");
        assert!(said(&record).ends_with(" — tick 1 …"), "{}", said(&record));
    }

    #[test]
    fn a_notification_that_says_nothing_is_no_notice() {
        assert_eq!(notice("<task-id>b1</task-id>\n</task-notification>"), None);
        assert_eq!(
            notice("<summary>  </summary><event>\n</event>"),
            None,
            "blank"
        );
    }
}
