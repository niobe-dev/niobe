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
//! for. How busy the processes keep the processors is what each still
//! running used since the reading before, and what each command that ended
//! used beyond what was seen of it, which its record, naming its wrapper,
//! says. The repository is walked for its size as the session starts and
//! again every half minute or more, never more often than twenty times as
//! long as the last walk took.
//!
//! Where the wrapper is not in front of the CLI — the config turned it off —
//! the CPU time is only what was seen running, and says it is a floor.
//!
//! The command lines of the processes the CLI's commands started are read
//! too, for the agents among them ([`crate::agent_processes`]), which the
//! shell lists with the session's own and nothing writes down.
//!
//! The reading is handed to the shell when it differs from the last, and,
//! where the agent is told it can ask, written to [`Files::published`] for
//! `niobe resources` to print.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use niobe_core::resources::{AgentProcess, Cpu, Disk, LeftRunning, Memory, Reading};

use crate::agent_processes::AgentProcesses;
use crate::follow::Follows;
use crate::left_running::{LeftBehind, Member};
use crate::measure::{Measured, Record};
use niobe_core::progress::Followed;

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
    agents: Receiver<Vec<AgentProcess>>,
    left: Receiver<Vec<LeftRunning>>,
    followed: Receiver<Vec<Followed>>,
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
    /// that the records hold every command. `led`, where given, is told each
    /// process group first seen led by a child of a process in a backend
    /// process's group — the CLI is there, whether it is the process the
    /// backend started or a launcher's child — since each shell command and
    /// hook the CLI runs leads one, in a session of its own; for the quit
    /// and the reaper to end. A process further down that left its
    /// command's group with `setsid`, a daemon, is not named, and is left
    /// running. A group is named up to a reading after it starts, and so a
    /// session killed in that time leaves it unnamed.
    pub fn start(
        root: PathBuf,
        leaders: Receiver<u32>,
        led: Option<Sender<u32>>,
        files: Option<Files>,
        measured: bool,
    ) -> Self {
        let (hand, readings) = channel();
        let (hand_agents, agents) = channel();
        let (hand_left, left) = channel();
        let (hand_followed, followed) = channel();
        let (stop, stopped) = channel();
        let thread_files = files.clone();
        let started = std::thread::Builder::new()
            .name("resources".to_owned())
            .spawn(move || {
                let mut reader = Reader {
                    root,
                    leaders,
                    led,
                    files: thread_files,
                    account: Account::new(cores(), measured, machine_memory()),
                    records_read: RecordsRead::default(),
                    walk: Walk::default(),
                    last: None,
                    agents: AgentProcesses::default(),
                    hand_agents,
                    last_agents: Vec::new(),
                    left: LeftBehind::default(),
                    hand_left,
                    last_left: Vec::new(),
                    follows: Follows::default(),
                    hand_followed,
                    last_followed: Vec::new(),
                };
                reader.keep_reading(&stopped, &hand);
            });
        Self {
            readings,
            agents,
            left,
            followed,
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
            agents: channel().1,
            left: channel().1,
            followed: channel().1,
            stop: None,
            files,
        }
    }
}

impl niobe_tui::Resources for Sampler {
    fn read(&mut self) -> Option<Reading> {
        self.readings.try_iter().last()
    }

    fn agents(&mut self) -> Option<Vec<AgentProcess>> {
        self.agents.try_iter().last()
    }

    fn left_running(&mut self) -> Option<Vec<LeftRunning>> {
        self.left.try_iter().last()
    }

    fn followed(&mut self) -> Option<Vec<Followed>> {
        self.followed.try_iter().last()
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
    /// Told each process group the agent's processes lead, the once.
    led: Option<Sender<u32>>,
    files: Option<Files>,
    account: Account,
    /// How far into the records file has been read.
    records_read: RecordsRead,
    walk: Walk,
    last: Option<Reading>,
    /// The agents at work in processes of their own, whom they are handed
    /// to, and as they were last handed over.
    agents: AgentProcesses,
    hand_agents: Sender<Vec<AgentProcess>>,
    last_agents: Vec<AgentProcess>,
    /// What the agent's commands left running once they ended, whom it is
    /// handed to, and as it was last handed over.
    left: LeftBehind,
    hand_left: Sender<Vec<LeftRunning>>,
    last_left: Vec<LeftRunning>,
    /// The builds and test runs whose output is followed, whom what they
    /// counted is handed to, and as it was last handed over.
    follows: Follows,
    hand_followed: Sender<Vec<Followed>>,
    last_followed: Vec<Followed>,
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

    /// One reading: the processes now, the records that came since the
    /// last, and the repository where it is due a walk.
    fn reading(&mut self) -> Reading {
        for leader in self.leaders.try_iter() {
            self.account.lead(leader);
        }
        let printed = ps();
        let processes = printed.as_deref().map(listing);
        let records = match &self.files {
            Some(files) => new_records(&files.records(), &mut self.records_read),
            None => Vec::new(),
        };
        let ended = self.follow(records);
        let now = Instant::now();
        let listed = processes.as_deref().map(|processes| Listing {
            processes,
            whole: printed.as_deref().is_some_and(whole),
        });
        let (cpu, memory) = self.account.read(listed, ended, now);
        if let Some(processes) = &processes {
            self.look_for_agents(processes, printed.as_deref().is_some_and(whole));
        }
        if let Some(listed) = listed.filter(|listed| listed.whole) {
            let running: HashSet<u32> =
                listed.processes.iter().map(|process| process.pid).collect();
            self.follows.keep_running(|pid| running.contains(&pid));
        }
        self.hand_followed();
        let led = self.account.take_led();
        if let Some(named) = &self.led {
            for group in led {
                // Nobody left listening is no one to tell.
                let _ = named.send(group);
            }
        }
        Reading {
            cpu,
            memory,
            disk: self.walk.due(&self.root, now),
        }
    }

    /// Follows the runs `records` say started and stops following those
    /// they say ended, in the order written, and gives back what each command
    /// that ended took.
    fn follow(&mut self, records: Vec<Record>) -> Vec<Measured> {
        let mut ended = Vec::new();
        for record in records {
            match record {
                Record::Started(started) => self.follows.started(started),
                Record::Ended(measured) => {
                    if let Some(pid) = measured.pid {
                        self.follows.ended(pid);
                    }
                    ended.push(measured);
                }
            }
        }
        ended
    }

    /// Hands the shell what each run followed has counted, where it differs
    /// from what it was last handed.
    fn hand_followed(&mut self) {
        let followed = self.follows.read();
        if followed != self.last_followed {
            // Nobody left listening is no one to tell.
            let _ = self.hand_followed.send(followed.clone());
            self.last_followed = followed;
        }
    }

    /// Hands the shell the agents among the processes `listed` that the
    /// CLI's commands started, and what the commands left running once they
    /// ended, where either differs from the last it was handed. Every such
    /// process is asked for its command line each time, since one can become
    /// another program without becoming another process.
    ///
    /// What was left is read only off a `whole` listing: a group's leader
    /// missing from one cut short is not a leader gone.
    fn look_for_agents(&mut self, listed: &[Process], whole: bool) {
        let started = self.account.started_by_commands(listed);
        let printed = match started.is_empty() {
            true => Some(String::new()),
            false => command_lines(&started),
        };
        // Not answered, the agents are as they were last seen.
        let Some(printed) = printed else { return };
        let parents = listed
            .iter()
            .map(|process| (process.pid, process.parent))
            .collect();
        let now = SystemTime::now();
        let agents = self.agents.read(&printed, &parents, now);
        if whole {
            let members: Vec<Member> = listed
                .iter()
                .filter(|process| started.contains(&process.pid))
                .map(|process| Member {
                    pid: process.pid,
                    parent: process.parent,
                    group: process.group,
                })
                .collect();
            let pids: HashSet<u32> = listed.iter().map(|process| process.pid).collect();
            let agent_pids: Vec<u32> = agents.iter().map(|agent| agent.pid).collect();
            let left = self.left.read(&members, &pids, &printed, &agent_pids, now);
            if left != self.last_left {
                // Nobody left listening is no one to tell.
                let _ = self.hand_left.send(left.clone());
                self.last_left = left;
            }
        }
        if agents != self.last_agents {
            // Nobody left listening is no one to tell.
            let _ = self.hand_agents.send(agents.clone());
            self.last_agents = agents;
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

/// Whether what `ps` printed is all it printed, rather than cut at
/// [`PS_BYTES`].
fn whole(printed: &str) -> bool {
    u64::try_from(printed.len()).is_ok_and(|read| read < PS_BYTES)
}

/// The machine's processes as `ps` listed them, and whether that is every
/// one of them: a listing cut at [`PS_BYTES`] leaves some out, so a group or
/// a backend process it does not list may still be running.
#[derive(Debug, Clone, Copy)]
struct Listing<'a> {
    processes: &'a [Process],
    whole: bool,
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

/// A CPU time, or the time since a process started, as `ps` prints one:
/// `[[dd-]hh:]mm:ss[.cc]`, the minutes of a CPU time past sixty on macOS,
/// which has no hours there.
pub(crate) fn cpu_time(text: &str) -> Option<Duration> {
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
/// those leads or `groups` remembers one leading — which
/// [`Account::forget_gone`] keeps to groups still there.
fn agents<'a>(
    listed: &'a [Process],
    leaders: &[u32],
    groups: &mut HashSet<u32>,
) -> Vec<&'a Process> {
    let mut found = descendants(listed, leaders);
    groups.extend(found.values().map(|process| process.group));
    for process in listed {
        if groups.contains(&process.group) && process.group > 1 {
            found.entry(process.pid).or_insert(process);
        }
    }
    found.into_values().collect()
}

/// Each backend process in `leaders` among `listed` and everything
/// descending from it, by parent, by pid.
fn descendants<'a>(listed: &'a [Process], leaders: &[u32]) -> BTreeMap<u32, &'a Process> {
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
        if let Some(under) = children.get(&process.pid) {
            waiting.extend(under.iter().copied());
        }
    }
    found
}

/// What the readings so far add up to.
#[derive(Debug)]
struct Account {
    cores: u32,
    /// The machine's physical memory, where it could be read.
    machine: Option<u64>,
    /// Whether the wrapper's records cover every shell command.
    measured: bool,
    /// Every backend process this session started that the last whole
    /// listing still listed, the newest last.
    leaders: Vec<u32>,
    /// The process groups the agent's processes have been seen in that the
    /// last whole listing still had a process in.
    groups: HashSet<u32>,
    /// The process groups one of the agent's processes, not a backend
    /// process, has been seen leading that the last whole listing still had
    /// a process in: each named once, by [`Account::take_led`].
    led: HashSet<u32>,
    /// Those of [`Account::led`] not yet taken.
    newly_led: Vec<u32>,
    /// The CPU time each backend process in `leaders` was last seen with.
    leaders_seen: BTreeMap<u32, Duration>,
    /// The CPU time the backend processes that are gone were last seen
    /// with, kept since nothing else will say what they used.
    leaders_gone: Duration,
    /// What the commands that ended took.
    ended: Duration,
    /// How many commands have ended.
    commands: u64,
    /// The most memory one command's process was seen holding.
    command_peak: u64,
    /// The most any reading said, which is what is shown: a process that
    /// ends inside a command leaves the listing before its command's record
    /// arrives.
    shown: Duration,
    memory_peak: u64,
    load: Load,
}

impl Account {
    fn new(cores: u32, measured: bool, machine: Option<u64>) -> Self {
        Self {
            cores: cores.max(1),
            machine,
            measured,
            leaders: Vec::new(),
            groups: HashSet::new(),
            led: HashSet::new(),
            newly_led: Vec::new(),
            leaders_seen: BTreeMap::new(),
            leaders_gone: Duration::ZERO,
            ended: Duration::ZERO,
            commands: 0,
            command_peak: 0,
            shown: Duration::ZERO,
            memory_peak: 0,
            load: Load::default(),
        }
    }

    fn lead(&mut self, leader: u32) {
        self.leaders.push(leader);
    }

    /// Notes each process group among `listed` led by a child of a process
    /// in a backend process's own group that it has not been seen leading
    /// before: never a backend process's own, which is named as it starts.
    ///
    /// The backend process leads the group it was started in, and the CLI
    /// is in it: the process itself, or — where the `claude` started is a
    /// launcher that runs the CLI as a child, as a version manager's shim
    /// does — one further down. The CLI starts each shell command and hook,
    /// or the wrapper in front of it, in whose group the shell runs, in a
    /// session of its own, so its own commands are the group leaders whose
    /// parent is in that group. A process deeper down that leads one left
    /// its command's group with `setsid`, as a build tool's server does, and
    /// has asked to outlive what started it: the CLI's own way out leaves
    /// it, and so does the session's. Whatever the CLI runs in its own
    /// group, though — a stdio MCP server, a launcher, git, a plugin's
    /// language server — has a group one of its processes starts with
    /// `setsid` named, and ended with the session. Nor is a leader found by the
    /// group it is in, which may be one the session itself or the
    /// operator's shell leads.
    fn note_led(&mut self, listed: &[Process]) {
        let group_of: HashMap<u32, u32> = listed
            .iter()
            .map(|process| (process.pid, process.group))
            .collect();
        for process in listed {
            let started_by_the_backend = group_of
                .get(&process.parent)
                .is_some_and(|group| self.leaders.contains(group));
            if started_by_the_backend
                && process.pid == process.group
                && process.group > 1
                && !self.leaders.contains(&process.pid)
                && self.led.insert(process.group)
            {
                self.newly_led.push(process.group);
            }
        }
    }

    /// The processes among `listed` the CLI's commands started: those in a
    /// group the agent's processes have been seen in that no backend process
    /// leads, so neither the CLI itself nor the MCP servers in its group.
    fn started_by_commands(&self, listed: &[Process]) -> Vec<u32> {
        listed
            .iter()
            .filter(|process| process.group > 1 && self.groups.contains(&process.group))
            .filter(|process| !self.leaders.contains(&process.group))
            .map(|process| process.pid)
            .collect()
    }

    /// The process groups one of the agent's processes was first seen
    /// leading since the last call, oldest first.
    fn take_led(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.newly_led)
    }

    /// One reading at `now`: the processes `listed` — `None` where they
    /// could not be — and then the records of the commands that `ended`.
    ///
    /// The records are taken after the listing because a command's wrapper
    /// appends its record before it leaves: one missing from the listing
    /// has a record already among `ended`, so what was seen of it is still
    /// known when its record says what it took in all.
    fn read(
        &mut self,
        listed: Option<Listing<'_>>,
        ended: Vec<Measured>,
        now: Instant,
    ) -> (Option<Cpu>, Option<Memory>) {
        let agents = listed.map(|listed| agents(listed.processes, &self.leaders, &mut self.groups));
        if let Some(listed) = listed.filter(|listed| listed.whole) {
            self.forget_gone(listed.processes);
        }
        if let Some(listed) = listed {
            self.note_led(listed.processes);
        }
        if let Some(agents) = &agents {
            self.load.seen(agents);
        }
        for measured in ended {
            self.ended(measured, now);
        }
        if agents.is_some() {
            self.load.forget_gone();
        }
        match agents {
            Some(agents) => self.listed(&agents, now),
            None => (None, None),
        }
    }

    /// Forgets the groups no process of a whole listing, `listed`, is in,
    /// and the backend processes it does not list, keeping what each of
    /// those was last seen using. A group's id is not given to another
    /// while it has a process in it, but once it has none that id, as a
    /// process's, can come round again — macOS's after 99,999 — to lead
    /// something that is not the agent's.
    fn forget_gone(&mut self, listed: &[Process]) {
        let pids: HashSet<u32> = listed.iter().map(|process| process.pid).collect();
        let groups: HashSet<u32> = listed.iter().map(|process| process.group).collect();
        self.groups.retain(|group| groups.contains(group));
        self.led.retain(|group| groups.contains(group));
        let (seen, gone) = (&mut self.leaders_seen, &mut self.leaders_gone);
        self.leaders.retain(|leader| {
            let listed = pids.contains(leader);
            if !listed && let Some(time) = seen.remove(leader) {
                *gone = gone.saturating_add(time);
            }
            listed
        });
    }

    fn ended(&mut self, measured: Measured, now: Instant) {
        self.ended = self.ended.saturating_add(measured.cpu);
        self.commands = self.commands.saturating_add(1);
        self.command_peak = self.command_peak.max(measured.peak);
        // The wrapper leads the group its command ran in. One over before a
        // listing saw it may have left something running there, which the
        // next listing finds; a group with nothing in it is forgotten then.
        self.groups.extend(measured.pid);
        self.load.ended(&measured, now);
    }

    /// The CPU and memory of the agent's processes, `agents`, read at
    /// `now`.
    fn listed(&mut self, agents: &[&Process], now: Instant) -> (Option<Cpu>, Option<Memory>) {
        let mut running = Duration::ZERO;
        let mut resident = 0u64;
        for process in agents {
            resident = resident.saturating_add(process.resident);
            match self.leaders.contains(&process.pid) {
                true => {
                    self.leaders_seen.insert(process.pid, process.cpu);
                }
                false => running = running.saturating_add(process.cpu),
            }
        }
        let leaders = self
            .leaders_seen
            .values()
            .fold(self.leaders_gone, |sum, time| sum.saturating_add(*time));
        let total = leaders.saturating_add(running).saturating_add(self.ended);
        self.shown = self.shown.max(total);
        let busy = self.load.busy(now, self.cores);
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

/// How busy the agent's processes keep the machine's processors, from one
/// reading to the next.
///
/// The CPU time a process has used is only listed while it runs, and on
/// macOS a process that ended takes it with it, so the session's total CPU
/// time cannot be followed from reading to reading: a compiler that ends
/// inside a command takes its seconds out of the sum until the command's
/// record puts them back. The load is what each process still running used
/// since the reading before, and, of each command that ended, what its
/// record says it used beyond what was seen of it.
#[derive(Debug, Default)]
struct Load {
    /// Each of the agent's processes, by its id, with the CPU time it had
    /// at the last listing.
    last: HashMap<u32, Duration>,
    /// What each of the agent's processes and everything under it was seen
    /// using while they ran, by the process's id: a command's record is
    /// held against its wrapper's, which every process of it descends from.
    under: HashMap<u32, Duration>,
    /// What the agent's processes used since the last listing: what those
    /// listed used since the one before, and of the commands that ended,
    /// what was never seen of them, as much of it as falls in the time
    /// since.
    used: Duration,
    /// When the processes were last listed.
    before: Option<Instant>,
}

impl Load {
    /// Takes in what each of `agents` used since the last listing — all of
    /// its time, for one not listed then — under it and under every one of
    /// the agent's processes it descends from.
    fn seen(&mut self, agents: &[&Process]) {
        let parents: HashMap<u32, u32> = agents
            .iter()
            .map(|process| (process.pid, process.parent))
            .collect();
        let mut last = HashMap::with_capacity(agents.len());
        for process in agents {
            let since = match self.last.get(&process.pid) {
                Some(was) if *was <= process.cpu => process.cpu.saturating_sub(*was),
                Some(_) | None => process.cpu,
            };
            last.insert(process.pid, process.cpu);
            self.used = self.used.saturating_add(since);
            // Bounded by the processes listed, so a parent loop in what
            // `ps` printed cannot hold the reading up.
            let mut at = Some(process.pid);
            for _ in 0..agents.len() {
                let Some(pid) = at else { break };
                let under = self.under.entry(pid).or_default();
                *under = under.saturating_add(since);
                at = parents
                    .get(&pid)
                    .copied()
                    .filter(|up| parents.contains_key(up));
            }
        }
        self.last = last;
    }

    /// Forgets what was seen under the processes the last listing did not
    /// list, once the records that came with it are taken in: a command
    /// that left had its record among them.
    fn forget_gone(&mut self) {
        let last = &self.last;
        self.under.retain(|pid, _| last.contains_key(pid));
    }

    /// Takes in a command that ended at `now`: what its record says it used
    /// beyond what was seen under its wrapper, at the pace it used that
    /// over its whole run, for the time since the last listing — all of it,
    /// for a command that began since. A record that names no wrapper adds
    /// nothing, since what was seen of it is not known.
    fn ended(&mut self, measured: &Measured, now: Instant) {
        let Some(pid) = measured.pid else {
            return;
        };
        let seen = self.under.remove(&pid).unwrap_or_default();
        let missed = measured.cpu.saturating_sub(seen);
        let Some(since) = self
            .before
            .and_then(|then| now.checked_duration_since(then))
        else {
            return;
        };
        let part = match measured.wall > since {
            true => since.as_secs_f64() / measured.wall.as_secs_f64(),
            false => 1.0,
        };
        // `part` is in nothing to one, so the product cannot overflow or
        // go below nothing, which `mul_f64` would panic on.
        self.used = self.used.saturating_add(missed.mul_f64(part));
    }

    /// The share of `cores` processors kept busy since the last listing,
    /// from 0 to 1, starting the next; `None` for the first.
    fn busy(&mut self, now: Instant, cores: u32) -> Option<f64> {
        let used = std::mem::take(&mut self.used).as_secs_f64();
        let then = self.before.replace(now)?;
        let wall = now.checked_duration_since(then)?.as_secs_f64();
        (wall > 0.0).then(|| (used / wall / f64::from(cores.max(1))).min(1.0))
    }
}

/// What `ps` lists of every process, or `None` where it could not be run or
/// did not answer within [`PS_DEADLINE`].
fn ps() -> Option<String> {
    printed("ps", &["-A", "-o", "pid=,ppid=,pgid=,rss=,time="])
}

/// The most processes asked for their command lines in one look, so that
/// naming them never outgrows what a program can be started with.
const DESCRIBED_MOST: usize = 4096;

/// What `ps` says of each of `pids`: how long it has run and its command
/// line. `None` as for [`ps`].
fn command_lines(pids: &[u32]) -> Option<String> {
    let pids: Vec<String> = pids
        .iter()
        .take(DESCRIBED_MOST)
        .map(u32::to_string)
        .collect();
    printed(
        "ps",
        &["-ww", "-o", "pid=,etime=,args=", "-p", &pids.join(",")],
    )
}

/// What `program` run with `args` printed, read to [`PS_BYTES`], or `None`
/// where it could not be run, failed, or did not answer within
/// [`PS_DEADLINE`] — in a process group of its own, so nothing it starts
/// is taken for the agent's. A byte that is not text, as a command line may
/// hold, reads as the character that says so.
fn printed(program: &str, args: &[&str]) -> Option<String> {
    let mut command = crate::program::command(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().ok()?;
    let printed = crate::flight::drained(child.stdout.take(), PS_BYTES);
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
    Some(String::from_utf8_lossy(&printed).into_owned())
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

/// How far into the wrapper's records file has been read, and whether that
/// is inside a line longer than a look reads, whose rest is no record.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RecordsRead {
    at: u64,
    inside_overlong: bool,
}

impl RecordsRead {
    /// Moves past `by` more bytes of the file.
    fn advance(&mut self, by: usize) {
        self.at = self
            .at
            .saturating_add(u64::try_from(by).unwrap_or(u64::MAX));
    }
}

/// The records appended to `path` since `read`, whole lines only, moving
/// `read` past them. A file that is not a regular one — a link, a FIFO put
/// there in its place — is not read, and a line that is not a record is
/// passed over: one longer than a look reads whole, its rest with it, so
/// the records after it are still read.
fn new_records(path: &Path, read: &mut RecordsRead) -> Vec<Record> {
    let Some(mut file) = open_regular(path) else {
        return Vec::new();
    };
    if file.seek(std::io::SeekFrom::Start(read.at)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.take(RECORD_BYTES).read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let Some(start) = past_overlong(&bytes, read) else {
        return Vec::new();
    };
    let rest = &bytes[start..];
    let Some(end) = rest.iter().rposition(|&byte| byte == b'\n') else {
        // A whole look with no line break in it holds a line longer than
        // any record; anything shorter may be a record still being written.
        let full = u64::try_from(bytes.len()).is_ok_and(|len| len >= RECORD_BYTES);
        read.inside_overlong = start == 0 && full;
        let passed = if read.inside_overlong {
            bytes.len()
        } else {
            start
        };
        read.advance(passed);
        return Vec::new();
    };
    let whole = &rest[..=end];
    read.advance(start.saturating_add(whole.len()));
    String::from_utf8_lossy(whole)
        .lines()
        .filter_map(Record::parse)
        .collect()
}

/// Where in `bytes`, read from `read`, the lines after an over-long one
/// start: at once where `read` is not inside one, after its line break where
/// `bytes` hold it, and nowhere yet where they do not, `read` moved past
/// them.
fn past_overlong(bytes: &[u8], read: &mut RecordsRead) -> Option<usize> {
    if !read.inside_overlong {
        return Some(0);
    }
    match bytes.iter().position(|&byte| byte == b'\n') {
        Some(at) => {
            read.inside_overlong = false;
            Some(at.saturating_add(1))
        }
        None => {
            read.advance(bytes.len());
            None
        }
    }
}

#[cfg(unix)]
pub(crate) fn open_regular(path: &Path) -> Option<std::fs::File> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::open(path, flags, Mode::empty()).ok()?;
    let stat = rustix::fs::fstat(&fd).ok()?;
    rustix::fs::FileType::from_raw_mode(stat.st_mode)
        .is_file()
        .then(|| std::fs::File::from(fd))
}

#[cfg(not(unix))]
pub(crate) fn open_regular(path: &Path) -> Option<std::fs::File> {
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
    use std::process::Command;

    /// `processes` as a listing that holds every process.
    fn whole_listing(processes: &[Process]) -> Option<Listing<'_>> {
        Some(Listing {
            processes,
            whole: true,
        })
    }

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

    /// The groups the agent's processes lead — each shell command the CLI
    /// runs leads one, in a session of its own — are named once each, for
    /// the reaper; never the backend's own, which is named as it starts,
    /// nor a group one of them is in but does not lead, nor anyone else's.
    #[test]
    fn the_groups_the_agents_processes_lead_are_named_once_each() {
        let start = Instant::now();
        let mut account = Account::new(1, true, None);
        account.lead(100);
        let listed = [
            at(10, 1, 10, 0),     // niobe
            at(100, 10, 100, 0),  // the CLI
            at(200, 100, 200, 0), // a command's wrapper, leading its group
            at(201, 200, 200, 0), // its shell
            at(250, 100, 10, 0),  // the CLI's, in niobe's group
            at(400, 10, 400, 0),  // the operator's `!` command
        ];
        account.read(whole_listing(&listed), Vec::new(), start);
        assert_eq!(account.take_led(), [200]);

        account.read(
            whole_listing(&listed),
            Vec::new(),
            start + Duration::from_secs(2),
        );
        assert_eq!(account.take_led(), Vec::<u32>::new());
    }

    /// A daemon a command only passed through — a build tool's client that
    /// starts its server with `setsid`, as Node's `detached: true` does — has
    /// asked to outlive what started it, as the CLI's own way out leaves it.
    /// Only the groups the CLI's own commands lead are named, for the quit
    /// and the reaper to end.
    #[test]
    fn a_daemon_a_command_started_in_a_session_of_its_own_is_not_named() {
        let mut account = Account::new(1, true, None);
        account.lead(100);
        let listed = [
            at(100, 10, 100, 0),  // the CLI
            at(200, 100, 200, 0), // a command's wrapper, leading its group
            at(201, 200, 200, 0), // its shell
            at(202, 201, 200, 0), // a build tool's client
            at(300, 202, 300, 0), // the server it started with setsid
            at(301, 300, 300, 0), // a worker of that server
            at(400, 201, 400, 0), // a `setsid` the shell itself ran
        ];
        account.read(whole_listing(&listed), Vec::new(), Instant::now());

        assert_eq!(account.take_led(), [200]);
    }

    /// The `claude` a session starts can be a launcher that runs the CLI as
    /// a child rather than in its place — a version manager's shim, or a
    /// script that does not `exec` it — so the CLI is not the process the
    /// backend started, only one in the group it leads, and its commands
    /// are the launcher's grandchildren. Theirs are named all the same, and
    /// a daemon one of them started still is not.
    #[test]
    fn the_commands_of_a_cli_a_launcher_runs_as_its_child_are_named() {
        let mut account = Account::new(1, true, None);
        account.lead(100);
        let listed = [
            at(100, 10, 100, 0),  // the launcher, leading the CLI's group
            at(150, 100, 100, 0), // the CLI, in it
            at(200, 150, 200, 0), // a command's wrapper, leading its group
            at(201, 200, 200, 0), // its shell
            at(202, 201, 200, 0), // a build tool's client
            at(300, 202, 300, 0), // the server it started with setsid
        ];
        account.read(whole_listing(&listed), Vec::new(), Instant::now());

        assert_eq!(account.take_led(), [200]);
    }

    /// A group named once is named again only after a whole listing found it
    /// gone, as its id may then lead a new command's group.
    #[test]
    fn a_led_group_is_named_again_once_a_whole_listing_found_it_gone() {
        let start = Instant::now();
        let mut account = Account::new(1, true, None);
        account.lead(100);
        let with_command = [at(100, 10, 100, 0), at(200, 100, 200, 0)];
        account.read(whole_listing(&with_command), Vec::new(), start);
        assert_eq!(account.take_led(), [200]);
        account.read(
            whole_listing(&[at(100, 10, 100, 0)]),
            Vec::new(),
            start + Duration::from_secs(2),
        );
        account.read(
            whole_listing(&with_command),
            Vec::new(),
            start + Duration::from_secs(4),
        );
        assert_eq!(account.take_led(), [200]);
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

    /// A command that put an agent in the background and ended between two
    /// listings: its record names the group the agent was left in, which the
    /// next listing finds it by, and which is forgotten once nothing is in it.
    #[test]
    fn what_a_command_over_before_it_was_listed_left_running_is_found() {
        let backend = at(10, 1, 10, 0);
        let left = at(21, 1, 20, 0);
        let (alone, both) = ([backend], [backend, left]);
        let record = Measured {
            cpu: Duration::ZERO,
            peak: 0,
            wall: Duration::ZERO,
            pid: Some(20),
        };
        let mut account = Account::new(8, true, None);
        account.lead(10);
        let now = Instant::now();
        fn whole(processes: &[Process]) -> Option<Listing<'_>> {
            Some(Listing {
                processes,
                whole: true,
            })
        }
        account.read(whole(&alone), vec![record], now);
        let (_, memory) = account.read(whole(&both), Vec::new(), now);
        assert_eq!(memory.map(|memory| memory.processes), Some(2));
        assert_eq!(account.started_by_commands(&both), [21]);

        account.read(whole(&alone), Vec::new(), now);
        account.read(whole(&both), Vec::new(), now);
        assert!(account.started_by_commands(&both).is_empty());
    }

    /// A process that runs under the name and with the arguments of a
    /// `claude -p`, in a group one of the CLI's commands led, read off this
    /// machine's own `ps`; handed over once, and again when it is gone.
    #[cfg(unix)]
    #[test]
    fn an_agent_a_command_started_is_handed_to_the_shell_while_it_runs() {
        use std::os::unix::process::CommandExt;
        let mut agent = std::process::Command::new("/bin/sh")
            .arg0("claude")
            .args(["-c", "sleep 60; :", "-p", "Play the whole", "game"])
            .process_group(0)
            .stdin(Stdio::null())
            .spawn()
            .expect("a shell starts");
        let (hand_agents, agents) = channel();
        let mut reader = Reader {
            root: PathBuf::new(),
            leaders: channel().1,
            led: None,
            files: None,
            account: Account::new(1, true, None),
            records_read: RecordsRead::default(),
            walk: Walk::default(),
            last: None,
            agents: AgentProcesses::default(),
            hand_agents,
            last_agents: Vec::new(),
            left: LeftBehind::default(),
            hand_left: channel().0,
            last_left: Vec::new(),
            follows: Follows::default(),
            hand_followed: channel().0,
            last_followed: Vec::new(),
        };
        reader.account.groups.insert(agent.id());
        let look = |reader: &mut Reader| {
            let processes = listing(&ps().expect("the machine's processes are listed"));
            reader.look_for_agents(&processes, true);
        };
        look(&mut reader);
        look(&mut reader);
        let handed: Vec<Vec<AgentProcess>> = agents.try_iter().collect();

        let group = rustix::process::Pid::from_raw(i32::try_from(agent.id()).expect("a pid"))
            .expect("a pid is not nothing");
        rustix::process::kill_process_group(group, rustix::process::Signal::KILL)
            .expect("the group is there to end");
        agent.wait().expect("it ends");
        look(&mut reader);

        assert_eq!(handed.len(), 1, "{handed:?}");
        assert_eq!(handed[0].len(), 1, "{handed:?}");
        assert_eq!(handed[0][0].program, "claude");
        assert_eq!(handed[0][0].task.as_deref(), Some("Play the whole game"));
        assert_eq!(agents.try_iter().collect::<Vec<_>>(), [Vec::new()]);
    }

    /// What a command put in the background inside `( … )` and left running
    /// once its shell ended is handed to the shell from the second look that
    /// finds it, read from the machine's own `ps`, and taken back once it is
    /// gone.
    #[cfg(unix)]
    #[test]
    fn what_a_command_left_running_is_handed_to_the_shell_until_it_ends() {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new("/bin/sh")
            .args(["-c", "( tail -f /dev/null & tail -f /dev/null & )"])
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("a shell starts");
        let group_id = command.id();
        command.wait().expect("the command's shell ends at once");
        let (hand_left, left) = channel();
        let mut reader = Reader {
            root: PathBuf::new(),
            leaders: channel().1,
            led: None,
            files: None,
            account: Account::new(1, true, None),
            records_read: RecordsRead::default(),
            walk: Walk::default(),
            last: None,
            agents: AgentProcesses::default(),
            hand_agents: channel().0,
            last_agents: Vec::new(),
            left: LeftBehind::default(),
            hand_left,
            last_left: Vec::new(),
            follows: Follows::default(),
            hand_followed: channel().0,
            last_followed: Vec::new(),
        };
        reader.account.groups.insert(group_id);
        let look = |reader: &mut Reader| {
            let processes = listing(&ps().expect("the machine's processes are listed"));
            reader.look_for_agents(&processes, true);
        };
        look(&mut reader);
        let first: Vec<Vec<LeftRunning>> = left.try_iter().collect();
        look(&mut reader);
        let second: Vec<Vec<LeftRunning>> = left.try_iter().collect();

        let group = rustix::process::Pid::from_raw(i32::try_from(group_id).expect("a pid"))
            .expect("a pid is not nothing");
        rustix::process::kill_process_group(group, rustix::process::Signal::KILL)
            .expect("the group is there to end");
        let gone = (0..50).find_map(|_| {
            std::thread::sleep(Duration::from_millis(20));
            look(&mut reader);
            left.try_iter().last()
        });

        assert_eq!(
            first,
            Vec::<Vec<LeftRunning>>::new(),
            "one look is not enough"
        );
        assert_eq!(second.len(), 1, "{second:?}");
        let commands: Vec<&str> = second[0].iter().map(|left| left.command.as_str()).collect();
        assert_eq!(commands, ["tail -f /dev/null", "tail -f /dev/null"]);
        assert_eq!(gone, Some(Vec::new()));
    }

    #[test]
    fn a_group_gone_from_a_listing_is_not_the_agents_when_its_id_comes_back() {
        let start = Instant::now();
        let mut account = Account::new(1, true, None);
        account.lead(100);
        account.read(
            whole_listing(&[at(100, 10, 100, 0), at(200, 100, 200, 0)]),
            Vec::new(),
            start,
        );
        // The command ended and its group with it.
        account.read(
            whole_listing(&[at(100, 10, 100, 0)]),
            Vec::new(),
            start + Duration::from_secs(2),
        );
        // The ids came round, and 200 leads a group nothing of the agent's
        // started: an operator's `!` command, say.
        let (cpu, memory) = account.read(
            whole_listing(&[
                at(100, 10, 100, 0),
                at(200, 1, 200, 0),
                at(201, 200, 200, 5),
            ]),
            Vec::new(),
            start + Duration::from_secs(4),
        );
        assert_eq!(memory.expect("a reading").processes, 1);
        assert_eq!(cpu.expect("a reading").time, Duration::ZERO);
    }

    #[test]
    fn a_listing_cut_short_forgets_no_group_and_no_backend() {
        let start = Instant::now();
        let mut account = Account::new(1, true, None);
        account.lead(100);
        account.lead(101);
        account.read(
            whole_listing(&[
                at(100, 10, 100, 30),
                at(101, 10, 101, 0),
                at(200, 101, 200, 0),
            ]),
            Vec::new(),
            start,
        );
        // Cut where `ps` printed more than is read: the first backend and
        // the group's process are past the cut, not gone.
        let cut = Listing {
            processes: &[at(101, 10, 101, 0)],
            whole: false,
        };
        account.read(Some(cut), Vec::new(), start + Duration::from_secs(2));
        let (cpu, memory) = account.read(
            whole_listing(&[
                at(100, 10, 100, 31),
                at(101, 10, 101, 0),
                at(300, 1, 200, 4),
            ]),
            Vec::new(),
            start + Duration::from_secs(4),
        );
        assert_eq!(memory.expect("a reading").processes, 3);
        assert_eq!(cpu.expect("a reading").time, Duration::from_secs(35));
    }

    #[test]
    fn what_ps_printed_is_whole_only_short_of_the_bound() {
        assert!(whole("1 0 1 0 0:00.01\n"));
        let bound = usize::try_from(PS_BYTES).expect("the bound fits");
        assert!(!whole(&" ".repeat(bound)));
    }

    #[test]
    fn a_backend_gone_from_a_listing_is_not_the_agents_when_its_id_comes_back() {
        let start = Instant::now();
        let mut account = Account::new(1, true, None);
        account.lead(100);
        account.read(whole_listing(&[at(100, 10, 100, 30)]), Vec::new(), start);
        account.lead(101);
        account.read(
            whole_listing(&[at(101, 10, 101, 2)]),
            Vec::new(),
            start + Duration::from_secs(2),
        );
        // 100 is something else's now, under launchd.
        let (cpu, memory) = account.read(
            whole_listing(&[at(101, 10, 101, 2), at(100, 1, 100, 50)]),
            Vec::new(),
            start + Duration::from_secs(4),
        );
        assert_eq!(memory.expect("a reading").processes, 1);
        assert_eq!(
            cpu.expect("a reading").time,
            Duration::from_secs(32),
            "the first backend's thirty seconds and the second's two"
        );
    }

    #[test]
    fn the_cpu_time_adds_the_backend_what_runs_and_what_ended_and_never_goes_back() {
        let start = Instant::now();
        let mut account = Account::new(4, true, None);
        account.lead(100);
        let (cpu, memory) = account.read(
            whole_listing(&[at(100, 10, 100, 3), at(200, 100, 200, 5)]),
            Vec::new(),
            start,
        );
        let cpu = cpu.expect("a listing says the CPU time");
        assert_eq!(cpu.time, Duration::from_secs(8));
        assert_eq!(cpu.busy, None, "one reading has nothing to divide by");
        assert!(!cpu.floor);
        let memory = memory.expect("a listing says the memory");
        assert_eq!((memory.now, memory.processes), ((100 + 200) * 1024, 2));

        // The command ended, and its record says it took six seconds, one
        // more than was seen of it.
        let ended = Measured {
            cpu: Duration::from_secs(6),
            peak: 900_000,
            wall: Duration::from_secs(2),
            pid: Some(200),
        };
        let (cpu, memory) = account.read(
            whole_listing(&[at(100, 10, 100, 4)]),
            vec![ended],
            start + Duration::from_secs(2),
        );
        let cpu = cpu.expect("a reading");
        assert_eq!(cpu.time, Duration::from_secs(10));
        // Two seconds of four processors, two seconds of CPU used — the
        // backend's one and the command's one not seen: a quarter.
        assert_eq!(cpu.busy, Some(0.25));
        assert_eq!(
            memory.expect("a reading").peak,
            900_000,
            "the command's own peak"
        );

        // Its processes gone with no record yet — one left in the
        // background ended — the time shown holds.
        let (cpu, _) = account.read(
            whole_listing(&[at(100, 10, 100, 4)]),
            Vec::new(),
            start + Duration::from_secs(4),
        );
        assert_eq!(cpu.expect("a reading").time, Duration::from_secs(10));
    }

    #[test]
    fn a_child_that_ended_inside_a_running_command_leaves_the_load_of_what_runs_now() {
        let start = Instant::now();
        let mut account = Account::new(1, true, None);
        account.lead(100);
        let compiling = [
            at(100, 10, 100, 0),
            at(200, 100, 200, 0),  // the wrapper
            at(201, 200, 200, 10), // a compiler ten seconds in
        ];
        account.read(whole_listing(&compiling), Vec::new(), start);
        // The compiler ended and its shell waited for it, so its ten seconds
        // are in no process listed; the next one kept the one processor busy.
        let next = [
            at(100, 10, 100, 0),
            at(200, 100, 200, 0),
            at(202, 200, 200, 2),
        ];
        let (cpu, _) = account.read(
            whole_listing(&next),
            Vec::new(),
            start + Duration::from_secs(2),
        );
        assert_eq!(cpu.expect("a reading").busy, Some(1.0));
    }

    #[test]
    fn a_command_that_ended_adds_what_was_not_seen_of_it_at_the_rate_it_ran() {
        let start = Instant::now();
        let mut account = Account::new(1, true, None);
        account.lead(100);
        account.read(
            whole_listing(&[
                at(100, 10, 100, 0),
                at(200, 100, 200, 0),
                at(201, 200, 200, 3),
            ]),
            Vec::new(),
            start,
        );
        // Ten seconds in all over twenty of running: three were seen, and the
        // seven never seen are counted at the twenty seconds' pace, over the
        // two seconds since the reading before.
        let ended = Measured {
            cpu: Duration::from_secs(10),
            peak: 0,
            wall: Duration::from_secs(20),
            pid: Some(200),
        };
        let (cpu, _) = account.read(
            whole_listing(&[at(100, 10, 100, 0)]),
            vec![ended],
            start + Duration::from_secs(2),
        );
        let cpu = cpu.expect("a reading");
        assert_eq!(cpu.busy, Some(0.35));
        assert_eq!(cpu.time, Duration::from_secs(10));

        // A command that began and ended between two readings was never
        // seen, and all of it ran in those two seconds.
        let quick = Measured {
            cpu: Duration::from_secs(1),
            peak: 0,
            wall: Duration::from_millis(1_500),
            pid: Some(300),
        };
        let (cpu, _) = account.read(
            whole_listing(&[at(100, 10, 100, 0)]),
            vec![quick],
            start + Duration::from_secs(4),
        );
        assert_eq!(cpu.expect("a reading").busy, Some(0.5));
    }

    #[test]
    fn a_record_that_names_no_process_adds_nothing_to_the_load() {
        let start = Instant::now();
        let mut account = Account::new(1, true, None);
        account.lead(100);
        account.read(whole_listing(&[at(100, 10, 100, 0)]), Vec::new(), start);
        let unnamed = Measured {
            cpu: Duration::from_secs(5),
            peak: 0,
            wall: Duration::from_secs(1),
            pid: None,
        };
        let (cpu, _) = account.read(
            whole_listing(&[at(100, 10, 100, 0)]),
            vec![unnamed],
            start + Duration::from_secs(2),
        );
        let cpu = cpu.expect("a reading");
        assert_eq!(cpu.busy, Some(0.0), "what of it was seen is not known");
        assert_eq!(cpu.time, Duration::from_secs(5));
    }

    #[test]
    fn records_read_while_the_processes_could_not_be_listed_still_count() {
        let start = Instant::now();
        let mut account = Account::new(1, true, None);
        account.lead(100);
        account.read(whole_listing(&[at(100, 10, 100, 0)]), Vec::new(), start);
        let ended = Measured {
            cpu: Duration::from_secs(2),
            peak: 0,
            wall: Duration::from_secs(1),
            pid: Some(200),
        };
        let unlisted = account.read(None, vec![ended], start + Duration::from_secs(2));
        assert_eq!(unlisted, (None, None));
        let (cpu, _) = account.read(
            whole_listing(&[at(100, 10, 100, 0)]),
            Vec::new(),
            start + Duration::from_secs(4),
        );
        let cpu = cpu.expect("a reading");
        assert_eq!(cpu.time, Duration::from_secs(2));
        assert_eq!(cpu.busy, Some(0.5), "two seconds over the four since");
    }

    #[test]
    fn a_backend_started_again_keeps_what_the_one_before_used() {
        let start = Instant::now();
        let mut account = Account::new(1, true, None);
        account.lead(100);
        account.read(whole_listing(&[at(100, 10, 100, 30)]), Vec::new(), start);
        account.lead(101);
        let (cpu, _) = account.read(
            whole_listing(&[at(101, 10, 101, 2)]),
            Vec::new(),
            start + Duration::from_secs(1),
        );
        assert_eq!(cpu.expect("a reading").time, Duration::from_secs(32));
    }

    #[test]
    fn without_the_wrapper_the_cpu_time_is_a_floor() {
        let mut account = Account::new(1, false, None);
        account.lead(100);
        let (cpu, _) = account.read(
            whole_listing(&[at(100, 10, 100, 3)]),
            Vec::new(),
            Instant::now(),
        );
        assert!(cpu.expect("a reading").floor);
    }

    #[test]
    fn the_memory_says_how_much_the_machine_has() {
        let mut account = Account::new(1, true, Some(16_000_000_000));
        account.lead(100);
        let (_, memory) = account.read(
            whole_listing(&[at(100, 10, 100, 3)]),
            Vec::new(),
            Instant::now(),
        );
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

    /// The peak a record of a command's end says, and none for a start.
    fn peak(record: &Record) -> Option<u64> {
        match record {
            Record::Ended(measured) => Some(measured.peak),
            Record::Started(_) => None,
        }
    }

    /// A run that started is followed until the record of its end, which is
    /// still counted as a command that ended; one that started and ended
    /// between two readings is never followed.
    #[test]
    fn a_run_is_followed_from_its_start_record_to_its_end_record() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let output = dir.path().join("run.output");
        std::fs::write(&output, "test a ... ok\n").expect("written");
        let (hand_followed, followed) = channel();
        let mut reader = Reader {
            root: PathBuf::new(),
            leaders: channel().1,
            led: None,
            files: None,
            account: Account::new(1, true, None),
            records_read: RecordsRead::default(),
            walk: Walk::default(),
            last: None,
            agents: AgentProcesses::default(),
            hand_agents: channel().0,
            last_agents: Vec::new(),
            left: LeftBehind::default(),
            hand_left: channel().0,
            last_left: Vec::new(),
            follows: Follows::default(),
            hand_followed,
            last_followed: Vec::new(),
        };
        let started = |pid| {
            Record::Started(crate::measure::Started {
                pid,
                output: output.clone(),
                command: "cargo test".to_owned(),
            })
        };
        let ended = |pid| {
            Record::Ended(Measured {
                cpu: Duration::from_secs(1),
                peak: 5,
                wall: Duration::from_secs(1),
                pid: Some(pid),
            })
        };
        assert_eq!(
            reader.follow(vec![started(1), started(2), ended(2)]),
            [Measured {
                cpu: Duration::from_secs(1),
                peak: 5,
                wall: Duration::from_secs(1),
                pid: Some(2),
            }]
        );
        reader.hand_followed();
        let handed = followed.try_iter().last().expect("the run is handed over");
        assert_eq!(handed.len(), 1, "only the run still going: {handed:?}");
        assert_eq!(handed[0].tally.passed, 1);
        reader.hand_followed();
        assert_eq!(
            followed.try_iter().count(),
            0,
            "nothing new, nothing handed"
        );
        assert_eq!(reader.follow(vec![ended(1)]).len(), 1);
        reader.hand_followed();
        assert_eq!(followed.try_iter().last(), Some(Vec::new()));
    }

    #[test]
    fn records_are_read_once_whole_lines_only_and_never_from_a_fifo() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let path = dir.path().join("commands");
        std::fs::write(&path, "1 1000000 5 10\nnot a record\n1 2000000 7 20\n1 3")
            .expect("written");
        let mut read = RecordsRead::default();
        let first = new_records(&path, &mut read);
        assert_eq!(first.iter().filter_map(peak).collect::<Vec<_>>(), [5, 7]);
        assert!(new_records(&path, &mut read).is_empty(), "nothing new");
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("opens");
        std::io::Write::write_all(&mut file, b"000000 9 30\n").expect("appended");
        assert_eq!(
            new_records(&path, &mut read)
                .iter()
                .filter_map(peak)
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
        let mut read = RecordsRead::default();
        assert!(new_records(&fifo, &mut read).is_empty());
    }

    /// A line longer than a look reads holds no record, and is passed over
    /// whole — what follows its first look's worth is not read as a line —
    /// so the records after it are still read.
    #[test]
    fn a_line_longer_than_a_look_is_passed_over_and_the_records_after_it_are_read() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let path = dir.path().join("commands");
        let mut bytes = b"1 1000000 5 10\n".to_vec();
        let longest = usize::try_from(RECORD_BYTES).expect("four mebibytes fit a usize");
        bytes.resize(bytes.len() + longest, b'x');
        bytes.extend_from_slice(b"1 3000000 9 30\n1 2000000 7 20\n");
        std::fs::write(&path, bytes).expect("written");

        let mut read = RecordsRead::default();
        let peaks: Vec<u64> = (0..4)
            .flat_map(|_| new_records(&path, &mut read))
            .filter_map(|record| peak(&record))
            .collect();
        assert_eq!(peaks, [5, 7]);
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
