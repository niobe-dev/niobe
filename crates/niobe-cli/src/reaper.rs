// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Ends what a session started when the session is ended by something it
//! cannot answer.
//!
//! A session stops the processes it started on its way out: the CLI and its
//! process group, every `!` command's group, the group of a `gh` asked for
//! the pull requests, and — once the CLI is gone, which ends them itself
//! unless it was killed — each group a command the CLI ran still holds
//! ([`crate::commands::Commands`]'s drop). SIGKILL gives it no way out
//! to take, and the groups it started are left running with nobody to see
//! them end. The CLI notices its standard input closing and leaves, but not
//! what it started — each shell command and hook it runs leads a group of
//! its own, in a session of its own — and a `!` command never notices
//! anything.
//!
//! So a `sh` of its own, in a process group of its own, is told each group
//! the session starts — and each group a command the CLI runs, a child of a
//! process in the CLI's group, is seen leading, up to a reading of
//! [`crate::sampler`] after it starts, but no daemon such a command started
//! with `setsid` —
//! and each it has seen end, and holds a pipe from the
//! session whose other end nothing else has. The pipe closes when the session
//! has gone however it went; `sh` reads the end of it, kills each `!`
//! command's own `sh` that is still running, asks every group it still knows
//! of to end, and kills what is left a second later. A session
//! that ends by its own way out has stopped every group it still knows of,
//! each looked at before it was signalled, by the time the last [`Reaper`]
//! is let go of, and kills that `sh` first, so that a group already stopped
//! — whose number, once empty, can be anyone's — is not signalled again.

use std::io::Write;
use std::path::Path;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

/// What the reaper runs: the groups are kept as a space-separated list, `+`
/// adds one and `-` takes one off, and the end of its input ends them all.
///
/// A group taken off is one the session saw empty. Its number can then be
/// given to a new process, which could lead a group of its own, so it is not
/// signalled on the session's behalf.
///
/// `!` adds a `!` command's group and also lists its leader, the line's own
/// `sh`, which is killed outright before its group is asked to end, as the
/// session's own quit does: a `sh` that traps SIGTERM would otherwise run the
/// next step of its line in the second before the group is killed. `=` takes
/// a leader off that list once its `sh` has ended, so that only a `sh` the
/// session started is ever killed by its number; the group stays listed, for
/// what the line put in the background.
///
/// The grace between the two is [`PAUSE`], replaced by [`watch`].
///
/// Each group is killed until a kill finds no one left in it, half a second
/// at most: on macOS at least, in a group of a few hundred processes whose
/// leader was forking, or waiting on one of them, a member was left alive
/// by the SIGKILL sent to the group, and ran on, handed to `launchd`, still
/// in it. A kill that finds the group empty signals nobody, so
/// a group that emptied is not signalled again.
const WATCH: &str = r#"groups=' '
shells=' '
while read -r line; do
  case $line in
    +*) groups="$groups${line#+} " ;;
    !*) g=${line#!}
        groups="$groups$g "
        shells="$shells$g " ;;
    =*) g=${line#=}
        case $shells in
          *" $g "*) shells="${shells%%" $g "*} ${shells#*" $g "}" ;;
        esac ;;
    -*) g=${line#-}
        case $groups in
          *" $g "*) groups="${groups%%" $g "*} ${groups#*" $g "}" ;;
        esac
        case $shells in
          *" $g "*) shells="${shells%%" $g "*} ${shells#*" $g "}" ;;
        esac ;;
  esac
done
[ "$groups" = ' ' ] && exit 0
for g in $shells; do kill -s KILL -- "$g" 2>/dev/null; done
for g in $groups; do kill -s TERM -- "-$g" 2>/dev/null; done
@pause@ 1
for g in $groups; do
  n=0
  while kill -s KILL -- "-$g" 2>/dev/null && [ $n -lt 50 ]; do
    @pause@ 0.01
    n=$((n+1))
  done
done
"#;

/// Where [`WATCH`] names the program its grace sleeps with.
const PAUSE: &str = "@pause@";

/// [`WATCH`], its grace slept by the `sleep` at `sleep`, by its whole path
/// and quoted, or else by the one on the system's own path (`command -p`).
///
/// The reaper runs where niobe was started, mostly the repository, where an
/// empty or relative entry of the operator's `PATH` finds a `sleep` the clone
/// commits, so `sleep` is never looked up there. `command -p` looks only in
/// the system's default directories, which on NixOS or Guix hold no `sleep`,
/// so it is the fallback for a `PATH` none of whose absolute entries holds
/// one, and a path that is not UTF-8 is not quoted here.
fn watch(sleep: Option<&Path>) -> String {
    let pause = sleep
        .and_then(Path::to_str)
        .map_or_else(|| "command -p sleep".to_owned(), crate::config::quoted);
    WATCH.replace(PAUSE, &pause)
}

/// The session's end of the reaper: what it is told the session has started,
/// and what it is told has ended. Cloned to everything that starts a process
/// group; the reaper ends once the last clone is dropped.
///
/// Told through a queue a thread of its own writes to the pipe, in the order
/// it was told, so that telling it never waits: it is told under the locks
/// the commands' thread takes to start and stop a command, and a reaper that
/// stopped reading would otherwise hold every command after up behind a full
/// pipe. A line still
/// queued when the session is killed outright is lost with it, which only a
/// reaper that is not reading leaves for longer than the write takes.
#[derive(Debug, Clone)]
pub struct Reaper(Arc<Mutex<Watcher>>);

#[derive(Debug)]
struct Watcher {
    sh: Child,
    /// The queue to the thread writing the pipe, which closes the pipe once
    /// this is dropped and what was queued before is written.
    told: Option<Sender<String>>,
}

impl Reaper {
    /// Starts the reaper, or says why it could not be.
    ///
    /// Its own process group, so that a signal sent to the operator's
    /// foreground group — which the session is in — does not end it before
    /// it has anything to do.
    pub fn start() -> std::io::Result<Self> {
        Self::pausing_with(crate::program::found("sleep").as_deref())
    }

    /// [`Reaper::start`], its grace slept by the `sleep` at `sleep` ([`watch`]).
    fn pausing_with(sleep: Option<&Path>) -> std::io::Result<Self> {
        let mut sh = crate::program::command(crate::commands::SH);
        sh.arg("-c")
            .arg(watch(sleep))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut sh, 0);
        Self::watching(sh.spawn()?)
    }

    /// The reaper `sh` is, told through a queue written to its standard input
    /// by a thread of its own; or why there is no such thread, `sh` killed.
    fn watching(mut sh: Child) -> std::io::Result<Self> {
        let told = match sh.stdin.take().map(written_on_a_thread).transpose() {
            Ok(told) => told,
            Err(error) => {
                let _ = sh.kill();
                let _ = sh.wait();
                return Err(error);
            }
        };
        Ok(Self(Arc::new(Mutex::new(Watcher { sh, told }))))
    }

    /// Tells the reaper the session has started the process group `group`
    /// leads.
    pub fn watch(&self, group: u32) {
        self.tell(format!("+{group}\n"));
    }

    /// Tells the reaper the session has started the `!` command whose `sh`
    /// leads the process group `leader`: that `sh` is killed outright before
    /// the group is asked to end, so that the line goes no further.
    pub fn watch_command(&self, leader: u32) {
        self.tell(format!("!{leader}\n"));
    }

    /// Tells the reaper the `sh` leading the command group `leader` has ended,
    /// told while it is still a zombie holding its number and before it is
    /// reaped. The group is still watched, for what that `sh` put in the
    /// background; the number is no longer killed as a process, since once
    /// the zombie is reaped and the group empties it can be given to
    /// anyone's.
    pub fn shell_ended(&self, leader: u32) {
        self.tell(format!("={leader}\n"));
    }

    /// Tells the reaper the group `group` leads has nobody left in it.
    pub fn forget(&self, group: u32) {
        self.tell(format!("-{group}\n"));
    }

    /// Closes the pipe as a session killed outright does, once what was told
    /// before is written, without killing the reaper first.
    #[cfg(test)]
    pub(crate) fn as_if_killed(&self) {
        if let Ok(mut watcher) = self.0.lock() {
            watcher.told = None;
        }
    }

    /// A reaper whose `sh` reads nothing, and that `sh`'s process id, for
    /// what tells a reaper that has stopped reading: once [`Self::fill`] has
    /// told it more than its pipe holds, whatever is told after it waits to
    /// be written until the `sh` is killed.
    #[cfg(test)]
    pub(crate) fn deaf() -> std::io::Result<(Self, u32)> {
        let sh = std::process::Command::new("sh")
            .arg("-c")
            .arg("exec sleep 600")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let pid = sh.id();
        Ok((Self::watching(sh)?, pid))
    }

    /// Tells the reaper more than its pipe holds.
    #[cfg(test)]
    pub(crate) fn fill(&self) {
        self.tell("\n".repeat(1 << 20));
    }

    fn tell(&self, line: String) {
        if let Ok(watcher) = self.0.lock()
            && let Some(told) = &watcher.told
        {
            // A reaper that has gone can do nothing for the session either
            // way, and the session's own way out still stops what it started.
            let _ = told.send(line);
        }
    }
}

/// A queue whose lines a thread of its own writes to `pipe` in order, until
/// the queue is dropped or the pipe's reader has gone; or why no thread could
/// be started.
fn written_on_a_thread(mut pipe: ChildStdin) -> std::io::Result<Sender<String>> {
    let (tell, told) = channel::<String>();
    std::thread::Builder::new()
        .name("reaper".to_owned())
        .spawn(move || {
            for line in told {
                if pipe.write_all(line.as_bytes()).is_err() {
                    return;
                }
            }
        })?;
    Ok(tell)
}

impl Drop for Watcher {
    /// Kills the reaper before its pipe closes: the session is ending by its
    /// own way out, which stops what it started, and the reaper reading the
    /// end of its input would signal those groups again.
    ///
    /// The queue is closed before the wait, which ends the thread writing the
    /// pipe and closes it, so that a reaper the kill did not reach ends on its
    /// own rather than leaving the wait for ever: a `wait` while the write end
    /// is open is waiting on a `sh` that is waiting on it.
    fn drop(&mut self) {
        let _ = self.sh.kill();
        drop(self.told.take());
        let _ = self.sh.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::Command;
    use std::process::{ChildStdout, ExitStatus};
    use std::time::{Duration, Instant};

    /// How long a test waits for something the reaper does. A `sh` takes a
    /// tenth of a second or more to start on an idle Mac and seconds on a
    /// loaded one, and the reaper starts one and forks a `sleep` before its
    /// SIGKILL, so a budget of a few seconds measures the machine rather than
    /// the reaper. Waiting returns as soon as the thing has happened; twenty
    /// seconds ran out under a load average of forty.
    const PATIENCE: Duration = Duration::from_secs(60);

    /// How long each group's `sleep` runs if nothing ends it: well past
    /// [`PATIENCE`], so a group can only have ended because it was signalled.
    const ASLEEP: &str = "300";

    /// A process leading a group of its own, as a `!` command is.
    fn group() -> Child {
        let mut sleep = Command::new("sleep");
        sleep.arg(ASLEEP).process_group(0);
        sleep.spawn().expect("sleep starts")
    }

    /// A group of one process that ignores SIGTERM, returned once it has said
    /// the trap is in place: a SIGTERM that arrives before the trap ends it,
    /// and no fixed wait is long enough for `sh` to start on a loaded machine.
    /// It then execs `sleep`, which keeps the ignored signal, so that nothing
    /// is left in the group to exit on its own when `sleep` is killed: the
    /// group is signalled one process at a time, and a `sh` could see its
    /// child killed and exit with 128 + 9 before its own turn came.
    fn group_ignoring_term() -> Child {
        let mut sh = Command::new("sh");
        sh.args([
            "-c",
            &format!("trap '' TERM; echo trapped; exec sleep {ASLEEP}"),
        ])
        .stdout(Stdio::piped())
        .process_group(0);
        let mut ignoring = sh.spawn().expect("sh starts");
        let mut said = String::new();
        BufReader::new(ignoring.stdout.take().expect("its output is piped"))
            .read_line(&mut said)
            .expect("sh says the trap is in place");
        assert_eq!(said, "trapped\n");
        ignoring
    }

    /// The session going the way SIGKILL takes it: the pipe closes, and the
    /// reaper is not killed first.
    fn session_killed(reaper: &Reaper) {
        let mut watcher = reaper.0.lock().expect("nothing else holds the reaper");
        watcher.told = None;
    }

    /// Whether the reaper's `sh` has exited, which it does only once it has
    /// sent every signal it is going to.
    fn reaper_ended_within(reaper: &Reaper, patience: Duration) -> bool {
        let until = Instant::now() + patience;
        while Instant::now() < until {
            let mut watcher = reaper.0.lock().expect("nothing else holds the reaper");
            if watcher
                .sh
                .try_wait()
                .expect("sh can be waited on")
                .is_some()
            {
                return true;
            }
            drop(watcher);
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn ended_within(child: &mut Child, patience: Duration) -> Option<ExitStatus> {
        let until = Instant::now() + patience;
        while Instant::now() < until {
            if let Some(status) = child.try_wait().expect("the child can be waited on") {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    /// A `!` command line, run as the shell runs one, whose `sh` traps
    /// SIGTERM and has a step after the one it waits on; returned once the
    /// trap is in place. The step after writes `ran` in `dir`.
    ///
    /// Its output is returned to be held open, as the shell holds a
    /// command's: a trap that prints to a closed pipe would end `sh` on
    /// SIGPIPE before it reached the next step.
    fn command_line_trapping_term(dir: &std::path::Path) -> (Child, BufReader<ChildStdout>) {
        let mut sh = Command::new("sh");
        sh.args([
            "-c",
            "exec 2>&1\neval \"$1\"",
            "sh",
            &format!("trap 'echo bye' TERM; echo trapped; sleep {ASLEEP}; touch ran"),
        ])
        .current_dir(dir)
        .stdout(Stdio::piped())
        .process_group(0);
        let mut line = sh.spawn().expect("sh starts");
        let mut said = String::new();
        let mut printed = BufReader::new(line.stdout.take().expect("its output is piped"));
        printed
            .read_line(&mut said)
            .expect("sh says the trap is in place");
        assert_eq!(said, "trapped\n");
        (line, printed)
    }

    /// A crowded group deaf to SIGTERM when the session is killed outright:
    /// on macOS one kill of it can leave a member alive, so the reaper kills
    /// the group again until it is empty.
    #[test]
    fn what_one_kill_of_a_crowded_group_missed_is_ended_too() {
        let _alone = crate::reaping::tests::forking_alone();
        let dir = tempfile::tempdir().expect("a scratch directory");
        let built = dir.path().join("built");
        let reaper = Reaper::start().expect("sh starts");
        let mut leaders: Vec<Child> = (0..1)
            .map(|_| {
                let mut sh = Command::new("/bin/sh");
                sh.args(["-c", &crate::reaping::tests::crowded_group(&built)])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0);
                let leader = sh.spawn().expect("sh starts");
                reaper.watch(leader.id());
                leader
            })
            .collect();
        crate::reaping::tests::built_within(&built, PATIENCE);

        session_killed(&reaper);
        assert!(
            reaper_ended_within(&reaper, PATIENCE),
            "the reaper never ended"
        );

        let survivors: Vec<u32> = leaders
            .iter_mut()
            .filter_map(|leader| {
                let _ = leader.wait();
                let group =
                    rustix::process::Pid::from_raw(i32::try_from(leader.id()).expect("a pid fits"))
                        .expect("a pid is positive");
                let gone = Instant::now() + Duration::from_secs(2);
                while rustix::process::test_kill_process_group(group).is_ok() {
                    if Instant::now() >= gone {
                        let _ = rustix::process::kill_process_group(
                            group,
                            rustix::process::Signal::KILL,
                        );
                        return Some(leader.id());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                None
            })
            .collect();
        assert_eq!(survivors, Vec::<u32>::new(), "groups something outlived");
    }

    /// The grace between the SIGTERM and the SIGKILL is waited out by the
    /// `sleep` found on an absolute entry of `PATH`, run by its whole path,
    /// quoted: `command -p` looks only in the system's default directories,
    /// which on NixOS or Guix hold no `sleep`, and would leave no grace.
    #[test]
    fn the_grace_is_waited_out_by_the_sleep_found_on_path_by_its_whole_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a scratch directory");
        let found = dir.path().join("a dir's name").join("sleep");
        std::fs::create_dir(found.parent().expect("the stand-in has a directory"))
            .expect("the scratch directory is writable");
        let slept = dir.path().join("slept");
        std::fs::write(
            &found,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\nexec /bin/sleep \"$@\"\n",
                slept.display()
            ),
        )
        .expect("the scratch directory is writable");
        std::fs::set_permissions(&found, std::fs::Permissions::from_mode(0o755))
            .expect("the mode can be set");
        let reaper = Reaper::pausing_with(Some(&found)).expect("sh starts");
        let mut started = group();
        reaper.watch(started.id());

        session_killed(&reaper);

        assert!(
            ended_within(&mut started, PATIENCE).is_some(),
            "the group outlived the session"
        );
        assert!(
            reaper_ended_within(&reaper, PATIENCE),
            "the reaper never ended"
        );
        // The grace comes first; the pauses between the kills of a group
        // that is not yet empty are slept by the same `sleep`.
        let slept = std::fs::read_to_string(&slept).expect("the sleep found was run");
        assert_eq!(slept.lines().next(), Some("1"), "{slept}");
        assert!(
            slept.lines().skip(1).all(|pause| pause == "0.01"),
            "{slept}"
        );
    }

    #[test]
    fn a_command_line_goes_no_further_when_the_session_is_killed() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let reaper = Reaper::start().expect("sh starts");
        let (mut line, _printed) = command_line_trapping_term(dir.path());
        reaper.watch_command(line.id());

        session_killed(&reaper);

        assert!(
            reaper_ended_within(&reaper, PATIENCE),
            "the reaper never ended"
        );
        let status = ended_within(&mut line, PATIENCE).expect("the line outlived the session");
        assert_eq!(
            status.signal(),
            Some(9),
            "the line's sh ended on something other than SIGKILL: {status:?}"
        );
        assert!(
            !dir.path().join("ran").exists(),
            "the command line ran its next step after the session was killed"
        );
    }

    /// Once a command's `sh` has ended, its number leads only what it put in
    /// the background, which is asked to end and given its grace.
    #[test]
    fn a_command_group_whose_shell_has_ended_is_asked_to_end_first() {
        let reaper = Reaper::start().expect("sh starts");
        let mut started = group();
        reaper.watch_command(started.id());
        reaper.shell_ended(started.id());

        session_killed(&reaper);

        let status = ended_within(&mut started, PATIENCE).expect("the group outlived the session");
        assert_eq!(
            status.signal(),
            Some(15),
            "the group ended on something other than SIGTERM: {status:?}"
        );
    }

    #[test]
    fn a_group_the_session_started_ends_when_the_session_is_killed() {
        let reaper = Reaper::start().expect("sh starts");
        let mut started = group();
        reaper.watch(started.id());

        session_killed(&reaper);

        assert!(
            ended_within(&mut started, PATIENCE).is_some(),
            "the group outlived the session"
        );
    }

    #[test]
    fn a_group_the_session_started_is_asked_to_end_before_it_is_killed() {
        let reaper = Reaper::start().expect("sh starts");
        let mut started = group();
        reaper.watch(started.id());

        session_killed(&reaper);

        let status = ended_within(&mut started, PATIENCE).expect("the group outlived the session");
        assert_eq!(
            status.signal(),
            Some(15),
            "the group ended on something other than SIGTERM: {status:?}"
        );
    }

    #[test]
    fn the_reaper_leads_a_process_group_of_its_own() {
        let reaper = Reaper::start().expect("sh starts");
        let watcher = reaper.0.lock().expect("nothing else holds the reaper");
        let pid = rustix::process::Pid::from_child(&watcher.sh);

        assert_eq!(
            rustix::process::getpgid(Some(pid)).expect("the reaper's group can be read"),
            pid
        );
    }

    #[test]
    fn a_group_that_will_not_end_when_asked_is_killed_a_second_later() {
        let reaper = Reaper::start().expect("sh starts");
        let mut ignoring = group_ignoring_term();
        reaper.watch(ignoring.id());

        session_killed(&reaper);

        let status = ended_within(&mut ignoring, PATIENCE)
            .expect("a group that ignores SIGTERM outlived the session");
        assert_eq!(
            status.signal(),
            Some(9),
            "the group ended on something other than SIGKILL: {status:?}"
        );
    }

    #[test]
    fn a_group_the_session_saw_end_is_not_signalled() {
        let reaper = Reaper::start().expect("sh starts");
        let mut forgotten = group();
        let mut watched = group();
        reaper.watch(forgotten.id());
        reaper.watch(watched.id());
        reaper.forget(forgotten.id());

        session_killed(&reaper);

        assert!(ended_within(&mut watched, PATIENCE).is_some());
        assert!(
            reaper_ended_within(&reaper, PATIENCE),
            "the reaper never ended"
        );
        assert!(
            ended_within(&mut forgotten, Duration::from_millis(500)).is_none(),
            "a group taken off the list was signalled"
        );
        let _ = forgotten.kill();
        let _ = forgotten.wait();
    }

    #[test]
    fn a_session_that_ends_its_own_way_leaves_its_groups_to_itself() {
        let reaper = Reaper::start().expect("sh starts");
        let mut started = group();
        reaper.watch(started.id());

        drop(reaper);

        assert!(
            ended_within(&mut started, Duration::from_millis(1500)).is_none(),
            "the reaper signalled a group the session was left to stop"
        );
        let _ = started.kill();
        let _ = started.wait();
    }

    /// By the time the last clone is dropped on a session's own way out, the
    /// commands have stopped every group still occupied and let go of every
    /// group seen empty, whose number can then be anyone's: what the reaper
    /// still lists is stopped or not the session's, and it signals none of
    /// it. The group here stands for one of those; that the quit stops what
    /// is still running is the commands' tests' to show.
    #[test]
    fn dropping_the_last_reaper_returns_promptly_and_signals_nothing() {
        let reaper = Reaper::start().expect("sh starts");
        let mut started = group();
        reaper.watch(started.id());
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(reaper);
            let _ = done.send(());
        });

        assert!(
            finished.recv_timeout(PATIENCE).is_ok(),
            "dropping the reaper did not return"
        );
        assert!(
            ended_within(&mut started, Duration::from_millis(1500)).is_none(),
            "dropping the reaper signalled a group the session was left to stop"
        );
        let _ = started.kill();
        let _ = started.wait();
    }
}
