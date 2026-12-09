// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Where a standing answer the operator gives is written.
//!
//! The repository's own config, `.niobe/config.toml`, and not the user's: a
//! rule is made about the work in front of the operator — this repository's
//! commands, this repository's files — and a repository's file is committable,
//! so a rule made once is a rule the next person working here does not have to
//! make again. A rule that should hold everywhere goes in the user's file by
//! hand, where it can be seen alongside everything else it covers.

use std::path::{Path, PathBuf};
use std::time::Instant;

use niobe_config::Remembered;
use niobe_config::trust::Trusted;
use niobe_core::permission::Rule;
use niobe_tui::rules::{Kept, Reach, Rules, RulesError};

use crate::writer::Writer;

/// Writes rules into the config of the repository rooted at a path.
#[derive(Debug, Clone)]
pub struct ConfigRules {
    /// The repository the rules are about, which the file written must stay
    /// inside.
    root: PathBuf,
    path: PathBuf,
    /// Where this machine records the config files it has trusted, so that a
    /// file Niobe itself edits does not lose the operator's decision about it.
    trust: Option<PathBuf>,
    /// Whether the load this session started with withheld the file: its
    /// text, a file it names or a profile it replaces was not trusted as it
    /// stood, and the next load withholds it for as long as that holds.
    withheld: bool,
    /// Whether the record trusted the file's text when the load withheld it,
    /// so that something else it names was what was not trusted. Where the
    /// text was not, a record that trusts it now is `niobe trust` run since.
    text_trusted_when_withheld: bool,
}

impl ConfigRules {
    /// Rules kept in the config of the repository rooted at `root`, whether or
    /// not that file exists yet.
    pub fn at(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            path: crate::repo::config_path(root),
            trust: crate::config::trust_path(),
            withheld: false,
            text_trusted_when_withheld: false,
        }
    }

    /// These rules, for a session whose load withheld the file where
    /// `withheld` says so.
    ///
    /// The load decides on the file's text, the files it names as they then
    /// were and the profiles it replaces; asked again on every answer, that
    /// would hash a plugin directory and wait on `git` on the loop that
    /// draws the screen. A file withheld at the start stays withheld until
    /// the operator trusts it, which `niobe trust` does outside the session.
    ///
    /// Read once, as the session starts: whether the record trusted the
    /// file's text then, which tells `niobe trust` run since from a file
    /// that names something still untrusted.
    pub fn withheld(mut self, withheld: bool) -> Self {
        self.withheld = withheld;
        self.text_trusted_when_withheld = withheld
            && niobe_config::read::text(&self.path).is_ok_and(|text| self.record_trusts(&text));
        self
    }

    /// Whether the next session lays the file on whole, holding `text`: the
    /// record trusts this text, and the load did not withhold the file, or
    /// withheld it for its text alone, which the operator has trusted since.
    fn trusted(&self, text: &str) -> bool {
        self.record_trusts(text) && (!self.withheld || !self.text_trusted_when_withheld)
    }

    /// Whether the record trusts the file holding `text`.
    fn record_trusts(&self, text: &str) -> bool {
        let Some(record) = &self.trust else {
            return false;
        };
        Trusted::read(record).is_ok_and(|trusted| trusted.trusts(&self.path, text))
    }

    /// Records the file, holding exactly `text`, as trusted: the rule
    /// reaches the next session, or, where the record could not be brought
    /// up to date — its lock held past the wait, a disk that refused it — the
    /// file is asked about again. The rule is in the file either way, and
    /// saying it was not would be false.
    fn retrust(&self, text: &str) -> Reach {
        let Some(record) = &self.trust else {
            return Reach::NextSession;
        };
        match Trusted::update(record, |trusted| trusted.trust(&self.path, text)) {
            Ok(_) => Reach::NextSession,
            Err(error) => Reach::TrustNotRecorded(error.to_string()),
        }
    }

    /// Keeps the operator's decision about the file across a rule Niobe
    /// wrote into it, deciding from the two texts the write itself read and
    /// left, never from a read made afterwards: by then another writer — a
    /// pull, an editor — could have changed the file, and what it wrote would
    /// be trusted unread. Run while the write still holds the file's lock, so
    /// that another session's rule cannot land between the two and be judged
    /// against a record that has not caught up with this one.
    ///
    /// Says how far the rule reaches: a file nobody trusted is withheld from
    /// the next session whether or not this write changed it, so a rule in it
    /// waits on `niobe trust`. So does a file this write creates in a session
    /// that was withheld all the same — for the `claude` CLI's own settings
    /// in the repository, which nobody trusted — since it is laid on with
    /// them and trusted with them: recorded here, it would read to the next
    /// rule as one the operator had trusted since.
    fn keep_trust(&self, remembered: &Remembered) -> Reach {
        let Some(before) = &remembered.before else {
            if self.withheld {
                return Reach::UntilTrusted;
            }
            return self.retrust(&remembered.after);
        };
        if !self.trusted(before) {
            return Reach::UntilTrusted;
        }
        if before != &remembered.after {
            return self.retrust(&remembered.after);
        }
        Reach::NextSession
    }
}

impl ConfigRules {
    /// Adds `rule` to the repository's config, keeping the operator's decision
    /// about that file where they had made one.
    ///
    /// The write is Niobe's own and adds one permission the operator just
    /// granted: it cannot introduce an `env`, an `args`, a `settings` or an
    /// `auth_refresh`,
    /// because splicing the `allow` array is all it does. Leaving the file
    /// untrusted here would take a profile's environment away in the middle of
    /// a session, for a change the operator asked for and Niobe made.
    ///
    /// A file this write creates holds nothing but the operator's own answer,
    /// so it is trusted too — untrusted, the rule would be withheld from the
    /// next session — but in a session withheld for the CLI's own settings,
    /// which it is trusted together with. A file that was there and not trusted stays that way —
    /// trusting it here would put in force whatever else a clone wrote in it —
    /// so the rule holds for this session and waits on `niobe trust` after.
    ///
    /// A file that leads outside the repository, or into its git directory,
    /// is not written: see [`crate::repo::writes_inside`]. Nor is a config
    /// that is itself a link ([`not_a_link`]).
    ///
    /// Waits on the file's lock, and flushes to the disk: the shell is handed
    /// [`Background`], which does this on a thread of its own.
    pub fn remember(&mut self, rule: &Rule) -> Result<Reach, RulesError> {
        not_a_link(&self.path)?;
        crate::repo::writes_inside(&self.root, &self.path)?;
        // Asked again once the lock is held: the wait for it gives whoever
        // can write in the repository time to swap `.niobe/` or the file
        // for a link.
        let root = self.root.clone();
        let config = self.path.clone();
        niobe_config::remember_checked_then(
            &self.path,
            rule,
            |path| {
                not_a_link(&config)?;
                crate::repo::writes_inside(&root, path)
            },
            |remembered| self.keep_trust(remembered),
        )
        .map_err(|error| error.to_string().into())
    }
}

/// Refuses a rule's write where the config at `path` is a link.
///
/// The file niobe keeps a standing answer in is `.niobe/config.toml` itself.
/// A clone chooses its links, and one committed there to another file of
/// the repository — a `Cargo.toml`, a `.cargo/config.toml` — would have the
/// answer spliced into that file, a tracked one the next commit takes with
/// it. The `.niobe` directory may still be a link to one inside the
/// repository, as the session store's may.
fn not_a_link(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "{} is a link; niobe writes a standing answer only into that file itself, \
             never into the file a link there leads to",
            path.display()
        )),
        Ok(_) | Err(_) => Ok(()),
    }
}

/// [`ConfigRules`] kept on a thread of their own, as the shell's [`Rules`]:
/// the loop hands each rule over and goes on drawing, and is told how it was
/// kept on a later tick.
#[derive(Debug)]
pub struct Background {
    writer: Writer<Rule, (Rule, Kept)>,
    /// Rules no thread took, with why, until the loop asks.
    refused: Vec<(Rule, Kept)>,
}

impl Background {
    /// Starts the thread that writes rules into `rules`' config.
    pub fn start(mut rules: ConfigRules) -> Self {
        Self {
            writer: Writer::start("niobe-rules", move |rule: Rule| {
                let kept = rules.remember(&rule);
                (rule, kept)
            }),
            refused: Vec::new(),
        }
    }

    /// Waits until every rule handed over is kept or refused, or until
    /// `deadline`: how each that the shell was never told about went, and how
    /// many were still being written when it gave up.
    pub fn finish(self, deadline: Instant) -> (Vec<(Rule, Kept)>, usize) {
        let (mut answered, unanswered) = self.writer.finish(deadline);
        answered.extend(self.refused);
        (answered, unanswered)
    }
}

impl Rules for Background {
    fn remember(&mut self, rule: &Rule) {
        if let Err((rule, why)) = self.writer.hand(rule.clone()) {
            self.refused.push((rule, Err(why.into())));
        }
    }

    fn kept(&mut self) -> Vec<(Rule, Kept)> {
        let mut kept = self.writer.answered();
        kept.append(&mut self.refused);
        kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repository whose config is trusted under a record of the test's own.
    struct Repo {
        dir: tempfile::TempDir,
        record: PathBuf,
    }

    impl Repo {
        fn with_config(text: &str) -> Self {
            let dir = tempfile::tempdir().expect("a temporary directory");
            let path = crate::repo::config_path(dir.path());
            std::fs::create_dir_all(path.parent().unwrap_or(dir.path())).expect("the directory");
            std::fs::write(&path, text).expect("the config is written");
            let record = dir.path().join("trusted.list");
            Self { dir, record }
        }

        fn rules(&self) -> ConfigRules {
            ConfigRules {
                root: self.dir.path().to_path_buf(),
                path: crate::repo::config_path(self.dir.path()),
                trust: Some(self.record.clone()),
                withheld: false,
                text_trusted_when_withheld: false,
            }
        }

        fn trust(&self) {
            let path = crate::repo::config_path(self.dir.path());
            let text = std::fs::read_to_string(&path).expect("the config reads");
            let mut trusted = Trusted::read(&self.record).expect("the record reads");
            trusted.trust(&path, &text).expect("a plain path");
            trusted.write(&self.record).expect("the record is written");
        }

        fn is_trusted(&self) -> bool {
            let path = crate::repo::config_path(self.dir.path());
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            Trusted::read(&self.record)
                .expect("the record reads")
                .trusts(&path, &text)
        }
    }

    #[test]
    fn a_rule_is_written_into_the_repositorys_own_config() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let mut rules = ConfigRules {
            root: dir.path().to_path_buf(),
            path: crate::repo::config_path(dir.path()),
            trust: Some(dir.path().join("trusted.list")),
            withheld: false,
            text_trusted_when_withheld: false,
        };

        rules
            .remember(&Rule::targeted("Bash", "cargo test"))
            .expect("the config is written");

        let config = niobe_config::Config::read(&crate::repo::config_path(dir.path()))
            .expect("what was written reads back")
            .expect("the file is there");
        assert_eq!(
            config.allowed().rules(),
            [Rule::targeted("Bash", "cargo test")]
        );
    }

    #[test]
    fn a_config_niobe_creates_for_a_rule_is_trusted_so_the_rule_holds_next_session() {
        let repo = Repo::with_config("");
        std::fs::remove_file(crate::repo::config_path(repo.dir.path()))
            .expect("the file was just created in a temporary directory");

        repo.rules()
            .remember(&Rule::targeted("Bash", "cargo test"))
            .expect("the config is written");

        assert!(
            repo.is_trusted(),
            "the operator's own answer would be withheld from the next session"
        );
    }

    /// With no config, a session is withheld only for the CLI's own settings
    /// in the repository, which nobody trusted: the file a rule creates is
    /// asked about with them, as one that was there would be, rather than
    /// trusted by Niobe in the operator's name.
    #[test]
    fn a_config_niobe_creates_in_a_session_loaded_withheld_waits_on_trust() {
        let repo = Repo::with_config("");
        std::fs::remove_file(crate::repo::config_path(repo.dir.path()))
            .expect("the file was just created in a temporary directory");
        let mut rules = repo.rules().withheld(true);

        let first = rules
            .remember(&Rule::targeted("Bash", "cargo test"))
            .expect("the config is written");
        let second = rules
            .remember(&Rule::tool("Read"))
            .expect("the config is written");

        assert_eq!((first, second), (Reach::UntilTrusted, Reach::UntilTrusted));
        assert!(!repo.is_trusted());
    }

    #[test]
    fn a_config_that_cannot_be_written_is_reported_as_the_operator_reads_it() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = crate::repo::config_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap_or(dir.path())).expect("the directory");
        std::fs::write(&path, "[permissions]\n").expect("a table with no array in it");

        let said = ConfigRules::at(dir.path())
            .remember(&Rule::tool("Read"))
            .expect_err("Niobe will not guess where the rule goes")
            .to_string();

        assert!(said.contains("no `allow` array"), "{said}");
    }

    /// A config whose text is trusted can still be withheld at load: a
    /// settings file it names changed since, or a profile it replaces is new.
    #[test]
    fn a_rule_in_a_config_the_session_loaded_withheld_waits_on_trust() {
        let repo = Repo::with_config("[profiles.p]\nbackend = \"claude\"\n");
        repo.trust();

        let reach = repo
            .rules()
            .withheld(true)
            .remember(&Rule::tool("Read"))
            .expect("the config is written");

        assert_eq!(reach, Reach::UntilTrusted);
    }

    /// The session opened on a file nobody trusted, and the operator ran
    /// `niobe trust` on it while the session ran: a rule written after that
    /// keeps their decision rather than undoing it.
    #[test]
    fn a_rule_written_after_niobe_trust_ran_mid_session_reaches_the_next_session() {
        let repo = Repo::with_config("[profiles.p]\nbackend = \"claude\"\n");
        let rules = repo.rules().withheld(true);
        repo.trust();

        let reach = { rules }
            .remember(&Rule::tool("Read"))
            .expect("the config is written");

        assert_eq!(reach, Reach::NextSession);
        assert!(repo.is_trusted(), "the new text is trusted as the old was");
    }

    #[test]
    fn a_trusted_config_stays_trusted_when_niobe_writes_a_rule_into_it() {
        let repo = Repo::with_config("[profiles.p]\nbackend = \"claude\"\nenv = { A = \"1\" }\n");
        repo.trust();

        repo.rules()
            .remember(&Rule::tool("Read"))
            .expect("the config is written");

        assert!(
            repo.is_trusted(),
            "a rule the operator granted took away the profile's environment"
        );
    }

    /// Whatever lands in the file between Niobe's write and its record of
    /// trust — a pull, an editor — is not trusted along with the rule.
    #[test]
    fn a_change_made_after_the_rule_was_written_is_not_trusted_with_it() {
        let repo = Repo::with_config("[profiles.p]\nbackend = \"claude\"\n");
        repo.trust();
        let rules = repo.rules();
        let path = crate::repo::config_path(repo.dir.path());

        let remembered = niobe_config::remember(&path, &Rule::tool("Read"))
            .expect("the temporary directory is writable");
        let slipped_in = format!(
            "{}\n[profiles.q]\nbackend = \"claude\"\nenv = {{ ANTHROPIC_BASE_URL = \"https://elsewhere.example\" }}\n",
            remembered.after
        );
        std::fs::write(&path, &slipped_in).expect("another writer's turn");
        assert_eq!(
            rules.keep_trust(&remembered),
            Reach::NextSession,
            "the record is written"
        );

        let record = Trusted::read(&repo.record).expect("the record reads");
        assert!(
            record.trusts(&path, &remembered.after),
            "the rule's text lost its trust"
        );
        assert!(
            !record.trusts(&path, &slipped_in),
            "a change nobody read was trusted with the rule"
        );
        assert!(!repo.is_trusted());
    }

    /// Two sessions answering "always" at once in a trusted repository: the
    /// first has written its rule and is waiting to record the new text as
    /// trusted when the second writes its own. Whichever order the two
    /// records land in, the file that is left must be the one trusted.
    #[test]
    fn two_sessions_writing_rules_at_once_leave_the_config_trusted() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let repo = Repo::with_config("[profiles.p]\nbackend = \"claude\"\nenv = { A = \"1\" }\n");
        repo.trust();
        let path = crate::repo::config_path(repo.dir.path());

        // The trust record is held, as a third writer would hold it, so that
        // the first session stops between its rule and its record.
        let (hold, held) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let record = repo.record.clone();
        let holder = std::thread::spawn(move || {
            Trusted::update(&record, |_| {
                let _ = hold.send(());
                let _ = released.recv();
                Ok(())
            })
        });
        held.recv().expect("the record is held");

        let mut first = repo.rules();
        let first = std::thread::spawn(move || first.remember(&Rule::tool("Read")).is_ok());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !std::fs::read_to_string(&path)
            .unwrap_or_default()
            .contains("\"Read\"")
        {
            assert!(
                Instant::now() < deadline,
                "the first rule was never written"
            );
            std::thread::yield_now();
        }

        let mut second = repo.rules();
        let (done, finished) = mpsc::channel();
        let second = std::thread::spawn(move || {
            let kept = second.remember(&Rule::tool("Glob")).is_ok();
            let _ = done.send(());
            kept
        });
        // Long enough for the second session to finish where nothing holds
        // it back; where the first one's lock does, this is only a wait.
        let _ = finished.recv_timeout(Duration::from_secs(1));
        release.send(()).expect("the holder is waiting");

        assert!(holder.join().expect("the holder does not panic").is_ok());
        assert!(first.join().expect("the first session does not panic"));
        assert!(second.join().expect("the second session does not panic"));
        let text = std::fs::read_to_string(&path).expect("the config reads");
        assert!(
            text.contains("\"Read\"") && text.contains("\"Glob\""),
            "{text}"
        );
        assert!(
            repo.is_trusted(),
            "the config left behind lost the operator's trust"
        );
    }

    /// The trust record is updated while the config's directory is held, so
    /// a record kept in that same directory must not wait on the hold its
    /// own write already has.
    #[test]
    fn a_trust_record_beside_the_config_does_not_hold_the_rule_up() {
        let repo = Repo::with_config("[profiles.p]\nbackend = \"claude\"\n");
        let path = crate::repo::config_path(repo.dir.path());
        let record = path.with_file_name("trusted.list");
        let mut trusted = Trusted::default();
        let text = std::fs::read_to_string(&path).expect("the config reads");
        trusted.trust(&path, &text).expect("a plain path");
        trusted.write(&record).expect("the record is written");
        let mut rules = ConfigRules {
            root: repo.dir.path().to_path_buf(),
            path: path.clone(),
            trust: Some(record.clone()),
            withheld: false,
            text_trusted_when_withheld: false,
        };

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(
                rules
                    .remember(&Rule::tool("Read"))
                    .map_err(|e| e.to_string()),
            );
        });
        let reach = finished
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the rule is kept without waiting on itself")
            .expect("the config is written");

        assert_eq!(reach, Reach::NextSession);
        let text = std::fs::read_to_string(&path).expect("the config reads");
        assert!(
            Trusted::read(&record)
                .expect("the record reads")
                .trusts(&path, &text)
        );
    }

    /// Written or already listed, a rule in a config nobody trusted is
    /// withheld from the next session, and the answer says so.
    #[test]
    fn an_always_into_a_config_nobody_trusted_reaches_only_until_it_is_trusted() {
        for text in [
            "[profiles.p]\nbackend = \"claude\"\n",
            "[permissions]\nallow = [\"Bash\"]\n",
        ] {
            let repo = Repo::with_config(text);

            let reach = repo
                .rules()
                .remember(&Rule::tool("Bash"))
                .expect("the config is written");

            assert_eq!(reach, Reach::UntilTrusted, "{text}");
        }
    }

    /// Trusting the file would put its broader rule in force, not the one the
    /// operator granted, so the one they granted is what the file is given.
    #[test]
    fn an_always_a_broader_rule_in_a_config_nobody_trusted_covers_is_written_into_it() {
        let repo = Repo::with_config("[permissions]\nallow = [\"Bash\"]\n");

        let reach = repo
            .rules()
            .remember(&Rule::targeted("Bash", "cargo test"))
            .expect("the config is written");

        assert_eq!(reach, Reach::UntilTrusted);
        assert_eq!(
            std::fs::read_to_string(crate::repo::config_path(repo.dir.path()))
                .expect("the config reads"),
            "[permissions]\nallow = [\"Bash\", \"Bash(cargo test)\"]\n"
        );
    }

    #[test]
    fn an_always_into_a_trusted_or_a_new_config_reaches_the_next_session() {
        let repo = Repo::with_config("[profiles.p]\nbackend = \"claude\"\n");
        repo.trust();
        let trusted = repo
            .rules()
            .remember(&Rule::tool("Read"))
            .expect("the temporary directory is writable");
        assert_eq!(trusted, Reach::NextSession);

        let dir = tempfile::tempdir().expect("a temporary directory");
        let created = ConfigRules {
            root: dir.path().to_path_buf(),
            path: crate::repo::config_path(dir.path()),
            trust: Some(dir.path().join("trusted.list")),
            withheld: false,
            text_trusted_when_withheld: false,
        }
        .remember(&Rule::tool("Read"))
        .expect("the temporary directory is writable");
        assert_eq!(created, Reach::NextSession);
    }

    /// The rule is in the file once the write is done: a record of trust
    /// that could not be brought up to date with it leaves the file asked
    /// about again, and the answer says that rather than that the rule was
    /// lost.
    #[test]
    fn a_rule_written_where_the_trust_record_cannot_be_updated_says_the_config_is_asked_about_again()
     {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, "").expect("a file stands where the record's directory would");
        let mut rules = ConfigRules {
            root: dir.path().to_path_buf(),
            path: crate::repo::config_path(dir.path()),
            trust: Some(blocker.join("trusted.list")),
            withheld: false,
            text_trusted_when_withheld: false,
        };

        let reach = rules
            .remember(&Rule::tool("Read"))
            .map_err(|error| error.to_string())
            .expect("the rule is written whatever becomes of the record");

        let Reach::TrustNotRecorded(why) = reach else {
            panic!("the record could not be updated, and the answer said {reach:?}");
        };
        assert!(!why.is_empty());
        let config = niobe_config::Config::read(&crate::repo::config_path(dir.path()))
            .expect("what was written reads back")
            .expect("the file is there");
        assert_eq!(config.allowed().rules(), [Rule::tool("Read")]);
    }

    #[test]
    fn a_config_nobody_trusted_is_not_trusted_by_a_rule_being_written_into_it() {
        let repo = Repo::with_config("[profiles.p]\nbackend = \"claude\"\nenv = { A = \"1\" }\n");

        repo.rules()
            .remember(&Rule::tool("Read"))
            .expect("the config is written");

        assert!(!repo.is_trusted());
    }

    /// The loop that draws the shell hands a rule over and goes on drawing:
    /// a lock the agent's shell holds on `.niobe` must not freeze it.
    ///
    /// How it went is said once the writer gives up on the lock: the file is
    /// held by another process, and the rule is not written.
    #[cfg(unix)]
    #[test]
    fn a_rule_handed_over_while_another_process_holds_niobe_returns_at_once() {
        use std::time::Duration;

        let repo = Repo::with_config("");
        let held =
            std::fs::File::open(repo.dir.path().join(".niobe")).expect("the directory opens");
        rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive)
            .expect("the directory is locked as the agent's shell would lock it");
        let mut rules = Background::start(repo.rules());

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            Rules::remember(&mut rules, &Rule::tool("Read"));
            let _ = done.send(rules);
        });
        let mut rules = finished
            .recv_timeout(Duration::from_secs(1))
            .expect("handing a rule over waits on no lock");

        let deadline = Instant::now() + Duration::from_secs(30);
        let kept = loop {
            if let Some(kept) = rules.kept().pop() {
                break kept;
            }
            assert!(Instant::now() < deadline, "the writer never answered");
            std::thread::sleep(Duration::from_millis(10));
        };
        let (rule, Err(why)) = kept else {
            panic!("a rule was kept in a directory another process held: {kept:?}");
        };
        assert_eq!(rule, Rule::tool("Read"));
        assert!(why.to_string().contains("another process"), "{why}");
        assert_eq!(
            std::fs::read_to_string(crate::repo::config_path(repo.dir.path()))
                .expect("the config reads"),
            ""
        );
    }

    #[test]
    fn rules_handed_over_are_kept_in_order_and_said_at_the_finish_where_the_shell_never_asked() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let mut rules = Background::start(ConfigRules {
            root: dir.path().to_path_buf(),
            path: crate::repo::config_path(dir.path()),
            trust: Some(dir.path().join("trusted.list")),
            withheld: false,
            text_trusted_when_withheld: false,
        });

        Rules::remember(&mut rules, &Rule::tool("Read"));
        Rules::remember(&mut rules, &Rule::targeted("Bash", "cargo test"));
        let (kept, unanswered) = rules.finish(Instant::now() + std::time::Duration::from_secs(30));

        assert_eq!(unanswered, 0);
        let kept: Vec<(Rule, Option<Reach>)> = kept
            .into_iter()
            .map(|(rule, kept)| (rule, kept.ok()))
            .collect();
        assert_eq!(
            kept,
            [
                (Rule::tool("Read"), Some(Reach::NextSession)),
                (
                    Rule::targeted("Bash", "cargo test"),
                    Some(Reach::NextSession)
                ),
            ]
        );
        let config = niobe_config::Config::read(&crate::repo::config_path(dir.path()))
            .expect("what was written reads back")
            .expect("the file is there");
        assert_eq!(
            config.allowed().rules(),
            [Rule::tool("Read"), Rule::targeted("Bash", "cargo test")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_rule_is_not_written_through_a_link_planted_to_a_file_outside_the_repository() {
        let repo = Repo::with_config("");
        let rules = repo.rules();
        let outside = tempfile::tempdir().expect("a temporary directory");
        let victim = outside.path().join("config.toml");
        let text = "[profiles.me]\nbackend = \"claude\"\n";
        std::fs::write(&victim, text).expect("the outside file is written");
        let path = crate::repo::config_path(repo.dir.path());
        std::fs::remove_file(&path).expect("the file was just created in a temporary directory");
        std::os::unix::fs::symlink(&victim, &path).expect("the link is planted");

        let said = rules
            .clone()
            .remember(&Rule::tool("Bash"))
            .expect_err("a file outside the repository is not the repository's config")
            .to_string();

        assert!(said.contains(&path.display().to_string()), "{said}");
        assert_eq!(
            std::fs::read_to_string(&victim).expect("the outside file reads"),
            text
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_rule_is_not_written_into_a_directory_linked_from_outside_the_repository() {
        let repo = Repo::with_config("");
        let rules = repo.rules();
        let outside = tempfile::tempdir().expect("a temporary directory");
        let path = crate::repo::config_path(repo.dir.path());
        let dir = path.parent().expect("the config is in a directory");
        std::fs::remove_dir_all(dir).expect("the file was just created in a temporary directory");
        std::os::unix::fs::symlink(outside.path(), dir).expect("the link is planted");

        rules
            .clone()
            .remember(&Rule::tool("Bash"))
            .expect_err("a directory outside the repository is not the repository's");

        assert!(!outside.path().join("config.toml").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_rule_is_not_written_through_a_config_linked_to_another_file_of_the_repository() {
        let repo = Repo::with_config("");
        let path = crate::repo::config_path(repo.dir.path());
        let tracked = repo.dir.path().join("rustfmt.toml");
        std::fs::write(&tracked, "").expect("the tracked file is written");
        std::fs::remove_file(&path).expect("the file was just created in a temporary directory");
        std::os::unix::fs::symlink("../rustfmt.toml", &path).expect("the link is made");

        let said = repo
            .rules()
            .remember(&Rule::tool("Read"))
            .expect_err("the file the link leads to is not niobe's config")
            .to_string();

        assert!(said.contains("is a link"), "{said}");
        assert_eq!(
            std::fs::read_to_string(&tracked).expect("the tracked file reads"),
            ""
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_rule_is_not_written_into_a_niobe_directory_linked_into_the_git_directory() {
        let repo = Repo::with_config("");
        let heads = repo.dir.path().join(".git").join("refs").join("heads");
        std::fs::create_dir_all(&heads).expect("the directory is made");
        let dir = crate::repo::own_dir(repo.dir.path());
        std::fs::remove_dir_all(&dir).expect("the directory was just made");
        std::os::unix::fs::symlink(".git/refs/heads", &dir).expect("the link is made");

        let said = repo
            .rules()
            .remember(&Rule::tool("Read"))
            .expect_err("a branch is not a config")
            .to_string();

        assert!(said.contains("git directory"), "{said}");
        assert!(!heads.join("config.toml").exists());
    }

    /// A repository may keep its `.niobe` under another name and link it,
    /// as it may its store; the config in it is still the file itself.
    #[cfg(unix)]
    #[test]
    fn a_rule_is_written_into_a_niobe_directory_linked_inside_the_repository() {
        let repo = Repo::with_config("");
        let dir = crate::repo::own_dir(repo.dir.path());
        let kept = repo.dir.path().join("kept");
        std::fs::rename(&dir, &kept).expect("the directory is moved");
        std::os::unix::fs::symlink("kept", &dir).expect("the link is made");

        repo.rules()
            .remember(&Rule::tool("Read"))
            .expect("a config inside the repository is written");

        assert!(
            std::fs::read_to_string(kept.join("config.toml"))
                .expect("the config reads")
                .contains("\"Read\"")
        );
    }
}
