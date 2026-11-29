// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The checked-out branch's pull requests, as `gh` answers for them.
//!
//! The one network call Niobe makes that is not a backend's: off unless the
//! user's own config turns `[changes] pull_requests` on, and then made by the
//! official `gh` CLI with whatever sign-in it already holds, never with
//! anything Niobe reads of it. Asked only of `github.com`, by the repository
//! the branch's upstream remote names — so a clone cannot point it at a host
//! of its choosing — and only where the branch has an upstream, since a
//! branch nobody pushed has no pull request.
//!
//! Asked on a thread of its own, since GitHub can take seconds to answer and
//! the repository's reads go on meanwhile: again when the branch or how far
//! it is ahead of its upstream changes — a commit or a push — and otherwise
//! every [`EVERY`], which is how a merge made on GitHub reaches the pane.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use niobe_tui::app::{PullRequest, PullRequests, PullState, Repo};

/// How often the pull requests are asked for again while nothing here moved.
const EVERY: Duration = Duration::from_secs(120);

/// How long `gh` may take to answer before it is killed and the pane says so.
const DEADLINE: Duration = Duration::from_secs(15);

/// The most of what `gh` prints that is read: ten pull requests' numbers,
/// states and titles are a few kilobytes.
const PRINTED_BYTES: u64 = 1024 * 1024;

/// The most of what a `gh` that failed said about it that is read.
const SAID_BYTES: u64 = 4 * 1024;

/// The most pull requests listed: the branch's newest.
const LISTED: usize = 10;

/// What the reading thread asks for: the pull requests of `branch`, as far
/// ahead of its upstream as it is. A change in either is a commit or a push.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Wanted {
    branch: String,
    ahead: u32,
}

/// The reading thread's side of the thread that asks `gh`.
#[derive(Debug)]
pub(crate) struct Pulls {
    ask: Sender<Wanted>,
    answers: Receiver<(Wanted, PullRequests)>,
    /// What was last asked for, and when.
    asked: Option<(Wanted, Instant)>,
    /// What the pane shows now.
    now: PullRequests,
}

impl Pulls {
    /// Starts the thread that asks `gh` about the repository at `root`.
    ///
    /// Its answers are taken in by the next read, a few seconds later at
    /// most, rather than waking the reading thread: a sender of that
    /// thread's own wake-up held here would keep it from ever hearing that
    /// the shell has gone.
    pub(crate) fn start(root: &Path) -> Self {
        let (ask, asked) = channel();
        let (answered, answers) = channel();
        let root = root.to_path_buf();
        std::thread::spawn(move || keep_asking(&root, &asked, &answered));
        Self {
            ask,
            answers,
            asked: None,
            now: PullRequests::Unasked,
        }
    }

    /// What the pane is to show of the pull requests beside `repo`, a read
    /// just made, asking for them again where it moved or [`EVERY`] has
    /// passed.
    pub(crate) fn beside(&mut self, repo: &Repo) -> PullRequests {
        let wanted = wanted(repo);
        for (answered, pulls) in self.answers.try_iter() {
            // An answer for a branch since left is not this one's; one asked
            // before the last commit or push is, until the next replaces it.
            if wanted
                .as_ref()
                .is_some_and(|wanted| wanted.branch == answered.branch)
            {
                self.now = pulls;
            }
        }
        let Some(wanted) = wanted else {
            self.asked = None;
            self.now = PullRequests::Unasked;
            return self.now.clone();
        };
        let due = match &self.asked {
            Some((asked, at)) if *asked == wanted => at.elapsed() >= EVERY,
            // The same branch's list stays on screen until the new answer
            // replaces it: a commit or a push changes little of it.
            Some((asked, _)) if asked.branch == wanted.branch => true,
            // Another branch's list is not this one's.
            Some(_) | None => {
                self.now = PullRequests::Asking;
                true
            }
        };
        if due && self.ask.send(wanted.clone()).is_ok() {
            self.asked = Some((wanted, Instant::now()));
        }
        self.now.clone()
    }
}

/// What to ask for beside `repo`: its branch, where it has an upstream.
fn wanted(repo: &Repo) -> Option<Wanted> {
    Some(Wanted {
        branch: repo.branch.clone()?,
        ahead: repo.ahead?,
    })
}

/// Answers what the reading thread asks, the newest of what is waiting each
/// time, until it is gone.
fn keep_asking(root: &Path, asked: &Receiver<Wanted>, answered: &Sender<(Wanted, PullRequests)>) {
    // The one network program Niobe runs, which `cargo xtask layering`
    // allows on this line alone.
    let gh = Path::new("gh");
    while let Ok(first) = asked.recv() {
        let wanted = asked.try_iter().last().unwrap_or(first);
        let pulls = match crate::repo::upstream_on_github(root, &wanted.branch) {
            Ok(Some((repository, head))) => listed(&gh_pr_list(gh, (&repository, &head), DEADLINE)),
            Ok(None) => PullRequests::Unasked,
            Err(why) => PullRequests::Failed(why),
        };
        if answered.send((wanted, pulls)).is_err() {
            return;
        }
    }
}

/// What the pane shows of what `gh` answered.
fn listed(answer: &Result<Vec<u8>, String>) -> PullRequests {
    match answer {
        Ok(printed) => match pull_requests(printed) {
            Ok(pulls) => PullRequests::Read(pulls),
            Err(why) => PullRequests::Failed(why),
        },
        Err(why) => PullRequests::Failed(why.clone()),
    }
}

/// `gh pr list` for the pull requests whose head is `head` in `repository`,
/// `github.com/<owner>/<name>`, as JSON, from the `gh` at `program`.
///
/// Run where no repository is, with the repository named, so `gh` reads no
/// git config of the clone's to find it; with no terminal and nothing to
/// prompt on; and in a process group of its own, killed whole past
/// `deadline`.
fn gh_pr_list(
    program: &Path,
    (repository, head): (&str, &str),
    deadline: Duration,
) -> Result<Vec<u8>, String> {
    let mut command = Command::new(program);
    command
        .args(["pr", "list", "--state", "all", "--json"])
        .arg("number,title,state,isDraft")
        .arg(format!("--limit={LISTED}"))
        .arg(format!("--repo={repository}"))
        .arg(format!("--head={head}"))
        .current_dir(neutral_dir())
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .env("GH_SPINNER_DISABLED", "1")
        .env("NO_COLOR", "1")
        .env_remove("GH_REPO")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    own_group(&mut command);
    let mut child = command.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "gh is not installed".to_owned(),
        _ => format!("cannot run gh: {e}"),
    })?;
    let stdout = drained(child.stdout.take(), PRINTED_BYTES);
    let stderr = drained(child.stderr.take(), SAID_BYTES);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) | Err(_) => break None,
        }
    };
    let Some(status) = status else {
        // Reaped before the group is ended, so the leader's zombie is not
        // what keeps [`end_group`] signalling it for its whole bound.
        let _ = child.kill();
        let _ = child.wait();
        end_group(&child);
        return Err(format!("gh did not answer in {} s", deadline.as_secs()));
    };
    end_group(&child);
    let printed = stdout
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    let said = stderr
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    match status.success() {
        true => Ok(printed),
        false => Err(first_line(&said).unwrap_or_else(|| format!("gh failed: {status}"))),
    }
}

/// A directory that holds no repository of the operator's, for `gh` to run
/// in.
fn neutral_dir() -> PathBuf {
    std::env::temp_dir()
}

/// What `pipe` carries, read on a thread of its own up to `bound` bytes.
pub(crate) fn drained(
    pipe: Option<impl std::io::Read + Send + 'static>,
    bound: u64,
) -> Option<std::thread::JoinHandle<Vec<u8>>> {
    pipe.map(|pipe| {
        std::thread::spawn(move || {
            let mut read = Vec::new();
            let _ = pipe.take(bound).read_to_end(&mut read);
            read
        })
    })
}

/// The first line of what a failed `gh` said that holds anything.
fn first_line(said: &[u8]) -> Option<String> {
    String::from_utf8_lossy(said)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// The pull requests `gh pr list --json number,title,state,isDraft` printed,
/// in its order, no more than [`LISTED`]; a state it names that is not one
/// of GitHub's is refused rather than guessed.
fn pull_requests(printed: &[u8]) -> Result<Vec<PullRequest>, String> {
    let read: serde_json::Value = serde_json::from_slice(printed)
        .map_err(|_| "gh answered something unreadable".to_owned())?;
    let listed = read
        .as_array()
        .ok_or_else(|| "gh answered something other than a list".to_owned())?;
    listed.iter().take(LISTED).map(pull_request).collect()
}

/// One pull request of what `gh` listed.
fn pull_request(pull: &serde_json::Value) -> Result<PullRequest, String> {
    let number = pull["number"]
        .as_u64()
        .ok_or_else(|| "gh listed a pull request with no number".to_owned())?;
    let state = match (pull["state"].as_str(), pull["isDraft"].as_bool()) {
        (Some("OPEN"), Some(true)) => PullState::Draft,
        (Some("OPEN"), _) => PullState::Open,
        (Some("MERGED"), _) => PullState::Merged,
        (Some("CLOSED"), _) => PullState::Closed,
        _ => return Err(format!("gh named no state GitHub has for #{number}")),
    };
    Ok(PullRequest {
        number,
        state,
        title: pull["title"].as_str().unwrap_or_default().to_owned(),
    })
}

#[cfg(unix)]
fn own_group(command: &mut Command) {
    std::os::unix::process::CommandExt::process_group(command, 0);
}

#[cfg(not(unix))]
fn own_group(_command: &mut Command) {}

/// Kills what is left of the process group `child` leads: a `gh` that
/// answered may have left a `git` it started, and one past its deadline is
/// killed with all of it. Signalled until the group is gone or
/// [`GROUP_KILLS`] times, ten milliseconds apart, so a second at most, spent
/// only on the thread that asks `gh`; called once the leader is reaped, so
/// the group is gone once what it started is.
#[cfg(unix)]
fn end_group(child: &std::process::Child) {
    let group = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    let Some(group) = group else {
        return;
    };
    // Again until nothing is left, and only that ends it: macOS refuses a
    // group's signal with `EPERM` while the group still holds a process on
    // its way out, which a loop that stopped at any error read as a group
    // already gone.
    for _ in 0..GROUP_KILLS {
        match rustix::process::kill_process_group(group, rustix::process::Signal::KILL) {
            Err(rustix::io::Errno::SRCH) => return,
            Ok(()) | Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// The most times a group is signalled before what is left of it is left.
#[cfg(unix)]
const GROUP_KILLS: usize = 100;

#[cfg(not(unix))]
fn end_group(_child: &std::process::Child) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in `gh` in `dir` that runs `body` as `sh`, and leaves its
    /// arguments in `args.txt` beside it.
    fn stand_in(dir: &Path, body: &str) -> PathBuf {
        let script = dir.join("gh");
        let args = dir.join("args.txt");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n{body}\n",
                args.display()
            ),
        )
        .expect("the script is written");
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("the script is made runnable");
        script
    }

    /// `gh` is asked for the branch's pull requests in the repository named,
    /// every argument in one piece, and what it lists is read in its order,
    /// a draft told from an open one.
    #[test]
    fn gh_is_asked_for_the_branchs_pull_requests_and_its_list_is_read() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let gh = stand_in(
            dir.path(),
            r#"echo '[{"number":31,"title":"fix: own","state":"OPEN","isDraft":false},
{"number":30,"title":"wip","state":"OPEN","isDraft":true},
{"number":27,"title":"landed","state":"MERGED","isDraft":false},
{"number":25,"title":"no","state":"CLOSED","isDraft":false}]'"#,
        );
        let answer = gh_pr_list(&gh, ("github.com/o/n", "a b"), DEADLINE);
        let PullRequests::Read(pulls) = listed(&answer) else {
            panic!("not read: {answer:?}");
        };
        let read: Vec<(u64, PullState, &str)> = pulls
            .iter()
            .map(|pull| (pull.number, pull.state, pull.title.as_str()))
            .collect();
        assert_eq!(
            read,
            [
                (31, PullState::Open, "fix: own"),
                (30, PullState::Draft, "wip"),
                (27, PullState::Merged, "landed"),
                (25, PullState::Closed, "no"),
            ]
        );
        let args = std::fs::read_to_string(dir.path().join("args.txt")).expect("gh left them");
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            [
                "pr",
                "list",
                "--state",
                "all",
                "--json",
                "number,title,state,isDraft",
                "--limit=10",
                "--repo=github.com/o/n",
                "--head=a b",
            ]
        );
    }

    /// A `gh` that fails is said by the first line it gave its reason on, and
    /// one that is not there says so.
    #[test]
    fn a_gh_that_fails_or_is_missing_says_why() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let failing = stand_in(
            dir.path(),
            "printf '\\nTo get started with GitHub CLI, please run:  gh auth login\\nmore\\n' >&2; exit 4",
        );
        assert_eq!(
            listed(&gh_pr_list(&failing, ("github.com/o/n", "b"), DEADLINE)),
            PullRequests::Failed(
                "To get started with GitHub CLI, please run:  gh auth login".to_owned()
            )
        );
        assert_eq!(
            listed(&gh_pr_list(
                &dir.path().join("absent"),
                ("github.com/o/n", "b"),
                DEADLINE
            )),
            PullRequests::Failed("gh is not installed".to_owned())
        );
    }

    /// A `gh` that never answers is given up on at its deadline, which is
    /// said, rather than waited on.
    #[test]
    fn a_gh_that_never_answers_is_given_up_on_at_its_deadline() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let hanging = stand_in(dir.path(), "sleep 30");
        let started = Instant::now();
        let answer = gh_pr_list(&hanging, ("github.com/o/n", "b"), Duration::from_secs(1));
        assert_eq!(answer, Err("gh did not answer in 1 s".to_owned()));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "it was waited on"
        );
    }

    /// What a `gh` that never answers started is killed with it.
    ///
    /// Run by hand (`-- --ignored`): it holds alone and fails with the group
    /// left unsignalled, but on a machine under the load of a whole gate a
    /// process started in the group has outlived its group's `SIGKILL`, as
    /// the driver's test of the CLI's group has, and why is not known yet.
    #[test]
    #[ignore = "a process outlives its group's SIGKILL under a loaded gate; see the doc comment"]
    fn what_a_gh_that_never_answers_started_is_killed_with_it() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let marker = dir.path().join("outlived");
        let ready = dir.path().join("ready");
        let hanging = stand_in(
            dir.path(),
            &format!(
                "(sleep 4; touch '{}') & touch '{}'; sleep 30",
                marker.display(),
                ready.display()
            ),
        );
        let answer = gh_pr_list(&hanging, ("github.com/o/n", "b"), Duration::from_secs(2));
        assert_eq!(answer, Err("gh did not answer in 2 s".to_owned()));
        assert!(
            ready.exists(),
            "the stand-in had not started in two seconds"
        );
        std::thread::sleep(Duration::from_secs(4));
        assert!(!marker.exists(), "what gh started outlived its deadline");
    }

    /// Pulls whose thread is the test: what it is asked, and where to answer.
    fn by_hand() -> (Pulls, Receiver<Wanted>, Sender<(Wanted, PullRequests)>) {
        let (ask, asked) = channel();
        let (answer, answers) = channel();
        let pulls = Pulls {
            ask,
            answers,
            asked: None,
            now: PullRequests::Unasked,
        };
        (pulls, asked, answer)
    }

    fn on(branch: &str, ahead: Option<u32>) -> Repo {
        Repo {
            branch: Some(branch.to_owned()),
            ahead,
            ..Repo::default()
        }
    }

    /// The pull requests are asked for once a branch has an upstream, and
    /// again only once a commit or a push moves how far ahead it is or the
    /// branch changes; the list on screen stays through a commit, and goes
    /// with the branch, an answer for the branch left behind passed over.
    #[test]
    fn the_pull_requests_are_asked_for_again_only_when_the_branch_moves() {
        let (mut pulls, asked, answer) = by_hand();
        let wanted = |branch: &str, ahead| Wanted {
            branch: branch.to_owned(),
            ahead,
        };
        assert_eq!(pulls.beside(&on("alone", None)), PullRequests::Unasked);
        assert!(
            asked.try_recv().is_err(),
            "a branch with no upstream has none"
        );

        assert_eq!(pulls.beside(&on("main", Some(0))), PullRequests::Asking);
        assert_eq!(asked.try_iter().collect::<Vec<_>>(), [wanted("main", 0)]);
        assert_eq!(pulls.beside(&on("main", Some(0))), PullRequests::Asking);
        assert!(asked.try_recv().is_err(), "asked twice for the same");

        let one = PullRequests::Read(vec![PullRequest {
            number: 1,
            state: PullState::Open,
            title: "t".to_owned(),
        }]);
        answer
            .send((wanted("main", 0), one.clone()))
            .expect("it is listening");
        assert_eq!(pulls.beside(&on("main", Some(0))), one);

        assert_eq!(
            pulls.beside(&on("main", Some(1))),
            one,
            "kept through a commit"
        );
        assert_eq!(asked.try_iter().collect::<Vec<_>>(), [wanted("main", 1)]);

        assert_eq!(pulls.beside(&on("feature", Some(0))), PullRequests::Asking);
        answer
            .send((wanted("main", 1), one.clone()))
            .expect("it is listening");
        assert_eq!(
            pulls.beside(&on("feature", Some(0))),
            PullRequests::Asking,
            "main's answer is not feature's"
        );
    }

    /// What `gh` answered that is not a list of pull requests in GitHub's
    /// states is refused rather than drawn as some.
    #[test]
    fn an_answer_that_is_not_a_list_of_pull_requests_is_refused() {
        assert_eq!(
            pull_requests(b"not json"),
            Err("gh answered something unreadable".to_owned())
        );
        assert_eq!(
            pull_requests(b"{}"),
            Err("gh answered something other than a list".to_owned())
        );
        assert_eq!(
            pull_requests(br#"[{"number":3,"state":"PENDING"}]"#),
            Err("gh named no state GitHub has for #3".to_owned())
        );
        assert_eq!(pull_requests(b"[]"), Ok(Vec::new()));
        let many: Vec<String> = (0..40)
            .map(|n| format!(r#"{{"number":{n},"title":"t","state":"OPEN","isDraft":false}}"#))
            .collect();
        let many = format!("[{}]", many.join(","));
        assert_eq!(pull_requests(many.as_bytes()).map(|p| p.len()), Ok(LISTED));
    }
}
