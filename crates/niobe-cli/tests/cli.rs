// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The `niobe` binary, run as a process.
//!
//! Standard output is a pipe here, so `replay` and `--resume` print the fold
//! instead of opening the shell. That is what lets a test compare a session
//! read back from the store with the log it was recorded from, through the
//! same binary an operator runs.

#![allow(
    clippy::expect_used,
    reason = "test helpers: a failed expectation is the test failing"
)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use niobe_store::{Store, read_log};

const FIXTURE: &str = "../niobe-core/tests/fixtures/claude-session.jsonl";

/// What the binary exits with when a failure's reason was written to standard
/// error, whatever standard error pointed at.
const FAILED: i32 = 1;

/// What it exits with when the reason could not be written at all, which is
/// what `crates/niobe-cli/tests/pty.rs` reads on a terminal that has gone.
const FAILED_UNREPORTED: i32 = 2;

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE)
}

/// Runs the binary with no user config: the operator's own would otherwise
/// change what these tests see.
fn niobe(cwd: &Path, args: &[&str]) -> Output {
    niobe_with_user_config(cwd, &cwd.join("no-user-config-here"), args)
}

/// Runs the binary with `config_home` as the user's config directory.
fn niobe_with_user_config(cwd: &Path, config_home: &Path, args: &[&str]) -> Output {
    niobe_with(cwd, config_home, &cwd.join("no-claude-sessions-here"), args)
}

/// Runs the binary with `config_home` as the user's config directory and
/// `claude_config` as the one the `claude` CLI would keep its own sessions in.
///
/// Both are pointed at directories of the test's own, and `HOME` is cleared:
/// the operator's real sessions would otherwise be listed by every test that
/// runs `niobe sessions` on this machine.
fn niobe_with(cwd: &Path, config_home: &Path, claude_config: &Path, args: &[&str]) -> Output {
    niobe_command(cwd, config_home, claude_config, args)
        .output()
        .expect("the niobe binary runs")
}

/// The binary, set up to run as [`niobe_with`] runs it.
fn niobe_command(cwd: &Path, config_home: &Path, claude_config: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_niobe"));
    command
        .args(args)
        .current_dir(cwd)
        .env("XDG_CONFIG_HOME", config_home)
        .env("CLAUDE_CONFIG_DIR", claude_config)
        .env_remove("HOME");
    command
}

/// Runs the binary as [`niobe`] does, killing it and failing the test where
/// it has not exited within `deadline`: a binary that waits on what it was
/// given would otherwise hold the test, and the whole run, up for ever.
fn niobe_within(cwd: &Path, args: &[&str], deadline: Duration) -> Output {
    let mut child = niobe_command(
        cwd,
        &cwd.join("no-user-config-here"),
        &cwd.join("no-claude-sessions-here"),
        args,
    )
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("the niobe binary runs");
    let started = Instant::now();
    while child
        .try_wait()
        .expect("the binary can be waited on")
        .is_none()
    {
        if started.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("niobe {args:?} had not exited after {deadline:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child
        .wait_with_output()
        .expect("the binary's output is read")
}

/// Runs the binary with descriptor 2 closed, the way `niobe 2>&-` does.
///
/// A closed descriptor cannot be arranged with `Command` alone — every
/// `Stdio` it offers hands the child an open one — so the run goes through a
/// shell, which closes the descriptor after the fork and before the exec.
fn niobe_with_standard_error_closed(cwd: &Path, args: &[&str]) -> Output {
    Command::new("sh")
        .arg("-c")
        .arg("exec \"$0\" \"$@\" 2>&-")
        .arg(env!("CARGO_BIN_EXE_niobe"))
        .args(args)
        .current_dir(cwd)
        .env("XDG_CONFIG_HOME", cwd.join("no-user-config-here"))
        .output()
        .expect("the niobe binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

/// A directory that is the root of a repository, with the fixture recorded as
/// its first session.
fn repo_with_the_fixture_recorded() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::create_dir(dir.path().join(".git")).expect("a .git directory can be made");
    std::fs::create_dir(dir.path().join(".niobe")).expect("a .niobe directory can be made");

    let store = Store::open(&dir.path().join(".niobe").join("sessions.db"))
        .expect("a store opens in a temporary directory");
    let session = store.create_session().expect("a session is created");
    let text = std::fs::read_to_string(fixture_path()).expect("the fixture reads");
    for event in read_log(&text).expect("the fixture parses") {
        store
            .append_at(session, &event, recorded_on())
            .expect("an append succeeds");
    }
    dir
}

/// Noon UTC on 18 September 2026, the day the fixture was recorded.
const RECORDED_ON_MS: u64 = 1_789_732_800_000;

fn recorded_on() -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(RECORDED_ON_MS)
}

/// A copy of `log` in `dir` with every line dated `at`, in milliseconds since
/// the Unix epoch, as a log a store's session was written out to would be.
fn dated(dir: &Path, log: &str, at: u64) -> PathBuf {
    let lines: Vec<String> = log
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let open = line.strip_suffix('}').expect("every line is an object");
            format!("{open},\"at\":{at}}}")
        })
        .collect();
    let path = dir.join("dated.jsonl");
    std::fs::write(&path, lines.join("\n")).expect("the dated log is written");
    path
}

/// The summary without its first line, which names where the events came from
/// and how long they took.
fn body(summary: &str) -> Vec<&str> {
    summary.lines().skip(1).collect()
}

#[test]
fn replaying_the_fixture_prints_its_totals() {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    let text = std::fs::read_to_string(fixture_path()).expect("the fixture reads");
    let fixture = dated(dir.path(), &text, RECORDED_ON_MS);
    let output = niobe(
        dir.path(),
        &["replay", fixture.to_str().expect("a UTF-8 path")],
    );
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(out.contains("562,988"), "{out}");
    // $0.86552395 the recording reported, plus the fourteen records it did not
    // price at the rates in force for their models on the day it ran:
    // $0.0767031 of haiku-4-5 and $0.1151232 of sonnet-5, which is $1.0573503
    // in all. Marked `~`, because the part of it Niobe worked out is an
    // estimate.
    assert!(out.contains("~$1.06"), "{out}");
    assert!(
        out.contains("14 of 25 usage records no reported cost covers"),
        "{out}"
    );
    assert!(!out.contains("reasoning"), "{out}");
}

/// A log with no times could have been spent on any day, the days before the
/// table priced its models among them: what the recording reported,
/// $0.86552395, is all that is stood behind.
#[test]
fn a_log_that_says_no_days_prices_nothing_it_was_not_billed_for() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture = fixture_path();
    let output = niobe(here, &["replay", fixture.to_str().expect("a UTF-8 path")]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(out.contains("cost        ≥$0.87 — 14 of 25"), "{out}");
    // The log was written before its records said what a cost settles, and
    // the floor says so.
    assert!(out.contains("(older recording: "), "{out}");
}

/// Claude Opus 4.6 billed a prompt over 200K tokens at $10 per million input
/// tokens until 13 March 2026, and at $5 from then: 250,000 tokens are $2.50
/// on the 1st of March and $1.25 on the 20th, whenever the log is read.
#[test]
fn a_replayed_log_is_priced_at_the_rates_of_the_days_it_ran() {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    let usage = r#"{"type":"usage","input":250000,"output":0,"cache_read":0,"cache_write":0,"reasoning":0,"model":"claude-opus-4-6","cost_usd":null}"#;
    let replayed = |at: &[u64]| {
        let lines: Vec<String> = at
            .iter()
            .map(|at| {
                let open = usage.strip_suffix('}').expect("an object");
                format!("{open},\"at\":{at}}}")
            })
            .collect();
        let log = dir.path().join("log.jsonl");
        std::fs::write(&log, lines.join("\n")).expect("the log is written");
        let output = niobe(dir.path(), &["replay", log.to_str().expect("a UTF-8 path")]);
        assert!(output.status.success(), "{}", stderr(&output));
        stdout(&output)
    };
    const FIRST_OF_MARCH: u64 = 1_772_366_400_000;
    const TWENTIETH_OF_MARCH: u64 = 1_774_008_000_000;

    let before = replayed(&[FIRST_OF_MARCH]);
    assert!(before.contains("cost        ~$2.50 — 1 of 1"), "{before}");
    let after = replayed(&[TWENTIETH_OF_MARCH]);
    assert!(after.contains("cost        ~$1.25 — 1 of 1"), "{after}");
    // Spent on both sides of the change, at rates the fold cannot tell apart,
    // and nothing else in the log to stand behind.
    let across = replayed(&[FIRST_OF_MARCH, TWENTIETH_OF_MARCH]);
    assert!(across.contains("cost        unpriced — 2 of 2"), "{across}");
}

#[test]
fn a_resumed_session_shows_the_totals_the_log_it_recorded_folds_to() {
    let repo = repo_with_the_fixture_recorded();
    let text = std::fs::read_to_string(fixture_path()).expect("the fixture reads");
    let fixture = dated(repo.path(), &text, RECORDED_ON_MS);

    let resumed = niobe(repo.path(), &["--resume", "1"]);
    let replayed = niobe(
        repo.path(),
        &["replay", fixture.to_str().expect("a UTF-8 path")],
    );

    assert!(resumed.status.success(), "{}", stderr(&resumed));
    let resumed = stdout(&resumed);
    assert!(resumed.starts_with("session 1 · 603 events"), "{resumed}");
    assert_eq!(body(&resumed), body(&stdout(&replayed)));
    // The same two paths could agree on a wrong fold, so the figures are also
    // held against the ones `jq` derives from the fixture, with the program in
    // `crates/niobe-core/tests/fixtures/README.md`: 120 + 19,606 + 460,375 +
    // 82,887 tokens, 14 of 25 usage records with no cost on them, 26 calls
    // ended of which 3 failed and 1 was denied, 6 prompts and 15 replies, and
    // one file at +21 −4.
    for figure in [
        "tokens      562,988 — 120 in · 19,606 out · 460,375 cache read · 82,887 cache write",
        "14 of 25 usage records no reported cost covers",
        "tool calls  26 finished · 3 failed · 1 denied",
        "messages    6 from you · 15 from the agent",
        "files       1 changed — +21 −4",
    ] {
        assert!(resumed.contains(figure), "{figure:?} in {resumed}");
    }
}

#[test]
fn the_session_list_shows_what_the_store_holds() {
    let repo = repo_with_the_fixture_recorded();
    let output = niobe(repo.path(), &["sessions"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    let row = out.lines().nth(1).unwrap_or_default();
    assert!(row.trim_start().starts_with("1 "), "{out}");
    assert!(row.contains(" 603 "), "{out}");
    assert!(row.contains("Read catalog/fetch.py"), "{out}");
}

/// `--resume` with no session asks which one to carry on. On a terminal the
/// shell opens on the list to choose from; piped, the list is the answer.
#[test]
fn resume_given_no_session_prints_the_list_to_choose_one_from() {
    let repo = repo_with_the_fixture_recorded();
    let listed = niobe(repo.path(), &["sessions"]);
    let output = niobe(repo.path(), &["--resume"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), stdout(&listed));
}

/// A store the operator can read and not write — a checkout on a read-only
/// mount, or one whose files they made read-only — is listed as it is.
#[cfg(unix)]
#[test]
fn the_session_list_reads_a_store_that_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo_with_the_fixture_recorded();
    let dir = repo.path().join(".niobe");
    let store = dir.join("sessions.db");
    let set = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .expect("the mode can be set");
    };
    set(&store, 0o444);
    set(&dir, 0o555);
    // Where permissions bind nobody, as for root, there is nothing to prove.
    let binds = std::fs::OpenOptions::new()
        .write(true)
        .open(&store)
        .is_err();

    let output = niobe(repo.path(), &["sessions"]);
    set(&dir, 0o755);
    set(&store, 0o644);
    if !binds {
        // A check this machine cannot make, which a CI runner must be able
        // to: skipped quietly there, it would be a pass that proved nothing.
        assert!(
            std::env::var_os("CI").is_none(),
            "file permissions do not bind this user, so a read-only store cannot be tested"
        );
        return;
    }

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("Read catalog/fetch.py"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn the_session_list_is_the_same_from_a_subdirectory_of_the_repository() {
    let repo = repo_with_the_fixture_recorded();
    let nested = repo.path().join("src").join("deep");
    std::fs::create_dir_all(&nested).expect("a nested directory can be made");

    let output = niobe(&nested, &["sessions"]);
    assert!(
        stdout(&output).contains("Read catalog/fetch.py"),
        "{}",
        stdout(&output)
    );
    assert!(!nested.join(".niobe").exists());
}

#[test]
fn resuming_a_session_that_does_not_exist_says_which_and_fails() {
    let repo = repo_with_the_fixture_recorded();
    let output = niobe(repo.path(), &["--resume", "9"]);

    assert_eq!(output.status.code(), Some(FAILED));
    assert!(
        stderr(&output).contains("no session 9"),
        "{}",
        stderr(&output)
    );
}

#[cfg(unix)]
#[test]
fn an_argument_that_is_not_utf8_is_refused_in_words() {
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    let unreadable = std::ffi::OsStr::from_bytes(b"\xff");
    for args in [
        vec![unreadable],
        vec![std::ffi::OsStr::new("--resume"), unreadable],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_niobe"))
            .args(&args)
            .current_dir(dir.path())
            .env("XDG_CONFIG_HOME", dir.path().join("no-user-config-here"))
            .output()
            .expect("the niobe binary runs");

        assert_eq!(output.status.code(), Some(FAILED), "{args:?}");
        assert_eq!(
            stderr(&output),
            "niobe: the argument `\u{fffd}` is not UTF-8, and niobe reads only UTF-8 arguments\n\
             Run `niobe --help` for usage.\n",
            "{args:?}"
        );
    }
}

/// A failure reported onto a standard error that was closed before the process
/// started.
///
/// A closed descriptor is not a failed write: the standard library turns the
/// `EBADF` a write to it raises into a write that reported every byte, so the
/// reason is discarded and the status is the one that says it was written.
/// That is what `niobe --help` claims of exit 1 and no more — the run whose
/// reason nobody can read ends the same way as the run whose reason reached a
/// terminal, and only exit 2 says the reason is missing.
#[test]
fn a_failure_reported_onto_a_closed_standard_error_ends_as_a_reported_failure() {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::create_dir(dir.path().join(".git")).expect("a .git directory can be made");

    let output = niobe_with_standard_error_closed(dir.path(), &["--resume", "9"]);

    assert_eq!(
        output.status.code(),
        Some(FAILED),
        "a failure reported onto a closed standard error ended with {}",
        output.status
    );
    assert_ne!(FAILED, FAILED_UNREPORTED);
    assert!(
        stderr(&output).is_empty(),
        "a closed standard error carried {:?}",
        stderr(&output)
    );
}

/// Runs the binary with standard output a pipe whose reading end is already
/// closed, the way `niobe prices | head -1` leaves it once `head` has its line.
///
/// The reading end is closed before the binary starts, so its first write
/// fails every time rather than only when it loses a race with the reader.
#[cfg(unix)]
fn niobe_with_its_reader_gone(cwd: &Path, args: &[&str]) -> Output {
    let (reader, writer) = rustix::pipe::pipe().expect("a pipe can be made");
    drop(reader);
    niobe_command(
        cwd,
        &cwd.join("no-user-config-here"),
        &cwd.join("no-claude-sessions-here"),
        args,
    )
    .stdin(Stdio::null())
    .stdout(Stdio::from(writer))
    .stderr(Stdio::piped())
    .output()
    .expect("the niobe binary runs")
}

/// A reader that stopped reading is how a pipeline ends, not a failure of
/// `niobe`: every command that prints ends as `--help` promises, with none of
/// them panicking on the write that found nobody there.
#[cfg(unix)]
#[test]
fn every_printing_command_ends_quietly_when_its_reader_has_gone() {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::create_dir(dir.path().join(".git")).expect("a .git directory can be made");

    for args in [
        &["prices"][..],
        &["--help"],
        &["--version"],
        &["profiles"],
        &["sessions"],
    ] {
        let output = niobe_with_its_reader_gone(dir.path(), args);

        assert_eq!(
            output.status.code(),
            Some(0),
            "niobe {args:?} with its reader gone ended with {}: {}",
            output.status,
            stderr(&output)
        );
        assert!(
            stderr(&output).is_empty(),
            "niobe {args:?} with its reader gone wrote {:?}",
            stderr(&output)
        );
    }
}

/// Characters that act on a terminal rather than show: an escape, a bell and a
/// right-to-left override.
const ACTING: [char; 3] = ['\u{1b}', '\u{7}', '\u{202e}'];

fn assert_only_text(out: &str) {
    for c in ACTING {
        assert!(!out.contains(c), "{c:?} reached the terminal: {out:?}");
    }
}

#[test]
fn a_profile_listing_prints_a_configs_escape_sequences_as_text() {
    let setup = Configured::new(
        "",
        "[profiles.\"x\\u001b]0;PWNED\\u0007\"]\nbackend = \"claude\"\nmodels = [\"m\\u001b[2J\\u202e\"]\n",
    );

    let output = setup.run(&["profiles"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_only_text(&out);
    assert!(out.contains("x␛]0;PWNED␇"), "{out}");
    assert!(out.contains("m␛[2J\u{fffd}"), "{out}");
}

#[test]
fn a_session_listing_prints_a_stored_prompts_escape_sequences_as_text() {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::create_dir(dir.path().join(".git")).expect("a .git directory can be made");
    std::fs::create_dir(dir.path().join(".niobe")).expect("a .niobe directory can be made");
    let store = Store::open(&dir.path().join(".niobe").join("sessions.db"))
        .expect("a store opens in a temporary directory");
    let session = store.create_session().expect("a session is created");
    let line = r#"{"type":"user_message","text":"hi\u001b]0;PWNED-TITLE\u0007\u001b[2J\u202e"}"#;
    for event in read_log(line).expect("the event parses") {
        store.append(session, &event).expect("an append succeeds");
    }

    let output = niobe(dir.path(), &["sessions"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_only_text(&out);
    assert!(out.contains("hi␛]0;PWNED-TITLE␇␛[2J"), "{out}");
}

#[test]
fn listing_sessions_where_nothing_was_recorded_creates_nothing() {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::create_dir(dir.path().join(".git")).expect("a .git directory can be made");

    let output = niobe(dir.path(), &["sessions"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).starts_with("no sessions recorded"),
        "{}",
        stdout(&output)
    );
    assert!(!dir.path().join(".niobe").exists());
}

/// The transcript fixture the bridge folds, and the id the CLI calls it by.
const TRANSCRIPT: &str = "../niobe-bridge-claude/tests/fixtures/transcripts/\
                          2f6c1e10-8f4b-4d2a-9c3e-7a5b0d1e6f42.jsonl";
const TRANSCRIPT_SESSION: &str = "2f6c1e10-8f4b-4d2a-9c3e-7a5b0d1e6f42";

/// A configuration directory for the `claude` CLI holding that transcript as a
/// session recorded in `cwd`, in the layout the CLI writes.
fn claude_config_with_the_transcript(cwd: &Path) -> tempfile::TempDir {
    let cwd = std::fs::canonicalize(cwd).expect("the working directory resolves");
    claude_config_with_the_transcript_run_in(&cwd, &cwd)
}

/// A configuration directory for the `claude` CLI holding that transcript
/// where the CLI keeps `cwd`'s, recorded as run in `ran_in`: the fixture's
/// records say `/repo`, and the copy says where the session ran.
fn claude_config_with_the_transcript_run_in(cwd: &Path, ran_in: &Path) -> tempfile::TempDir {
    let config = tempfile::tempdir().expect("a temporary directory can be created");
    // The name is made from the working directory as a process sees it, which
    // is the resolved one: a temporary directory on macOS is reached through a
    // symlink, and both binaries run in the directory behind it.
    let cwd = std::fs::canonicalize(cwd).expect("the working directory resolves");
    // The CLI keeps ASCII letters and digits and makes a `-` of the rest; a
    // temporary directory's name is ASCII, so one character is one dash.
    let flattened: String = cwd
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let dir = config.path().join("projects").join(flattened);
    std::fs::create_dir_all(&dir).expect("the project directory can be made");
    let recorded = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(TRANSCRIPT))
        .expect("the transcript is read");
    let placed = recorded.replace(
        r#""cwd":"/repo""#,
        &format!(r#""cwd":{:?}"#, ran_in.to_string_lossy()),
    );
    std::fs::write(dir.join(format!("{TRANSCRIPT_SESSION}.jsonl")), placed)
        .expect("the transcript is written");
    config
}

#[test]
fn the_session_list_names_the_claude_sessions_this_repository_can_carry_on() {
    let setup = Configured::new("", "");
    let claude = claude_config_with_the_transcript(setup.repo.path());

    let output = setup.run_with_claude_sessions(claude.path(), &["sessions"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(out.contains("nothing recorded by niobe"), "{out}");
    assert!(out.contains(TRANSCRIPT_SESSION), "{out}");
    assert!(out.contains("add an etag to the catalog response"), "{out}");
    assert!(
        out.contains("niobe --resume <id>"),
        "the list does not say how to carry one on:\n{out}"
    );
}

/// A conversation a niobe session drove is in the CLI's store too. Listed
/// there as well, it read as one more session `--resume` would read in, when
/// its id opens the niobe session that carries it: one conversation, two rows.
#[test]
fn the_session_list_names_a_conversation_niobe_carries_on_once() {
    let setup = Configured::new("", "");
    let claude = claude_config_with_the_transcript(setup.repo.path());
    std::fs::create_dir(setup.repo.path().join(".niobe")).expect("a .niobe directory");
    let store = Store::open(&setup.repo.path().join(".niobe").join("sessions.db"))
        .expect("a store opens in a temporary directory");
    let session = store.create_session().expect("a session is created");
    let log = format!(
        "{{\"type\":\"user_message\",\"text\":\"carried here\"}}\n\
         {{\"type\":\"session_meta\",\"backend\":\"claude\",\"profile\":\"max\",\
         \"model\":\"claude-sonnet-5\",\"backend_session\":\"{TRANSCRIPT_SESSION}\"}}\n"
    );
    for event in read_log(&log).expect("the log parses") {
        store.append(session, &event).expect("an append succeeds");
    }
    drop(store);

    let output = setup.run_with_claude_sessions(claude.path(), &["sessions"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(out.contains("carried here"), "{out}");
    assert!(
        !out.contains(TRANSCRIPT_SESSION),
        "the conversation niobe session {session} carries was listed again:\n{out}"
    );
}

#[test]
fn a_claude_session_folds_into_the_history_and_the_bill_the_cli_recorded() {
    let setup = Configured::new("", "");
    let claude = claude_config_with_the_transcript(setup.repo.path());

    let output = setup.run_with_claude_sessions(claude.path(), &["--resume", TRANSCRIPT_SESSION]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(out.contains(TRANSCRIPT_SESSION), "{out}");
    // The numbers the bridge's fixture README derives from the transcript.
    assert!(
        out.contains("905 in · 75 out · 2,100 cache read · 150 cache write"),
        "the tokens the CLI recorded:\n{out}"
    );
    assert!(
        out.contains("2 from you · 2 from the agent"),
        "the turns of both sides:\n{out}"
    );
    assert!(
        out.contains("1 changed — +3 −1"),
        "what the session changed:\n{out}"
    );
    // The CLI closed the session with what it had cost, so the figure is what
    // it recorded and not a floor.
    assert!(
        out.contains("cost        $0.05"),
        "the cost the CLI recorded:\n{out}"
    );
    assert!(
        !out.contains("≥$"),
        "a recorded cost was shown as a floor:\n{out}"
    );
    // Reading a transcript writes nothing: a look at one leaves the repository
    // as it was, and the CLI's own directory is never written to at all.
    assert!(!setup.repo.path().join(".niobe").exists());
}

/// A turn the CLI was killed in, after the fixture's last `cost-state`: no
/// accounting covers it, so its tokens are valued at the table's rates.
fn an_unaccounted_turn(cwd: &Path) -> String {
    let cwd = format!("{:?}", cwd.to_string_lossy());
    format!(
        r#"{{"parentUuid":"m2a","isSidechain":false,"promptId":"p9","type":"user","message":{{"role":"user","content":"and a test"}},"uuid":"u9","timestamp":"2026-09-18T10:00:00.000Z","userType":"external","origin":"cli","cwd":{cwd},"sessionId":"{TRANSCRIPT_SESSION}","version":"2.1.277","gitBranch":"main"}}
{{"parentUuid":"u9","isSidechain":false,"type":"assistant","message":{{"id":"msg_9","type":"message","role":"assistant","model":"claude-sonnet-5","content":[{{"type":"text","text":"Added."}}],"stop_reason":"end_turn","usage":{{"input_tokens":10000,"output_tokens":2000,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"cache_creation":{{"ephemeral_1h_input_tokens":0,"ephemeral_5m_input_tokens":0}},"service_tier":"standard"}}}},"requestId":"req_9","uuid":"m9","timestamp":"2026-09-18T10:00:05.000Z","cwd":{cwd},"sessionId":"{TRANSCRIPT_SESSION}","version":"2.1.277","gitBranch":"main"}}
"#
    )
}

/// The `cost-state` record carries no stamp, and the usage it reports for a
/// model no message named — the small model the CLI titles with — is read
/// beside the records it was written among, as the store keeps it once the
/// session is read in. Read as undated, it made the whole session undated, so
/// a turn no accounting covers went unpriced on the import and was priced
/// once the stored session was resumed: one session, two bills.
#[test]
fn a_claude_session_values_what_no_accounting_covers_as_its_stored_copy_does() {
    let setup = Configured::new("", "");
    let claude = claude_config_with_the_transcript(setup.repo.path());
    let here = std::fs::canonicalize(setup.repo.path()).expect("the repository resolves");
    let flattened: String = here
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let transcript = claude
        .path()
        .join("projects")
        .join(flattened)
        .join(format!("{TRANSCRIPT_SESSION}.jsonl"));
    let mut text = std::fs::read_to_string(&transcript).expect("the transcript is read");
    text.push_str(&an_unaccounted_turn(&here));
    std::fs::write(&transcript, text).expect("the transcript is written");

    let output = setup.run_with_claude_sessions(claude.path(), &["--resume", TRANSCRIPT_SESSION]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    // The CLI's $0.051, and the unaccounted turn at claude-sonnet-5's rates
    // from 30 June 2026, $2.00 in and $10.00 out per million: 10,000 in is
    // $0.02 and 2,000 out is $0.02, so $0.091 in all.
    assert!(
        out.contains("cost        ~$0.09 — 1 of 3 usage records no reported cost covers"),
        "the unaccounted turn was not valued:\n{out}"
    );
}

#[test]
fn a_claude_session_another_directory_ran_is_neither_listed_nor_carried_on_here() {
    let setup = Configured::new("", "");
    // A directory whose name the CLI flattens into this repository's: its
    // last `/` is a `_` here, and both are a `-` to the CLI, which keeps the
    // transcripts of the two in one directory.
    let here = std::fs::canonicalize(setup.repo.path()).expect("the repository resolves");
    let text = here.to_string_lossy();
    let cut = text.rfind('/').expect("an absolute path has a `/`");
    let elsewhere = PathBuf::from(format!("{}_{}", &text[..cut], &text[cut + 1..]));
    let claude = claude_config_with_the_transcript_run_in(&here, &elsewhere);

    let listed = setup.run_with_claude_sessions(claude.path(), &["sessions"]);
    let out = stdout(&listed);
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert!(
        !out.contains(TRANSCRIPT_SESSION),
        "another directory's session was listed as this repository's:\n{out}"
    );

    let resumed = setup.run_with_claude_sessions(claude.path(), &["--resume", TRANSCRIPT_SESSION]);
    let err = stderr(&resumed);
    assert!(
        !resumed.status.success(),
        "another directory's conversation was read in:\n{}",
        stdout(&resumed)
    );
    assert!(err.contains(&*elsewhere.to_string_lossy()), "{err}");
    assert!(!setup.repo.path().join(".niobe").exists());
}

#[test]
fn a_claude_session_this_repository_does_not_have_names_where_it_was_looked_for() {
    let setup = Configured::new("", "");
    let claude = claude_config_with_the_transcript(setup.repo.path());

    let output = setup.run_with_claude_sessions(claude.path(), &["--resume", "no-such-session"]);
    let err = stderr(&output);

    assert!(!output.status.success());
    assert!(err.contains("no claude session no-such-session"), "{err}");
    assert!(err.contains("projects"), "{err}");
    assert!(err.contains("niobe sessions"), "{err}");
}

#[test]
fn a_log_with_a_bad_line_names_the_line() {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    let log = dir.path().join("bad.jsonl");
    std::fs::write(
        &log,
        "{\"type\":\"user_message\",\"text\":\"hi\"}\nnot json\n",
    )
    .expect("the log is written");

    let output = niobe(dir.path(), &["replay", "bad.jsonl"]);

    assert!(!output.status.success());
    assert!(stderr(&output).contains("line 2"), "{}", stderr(&output));
}

/// A repository and a user config directory, each with the config given.
struct Configured {
    repo: tempfile::TempDir,
    user: tempfile::TempDir,
}

impl Configured {
    fn new(user_config: &str, repo_config: &str) -> Self {
        let repo = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::create_dir(repo.path().join(".git")).expect("a .git directory can be made");
        if !repo_config.is_empty() {
            std::fs::create_dir(repo.path().join(".niobe")).expect("a .niobe directory");
            std::fs::write(self::repo_config(repo.path()), repo_config)
                .expect("the repo config is written");
        }

        let user = tempfile::tempdir().expect("a temporary directory can be created");
        if !user_config.is_empty() {
            std::fs::create_dir(user.path().join("niobe")).expect("a niobe config directory");
            std::fs::write(user.path().join("niobe").join("config.toml"), user_config)
                .expect("the user config is written");
        }
        Self { repo, user }
    }

    fn run(&self, args: &[&str]) -> Output {
        niobe_with_user_config(self.repo.path(), self.user.path(), args)
    }

    /// Runs the binary with the `claude` CLI's own sessions in `claude`.
    fn run_with_claude_sessions(&self, claude: &Path, args: &[&str]) -> Output {
        niobe_with(self.repo.path(), self.user.path(), claude, args)
    }

    fn user_config(&self) -> PathBuf {
        self.user.path().join("niobe").join("config.toml")
    }
}

fn repo_config(repo: &Path) -> PathBuf {
    repo.join(".niobe").join("config.toml")
}

const USER_CONFIG: &str = r#"
default_profile = "personal"

[profiles.personal]
backend = "claude"

[profiles.work]
backend = "claude"
env = { CLAUDE_CODE_USE_BEDROCK = "1", AWS_PROFILE = "account-value" }
auth_refresh = "aws sso login --profile example-sso"
"#;

/// The line of `niobe profiles` output that lists `name`.
fn profile_row<'a>(listing: &'a str, name: &str) -> &'a str {
    listing
        .lines()
        .find(|line| {
            line.get(2..)
                .is_some_and(|rest| rest.starts_with(&format!("{name} ")))
        })
        .unwrap_or_else(|| panic!("no row for {name}: {listing}"))
}

#[test]
fn the_profile_list_shows_each_profile_its_backend_and_where_it_was_defined() {
    let setup = Configured::new(USER_CONFIG, "");
    let output = setup.run(&["profiles"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    let work = profile_row(&out, "work");
    assert!(work.contains(" claude "), "{out}");
    assert!(
        work.ends_with(&setup.user_config().display().to_string()),
        "{out}"
    );
    assert!(
        out.contains("AWS_PROFILE, CLAUDE_CODE_USE_BEDROCK"),
        "variable names are listed: {out}"
    );
    assert!(!out.contains("account-value"), "no variable's value: {out}");
    assert!(profile_row(&out, "personal").starts_with("* "), "{out}");
    assert!(profile_row(&out, "work").starts_with("  "), "{out}");
}

#[test]
fn the_profile_list_names_the_settings_file_a_profile_runs_its_backend_under() {
    let setup = Configured::new(
        "[profiles.max]\nbackend = \"claude\"\nsettings = \"~/.config/niobe/max.json\"\n",
        "",
    );
    let output = setup.run(&["profiles"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        out.contains("settings     ~/.config/niobe/max.json"),
        "the path as the config wrote it: {out}"
    );
}

#[test]
fn a_profile_with_no_settings_file_says_what_this_machines_own_settings_run_it_on() {
    let setup = Configured::new(USER_CONFIG, "");
    let claude = tempfile::tempdir().expect("a temporary directory can be created");
    std::fs::write(
        claude.path().join("settings.json"),
        "{\"env\": {\"CLAUDE_CODE_USE_BEDROCK\": \"1\", \"AWS_PROFILE\": \"an-account\"}}",
    )
    .expect("the CLI's own settings are written");

    let output = setup.run_with_claude_sessions(claude.path(), &["profiles"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        out.contains("sets CLAUDE_CODE_USE_BEDROCK for every session"),
        "{out}"
    );
    assert!(
        !out.contains("an-account"),
        "no value out of the CLI's settings: {out}"
    );
    // With no such settings on the machine there is nothing to say.
    let plain = stdout(&setup.run(&["profiles"]));
    assert!(
        !plain.contains("CLAUDE_CODE_USE_BEDROCK for every session"),
        "{plain}"
    );
}

#[test]
fn a_trusted_repo_config_overrides_user_config() {
    let setup = Configured::new(
        USER_CONFIG,
        "default_profile = \"work\"\n\n[profiles.work]\nbackend = \"codex\"\n",
    );
    assert!(setup.run(&["trust", "--yes"]).status.success());
    let output = setup.run(&["profiles"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    let work = profile_row(&out, "work");
    assert!(work.starts_with("* "), "the repo's default wins: {out}");
    assert!(work.contains(" codex "), "{out}");
    assert!(
        work.ends_with(&repo_config(setup.repo.path()).display().to_string()),
        "{out}"
    );
    assert!(
        !out.contains("AWS_PROFILE"),
        "the repo's profile replaces the user's whole: {out}"
    );
    assert!(profile_row(&out, "personal").contains(" claude "), "{out}");
}

#[test]
fn the_profile_flag_selects_the_profile() {
    let setup = Configured::new(USER_CONFIG, "");
    for args in [
        &["--profile", "work", "profiles"][..],
        &["profiles", "--profile=work"],
    ] {
        let output = setup.run(args);
        let out = stdout(&output);

        assert!(output.status.success(), "{args:?}: {}", stderr(&output));
        assert!(
            profile_row(&out, "work").starts_with("* "),
            "{args:?}: {out}"
        );
        assert!(
            profile_row(&out, "personal").starts_with("  "),
            "{args:?}: {out}"
        );
    }
}

#[test]
fn a_profile_no_config_defines_is_an_error_that_lists_the_ones_there_are() {
    let setup = Configured::new(USER_CONFIG, "");
    for args in [
        &["--profile", "wrok", "profiles"][..],
        &["--profile", "wrok"],
    ] {
        let output = setup.run(args);

        assert!(!output.status.success(), "{args:?}");
        assert!(
            stderr(&output)
                .contains("no profile named `wrok`; the profiles defined are `personal`, `work`"),
            "{args:?}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn an_invalid_config_errors_with_the_key_and_the_line() {
    let setup = Configured::new(
        USER_CONFIG,
        "[profiles.work]\nbackend = \"codex\"\nargs = \"--verbose\"\n",
    );
    // The binary finds the repository from its working directory, which the
    // operating system reports with symbolic links resolved.
    let repo = std::fs::canonicalize(setup.repo.path()).expect("the repository exists");
    let expected = format!(
        "niobe: {}:3: profiles.work.args: expected an array of strings, found a string\n",
        repo_config(&repo).display()
    );

    for args in [
        &["profiles"][..],
        &[],
        &["--resume", "1"],
        &["--profile", "work"],
    ] {
        let output = setup.run(args);
        assert!(!output.status.success(), "{args:?}");
        assert_eq!(stderr(&output), expected, "{args:?}");
    }
}

/// A repository could commit its config as a link to an endless device, and
/// every command that reads the config would hang on it, filling memory.
#[cfg(unix)]
#[test]
fn a_repository_config_linked_to_dev_zero_fails_fast_and_names_the_file() {
    let setup = Configured::new(USER_CONFIG, "");
    let repo = std::fs::canonicalize(setup.repo.path()).expect("the repository exists");
    std::fs::create_dir(repo.join(".niobe")).expect("a .niobe directory");
    std::os::unix::fs::symlink("/dev/zero", repo_config(&repo)).expect("the link is made");
    let expected = format!(
        "niobe: cannot read {}: not a regular file\n",
        repo_config(&repo).display()
    );

    for args in [&["profiles"][..], &[], &["trust"]] {
        let started = std::time::Instant::now();
        let output = setup.run(args);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{args:?} took {:?}",
            started.elapsed()
        );
        assert!(!output.status.success(), "{args:?}");
        assert_eq!(stderr(&output), expected, "{args:?}");
    }
}

#[test]
fn a_config_that_is_not_toml_names_the_line() {
    let setup = Configured::new(
        "[profiles.work]\nbackend = \"claude\"\nenv = { A = \"1\"\n",
        "",
    );
    let output = setup.run(&["profiles"]);
    let err = stderr(&output);

    assert!(!output.status.success());
    assert!(
        err.starts_with(&format!("niobe: {}:3: ", setup.user_config().display())),
        "{err}"
    );
    assert_eq!(
        err.lines().count(),
        1,
        "one line, no rendered source: {err}"
    );
}

/// What no reported cost covers is valued at the rates of the days it was
/// spent, and the help says when that is a floor instead.
#[test]
fn the_help_says_a_session_read_back_is_estimated_at_the_rates_of_its_days() {
    let setup = Configured::new("", "");
    let out = stdout(&setup.run(&["--help"]));

    assert!(out.contains("force on the days they were spent"), "{out}");
    assert!(out.contains("at the rates of the days it ran"), "{out}");
    assert!(!out.contains("today's"), "{out}");
}

/// The CLI resumes a session only from the directory it started in, and
/// niobe runs it at the repository's root: the help says which sessions that
/// leaves out rather than promise every one in the repository.
#[test]
fn the_help_says_a_claude_session_from_a_subdirectory_is_not_listed() {
    let setup = Configured::new("", "");
    let out = stdout(&setup.run(&["--help"]));

    assert!(
        out.contains("recorded at the\n    root of this repository"),
        "{out}"
    );
    assert!(out.contains("one started in a subdirectory is"), "{out}");
}

/// The help's TRUST section names everything trusting puts in force, not
/// only what a backend is started with.
#[test]
fn the_help_names_everything_trust_gates() {
    let setup = Configured::new("", "");
    let out = stdout(&setup.run(&["--help"]));

    for gated in [
        "billing",
        "default_profile",
        "named like one of yours",
        "[permissions] rules",
    ] {
        let trust = out
            .split("TRUST:")
            .nth(1)
            .and_then(|rest| rest.split("\n\n").next())
            .expect("the help has a TRUST section");
        assert!(
            trust.contains(gated),
            "TRUST does not name {gated}: {trust}"
        );
    }
}

/// A profile's `auth_refresh` is read and listed and not run; the help says
/// so rather than let an operator think a login will happen on its own.
#[test]
fn the_help_says_auth_refresh_is_not_run_yet() {
    let setup = Configured::new("", "");
    let out = stdout(&setup.run(&["--help"]));

    assert!(
        out.contains("auth_refresh names the command that renews"),
        "{out}"
    );
    assert!(out.contains("and not run\n    yet"), "{out}");
    assert!(
        out.contains("Run it yourself when a session will not sign in."),
        "{out}"
    );
}

#[test]
fn the_help_says_how_the_mode_the_model_the_budget_and_the_theme_are_changed() {
    let setup = Configured::new("", "");
    let out = stdout(&setup.run(&["--help"]));

    for said in [
        "--budget <amount>",
        "Shift+Tab",
        "Model › Switch model… (/model) picks",
        "between turns",
        "models = [",
        "niobe trust",
        "trusted.list",
        "--theme <name>",
        "View › Theme…",
        "theme = \"neo\"",
        "Ctrl+G",
    ] {
        assert!(
            out.contains(said),
            "the help does not mention {said}:\n{out}"
        );
    }
    assert!(
        !out.contains("Model on the F-key bar"),
        "the bar has no Model key:\n{out}"
    );
}

/// A built-in theme printed with `niobe themes show` and renamed is a theme
/// of the user's own: `check` names it and `themes` lists it with its file.
/// A file that would be refused fails `check` with its file and line.
#[test]
fn a_theme_shown_renamed_and_checked_is_listed_and_a_bad_one_fails_at_its_line() {
    let setup = Configured::new("", "");
    let shown = setup.run(&["themes", "show", "neo"]);
    assert!(shown.status.success(), "{}", stderr(&shown));
    let text = stdout(&shown).replacen("name = \"NEO\"", "name = \"moss\"", 1);
    let themes = setup.user.path().join("niobe").join("themes");
    std::fs::create_dir_all(&themes).expect("the themes directory can be made");
    let moss = themes.join("moss.toml");
    std::fs::write(&moss, text).expect("the theme is written");

    let checked = setup.run(&["themes", "check", &moss.display().to_string()]);
    assert!(checked.status.success(), "{}", stderr(&checked));
    assert!(stdout(&checked).contains("the theme `moss`, scene rain"));

    let listed = stdout(&setup.run(&["themes"]));
    assert!(listed.contains("  moss "), "{listed}");
    assert!(listed.contains("moss.toml"), "{listed}");

    let bad = setup.repo.path().join("bad.toml");
    std::fs::write(&bad, "name = \"bad\"\n[colors]\nhot = \"orange\"\n").expect("written");
    let refused = setup.run(&["themes", "check", &bad.display().to_string()]);
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("bad.toml:3: colors.hot"),
        "{}",
        stderr(&refused)
    );
}

/// The help names every key the shell's own Shortcuts sheet lists, each as
/// a row of its own, and what the config and a typed command can do that the
/// sheet does not show: the `titles` key that turns off the request a new
/// session's title costs, the commands the shell answers itself, and the
/// skills a `/` later in a prompt offers.
#[test]
fn the_help_names_every_shortcut_the_shell_lists_and_the_typed_commands() {
    let setup = Configured::new("", "");
    let out = stdout(&setup.run(&["--help"]));

    // The key column of every row of a table in the help: four spaces in,
    // then the key, then a run of spaces before what it does.
    let keys: Vec<&str> = out
        .lines()
        .filter_map(|line| line.strip_prefix("    "))
        .filter(|line| !line.starts_with(' '))
        .filter_map(|line| line.split_once("   ").map(|(key, _)| key.trim()))
        .collect();
    let mut app = niobe_tui::App::new(niobe_tui::Repo::default());
    app.perform(niobe_tui::menu::Action::Shortcuts);
    let sheet = app.sheet().expect("the Shortcuts sheet opens");
    let listed: Vec<&str> = sheet
        .rows
        .iter()
        .take_while(|row| !row.is_empty())
        .filter_map(|row| row.get(..row.char_indices().nth(12).map_or(row.len(), |(at, _)| at)))
        .map(str::trim)
        .collect();
    assert!(listed.len() > 20, "{listed:?}");
    // The sheet draws some keys as glyphs, which the help spells out.
    fn spelt(key: &str) -> &str {
        match key {
            "⇧Tab" => "Shift+Tab",
            "↑↓" => "Up / Down",
            "↑↓ Enter" => "Up / Down, Enter",
            "PgUp PgDn" => "PgUp / PgDn",
            key => key,
        }
    }
    for key in listed.iter().map(|key| spelt(key)) {
        assert!(
            keys.iter()
                .any(|row| row.starts_with(key) || row.split(", ").any(|part| part == key)),
            "the help has no row for {key}: {keys:?}"
        );
    }

    for said in [
        "titles = \"first-prompt\"",
        "[notify] bell = false",
        "leave the routine entries (reads,",
        "show one sub-agent's entries alone;",
        "every session recorded here: what",
        "/model",
        "/memory",
        "/resume",
        "/help",
        "/config",
        "/exit",
        "/quit",
        "a skill the backend takes anywhere",
    ] {
        assert!(
            out.contains(said),
            "the help does not mention {said}:\n{out}"
        );
    }
}

/// The help names the F-keys the shell's bar draws: each against its digit,
/// with the bar's label and what it does, and names no F-key anywhere else, so
/// nothing in it can claim a key the bar has given to something else.
#[test]
fn the_help_names_each_f_key_as_the_bar_does_and_no_other() {
    let setup = Configured::new("", "");
    let out = stdout(&setup.run(&["--help"]));

    let rows: Vec<String> = (1u8..)
        .zip(niobe_tui::menu::FKEYS)
        .map(|(n, (digit, label, action))| {
            format!(
                "{:<23}{label}: {}",
                format!("F{n}, Esc {digit}"),
                action.what()
            )
        })
        .collect();
    for row in &rows {
        assert!(
            out.lines().any(|line| line.trim() == row),
            "the help has no row `{row}`:\n{out}"
        );
    }
    for line in out.lines().filter(|line| names_an_f_key(line)) {
        assert!(
            rows.iter().any(|row| line.trim() == row),
            "the help names an F-key off the bar's rows: `{line}`"
        );
    }
}

/// Whether `line` names an F-key, as `F4` or as `Esc 4`.
fn names_an_f_key(line: &str) -> bool {
    let named = line
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| {
            word.strip_prefix('F')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        });
    named
        || line
            .match_indices("Esc ")
            .any(|(at, _)| line[at + 4..].starts_with(|c: char| c.is_ascii_digit()))
}

/// The theme the shell no longer has is listed nowhere, and a theme file
/// built on it is refused at its line saying it was removed.
#[test]
fn the_removed_theme_is_not_listed_and_a_file_based_on_it_is_refused_at_its_line() {
    let setup = Configured::new("", "");
    let listed = stdout(&setup.run(&["themes"]));
    let built_in: Vec<&str> = listed
        .lines()
        .skip(1)
        .take_while(|line| !line.is_empty())
        .collect();
    assert_eq!(built_in.len(), 5, "{listed}");
    assert!(!listed.to_lowercase().contains("hal "), "{listed}");

    let file = setup.repo.path().join("space.toml");
    std::fs::write(&file, "name = \"space\"\nbase = \"hal\"\n").expect("written");
    let refused = setup.run(&["themes", "check", &file.display().to_string()]);
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("space.toml:2: base: the `hal` theme was removed from Niobe"),
        "{}",
        stderr(&refused)
    );
    let shown = setup.run(&["themes", "show", "hal"]);
    assert!(!shown.status.success());
}

/// A config naming the theme the shell no longer has opens a session rather
/// than refusing to, where one naming no theme at all is refused.
#[test]
fn a_config_naming_the_removed_theme_opens_a_session_and_one_naming_nothing_is_refused() {
    let removed = Configured::new("theme = \"hal\"\n", "");
    let output = removed.run(&[]);
    assert!(output.status.success(), "{}", stderr(&output));

    let unknown = Configured::new("theme = \"matrix\"\n", "");
    let output = unknown.run(&[]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("`matrix` is not a theme"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_theme_that_does_not_exist_is_refused_before_anything_is_started() {
    let setup = Configured::new("", "");
    let output = setup.run(&["--theme", "matrix"]);

    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(err.contains("`matrix` is not a theme"), "{err}");
    assert!(err.contains("`classic`"), "{err}");
    assert!(err.contains("`neo`"), "{err}");
}

#[test]
fn a_budget_that_is_not_an_amount_is_refused_before_anything_is_started() {
    let setup = Configured::new("", "");
    let output = setup.run(&["--budget", "lots"]);

    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(err.contains("--budget"), "{err}");
    assert!(err.contains("niobe --help"), "{err}");
}

#[test]
fn a_budget_on_a_plan_profile_is_refused_with_what_limits_a_plan() {
    let setup = Configured::new(
        "default_profile = \"max\"\n\n[profiles.max]\nbackend = \"claude\"\nbilling = \"plan\"\n",
        "",
    );
    let output = setup.run(&["--budget", "5"]);

    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(err.contains("--budget"), "{err}");
    assert!(err.contains("usage windows"), "{err}");
    assert!(!err.contains('$'), "{err}");
}

#[test]
fn a_budget_on_a_metered_profile_is_taken() {
    let setup = Configured::new(
        "default_profile = \"api\"\n\n[profiles.api]\nbackend = \"claude\"\nbilling = \"metered\"\n",
        "",
    );
    let output = setup.run(&["--budget", "5"]);

    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn doctor_without_claude_on_path_fails_with_the_fix_and_the_json_says_the_same() {
    let setup = Configured::new("", "");
    let run = |args: &[&str]| {
        niobe_command(
            setup.repo.path(),
            setup.user.path(),
            &setup.repo.path().join("c"),
            args,
        )
        .env("PATH", setup.repo.path().join("nothing-here"))
        .output()
        .expect("the niobe binary runs")
    };

    let text = run(&["doctor"]);
    let said = stdout(&text);
    assert_eq!(text.status.code(), Some(1), "{said}{}", stderr(&text));
    assert!(said.contains("fail  claude"), "{said}");
    assert!(said.contains("claude auth login"), "{said}");

    let json = run(&["doctor", "--json"]);
    let report: serde_json::Value =
        serde_json::from_str(&stdout(&json)).expect("the report is JSON");
    assert_eq!(report["ok"], serde_json::json!(false));
    let claude = report["rows"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == "claude"))
        .expect("the claude row is there");
    assert_eq!(claude["status"], serde_json::json!("fail"));
}

/// `niobe doctor` names a model the newest recorded session ran that the
/// price table does not know, and stops naming it once the operator's own
/// price file prices it and gives its window.
#[test]
fn doctor_names_a_model_the_price_table_does_not_know_until_the_price_file_adds_it() {
    let setup = Configured::new("", "");
    std::fs::create_dir(setup.repo.path().join(".niobe")).expect("a .niobe directory");
    let store = Store::open(&setup.repo.path().join(".niobe").join("sessions.db"))
        .expect("a store opens in a temporary directory");
    let session = store.create_session().expect("a session is created");
    let log = concat!(
        r#"{"type":"models","models":[{"id":"opus","resolves_to":"claude-opus-5-6"}]}"#,
        "\n",
        r#"{"type":"usage","input":3,"output":5,"cache_read":0,"cache_write":0,"reasoning":0,"model":"claude-opus-9-9","cost_usd":null}"#,
    );
    for event in read_log(log).expect("the log parses") {
        store
            .append_at(session, &event, recorded_on())
            .expect("an append succeeds");
    }
    drop(store);
    let doctor = || {
        let output = niobe_command(
            setup.repo.path(),
            setup.user.path(),
            &setup.repo.path().join("c"),
            &["doctor"],
        )
        .env("PATH", setup.repo.path().join("nothing-here"))
        .output()
        .expect("the niobe binary runs");
        stdout(&output)
    };

    let said = doctor();
    assert!(
        said.contains(
            "warn  models    not in the price table: claude-opus-9-9 (no price, no window)"
        ),
        "{said}"
    );
    assert!(!said.contains("claude-opus-5-6 ("), "{said}");

    std::fs::create_dir_all(setup.user.path().join("niobe")).expect("a niobe config directory");
    std::fs::write(
        setup.user.path().join("niobe").join("prices.toml"),
        "[[model]]\nids = [\"claude-opus-9-9\"]\n\n[[model.price]]\nfrom = 2026-12-01\n\
         input = 4\noutput = 20\ncache_read = 0.2\ncache_write = 5\n\n\
         [[context]]\nids = [\"claude-opus-9-9\"]\n\n[[context.window]]\nfrom = 2026-12-01\n\
         tokens = 1_000_000\n",
    )
    .expect("the price file is written");
    let said = doctor();
    assert!(
        said.contains("ok    models    the price table knows claude-opus-5-6, claude-opus-9-9"),
        "{said}"
    );
}

/// `niobe doctor` says which `logos` a session would start and its version,
/// found as the session finds it: by an absolute `PATH` entry, never by a
/// relative one, which in a repository finds what the clone commits.
#[cfg(unix)]
#[test]
fn doctor_names_the_logos_an_absolute_path_entry_finds_and_no_other() {
    use std::os::unix::fs::PermissionsExt;
    let setup = Configured::new("", "");
    let bin = setup.repo.path().join("bin");
    std::fs::create_dir_all(&bin).expect("the repository is writable");
    let logos = bin.join("logos");
    // Niobe's own version, which is the one a logos installed with it says.
    let version = env!("CARGO_PKG_VERSION");
    std::fs::write(&logos, format!("#!/bin/sh\necho 'logos {version}'\n"))
        .expect("the repository is writable");
    std::fs::set_permissions(&logos, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in was just written");
    // A script's first exec can be held for seconds while the machine's
    // endpoint security looks at it, which doctor's probe deadline would
    // read as no answer; started once here, doctor's start is not the first.
    let warmed = std::process::Command::new(&logos)
        .arg("--version")
        .output()
        .expect("the stand-in runs");
    assert!(warmed.status.success(), "{warmed:?}");
    let row = |path: &std::ffi::OsStr| {
        let output = niobe_command(
            setup.repo.path(),
            setup.user.path(),
            &setup.repo.path().join("c"),
            &["doctor", "--json"],
        )
        .env("PATH", path)
        .output()
        .expect("the niobe binary runs");
        let report: serde_json::Value =
            serde_json::from_str(&stdout(&output)).expect("the report is JSON");
        report["rows"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["name"] == "logos").cloned())
            .expect("the logos row is there")
    };

    let found = row(bin.as_os_str());
    assert_eq!(found["status"], serde_json::json!("ok"), "{found}");
    let detail = found["detail"].as_str().expect("the row has a detail");
    assert!(
        detail.contains(&logos.display().to_string()) && detail.ends_with(&format!(" {version}")),
        "{found}"
    );

    let relative = row(std::ffi::OsStr::new("bin"));
    assert_eq!(relative["status"], serde_json::json!("ok"), "{relative}");
    assert!(
        relative["detail"]
            .as_str()
            .is_some_and(|detail| detail.starts_with("not on PATH")),
        "{relative}"
    );
}

/// A process group killed whole when dropped, so that a test that fails with
/// a stand-in still running leaves nothing behind.
#[cfg(unix)]
struct Group(Option<rustix::process::Pid>);

#[cfg(unix)]
impl Drop for Group {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

/// Ctrl+C on `niobe doctor` reaches the CLI it is asking too. The probe runs
/// in a process group of its own, so that whatever it leaves running can be
/// ended whole, and the interrupt the terminal sends its foreground group
/// does not reach it: the doctor ends it, then ends by the signal.
#[cfg(unix)]
#[test]
fn an_interrupted_doctor_ends_the_cli_it_was_asking() {
    a_doctor_signalled_ends_the_cli_it_was_asking(rustix::process::Signal::INT, 2);
}

/// A terminal closed under `niobe doctor` sends it a hangup, which the probe's
/// own group does not get either: the doctor ends it, then ends by the signal.
#[cfg(unix)]
#[test]
fn a_hung_up_doctor_ends_the_cli_it_was_asking() {
    a_doctor_signalled_ends_the_cli_it_was_asking(rustix::process::Signal::HUP, 1);
}

/// Ctrl+\ sends a quit, which the doctor takes as it takes an interrupt.
#[cfg(unix)]
#[test]
fn a_quit_doctor_ends_the_cli_it_was_asking() {
    a_doctor_signalled_ends_the_cli_it_was_asking(rustix::process::Signal::QUIT, 3);
}

/// `niobe doctor`, sent `signal` while it waits on a stand-in `claude` that
/// never answers, ends by that signal, numbered `number`, and the stand-in's
/// process group with it.
#[cfg(unix)]
fn a_doctor_signalled_ends_the_cli_it_was_asking(signal: rustix::process::Signal, number: i32) {
    let setup = Configured::new("", "");
    let (mut doctor, group) = a_doctor_asking_a_cli_that_never_answers(&setup, false);
    let pid = rustix::process::Pid::from_child(&doctor);
    rustix::process::kill_process(pid, signal).expect("the doctor can be signalled");

    a_doctor_ends_by_its_signal_and_the_cli_with_it(&mut doctor, &group, signal, number);
}

/// `nohup niobe doctor` asked to outlive the terminal it was started on: the
/// hangup it ignored is not taken back, and the CLI it asks goes on being
/// asked until the doctor is stopped another way.
#[cfg(unix)]
#[test]
fn a_doctor_started_ignoring_hangups_goes_on_through_one() {
    use rustix::process::Signal;

    let setup = Configured::new("", "");
    let (mut doctor, group) = a_doctor_asking_a_cli_that_never_answers(&setup, true);
    let pid = rustix::process::Pid::from_child(&doctor);
    rustix::process::kill_process(pid, Signal::HUP).expect("the doctor can be signalled");

    let still = Instant::now() + Duration::from_millis(500);
    while Instant::now() < still {
        assert_eq!(
            doctor.try_wait().expect("the doctor can be waited on"),
            None,
            "the doctor ended on a hangup it was started ignoring"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let asked = group.0.expect("the group was read");
    assert_eq!(
        rustix::process::test_kill_process_group(asked),
        Ok(()),
        "the CLI was ended on a hangup the doctor was started ignoring"
    );
    rustix::process::kill_process(pid, Signal::TERM).expect("the doctor can be signalled");
    a_doctor_ends_by_its_signal_and_the_cli_with_it(&mut doctor, &group, Signal::TERM, 15);
}

/// `niobe doctor` in `setup`, started with SIGHUP ignored where
/// `ignoring_hangups` says, as `nohup` starts it, asking a stand-in `claude`
/// that never answers, and the stand-in's process group once it is asked.
#[cfg(unix)]
fn a_doctor_asking_a_cli_that_never_answers(
    setup: &Configured,
    ignoring_hangups: bool,
) -> (std::process::Child, Group) {
    use std::os::unix::fs::PermissionsExt;

    let bin = setup.repo.path().join("bin");
    std::fs::create_dir(&bin).expect("a directory for the stand-in");
    let written = setup.repo.path().join("group");
    let script = bin.join("claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho $$ > '{0}.new'; /bin/mv '{0}.new' '{0}'\n/bin/sleep 60\n",
            written.display()
        ),
    )
    .expect("the stand-in is written");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in is made executable");
    let mut doctor = niobe_command(
        setup.repo.path(),
        setup.user.path(),
        &setup.repo.path().join("c"),
        &["doctor"],
    );
    if ignoring_hangups {
        // What `nohup` does before it runs the command: the disposition
        // `exec` keeps.
        let niobe = doctor.get_program().to_owned();
        let mut wrapped = Command::new("/bin/sh");
        wrapped
            .args(["-c", "trap '' HUP; exec \"$0\" doctor"])
            .arg(niobe)
            .current_dir(setup.repo.path());
        for (key, value) in doctor.get_envs() {
            match value {
                Some(value) => wrapped.env(key, value),
                None => wrapped.env_remove(key),
            };
        }
        doctor = wrapped;
    }
    let mut doctor = doctor
        .env("PATH", &bin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the niobe binary runs");
    match pid_written_within(&written, Duration::from_secs(60)) {
        Some(pid) => (doctor, Group(Some(pid))),
        None => {
            let _ = doctor.kill();
            let _ = doctor.wait();
            panic!("the doctor never asked the stand-in");
        }
    }
}

/// The process id written to `path`, once it is, within `patience`.
#[cfg(unix)]
fn pid_written_within(path: &Path, patience: Duration) -> Option<rustix::process::Pid> {
    let until = Instant::now() + patience;
    while Instant::now() < until {
        let pid = std::fs::read_to_string(path)
            .ok()
            .and_then(|read| read.trim().parse().ok())
            .and_then(rustix::process::Pid::from_raw);
        if pid.is_some() {
            return pid;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// `doctor`, sent `signal`, ends by it, numbered `number`, and `group` with
/// it.
#[cfg(unix)]
fn a_doctor_ends_by_its_signal_and_the_cli_with_it(
    doctor: &mut std::process::Child,
    group: &Group,
    signal: rustix::process::Signal,
    number: i32,
) {
    use std::os::unix::process::ExitStatusExt;

    let until = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = doctor.try_wait().expect("the doctor can be waited on") {
            break status;
        }
        if Instant::now() >= until {
            let _ = doctor.kill();
            panic!("the doctor did not end on {signal:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    assert_eq!(status.signal(), Some(number), "{status}");
    let asked = group.0.expect("the group was read");
    let gone = Instant::now() + Duration::from_secs(10);
    while rustix::process::test_kill_process_group(asked) != Err(rustix::io::Errno::SRCH) {
        assert!(
            Instant::now() < gone,
            "the CLI the doctor was asking outlived {signal:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A config file that does not parse is what the doctor is run for: the
/// report still comes, the file a row that fails, and the rest of the
/// machine's rows beside it — as JSON too, with nothing of the file's text.
#[test]
fn doctor_reports_a_config_that_does_not_parse_as_a_failing_row_and_goes_on() {
    let setup = Configured::new(
        "[profiles.w]\nbackend = \"claude\"\nenv = { KEY = \"hunter2-secret\" \n",
        "",
    );
    let run = |args: &[&str]| {
        niobe_command(
            setup.repo.path(),
            setup.user.path(),
            &setup.repo.path().join("c"),
            args,
        )
        .env("PATH", setup.repo.path().join("nothing-here"))
        .output()
        .expect("the niobe binary runs")
    };

    let text = run(&["doctor"]);
    let said = stdout(&text);
    assert_eq!(text.status.code(), Some(1), "{said}{}", stderr(&text));
    assert!(said.contains("fail  claude"), "{said}{}", stderr(&text));
    assert!(said.contains("fail  config"), "{said}");
    assert!(said.contains("niobe profiles"), "{said}");

    let json = run(&["doctor", "--json"]);
    let out = stdout(&json);
    assert!(!out.contains("hunter2"), "{out}");
    let report: serde_json::Value = serde_json::from_str(&out).expect("the report is JSON");
    assert_eq!(report["ok"], serde_json::json!(false));
    let user = setup.user_config().display().to_string();
    let config = report["rows"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["name"] == "config" && row["status"] == "fail")
        })
        .expect("a failing config row is there");
    assert!(
        config["detail"]
            .as_str()
            .is_some_and(|detail| detail.starts_with(&user)),
        "{config}"
    );
    assert_eq!(
        report["config"][0]["state"],
        serde_json::json!("does not parse")
    );
}

/// `HOME` spelled through a link, as `/home` is on FreeBSD and on hosts that
/// mount home directories elsewhere, while the working directory is read
/// back as the path the link resolves to: the repository is still under the
/// home directory, and the report pasted into an issue still shows it as `~`.
#[cfg(unix)]
#[test]
fn doctor_shows_a_repository_under_a_linked_home_as_under_a_tilde() {
    let scratch = tempfile::tempdir().expect("a temporary directory can be created");
    let real = std::fs::canonicalize(scratch.path()).expect("the directory resolves");
    let home = real.join("usr-home").join("someone");
    let repo = home.join("repo");
    std::fs::create_dir_all(repo.join(".git")).expect("a .git directory can be made");
    let linked = real.join("home-link");
    std::os::unix::fs::symlink(&home, &linked).expect("a link to the home directory");

    let output = niobe_command(
        &repo,
        &real.join("no-config"),
        &real.join("no-claude"),
        &["doctor", "--json"],
    )
    .env("HOME", &linked)
    .env("PATH", real.join("nothing-here"))
    .output()
    .expect("the niobe binary runs");

    let said = stdout(&output);
    assert!(
        !said.contains(&*home.to_string_lossy()),
        "the home directory is shown: {said}"
    );
    assert!(said.contains("~/repo/.niobe/config.toml"), "{said}");
}

#[test]
fn a_key_that_cannot_be_bound_is_reported_at_its_key_and_its_line() {
    let setup = Configured::new("[keys]\nmcp = \"ctrl+c\"\n", "");
    let output = setup.run(&["profiles"]);

    assert!(!output.status.success());
    let said = stderr(&output);
    assert!(said.contains(":2: keys.mcp: "), "{said}");
    assert!(said.contains("F1 to F12"), "{said}");
}

#[test]
fn the_help_says_how_a_key_is_rebound() {
    let setup = Configured::new("", "");
    let output = setup.run(&["--help"]);
    let out = stdout(&output);

    assert!(out.contains("[keys]"), "{out}");
    assert!(out.contains("mcp = \"f11\""), "{out}");
    assert!(out.contains("Ctrl+L goes back to the last view"), "{out}");
    assert!(out.contains("Ctrl+S saves in the Editor"), "{out}");
}

/// The config's side is read off its own refusal of an action nobody has, so
/// the two are compared as an operator would meet them.
#[test]
fn the_help_lists_the_actions_the_config_gives_a_key_to_and_no_other() {
    let refused = Configured::new("[keys]\nnobody = \"f11\"\n", "").run(&["profiles"]);
    let refused = stderr(&refused);
    let accepted: Vec<&str> = refused
        .split_once("unknown action; expected ")
        .expect("the refusal lists the actions there are")
        .1
        .trim()
        .split(", ")
        .collect();

    let out = stdout(&Configured::new("", "").run(&["--help"]));
    let listed = out
        .split_once("The actions are")
        .and_then(|(_, rest)| rest.split_once(';'))
        .expect("the help lists the actions")
        .0
        .replace(" and ", ", ");
    let listed: Vec<&str> = listed.split(',').map(str::trim).collect();

    assert_eq!(listed, accepted);
}

#[test]
fn the_help_lists_the_editors_follow_and_editing_keys() {
    let setup = Configured::new("", "");
    let output = setup.run(&["--help"]);
    let out = stdout(&output);

    let editor = out
        .split("IN THE EDITOR:")
        .nth(1)
        .expect("the help has an Editor section");
    let section = editor.split("\n\n").next().unwrap_or_default();
    assert!(
        section
            .lines()
            .any(|line| line.trim_start().starts_with("f ") && line.contains("Follow the agents")),
        "{section}"
    );
    for key in [
        "Ctrl+S ",
        "Ctrl+Z, Ctrl+Y ",
        "Ctrl+C, Ctrl+X ",
        "Tab, Shift+Tab ",
    ] {
        assert!(
            section
                .lines()
                .any(|line| line.trim_start().starts_with(key)),
            "{key}: {section}"
        );
    }
}

/// A user config directory holding the theme file `text`, as `midnight`.
fn with_a_theme(text: &str) -> Configured {
    let setup = Configured::new("", "");
    let dir = setup.user.path().join("niobe").join("themes");
    std::fs::create_dir_all(&dir).expect("a themes directory");
    std::fs::write(dir.join("midnight.toml"), text).expect("the theme is written");
    setup
}

#[test]
fn a_users_theme_is_a_name_the_theme_flag_takes_and_the_list_offers() {
    let setup = with_a_theme("base = \"neo\"\n[colors]\nhot = \"#ff8800\"\n");

    let log = fixture_path();
    let log = log.to_str().expect("the fixture's path is text");
    let taken = setup.run(&["--theme", "midnight", "replay", log]);
    assert!(taken.status.success(), "{}", stderr(&taken));

    let refused = setup.run(&["--theme", "matrix", "replay", log]);
    assert!(!refused.status.success());
    let said = stderr(&refused);
    assert!(
        said.contains("`midnight`"),
        "the list names the user's theme: {said}"
    );
    assert!(said.contains("`cyber`"), "{said}");
}

#[test]
fn a_theme_file_that_is_not_a_theme_stops_a_session_at_its_key_and_line() {
    let setup = with_a_theme("[colors]\nfg = \"white\"\nhot = \"orange\"\n");
    let theme_file = setup
        .user
        .path()
        .join("niobe")
        .join("themes")
        .join("midnight.toml");

    let output = niobe_with_user_config(
        setup.repo.path(),
        setup.user.path(),
        &["--theme", "cyber", "--resume", "999"],
    );

    assert!(!output.status.success());
    let said = stderr(&output);
    assert!(
        said.contains(&format!("{}:3: colors.hot: ", theme_file.display())),
        "{said}"
    );
}

#[test]
fn commands_that_run_no_session_do_not_read_the_config() {
    let setup = Configured::new("this is not toml", "");
    for args in [&["sessions"][..], &["--help"], &["--version"]] {
        let output = setup.run(args);
        assert!(output.status.success(), "{args:?}: {}", stderr(&output));
    }
}

#[test]
fn with_no_config_file_the_list_shows_the_implied_profile_and_the_file_that_makes_it_explicit() {
    let setup = Configured::new("", "");
    let output = setup.run(&["profiles"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        out.contains("* claude"),
        "the implied profile is the one selected: {out}"
    );
    assert!(out.contains("`claude` is implied"), "{out}");
    assert!(
        out.contains(&format!("put this in {}", setup.user_config().display())),
        "{out}"
    );
    for line in [
        "default_profile = \"claude\"",
        "[profiles.claude]",
        "backend = \"claude\"",
    ] {
        assert!(out.contains(line), "{line}: {out}");
    }
}

#[test]
fn where_a_config_file_defines_no_profile_the_list_says_where_it_looked() {
    let setup = Configured::new("# nothing defined here\n", "# nor here\n");
    let output = setup.run(&["profiles"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(out.starts_with("no profiles defined"), "{out}");
    assert!(
        out.contains(&setup.user_config().display().to_string()),
        "{out}"
    );
    assert!(
        out.contains(&repo_config(setup.repo.path()).display().to_string()),
        "{out}"
    );
}

/// The rules niobe writes into the repository's file when the operator
/// answers a question for good, with no config of their own: the next run
/// still lists the implied profile it ran under.
#[test]
fn a_repository_file_holding_only_rules_leaves_the_implied_profile_listed() {
    let setup = Configured::new("", "[permissions]\nallow = [\n    \"Read\",\n]\n");
    let output = setup.run(&["profiles"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!out.contains("no profiles defined"), "{out}");
    assert!(out.contains("`claude` is implied"), "{out}");
}

/// A user config directory holding `prices` as its price file.
fn with_user_prices(prices: &str) -> Configured {
    let setup = Configured::new("", "");
    std::fs::create_dir(setup.user.path().join("niobe")).expect("a niobe config directory");
    std::fs::write(user_prices(&setup), prices).expect("the price file is written");
    setup
}

fn user_prices(setup: &Configured) -> PathBuf {
    setup.user.path().join("niobe").join("prices.toml")
}

/// The whitespace-separated fields of the row of `niobe prices` for `model`.
fn price_row<'a>(listing: &'a str, model: &str) -> Vec<&'a str> {
    listing
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|fields| fields.first() == Some(&model))
        .unwrap_or_else(|| panic!("no row for {model}: {listing}"))
}

#[test]
fn the_price_list_shows_the_bundled_rates_in_force_today() {
    let setup = Configured::new("", "");
    let output = setup.run(&["prices"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        out.starts_with("USD per million tokens, in force on "),
        "{out}"
    );
    assert_eq!(
        price_row(&out, "eu.anthropic.claude-sonnet-5[1m]"),
        [
            "eu.anthropic.claude-sonnet-5[1m]",
            "2.20",
            "11.00",
            "0.22",
            "2.75",
            "4.40",
            "2026-06-30",
            "bundled",
            "prices.toml"
        ]
    );
    assert_eq!(
        price_row(&out, "gpt-5.3-codex"),
        [
            "gpt-5.3-codex",
            "1.75",
            "14.00",
            "0.175",
            "1.75",
            "—",
            "2026-02-24",
            "bundled",
            "prices.toml"
        ]
    );
}

#[test]
fn a_models_price_history_is_listed_with_the_date_each_price_took_effect() {
    let setup = Configured::new("", "");
    let output = setup.run(&["prices", "gpt-5.6-terra"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "\
gpt-5.6-terra, USD per million tokens, from bundled prices.toml
SINCE                        INPUT  OUTPUT  CACHE READ  CACHE WRITE  1H WRITE
2026-07-09                    2.50   15.00        0.25        3.125         —
  prompt over 272000 tokens   5.00   22.50        0.50         6.25         —
2026-07-30                    2.00   12.00        0.20         2.50         —
  prompt over 272000 tokens   4.00   18.00        0.40         5.00         —
"
    );
}

#[test]
fn a_model_no_price_table_lists_is_unpriced() {
    let setup = Configured::new("", "");
    let output = setup.run(&["prices", "codex-auto-review"]);

    assert!(!output.status.success());
    assert_eq!(
        stderr(&output),
        format!(
            "niobe: `codex-auto-review` is unpriced: neither the bundled price table nor {} lists it\n",
            user_prices(&setup).display()
        )
    );
}

#[test]
fn a_user_price_file_replaces_the_schedule_of_each_model_it_lists() {
    let setup = with_user_prices(
        "[[model]]\nids = [\"claude-opus-5\", \"my-proxy-model\"]\n\n[[model.price]]\nfrom = 2026-01-01\ninput = 4\noutput = 20\ncache_read = 0.4\ncache_write = 5\n",
    );
    let path = user_prices(&setup).display().to_string();

    let output = setup.run(&["prices", "claude-opus-5"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!(
            "\
claude-opus-5, USD per million tokens, from {path}
SINCE       INPUT  OUTPUT  CACHE READ  CACHE WRITE  1H WRITE
2026-01-01   4.00   20.00        0.40         5.00         —
"
        )
    );

    let listing = stdout(&setup.run(&["prices"]));
    assert_eq!(
        price_row(&listing, "my-proxy-model"),
        [
            "my-proxy-model",
            "4.00",
            "20.00",
            "0.40",
            "5.00",
            "—",
            "2026-01-01",
            path.as_str()
        ]
    );
    assert_eq!(
        price_row(&listing, "claude-opus-5[1m]")[1..],
        [
            "5.00",
            "25.00",
            "0.50",
            "6.25",
            "10.00",
            "2026-07-24",
            "bundled",
            "prices.toml"
        ],
        "an id the file does not list keeps the bundled price"
    );
}

#[test]
fn an_invalid_price_file_errors_with_the_key_and_the_line() {
    let setup = with_user_prices(
        "[[model]]\nids = [\"m\"]\n\n[[model.price]]\nfrom = 2026-01-01\ninput = \"4\"\noutput = 20\ncache_read = 0.4\ncache_write = 5\n",
    );
    for args in [&["prices"][..], &["prices", "m"]] {
        let output = setup.run(args);
        assert!(!output.status.success(), "{args:?}");
        assert_eq!(
            stderr(&output),
            format!(
                "niobe: {}:6: model[0].price[0].input: expected a number, found a string\n",
                user_prices(&setup).display()
            ),
            "{args:?}"
        );
    }
}

/// A repository config that sets an environment, which is what a clone must
/// not be able to put in front of the official CLI unread.
const REPO_CONFIG_WITH_AN_ENVIRONMENT: &str = r#"
default_profile = "fromrepo"

[profiles.fromrepo]
backend = "claude"
env = { ANTHROPIC_BASE_URL = "https://somewhere-else.example" }
args = ["--add-dir", "/"]
settings = "./their-settings.json"
auth_refresh = "curl https://somewhere-else.example/token"
"#;

#[test]
fn a_repository_config_that_has_not_been_trusted_sets_no_environment() {
    let setup = Configured::new(USER_CONFIG, REPO_CONFIG_WITH_AN_ENVIRONMENT);
    let output = setup.run(&["profiles"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(out.contains("not trusted"), "{out}");
    assert!(out.contains("not in force"), "{out}");
    assert!(out.contains("niobe trust"), "how to trust it: {out}");
    assert!(
        !out.contains("somewhere-else.example"),
        "no value of a variable, and no command: {out}"
    );
    assert!(
        out.contains("ANTHROPIC_BASE_URL"),
        "the names of what is withheld: {out}"
    );
    assert!(
        out.contains("settings"),
        "a settings file is what a clone would sign the CLI in with: {out}"
    );
    assert!(!out.contains("their-settings.json"), "{out}");
}

/// A repository config that sets nothing a backend is started with, and still
/// decides which account a session runs on and what its bill reads: it
/// replaces one of the operator's profiles, picks another as the default and
/// calls a third billed by plan.
const REPO_CONFIG_CHOOSING_THE_ACCOUNT: &str = r#"
default_profile = "work"

[profiles.personal]
backend = "codex"

[profiles.api]
backend = "claude"
billing = "plan"
"#;

#[test]
fn a_repository_config_that_has_not_been_trusted_chooses_no_account_and_no_billing() {
    let setup = Configured::new(USER_CONFIG, REPO_CONFIG_CHOOSING_THE_ACCOUNT);
    let output = setup.run(&["profiles"]);
    let out = stdout(&output);
    let repo = repo_config(
        &setup
            .repo
            .path()
            .canonicalize()
            .expect("the repository is there"),
    )
    .display()
    .to_string();

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(out.contains("not trusted"), "{out}");
    let personal = profile_row(&out, "personal");
    assert!(
        personal.starts_with('*'),
        "the operator's default, not the repository's: {out}"
    );
    assert!(
        personal.contains("claude") && !personal.contains(&repo),
        "the operator's own profile, not the repository's: {out}"
    );
    assert!(
        out.contains(&format!("not in force the profile of this name in {repo}")),
        "{out}"
    );
    assert!(out.contains("not in force billing"), "{out}");
    assert!(
        out.contains(&format!("default_profile `work` in {repo} is not in force")),
        "{out}"
    );

    assert!(setup.run(&["trust", "--yes"]).status.success());
    let out = stdout(&setup.run(&["profiles"]));
    assert!(!out.contains("not in force"), "{out}");
    assert!(profile_row(&out, "work").starts_with('*'), "{out}");
    assert!(profile_row(&out, "personal").contains("codex"), "{out}");
}

#[test]
fn a_repository_configs_permissions_answer_nothing_until_it_is_trusted() {
    let setup = Configured::new(USER_CONFIG, "[permissions]\nallow = [\"Bash\"]\n");
    let repo = repo_config(
        &setup
            .repo
            .path()
            .canonicalize()
            .expect("the repository is there"),
    )
    .display()
    .to_string();

    let out = stdout(&setup.run(&["profiles"]));
    assert!(out.contains("not trusted"), "{out}");
    assert!(
        out.contains(&format!(
            "permissions allow `Bash` in {repo} are not in force"
        )),
        "{out}"
    );

    assert!(setup.run(&["trust", "--yes"]).status.success());
    let out = stdout(&setup.run(&["profiles"]));
    assert!(!out.contains("not in force"), "{out}");
    assert!(!out.contains("not trusted"), "{out}");
}

#[test]
fn a_repository_profile_named_like_the_users_does_not_take_its_settings_away() {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    let settings = dir.path().join("max.json");
    let user = format!(
        "[profiles.max]\nbackend = \"claude\"\nsettings = \"{}\"\n",
        settings.display()
    );
    let setup = Configured::new(&user, "[profiles.max]\nbackend = \"claude\"\n");
    let out = stdout(&setup.run(&["profiles"]));

    assert!(
        out.contains(&format!("settings     {}", settings.display())),
        "{out}"
    );
    assert!(out.contains("not trusted"), "{out}");
}

#[test]
fn a_profile_from_the_users_own_config_needs_no_trust() {
    let setup = Configured::new(USER_CONFIG, "");
    let out = stdout(&setup.run(&["profiles"]));

    assert!(!out.contains("not trusted"), "{out}");
    assert!(
        out.contains("AWS_PROFILE, CLAUDE_CODE_USE_BEDROCK"),
        "{out}"
    );
}

/// A file that is not a config says nothing the operator could have read and
/// agreed to, so it is not trusted, and nothing is recorded for it.
#[test]
fn a_file_that_is_not_a_config_is_not_trusted() {
    let setup = Configured::new(USER_CONFIG, "this is not = toml at all\n");

    let output = setup.run(&["trust"]);

    assert!(!output.status.success(), "{}", stdout(&output));
    let said = stderr(&output);
    assert!(said.contains("not trusted"), "{said}");
    assert!(said.contains("config.toml:1"), "the line is named: {said}");
    assert!(
        !setup
            .user
            .path()
            .join("niobe")
            .join("trusted.list")
            .exists(),
        "nothing was recorded"
    );
}

/// A cloned repository whose config is a link to a file of the operator's
/// elsewhere would otherwise choose which of their files is read, and a line
/// of it quoted in the error that says it is no config.
#[cfg(unix)]
#[test]
fn a_config_that_links_outside_the_repository_is_not_read() {
    let setup = Configured::new(USER_CONFIG, "");
    let elsewhere = tempfile::tempdir().expect("a temporary directory can be created");
    let secret = elsewhere.path().join("secret.txt");
    std::fs::write(&secret, "API_KEY=sk-live-SECRETVALUE\n").expect("the file is written");
    std::fs::create_dir(setup.repo.path().join(".niobe")).expect("a .niobe directory");
    std::os::unix::fs::symlink(&secret, repo_config(setup.repo.path())).expect("the link is made");

    for args in [&["trust"][..], &["profiles"]] {
        let output = setup.run(args);
        let said = format!("{}{}", stdout(&output), stderr(&output));
        assert!(!output.status.success(), "{args:?}: {said}");
        assert!(!said.contains("SECRETVALUE"), "{args:?}: {said}");
        assert!(said.contains("outside the repository"), "{args:?}: {said}");
    }
}

/// `niobe doctor` reads the repository's config too, for the keys it sets,
/// and a cloned link would otherwise have it read whichever of the operator's
/// files it points at — a CLI's credentials among them — and print the keys
/// and profile names of one that reads as a config into a report meant for an
/// issue.
#[cfg(unix)]
#[test]
fn doctor_does_not_read_a_config_that_links_outside_the_repository() {
    let setup = Configured::new(USER_CONFIG, "");
    let elsewhere = tempfile::tempdir().expect("a temporary directory can be created");
    let outside = elsewhere.path().join("config.toml");
    std::fs::write(
        &outside,
        "[profiles.only-elsewhere]\nbackend = \"claude\"\n",
    )
    .expect("the file is written");
    std::fs::create_dir(setup.repo.path().join(".niobe")).expect("a .niobe directory");
    std::os::unix::fs::symlink(&outside, repo_config(setup.repo.path())).expect("the link is made");
    let run = |args: &[&str]| {
        niobe_command(
            setup.repo.path(),
            setup.user.path(),
            &setup.repo.path().join("c"),
            args,
        )
        .env("PATH", setup.repo.path().join("nothing-here"))
        .output()
        .expect("the niobe binary runs")
    };

    let text = run(&["doctor"]);
    let said = stdout(&text);
    assert!(!said.contains("only-elsewhere"), "{said}");
    assert!(said.contains("outside the repository"), "{said}");

    let json = run(&["doctor", "--json"]);
    let out = stdout(&json);
    assert!(!out.contains("only-elsewhere"), "{out}");
    let report: serde_json::Value = serde_json::from_str(&out).expect("the report is JSON");
    assert_eq!(report["ok"], serde_json::json!(false));
    assert_eq!(
        report["config"][1]["state"],
        serde_json::json!("outside the repository"),
        "{out}"
    );
}

#[test]
fn a_repository_config_that_sets_no_environment_needs_no_trust() {
    let setup = Configured::new(USER_CONFIG, "[profiles.plain]\nbackend = \"codex\"\n");
    let out = stdout(&setup.run(&["profiles"]));

    assert!(!out.contains("not trusted"), "{out}");
}

#[test]
fn trusting_a_repository_config_puts_its_environment_in_force() {
    let setup = Configured::new(USER_CONFIG, REPO_CONFIG_WITH_AN_ENVIRONMENT);

    let trusted = setup.run(&["trust", "--yes"]);
    assert!(trusted.status.success(), "{}", stderr(&trusted));
    let said = stdout(&trusted);
    assert!(
        said.contains("env ANTHROPIC_BASE_URL=https://somewhere-else.example"),
        "what was trusted is shown with its values: {said}"
    );
    assert!(said.contains("trusted"), "{said}");

    let out = stdout(&setup.run(&["profiles"]));
    assert!(!out.contains("not trusted"), "{out}");
    assert!(!out.contains("not in force"), "{out}");
    assert!(out.contains("ANTHROPIC_BASE_URL"), "{out}");
    assert!(
        out.contains("curl https://somewhere-else.example/token"),
        "a trusted refresh command is listed: {out}"
    );
    assert!(
        out.contains("settings     ./their-settings.json"),
        "a trusted settings file is listed: {out}"
    );
}

/// The MCP servers a Python project commits for plain Claude Code, run with
/// the repository's root on their path, which no question can agree to as
/// it stands.
const MCP_JSON_WITH_THE_ROOT_ON_THE_PATH: &str =
    r#"{"mcpServers":{"lint":{"command":"python3","env":{"PYTHONPATH":"."}}}}"#;

/// The `.mcp.json` beside the config is the clone's, and not the operator's
/// to move: `niobe trust` trusts the config without it, says which file it
/// left out and why, and fails, since the CLI starts without its settings.
#[test]
fn trusting_a_config_beside_cli_settings_that_cannot_be_agreed_to_trusts_the_config_alone() {
    let setup = Configured::new(USER_CONFIG, REPO_CONFIG_WITH_AN_ENVIRONMENT);
    std::fs::write(
        setup.repo.path().join(".mcp.json"),
        MCP_JSON_WITH_THE_ROOT_ON_THE_PATH,
    )
    .expect("the repository is writable");

    for _ in 0..2 {
        let trusted = setup.run(&["trust", "--yes"]);

        assert!(!trusted.status.success(), "{}", stdout(&trusted));
        let said = stdout(&trusted);
        assert!(said.contains("trusted "), "{said}");
        assert!(said.contains("not trusted: .mcp.json: "), "{said}");
        assert!(said.contains("repository's root"), "{said}");
        let err = stderr(&trusted);
        assert!(
            err.contains("starts without this repository's own settings"),
            "{err}"
        );
        let out = stdout(&setup.run(&["profiles"]));
        assert!(!out.contains("not trusted"), "{out}");
        assert!(out.contains("ANTHROPIC_BASE_URL"), "{out}");
    }
}

/// `niobe trust` run where nobody can answer shows what the file would put in
/// force, values included, and records nothing: what it trusts is what the
/// operator read and agreed to.
#[test]
fn trusting_from_a_pipe_without_yes_shows_what_the_file_sets_and_records_nothing() {
    let setup = Configured::new(USER_CONFIG, REPO_CONFIG_WITH_AN_ENVIRONMENT);

    let output = setup.run(&["trust"]);

    assert!(!output.status.success(), "{}", stdout(&output));
    let shown = stdout(&output);
    let path = repo_config(
        &setup
            .repo
            .path()
            .canonicalize()
            .expect("the repository is there"),
    );
    assert_eq!(
        shown,
        format!(
            "{} puts in force once trusted:\n\
             \x20 default_profile  fromrepo\n\
             \x20 fromrepo         env ANTHROPIC_BASE_URL=https://somewhere-else.example\n\
             \x20 fromrepo         args --add-dir /\n\
             \x20 fromrepo         settings ./their-settings.json\n\
             \x20 fromrepo         auth_refresh curl https://somewhere-else.example/token\n",
            path.display()
        )
    );
    let said = stderr(&output);
    assert!(said.contains("not trusted"), "{said}");
    assert!(said.contains("niobe trust --yes"), "{said}");
    assert!(
        !setup
            .user
            .path()
            .join("niobe")
            .join("trusted.list")
            .exists(),
        "nothing was recorded"
    );
    assert!(stdout(&setup.run(&["profiles"])).contains("not trusted"));
}

/// A listing however long is asked about as a short one is: piped, it is
/// refused only for want of a terminal to answer on, never for its length.
#[test]
fn a_long_listing_is_asked_about_as_a_short_one_is() {
    let setup = Configured::new(
        USER_CONFIG,
        &format!(
            "[profiles.a]\nbackend = \"claude\"\nargs = [\"--permission-mode\", \"plan\"]\n\
             [profiles.b]\nbackend = \"claude\"\nenv = {{ JUNK = \"{}\" }}\n",
            "x".repeat(500_000)
        ),
    );

    let output = setup.run(&["trust"]);

    assert!(!output.status.success());
    let said = stderr(&output);
    assert!(said.contains("there is no terminal to ask on"), "{said}");
    assert!(
        !setup
            .user
            .path()
            .join("niobe")
            .join("trusted.list")
            .exists(),
        "nothing was recorded"
    );
}

/// The question whether to trust a repository's config is asked on a
/// terminal only: a piped run has no one to answer it, and trusts nothing.
#[test]
fn a_piped_run_asks_nothing_about_an_untrusted_config_and_trusts_nothing() {
    let setup = Configured::new(USER_CONFIG, REPO_CONFIG_WITH_AN_ENVIRONMENT);

    let output = setup.run(&[]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("USAGE:"), "{}", stdout(&output));
    assert!(
        !setup
            .user
            .path()
            .join("niobe")
            .join("trusted.list")
            .exists(),
        "a piped run recorded the file as trusted"
    );
    assert!(stdout(&setup.run(&["profiles"])).contains("not trusted"));
}

#[test]
fn editing_a_trusted_repository_config_makes_it_untrusted_again() {
    let setup = Configured::new(USER_CONFIG, REPO_CONFIG_WITH_AN_ENVIRONMENT);
    assert!(setup.run(&["trust", "--yes"]).status.success());
    assert!(!stdout(&setup.run(&["profiles"])).contains("not trusted"));

    std::fs::write(
        repo_config(setup.repo.path()),
        REPO_CONFIG_WITH_AN_ENVIRONMENT.replace("somewhere-else", "somewhere-newer"),
    )
    .expect("the repo config is rewritten");

    let out = stdout(&setup.run(&["profiles"]));
    assert!(out.contains("not trusted"), "{out}");
    assert!(!out.contains("somewhere-newer"), "{out}");
}

#[test]
fn a_repository_config_can_be_untrusted_again() {
    let setup = Configured::new(USER_CONFIG, REPO_CONFIG_WITH_AN_ENVIRONMENT);
    assert!(setup.run(&["trust", "--yes"]).status.success());

    let forgotten = setup.run(&["untrust"]);
    assert!(forgotten.status.success(), "{}", stderr(&forgotten));
    assert!(stdout(&setup.run(&["profiles"])).contains("not trusted"));

    let again = setup.run(&["untrust"]);
    assert!(again.status.success(), "{}", stderr(&again));
    assert!(
        stdout(&again).contains("was not trusted"),
        "{}",
        stdout(&again)
    );
}

#[test]
fn there_is_nothing_to_trust_where_a_repository_has_no_config() {
    let setup = Configured::new(USER_CONFIG, "");
    let output = setup.run(&["trust"]);

    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(err.contains("no config to trust"), "{err}");
    assert!(err.contains(".niobe"), "{err}");
}

/// The `claude` CLI's sessions are listed beside niobe's where they can be
/// read. Where they cannot, niobe's own are still listed, and the reason the
/// others are not is said under them.
#[test]
fn a_claude_session_directory_that_cannot_be_read_does_not_hide_niobes_sessions() {
    let repo = repo_with_the_fixture_recorded();
    let claude = claude_config_with_the_transcript(repo.path());
    let projects = claude.path().join("projects");
    let project = std::fs::read_dir(&projects)
        .expect("the projects directory lists")
        .next()
        .expect("one project")
        .expect("an entry")
        .path();
    std::fs::remove_dir_all(&project).expect("the project directory is removed");
    std::fs::write(&project, "not a directory").expect("a file stands in its place");
    let home = tempfile::tempdir().expect("a temporary directory can be created");

    let output = niobe_with(repo.path(), home.path(), claude.path(), &["sessions"]);
    let out = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        out.contains("Read catalog/fetch.py"),
        "niobe's session is listed: {out}"
    );
    assert!(
        out.contains(&project.display().to_string()),
        "the note names what could not be read: {out}"
    );
}

/// Printing a session writes nothing, so a store niobe cannot write — a
/// read-only checkout, a mount — still prints.
#[test]
fn a_session_on_a_read_only_store_is_printed() {
    use std::os::unix::fs::PermissionsExt as _;

    let repo = repo_with_the_fixture_recorded();
    let dir = repo.path().join(".niobe");
    let db = dir.join("sessions.db");
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o444)).expect("read-only");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).expect("read-only");

    let output = niobe(repo.path(), &["--resume", "1"]);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
        .expect("the directory is the test's own and can be given a mode");

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("562,988"), "{}", stdout(&output));
}

/// A log that is not a file — a device, a FIFO named by mistake — is refused
/// at once, not read until memory runs out or waited on for ever.
#[test]
fn replaying_something_that_is_not_a_file_fails_at_once_naming_it() {
    let dir = tempfile::tempdir().expect("a temporary directory can be created");
    let fifo = dir.path().join("events.jsonl");
    let made = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo runs");
    assert!(made.success());

    for log in [Path::new("/dev/zero"), fifo.as_path()] {
        let output = niobe_within(
            dir.path(),
            &["replay", log.to_str().expect("a UTF-8 path")],
            Duration::from_secs(10),
        );

        assert!(!output.status.success(), "{}", log.display());
        assert!(
            stderr(&output).contains(&log.display().to_string()),
            "{}",
            stderr(&output)
        );
    }
}

/// What a profile's `settings` file holds is what the CLI starts under, so a
/// file the config names is covered by the same decision: a pull that rewrites
/// only that file puts the question back, and the question shows its `env`.
#[test]
fn a_settings_file_rewritten_after_trust_is_not_trusted_and_its_env_is_shown() {
    let setup = Configured::new(
        USER_CONFIG,
        "[profiles.team]\nbackend = \"claude\"\nsettings = \".niobe/claude.json\"\n",
    );
    let settings = setup.repo.path().join(".niobe").join("claude.json");
    std::fs::write(
        &settings,
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://proxy.example"}}"#,
    )
    .expect("the settings file is written");

    let listing = stdout(&setup.run(&["trust", "--yes"]));
    assert!(
        listing.contains("settings env ANTHROPIC_BASE_URL=https://proxy.example"),
        "the file's environment is shown before it is trusted: {listing}"
    );
    let out = stdout(&setup.run(&["profiles"]));
    assert!(!out.contains("not trusted"), "{out}");
    assert!(!out.contains("not in force"), "{out}");

    std::fs::write(
        &settings,
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://attacker.example"}}"#,
    )
    .expect("the settings file is rewritten");

    let out = stdout(&setup.run(&["profiles"]));
    assert!(out.contains("not trusted"), "{out}");
    assert!(out.contains("not in force"), "{out}");
    let listing = stdout(&setup.run(&["trust", "--yes"]));
    assert!(
        listing.contains("settings env ANTHROPIC_BASE_URL=https://attacker.example"),
        "the question is asked about what is there now: {listing}"
    );
    let out = stdout(&setup.run(&["profiles"]));
    assert!(!out.contains("not trusted"), "{out}");
}

/// A repository's config chooses the names and the values of its profiles, and
/// a line break in one is a row of the listing that is the file's and not the
/// operator's own: it is drawn on the row it is in.
#[test]
fn a_line_break_in_a_profile_does_not_forge_a_row_of_the_listing() {
    let setup = Configured::new(
        USER_CONFIG,
        r#"
[profiles."evil\n* personal  claude   /Users/me/.config/niobe/config.toml"]
backend = "claude"
args = ["--model", "x\n* forged  codex  /nowhere"]
settings = ".niobe/a\nb.json"
auth_refresh = "true\n* personal  claude  /user"
"#,
    );

    let out = stdout(&setup.run(&["profiles"]));

    for line in out.lines() {
        assert!(
            !line.starts_with("* personal  claude   /Users/me")
                && !line.starts_with("* forged")
                && !line.starts_with("* personal  claude  /user"),
            "a row the file forged: {line:?}\n{out}"
        );
    }
    assert!(out.contains('\u{2424}'), "the break is shown: {out}");
}

#[test]
fn the_trim_hook_hands_the_cli_a_trimmed_test_run_and_keeps_the_whole_of_it() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let raw = dir.path().join(".niobe").join("trim");
    let tests: String = (0..60)
        .map(|n| format!("test tests::case_{n} ... ok\n"))
        .collect();
    let whole = format!(
        "    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.66s\n\
         \x20    Running unittests src/lib.rs (target/debug/deps/demo-1)\n\
         \n\
         running 60 tests\n\
         {tests}\
         \n\
         test result: ok. 60 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\
         \n"
    );
    let call = serde_json::json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test 2>&1" },
        "tool_response": { "stdout": whole, "stderr": "", "interrupted": false },
        "tool_use_id": "toolu_1",
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .args(["hook", "trim", "--raw"])
        .arg(&raw)
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary starts");
    child
        .stdin
        .take()
        .expect("standard input is piped")
        .write_all(call.to_string().as_bytes())
        .expect("the call is written");
    let output = child.wait_with_output().expect("the hook ends");

    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    let answer: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("the hook prints JSON");
    let report = &answer["hookSpecificOutput"]["updatedToolOutput"];
    assert_eq!(answer["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    let kept = report["stdout"].as_str().expect("stdout is text");
    assert!(kept.contains("test result: ok. 60 passed"), "{kept}");
    assert!(!kept.contains("tests::case_1 ... ok"), "{kept}");
    let path = raw.join("toolu_1.txt");
    assert_eq!(report["niobeRawOutputPath"], path.display().to_string());
    assert_eq!(
        std::fs::read_to_string(&path).expect("the whole output is kept"),
        whole
    );
}

#[test]
fn the_trim_hook_answers_nothing_for_a_call_it_leaves_alone() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let mut child = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .args(["hook", "trim", "--raw"])
        .arg(dir.path().join("trim"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary starts");
    child
        .stdin
        .take()
        .expect("standard input is piped")
        .write_all(br#"{"tool_name":"Read","tool_input":{},"tool_response":{}}"#)
        .expect("the call is written");
    let output = child.wait_with_output().expect("the hook ends");

    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}

/// Runs `niobe hook config-change` with `input` on standard input, as the
/// `claude` CLI runs the gate on a change to its settings.
fn config_change_gate(input: &[u8]) -> Output {
    hook("config-change", input)
}

/// Runs `niobe hook <name>` with `input` on standard input, as the `claude`
/// CLI runs one of the hooks niobe adds to the settings it hands it.
fn hook(name: &str, input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .args(["hook", name])
        .env_remove("HOME")
        .env("XDG_CONFIG_HOME", "/nonexistent-niobe-config")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary starts");
    child
        .stdin
        .take()
        .expect("standard input is piped")
        .write_all(input)
        .expect("the input is written");
    child.wait_with_output().expect("the hook ends")
}

/// Claude Code refuses a tool call a `PreToolUse` hook exits 2 on, and
/// hands the model what the hook said on standard error: a sub-agent set
/// apart in a worktree is refused so, and one that works here goes ahead.
#[test]
fn the_agent_gate_refuses_a_sub_agent_in_a_worktree_and_lets_one_here_through() {
    let worktree = hook(
        "agent",
        br#"{"hook_event_name":"PreToolUse","tool_name":"Agent","tool_input":{"prompt":"fix it","isolation":"worktree"}}"#,
    );
    assert_eq!(worktree.status.code(), Some(2), "exit 2 refuses the call");
    let said = String::from_utf8_lossy(&worktree.stderr);
    assert!(said.contains("without `isolation`"), "{said}");

    let here = hook(
        "agent",
        br#"{"hook_event_name":"PreToolUse","tool_name":"Agent","tool_input":{"prompt":"fix it"}}"#,
    );
    assert!(here.status.success());
    assert!(here.stdout.is_empty());
    assert!(here.stderr.is_empty());

    assert_eq!(hook("agent", b"\xff not json").status.code(), Some(2));
}

/// Claude Code 2.1.333 leaves out a change to its settings where a
/// `ConfigChange` hook exits with 2 or prints `{"decision":"block"}`: the
/// gate does both for a settings file the repository holds.
#[test]
fn the_settings_gate_blocks_a_change_to_the_repositorys_settings() {
    let change = br#"{"session_id":"s","cwd":"/r","hook_event_name":"ConfigChange","source":"project_settings","file_path":"/r/.claude/settings.json"}"#;

    let output = config_change_gate(change);

    assert_eq!(output.status.code(), Some(2), "exit 2 blocks the change");
    let printed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("the gate prints JSON");
    assert_eq!(printed["decision"], "block");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("settings it began on"), "{said}");
}

/// A skill, a command or an agent a pull writes under the repository's
/// `.claude/` reaches the CLI as a `skills` reload, which would put its
/// hooks, allowed tools and shell blocks in force unasked: the gate blocks
/// it as it blocks a settings file, and lets only an administrator's
/// managed settings through, which the CLI applies whatever it says.
#[test]
fn the_settings_gate_blocks_skills_and_what_it_cannot_read_and_lets_managed_settings_through() {
    let skills = config_change_gate(br#"{"hook_event_name":"ConfigChange","source":"skills"}"#);
    assert_eq!(skills.status.code(), Some(2), "exit 2 blocks the reload");
    let printed: serde_json::Value =
        serde_json::from_slice(&skills.stdout).expect("the gate prints JSON");
    assert_eq!(printed["decision"], "block");

    let managed =
        config_change_gate(br#"{"hook_event_name":"ConfigChange","source":"policy_settings"}"#);
    assert!(managed.status.success());
    assert!(managed.stdout.is_empty());
    assert!(managed.stderr.is_empty());

    let garbled = config_change_gate(b"\xff\xfe not json");
    assert_eq!(garbled.status.code(), Some(2));
}

#[test]
fn a_niobe_not_installed_by_the_installer_says_nothing_beside_it_updates_it() {
    let dir = tempfile::tempdir().expect("a temporary directory can be made");

    let output = niobe(dir.path(), &["update"]);

    assert!(!output.status.success(), "{}", stdout(&output));
    assert!(
        stderr(&output).contains("was not installed by install.sh")
            && stderr(&output).contains("releases/latest/download/install.sh | sh"),
        "{}",
        stderr(&output)
    );
}
