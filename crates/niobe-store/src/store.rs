// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The SQLite database sessions are recorded into and resumed from.
//!
//! One row per event, keyed by the session and a per-session sequence number,
//! carrying the wall clock at which it was stored and the event as the JSON it
//! serializes to. [`Event`] deliberately has no timestamp and no sequence
//! number of its own: this row is where both live.
//!
//! The event is stored as JSON text rather than spread over columns so that a
//! new event variant needs no migration, and so that a row read with the
//! `sqlite3` shell is legible without this crate.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use niobe_core::event::{Event, UsageWindows};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

/// The schema this build creates and reads. Stored in SQLite's `user_version`
/// so that a store written by a newer build is refused instead of misread.
pub const SCHEMA_VERSION: i64 = 1;

/// How long a write waits for another `niobe` in the same repository to finish
/// its own before failing.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The whole schema at [`SCHEMA_VERSION`], less [`REPLACE_GUARDS`].
///
/// The triggers are the append-only rule. They make an `UPDATE` or `DELETE`
/// fail in the database itself, so the rule holds for the `sqlite3` shell and
/// for any future code path, not only for the methods this crate happens to
/// expose.
const SCHEMA: &str = "
CREATE TABLE sessions (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    started_at INTEGER NOT NULL
);

CREATE TABLE events (
    session_id INTEGER NOT NULL REFERENCES sessions (id),
    seq        INTEGER NOT NULL,
    at         INTEGER NOT NULL,
    event      TEXT    NOT NULL,
    PRIMARY KEY (session_id, seq)
) WITHOUT ROWID;

CREATE TRIGGER events_are_append_only_on_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;

CREATE TRIGGER events_are_append_only_on_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;

CREATE TRIGGER sessions_are_append_only_on_update BEFORE UPDATE ON sessions
BEGIN SELECT RAISE(ABORT, 'sessions are append-only'); END;

CREATE TRIGGER sessions_are_append_only_on_delete BEFORE DELETE ON sessions
BEGIN SELECT RAISE(ABORT, 'sessions are append-only'); END;
";

/// The rest of the append-only rule: a row inserted over one already there.
///
/// `REPLACE` and `INSERT OR REPLACE` delete the row in the way and insert the
/// new one, and SQLite fires no delete trigger for that unless recursive
/// triggers are on, so without these a stored event could be rewritten in
/// place from the `sqlite3` shell. Created where missing on every open that
/// can write, rather than by a new schema version, so that a store an
/// earlier build made gains them and an earlier build can still read it.
const REPLACE_GUARDS: &str = "
CREATE TRIGGER IF NOT EXISTS events_are_append_only_on_replace BEFORE INSERT ON events
WHEN EXISTS (SELECT 1 FROM events WHERE session_id = NEW.session_id AND seq = NEW.seq)
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;

CREATE TRIGGER IF NOT EXISTS sessions_are_append_only_on_replace BEFORE INSERT ON sessions
WHEN NEW.id IS NOT NULL AND EXISTS (SELECT 1 FROM sessions WHERE id = NEW.id)
BEGIN SELECT RAISE(ABORT, 'sessions are append-only'); END;
";

/// The usage windows recorded under the profile `?1`, newest first.
///
/// Each condition is written as [`KIND_INDEXES`] writes it, word for word,
/// because SQLite reads a row from a partial index only for a query whose
/// condition is the index's own; the `+` before `session_id` keeps it from
/// walking every event of the profile's sessions by the primary key instead.
const LAST_USAGE_WINDOWS: &str = "
SELECT windows.at, windows.event
  FROM events AS windows
 WHERE CASE WHEN json_valid(windows.event) THEN json_extract(windows.event, '$.type') END = 'usage_windows'
   AND (SELECT CASE WHEN json_valid(meta.event) THEN json_extract(meta.event, '$.profile') END
          FROM events AS meta
         WHERE meta.session_id = windows.session_id
           AND meta.seq < windows.seq
           AND CASE WHEN json_valid(meta.event) THEN json_extract(meta.event, '$.type') END = 'session_meta'
         ORDER BY meta.seq DESC
         LIMIT 1) = ?1
 ORDER BY windows.at DESC, windows.session_id DESC, windows.seq DESC";

/// The events found by their kind rather than by reading every row: the
/// usage windows, by when they were recorded — what [`LAST_USAGE_WINDOWS`]
/// reads through before the shell draws its first frame — the session
/// headers that name each session's profile, by session, and the prompts
/// said to have reached no backend after all, by session, which
/// [`SESSIONS`] looks for once for each session it names by a prompt.
///
/// The second is not the one that query's subquery plans on: that is a search
/// of the session's own rows by the primary key, `session_id` and `seq`, which
/// is as narrow. It is for a lookup of the headers alone.
///
/// Partial, so each holds only the few rows of its kind, not one entry per
/// streamed fragment of a reply. Created where missing on every open that
/// can write, as [`REPLACE_GUARDS`] are, so a store an earlier build made
/// gains them and an earlier build still reads it; a store opened only to
/// read, from an earlier build, is read without them, row by row.
const KIND_INDEXES: &str = "
CREATE INDEX IF NOT EXISTS events_usage_windows ON events (at)
WHERE CASE WHEN json_valid(event) THEN json_extract(event, '$.type') END = 'usage_windows';

CREATE INDEX IF NOT EXISTS events_session_meta ON events (session_id)
WHERE CASE WHEN json_valid(event) THEN json_extract(event, '$.type') END = 'session_meta';

CREATE INDEX IF NOT EXISTS events_prompt_undelivered
ON events (session_id,
           (CASE WHEN json_valid(event) THEN json_extract(event, '$.type') END),
           json_extract(CASE WHEN json_valid(event) THEN event END, '$.text'))
WHERE CASE WHEN json_valid(event) THEN json_extract(event, '$.type') END = 'prompt_undelivered';
";

/// Every session, the one used last first, with its first prompt and its
/// title: see [`Store::sessions`].
///
/// A prompt is passed over as the first where a `prompt_undelivered` of its
/// words pairs with it as the fold pairs them: the newest message of those
/// words in its turn not already paired, so with this one where, from it
/// to the `prompt_undelivered`, as many of them were said undelivered as
/// were sent, and nothing between ended the turn — an end, the process
/// leaving, a fatal error or a clear. The `prompt_undelivered` rows are
/// found through their partial index, its condition and its keys'
/// expressions written word for word, so a session that holds none of a
/// prompt's words costs one probe of it; the rest is read only for a
/// session that does. The index holds the kind as well as the session and
/// the words, though the condition fixes it, so that it answers the search
/// without reading a row: SQLite weighs a partial index that does not cover
/// a search as no narrower than the primary key, and keyed by the session
/// alone it lost to the key, which reads every later event of the session. Every `json_extract` is of
/// a row `json_valid` passed, since SQLite may evaluate the terms of an
/// `AND` in either order and one torn row would otherwise fail the whole
/// statement.
const SESSIONS: &str = "
SELECT s.id, s.started_at, COUNT(e.seq),
       MAX(CASE WHEN (CASE WHEN json_valid(e.event)
                           THEN json_extract(e.event, '$.type')
                      END) IN ('user_message', 'commands_handed',
                               'operator_edit', 'assistant_message',
                               'tool_call_end')
                     AND typeof(e.at) = 'integer'
                THEN e.at
           END) AS used_at,
       (SELECT json_extract(f.event, '$.text')
          FROM events f
         WHERE f.session_id = s.id
           AND CASE WHEN json_valid(f.event)
                    THEN json_extract(f.event, '$.type') = 'user_message'
                         AND json_type(f.event, '$.text') = 'text'
                         AND substr(ltrim(json_extract(f.event, '$.text'),
                                          ' ' || char(9, 10, 13)),
                                    1, 1) NOT IN ('', '/')
               END
           AND NOT EXISTS (
               SELECT 1
                 FROM events u
                WHERE CASE WHEN json_valid(u.event) THEN json_extract(u.event, '$.type') END = 'prompt_undelivered'
                  AND u.session_id = f.session_id
                  AND json_extract(CASE WHEN json_valid(u.event) THEN u.event END, '$.text')
                      = json_extract(CASE WHEN json_valid(f.event) THEN f.event END, '$.text')
                  AND u.seq > f.seq
                  AND NOT EXISTS (
                      SELECT 1
                        FROM events b
                       WHERE b.session_id = f.session_id
                         AND b.seq > f.seq
                         AND b.seq < u.seq
                         AND CASE WHEN json_valid(b.event)
                                  THEN json_extract(b.event, '$.type')
                                           IN ('turn_ended', 'session_left', 'cleared')
                                       OR (json_extract(b.event, '$.type') = 'error'
                                           AND json_extract(b.event, '$.fatal') = 1)
                             END)
                  AND (SELECT COUNT(*)
                         FROM events d
                        WHERE CASE WHEN json_valid(d.event) THEN json_extract(d.event, '$.type') END = 'prompt_undelivered'
                          AND d.session_id = f.session_id
                          AND json_extract(CASE WHEN json_valid(d.event) THEN d.event END, '$.text')
                              = json_extract(CASE WHEN json_valid(f.event) THEN f.event END, '$.text')
                          AND d.seq > f.seq
                          AND d.seq <= u.seq)
                      >= (SELECT COUNT(*)
                            FROM events m
                           WHERE m.session_id = f.session_id
                             AND m.seq >= f.seq
                             AND m.seq < u.seq
                             AND CASE WHEN json_valid(m.event) AND json_valid(f.event)
                                      THEN json_extract(m.event, '$.type') = 'user_message'
                                           AND json_extract(m.event, '$.text') = json_extract(f.event, '$.text')
                                 END))
         ORDER BY f.seq
         LIMIT 1),
       (SELECT json_extract(t.event, '$.title')
          FROM events t
         WHERE t.session_id = s.id
           AND CASE WHEN json_valid(t.event)
                    THEN json_extract(t.event, '$.type') = 'titled'
                         AND json_type(t.event, '$.title') = 'text'
               END
         ORDER BY t.seq DESC
         LIMIT 1)
  FROM sessions s
  LEFT JOIN events e ON e.session_id = s.id
 GROUP BY s.id
 ORDER BY COALESCE(used_at, s.started_at) DESC, s.id DESC";

/// Identifies a session within one store.
///
/// Allocated by the database and never reused, so the number an operator reads
/// off `niobe sessions` names the same session for the life of the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(i64);

impl std::fmt::Display for SessionId {
    /// Formats as the bare number, honouring width and alignment so the id
    /// lines up in a table.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}

impl SessionId {
    /// The number the database allocated, as `niobe cost --json` writes it.
    pub fn get(self) -> i64 {
        self.0
    }
}

impl std::str::FromStr for SessionId {
    type Err = std::num::ParseIntError;

    /// Parses the number `niobe sessions` prints. A number that names no
    /// session parses fine and is reported when it is looked up.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.trim().parse().map(Self)
    }
}

/// An event as it was stored.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    /// Position in the session, from 1, without gaps.
    pub seq: u64,
    /// The wall clock the event is dated by: when it was stored, or when
    /// the writer said it happened.
    pub at: SystemTime,
    /// What happened.
    pub event: Event,
}

/// One line of the session list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    /// The session.
    pub id: SessionId,
    /// When the session was created.
    pub started_at: SystemTime,
    /// When it was last used: its newest prompt, reply, finished call or
    /// edit of the operator's, by the time each is dated; `None` for a
    /// session nothing was done in.
    ///
    /// Not its newest event: opening a session records what the backend and
    /// the shell say as they attach, and a session opened and left was not
    /// used.
    pub used_at: Option<SystemTime>,
    /// How many events it holds.
    pub events: u64,
    /// The text of its first user message, if it has one.
    pub first_prompt: Option<String>,
    /// The last title its backend gave it, if one did.
    pub title: Option<String>,
}

/// When a session was created and the earliest and latest times its events
/// are dated by: what says which sessions could have been running at a
/// moment without reading their events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionSpan {
    /// The session.
    pub id: SessionId,
    /// When the session was created.
    pub started_at: SystemTime,
    /// The earliest time one of its events is dated by.
    pub first_at: SystemTime,
    /// The latest time one of its events is dated by.
    pub last_at: SystemTime,
}

/// A prompt as it was stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPrompt {
    /// The session it was sent in.
    pub session: SessionId,
    /// The wall clock when it was stored.
    pub at: SystemTime,
    /// What was sent.
    pub text: String,
}

/// Why the store could not do what was asked.
#[derive(Debug)]
pub enum StoreError {
    /// SQLite failed: the file is unreadable, locked past the busy timeout, or
    /// not a database.
    Sqlite(rusqlite::Error),
    /// An event could not be serialized.
    Encode(serde_json::Error),
    /// A stored row is not an event this build understands.
    Decode {
        /// The session the row belongs to.
        session: SessionId,
        /// The row's sequence number.
        seq: u64,
        /// What the parser said.
        source: serde_json::Error,
    },
    /// The file carries a schema version this build does not read.
    UnsupportedSchema {
        /// The version in the file.
        found: i64,
        /// The version this build reads.
        supported: i64,
    },
    /// No session has this id.
    NoSuchSession(SessionId),
    /// Another niobe is recording this session: two recording it at once
    /// would interleave two conversations in one record.
    SessionOpen(SessionId),
    /// The file that marks a session as being recorded could not be opened.
    Hold(std::io::Error),
    /// The store's write-ahead log, at this path, holds events not yet merged
    /// into the store, and SQLite can read the store here only without it.
    LogUnread(std::path::PathBuf),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sqlite(e) => write!(f, "session store: {e}"),
            Self::Encode(e) => write!(f, "an event could not be serialized: {e}"),
            Self::Decode {
                session,
                seq,
                source,
            } => write!(
                f,
                "session {session}, event {seq} cannot be read by this niobe: {source}"
            ),
            Self::UnsupportedSchema { found, supported } => write!(
                f,
                "the session store is at schema version {found} and this niobe reads \
                 version {supported}; it was written by a different niobe"
            ),
            Self::NoSuchSession(id) => write!(f, "no session {id} in this store"),
            Self::SessionOpen(id) => write!(
                f,
                "session {id} is open in another niobe; `niobe --resume {id} | cat` prints \
                 it without taking it over"
            ),
            Self::Hold(e) => write!(f, "cannot mark the session as open: {e}"),
            Self::LogUnread(log) => write!(
                f,
                "{} holds the last events recorded, not yet merged into the session \
                 store, and they can be read only where its directory can be written",
                log.display()
            ),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(e) => Some(e),
            Self::Encode(e) | Self::Decode { source: e, .. } => Some(e),
            Self::Hold(e) => Some(e),
            Self::UnsupportedSchema { .. }
            | Self::NoSuchSession(_)
            | Self::SessionOpen(_)
            | Self::LogUnread(_) => None,
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

/// What stands in a session's events for a row that could not be read.
fn unreadable(error: &StoreError) -> Event {
    Event::Error {
        message: format!("{error}; it is left out of what this session shows"),
        fatal: false,
    }
}

/// An open session store.
#[derive(Debug)]
pub struct Store {
    conn: Connection,
    /// The file the store was opened at, made absolute; `None` in memory.
    /// What the store is named by where SQLite cannot name it: see
    /// [`Store::path`].
    #[cfg_attr(
        not(unix),
        expect(
            dead_code,
            reason = "only the Unix session hold reads the store's file"
        )
    )]
    file: Option<std::path::PathBuf>,
}

impl Store {
    /// Opens the store at `path`, creating the file and the schema if neither
    /// exists. The parent directory must exist.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        Ok(Self::prepare(Connection::open(path)?)?.kept_at(path))
    }

    /// The same store, known to be kept in the file at `path`.
    fn kept_at(self, path: &Path) -> Self {
        let file = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        Self {
            file: Some(file),
            ..self
        }
    }

    /// The file the store is kept in, or `None` for one kept in memory.
    ///
    /// As SQLite names it where it can, which is the name a session's hold is
    /// made beside, and otherwise as it was opened: SQLite hands its name
    /// over only as UTF-8, and a path on Linux need not be. Such a store is
    /// still a file, and a session in it is held as in any other; read as
    /// one in memory, it held none, and two shells took up one session.
    #[cfg(unix)]
    pub(crate) fn path(&self) -> Option<std::path::PathBuf> {
        match self.conn.path() {
            Some("") => None,
            Some(named) => Some(std::path::PathBuf::from(named)),
            None => self.file.clone(),
        }
    }

    /// Opens the store at `path` to read it, as [`Store::open`] does where the
    /// file can be written, and as it is where it cannot.
    ///
    /// A store on a read-only mount, or whose file and directory were made
    /// read-only, is still one the operator can list. [`Store::open`] refuses
    /// it: putting the file in WAL mode is a write. Where that is the refusal,
    /// the file is opened read-only, and where SQLite cannot read a WAL file
    /// that way either — a clean close leaves no `-shm` beside it, and one
    /// cannot be made in a directory that is not writable — it is read as
    /// immutable: the file alone, with no locking, which is right because
    /// nothing can be writing to it. A store opened this way refuses writes.
    /// Read that way, SQLite passes over the write-ahead log, so a store
    /// with a `-wal` that holds anything — what a killed niobe last recorded,
    /// not yet merged into the file — is refused with
    /// [`StoreError::LogUnread`] rather than read short of it.
    ///
    /// A file that is there is looked at before anything is written to it:
    /// one holding the schema this build reads is opened to read, and a file
    /// that is some other program's, with tables and no `user_version`, is
    /// refused as it is rather than given niobe's tables, triggers and WAL
    /// mode. Only a file this build is to make or bring up to date is opened
    /// to write.
    pub fn open_to_read(path: &Path) -> Result<Self, StoreError> {
        Self::opened_to_read(path).map(|store| store.kept_at(path))
    }

    fn opened_to_read(path: &Path) -> Result<Self, StoreError> {
        if path.is_file() {
            let looking = OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI;
            if let Ok(conn) = Connection::open_with_flags(path, looking) {
                let found: Result<i64, _> =
                    conn.pragma_query_value(None, "user_version", |row| row.get(0));
                match found {
                    Ok(found) if found == SCHEMA_VERSION => {
                        if let Ok(store) = Self::readable(conn) {
                            return Ok(store);
                        }
                    }
                    Ok(0) => {
                        let tables: Result<i64, _> =
                            conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
                                row.get(0)
                            });
                        if tables.is_ok_and(|tables| tables > 0) {
                            return Err(StoreError::UnsupportedSchema {
                                found: 0,
                                supported: SCHEMA_VERSION,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        match Self::open(path) {
            Err(StoreError::Sqlite(error)) if refused_a_write(&error) => {}
            opened => return opened,
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI;
        match Self::readable(Connection::open_with_flags(path, flags)?) {
            Err(StoreError::Sqlite(error)) if refused_a_write(&error) => {}
            opened => return opened,
        }
        if let Some(log) = unmerged_log(path) {
            return Err(StoreError::LogUnread(log));
        }
        Self::readable(Connection::open_with_flags(immutable_uri(path), flags)?)
    }

    /// A read-only connection, once it has shown it can read the store and
    /// that the store is one this build reads.
    fn readable(conn: Connection) -> Result<Self, StoreError> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let found: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if found != SCHEMA_VERSION {
            return Err(StoreError::UnsupportedSchema {
                found,
                supported: SCHEMA_VERSION,
            });
        }
        Ok(Self { conn, file: None })
    }

    /// A store that lives only as long as the value, for tests and for a
    /// session that is not to be kept.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::prepare(Connection::open_in_memory()?)
    }

    fn prepare(mut conn: Connection) -> Result<Self, StoreError> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        // WAL lets `niobe sessions` read while a shell in the same repository
        // writes. `synchronous = NORMAL` syncs at checkpoints rather than on
        // every commit: a crash of the process loses nothing, and a power cut
        // can lose the last few events but never corrupts the file. Every
        // streamed delta is its own commit, so `FULL` would pay a sync for each
        // fragment of every reply.
        use_wal(&conn)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        migrate(&mut conn)?;
        Ok(Self { conn, file: None })
    }

    /// Opens a transaction holding the store's write lock, which what is
    /// written through this store until it commits joins, and which a drop
    /// before then rolls back. Immediate, so that a store another process
    /// holds is waited out, and refused, before anything is written.
    pub(crate) fn transaction(&self) -> Result<rusqlite::Transaction<'_>, StoreError> {
        Ok(rusqlite::Transaction::new_unchecked(
            &self.conn,
            TransactionBehavior::Immediate,
        )?)
    }

    /// Starts a new, empty session.
    pub fn create_session(&self) -> Result<SessionId, StoreError> {
        self.conn.execute(
            "INSERT INTO sessions (started_at) VALUES (?1)",
            params![unix_millis(SystemTime::now())],
        )?;
        Ok(SessionId(self.conn.last_insert_rowid()))
    }

    /// Whether a recorder — in this process or another — holds `session` now,
    /// so that [`Recorder::resume`](crate::Recorder::resume) would refuse it.
    ///
    /// Looked at without taking the hold: a session nobody holds is left as
    /// it was found, with no file made for it. What it says can be out of date
    /// by the time it is acted on, so a resume is refused all the same where
    /// the session was taken meanwhile.
    pub fn is_held(&self, session: SessionId) -> Result<bool, StoreError> {
        crate::recorder::is_held(self, session)
    }

    /// Whether a session with this id exists.
    pub fn has_session(&self, session: SessionId) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM sessions WHERE id = ?1",
                params![session.0],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Appends one event to a session, dated now, and returns its sequence
    /// number.
    ///
    /// The sequence number is computed and inserted in one statement, and the
    /// `(session, seq)` key is unique, so two writers to the same session get an
    /// error rather than two events at the same position.
    pub fn append(&self, session: SessionId, event: &Event) -> Result<u64, StoreError> {
        self.append_at(session, event, SystemTime::now())
    }

    /// Appends one event to a session, dated `at`, and returns its sequence
    /// number: for an event written some time after it happened, as one queued
    /// behind a lock another process held is, which dated by its write would
    /// stretch the call it belongs to by however long the lock was held.
    pub fn append_at(
        &self,
        session: SessionId,
        event: &Event,
        at: SystemTime,
    ) -> Result<u64, StoreError> {
        let json = serde_json::to_string(event).map_err(StoreError::Encode)?;
        let inserted = self.insert_event(session, unix_millis(at), &json);

        match inserted {
            Ok(seq) => Ok(seq.unsigned_abs()),
            // A foreign-key failure is the common way in here, but whatever the
            // failure, an absent session is the more useful thing to report.
            Err(e) => match self.has_session(session) {
                Ok(false) => Err(StoreError::NoSuchSession(session)),
                _ => Err(e.into()),
            },
        }
    }

    /// Inserts one event row and returns the sequence number it was given,
    /// once the write has committed.
    ///
    /// The statement is stepped to its end rather than read for its one row
    /// and dropped: outside a transaction SQLite commits only as the
    /// statement finishes, and that is when it writes the row to the
    /// write-ahead log, so a disk that fills then refuses the event after
    /// its number was handed back. A statement dropped early is reset, and
    /// rusqlite passes over what the reset says, which is that refusal.
    fn insert_event(&self, session: SessionId, at: i64, json: &str) -> rusqlite::Result<i64> {
        let mut statement = self.conn.prepare(
            "INSERT INTO events (session_id, seq, at, event)
             SELECT ?1, COALESCE(MAX(seq), 0) + 1, ?2, ?3 FROM events WHERE session_id = ?1
             RETURNING seq",
        )?;
        let mut rows = statement.query(params![session.0, at, json])?;
        let seq = match rows.next()? {
            Some(row) => row.get::<_, i64>(0)?,
            None => return Err(rusqlite::Error::QueryReturnedNoRows),
        };
        match rows.next()? {
            None => Ok(seq),
            Some(_) => Err(rusqlite::Error::QueryReturnedMoreThanOneRow),
        }
    }

    /// Every event of a session, in the order it was appended. A row this
    /// build cannot read is a non-fatal [`Event::Error`] in its place.
    pub fn events(&self, session: SessionId) -> Result<Vec<StoredEvent>, StoreError> {
        if !self.has_session(session)? {
            return Err(StoreError::NoSuchSession(session));
        }

        let mut statement = self
            .conn
            .prepare("SELECT seq, at, event FROM events WHERE session_id = ?1 ORDER BY seq")?;
        let rows = statement.query_map(params![session.0], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                stored_millis(row.get_ref(1)?),
                stored_bytes(row.get_ref(2)?),
            ))
        })?;

        // A row whose time is not a whole number is dated by the row before
        // it, so one torn cell neither keeps the session from opening nor
        // moves its event to another day.
        let mut last_at = 0;
        rows.map(|row| {
            let (seq, at, json) = row?;
            let at = at.unwrap_or(last_at);
            last_at = at;
            let seq = seq.unsigned_abs();
            // One row this build cannot read — written by a newer niobe,
            // torn, or not text at all — stands as a warning in its place
            // rather than keeping the rest of the session from being opened.
            let event = serde_json::from_slice(&json).unwrap_or_else(|source| {
                unreadable(&StoreError::Decode {
                    session,
                    seq,
                    source,
                })
            });
            Ok(StoredEvent {
                seq,
                at: from_unix_millis(at),
                event,
            })
        })
        .collect()
    }

    /// Every session in the store, the one used last first: by its newest
    /// prompt, reply, finished call or edit of the operator's, or where it
    /// has none, by when it was created. A session carried on today is the
    /// one most likely to be carried on again, whichever was created first,
    /// and the history dialog lists them in this order too.
    ///
    /// Not by its newest event of any kind: opening a session records what
    /// the backend says of itself as it starts and what the shell says as it
    /// attaches and leaves, so a session opened to look at and left would
    /// otherwise go to the top as used just now, above the one worked in. A
    /// reply's streamed fragments and a call's start are passed over too,
    /// since the message and the call's end that follow them say as much;
    /// a turn cut off mid-reply is dated by what it finished before.
    ///
    /// A slash command is passed over when looking for the first prompt, as
    /// is a prompt of nothing but blanks: the command is an instruction to
    /// the CLI, such as `/clear`, and not what the session was asked to do,
    /// whether or not blanks were typed before it. The shell names the session
    /// open in it by the same rule (`niobe_tui::history::SessionRow::first`). A prompt that reached no backend is not one
    /// of the session's prompts at all: it is stored as
    /// [`Event::PromptNotSent`], which neither listing reads. One kept as
    /// sent and then said to have reached none after all
    /// ([`Event::PromptUndelivered`]) names the session no more than the
    /// fold of its events captions it by that prompt, paired with it as the
    /// fold pairs it ([`SESSIONS`]); the operator still typed it there, so
    /// it still dates when the session was used and is still among the
    /// prompts recalled.
    ///
    /// A row that is not JSON is passed over when looking for the first
    /// prompt, because `json_extract` fails the whole statement on one: a torn
    /// row in one session would otherwise hide every session from the list.
    /// The `CASE` is what guarantees `json_extract` never sees it; SQLite may
    /// evaluate the terms of an `AND` in either order. A prompt or a title
    /// that is not text is passed over the same way, and text that is not
    /// UTF-8 reads with U+FFFD in place of what is not, for the same reason.
    pub fn sessions(&self) -> Result<Vec<SessionSummary>, StoreError> {
        let mut statement = self.conn.prepare(SESSIONS)?;

        let rows = statement.query_map([], |row| {
            Ok(SessionSummary {
                id: SessionId(row.get(0)?),
                started_at: stored_millis(row.get_ref(1)?).map_or(UNIX_EPOCH, from_unix_millis),
                events: row.get::<_, i64>(2)?.unsigned_abs(),
                used_at: stored_millis(row.get_ref(3)?).map(from_unix_millis),
                first_prompt: stored_text(row.get_ref(4)?),
                title: stored_text(row.get_ref(5)?),
            })
        })?;

        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Every session that holds an event, oldest first, with the earliest and
    /// latest times its events are dated by.
    ///
    /// Dated by every event, not by the first and the last appended: an
    /// event is dated by when it happened, which need not follow the order
    /// it was stored in. A row whose time is not a number is passed over, as
    /// [`Store::sessions`] passes over a row that is not JSON, rather than
    /// failing every session's span; reading that session's events still
    /// reports it.
    pub fn spans(&self) -> Result<Vec<SessionSpan>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT s.id, s.started_at, MIN(e.at), MAX(e.at)
               FROM sessions s
               JOIN events e ON e.session_id = s.id
              WHERE typeof(e.at) = 'integer'
              GROUP BY s.id
              ORDER BY s.id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(SessionSpan {
                id: SessionId(row.get(0)?),
                started_at: from_unix_millis(row.get(1)?),
                first_at: from_unix_millis(row.get(2)?),
                last_at: from_unix_millis(row.get(3)?),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Every prompt of every session, newest first: what Up recalls and the
    /// history dialog lists.
    ///
    /// Read in one statement rather than session by session, which would
    /// decode every event of every session to find a few lines of text. A row
    /// that is not JSON, or whose prompt is not text, is passed over, as
    /// [`Store::sessions`] passes it over.
    pub fn prompts(&self) -> Result<Vec<StoredPrompt>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT session_id, at, json_extract(event, '$.text')
               FROM events
              WHERE CASE WHEN json_valid(event)
                         THEN json_extract(event, '$.type') = 'user_message'
                              AND json_type(event, '$.text') = 'text'
                    END
                AND typeof(at) = 'integer'
              ORDER BY at DESC, session_id DESC, seq DESC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(StoredPrompt {
                session: SessionId(row.get(0)?),
                at: from_unix_millis(row.get(1)?),
                text: stored_text(row.get_ref(2)?).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The newest usage windows any session run under `profile` recorded, and
    /// when they were recorded: what a new session shows of the plan before
    /// its own backend has reported anything.
    ///
    /// A plan's windows are the account's, not a session's, so the last level
    /// one session saw is the best figure the next one has until its backend
    /// reports; the caller dates it, because it is not a measurement of now.
    /// The profile is what names the account, and a report belongs to the
    /// profile in force when it was recorded — the one its session's newest
    /// `session_meta` before it named — since a session resumed under another
    /// profile runs on another account from then on. A report that names no
    /// window says nothing of the levels and is passed over, as is a row that
    /// is not JSON or not an event this build reads.
    pub fn last_usage_windows(
        &self,
        profile: &str,
    ) -> Result<Option<(SystemTime, UsageWindows)>, StoreError> {
        let mut statement = self.conn.prepare(LAST_USAGE_WINDOWS)?;
        let mut rows = statement.query(params![profile])?;
        while let Some(row) = rows.next()? {
            let Some(at) = stored_millis(row.get_ref(0)?).map(from_unix_millis) else {
                continue;
            };
            let json = stored_bytes(row.get_ref(1)?);
            if let Ok(Event::UsageWindows(windows)) = serde_json::from_slice(&json)
                && !windows.is_empty()
            {
                return Ok(Some((at, windows)));
            }
        }
        Ok(None)
    }

    /// Every conversation a session carried on, by the id its backend calls
    /// it: a session the backend restarted under a new id names each.
    ///
    /// The `claude` CLI keeps a transcript of every conversation Niobe drives,
    /// and this is what tells those from the ones it ran on its own.
    pub fn conversations(&self) -> Result<Vec<(SessionId, String)>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT DISTINCT session_id, json_extract(event, '$.backend_session')
               FROM events
              WHERE CASE WHEN json_valid(event)
                         THEN json_extract(event, '$.type') = 'session_meta'
                              AND json_type(event, '$.backend_session') = 'text'
                    END",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((SessionId(row.get(0)?), stored_text(row.get_ref(1)?)))
        })?;
        let mut carried = Vec::new();
        for row in rows {
            if let (session, Some(id)) = row? {
                carried.push((session, id));
            }
        }
        Ok(carried)
    }
}

/// The bytes of a stored event, whatever SQLite stored them as: text that is
/// not UTF-8 and a blob are handed to the parser as they are, which refuses
/// what is not an event, and a number or a null as nothing, which it refuses
/// too.
fn stored_bytes(cell: ValueRef<'_>) -> Vec<u8> {
    match cell {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes.to_vec(),
        ValueRef::Null | ValueRef::Integer(_) | ValueRef::Real(_) => Vec::new(),
    }
}

/// A piece of text taken out of a stored event, with any byte that is not
/// UTF-8 drawn as U+FFFD; `None` where the event held no text there.
///
/// Read this way rather than as a `String`, which fails the whole statement
/// on one damaged row and so hides every session along with it.
fn stored_text(cell: ValueRef<'_>) -> Option<String> {
    match cell {
        ValueRef::Text(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Null | ValueRef::Integer(_) | ValueRef::Real(_) | ValueRef::Blob(_) => None,
    }
}

/// Whether SQLite refused because something had to be written — a read-only
/// file, or a directory it could not make its `-shm` file in.
fn refused_a_write(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if matches!(failure.code, rusqlite::ErrorCode::ReadOnly | rusqlite::ErrorCode::CannotOpen)
    )
}

/// The write-ahead log beside the store at `path`, where it holds anything.
///
/// A store closed cleanly has none: the last connection merges the log into
/// the file and removes it. One that is there and not empty is what a niobe
/// killed while recording left, and it holds events the file does not.
fn unmerged_log(path: &Path) -> Option<std::path::PathBuf> {
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    let log = std::path::PathBuf::from(log);
    let size = std::fs::metadata(&log).ok()?.len();
    (size > 0).then_some(log)
}

/// The `file:` URI that opens `path` as immutable, with every byte a URI
/// gives a meaning to written as `%XX`.
fn immutable_uri(path: &Path) -> String {
    let mut uri = String::from("file:");
    for byte in path.as_os_str().as_encoded_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                uri.push(char::from(*byte));
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri.push_str("?immutable=1");
    uri
}

/// Creates the schema in a new file and checks the version of an existing one.
///
/// The version is read inside an immediate transaction, so two processes
/// opening the same new file cannot both decide to create the tables.
/// Puts the file in WAL mode, which it keeps from then on.
///
/// Two shells creating the store at once both convert it, and SQLite answers
/// the loser of that race busy at once rather than through the busy timeout,
/// because waiting there could deadlock; so the conversion is tried again,
/// under the same timeout, until the other shell's has finished.
fn use_wal(conn: &Connection) -> Result<(), StoreError> {
    let started = Instant::now();
    loop {
        match conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(())) {
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::DatabaseBusy
                    && started.elapsed() < BUSY_TIMEOUT =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            done => return Ok(done?),
        }
    }
}

fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;

    match found {
        0 => {
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        SCHEMA_VERSION => {}
        _ => {
            return Err(StoreError::UnsupportedSchema {
                found,
                supported: SCHEMA_VERSION,
            });
        }
    }
    tx.execute_batch(REPLACE_GUARDS)?;
    tx.execute_batch(KIND_INDEXES)?;

    tx.commit()?;
    Ok(())
}

/// Milliseconds since the Unix epoch. A clock set before 1970 reads as the
/// epoch rather than wrapping.
fn unix_millis(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// A time cell as the store writes it, a whole number of milliseconds, or
/// `None` for anything else a torn or planted row holds there: reading it as
/// a number would fail the whole statement, and with it every session.
fn stored_millis(value: rusqlite::types::ValueRef<'_>) -> Option<i64> {
    match value {
        rusqlite::types::ValueRef::Integer(millis) => Some(millis),
        _ => None,
    }
}

fn from_unix_millis(millis: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis.unsigned_abs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_database_itself_refuses_an_event_for_a_session_it_does_not_hold() {
        let store = Store::open_in_memory().expect("an in-memory store opens");

        let refused = store.conn.execute(
            "INSERT INTO events (session_id, seq, at, event) VALUES (999, 0, 0, '{}')",
            [],
        );

        assert!(
            refused
                .as_ref()
                .is_err_and(|error| error.to_string().contains("FOREIGN KEY")),
            "{refused:?}"
        );
    }

    #[test]
    fn a_session_id_is_the_number_the_list_prints() {
        let id: SessionId = " 12 ".parse().expect("a number parses");
        assert_eq!(id.to_string(), "12");
        assert_eq!(format!("{id:>4}"), "  12");
        assert!("twelve".parse::<SessionId>().is_err());
    }

    #[test]
    fn wall_clock_millis_round_trip() {
        let at = UNIX_EPOCH + Duration::from_millis(1_789_000_000_123);
        assert_eq!(from_unix_millis(unix_millis(at)), at);
    }

    /// A full disk fails the append with an error rather than dropping the
    /// event, and once there is room again the next event is numbered after
    /// the last one kept, so the session has no hole where the disk was full.
    /// `max_page_count` stands in for the disk: it is SQLite's own way to make
    /// a write report `SQLITE_FULL`.
    #[test]
    fn a_full_disk_fails_the_append_and_the_session_goes_on_without_a_gap() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let store = Store::open(&dir.path().join("sessions.db")).expect("a store opens");
        let session = store.create_session().expect("a session is created");
        let text = |i: usize| Event::UserMessage {
            text: format!("{i} {}", "x".repeat(2_000)),
        };
        store
            .append(session, &text(0))
            .expect("a session in a temporary store takes an event");

        let pages: i64 = store
            .conn
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .expect("the page count reads");
        store
            .conn
            .pragma_update(None, "max_page_count", pages)
            .expect("the page limit is set");
        let error = (1..100)
            .find_map(|i| store.append(session, &text(i)).err())
            .expect("the capped file fills up");
        assert!(
            matches!(&error, StoreError::Sqlite(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull)),
            "{error}"
        );

        store
            .conn
            .pragma_update(None, "max_page_count", 1_000_000)
            .expect("the page limit is lifted");
        let kept = store.events(session).expect("the session loads");
        let next = store
            .append(session, &text(999))
            .expect("a session in a temporary store takes an event");
        assert_eq!(next, kept.len() as u64 + 1);
        let seqs: Vec<u64> = store
            .events(session)
            .expect("the session loads")
            .iter()
            .map(|stored| stored.seq)
            .collect();
        assert_eq!(seqs, (1..=next).collect::<Vec<_>>());
    }

    /// SQLite writes a commit's pages to the write-ahead log only as it
    /// commits, so a disk that fills then, or fails the write, refuses the
    /// event after the row was inserted and its number handed back. Taken as
    /// kept, it is gone from the session without a word, and the next event
    /// takes its number, so not even a gap tells. A commit hook that turns
    /// the commit into a rollback stands in for the disk.
    #[test]
    fn an_event_the_store_refuses_as_it_commits_is_reported_and_not_kept() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let store = Store::open(&dir.path().join("sessions.db")).expect("a store opens");
        let session = store.create_session().expect("a session is created");
        let said = |text: &str| Event::UserMessage {
            text: text.to_owned(),
        };
        store
            .append(session, &said("kept"))
            .expect("a session in a temporary store takes an event");

        store
            .conn
            .commit_hook(Some(|| true))
            .expect("a commit hook can be set");
        let refused = store.append(session, &said("lost"));
        store
            .conn
            .commit_hook(None::<fn() -> bool>)
            .expect("the commit hook can be taken away");

        let kept: Vec<Event> = store
            .events(session)
            .expect("the session loads")
            .into_iter()
            .map(|stored| stored.event)
            .collect();
        assert_eq!(kept, [said("kept")]);
        assert!(
            refused.is_err(),
            "an event the store did not keep was reported kept as {refused:?}"
        );
    }

    /// A session read in whole — an import of a transcript — that the store
    /// stops taking part way leaves nothing behind: kept, the part would be
    /// the session the conversation is carried on in from then on, its first
    /// prompts and their tokens gone from every figure it shows.
    #[test]
    fn events_recorded_together_that_the_store_stops_taking_leave_no_session_behind() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let path = dir.path().join("sessions.db");
        let store = Store::open(&path).expect("a store opens");
        let pages: i64 = store
            .conn
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .expect("the page count reads");
        store
            .conn
            .pragma_update(None, "max_page_count", pages)
            .expect("the page limit is set");
        let events: Vec<Event> = (0..100)
            .map(|i| Event::UserMessage {
                text: format!("{i} {}", "x".repeat(2_000)),
            })
            .collect();

        let mut recorder = crate::Recorder::new(store);
        let refused = recorder.record_all_at(events.iter().map(|e| (e, SystemTime::now())));

        assert!(
            matches!(&refused, Err(StoreError::Sqlite(e)) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull)),
            "{refused:?}"
        );
        assert_eq!(recorder.session(), None);
        let sessions = recorder.store().sessions().expect("the sessions list");
        assert!(sessions.is_empty(), "{sessions:?}");
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .expect("the directory lists")
            .map(|entry| entry.expect("an entry reads").file_name())
            .filter(|name| name.to_string_lossy().contains("-open-"))
            .collect();
        assert!(left.is_empty(), "a hold was left behind: {left:?}");

        recorder
            .store()
            .conn
            .pragma_update(None, "max_page_count", 1_000_000)
            .expect("the page limit is lifted");
        recorder
            .record_all_at(events.iter().map(|e| (e, SystemTime::now())))
            .expect("the events are taken once there is room");
        let session = recorder.session().expect("a session was opened");
        assert_eq!(
            recorder
                .store()
                .events(session)
                .expect("the session loads")
                .len(),
            events.len()
        );
        assert_eq!(
            recorder
                .store()
                .sessions()
                .expect("the sessions list")
                .len(),
            1
        );
    }

    /// Every step of how SQLite plans `sql` with `params`, as `EXPLAIN QUERY
    /// PLAN` words it.
    fn plan(store: &Store, sql: &str, params: impl rusqlite::Params) -> Vec<String> {
        let mut statement = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("the statement is one SQLite plans");
        let steps = statement
            .query_map(params, |row| row.get::<_, String>(3))
            .expect("the plan is read");
        steps
            .collect::<Result<_, _>>()
            .expect("every step of the plan reads")
    }

    /// The carried windows are read before the shell draws its first frame,
    /// so finding them must not read every event of every session: a store
    /// of half a million events took a third of a second that way. A step
    /// that walks the whole table is planned as a bare `SCAN events`.
    #[test]
    fn the_carried_windows_are_found_without_reading_every_event() {
        let store = Store::open_in_memory().expect("an in-memory store opens");

        let steps = plan(&store, LAST_USAGE_WINDOWS, params!["max"]);

        // The table is read under its alias, so a full scan is `SCAN windows`
        // and not `SCAN events`: what is asked is that the windows are found
        // by the partial index made for them, and that no step of the plan
        // walks a table with no index.
        assert!(
            steps
                .iter()
                .any(|step| step.starts_with("SCAN windows")
                    && step.contains("events_usage_windows")),
            "the windows are not read through their index: {steps:#?}"
        );
        assert!(
            steps
                .iter()
                .all(|step| !step.starts_with("SCAN ") || step.contains("USING")),
            "a step walks a whole table: {steps:#?}"
        );
    }

    /// Whether a session's first prompt reached no backend after all is
    /// asked of every session the history lists, so it is asked of the
    /// partial index of such prompts, one probe for a session that holds
    /// none, and never of every event the session holds.
    #[test]
    fn a_prompt_said_undelivered_is_looked_for_through_its_index() {
        let store = Store::open_in_memory().expect("an in-memory store opens");

        let steps = plan(&store, SESSIONS, []);

        for alias in ["u", "d"] {
            assert!(
                steps
                    .iter()
                    .any(|step| step.starts_with(&format!("SEARCH {alias} "))
                        && step.contains("events_prompt_undelivered")),
                "`{alias}` is not read through the index of undelivered prompts: {steps:#?}"
            );
        }
        assert!(
            steps.iter().all(|step| !step.starts_with("SCAN ")
                || step.contains("USING")
                || step == "SCAN s"),
            "a step walks a whole table: {steps:#?}"
        );
    }

    #[test]
    fn a_clock_before_the_epoch_reads_as_the_epoch() {
        let before = UNIX_EPOCH - Duration::from_secs(1);
        assert_eq!(unix_millis(before), 0);
    }
}
