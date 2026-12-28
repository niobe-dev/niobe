// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The session store, as the journal the shell writes through.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::SystemTime;

use niobe_core::event::Event;
use niobe_store::{Recorder, SessionId};
use niobe_tui::app::App;
use niobe_tui::journal::{Journal, JournalError};

use crate::repo;

/// Records the shell's events into the session store of a repository, on a
/// thread of its own.
///
/// The shell hands each event over and goes on drawing: SQLite waits out a
/// lock another process holds on the store — a `sqlite3` shell, a backup — for
/// up to its busy timeout on every write, and on the loop that wait was a
/// frozen screen for every event. The writer keeps the events in the order
/// they were handed over, dates each by when it was, and answers for every
/// one through [`Journal::settled`].
///
/// For a new session the store is opened on the first event that is more than
/// the backend's report of itself, not when the shell opens: looking at the
/// shell and quitting leaves no `.niobe` directory behind and no empty session
/// in the list, though the backend said what it offers as it started.
#[derive(Debug)]
pub struct StoreJournal {
    /// Where events go to be written; taken when the journal is finished.
    events: Option<mpsc::Sender<Handed>>,
    answers: mpsc::Receiver<Written>,
    writer: Option<JoinHandle<()>>,
    /// Set once nothing more will be handed over: see [`write`].
    closing: Arc<AtomicBool>,
    /// Events handed over that have not been answered for yet.
    waiting: u64,
    /// The refusals of events the writer could not be handed, behind
    /// whatever it answered for the events before them.
    unsent: Vec<JournalError>,
    session: Option<SessionId>,
}

/// One event on its way to the writer, with the time it happened.
#[derive(Debug)]
struct Handed {
    event: Event,
    at: SystemTime,
}

/// How the writer kept one event, with the session it is recorded in.
type Written = Result<Option<SessionId>, JournalError>;

/// What the writer records into.
#[derive(Debug)]
enum Target {
    /// Nothing recorded yet; the store of this repository root is opened on the
    /// first event that is not one of the backend's reports of itself
    /// ([`Event::reports_the_backend_alone`]). Those that came before it are
    /// held here, with when they happened, and written ahead of it.
    Pending { root: PathBuf, held: Vec<Handed> },
    /// Recording.
    Open(Recorder),
}

/// How a journal ended: the session it recorded, and the events of its last
/// moments that were never saved, which the shell had closed too soon to say.
#[derive(Debug)]
pub struct Finished {
    /// The session recorded, once anything has been.
    pub session: Option<SessionId>,
    /// How many events went unsaved after the shell last asked.
    pub unsaved: u64,
    /// Why the last of them was refused.
    pub error: Option<String>,
}

impl StoreJournal {
    /// A journal that opens the store of the repository at `root` on its first
    /// event that is more than the backend's report of itself, and records a
    /// new session there, beginning with the reports it held.
    pub fn pending(root: PathBuf) -> Self {
        Self::start(
            Target::Pending {
                root,
                held: Vec::new(),
            },
            None,
        )
    }

    /// A journal that goes on recording into `recorder`'s session.
    pub fn open(recorder: Recorder) -> Self {
        let session = recorder.session();
        Self::start(Target::Open(recorder), session)
    }

    fn start(target: Target, session: Option<SessionId>) -> Self {
        let (events, handed) = mpsc::channel();
        let (written, answers) = mpsc::channel();
        let closing = Arc::new(AtomicBool::new(false));
        let writer = {
            let closing = Arc::clone(&closing);
            std::thread::spawn(move || write(target, &handed, &written, &closing))
        };
        Self {
            events: Some(events),
            answers,
            writer: Some(writer),
            closing,
            waiting: 0,
            unsent: Vec::new(),
            session,
        }
    }

    /// The session being recorded, once the writer has said it recorded
    /// anything.
    pub fn session(&self) -> Option<SessionId> {
        self.session
    }

    /// Keeps what `app` made of the record it was taken up from — the end of
    /// a command that record never saw end, the session it left — dated
    /// where that record stops, by [`App::left_at`]: that is when the process
    /// before this one stopped. Dated when it is written, a session read back
    /// again would have had the command and the turn the kill cut run on
    /// until the moment it was opened.
    pub fn keep_taking_up(&mut self, app: &mut App) {
        let at = app.left_at().unwrap_or_else(SystemTime::now);
        for event in app.take_produced() {
            self.append_at(&event, at);
        }
    }

    /// Hands one event over to be kept, dated `at`.
    fn append_at(&mut self, event: &Event, at: SystemTime) {
        panic_if_the_environment_asks();
        let handed = Handed {
            event: event.clone(),
            at,
        };
        match &self.events {
            Some(events) if events.send(handed).is_ok() => {
                self.waiting = self.waiting.saturating_add(1);
            }
            _ => self
                .unsent
                .push("the session store's writer has stopped".into()),
        }
    }

    /// Waits for every event handed over to be written or refused, and says
    /// what became of those the shell was never told about.
    pub fn finish(mut self) -> Finished {
        self.close();
        let mut finished = Finished {
            session: None,
            unsaved: 0,
            error: None,
        };
        for refused in self.settled().into_iter().filter_map(Result::err) {
            finished.unsaved = finished.unsaved.saturating_add(1);
            finished.error = Some(refused.to_string());
        }
        // A writer that panicked answered for none of what it still held.
        finished.unsaved = finished.unsaved.saturating_add(self.waiting);
        finished.session = self.session;
        finished
    }

    fn close(&mut self) {
        self.closing.store(true, Ordering::Release);
        self.events = None;
        if let Some(writer) = self.writer.take() {
            // A panic on the writer is already reported by the hook; what it
            // left unwritten is counted from `waiting`.
            drop(writer.join());
        }
    }

    fn answered(&mut self, written: Written) -> Result<(), JournalError> {
        self.waiting = self.waiting.saturating_sub(1);
        let session = written?;
        if session.is_some() {
            self.session = session;
        }
        Ok(())
    }
}

impl Journal for StoreJournal {
    fn recorded_as(&self) -> Option<String> {
        self.session().map(|session| session.to_string())
    }

    fn append(&mut self, event: &Event) {
        self.append_at(event, SystemTime::now());
    }

    fn settled(&mut self) -> Vec<Result<(), JournalError>> {
        let mut settled = Vec::new();
        while let Ok(written) = self.answers.try_recv() {
            settled.push(self.answered(written));
        }
        settled.extend(self.unsent.drain(..).map(Err));
        settled
    }
}

impl Drop for StoreJournal {
    /// Waits for the writer, so that a session the binary opens next — or a
    /// test reading the store — finds everything this one was handed.
    fn drop(&mut self) {
        self.close();
    }
}

/// The writer: records every event handed over, in order, and answers for
/// each.
///
/// Once the journal is closing, the first refusal ends the writing: an event
/// that waited out the busy timeout says the store is held, and each of the
/// rest would wait it out again, holding up the quit by that much for every
/// event still queued. They are refused instead, with that refusal's reason.
fn write(
    mut target: Target,
    handed: &mpsc::Receiver<Handed>,
    written: &mpsc::Sender<Written>,
    closing: &AtomicBool,
) {
    let mut given_up: Option<String> = None;
    for handed_over in handed {
        panic_in_the_writer_if_the_environment_asks();
        let outcomes = match &given_up {
            Some(reason) => vec![Err(reason.clone().into())],
            None => target.record(handed_over),
        };
        for outcome in outcomes {
            if let Err(error) = &outcome
                && closing.load(Ordering::Acquire)
            {
                given_up.get_or_insert_with(|| error.to_string());
            }
            // A journal dropped without being finished has stopped listening,
            // and the events are written all the same.
            drop(written.send(outcome));
        }
    }
    // What is still held is the backend describing itself in a session
    // nobody used, which is left unrecorded on purpose rather than lost.
    if let Target::Pending { held, .. } = target {
        for _ in held {
            drop(written.send(Ok(None)));
        }
    }
}

impl Target {
    /// Records `handed`, and answers for it and for every event held until it
    /// came; answers for nothing while it is itself held.
    fn record(&mut self, handed: Handed) -> Vec<Written> {
        match self {
            Self::Open(recorder) => vec![keep(recorder, &handed)],
            Self::Pending { root, held } => {
                held.push(handed);
                if held
                    .iter()
                    .all(|held| held.event.reports_the_backend_alone())
                {
                    return Vec::new();
                }
                match repo::open_or_create_store(root) {
                    Ok(store) => {
                        let held = std::mem::take(held);
                        let mut recorder = Recorder::new(store);
                        let written = held.iter().map(|held| keep(&mut recorder, held)).collect();
                        *self = Self::Open(recorder);
                        written
                    }
                    // A store that failed to open stays pending, so the next
                    // event tries again rather than the whole session going
                    // unrecorded. The event that tried is refused; the
                    // backend's reports before it are held on.
                    Err(error) => {
                        held.pop();
                        vec![Err(error.into())]
                    }
                }
            }
        }
    }
}

/// Records one event into `recorder`'s session, and says which session that is.
fn keep(recorder: &mut Recorder, handed: &Handed) -> Written {
    // A conversation started over is a session of its own, whose first
    // record says so: the session before it keeps its own figures, and
    // can be opened again.
    if matches!(handed.event, Event::Cleared) {
        recorder.start_over();
    }
    recorder.record_at(&handed.event, handed.at)?;
    Ok(recorder.session())
}

/// The variable that asks for the panic below.
#[cfg(debug_assertions)]
const PANIC_ON_RECORD: &str = "NIOBE_TEST_PANIC_ON_RECORD";

/// Panics while the shell holds the terminal, when the environment asks for it.
///
/// A panic is the one way out of the shell that no test reaches on its own: the
/// terminal is put back by the panic hook rather than by the guard, the hook
/// writes to the process's own standard output, and nothing in the shell
/// panics on purpose. Proving that path needs the binary running on a real
/// terminal and something inside the event loop that panics, and the journal is
/// the only code of this crate the loop calls. `tests/pty.rs` sets the variable
/// and reads the sequences that came back.
///
/// Compiled out without debug assertions, so the released binary carries no
/// such switch.
#[cfg(debug_assertions)]
fn panic_if_the_environment_asks() {
    if std::env::var_os(PANIC_ON_RECORD).is_some() {
        panic!("{PANIC_ON_RECORD} asked for a panic while the shell held the terminal");
    }
}

#[cfg(not(debug_assertions))]
fn panic_if_the_environment_asks() {}

/// The variable that asks for the panic below.
#[cfg(debug_assertions)]
const PANIC_IN_THE_WRITER: &str = "NIOBE_TEST_PANIC_IN_THE_WRITER";

/// Panics the writer on the first event it is handed, when the environment
/// asks for it.
///
/// The writer is a thread of its own, and a panic there must end that thread
/// and leave the terminal with the loop that holds it: what the writer did
/// not keep is reported as not saved, and the session goes on. `tests/pty.rs`
/// sets the variable and reads what the shell drew after the panic.
///
/// Compiled out without debug assertions, as [`panic_if_the_environment_asks`]
/// is.
#[cfg(debug_assertions)]
fn panic_in_the_writer_if_the_environment_asks() {
    if std::env::var_os(PANIC_IN_THE_WRITER).is_some() {
        panic!("{PANIC_IN_THE_WRITER} asked for a panic in the session store's writer");
    }
}

#[cfg(not(debug_assertions))]
fn panic_in_the_writer_if_the_environment_asks() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    use niobe_core::session::SessionState;
    use niobe_tui::app::{EntryKind, Repo};
    use niobe_tui::clock::{Clock, LocalMoment, Stamp};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn send(app: &mut App, journal: &mut StoreJournal, prompt: &str) {
        for c in prompt.chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        for event in app.take_produced() {
            journal.append(&event);
        }
    }

    /// The next `count` answers of the writer, waited for.
    fn answers(journal: &mut StoreJournal, count: usize) -> Vec<Result<(), JournalError>> {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut answers = Vec::new();
        while answers.len() < count {
            assert!(Instant::now() < deadline, "the writer answered {answers:?}");
            answers.extend(journal.settled());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            answers.len(),
            count,
            "the writer answered for more than was asked"
        );
        answers
    }

    /// The transcript as the session left it: the shell's own notices are not
    /// session content and are not recorded.
    fn timeline(app: &App) -> Vec<niobe_tui::app::Entry> {
        app.entries()
            .iter()
            .filter(|entry| entry.kind != EntryKind::Notice)
            .cloned()
            .collect()
    }

    #[test]
    fn a_cleared_conversation_is_recorded_as_a_session_of_its_own() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let root = dir.path().to_path_buf();
        let said = |text: &str| Event::UserMessage {
            text: text.to_owned(),
        };

        let mut journal = StoreJournal::pending(root.clone());
        for event in [
            said("before"),
            Event::TurnEnded,
            Event::Cleared,
            said("after"),
            Event::TurnEnded,
        ] {
            journal.append(&event);
        }
        let last = journal.finish().session.expect("something was recorded");

        let store = repo::open_existing_store(&root)
            .expect("the store opens")
            .expect("the store exists");
        let sessions = store.sessions().expect("the sessions list");
        assert_eq!(sessions.len(), 2, "{sessions:?}");
        let kinds = |session| -> Vec<Event> {
            store
                .events(session)
                .expect("the session loads")
                .into_iter()
                .map(|stored| stored.event)
                .collect()
        };
        let first = sessions
            .iter()
            .map(|s| s.id)
            .find(|id| *id != last)
            .expect("an earlier session");
        assert_eq!(kinds(first), [said("before"), Event::TurnEnded]);
        assert_eq!(
            kinds(last),
            [Event::Cleared, said("after"), Event::TurnEnded]
        );
    }

    /// Hands on what the shell produced as the event loop does, once the
    /// prompts held behind a clear have been settled.
    fn hand_on(app: &mut App, journal: &mut StoreJournal) {
        app.settle_clear();
        for event in app.take_produced() {
            journal.append(&event);
        }
    }

    /// A prompt sent after `/clear` and before the backend started the
    /// conversation over is recorded in the session the clear opens, after
    /// the clear, and that session read back is the one the shell showed.
    #[test]
    fn a_prompt_sent_while_a_clear_waits_is_recorded_in_the_conversation_it_opens() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let root = dir.path().to_path_buf();
        let mut live = App::new(Repo::default()).attached();
        live.apply(&Event::Commands {
            commands: vec![niobe_core::event::SlashCommand {
                name: "clear".to_owned(),
                description: String::new(),
                argument_hint: None,
                mid_prompt: false,
            }],
        });
        let mut journal = StoreJournal::pending(root.clone());
        send(&mut live, &mut journal, "/clear");
        send(&mut live, &mut journal, "foo");
        for event in [
            Event::Cleared,
            Event::TurnEnded,
            Event::AssistantMessage {
                text: "bar".to_owned(),
                agent: None,
            },
            Event::TurnEnded,
        ] {
            live.apply(&event);
            journal.append(&event);
            hand_on(&mut live, &mut journal);
        }
        let last = journal.finish().session.expect("something was recorded");

        let store = repo::open_existing_store(&root)
            .expect("the store opens")
            .expect("the store exists");
        let sessions = store.sessions().expect("the sessions list");
        assert_eq!(sessions.len(), 2, "{sessions:?}");
        let first = sessions
            .iter()
            .map(|s| s.id)
            .find(|id| *id != last)
            .expect("an earlier session");
        assert_eq!(texts(&root, first), [said("/clear")]);
        let opened = store.events(last).expect("the session loads");
        assert_eq!(
            opened.iter().map(|s| s.event.clone()).collect::<Vec<_>>(),
            [
                Event::Cleared,
                said("foo"),
                Event::TurnEnded,
                Event::AssistantMessage {
                    text: "bar".to_owned(),
                    agent: None,
                },
                Event::TurnEnded,
            ]
        );
        assert!(
            opened.windows(2).all(|pair| pair[0].at <= pair[1].at),
            "the session's events are dated in the order they are kept"
        );

        let mut read_back = App::new(Repo::default());
        read_back.extend(opened.iter().map(|s| &s.event));
        assert_eq!(live.session().user_messages(), 1);
        assert_eq!(
            read_back.session().user_messages(),
            live.session().user_messages()
        );
        assert_eq!(read_back.session().turns(), live.session().turns());
        assert_eq!(timeline(&read_back), timeline(&live));
    }

    #[test]
    fn nothing_is_created_until_the_first_event() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let journal = StoreJournal::pending(dir.path().to_path_buf());

        assert_eq!(journal.session(), None);
        assert!(!dir.path().join(".niobe").exists());
    }

    /// What the `claude` driver reports of the CLI as it starts, before the
    /// operator has done anything.
    fn startup_reports() -> Vec<Event> {
        vec![
            Event::Commands {
                commands: Vec::new(),
            },
            Event::Account {
                plan: Some("Claude Max".to_owned()),
            },
            Event::ModelConfigured {
                model: "claude-opus-4-1".to_owned(),
                effort: Some("high".to_owned()),
            },
            Event::Models { models: Vec::new() },
        ]
    }

    #[test]
    fn a_shell_quit_with_nothing_done_records_no_session() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut journal = StoreJournal::pending(dir.path().to_path_buf());
        for event in startup_reports() {
            journal.append(&event);
        }

        let finished = journal.finish();

        assert_eq!(finished.session, None);
        assert_eq!(finished.unsaved, 0, "{:?}", finished.error);
        assert!(!dir.path().join(".niobe").exists());
    }

    #[test]
    fn the_backends_startup_reports_are_kept_once_something_is_done() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let root = dir.path().to_path_buf();
        let mut journal = StoreJournal::pending(root.clone());
        for event in startup_reports() {
            journal.append(&event);
        }
        let prompt = Event::UserMessage {
            text: "add etag support".to_owned(),
        };
        journal.append(&prompt);
        let session = journal
            .finish()
            .session
            .expect("the prompt opened a session");

        let store = repo::open_existing_store(&root)
            .expect("the store opens")
            .expect("the store exists");
        let stored: Vec<Event> = store
            .events(session)
            .expect("the session loads")
            .into_iter()
            .map(|stored| stored.event)
            .collect();
        let mut expected = startup_reports();
        expected.push(prompt);
        assert_eq!(stored, expected);
    }

    #[test]
    fn prompts_sent_in_the_shell_come_back_after_a_restart() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let root = dir.path().to_path_buf();

        let mut before = App::new(Repo::default());
        let mut journal = StoreJournal::pending(root.clone());
        send(&mut before, &mut journal, "add etag support");
        send(&mut before, &mut journal, "and a test for the 304 path");
        let session = journal
            .finish()
            .session
            .expect("the first prompt opened a session");

        let store = repo::open_existing_store(&root)
            .expect("the store opens")
            .expect("the store exists");
        let stored = store.events(session).expect("the session loads");
        let mut after = App::new(Repo::default());
        after.extend(stored.iter().map(|s| &s.event));

        assert_eq!(timeline(&after), timeline(&before));
        assert_eq!(timeline(&after).len(), 2);
        assert_eq!(after.session(), before.session());
        assert_eq!(
            *after.session(),
            SessionState::replay(stored.iter().map(|s| &s.event))
        );
    }

    #[test]
    fn a_session_read_back_shows_the_times_the_store_recorded_it_at() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let root = dir.path().to_path_buf();

        let mut before = App::new(Repo::default());
        let mut journal = StoreJournal::pending(root.clone());
        send(&mut before, &mut journal, "add etag support");
        send(&mut before, &mut journal, "and a test for the 304 path");
        let session = journal
            .finish()
            .session
            .expect("the first prompt opened a session");

        let store = repo::open_existing_store(&root)
            .expect("the store opens")
            .expect("the store exists");
        let stored = store.events(session).expect("the session loads");

        // The shell reading it back is running on a clock of its own, and a
        // resumed turn must not be dated by it.
        let read_at = Stamp::new(SystemTime::UNIX_EPOCH, LocalMoment::at(0, 3, 0));
        let clock = Clock::system();
        let mut after = App::new(Repo::default());
        after.tick(Instant::now(), Some(read_at));
        after.extend_at(stored.iter().map(|s| (&s.event, clock.at(s.at))));

        let recorded: Vec<SystemTime> = stored.iter().map(|s| s.at).collect();
        let shown: Vec<SystemTime> = timeline(&after)
            .iter()
            .map(|entry| {
                entry
                    .at
                    .expect("a recorded entry carries the time it was recorded at")
                    .at()
            })
            .collect();

        assert_eq!(shown.len(), 2);
        assert_eq!(
            shown, recorded,
            "the shell dated a resumed session by its own clock"
        );
        assert!(
            shown.iter().all(|at| *at != SystemTime::UNIX_EPOCH),
            "the entries were stamped with the moment they were read"
        );
        assert_eq!(
            after.stamp(),
            Some(read_at),
            "the live clock did not come back after the recorded fold"
        );
    }

    /// A store that cannot be written is reported on every event, so the shell
    /// says so each time rather than going quiet after the first, and the
    /// journal opens it once it can be written again.
    #[test]
    fn a_read_only_store_is_reported_and_recording_starts_once_it_can_be_written() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let root = dir.path().to_path_buf();
        drop(repo::open_or_create_store(&root).expect("the store is created"));
        let path = repo::store_path(&root);
        let mode = |p: &std::path::Path, m| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m))
                .expect("the mode can be set");
        };
        mode(&path, 0o444);
        mode(path.parent().expect("the store has a directory"), 0o555);
        if std::fs::OpenOptions::new().write(true).open(&path).is_ok() {
            // Permissions do not bind this user, as for root. A check this
            // machine cannot make, which a CI runner must be able to.
            mode(path.parent().expect("the store has a directory"), 0o755);
            assert!(
                std::env::var_os("CI").is_none(),
                "file permissions do not bind this user, so a read-only store cannot be tested"
            );
            return;
        }

        let mut journal = StoreJournal::pending(root.clone());
        let event = Event::UserMessage {
            text: "hello".to_owned(),
        };
        for _ in 0..2 {
            journal.append(&event);
            let answered = answers(&mut journal, 1);
            let error = answered[0]
                .as_ref()
                .expect_err("a read-only store keeps nothing");
            assert!(error.to_string().contains("readonly"), "{error}");
        }
        assert_eq!(journal.session(), None);

        mode(path.parent().expect("the store has a directory"), 0o755);
        mode(&path, 0o644);
        journal.append(&event);
        let answered = answers(&mut journal, 1);
        assert!(answered[0].is_ok(), "{answered:?}");
        let session = journal.session().expect("a session was opened");
        let store = repo::open_existing_store(&root)
            .expect("the store opens")
            .expect("the store exists");
        assert_eq!(
            store
                .events(session)
                .expect("the session was just written to the store")
                .len(),
            1
        );
    }

    /// Another process holding the store's write lock, as a `sqlite3` shell
    /// inside `BEGIN EXCLUSIVE` or a backup does, until it is dropped.
    fn lock(root: &std::path::Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(repo::store_path(root))
            .expect("a second connection to the store opens");
        conn.execute_batch("BEGIN EXCLUSIVE")
            .expect("the lock is free to take");
        conn
    }

    fn said(text: &str) -> Event {
        Event::UserMessage {
            text: text.to_owned(),
        }
    }

    /// A journal that has written its first event, so the store and the
    /// session exist for another process to lock.
    fn recording(root: &std::path::Path) -> StoreJournal {
        let mut journal = StoreJournal::pending(root.to_path_buf());
        journal.append(&said("first"));
        let answered = answers(&mut journal, 1);
        assert!(answered[0].is_ok(), "{answered:?}");
        journal
    }

    fn texts(root: &std::path::Path, session: SessionId) -> Vec<Event> {
        repo::open_existing_store(root)
            .expect("the store opens")
            .expect("the store exists")
            .events(session)
            .expect("the session loads")
            .into_iter()
            .map(|stored| stored.event)
            .collect()
    }

    #[test]
    fn an_event_is_taken_at_once_while_another_process_holds_the_store() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut journal = recording(dir.path());
        let held = lock(dir.path());

        let started = Instant::now();
        journal.append(&said("second"));
        let taken = started.elapsed();
        drop(held);

        assert!(
            taken < Duration::from_secs(2),
            "the shell waited {taken:?} on a store another process held"
        );
    }

    #[test]
    fn events_handed_over_while_the_store_is_held_are_written_in_order_once_it_is_let_go() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut journal = recording(dir.path());
        let held = lock(dir.path());

        journal.append(&said("second"));
        journal.append(&said("third"));
        let handed_by = SystemTime::now();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(journal.settled().len(), 0, "the writer got past the lock");
        drop(held);

        assert!(answers(&mut journal, 2).iter().all(Result::is_ok));
        let finished = journal.finish();
        assert_eq!(finished.unsaved, 0);
        let session = finished.session.expect("the first event opened a session");
        assert_eq!(
            texts(dir.path(), session),
            [said("first"), said("second"), said("third")]
        );
        let store = repo::open_existing_store(dir.path())
            .expect("the store opens")
            .expect("the store exists");
        let stored = store.events(session).expect("the session loads");
        assert!(
            stored[1].at <= handed_by && stored[2].at <= handed_by,
            "the events were dated by the write that waited out the lock"
        );
    }

    #[test]
    fn events_the_store_still_refuses_when_the_shell_closes_are_counted_as_unsaved() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let mut journal = recording(dir.path());
        let held = lock(dir.path());

        for text in ["second", "third", "fourth"] {
            journal.append(&said(text));
        }
        let started = Instant::now();
        let finished = journal.finish();
        let took = started.elapsed();
        drop(held);

        assert_eq!(finished.unsaved, 3);
        let error = finished.error.expect("the refusal says why");
        assert!(error.contains("locked"), "{error}");
        // Each event that waits out the lock takes the store's five-second
        // busy timeout at the least, since SQLite gives up once the sleeps it
        // asked for add up to it and a starved machine only oversleeps them:
        // once per event is fifteen seconds or more however fast the machine,
        // while the one wait the quit owes has been seen to take ten on a
        // hosted runner.
        assert!(
            took < Duration::from_secs(15),
            "the quit waited {took:?}, out the lock once per event"
        );
        let session = finished.session.expect("the first event opened a session");
        assert_eq!(texts(dir.path(), session), [said("first")]);
    }

    #[test]
    fn a_resumed_journal_appends_after_what_was_there() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let root = dir.path().to_path_buf();

        let mut app = App::new(Repo::default());
        let mut journal = StoreJournal::pending(root.clone());
        send(&mut app, &mut journal, "one");
        let session = journal.finish().session.expect("a session was opened");

        let store = repo::open_existing_store(&root)
            .expect("the store opens")
            .expect("the store exists");
        let recorder = Recorder::resume(store, session).expect("the session exists");
        let mut journal = StoreJournal::open(recorder);
        send(&mut app, &mut journal, "two");

        let finished = journal.finish();
        assert_eq!(finished.session, Some(session));
        assert_eq!(finished.unsaved, 0);
        let store = repo::open_existing_store(&root)
            .expect("the store opens")
            .expect("the store exists");
        assert_eq!(
            store
                .events(session)
                .expect("the session was just written to the store")
                .len(),
            2
        );
        assert_eq!(
            store
                .sessions()
                .expect("the store was just opened and can list its sessions")
                .len(),
            1
        );
    }

    /// A session killed while a command ran, taken up again two days on and
    /// then read back once more: the command and the turn it ran in end where
    /// the record stops, as they did on screen when it was taken up, not at
    /// the moment it was opened.
    #[test]
    fn what_taking_a_record_up_makes_is_kept_where_the_record_stops() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let root = dir.path().to_path_buf();
        let record_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_789_000_000);
        let at = |secs: u64| record_at + Duration::from_secs(secs);
        let record = [
            (said("slow"), at(1)),
            (
                Event::AssistantDelta {
                    text: "working".to_owned(),
                },
                at(3),
            ),
            (
                Event::ToolCallStart {
                    id: "op1".into(),
                    name: niobe_core::event::OPERATOR_SHELL.to_owned(),
                    input: "sleep 100".to_owned(),
                    summary: None,
                    agent: None,
                    touches: Vec::new(),
                },
                at(5),
            ),
        ];
        let store = repo::open_or_create_store(&root).expect("the store opens");
        let mut recorder = Recorder::new(store);
        recorder
            .record_all_at(record.iter().map(|(event, at)| (event, *at)))
            .expect("the record is kept");
        let session = recorder.session().expect("the record opened a session");
        drop(recorder);

        let clock = Clock::system();
        let fold = |stored: &[niobe_store::StoredEvent]| {
            let mut app = App::new(Repo::default());
            app.extend_at(stored.iter().map(|s| (&s.event, clock.at(s.at))));
            app.resumed();
            app.leave();
            app
        };
        let store = repo::open_existing_store(&root)
            .expect("the store opens")
            .expect("the store exists");
        let recorder = Recorder::resume(store, session).expect("the session is free");
        let mut taken_up = fold(&recorder.events().expect("the session reads"));
        let mut journal = StoreJournal::open(recorder);
        journal.keep_taking_up(&mut taken_up);
        assert_eq!(journal.finish().unsaved, 0);

        let stored = repo::open_existing_store(&root)
            .expect("the store opens")
            .expect("the store exists")
            .events(session)
            .expect("the session reads");
        let kept: Vec<SystemTime> = stored[record.len()..].iter().map(|s| s.at).collect();
        assert_eq!(
            kept,
            [at(5), at(5)],
            "the command's end and the session left"
        );
        let again = fold(&stored);
        assert_eq!(again.worked(), Some(Duration::from_secs(4)));
        assert_eq!(timeline(&again), timeline(&taken_up));
    }
}
