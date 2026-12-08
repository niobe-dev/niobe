// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What `niobe resources` prints: what the agent's work has taken from the
//! machine in the session it runs under, for the agent to read from its own
//! shell commands.
//!
//! The session's sampler writes its latest reading as JSON to a file the
//! `NIOBE_RESOURCES` variable names, which the CLI and every command it runs
//! inherit; this reads that file back and says it in words. Outside such a
//! session there is no file, and it says so.

use std::path::Path;
use std::time::{Duration, SystemTime};

use niobe_core::resources::{Reading, bytes, cpu_time, grown};

/// The most of the published file that is read; a reading is a few hundred
/// bytes, and the agent can put anything at the name.
const PUBLISHED_BYTES: u64 = 64 * 1024;

/// `reading` as the JSON the session publishes: every figure nobody could
/// read `null`, never `0`.
pub fn json(reading: &Reading, commands: u64, read_at: Option<u64>) -> String {
    let cpu = reading.cpu.as_ref();
    let memory = reading.memory.as_ref();
    serde_json::json!({
        "read_at": read_at,
        "cpu_seconds": cpu.map(|cpu| cpu.time.as_secs_f64()),
        "cpu_is_a_floor": cpu.map(|cpu| cpu.floor),
        "cpu_busy_share": cpu.and_then(|cpu| cpu.busy),
        "processors": std::thread::available_parallelism().ok().map(|cores| cores.get()),
        "memory_bytes": memory.map(|memory| memory.now),
        "memory_peak_bytes": memory.map(|memory| memory.peak),
        "processes": memory.map(|memory| memory.processes),
        "repository_grown_bytes": reading.disk.map(|disk| disk.grown),
        "commands_ended": commands,
    })
    .to_string()
}

/// The lines `niobe resources` prints for the reading published at `path`,
/// read at `now`; why it cannot where there is none to read.
pub fn lines(path: Option<&Path>, now: SystemTime) -> Result<Vec<String>, String> {
    let Some(path) = path else {
        return Err(format!(
            "no session to read: `niobe resources` reads the niobe session it runs under, \
             which names it in {}",
            crate::sampler::PUBLISHED_VAR
        ));
    };
    let held = niobe_config::read::up_to(path, PUBLISHED_BYTES)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let niobe_config::read::Held::Bytes(held) = held else {
        return Err(format!("{} holds no reading", path.display()));
    };
    let text =
        String::from_utf8(held).map_err(|_| format!("{} holds no reading", path.display()))?;
    let read: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| format!("{} holds no reading", path.display()))?;
    Ok(said(&read, now))
}

/// The reading `read` holds, in words.
fn said(read: &serde_json::Value, now: SystemTime) -> Vec<String> {
    let age = read["read_at"]
        .as_u64()
        .and_then(|at| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(at)))
        .and_then(|at| now.duration_since(at).ok())
        .map_or_else(String::new, |age| format!(", read {}s ago", age.as_secs()));
    let mut lines = vec![format!(
        "What the agent's work has taken from the machine this session{age}:"
    )];
    lines.push(format!("cpu      {}", cpu_said(read)));
    lines.push(format!("memory   {}", memory_said(read)));
    let disk = match read["repository_grown_bytes"].as_i64() {
        Some(by) => format!("the repository grew by {}", grown(by)),
        None => "— (the repository could not be measured)".to_owned(),
    };
    lines.push(format!("disk     {disk}"));
    if let Some(commands) = read["commands_ended"].as_u64() {
        lines.push(format!("commands {commands} shell commands ended"));
    }
    lines
}

fn cpu_said(read: &serde_json::Value) -> String {
    let Some(time) = read["cpu_seconds"]
        .as_f64()
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
    else {
        return "— (the processes could not be listed)".to_owned();
    };
    let floor = match read["cpu_is_a_floor"].as_bool() {
        Some(true) => "at least ",
        _ => "",
    };
    let time = cpu_time(time);
    let busy = read["cpu_busy_share"]
        .as_f64()
        .filter(|share| share.is_finite());
    let processors = read["processors"].as_u64();
    match (busy, processors) {
        (Some(share), Some(processors)) => format!(
            "{floor}{time} of CPU time; {} of the machine's {processors} processors in use now",
            percent(share)
        ),
        _ => format!("{floor}{time} of CPU time"),
    }
}

/// A share as a whole percent, which says `<1%` for some that rounds to none
/// and `>99%` for less than all that rounds to all, as the Usage pane does.
fn percent(share: f64) -> String {
    let rounded = (share * 100.0).round();
    if rounded < 1.0 && share > 0.0 {
        "<1%".to_owned()
    } else if rounded >= 100.0 && share < 1.0 {
        ">99%".to_owned()
    } else {
        format!("{rounded:.0}%")
    }
}

fn memory_said(read: &serde_json::Value) -> String {
    match (
        read["memory_bytes"].as_u64(),
        read["memory_peak_bytes"].as_u64(),
        read["processes"].as_u64(),
    ) {
        (Some(now), Some(peak), Some(processes)) => format!(
            "{} held now by {processes} processes; {} at most",
            bytes(now),
            bytes(peak)
        ),
        _ => "— (the processes could not be listed)".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use niobe_core::resources::{Cpu, Disk, Memory};

    fn reading() -> Reading {
        Reading {
            cpu: Some(Cpu {
                time: Duration::from_secs(252),
                busy: Some(0.35),
                floor: false,
            }),
            memory: Some(Memory {
                now: 1_234_000_000,
                peak: 3_400_000_000,
                processes: 4,
                machine: Some(16_000_000_000),
            }),
            disk: Some(Disk {
                grown: 2_100_000_000,
            }),
        }
    }

    fn read_back(reading: &Reading) -> Vec<String> {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let published: serde_json::Value =
            serde_json::from_str(&json(reading, 12, Some(997))).expect("the JSON reads");
        said(&published, at)
    }

    #[test]
    fn a_reading_reads_back_in_words() {
        let said = read_back(&reading());
        assert_eq!(
            said[0],
            "What the agent's work has taken from the machine this session, read 3s ago:"
        );
        assert!(said[1].starts_with("cpu      4m 12s of CPU time; 35% of the machine's "));
        assert_eq!(
            said[2],
            "memory   1.2 GB held now by 4 processes; 3.4 GB at most"
        );
        assert_eq!(said[3], "disk     the repository grew by +2.1 GB");
        assert_eq!(said[4], "commands 12 shell commands ended");
    }

    #[test]
    fn what_nobody_read_is_null_and_says_so_never_zero() {
        let published: serde_json::Value =
            serde_json::from_str(&json(&Reading::default(), 0, None)).expect("the JSON reads");
        for key in [
            "cpu_seconds",
            "memory_bytes",
            "repository_grown_bytes",
            "read_at",
        ] {
            assert!(published[key].is_null(), "{key}: {published}");
        }
        let said = read_back(&Reading::default());
        assert_eq!(said[1], "cpu      — (the processes could not be listed)");
        assert_eq!(said[3], "disk     — (the repository could not be measured)");
    }

    #[test]
    fn a_load_under_a_whole_percent_is_some_and_none_is_none() {
        let busy = |share| {
            let mut read = reading();
            read.cpu = read.cpu.map(|cpu| Cpu {
                busy: Some(share),
                ..cpu
            });
            read_back(&read)[1].clone()
        };
        assert!(
            busy(0.0004).contains("; <1% of the machine's"),
            "{}",
            busy(0.0004)
        );
        assert!(busy(0.0).contains("; 0% of the machine's"), "{}", busy(0.0));
        assert!(
            busy(0.996).contains("; >99% of the machine's"),
            "{}",
            busy(0.996)
        );
        assert!(
            busy(1.0).contains("; 100% of the machine's"),
            "{}",
            busy(1.0)
        );
    }

    #[test]
    fn a_floor_says_at_least() {
        let mut floor = reading();
        floor.cpu = floor.cpu.map(|cpu| Cpu { floor: true, ..cpu });
        assert!(read_back(&floor)[1].starts_with("cpu      at least 4m 12s"));
    }

    #[test]
    fn a_time_or_a_cpu_figure_past_what_a_duration_holds_reads_as_unknown() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let crafted = dir.path().join("reading.json");
        std::fs::write(
            &crafted,
            r#"{"read_at": 18446744073709551615, "cpu_seconds": 1e300}"#,
        )
        .expect("written");
        let said = lines(Some(&crafted), SystemTime::now()).expect("a reading");
        assert_eq!(
            said[0],
            "What the agent's work has taken from the machine this session:"
        );
        assert_eq!(said[1], "cpu      — (the processes could not be listed)");
    }

    #[test]
    fn outside_a_session_or_with_no_reading_it_says_why() {
        let none = lines(None, SystemTime::now()).expect_err("no session");
        assert!(none.contains("NIOBE_RESOURCES"), "{none}");
        let dir = tempfile::tempdir().expect("a scratch directory");
        let junk = dir.path().join("reading.json");
        std::fs::write(&junk, "not json").expect("written");
        let said = lines(Some(&junk), SystemTime::now()).expect_err("junk");
        assert!(said.contains("holds no reading"), "{said}");
        let missing = lines(Some(&dir.path().join("gone")), SystemTime::now());
        assert!(missing.expect_err("missing").contains("cannot read"));
    }
}
