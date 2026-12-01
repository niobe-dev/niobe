// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What the agent's work takes from the machine, read on a thread of its own
//! while the session runs, for the Usage pane and for the agent.
//!
//! The agent's work is the backend's process and every process descending
//! from it, by parent, and every process left in a process group one of them
//! led — so a command put in the background whose shell went first is still
//! counted while it runs — and none of the operator's own `!` commands.
//! Every two seconds `ps` lists the machine's processes, and the memory they
//! hold now is summed from it, and the CPU time those still running have
//! used. A process that ended takes its CPU time with it on macOS, so what
//! the shell commands that ended took comes from the records the wrapper
//! appends ([`crate::measure`]), which counts everything each command waited
//! for. The repository is walked for its size as the session starts and
//! again every half minute or more, never more often than twenty times as
//! long as the last walk took.
//!
//! Where the wrapper is not in front of the CLI — the config turned it off —
//! the CPU time is only what was seen running, and says it is a floor.
//!
//! The reading is handed to the shell when it differs from the last, and,
//! where the agent is told it can ask, written to [`Files::published`] for
//! `niobe resources` to print.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use niobe_core::resources::{Cpu, Disk, Memory, Reading};

use crate::measure::Measured;

/// How often the processes are listed.
const EVERY: Duration = Duration::from_secs(2);

/// The least time between two walks of the repository.
const WALK_EVERY: Duration = Duration::from_secs(30);

/// How many times as long as the last walk took the next waits at least, so
/// that a repository slow to walk is walked rarely rather than all the time.
const WALK_SPACING: u32 = 20;

/// The most entries a walk of the repository counts before it gives up and
/// the growth is not known: a walk past it takes long enough to be the
/// machine's work rather than a measurement of it.
const WALK_ENTRIES: usize = 2_000_000;

/// How long `ps` is given to list the processes before the reading goes
/// without it.
const PS_DEADLINE: Duration = Duration::from_secs(5);

/// The most of `ps`'s output that is read: a hundred thousand processes'
/// worth of lines.
const PS_BYTES: u64 = 8 * 1024 * 1024;

/// The most of the wrapper's records read in one look: a hundred thousand
/// commands.
const RECORD_BYTES: u64 = 4 * 1024 * 1024;

/// What the variable names that tells the agent where the reading is.
pub const PUBLISHED_VAR: &str = "NIOBE_RESOURCES";

/// The files a session's readings go through, in a directory of its own
/// under the system's temporary directory, readable by the operator alone,
/// and gone when the session ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    dir: PathBuf,
}

impl Files {
    /// Makes the directory for the process `pid`'s session under `temp`, and
    /// the empty file the wrapper appends to; `None` where it cannot be
    /// made, or where something is at its name that is not a directory of
    /// the operator's own that nobody else can reach.
    pub fn prepare(temp: &Path, pid: u32) -> Option<Self> {
        let dir = temp.join(format!("niobe-resources-{pid}"));
        private_dir(&dir).ok()?;
        let files = Self { dir };
        private_file(&files.records(), b"").ok()?;
        Some(files)
    }

    /// The file the wrapper appends each command's record to.
    pub fn records(&self) -> PathBuf {
        self.dir.join("commands")
    }

    /// The file the latest reading is written to, for `niobe resources`.
    pub fn published(&self) -> PathBuf {
        self.dir.join("reading.json")
    }
}

/// Makes `dir` readable by the operator alone, or finds it made so: a
/// directory already at the name — a process that had the same id, or a
/// name someone else put there first in a shared `/tmp` — is used only
/// where it is a directory, not a link, that the operator owns and nobody
/// else can reach.
#[cfg(unix)]
fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    let ours = meta.is_dir()
        && meta.uid() == rustix::process::geteuid().as_raw()
        && meta.permissions().mode() & 0o077 == 0;
    match ours {
        true => Ok(()),
        false => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "something else is at the name",
        )),
    }
}

#[cfg(not(unix))]
fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir(dir)
}

/// Writes `bytes` to `path` whole, readable by the operator alone: a file
/// at the name is replaced, and a link there is not followed.
fn private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(path)?, bytes)
}

/// The thread that reads what the agent's work takes, and what it has read.
///
/// Dropped, the thread is told to stop and the session's files are taken
/// away; nothing waits for it, since a walk or a `ps` in flight would hold
/// the quit up.
#[derive(Debug)]
pub struct Sampler {
    readings: Receiver<Reading>,
    stop: Option<Sender<()>>,
    files: Option<Files>,
}

impl Sampler {
    /// Starts reading the work of the backend processes `leaders` names —
    /// the first already in it, one more each time the backend is started
    /// again — and the repository at `root`.
    ///
    /// `files` is where the wrapper's records are and the reading is
    /// published; `measured` whether the wrapper is in front of the CLI, so
    /// that the records hold every command.
    pub fn start(
        root: PathBuf,
        leaders: Receiver<u32>,
        files: Option<Files>,
        measured: bool,
    ) -> Self {
        let (hand, readings) = channel();
        let (stop, stopped) = channel();
        let thread_files = files.clone();
        let started = std::thread::Builder::new()
            .name("resources".to_owned())
            .spawn(move || {
                let mut reader = Reader {
                    root,
                    leaders,
                    files: thread_files,
                    account: Account::new(cores(), measured, machine_memory()),
                    records_read: 0,
                    walk: Walk::default(),
                    last: None,
                };
                reader.keep_reading(&stopped, &hand);
            });
        Self {
            readings,
            // A thread that could not start reads nothing, and nothing waits
            // on it: the pane shows no rows.
            stop: started.ok().map(|_| stop),
            files,
        }
    }

    /// A sampler that reads nothing, for a session with no backend whose
    /// work there would be to read; `files` are taken away with it.
    pub fn idle(files: Option<Files>) -> Self {
        Self {
            readings: channel().1,
            stop: None,
            files,
        }
    }
}

impl niobe_tui::Resources for Sampler {
    fn read(&mut self) -> Option<Reading> {
        self.readings.try_iter().last()
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.stop = None;
        if let Some(files) = &self.files {
            let _ = std::fs::remove_dir_all(&files.dir);
        }
    }
}

/// How many processors the machine has, which a share of it is taken of.
fn cores() -> u32 {
    std::thread::available_parallelism()
        .map(|cores| u32::try_from(cores.get()).unwrap_or(u32::MAX))
        .unwrap_or(1)
}

/// What the thread holds between two readings.
struct Reader {
    root: PathBuf,
    leaders: Receiver<u32>,
    files: Option<Files>,
    account: Account,
    /// How far into the records file has been read.
    records_read: u64,
    walk: Walk,
    last: Option<Reading>,
}

impl Reader {
    /// Reads until told to stop: at once, and then every [`EVERY`].
    fn keep_reading(&mut self, stopped: &Receiver<()>, hand: &Sender<Reading>) {
        loop {
            let reading = self.reading();
            if self.last != Some(reading) {
                if hand.send(reading).is_err() {
                    return;
                }
                if let Some(files) = &self.files {
                    publish(&files.published(), &reading, self.account.commands);
                }
                self.last = Some(reading);
            }
            match stopped.recv_timeout(EVERY) {
                Err(RecvTimeoutError::Timeout) => {}
                Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// One reading: the records that came since the last, the processes
    /// now, and the repository where it is due a walk.
    fn reading(&mut self) -> Reading {
        for leader in self.leaders.try_iter() {
            self.account.lead(leader);
        }
        if let Some(files) = &self.files {
            for measured in new_records(&files.records(), &mut self.records_read) {
                self.account.ended(measured);
            }
        }
        let listed = ps().map(|printed| listing(&printed));
        let now = Instant::now();
        let (cpu, memory) = match &listed {
            Some(listed) => self.account.listed(listed, now),
            None => (None, None),
        };
        Reading {
            cpu,
            memory,
            disk: self.walk.due(&self.root, now),
        }
    }
}

/// A process as `ps` listed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Process {
    pid: u32,
    parent: u32,
    group: u32,
    /// Resident memory, in bytes.
    resident: u64,
    /// Its own CPU time so far.
    cpu: Duration,
}

/// What `ps` printed for `-o pid=,ppid=,pgid=,rss=,time=`, one process a
/// line; a line that does not read as one is passed over.
fn listing(printed: &str) -> Vec<Process> {
    printed.lines().filter_map(process).collect()
}

fn process(line: &str) -> Option<Process> {
    let mut fields = line.split_whitespace();
    let pid = fields.next()?.parse().ok()?;
    let parent = fields.next()?.parse().ok()?;
    let group = fields.next()?.parse().ok()?;
    let resident = fields.next()?.parse::<u64>().ok()?.saturating_mul(1024);
    let cpu = cpu_time(fields.next()?)?;
    match fields.next() {
        Some(_) => None,
        None => Some(Process {
            pid,
            parent,
            group,
            resident,
            cpu,
        }),
    }
}

/// A CPU time as `ps` prints one: `[[dd-]hh:]mm:ss[.cc]`, the minutes past
/// sixty on macOS, which has no hours.
fn cpu_time(text: &str) -> Option<Duration> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let mut parts = clock.rsplit(':');
    let seconds = parts.next()?;
    let (whole, fraction) = match seconds.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (seconds, ""),
    };
    let mut total = whole.parse::<u64>().ok()?;
    for (unit, part) in [60, 3600].into_iter().zip(parts.by_ref()) {
        total = total.saturating_add(part.parse::<u64>().ok()?.saturating_mul(unit));
    }
    if parts.next().is_some() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    total = total.saturating_add(days.saturating_mul(86_400));
    let centis = match fraction.len() {
        0 => 0,
        _ => {
            fraction.get(..2).unwrap_or(fraction).parse::<u64>().ok()?
                * if fraction.len() == 1 { 10 } else { 1 }
        }
    };
    Some(Duration::from_secs(total) + Duration::from_millis(centis.saturating_mul(10)))
}

/// The agent's processes among `listed`: each backend process in `leaders`
/// and everything descending from it, and everything in a group one of
/// those leads or `groups` remembers one leading.
fn agents<'a>(
    listed: &'a [Process],
    leaders: &[u32],
    groups: &mut HashSet<u32>,
) -> Vec<&'a Process> {
    let mut children: BTreeMap<u32, Vec<&Process>> = BTreeMap::new();
    for process in listed {
        children.entry(process.parent).or_default().push(process);
    }
    let mut found: BTreeMap<u32, &Process> = BTreeMap::new();
    let mut waiting: Vec<&Process> = listed
        .iter()
        .filter(|process| leaders.contains(&process.pid))
        .collect();
    while let Some(process) = waiting.pop() {
        if found.insert(process.pid, process).is_some() {
            continue;
        }
        groups.insert(process.group);
        if let Some(under) = children.get(&process.pid) {
            waiting.extend(under.iter().copied());
        }
    }
    for process in listed {
        if groups.contains(&process.group) && process.group > 1 {
            found.entry(process.pid).or_insert(process);
        }
    }
    found.into_values().collect()
}

/// What the readings so far add up to.
#[derive(Debug)]
struct Account {
    cores: u32,
    /// The machine's physical memory, where it could be read.
    machine: Option<u64>,
    /// Whether the wrapper's records cover every shell command.
    measured: bool,
    /// Every backend process this session started, the newest last.
    leaders: Vec<u32>,
    /// The process groups the agent's processes have been seen in.
    groups: HashSet<u32>,
    /// The CPU time each backend process was last seen with, kept once it
    /// is gone, since nothing else will say what it used.
    leaders_seen: BTreeMap<u32, Duration>,
    /// What the commands that ended took.
    ended: Duration,
    /// How many commands have ended.
    commands: u64,
    /// The most memory one command's process was seen holding.
    command_peak: u64,
    /// The most any reading said, which is what is shown: a command ending
    /// leaves the listing before its record arrives.
    shown: Duration,
    memory_peak: u64,
    /// The CPU time shown and when, at the reading before.
    before: Option<(Instant, Duration)>,
}

impl Account {
    fn new(cores: u32, measured: bool, machine: Option<u64>) -> Self {
        Self {
            cores: cores.max(1),
            machine,
            measured,
            leaders: Vec::new(),
            groups: HashSet::new(),
            leaders_seen: BTreeMap::new(),
            ended: Duration::ZERO,
            commands: 0,
            command_peak: 0,
            shown: Duration::ZERO,
            memory_peak: 0,
            before: None,
        }
    }

    fn lead(&mut self, leader: u32) {
        self.leaders.push(leader);
    }

    fn ended(&mut self, measured: Measured) {
        self.ended = self.ended.saturating_add(measured.cpu);
        self.commands = self.commands.saturating_add(1);
        self.command_peak = self.command_peak.max(measured.peak);
    }

    /// The CPU and memory of the agent's processes in `listed`, read at
    /// `now`.
    fn listed(&mut self, listed: &[Process], now: Instant) -> (Option<Cpu>, Option<Memory>) {
        let agents = agents(listed, &self.leaders, &mut self.groups);
        let mut running = Duration::ZERO;
        let mut resident = 0u64;
        for process in &agents {
            resident = resident.saturating_add(process.resident);
            match self.leaders.contains(&process.pid) {
                true => {
                    self.leaders_seen.insert(process.pid, process.cpu);
                }
                false => running = running.saturating_add(process.cpu),
            }
        }
        let leaders: Duration = self.leaders_seen.values().sum();
        let total = leaders.saturating_add(running).saturating_add(self.ended);
        self.shown = self.shown.max(total);
        let busy = self.before.and_then(|(then, was)| {
            let wall = now.checked_duration_since(then)?.as_secs_f64();
            let used = self.shown.saturating_sub(was).as_secs_f64();
            (wall > 0.0).then(|| (used / wall / f64::from(self.cores)).min(1.0))
        });
        self.before = Some((now, self.shown));
        self.memory_peak = self.memory_peak.max(resident).max(self.command_peak);
        let processes = u32::try_from(agents.len()).unwrap_or(u32::MAX);
        (
            Some(Cpu {
                time: self.shown,
                busy,
                floor: !self.measured,
            }),
            Some(Memory {
                now: resident,
                peak: self.memory_peak,
                processes,
                machine: self.machine,
            }),
        )
    }
}

/// What `ps` lists of every process, or `None` where it could not be run or
/// did not answer within [`PS_DEADLINE`].
fn ps() -> Option<String> {
    printed("ps", &["-A", "-o", "pid=,ppid=,pgid=,rss=,time="])
}

/// What `program` run with `args` printed, read to [`PS_BYTES`], or `None`
/// where it could not be run, failed, or did not answer within
/// [`PS_DEADLINE`] — in a process group of its own, so nothing it starts
/// is taken for the agent's.
fn printed(program: &str, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().ok()?;
    let printed = crate::pulls::drained(child.stdout.take(), PS_BYTES);
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if started.elapsed() < PS_DEADLINE => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(Some(_)) | Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let printed = printed?.join().ok()?;
    String::from_utf8(printed).ok()
}

/// The machine's physical memory in bytes, which the memory the agent's
/// work holds is a share of: what `sysctl` says on macOS and
/// `/proc/meminfo` on Linux, read once, since it does not change while the
/// machine runs; `None` where neither can be read.
#[cfg(target_os = "macos")]
fn machine_memory() -> Option<u64> {
    printed("sysctl", &["-n", "hw.memsize"]).and_then(|printed| memsize(&printed))
}

#[cfg(target_os = "linux")]
fn machine_memory() -> Option<u64> {
    proc_meminfo().and_then(|meminfo| meminfo_total(&meminfo))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn machine_memory() -> Option<u64> {
    None
}

/// `/proc/meminfo`, up to the few kilobytes it holds.
#[cfg(target_os = "linux")]
fn proc_meminfo() -> Option<String> {
    let mut text = String::new();
    std::fs::File::open("/proc/meminfo")
        .ok()?
        .take(MEMINFO_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// The most of `/proc/meminfo` read: it is a few kilobytes on any kernel.
#[cfg(target_os = "linux")]
const MEMINFO_BYTES: u64 = 64 * 1024;

/// The bytes `sysctl -n hw.memsize` printed, where they are some.
#[cfg(any(target_os = "macos", test))]
fn memsize(printed: &str) -> Option<u64> {
    printed.trim().parse().ok().filter(|bytes| *bytes > 0)
}

/// The bytes `/proc/meminfo`'s `MemTotal` line says, which it counts in
/// kibibytes and names `kB`.
#[cfg(any(target_os = "linux", test))]
fn meminfo_total(meminfo: &str) -> Option<u64> {
    let line = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?;
    let kib = line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()?;
    kib.checked_mul(1024).filter(|bytes| *bytes > 0)
}

/// The records appended to `path` since `read` bytes in, whole lines only,
/// moving `read` past them. A file that is not a regular one — a link, a
/// FIFO put there in its place — is not read, and a line that is not a
/// record is passed over.
fn new_records(path: &Path, read: &mut u64) -> Vec<Measured> {
    let Some(mut file) = open_regular(path) else {
        return Vec::new();
    };
    if file.seek(std::io::SeekFrom::Start(*read)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.take(RECORD_BYTES).read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let Some(end) = bytes.iter().rposition(|&byte| byte == b'\n') else {
        return Vec::new();
    };
    let whole = &bytes[..=end];
    *read = read.saturating_add(u64::try_from(whole.len()).unwrap_or(u64::MAX));
    String::from_utf8_lossy(whole)
        .lines()
        .filter_map(Measured::parse)
        .collect()
}

#[cfg(unix)]
fn open_regular(path: &Path) -> Option<std::fs::File> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::open(path, flags, Mode::empty()).ok()?;
    let stat = rustix::fs::fstat(&fd).ok()?;
    rustix::fs::FileType::from_raw_mode(stat.st_mode)
        .is_file()
        .then(|| std::fs::File::from(fd))
}

#[cfg(not(unix))]
fn open_regular(path: &Path) -> Option<std::fs::File> {
    let file = std::fs::File::open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// The walks of the repository: the size it had as the session began, and
/// when the next walk is due.
#[derive(Debug, Default)]
struct Walk {
    began: Option<u64>,
    next: Option<Instant>,
    last: Option<Disk>,
    /// Whether the first walk found the repository past [`WALK_ENTRIES`], so
    /// there is nothing to measure growth from.
    beyond: bool,
}

impl Walk {
    /// How much the repository grew, walked again where it is due.
    fn due(&mut self, root: &Path, now: Instant) -> Option<Disk> {
        if self.beyond || self.next.is_some_and(|next| now < next) {
            return self.last;
        }
        let size = size_of(root, WALK_ENTRIES, &crate::repo::own_dir(root));
        let took = now.elapsed();
        self.next = Some(Instant::now() + WALK_EVERY.max(took * WALK_SPACING));
        match (self.began, size) {
            (None, Some(size)) => {
                self.began = Some(size);
                self.last = Some(Disk { grown: 0 });
            }
            (None, None) => self.beyond = true,
            (Some(began), Some(size)) => {
                let grown = i128::from(size) - i128::from(began);
                self.last = Some(Disk {
                    grown: i64::try_from(grown).unwrap_or(match grown > 0 {
                        true => i64::MAX,
                        false => i64::MIN,
                    }),
                });
            }
            // A walk that went past the bound now says nothing of the growth.
            (Some(_), None) => self.last = None,
        }
        self.last
    }
}

/// The space everything under `root` takes on its disk, as `du -x` counts
/// it: the blocks each file holds, a file with several names once, nothing
/// on another mount and no link followed; `None` past `entries` entries.
/// Nothing under `left_out` is counted: Niobe's own store grows with every
/// event of the session, which is not the agent's work.
#[cfg(unix)]
fn size_of(root: &Path, entries: usize, left_out: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let device = std::fs::symlink_metadata(root).ok()?.dev();
    let mut linked = HashSet::new();
    let mut waiting = vec![root.to_path_buf()];
    let mut counted = 0usize;
    let mut size = 0u64;
    while let Some(dir) = waiting.pop() {
        let Ok(listed) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in listed.flatten() {
            counted += 1;
            if counted > entries {
                return None;
            }
            // Not following a link, as `DirEntry::metadata` does not.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.dev() != device || entry.path() == left_out {
                continue;
            }
            if meta.nlink() > 1 && !meta.is_dir() && !linked.insert((meta.dev(), meta.ino())) {
                continue;
            }
            size = size.saturating_add(meta.blocks().saturating_mul(512));
            if meta.is_dir() {
                waiting.push(entry.path());
            }
        }
    }
    Some(size)
}

#[cfg(not(unix))]
fn size_of(_root: &Path, _entries: usize, _left_out: &Path) -> Option<u64> {
    None
}

/// Writes `reading` to `path` as the JSON `niobe resources` reads, by a copy
/// renamed over it, so a reader never sees half of one.
fn publish(path: &Path, reading: &Reading, commands: u64) {
    let read_at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .ok();
    let text = crate::resources::json(reading, commands, read_at);
    let staged = path.with_extension("json.new");
    if private_file(&staged, text.as_bytes()).is_ok() {
        let _ = std::fs::rename(&staged, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(pid: u32, parent: u32, group: u32, cpu_secs: u64) -> Process {
        Process {
            pid,
            parent,
            group,
            resident: 1024 * pid as u64,
            cpu: Duration::from_secs(cpu_secs),
        }
    }

    #[test]
    fn a_cpu_time_reads_as_macos_and_linux_print_it() {
        assert_eq!(cpu_time("0:00.01"), Some(Duration::from_millis(10)));
        assert_eq!(cpu_time("54:44.83"), Some(Duration::from_millis(3_284_830)));
        assert_eq!(
            cpu_time("129:40.60"),
            Some(Duration::from_millis(7_780_600))
        );
        assert_eq!(cpu_time("00:04:12"), Some(Duration::from_secs(252)));
        assert_eq!(
            cpu_time("2-01:00:00"),
            Some(Duration::from_secs(2 * 86_400 + 3_600))
        );
        assert_eq!(cpu_time("1:00.5"), Some(Duration::from_millis(60_500)));
        for unread in ["", "x", "1:2:3:4", "1:00.x", "-1:00", "1:-2", "1:00.+5"] {
            assert_eq!(cpu_time(unread), None, "{unread:?}");
        }
    }

    #[test]
    fn a_listing_reads_each_process_and_passes_over_the_rest() {
        let printed = "    1     0     1  13536  54:44.83\n\
                       garbage line\n\
                       560 1 560 21312 129:40.60 extra\n\
                       562 1 562 7248 1:59.03\n";
        assert_eq!(
            listing(printed),
            [
                Process {
                    pid: 1,
                    parent: 0,
                    group: 1,
                    resident: 13_536 * 1024,
                    cpu: Duration::from_millis(3_284_830)
                },
                Process {
                    pid: 562,
                    parent: 1,
                    group: 562,
                    resident: 7_248 * 1024,
                    cpu: Duration::from_millis(119_030)
                },
            ]
        );
    }

    #[test]
    fn the_agents_processes_are_the_backend_its_descendants_and_their_groups() {
        let listed = [
            at(1, 0, 1, 0),
            at(10, 1, 10, 5),     // niobe
            at(100, 10, 100, 9),  // the CLI
            at(200, 100, 200, 1), // the wrapper, a group of its own
            at(201, 200, 200, 2), // its shell
            at(300, 1, 200, 4),   // left in the background, its shell gone
            at(400, 10, 400, 7),  // the operator's `!` command
            at(500, 1, 1, 3),     // launchd's own
        ];
        let mut groups = HashSet::new();
        let pids: Vec<u32> = agents(&listed, &[100], &mut groups)
            .iter()
            .map(|process| process.pid)
            .collect();
        assert_eq!(pids, [100, 200, 201, 300]);
    }

    #[test]
    fn a_group_seen_once_still_counts_once_its_leader_is_gone() {
        let mut groups = HashSet::new();
        agents(
            &[at(100, 10, 100, 0), at(200, 100, 200, 0)],
            &[100],
            &mut groups,
        );
        let later = [at(100, 10, 100, 0), at(300, 1, 200, 4)];
        let pids: Vec<u32> = agents(&later, &[100], &mut groups)
            .iter()
            .map(|process| process.pid)
            .collect();
        assert_eq!(pids, [100, 300]);
    }

    #[test]
    fn the_cpu_time_adds_the_backend_what_runs_and_what_ended_and_never_goes_back() {
        let start = Instant::now();
        let mut account = Account::new(4, true, None);
        account.lead(100);
        let (cpu, memory) = account.listed(&[at(100, 10, 100, 3), at(200, 100, 200, 5)], start);
        let cpu = cpu.expect("a listing says the CPU time");
        assert_eq!(cpu.time, Duration::from_secs(8));
        assert_eq!(cpu.busy, None, "one reading has nothing to divide by");
        assert!(!cpu.floor);
        let memory = memory.expect("a listing says the memory");
        assert_eq!((memory.now, memory.processes), ((100 + 200) * 1024, 2));

        // The command ended: its processes are gone before its record comes,
        // and the time shown holds.
        let (cpu, _) = account.listed(&[at(100, 10, 100, 4)], start + Duration::from_secs(2));
        assert_eq!(cpu.expect("a reading").time, Duration::from_secs(8));
        account.ended(Measured {
            cpu: Duration::from_secs(6),
            peak: 900_000,
            wall: Duration::from_secs(3),
        });
        let (cpu, memory) = account.listed(&[at(100, 10, 100, 4)], start + Duration::from_secs(4));
        let cpu = cpu.expect("a reading");
        assert_eq!(cpu.time, Duration::from_secs(10));
        // Two seconds of four processors, two seconds of CPU used: a quarter.
        assert_eq!(cpu.busy, Some(0.25));
        assert_eq!(
            memory.expect("a reading").peak,
            900_000,
            "the command's own peak"
        );
    }

    #[test]
    fn a_backend_started_again_keeps_what_the_one_before_used() {
        let start = Instant::now();
        let mut account = Account::new(1, true, None);
        account.lead(100);
        account.listed(&[at(100, 10, 100, 30)], start);
        account.lead(101);
        let (cpu, _) = account.listed(&[at(101, 10, 101, 2)], start + Duration::from_secs(1));
        assert_eq!(cpu.expect("a reading").time, Duration::from_secs(32));
    }

    #[test]
    fn without_the_wrapper_the_cpu_time_is_a_floor() {
        let mut account = Account::new(1, false, None);
        account.lead(100);
        let (cpu, _) = account.listed(&[at(100, 10, 100, 3)], Instant::now());
        assert!(cpu.expect("a reading").floor);
    }

    #[test]
    fn the_memory_says_how_much_the_machine_has() {
        let mut account = Account::new(1, true, Some(16_000_000_000));
        account.lead(100);
        let (_, memory) = account.listed(&[at(100, 10, 100, 3)], Instant::now());
        assert_eq!(memory.expect("a reading").machine, Some(16_000_000_000));
    }

    #[test]
    fn the_machines_memory_reads_as_sysctl_and_proc_meminfo_say_it() {
        assert_eq!(memsize("17179869184\n"), Some(17_179_869_184));
        assert_eq!(
            meminfo_total("MemTotal:       16303428 kB\nMemFree:         1234 kB\n"),
            Some(16_303_428 * 1024)
        );
        for unread in ["", "x", "-1", "0"] {
            assert_eq!(memsize(unread), None, "{unread:?}");
        }
        for unread in [
            "",
            "MemFree: 12 kB\n",
            "MemTotal: x kB\n",
            "MemTotal: 12 MB\n",
        ] {
            assert_eq!(meminfo_total(unread), None, "{unread:?}");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn this_machine_says_how_much_memory_it_has() {
        assert!(machine_memory().is_some_and(|bytes| bytes > 0));
    }

    #[test]
    fn records_are_read_once_whole_lines_only_and_never_from_a_fifo() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let path = dir.path().join("commands");
        std::fs::write(&path, "1 1000000 5 10\nnot a record\n1 2000000 7 20\n1 3")
            .expect("written");
        let mut read = 0;
        let first = new_records(&path, &mut read);
        assert_eq!(first.iter().map(|m| m.peak).collect::<Vec<_>>(), [5, 7]);
        assert!(new_records(&path, &mut read).is_empty(), "nothing new");
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("opens");
        std::io::Write::write_all(&mut file, b"000000 9 30\n").expect("appended");
        assert_eq!(
            new_records(&path, &mut read)
                .iter()
                .map(|m| m.peak)
                .collect::<Vec<_>>(),
            [9]
        );

        let fifo = dir.path().join("fifo");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("runs")
                .success()
        );
        let mut read = 0;
        assert!(new_records(&fifo, &mut read).is_empty());
    }

    #[test]
    fn a_repository_walk_counts_blocks_once_and_gives_up_past_its_bound() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        std::fs::write(dir.path().join("a"), vec![1u8; 100_000]).expect("written");
        std::fs::hard_link(dir.path().join("a"), dir.path().join("b")).expect("linked");
        std::fs::create_dir(dir.path().join("sub")).expect("made");
        std::fs::write(dir.path().join("sub/c"), vec![1u8; 50_000]).expect("written");
        #[cfg(unix)]
        std::os::unix::fs::symlink("/usr", dir.path().join("link")).expect("linked");
        let nowhere = dir.path().join("nowhere");
        let size = size_of(dir.path(), 100, &nowhere).expect("a small tree is walked");
        // `du -sk` reads the same tree in kibibytes: what is under the root,
        // the root's own block not counted.
        let du = Command::new("du")
            .arg("-sk")
            .arg(dir.path())
            .output()
            .expect("du runs");
        let du_kib: u64 = String::from_utf8_lossy(&du.stdout)
            .split_whitespace()
            .next()
            .and_then(|kib| kib.parse().ok())
            .expect("du prints a size");
        let root_kib = std::os::unix::fs::MetadataExt::blocks(
            &std::fs::metadata(dir.path()).expect("the root is there"),
        ) / 2;
        assert_eq!(size / 1024, du_kib - root_kib, "the walk reads as du does");
        assert_eq!(size_of(dir.path(), 3, &nowhere), None);
    }

    #[test]
    fn a_walk_says_growth_from_the_first_and_waits_before_the_next() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let mut walk = Walk::default();
        let now = Instant::now();
        assert_eq!(walk.due(dir.path(), now), Some(Disk { grown: 0 }));
        std::fs::write(dir.path().join("a"), vec![1u8; 200_000]).expect("written");
        assert_eq!(
            walk.due(dir.path(), now),
            Some(Disk { grown: 0 }),
            "not due yet"
        );
        let later = Instant::now() + WALK_EVERY + Duration::from_secs(1);
        let grown = walk.due(dir.path(), later).expect("a walk").grown;
        assert!(grown >= 200_000, "{grown}");
    }

    #[test]
    fn what_niobe_keeps_in_the_repository_is_not_the_agents_growth() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let mut walk = Walk::default();
        let now = Instant::now();
        assert_eq!(walk.due(dir.path(), now), Some(Disk { grown: 0 }));
        std::fs::create_dir(dir.path().join(".niobe")).expect("made");
        std::fs::write(dir.path().join(".niobe/sessions.db"), vec![1u8; 400_000]).expect("written");
        let later = Instant::now() + WALK_EVERY + Duration::from_secs(1);
        assert_eq!(walk.due(dir.path(), later), Some(Disk { grown: 0 }));
    }

    #[cfg(unix)]
    #[test]
    fn the_session_files_are_the_operators_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a scratch directory");
        let files = Files::prepare(dir.path(), 9).expect("made");
        publish(&files.published(), &Reading::default(), 0);
        for file in [files.records(), files.published()] {
            let mode = std::fs::metadata(&file)
                .expect("there")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{}", file.display());
        }
    }

    #[test]
    fn the_session_files_are_made_private_and_a_name_someone_else_holds_is_refused() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let files = Files::prepare(dir.path(), 4242).expect("made");
        assert_eq!(std::fs::read(files.records()).expect("there"), b"");
        assert_eq!(
            Files::prepare(dir.path(), 4242),
            Some(files),
            "made again over its own"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let open = dir.path().join("niobe-resources-7");
            std::fs::create_dir(&open).expect("made");
            std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777))
                .expect("opened up");
            assert_eq!(Files::prepare(dir.path(), 7), None);
            std::os::unix::fs::symlink(dir.path(), dir.path().join("niobe-resources-8"))
                .expect("linked");
            assert_eq!(Files::prepare(dir.path(), 8), None);
        }
    }
}
