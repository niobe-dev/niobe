// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! `niobe` started as the trampoline the Terminal view's shell runs
//! through: on a terminal the test opens, it becomes the shell, which has
//! the terminal as its standard input and output and as its controlling
//! terminal, in a session of its own.

#![cfg(unix)]

use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rustix::pty::OpenptFlags;

/// Long enough for a just-built binary's first start on a machine whose
/// security agent looks at each, which has been seen to take seconds.
const PATIENCE: Duration = Duration::from_secs(60);

#[test]
fn the_trampoline_becomes_a_shell_that_owns_the_terminal_it_was_named() {
    let master =
        rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("a pty can be opened");
    rustix::pty::grantpt(&master).expect("the other end can be granted");
    rustix::pty::unlockpt(&master).expect("the other end can be unlocked");
    rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC)
        .expect("the master can be closed on exec");
    let name = rustix::pty::ptsname(&master, Vec::new()).expect("the other end has a name");
    let home = tempfile::tempdir().expect("a home for the shell");

    let mut shell = Command::new(env!("CARGO_BIN_EXE_niobe"))
        .arg("/bin/sh")
        .env_clear()
        .env("NIOBE_PTY", OsStr::from_bytes(name.as_bytes()))
        .env("HOME", home.path())
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("niobe starts");

    let mut master = File::from(master);
    let mut reader = master.try_clone().expect("the master can be read apart");
    let (read, said) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(n) = reader.read(&mut buffer) {
            if n == 0 || read.send(buffer[..n].to_vec()).is_err() {
                return;
            }
        }
    });
    master
        .write_all(
            // Each word split by quotes the shell takes out, so that the
            // terminal echoing the line back is not taken for its answer.
            b"tty; exec 3</dev/tty && echo CONTROL''LING; \
              [ \"$(ps -o pgid= -p $$ | tr -d ' ')\" = \"$$\" ] && echo LEA''DER; exit 7\n",
        )
        .expect("the shell can be typed to");

    let mut seen = Vec::new();
    let deadline = Instant::now() + PATIENCE;
    let text = loop {
        let text = String::from_utf8_lossy(&seen).into_owned();
        if text.contains("LEADER") || Instant::now() > deadline {
            break text;
        }
        if let Ok(bytes) = said.recv_timeout(Duration::from_millis(200)) {
            seen.extend(bytes);
        }
    };
    let status = shell.wait().expect("the shell ends");

    let tty = String::from_utf8_lossy(name.as_bytes()).into_owned();
    assert!(
        text.contains(&tty),
        "its standard input is the terminal: {text:?}"
    );
    assert!(
        text.contains("CONTROLLING"),
        "the terminal is its controlling one: {text:?}"
    );
    assert!(
        text.contains("LEADER"),
        "it leads a group of its own: {text:?}"
    );
    assert_eq!(
        status.code(),
        Some(7),
        "the trampoline is the shell, its status its own"
    );
}
