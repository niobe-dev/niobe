// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! `niobe` as the wrapper the `claude` CLI runs the agent's shell commands
//! through: the binary started as the CLI starts it — the wrapper's
//! variable set and the line to run as its one argument — and what it leaves
//! behind read back.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a failed expectation is the test failing"
)]

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The binary run as the wrapper, with `records` named for it to append to,
/// the line run in bash so that what `times` prints is bash's.
fn wrapped(records: &Path, line: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_niobe"))
        .arg(line)
        .env("NIOBE_MEASURE", records)
        .env("CLAUDE_CODE_SHELL", "bash")
        .env_remove("NIOBE_SHELL_PREFIX_BEFORE")
        .stdin(Stdio::null())
        .output()
        .expect("the binary runs")
}

/// A records file the session made: there and empty.
fn records_in(dir: &Path) -> std::path::PathBuf {
    let records = dir.join("commands");
    std::fs::write(&records, "").expect("the records file is made");
    records
}

/// The record lines `records` holds, each as its five numbers: the version,
/// the CPU time, the peak, the run and the wrapper's process id.
fn lines(records: &Path) -> Vec<[u64; 5]> {
    std::fs::read_to_string(records)
        .expect("the records file reads")
        .lines()
        .map(|line| {
            let fields: Vec<u64> = line
                .split(' ')
                .map(|field| field.parse().unwrap())
                .collect();
            fields.try_into().expect("a record holds five numbers")
        })
        .collect()
}

/// Seconds as bash's `times` writes them, `0m1.234s`.
fn seconds(time: &str) -> f64 {
    let (minutes, rest) = time.split_once('m').expect("minutes");
    let seconds = rest.trim_end_matches('s');
    minutes.parse::<f64>().unwrap() * 60.0 + seconds.parse::<f64>().unwrap()
}

#[test]
fn a_command_says_the_cpu_time_of_what_ended_under_it() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let records = records_in(dir.path());
    // The work is a grandchild that ends before the line does, which reading
    // the processes as they run would miss; `times` is bash's own account of
    // what its children took, read apart from the wrapper.
    let burn = "i=0; while [ $i -lt 400000 ]; do i=$((i+1)); done";
    let output = wrapped(
        &records,
        &format!("echo \"wrapper $PPID\"; bash -c '{burn}'; times"),
    );
    assert!(output.status.success(), "{output:?}");
    let printed = String::from_utf8(output.stdout).expect("times prints text");
    let children: Vec<&str> = printed
        .lines()
        .last()
        .expect("times prints the children's line")
        .split(' ')
        .collect();
    let by_bash = seconds(children[0]) + seconds(children[1]);
    assert!(by_bash > 0.1, "the burn took some time: {printed}");

    let recorded = lines(&records);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    let [version, cpu_us, peak, _wall, pid] = recorded[0];
    assert_eq!(version, 2);
    // Named by the wrapper, the parent of the shell the line ran in, which
    // every process of the command descends from.
    let wrapper = printed
        .lines()
        .find_map(|line| line.strip_prefix("wrapper "))
        .expect("the shell printed its parent");
    assert_eq!(pid.to_string(), wrapper);
    let cpu = cpu_us as f64 / 1e6;
    // At least what bash says its children took, since the wrapper's child is
    // bash and bash's own time is in it too; `times` rounds to milliseconds.
    assert!(
        cpu + 0.002 >= by_bash,
        "recorded {cpu}s, bash counted {by_bash}s"
    );
    assert!(
        cpu < by_bash + 1.0,
        "recorded {cpu}s, bash counted {by_bash}s"
    );
    assert!(
        peak > 1_000_000,
        "a shell holds more than a megabyte: {peak}"
    );
}

#[test]
fn a_command_leaves_with_its_own_exit_status() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let records = records_in(dir.path());
    let output = wrapped(&records, "echo out; echo err >&2; exit 3");
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(output.stdout, b"out\n");
    assert_eq!(output.stderr, b"err\n");
    assert_eq!(lines(&records).len(), 1, "a failed command is measured too");
}

#[test]
fn a_command_a_signal_ended_leaves_the_wrapper_ended_by_it() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let records = records_in(dir.path());
    let output = wrapped(&records, "kill -TERM $$; sleep 5");
    assert_eq!(output.status.signal(), Some(15), "{output:?}");
    assert_eq!(lines(&records).len(), 1);
}

#[test]
fn the_wrapper_outlives_a_signal_to_its_group_and_records_the_command() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let records = records_in(dir.path());
    // As the CLI ends a command: SIGTERM to the process group the wrapper
    // leads, which the shell is in.
    let started = dir.path().join("started");
    let mut child = Command::new(env!("CARGO_BIN_EXE_niobe"))
        // `exec`, so the process the signal ends is the shell itself: a bash
        // between two commands can outlive its group's SIGTERM and leave
        // with 143, which the wrapper passes on as it is.
        .arg(format!("touch '{}'; exec sleep 30", started.display()))
        .env("NIOBE_MEASURE", &records)
        .env("CLAUDE_CODE_SHELL", "bash")
        .process_group(0)
        .stdin(Stdio::null())
        .spawn()
        .expect("the binary runs");
    // The shell starts after the wrapper's handlers are in place, so a
    // signal sent once it has is one the wrapper has a handler for.
    let waited = Instant::now();
    while !started.exists() && waited.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let group = rustix::process::Pid::from_raw(child.id() as i32).expect("a pid");
    rustix::process::kill_process_group(group, rustix::process::Signal::TERM)
        .expect("the group is signalled");
    let status = child.wait().expect("the wrapper ends");
    assert_eq!(status.signal(), Some(15));
    assert_eq!(lines(&records).len(), 1, "the record was written first");
}

#[test]
fn a_signal_to_the_wrapper_alone_reaches_the_line_and_the_record_is_written() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let records = records_in(dir.path());
    // As the CLI ends a stdio MCP server, whose wrapper is in the CLI's own
    // process group: SIGINT to the pid it spawned, which is the wrapper, then
    // SIGTERM 100 ms later — never to a group.
    let pid_file = dir.path().join("pid");
    let mut child = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .arg(format!(
            "echo $$ > '{0}.part' && mv '{0}.part' '{0}'; exec sleep 300",
            pid_file.display()
        ))
        .env("NIOBE_MEASURE", &records)
        .env("CLAUDE_CODE_SHELL", "bash")
        .stdin(Stdio::null())
        .spawn()
        .expect("the binary runs");
    let waited = Instant::now();
    while !pid_file.exists() && waited.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let line: i32 = std::fs::read_to_string(&pid_file)
        .expect("the shell wrote its pid")
        .trim()
        .parse()
        .expect("a pid");
    let line = rustix::process::Pid::from_raw(line).expect("a pid");
    let wrapper = rustix::process::Pid::from_raw(child.id() as i32).expect("a pid");
    rustix::process::kill_process(wrapper, rustix::process::Signal::INT)
        .expect("the wrapper is signalled");
    std::thread::sleep(Duration::from_millis(100));
    let _ = rustix::process::kill_process(wrapper, rustix::process::Signal::TERM);

    let waited = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("the wrapper can be waited for") {
            break Some(status);
        }
        if waited.elapsed() > Duration::from_secs(2) {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let line_left = rustix::process::test_kill_process(line).is_ok();
    // Nothing this test started outlives it, whatever it found.
    let _ = rustix::process::kill_process(line, rustix::process::Signal::KILL);
    let _ = child.kill();
    let _ = child.wait();
    assert!(!line_left, "the line was left running");
    let status = status.expect("the wrapper ended with the line");
    assert_eq!(status.signal(), Some(2), "it left as the line did");
    assert_eq!(lines(&records).len(), 1, "the record was written first");
}

#[test]
fn the_line_runs_without_the_wrappers_own_variables() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let records = records_in(dir.path());
    let output = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .arg("echo ${NIOBE_MEASURE-none} ${NIOBE_SHELL_PREFIX_BEFORE-none} $KEPT")
        .env("NIOBE_MEASURE", &records)
        .env("CLAUDE_CODE_SHELL", "bash")
        .env("KEPT", "kept")
        .stdin(Stdio::null())
        .output()
        .expect("the binary runs");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "none none kept\n");
}

#[test]
fn the_line_is_handed_the_prefix_the_operator_had_and_never_the_wrapper() {
    // A `claude` the line starts reads the prefix: were it still the wrapper,
    // without the variable that makes `niobe` the wrapper, every command of
    // that `claude` would be run as `niobe "<line>"` and refused.
    let dir = tempfile::tempdir().expect("a scratch directory");
    let records = records_in(dir.path());
    let line = "echo ${CLAUDE_CODE_SHELL_PREFIX-none}";
    let niobe = env!("CARGO_BIN_EXE_niobe");
    let output = Command::new(niobe)
        .arg(line)
        .env("NIOBE_MEASURE", &records)
        .env("CLAUDE_CODE_SHELL", "bash")
        .env("CLAUDE_CODE_SHELL_PREFIX", niobe)
        .env_remove("NIOBE_SHELL_PREFIX_BEFORE")
        .stdin(Stdio::null())
        .output()
        .expect("the binary runs");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "none\n");

    let theirs = dir.path().join("theirs.sh");
    std::fs::write(&theirs, "#!/bin/sh\nexec /bin/sh -c \"$1\"\n").expect("the prefix is written");
    let mut permissions = std::fs::metadata(&theirs)
        .expect("it is there")
        .permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&theirs, permissions).expect("it is executable");
    let output = Command::new(niobe)
        .arg(line)
        .env("NIOBE_MEASURE", &records)
        .env("CLAUDE_CODE_SHELL_PREFIX", niobe)
        .env("NIOBE_SHELL_PREFIX_BEFORE", &theirs)
        .stdin(Stdio::null())
        .output()
        .expect("the binary runs");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{}\n", theirs.display())
    );
}

#[test]
fn the_operators_own_prefix_still_wraps_the_line() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let records = records_in(dir.path());
    let theirs = dir.path().join("theirs.sh");
    std::fs::write(
        &theirs,
        "#!/bin/sh\necho \"wrapped: $1\"\nexec /bin/sh -c \"$1\"\n",
    )
    .expect("the prefix is written");
    let mut permissions = std::fs::metadata(&theirs)
        .expect("it is there")
        .permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&theirs, permissions).expect("it is executable");
    let output = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .arg("echo hi")
        .env("NIOBE_MEASURE", &records)
        .env("NIOBE_SHELL_PREFIX_BEFORE", &theirs)
        .stdin(Stdio::null())
        .output()
        .expect("the binary runs");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "wrapped: echo hi\nhi\n"
    );
    assert_eq!(lines(&records).len(), 1);
}

#[test]
fn a_records_file_that_is_a_fifo_or_missing_holds_no_command_up() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let fifo = dir.path().join("fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo runs")
            .success(),
        "the FIFO is made"
    );
    let started = Instant::now();
    let output = wrapped(&fifo, "echo hi");
    assert!(output.status.success());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "nothing waited on a reader"
    );

    let missing = dir.path().join("missing");
    assert!(wrapped(&missing, "echo hi").status.success());
    assert!(
        !missing.exists(),
        "the wrapper makes no records file of its own"
    );
}

#[test]
fn niobe_with_the_variable_and_other_arguments_is_niobe() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let records = records_in(dir.path());
    let output = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .arg("--version")
        .arg("--version")
        .env("NIOBE_MEASURE", &records)
        .output()
        .expect("the binary runs");
    assert!(lines(&records).is_empty(), "{output:?}");
}

/// A test run whose output the CLI writes to a file is named, before it
/// starts, by a record of its own: the wrapper's process id, the file and
/// the command read out of the CLI's `eval`; the same run on a pipe, and a
/// command that is no build or test run, are not.
#[test]
fn a_test_run_written_to_a_file_is_named_for_its_output_to_be_followed() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let records = records_in(dir.path());
    let output = dir.path().join("run.output");
    // Quoted as the CLI quotes it, each quote in the command closed, escaped
    // and opened again.
    let line = |command: &str| {
        let quoted = command.replace('\'', "'\\''");
        format!("true && eval '{quoted}' < /dev/null")
    };
    let to_file = |command: &str| {
        let file = std::fs::File::create(&output).expect("the output file is made");
        Command::new(env!("CARGO_BIN_EXE_niobe"))
            .arg(line(command))
            .env("NIOBE_MEASURE", &records)
            .env("CLAUDE_CODE_SHELL", "bash")
            .env_remove("NIOBE_SHELL_PREFIX_BEFORE")
            .stdin(Stdio::null())
            .stdout(file)
            .status()
            .expect("the binary runs")
    };
    let run = "pytest --version >/dev/null 2>&1; echo 'test a ... ok'";
    assert!(to_file(run).success());
    assert!(to_file("echo not a test run").success());
    assert!(wrapped(&records, &line(run)).status.success());

    let written = std::fs::read_to_string(&records).expect("the records file reads");
    let started: Vec<&str> = written
        .lines()
        .filter(|line| line.starts_with("o "))
        .collect();
    assert_eq!(started.len(), 1, "{written}");
    let json: serde_json::Value =
        serde_json::from_str(&started[0][2..]).expect("the record is JSON");
    assert_eq!(json["command"], run);
    let named = std::path::PathBuf::from(json["output"].as_str().expect("a path"));
    assert_eq!(
        named.canonicalize().expect("the file named is there"),
        output.canonicalize().expect("the output file is there")
    );
    // The start record names the wrapper the record of its end names.
    let after = written
        .lines()
        .skip_while(|line| !line.starts_with("o "))
        .nth(1)
        .expect("the run's end follows its start");
    assert_eq!(
        after.split(' ').nth(4).map(str::to_owned),
        Some(json["pid"].to_string())
    );
}
