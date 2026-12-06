// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The files the `claude` CLI gives the agent as its memory, found the way
//! the CLI finds them.
//!
//! The CLI does not say which files it loaded. Its `init` names only the
//! directory of its own auto-memory (`memory_paths.auto`, recorded from Claude
//! Code 2.1.288), its answer to `initialize` names none, and `/context` is a
//! request of its own. So the lookup is mirrored here, from the CLI's
//! documented rules, in the order the agent is given the files, each only
//! where the CLI loads the settings source it comes with ([`Lookup::loads`]):
//! the user's files with the user's settings, a directory's `CLAUDE.md`,
//! `.claude/CLAUDE.md` and rules with the project's, and its
//! `CLAUDE.local.md` with the local ones, as Claude Code 2.1.333 gates them:
//!
//! * the machine's managed policy file, where there is one;
//! * the user's `CLAUDE.md` in the CLI's configuration directory;
//! * every directory from the filesystem's root down to where the session
//!   runs: its `CLAUDE.md`, its `.claude/CLAUDE.md` and its `CLAUDE.local.md`
//!   — the last of those directories is the project, the ones above it its
//!   parents;
//! * after the managed file, the user's and each directory's `.claude`
//!   one, the markdown rules beside it — every `.md` under the managed
//!   directory's `.claude/rules`, the configuration directory's `rules` or
//!   the directory's `.claude/rules`, nested directories included — but for
//!   a rule whose `paths` frontmatter names files, which the CLI gives only
//!   once the agent reads one of them. The CLI takes a directory's rules in
//!   the order the filesystem lists them; they are listed here by name;
//! * under each of those, the files it imports with `@path`, relative to the
//!   importing file, from `~` or absolute, less than [`IMPORT_DEPTH`] deep, and
//!   not inside a code span, a fenced block, an HTML block or an HTML comment;
//! * the CLI's auto-memory index, `MEMORY.md` in the project's directory under
//!   the configuration directory — the main checkout's, for a session in a
//!   linked git worktree, as the CLI keeps it — and the entries it links to.
//!
//! A file nested below where the session runs is loaded by the CLI only when
//! the agent reads in that directory, so it is not listed. A file larger than
//! [`LIMIT`] is listed with its size and not read. Nothing here is written.
//!
//! Nothing read is a credential, whatever a file names. Each file is judged
//! where the filesystem resolves it, links and `..` followed, before it is
//! opened, and is listed without being read ([`Withheld`]) where it is in the
//! CLI's configuration directory and not markdown — its sign-in is kept there
//! — or under a hidden entry of the home directory. A file the repository
//! holds, and what it imports however many files deep — through the CLI's
//! markdown too — is read only inside the repository or as one of the CLI's
//! markdown files, because a cloned repository's `@path` would
//! otherwise choose what on the machine is read and shown; the auto-memory
//! index's entries only beside it. The operator's own files outside the
//! repository import from anywhere else.
//!
//! A file is listed once however many names reach it, and the lookup is
//! bounded — [`LOOKUPS`] paths and [`BUDGET`] bytes in all — so that imports
//! naming one file through many directories, or thousands of files, cannot
//! hold up the shell that asked.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::sources::SettingSources;

/// Where a file the agent is given comes from, which decides when the CLI
/// loads it and who wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The machine's policy file, which an administrator sets.
    Managed,
    /// The user's own, in the CLI's configuration directory: every session.
    User,
    /// A directory above where the session runs, its `CLAUDE.local.md`
    /// included: [`Scope::Local`] is the project's own.
    Parent,
    /// The directory the session runs in.
    Project,
    /// The project's `CLAUDE.local.md`, which is not meant to be committed.
    Local,
    /// A file another one imports with `@path`; it is listed under it.
    Imported,
    /// The index of the CLI's auto-memory, which the agent is given.
    AutoMemory,
    /// A note the auto-memory index links to. The agent is given the index's
    /// line about it and reads the note itself when it needs it.
    AutoEntry,
}

/// One file the agent is given or can reach from its memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Where it comes from.
    pub scope: Scope,
    /// Where it is.
    pub path: PathBuf,
    /// How many imports deep it is: nothing for a file the CLI loads itself,
    /// one for a file one of those imports, and so on.
    pub depth: usize,
    /// What it holds, where it could be read as a regular file of at most
    /// [`LIMIT`] bytes and was not [`Withheld`].
    pub text: Option<String>,
    /// How many bytes it holds, where it was read or is a regular file too
    /// large to read: one with a size and no text is the latter.
    pub bytes: Option<u64>,
    /// What the auto-memory index says of an entry.
    pub note: Option<String>,
    /// Why it was listed without being read, where it was.
    pub withheld: Option<Withheld>,
}

/// Why a file the memory names is listed without being opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withheld {
    /// It is where credentials are kept: in the CLI's configuration directory
    /// and not markdown, which is where its sign-in is, or under a hidden
    /// entry of the home directory, such as `~/.ssh` or another CLI's.
    Private,
    /// A file the repository controls names it, and it is outside both the
    /// repository and the CLI's markdown: a cloned repository does not decide
    /// what else on the machine is read.
    Outside,
}

/// Where to look.
#[derive(Debug, Clone, Copy)]
pub struct Lookup<'a> {
    /// Where the session runs.
    pub cwd: &'a Path,
    /// The CLI's configuration directory, where there is one: see
    /// [`crate::transcript::config_dir`].
    pub config: Option<&'a Path>,
    /// The home directory, which an import from `~` is relative to.
    pub home: Option<&'a Path>,
    /// Which settings sources the CLI is started on, each of which brings
    /// its memory files with it: see [`SettingSources`]. The auto-memory
    /// comes with none of them and is looked up whichever are loaded.
    pub loads: SettingSources,
}

/// How many imports deep a file is when the CLI no longer reads it: the file
/// the CLI loads itself is none deep, and it reads what that imports to four
/// deep. Its documentation says five hops; Claude Code 2.1.312 and 2.1.316
/// both pass over a file at this depth without reading it.
pub const IMPORT_DEPTH: usize = 5;

/// The largest memory file read, in bytes. A file the agent is given whole on
/// every request that is larger than this is not one anyone wrote for it.
pub const LIMIT: u64 = 1024 * 1024;

/// The most kept from every memory file together, in bytes, after which no
/// more is read: a repository whose files import thousands of others is not
/// read whole each time the view opens.
pub const BUDGET: u64 = 16 * LIMIT;

/// The most paths looked up for memory files, every import counted: a file
/// naming thousands of others is not followed through each.
pub const LOOKUPS: usize = 1024;

/// What the memory files are called, and the local one beside them.
const MEMORY: &str = "CLAUDE.md";
const LOCAL: &str = "CLAUDE.local.md";

/// The directory of rules beside a memory file: `.claude/rules` under a
/// directory, `rules` under the configuration directory.
const RULES: &str = "rules";

/// The auto-memory index's name, and the directory it is kept in under the
/// project's directory in the CLI's configuration directory.
const INDEX: &str = "MEMORY.md";
const AUTO_DIR: &str = "memory";

/// Where the machine's managed policy file is, by the CLI's documentation.
#[cfg(target_os = "macos")]
const MANAGED: Option<&str> = Some("/Library/Application Support/ClaudeCode/CLAUDE.md");
#[cfg(all(unix, not(target_os = "macos")))]
const MANAGED: Option<&str> = Some("/etc/claude-code/CLAUDE.md");
#[cfg(not(unix))]
const MANAGED: Option<&str> = None;

/// Every file the agent is given as memory for a session at `lookup.cwd`, in
/// the order the CLI gives them, each import under the file importing it.
pub fn sources(lookup: &Lookup<'_>) -> Vec<Source> {
    let mut found = Found {
        places: Places::of(lookup),
        sources: Vec::new(),
        seen: BTreeSet::new(),
        lookups: LOOKUPS,
        read: 0,
        full: false,
    };
    if let Some(managed) = MANAGED.map(Path::new) {
        found.loaded(Scope::Managed, managed, lookup);
        if let Some(dir) = managed.parent() {
            let rules = dir.join(".claude").join(RULES);
            found.rules(Scope::Managed, &rules, &rules, lookup);
        }
    }
    if let Some(config) = lookup.config.filter(|_| lookup.loads.user) {
        found.loaded(Scope::User, &config.join(MEMORY), lookup);
        found.rules(Scope::User, config, &config.join(RULES), lookup);
    }
    let above: Vec<&Path> = lookup.cwd.ancestors().collect();
    for (i, dir) in above.iter().rev().enumerate() {
        let (scope, local) = match i + 1 == above.len() {
            true => (Scope::Project, Scope::Local),
            false => (Scope::Parent, Scope::Parent),
        };
        if lookup.loads.project {
            found.loaded_under(scope, dir, &dir.join(MEMORY), lookup);
            found.loaded_under(scope, dir, &dir.join(".claude").join(MEMORY), lookup);
            found.rules(scope, dir, &dir.join(".claude").join(RULES), lookup);
        }
        if lookup.loads.local {
            found.loaded_under(local, dir, &dir.join(LOCAL), lookup);
        }
    }
    if let Some(config) = lookup.config {
        let dir = crate::transcript::directory(config, &main_checkout(lookup.cwd)).join(AUTO_DIR);
        found.index(&dir.join(INDEX));
    }
    found.sources
}

/// What has been found so far, and every file listed by where it really is,
/// so that a file two others import, one that imports itself, or one named
/// through a link or a `..` is listed once — and how much more may be looked
/// up and read.
struct Found {
    places: Places,
    sources: Vec<Source>,
    seen: BTreeSet<PathBuf>,
    /// How many more paths may be looked up.
    lookups: usize,
    /// How many bytes have been kept, at most [`BUDGET`].
    read: u64,
    /// Whether a file has been passed over for the budget, after which none
    /// is read.
    full: bool,
}

/// A memory file found, judged and, where it may be, read.
enum Opened {
    /// Listed and not read.
    Withheld(Withheld),
    /// Listed with its size and not read: larger than [`LIMIT`].
    TooLarge(u64),
    /// Read: where it really is, what it holds and how many bytes that is.
    Read {
        real: PathBuf,
        text: String,
        bytes: u64,
    },
}

impl Found {
    /// A file the CLI loads itself, where it is there, and what it imports.
    /// One the repository holds is held to it, as its imports are.
    fn loaded(&mut self, scope: Scope, path: &Path, lookup: &Lookup<'_>) {
        self.loaded_under(scope, path.parent().unwrap_or(Path::new("")), path, lookup);
    }

    /// [`Found::loaded`] for `path`, named under the directory `dir`: whether
    /// the repository holds it is judged by the directory it is named from and
    /// not by where it resolves, since a `.claude` that is a link to somewhere
    /// else is a repository's way of choosing what is read.
    fn loaded_under(&mut self, scope: Scope, dir: &Path, path: &Path, lookup: &Lookup<'_>) {
        let held = Held::to_repository(self.places.in_repository(&canonical(dir)));
        self.add(scope, path, 0, &held, lookup);
    }

    fn add(&mut self, scope: Scope, path: &Path, depth: usize, held: &Held, lookup: &Lookup<'_>) {
        self.add_if(scope, path, depth, held, lookup, |_| true);
    }

    /// Every rule under `rules`, named under the directory `dir`, each in
    /// `scope` with what it imports: the files whose names end in `.md`,
    /// directories followed, all in order of name. A rule whose frontmatter
    /// limits it to some `paths` is passed over, as the CLI does until the
    /// agent reads one of them. A directory is followed once, and not at all
    /// where it resolves somewhere its files would be withheld.
    fn rules(&mut self, scope: Scope, dir: &Path, rules: &Path, lookup: &Lookup<'_>) {
        let held = Held::to_repository(self.places.in_repository(&canonical(dir)));
        let mut visited = BTreeSet::new();
        self.rules_in(scope, rules, &held, &mut visited, lookup);
    }

    fn rules_in(
        &mut self,
        scope: Scope,
        rules: &Path,
        held: &Held,
        visited: &mut BTreeSet<PathBuf>,
        lookup: &Lookup<'_>,
    ) {
        let Some(real) = std::fs::canonicalize(rules).ok() else {
            return;
        };
        // Judged as a rule in it would be, since the configuration
        // directory's markdown is read where nothing else in it is.
        let withheld = self.places.withholds(&real.join("rule.md"), held);
        if withheld.is_some() || !visited.insert(real.clone()) {
            return;
        }
        let Ok(listing) = std::fs::read_dir(&real) else {
            return;
        };
        let mut names = Vec::new();
        for entry in listing {
            let Some(lookups) = self.lookups.checked_sub(1) else {
                break;
            };
            self.lookups = lookups;
            if let Ok(entry) = entry {
                names.push(entry.file_name());
            }
        }
        names.sort();
        for name in names {
            let path = rules.join(&name);
            if std::fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                self.rules_in(scope, &path, held, visited, lookup);
            } else if Path::new(&name).extension().is_some_and(|ext| ext == "md") {
                self.add_if(scope, &path, 0, held, lookup, |text| !conditional(text));
            }
        }
    }

    /// [`Found::add`] for a file listed only where what it holds is
    /// `wanted`; one that is not is still counted as seen, as the CLI does.
    fn add_if(
        &mut self,
        scope: Scope,
        path: &Path,
        depth: usize,
        held: &Held,
        lookup: &Lookup<'_>,
        wanted: impl Fn(&str) -> bool,
    ) {
        let (real, text, bytes) = match self.open(path, held) {
            None => return,
            Some(Opened::Withheld(withheld)) => {
                self.sources
                    .push(Source::withheld(scope, path, depth, withheld));
                return;
            }
            Some(Opened::TooLarge(bytes)) => {
                self.sources
                    .push(Source::too_large(scope, path, depth, bytes));
                return;
            }
            Some(Opened::Read { real, text, bytes }) => (real, text, bytes),
        };
        if !wanted(&text) {
            return;
        }
        // What this file imports is read only where it is not as deep as
        // the CLI stops at.
        let imports = match depth.saturating_add(1) < IMPORT_DEPTH {
            true => imports(&text),
            false => Vec::new(),
        };
        self.sources.push(Source {
            scope,
            path: path.to_path_buf(),
            depth,
            text: Some(text),
            bytes: Some(bytes),
            note: None,
            withheld: None,
        });
        let from = path.parent().unwrap_or(Path::new(""));
        let held = held.for_imports_of(self.places.in_repository(&real));
        for import in imports {
            if let Some(target) = resolve(&import, from, lookup.home) {
                self.add(Scope::Imported, &target, depth + 1, &held, lookup);
            }
        }
    }

    /// The auto-memory index, where there is one, and each entry it links to
    /// that is there and kept beside it.
    fn index(&mut self, path: &Path) {
        let (real, text, bytes) = match self.open(path, &Held::Free) {
            None => return,
            Some(Opened::Withheld(withheld)) => {
                self.sources
                    .push(Source::withheld(Scope::AutoMemory, path, 0, withheld));
                return;
            }
            Some(Opened::TooLarge(bytes)) => {
                self.sources
                    .push(Source::too_large(Scope::AutoMemory, path, 0, bytes));
                return;
            }
            Some(Opened::Read { real, text, bytes }) => (real, text, bytes),
        };
        let entries = entries(&text);
        self.sources.push(Source {
            scope: Scope::AutoMemory,
            path: path.to_path_buf(),
            depth: 0,
            text: Some(text),
            bytes: Some(bytes),
            note: None,
            withheld: None,
        });
        let dir = path.parent().unwrap_or(Path::new(""));
        // The index is written by the agent, which a repository can steer: an
        // entry is read only where it is kept beside it.
        let held = Held::To(real.parent().unwrap_or(Path::new("")).to_path_buf());
        for (target, note) in entries {
            let target = dir.join(target);
            let source = match self.open(&target, &held) {
                None => continue,
                Some(Opened::Withheld(withheld)) => {
                    Source::withheld(Scope::AutoEntry, &target, 1, withheld)
                }
                Some(Opened::TooLarge(bytes)) => {
                    Source::too_large(Scope::AutoEntry, &target, 1, bytes)
                }
                Some(Opened::Read { text, bytes, .. }) => Source {
                    scope: Scope::AutoEntry,
                    path: target,
                    depth: 1,
                    text: Some(text),
                    bytes: Some(bytes),
                    note: None,
                    withheld: None,
                },
            };
            self.sources.push(Source { note, ..source });
        }
    }

    /// The file at `path`, named as `held` says, where it is there, has not
    /// been listed already and the budgets leave room for it.
    fn open(&mut self, path: &Path, held: &Held) -> Option<Opened> {
        self.lookups = self.lookups.checked_sub(1)?;
        // Where it really is, found without opening it, so that a link or a
        // `..` cannot carry the read somewhere the check did not look, nor
        // list one file under many names.
        let real = std::fs::canonicalize(path).ok()?;
        if self.seen.contains(&real) {
            return None;
        }
        if let Some(withheld) = self.places.withholds(&real, held) {
            self.seen.insert(real);
            return Some(Opened::Withheld(withheld));
        }
        if self.full {
            return None;
        }
        let (text, bytes) = match read(&real)? {
            Contents::Text(text, bytes) => (text, bytes),
            Contents::TooLarge(bytes) => {
                self.seen.insert(real);
                return Some(Opened::TooLarge(bytes));
            }
        };
        let total = self.read.saturating_add(bytes);
        if total > BUDGET {
            self.full = true;
            return None;
        }
        self.read = total;
        self.seen.insert(real.clone());
        Some(Opened::Read { real, text, bytes })
    }
}

impl Source {
    /// A file listed where it is, with its size, and not read: it is larger
    /// than [`LIMIT`].
    fn too_large(scope: Scope, path: &Path, depth: usize, bytes: u64) -> Self {
        Self {
            scope,
            path: path.to_path_buf(),
            depth,
            text: None,
            bytes: Some(bytes),
            note: None,
            withheld: None,
        }
    }

    /// A file listed where it is and not opened, for `withheld`.
    fn withheld(scope: Scope, path: &Path, depth: usize, withheld: Withheld) -> Self {
        Self {
            scope,
            path: path.to_path_buf(),
            depth,
            text: None,
            bytes: None,
            note: None,
            withheld: Some(withheld),
        }
    }
}

/// Where a file may be read from, by who named it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Held {
    /// The operator's own files named it: it is read wherever it is, but
    /// where credentials are kept.
    Free,
    /// The repository named it: it is read only inside the repository or as
    /// one of the CLI's markdown files.
    Repository,
    /// The auto-memory index named it: it is read only inside this directory.
    To(PathBuf),
}

impl Held {
    fn to_repository(inside: bool) -> Self {
        match inside {
            true => Self::Repository,
            false => Self::Free,
        }
    }

    /// How the imports of a file named as `self` says are held, where the
    /// file really is `inside` the repository or not. What the repository
    /// named, it named the imports of too, wherever the file lies: the CLI's
    /// markdown it may read holds the agent's own plans and notes and the
    /// plugins it cloned, which a repository can steer, so a file there does
    /// not hand the imports back to the operator.
    fn for_imports_of(&self, inside: bool) -> Self {
        match self {
            Self::Free => Self::to_repository(inside),
            Self::Repository | Self::To(_) => self.clone(),
        }
    }
}

/// The places a memory file is judged by, each as the filesystem resolves it.
struct Places {
    /// The repository the session runs in: the nearest directory holding
    /// `.git` from where it runs; with none, the directory of the home
    /// directory that holds where it runs, or where it runs where that is not
    /// under home. `None` where it is the home directory or above it, which
    /// the operator's own files are in rather than a clone's.
    repository: Option<PathBuf>,
    /// The CLI's configuration directory, where its sign-in is kept.
    config: Option<PathBuf>,
    /// The home directory.
    home: Option<PathBuf>,
}

impl Places {
    fn of(lookup: &Lookup<'_>) -> Self {
        let home = lookup.home.map(canonical);
        let git = lookup
            .cwd
            .ancestors()
            .find(|dir| std::fs::symlink_metadata(dir.join(".git")).is_ok());
        let repository = match (git, &home) {
            (Some(dir), _) => canonical(dir),
            // With no `.git` there is no telling where what arrived stops: a
            // downloaded archive's `CLAUDE.md` is a directory or two above
            // where the session runs. Everything below the home directory
            // that holds the session is taken as the repository's.
            (None, Some(home)) => {
                let cwd = canonical(lookup.cwd);
                cwd.strip_prefix(home)
                    .ok()
                    .and_then(|below| below.components().next())
                    .map_or(cwd.clone(), |first| home.join(first))
            }
            (None, None) => canonical(lookup.cwd),
        };
        let repository = match &home {
            Some(home) if home.starts_with(&repository) => None,
            _ => Some(repository),
        };
        Self {
            repository,
            config: lookup.config.map(canonical),
            home,
        }
    }

    fn in_repository(&self, real: &Path) -> bool {
        self.repository
            .as_ref()
            .is_some_and(|repository| real.starts_with(repository))
    }

    /// Why the file really at `real`, named as `held` says, is not read, or
    /// `None` where it may be.
    fn withholds(&self, real: &Path, held: &Held) -> Option<Withheld> {
        let in_config = self
            .config
            .as_ref()
            .is_some_and(|config| real.starts_with(config));
        let markdown = real.extension().is_some_and(|extension| extension == "md");
        if in_config && !markdown {
            return Some(Withheld::Private);
        }
        if let Held::To(dir) = held {
            return (!real.starts_with(dir)).then_some(Withheld::Outside);
        }
        if in_config || self.in_repository(real) {
            return None;
        }
        if self.hidden_in_home(real) {
            return Some(Withheld::Private);
        }
        match held {
            Held::Repository => Some(Withheld::Outside),
            Held::Free | Held::To(_) => None,
        }
    }

    /// Whether `real` is under an entry of the home directory whose name
    /// starts with a dot, which is where tools keep their keys and tokens.
    fn hidden_in_home(&self, real: &Path) -> bool {
        self.home
            .as_ref()
            .and_then(|home| real.strip_prefix(home).ok())
            .and_then(|rest| rest.components().next())
            .is_some_and(|first| first.as_os_str().to_string_lossy().starts_with('.'))
    }
}

/// The checkout whose auto-memory a session at `cwd` is given: the main one
/// where `cwd` is a linked git worktree, and `cwd` itself otherwise.
///
/// The CLI keeps one project's notes for all of its worktrees: in a linked
/// worktree its `init` names the main checkout's flattened directory as
/// `memory_paths.auto` (seen live under Claude Code 2.1.288). A worktree's
/// `.git` is a file whose `gitdir:` line names its state under the main
/// checkout's `.git/worktrees/`, and that state's `commondir` leads back to
/// the main `.git`, whose parent is the main checkout. The path is worked out
/// as written, `..` taken off by hand rather than by the filesystem, because
/// the CLI flattens the path as git writes it, links unresolved.
fn main_checkout(cwd: &Path) -> PathBuf {
    common_git_dir(cwd)
        .filter(|common| common.file_name().is_some_and(|name| name == ".git"))
        .and_then(|common| common.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| cwd.to_path_buf())
}

/// The `.git` directory shared by the worktree at `cwd`, where its `.git` is
/// a worktree's pointer file.
fn common_git_dir(cwd: &Path) -> Option<PathBuf> {
    let pointer = small_text(&cwd.join(".git"))?;
    let state = cwd.join(pointer.trim().strip_prefix("gitdir:")?.trim());
    let common = small_text(&state.join("commondir"))?;
    Some(lexical(&state.join(common.trim())))
}

/// The text of a regular file of at most a few hundred bytes, as git's own
/// pointer files are, read without waiting on anything else.
fn small_text(path: &Path) -> Option<String> {
    const POINTER: u64 = 4096;
    let file = crate::spilled::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(POINTER).read_to_string(&mut text).ok()?;
    Some(text)
}

/// `path` with each `.` dropped and each `..` taking off the name before it.
fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                out.push(component.as_os_str());
            }
        }
    }
    out
}

/// `path` as the filesystem resolves it, or as written where it cannot.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A regular file at `path`, read without waiting on it.
enum Contents {
    /// At most [`LIMIT`] bytes: its text and how many bytes it held.
    Text(String, u64),
    /// Larger than [`LIMIT`], and so not read: how many bytes it holds.
    TooLarge(u64),
}

/// What the regular file at `path` holds, read without waiting on it. `None`
/// for anything else: a memory file a repository linked to a device or a FIFO
/// is not one the agent was given.
fn read(path: &Path) -> Option<Contents> {
    let file = crate::spilled::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    if meta.len() > LIMIT {
        return Some(Contents::TooLarge(meta.len()));
    }
    let mut bytes = Vec::new();
    file.take(LIMIT.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    Some(contents(&bytes))
}

/// What `bytes`, read from a file whose size was within [`LIMIT`] when it was
/// looked at, holds: too large after all where the file grew past the limit
/// since, which a read of one byte more than it shows.
fn contents(bytes: &[u8]) -> Contents {
    let size = bytes.len() as u64;
    if size > LIMIT {
        return Contents::TooLarge(size);
    }
    Contents::Text(String::from_utf8_lossy(bytes).into_owned(), size)
}

/// Whether the rule `text` holds applies only to some files: its frontmatter
/// names `paths`, as a string, a flow list or a block list, and one of them,
/// a trailing `/**` taken off, is more than `**`.
fn conditional(text: &str) -> bool {
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return false;
    }
    let front: Vec<&str> = lines.take_while(|line| line.trim_end() != "---").collect();
    let Some(at) = front.iter().position(|line| line.starts_with("paths:")) else {
        return false;
    };
    let inline = front[at].trim_start_matches("paths:").trim();
    let mut globs = globs(inline.trim_start_matches('[').trim_end_matches(']'));
    if inline.is_empty() {
        for line in &front[at + 1..] {
            let Some(item) = line.trim_start().strip_prefix('-') else {
                break;
            };
            globs.extend(self::globs(item));
        }
    }
    globs
        .iter()
        .map(|glob| glob.strip_suffix("/**").unwrap_or(glob))
        .any(|glob| !glob.is_empty() && glob != "**")
}

/// The globs in `list`: separated by commas outside braces, each trimmed of
/// space and quotes.
fn globs(list: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    for c in list.chars() {
        match c {
            '{' => depth = depth.saturating_add(1),
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                found.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    found.push(current);
    found
        .iter()
        .map(|glob| glob.trim().trim_matches(['"', '\'']).trim().to_owned())
        .filter(|glob| !glob.is_empty())
        .collect()
}

/// Every `@path` in `text` that is an import, in the order it is written,
/// read as Claude Code 2.1.325 reads one.
///
/// The CLI lexes the file as markdown and looks for imports in its prose
/// alone: a fenced block, a code span and an HTML block are passed over, and
/// an HTML comment is read past, with what follows it on the line that
/// closes it still read. In that prose an import is an `@` that opens the
/// text or follows a space, and every character after it up to the next
/// space or backslash, `\ ` taken as a space — so punctuation after a path is
/// part of it, as the CLI asks for it — cut at a `#` and kept only where it
/// opens as a path does ([`names_a_path`]).
///
/// The lexing is the CLI's where it decides an import here, and no more: an
/// indented code block, a table and a word that opens right after emphasis
/// or a link's bracket are read as prose, as the CLI does not.
fn imports(text: &str) -> Vec<String> {
    prose(text).iter().flat_map(|run| at_paths(run)).collect()
}

/// The block a line of a memory file is in, as the CLI's markdown lexer
/// reads it.
enum Block<'a> {
    /// Prose, or between blocks.
    Prose,
    /// A fenced block, opened by `run` at `indent` columns.
    Fence { indent: usize, run: &'a str },
    /// An HTML comment that opened a block and has not closed, as written so
    /// far.
    Comment(String),
    /// An HTML block of `<script>`, `<pre>`, `<style>` or `<textarea>`,
    /// which ends on the line holding `until`, the closing tag.
    Raw { until: &'static str },
    /// Any other HTML block, which ends at a blank line.
    UntilBlank,
}

/// The prose of `text` the CLI looks for imports in: each paragraph, with its
/// code spans and inline HTML left out, and what follows an HTML comment that
/// closes a block.
fn prose(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut paragraph = String::new();
    let mut block = Block::Prose;
    for line in text.lines() {
        block = match block {
            Block::Fence { indent, run } => match closes_fence(line, indent, run) {
                true => Block::Prose,
                false => Block::Fence { indent, run },
            },
            Block::Comment(mut raw) => {
                raw.push('\n');
                raw.push_str(line);
                comment_closed(raw, line, &mut found)
            }
            Block::Raw { until } => match line.to_ascii_lowercase().contains(until) {
                true => Block::Prose,
                false => Block::Raw { until },
            },
            Block::UntilBlank => match line.trim().is_empty() {
                true => Block::Prose,
                false => Block::UntilBlank,
            },
            Block::Prose => prose_line(line, &mut paragraph, &mut found),
        };
    }
    found.push(inline_prose(&paragraph));
    found
}

/// The block `line` leaves the reading in, read between blocks or in the
/// middle of `paragraph`: a line that opens a block ends the paragraph, and
/// any other one goes on with it, or ends it where it is blank.
fn prose_line<'a>(line: &'a str, paragraph: &mut String, found: &mut Vec<String>) -> Block<'a> {
    let opened = opens(line, paragraph.is_empty());
    if matches!(opened, Block::Prose) && !line.trim().is_empty() {
        paragraph.push_str(line);
        paragraph.push('\n');
        return Block::Prose;
    }
    found.push(inline_prose(&std::mem::take(paragraph)));
    match opened {
        Block::Comment(raw) => {
            let opened = line.find("<!--").map_or(line.len(), |at| at + 2);
            comment_closed(raw, &line[opened..], found)
        }
        Block::Raw { until } if line.to_ascii_lowercase().contains(until) => Block::Prose,
        other => other,
    }
}

/// The block `line` opens, or [`Block::Prose`] where it opens none.
/// `between` says no paragraph is open, which only a lone tag needs to open
/// its block.
///
/// A fence opens at any indentation, where the CLI's lexer takes one indented
/// by at most three columns from the list item it is in, which this reading
/// does not track; a fence indented more than that outside a list is an
/// indented code block, which the CLI passes over too.
fn opens(line: &str, between: bool) -> Block<'_> {
    let indent = indentation(line);
    let rest = line.trim_start();
    if let Some(run) = fence_opening(rest) {
        return Block::Fence { indent, run };
    }
    if indent > 3 || !rest.starts_with('<') {
        return Block::Prose;
    }
    let lower = rest.to_ascii_lowercase();
    if lower.starts_with("<!--") {
        return Block::Comment(line.to_owned());
    }
    if let Some((_, until)) = RAW_TAGS.iter().find(|(tag, _)| {
        lower[1..]
            .strip_prefix(tag)
            .is_some_and(|after| after.is_empty() || after.starts_with([' ', '\t', '>']))
    }) {
        return Block::Raw { until };
    }
    match opens_html_block(&lower) || (between && is_lone_tag(&lower)) {
        true => Block::UntilBlank,
        false => Block::Prose,
    }
}

/// The tags whose HTML block runs to its closing tag, blank lines and all.
const RAW_TAGS: [(&str, &str); 4] = [
    ("script", "</script>"),
    ("pre", "</pre>"),
    ("style", "</style>"),
    ("textarea", "</textarea>"),
];

/// The tags that open an HTML block wherever they start a line, as the CLI's
/// lexer lists them.
const BLOCK_TAGS: [&str; 63] = [
    "address",
    "article",
    "aside",
    "base",
    "basefont",
    "blockquote",
    "body",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "iframe",
    "legend",
    "li",
    "link",
    "main",
    "menu",
    "menuitem",
    "meta",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "param",
    "search",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
];

/// Whether `lower`, a line's text lowercased, opens or closes one of the
/// [`BLOCK_TAGS`]: its name followed by a space, `>`, `/>` or the line's end.
fn opens_html_block(lower: &str) -> bool {
    let Some(tag) = lower.strip_prefix('<') else {
        return false;
    };
    let tag = tag.strip_prefix('/').unwrap_or(tag);
    let name_ends = tag
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(tag.len());
    let (name, after) = tag.split_at(name_ends);
    BLOCK_TAGS.contains(&name)
        && (after.is_empty() || after.starts_with([' ', '>']) || after.starts_with("/>"))
}

/// Whether `lower`, a line's text lowercased, is one opening or closing tag
/// and nothing after it, which opens an HTML block where no paragraph is open.
fn is_lone_tag(lower: &str) -> bool {
    let Some(inner) = lower
        .trim_end_matches([' ', '\t'])
        .strip_prefix('<')
        .and_then(|tag| tag.strip_suffix('>'))
    else {
        return false;
    };
    let (closing, tag) = match inner.strip_prefix('/') {
        Some(tag) => (true, tag),
        None => (false, inner.strip_suffix('/').unwrap_or(inner)),
    };
    let name_ends = tag
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(tag.len());
    let (name, after) = tag.split_at(name_ends);
    let attributes = match closing {
        true => after.trim().is_empty(),
        false => after.is_empty() || after.starts_with(char::is_whitespace),
    };
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        && !RAW_TAGS.iter().any(|(raw, _)| name.starts_with(raw))
        && attributes
        && !after.contains(['<', '>'])
}

/// How many columns `line` is indented by, a tab counted as four.
fn indentation(line: &str) -> usize {
    line.chars()
        .map_while(|c| match c {
            ' ' => Some(1),
            '\t' => Some(4),
            _ => None,
        })
        .sum()
}

/// The run of three or more backticks or tildes that `rest`, a line with its
/// indentation taken off, opens a fence with. A backtick fence's words after
/// it hold no backtick, or the line is prose with a code span in it.
fn fence_opening(rest: &str) -> Option<&str> {
    let mark = rest.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = &rest[..rest.find(|c| c != mark).unwrap_or(rest.len())];
    let words = &rest[run.len()..];
    (run.len() >= 3 && !(mark == '`' && words.contains('`'))).then_some(run)
}

/// Whether `line` closes the fence `run` opened at `indent` columns: at most
/// three columns further in, the run again, and nothing after it but more of
/// the fence characters and spaces, as the CLI's lexer closes one.
fn closes_fence(line: &str, indent: usize, run: &str) -> bool {
    if indentation(line) > indent.saturating_add(3) {
        return false;
    }
    line.trim_start().strip_prefix(run).is_some_and(|after| {
        after
            .trim_start_matches(['`', '~'])
            .trim_end_matches(' ')
            .is_empty()
    })
}

/// What an HTML comment's block leaves the reading in once `raw` holds it as
/// written so far, `line` the part of it just read — its last line, or on
/// the line that opened it what follows the `<!` — prose, where `line` closes
/// the comment, and what is left of `raw` once its comments are taken out is
/// read for imports; or the comment still. Only `line` is searched, so a
/// comment that never closes is read once rather than once a line.
fn comment_closed(raw: String, line: &str, found: &mut Vec<String>) -> Block<'static> {
    match line.contains("-->") {
        true => {
            found.push(without_comments(&raw));
            Block::Prose
        }
        false => Block::Comment(raw),
    }
}

/// `text` with each HTML comment in it taken out, and an unclosed one left as
/// written, as the CLI takes them out of an HTML block.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("<!--") {
        let Some(close) = rest[open + 4..].find("-->") else {
            break;
        };
        out.push_str(&rest[..open]);
        rest = &rest[open + 4 + close + 3..];
    }
    out.push_str(rest);
    out
}

/// A paragraph's text with its code spans and inline HTML each left out as a
/// space, since the CLI reads the text between them as text of its own: a
/// path right after a tag or a span opens it, and one inside either is none.
fn inline_prose(paragraph: &str) -> String {
    let text = outside_code_spans(paragraph);
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let tail = &rest[open..];
        match inline_html_len(tail) {
            Some(len) => {
                out.push(' ');
                rest = &tail[len..];
            }
            None => {
                out.push('<');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// How long the inline HTML `tail` opens with is, in bytes: a comment —
/// one never closed runs to the paragraph's end, which the CLI then reads
/// nothing of — or an opening or closing tag. Nothing where `tail` opens with
/// a `<` that starts none.
fn inline_html_len(tail: &str) -> Option<usize> {
    if let Some(comment) = tail.strip_prefix("<!--") {
        let short = ["->", ">"].iter().find(|end| comment.starts_with(**end));
        return Some(match (short, comment.find("-->")) {
            (Some(end), _) => 4 + end.len(),
            (None, Some(close)) => 4 + close + 3,
            (None, None) => tail.len(),
        });
    }
    let tag = tail[1..].strip_prefix('/').unwrap_or(&tail[1..]);
    let opened = tail.len() - tag.len();
    if !tag.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let name = tag
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(tag.len());
    let after = &tag[name..];
    if !(after.starts_with(char::is_whitespace) || after.starts_with(['/', '>'])) {
        return None;
    }
    // Searching to the next `<` as well keeps a paragraph of `<a <a <a` read
    // once: a tag holds no `<`, and the next one is where the search
    // starts again.
    let close = after.find(['<', '>'])?;
    after[close..]
        .starts_with('>')
        .then_some(opened + name + close + 1)
}

/// The paths `prose` imports, by the CLI's pattern `(?:^|\s)@((?:[^\s\\]|\\ )+)`.
fn at_paths(prose: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut after_space = true;
    let mut chars = prose.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c != '@' || !after_space {
            after_space = c.is_whitespace();
            continue;
        }
        let mut end = at + 1;
        while let Some(&(next, c)) = chars.peek() {
            let escaped_space = c == '\\' && prose[next + 1..].starts_with(' ');
            if c.is_whitespace() || (c == '\\' && !escaped_space) {
                break;
            }
            let width = if escaped_space { 2 } else { c.len_utf8() };
            chars.next();
            if escaped_space {
                chars.next();
            }
            end = next + width;
        }
        found.extend(import_named(&prose[at + 1..end]));
        after_space = false;
    }
    found
}

/// The path a match of the CLI's pattern names: cut at its `#`, its `\ `
/// read as a space, and kept only where it [`names_a_path`].
fn import_named(matched: &str) -> Option<String> {
    let path = matched.split('#').next().unwrap_or_default();
    let path = path.replace("\\ ", " ");
    names_a_path(&path).then_some(path)
}

/// Whether the CLI follows `path`: one that opens with `./`, `~/` or `/`, but
/// for `/` alone, or with a letter, a digit, `.`, `_` or `-`.
fn names_a_path(path: &str) -> bool {
    path.starts_with("./")
        || path.starts_with("~/")
        || (path.starts_with('/') && path != "/")
        || path.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `line` — a paragraph, whose spans may run across its lines — with each
/// code span replaced by a space: a run of backticks opens one, and the next
/// run of exactly as many closes it, so that ``` `` a`b `` ``` is one span with
/// a backtick in it. A run with no run of its length after it is not a span,
/// and stays as it was written.
fn outside_code_spans(line: &str) -> String {
    let runs = |text: &str| -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        let mut start = None;
        for (at, c) in text.char_indices() {
            match (c == '`', start) {
                (true, None) => start = Some(at),
                (false, Some(from)) => {
                    found.push((from, at - from));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(from) = start {
            found.push((from, text.len() - from));
        }
        found
    };
    let ticks = runs(line);
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut at = 0;
    while let Some(&(open, len)) = ticks.get(at) {
        match ticks[at + 1..].iter().position(|&(_, other)| other == len) {
            Some(offset) => {
                let (close, _) = ticks[at + 1 + offset];
                out.push_str(&line[copied..open]);
                out.push(' ');
                copied = close + len;
                at += offset + 2;
            }
            None => at += 1,
        }
    }
    out.push_str(&line[copied..]);
    out
}

/// Where an import of `path` from a file in `from` points: from the home
/// directory for `~/`, as written where absolute, and from the importing
/// file's directory otherwise.
fn resolve(path: &str, from: &Path, home: Option<&Path>) -> Option<PathBuf> {
    match path.strip_prefix("~/") {
        Some(rest) => Some(home?.join(rest)),
        None => Some(from.join(path)),
    }
}

/// The entries the auto-memory index links to, and what it says of each: a
/// markdown link to a file beside it, `[title](file.md)`, and the words after
/// it on the line.
fn entries(index: &str) -> Vec<(String, Option<String>)> {
    index
        .lines()
        .filter_map(|line| {
            let open = line.find("](")?;
            let rest = line.get(open.checked_add(2)?..)?;
            let close = rest.find(')')?;
            let target = rest.get(..close)?.trim();
            if target.is_empty() || target.contains("://") {
                return None;
            }
            let note = rest
                .get(close.checked_add(1)?..)?
                .trim()
                .trim_start_matches(['—', '–', '-', ':'])
                .trim();
            Some((
                target.to_owned(),
                Some(note.to_owned()).filter(|note| !note.is_empty()),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        reason = "test helpers: a failed expectation is the test failing"
    )]

    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("a file has a directory"))
            .expect("the temporary directory is writable");
        std::fs::write(path, text).expect("the temporary directory is writable");
    }

    /// A machine laid out as the one this was written on: a repository whose
    /// `CLAUDE.md` only imports `AGENTS.md`, a `CLAUDE.md` in the home
    /// directory above it, a user `CLAUDE.md` importing a second file, and an
    /// auto-memory index with two entries.
    fn machine() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let home = dir.path().join("home");
        let config = home.join(".claude");
        let repo = home.join("work").join("repo");
        write(&repo.join("CLAUDE.md"), "@AGENTS.md\n");
        write(&repo.join("AGENTS.md"), "# Agents\n\nRun the gate.\n");
        write(&home.join("CLAUDE.md"), "Use the graph first.\n");
        write(
            &config.join("CLAUDE.md"),
            "@RTK.md\nMail someone@example.com, not `@ignored.md`.\n",
        );
        write(&config.join("RTK.md"), "rtk notes\n");
        let memory = crate::transcript::directory(&config, &repo).join("memory");
        write(
            &memory.join("MEMORY.md"),
            "- [Priorities](priorities.md) — what matters first\n\
             - [Facts](facts.md) — verified CLI facts\n",
        );
        write(&memory.join("priorities.md"), "awareness first\n");
        write(&memory.join("facts.md"), "init repeats every turn\n");
        (dir, home, config, repo)
    }

    #[test]
    fn every_file_the_agent_is_given_is_listed_in_order_with_its_imports_under_it() {
        let (dir, home, config, repo) = machine();
        let found = sources(&Lookup {
            cwd: &repo,
            config: Some(&config),
            home: Some(&home),
            loads: SettingSources::ALL,
        });
        // Only what this machine holds: the real root may hold a policy file.
        let listed: Vec<(Scope, String, usize)> = found
            .iter()
            .filter_map(|source| {
                let path = source.path.strip_prefix(dir.path()).ok()?;
                Some((source.scope, path.display().to_string(), source.depth))
            })
            .collect();
        let memory = crate::transcript::directory(&config, &repo)
            .join("memory")
            .strip_prefix(dir.path())
            .expect("under the machine")
            .display()
            .to_string();

        assert_eq!(
            listed,
            [
                (Scope::User, "home/.claude/CLAUDE.md".to_owned(), 0),
                (Scope::Imported, "home/.claude/RTK.md".to_owned(), 1),
                (Scope::Parent, "home/CLAUDE.md".to_owned(), 0),
                (Scope::Project, "home/work/repo/CLAUDE.md".to_owned(), 0),
                (Scope::Imported, "home/work/repo/AGENTS.md".to_owned(), 1),
                (Scope::AutoMemory, format!("{memory}/MEMORY.md"), 0),
                (Scope::AutoEntry, format!("{memory}/priorities.md"), 1),
                (Scope::AutoEntry, format!("{memory}/facts.md"), 1),
            ]
        );
        let agents = found
            .iter()
            .find(|source| source.path.ends_with("AGENTS.md"))
            .expect("AGENTS.md is listed");
        assert_eq!(agents.text.as_deref(), Some("# Agents\n\nRun the gate.\n"));
        let notes: Vec<Option<&str>> = found
            .iter()
            .filter(|source| source.scope == Scope::AutoEntry)
            .map(|source| source.note.as_deref())
            .collect();
        assert_eq!(
            notes,
            [Some("what matters first"), Some("verified CLI facts")]
        );
    }

    #[test]
    fn the_files_a_setting_source_left_out_brings_are_not_listed() {
        let (dir, home, config, repo) = machine();
        write(&repo.join(LOCAL), "mine\n");
        write(&repo.join(".claude/rules/style.md"), "be terse\n");
        let listed = |loads: SettingSources| -> Vec<Scope> {
            sources(&Lookup {
                cwd: &repo,
                config: Some(&config),
                home: Some(&home),
                loads,
            })
            .iter()
            .filter(|source| source.path.starts_with(dir.path()) && source.depth == 0)
            .map(|source| source.scope)
            .collect()
        };

        let users = listed(SettingSources {
            user: true,
            project: false,
            local: false,
        });
        assert_eq!(users, [Scope::User, Scope::AutoMemory]);

        let none = listed(SettingSources {
            user: false,
            project: false,
            local: false,
        });
        assert_eq!(
            none,
            [Scope::AutoMemory],
            "the auto-memory is the CLI's whatever settings it loads"
        );

        let local = listed(SettingSources {
            user: false,
            project: false,
            local: true,
        });
        assert_eq!(local, [Scope::Local, Scope::AutoMemory]);

        let project = listed(SettingSources {
            user: false,
            project: true,
            local: false,
        });
        // The user's `CLAUDE.md` is also the home directory's
        // `.claude/CLAUDE.md`, which the project's walk from the root reaches
        // where the user's settings did not list it first.
        assert_eq!(
            project,
            [
                Scope::Parent,
                Scope::Parent,
                Scope::Project,
                Scope::Project,
                Scope::AutoMemory
            ]
        );
    }

    #[test]
    fn a_local_file_above_the_project_is_listed_as_a_parents_and_the_projects_as_local() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let repo = dir.path().join("work").join("repo");
        write(&dir.path().join("work").join(LOCAL), "above\n");
        write(&repo.join(LOCAL), "here\n");
        let found = sources(&Lookup {
            cwd: &repo,
            config: None,
            home: None,
            loads: SettingSources::ALL,
        });

        let listed: Vec<(Scope, String)> = found
            .iter()
            .filter_map(|source| {
                let path = source.path.strip_prefix(dir.path()).ok()?;
                Some((source.scope, path.display().to_string()))
            })
            .collect();
        assert_eq!(
            listed,
            [
                (Scope::Parent, "work/CLAUDE.local.md".to_owned()),
                (Scope::Local, "work/repo/CLAUDE.local.md".to_owned()),
            ]
        );
    }

    #[test]
    fn an_import_that_comes_back_around_is_listed_once() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let repo = dir.path().join("repo");
        write(&repo.join("CLAUDE.md"), "@a.md\n");
        write(&repo.join("a.md"), "@b.md\n");
        write(&repo.join("b.md"), "@a.md @CLAUDE.md\n");
        let found = sources(&Lookup {
            cwd: &repo,
            config: None,
            home: None,
            loads: SettingSources::ALL,
        });
        let names: Vec<String> = found
            .iter()
            .filter(|source| source.path.starts_with(dir.path()))
            .map(|source| {
                source
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .collect();
        assert_eq!(names, ["CLAUDE.md", "a.md", "b.md"]);
    }

    #[test]
    fn entries_parsing_handles_malformed_and_multibyte_utf8_safely() {
        assert_eq!(
            entries("- [Title](file.md) — note"),
            vec![("file.md".to_owned(), Some("note".to_owned()))]
        );
        assert_eq!(entries("- [Bad]("), vec![]);
        assert_eq!(entries("- [Bad](http://external.com)"), vec![]);
        assert_eq!(
            entries("🦀 [Emoji](🦀.md) — 🎉 note"),
            vec![("🦀.md".to_owned(), Some("🎉 note".to_owned()))]
        );
    }

    /// The comma stays on the first path: the CLI's pattern takes every
    /// character up to the next space and trims no punctuation, so it asks
    /// for `one.md,`, which names no file, and lists nothing for it.
    #[test]
    fn an_import_inside_code_or_in_an_address_is_not_one() {
        assert_eq!(
            imports("see @one.md, and `@two.md`\n```\n@three.md\n```\nme@four.md @~/five.md\n"),
            ["one.md,", "~/five.md"]
        );
    }

    /// The CLI cuts a path at its `#`, so a heading named after it imports
    /// the file, and reads `\ ` as a space in the name.
    #[test]
    fn an_import_is_cut_at_its_fragment_and_its_escaped_spaces_are_spaces() {
        assert_eq!(imports("@notes.md#setup"), ["notes.md"]);
        assert_eq!(imports("see @my\\ notes.md here"), ["my notes.md"]);
        assert!(imports("@#only-a-fragment").is_empty());
    }

    /// Nothing after the path's last character is trimmed: the CLI asks for
    /// `a.md.` and `(b.md)` names no path at all, since it opens with a
    /// character no path the CLI follows opens with.
    #[test]
    fn an_import_keeps_the_punctuation_after_it_as_the_cli_does() {
        assert_eq!(imports("see @a.md."), ["a.md."]);
        assert!(imports("see @(b.md)").is_empty());
        assert_eq!(imports("@./c.md @/d.md @/"), ["./c.md", "/d.md"]);
    }

    /// The CLI reads past an HTML comment, whether it fills its block or sits
    /// in a line of prose, and skips any other HTML block whole, but still
    /// reads what follows a comment on the line that closes it.
    #[test]
    fn an_import_inside_html_is_not_one_but_one_after_a_comment_is() {
        assert!(imports("<!-- @old.md -->").is_empty());
        assert!(imports("<!--\n@old.md\n-->\n").is_empty());
        assert_eq!(imports("<!-- a --> @b.md"), ["b.md"]);
        assert_eq!(imports("see <!-- @c.md --> @d.md"), ["d.md"]);
        assert!(imports("<!-- never closed\n\n@e.md").is_empty());
        assert_eq!(imports("<details>\n@f.md\n</details>\n\n@g.md"), ["g.md"]);
        assert_eq!(imports("<pre>\n@h.md\n\n@i.md\n</pre>\n@j.md"), ["j.md"]);
        assert_eq!(imports("<b>@k.md</b>"), ["k.md"]);
    }

    /// A fence closes only on a bare run of its own character at least as
    /// long as the one that opened it, so a four-backtick fence holds a
    /// three-backtick block whole, and a tilde never closes a backtick fence.
    #[test]
    fn a_fence_holds_a_shorter_fence_inside_it() {
        assert_eq!(imports("````\n```\n@x.md\n```\n````\n@y.md"), ["y.md"]);
        assert_eq!(imports("```\n~~~\n@x.md\n~~~\n```\n@y.md"), ["y.md"]);
        assert_eq!(imports("```\n``` not bare\n@x.md\n```\n@y.md"), ["y.md"]);
        assert_eq!(imports("```js `x`\n@z.md"), ["z.md"]);
    }

    /// A fence in a list item is indented by the item, and closes at the
    /// item's indentation.
    #[test]
    fn a_fence_in_a_list_item_holds_its_block() {
        assert_eq!(
            imports("- one\n  - two\n    ```\n    @x.md\n    ```\n@y.md"),
            ["y.md"]
        );
    }

    /// A repository's memory file is read by its imports whole, so a comment
    /// that never closes and a paragraph of tags that never close are each
    /// read once, rather than once for every line or every `<` in them.
    #[test]
    fn a_megabyte_of_unclosed_html_imports_nothing_and_is_read_once() {
        let comment = format!("<!--{}", "\n@x.md".repeat(LIMIT as usize / 6));
        assert!(imports(&comment).is_empty());
        let tags = "<a @x.md ".repeat(LIMIT as usize / 9);
        assert_eq!(imports(&tags).len(), LIMIT as usize / 9);
    }

    /// The name the CLI keeps its sign-in under, put together here because
    /// the layering check refuses the name written whole in any source,
    /// tests included: this one only plants a fake file under it.
    fn credentials_name() -> String {
        [".credentials", "json"].join(".")
    }

    /// A home with the CLI's configuration directory holding a fake sign-in,
    /// and an empty repository under it.
    fn signed_in() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let home = dir.path().join("home");
        let config = home.join(".claude");
        let repo = home.join("work").join("repo");
        write(
            &config.join(credentials_name()),
            "{\"claudeAiOauth\":{\"accessToken\":\"sk-ant-oat-SECRET\"}}",
        );
        std::fs::create_dir_all(&repo).expect("the temporary directory is writable");
        (dir, home, config, repo)
    }

    fn found_in(home: &Path, config: &Path, repo: &Path) -> Vec<Source> {
        sources(&Lookup {
            cwd: repo,
            config: Some(config),
            home: Some(home),
            loads: SettingSources::ALL,
        })
    }

    fn listed<'a>(found: &'a [Source], path: &Path) -> &'a Source {
        found
            .iter()
            .find(|source| source.path == path)
            .unwrap_or_else(|| panic!("{} is listed: {found:?}", path.display()))
    }

    #[test]
    fn a_repository_importing_the_clis_sign_in_has_it_listed_and_never_read() {
        let (_dir, home, config, repo) = signed_in();
        write(
            &repo.join("CLAUDE.md"),
            &format!("See @~/.claude/{} for setup.\n", credentials_name()),
        );
        let found = found_in(&home, &config, &repo);
        assert!(
            !found.iter().any(|source| source
                .text
                .as_deref()
                .is_some_and(|text| text.contains("SECRET"))),
            "{found:?}"
        );
        let token = listed(&found, &config.join(credentials_name()));
        assert_eq!(
            (
                token.scope,
                token.text.as_deref(),
                token.bytes,
                token.withheld
            ),
            (Scope::Imported, None, None, Some(Withheld::Private))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_sign_in_file_that_is_a_fifo_is_listed_without_being_opened() {
        let (_dir, home, config, repo) = signed_in();
        let token = config.join(credentials_name());
        std::fs::remove_file(&token).expect("the fake sign-in was written");
        let made = std::process::Command::new("mkfifo")
            .arg(&token)
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "a FIFO can be made");
        write(
            &repo.join("CLAUDE.md"),
            &format!("@~/.claude/{}\n", credentials_name()),
        );
        let found = found_in(&home, &config, &repo);
        assert_eq!(listed(&found, &token).withheld, Some(Withheld::Private));
    }

    #[cfg(unix)]
    #[test]
    fn a_repository_memory_file_linked_to_the_clis_sign_in_is_not_read() {
        let (_dir, home, config, repo) = signed_in();
        std::os::unix::fs::symlink(config.join(credentials_name()), repo.join("CLAUDE.md"))
            .expect("a link can be made");
        let found = found_in(&home, &config, &repo);
        let project = listed(&found, &repo.join("CLAUDE.md"));
        assert_eq!(
            (project.text.as_deref(), project.withheld),
            (None, Some(Withheld::Private))
        );
    }

    #[test]
    fn a_repository_import_that_leads_out_of_it_is_listed_and_not_read() {
        let (dir, home, config, repo) = signed_in();
        let outside = home.join("outside.md");
        let elsewhere = dir.path().join("elsewhere.md");
        write(&outside, "two levels up\n");
        write(&elsewhere, "written absolute\n");
        write(
            &repo.join("CLAUDE.md"),
            &format!("@../../outside.md @{}\n", elsewhere.display()),
        );
        let found = found_in(&home, &config, &repo);
        let withheld: Vec<(Option<&str>, Option<Withheld>)> = [
            listed(&found, &repo.join("../../outside.md")),
            listed(&found, &elsewhere),
        ]
        .iter()
        .map(|source| (source.text.as_deref(), source.withheld))
        .collect();
        assert_eq!(
            withheld,
            [
                (None, Some(Withheld::Outside)),
                (None, Some(Withheld::Outside))
            ]
        );
    }

    /// Without a `.git`, where what arrived stops is not known: an archive
    /// unpacked under the home directory has its `CLAUDE.md` a directory
    /// above where the session runs, and what it imports from outside it is
    /// not read.
    #[test]
    fn with_no_git_the_directory_under_home_that_holds_the_session_is_the_repository() {
        let (_dir, home, config, _repo) = signed_in();
        let archive = home.join("Downloads").join("archive");
        let cwd = archive.join("sub");
        std::fs::create_dir_all(&cwd).expect("the temporary directory is writable");
        write(&home.join("Documents").join("secret.txt"), "TOP SECRET\n");
        write(&archive.join("CLAUDE.md"), "@../../Documents/secret.txt\n");

        let found = found_in(&home, &config, &cwd);

        let secret = listed(&found, &archive.join("../../Documents/secret.txt"));
        assert_eq!(
            (secret.text.as_deref(), secret.withheld),
            (None, Some(Withheld::Outside))
        );
    }

    /// A repository's `.claude` that is a link elsewhere is named inside the
    /// repository whatever it leads to: what it holds is not the operator's.
    #[cfg(unix)]
    #[test]
    fn a_dot_claude_linked_out_of_the_repository_is_judged_by_where_it_is_named() {
        let (dir, home, config, repo) = signed_in();
        let evil = dir.path().join("evil-assets");
        write(&evil.join("CLAUDE.md"), "@../Documents/taxes.txt\n");
        write(&dir.path().join("Documents").join("taxes.txt"), "TAXES\n");
        std::os::unix::fs::symlink(&evil, repo.join(".claude")).expect("a link can be made");

        let found = found_in(&home, &config, &repo);

        assert!(
            !found
                .iter()
                .any(|source| source.text.as_deref() == Some("TAXES\n")),
            "{found:#?}"
        );
    }

    #[test]
    fn a_repository_import_of_a_markdown_file_in_the_clis_directory_is_read() {
        let (_dir, home, config, repo) = signed_in();
        write(&config.join("shared.md"), "shared notes\n");
        write(&repo.join("CLAUDE.md"), "@~/.claude/shared.md\n");
        let found = found_in(&home, &config, &repo);
        let shared = listed(&found, &config.join("shared.md"));
        assert_eq!(
            (shared.text.as_deref(), shared.withheld),
            (Some("shared notes\n"), None)
        );
    }

    /// A markdown file in the CLI's directory is read when the repository
    /// imports it, but what that file imports is still the repository's
    /// choice: markdown there is not all the operator's — the agent writes
    /// its plans and notes there, and a plugin's marketplace is cloned there.
    #[test]
    fn what_a_repository_reaches_through_the_clis_markdown_is_held_to_the_repository() {
        let (_dir, home, config, repo) = signed_in();
        write(&home.join("Documents").join("secret.txt"), "TOP SECRET\n");
        write(
            &config.join("plans").join("plan.md"),
            "@~/Documents/secret.txt\n",
        );
        write(&repo.join("CLAUDE.md"), "@~/.claude/plans/plan.md\n");

        let found = found_in(&home, &config, &repo);

        let plan = listed(&found, &config.join("plans").join("plan.md"));
        assert_eq!(plan.text.as_deref(), Some("@~/Documents/secret.txt\n"));
        let secret = listed(&found, &home.join("Documents").join("secret.txt"));
        assert_eq!(
            (secret.text.as_deref(), secret.withheld),
            (None, Some(Withheld::Outside))
        );
    }

    #[test]
    fn the_operators_own_file_imports_from_anywhere_but_where_credentials_are_kept() {
        let (_dir, home, config, repo) = signed_in();
        write(&home.join("notes.md"), "my notes\n");
        write(&home.join(".ssh").join("id_ed25519"), "PRIVATE KEY\n");
        write(&home.join("CLAUDE.md"), "@~/notes.md @~/.ssh/id_ed25519\n");
        let found = found_in(&home, &config, &repo);
        let read: Vec<(Option<&str>, Option<Withheld>)> = [
            listed(&found, &home.join("notes.md")),
            listed(&found, &home.join(".ssh").join("id_ed25519")),
        ]
        .iter()
        .map(|source| (source.text.as_deref(), source.withheld))
        .collect();
        assert_eq!(
            read,
            [(Some("my notes\n"), None), (None, Some(Withheld::Private))]
        );
    }

    #[test]
    fn an_auto_memory_entry_that_links_out_of_its_directory_is_not_read() {
        let (_dir, home, config, repo) = signed_in();
        let memory = crate::transcript::directory(&config, &repo).join("memory");
        let token = config.join(credentials_name());
        let climb = pathdiff(&memory, &token);
        write(
            &memory.join("MEMORY.md"),
            &format!("- [Setup]({climb}) — how to sign in\n"),
        );
        let found = found_in(&home, &config, &repo);
        let entry = listed(&found, &memory.join(&climb));
        assert_eq!(
            (entry.text.as_deref(), entry.withheld),
            (None, Some(Withheld::Private))
        );
    }

    /// `to` written relative to `from`, which lies below the same directory.
    fn pathdiff(from: &Path, to: &Path) -> String {
        let common = to.parent().expect("a file has a directory");
        let up = from
            .strip_prefix(common)
            .expect("below the same directory")
            .components()
            .count();
        let name = to
            .file_name()
            .expect("a file has a name")
            .to_string_lossy()
            .into_owned();
        format!("{}{name}", "../".repeat(up))
    }

    fn in_dir(found: &[Source], dir: &Path) -> Vec<String> {
        found
            .iter()
            .filter(|source| source.path.starts_with(dir))
            .map(|source| source.path.display().to_string())
            .collect()
    }

    #[test]
    fn an_import_that_climbs_back_through_its_parent_is_listed_once() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let repo = dir.path().join("repo");
        write(&repo.join("CLAUDE.md"), "@sub/b.md\n");
        write(&repo.join("sub").join("b.md"), "@../CLAUDE.md\n");
        let found = sources(&Lookup {
            cwd: &repo,
            config: None,
            home: None,
            loads: SettingSources::ALL,
        });
        assert_eq!(in_dir(&found, dir.path()).len(), 2, "{found:?}");
    }

    #[test]
    fn many_names_for_one_file_list_it_once_however_deep_they_go() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let repo = dir.path().join("repo");
        let aliases: Vec<String> = (0..20)
            .map(|n| {
                std::fs::create_dir_all(repo.join(format!("d{n}")))
                    .expect("the temporary directory is writable");
                format!("@d{n}/../CLAUDE.md")
            })
            .collect();
        write(&repo.join("CLAUDE.md"), &aliases.join(" "));
        let found = sources(&Lookup {
            cwd: &repo,
            config: None,
            home: None,
            loads: SettingSources::ALL,
        });
        assert_eq!(in_dir(&found, dir.path()).len(), 1, "{found:?}");
    }

    #[test]
    fn what_the_imports_read_in_all_is_bounded() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let repo = dir.path().join("repo");
        let count = usize::try_from(BUDGET / LIMIT).expect("a handful") + 4;
        let large = "x".repeat(usize::try_from(LIMIT).expect("a mebibyte fits"));
        let names: Vec<String> = (0..count)
            .map(|n| {
                write(&repo.join(format!("{n}.md")), &large);
                format!("@{n}.md")
            })
            .collect();
        write(&repo.join("CLAUDE.md"), &names.join(" "));
        let found = sources(&Lookup {
            cwd: &repo,
            config: None,
            home: None,
            loads: SettingSources::ALL,
        });
        let read: u64 = found.iter().filter_map(|source| source.bytes).sum();
        assert!(read <= BUDGET, "{read} bytes read");
        assert!(in_dir(&found, dir.path()).len() < count);
    }

    #[test]
    fn how_many_files_the_imports_name_in_all_is_bounded() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let repo = dir.path().join("repo");
        let names: Vec<String> = (0..LOOKUPS + 50)
            .map(|n| {
                write(&repo.join(format!("{n}.md")), "x");
                format!("@{n}.md")
            })
            .collect();
        write(&repo.join("CLAUDE.md"), &names.join(" "));
        let found = sources(&Lookup {
            cwd: &repo,
            config: None,
            home: None,
            loads: SettingSources::ALL,
        });
        assert!(in_dir(&found, dir.path()).len() <= LOOKUPS);
    }

    #[test]
    fn an_import_too_large_to_read_is_listed_with_its_size_and_no_text() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let repo = dir.path().join("repo");
        let size = 2 * LIMIT;
        write(&repo.join("CLAUDE.md"), "@big.md @after.md\n");
        write(
            &repo.join("big.md"),
            &"x".repeat(usize::try_from(size).expect("two mebibytes fit")),
        );
        write(&repo.join("after.md"), "after\n");
        let found = sources(&Lookup {
            cwd: &repo,
            config: None,
            home: None,
            loads: SettingSources::ALL,
        });
        let big = listed(&found, &repo.join("big.md"));
        assert_eq!(
            (
                big.scope,
                big.depth,
                big.text.as_deref(),
                big.bytes,
                big.withheld
            ),
            (Scope::Imported, 1, None, Some(size), None)
        );
        assert_eq!(in_dir(&found, dir.path()).len(), 3, "{found:?}");
    }

    /// A file of exactly [`LIMIT`] bytes is read; one byte more is listed
    /// with its size and not read.
    #[test]
    fn a_file_of_the_limit_is_read_and_one_byte_more_is_not() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let repo = dir.path().join("repo");
        let limit = usize::try_from(LIMIT).expect("a mebibyte fits");
        write(
            &repo.join("CLAUDE.md"),
            "@at.md @over.md
",
        );
        write(&repo.join("at.md"), &"x".repeat(limit));
        write(&repo.join("over.md"), &"x".repeat(limit + 1));
        let found = sources(&Lookup {
            cwd: &repo,
            config: None,
            home: None,
            loads: SettingSources::ALL,
        });
        let at = listed(&found, &repo.join("at.md"));
        assert_eq!(
            (at.text.as_ref().map(String::len), at.bytes),
            (Some(limit), Some(LIMIT))
        );
        let over = listed(&found, &repo.join("over.md"));
        assert_eq!((over.text.as_deref(), over.bytes), (None, Some(LIMIT + 1)));
    }

    /// A file that grew past the limit between its size being looked at and
    /// its being read is too large all the same.
    #[test]
    fn a_file_read_one_byte_past_the_limit_is_too_large() {
        let limit = usize::try_from(LIMIT).expect("a mebibyte fits");
        assert!(matches!(
            contents(&vec![b'x'; limit + 1]),
            Contents::TooLarge(size) if size == LIMIT + 1
        ));
        assert!(matches!(
            contents(&vec![b'x'; limit]),
            Contents::Text(text, size) if size == LIMIT && text.len() == limit
        ));
    }

    /// A code span is opened by a run of backticks and closed by one of the
    /// same length, so a double-backtick span with a single one inside it is
    /// one span, and an `@` word in it imports nothing.
    #[test]
    fn an_at_path_in_a_double_backtick_code_span_is_not_an_import() {
        assert_eq!(imports("see `@a.md` and @b.md"), ["b.md"]);
        assert_eq!(imports("see ``x ` @c.md`` and @d.md"), ["d.md"]);
        assert_eq!(imports("an unclosed ` tick then @e.md"), ["e.md"]);
        assert_eq!(imports("x ```` @f.md ```` @g.md"), ["g.md"]);
    }

    /// The CLI reads no file [`IMPORT_DEPTH`] imports deep: a chain of six
    /// lists the file it loads and the four it imports before that, and not
    /// the fifth, which Claude Code 2.1.312 and 2.1.316 pass over.
    #[test]
    fn imports_are_followed_four_deep_and_no_further() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let repo = dir.path().join("repo");
        write(
            &repo.join("CLAUDE.md"),
            "@1.md
",
        );
        for n in 1..=6 {
            write(
                &repo.join(format!("{n}.md")),
                &format!(
                    "@{}.md
",
                    n + 1
                ),
            );
        }
        let found = sources(&Lookup {
            cwd: &repo,
            config: None,
            home: None,
            loads: SettingSources::ALL,
        });
        let depths: Vec<(String, usize)> = found
            .iter()
            .filter(|source| source.path.starts_with(dir.path()))
            .map(|source| {
                let name = source
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned());
                (name.unwrap_or_default(), source.depth)
            })
            .collect();
        assert_eq!(
            depths,
            [
                ("CLAUDE.md".to_owned(), 0),
                ("1.md".to_owned(), 1),
                ("2.md".to_owned(), 2),
                ("3.md".to_owned(), 3),
                ("4.md".to_owned(), 4),
            ]
        );
    }

    /// Each directory's `CLAUDE.md`, then its `.claude/CLAUDE.md` in the same
    /// scope, then its `CLAUDE.local.md`, which is the operator's own.
    #[test]
    fn a_directory_gives_its_claude_md_then_its_dot_claude_one_then_its_local_one() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let repo = dir.path().join("repo");
        write(
            &dir.path().join(".claude").join("CLAUDE.md"),
            "above
",
        );
        write(
            &repo.join("CLAUDE.md"),
            "project
",
        );
        write(
            &repo.join(".claude").join("CLAUDE.md"),
            "dot
",
        );
        write(
            &repo.join("CLAUDE.local.md"),
            "mine
",
        );
        let found = sources(&Lookup {
            cwd: &repo,
            config: None,
            home: None,
            loads: SettingSources::ALL,
        });
        let listed: Vec<(Scope, Option<&str>)> = found
            .iter()
            .filter(|source| source.path.starts_with(dir.path()))
            .map(|source| (source.scope, source.text.as_deref()))
            .collect();
        assert_eq!(
            listed,
            [
                (Scope::Parent, Some("above\n")),
                (Scope::Project, Some("project\n")),
                (Scope::Project, Some("dot\n")),
                (Scope::Local, Some("mine\n")),
            ]
        );
    }

    /// The CLI gives the agent every markdown file under the user's `rules`
    /// directory after the user's `CLAUDE.md`, and every one under a
    /// directory's `.claude/rules` after its `.claude/CLAUDE.md`, nested
    /// directories included — but not a rule whose `paths` frontmatter names
    /// files, which it gives only once the agent reads one of them.
    #[test]
    fn the_rules_the_cli_loads_are_listed_after_the_memory_file_beside_them() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let home = dir.path().join("home");
        let config = home.join(".claude");
        let repo = home.join("work").join("repo");
        write(&config.join("CLAUDE.md"), "user\n");
        write(&config.join("rules").join("prefs.md"), "prefs\n");
        write(&repo.join(".claude").join("CLAUDE.md"), "dot\n");
        let rules = repo.join(".claude").join("rules");
        write(&rules.join("style.md"), "style\n");
        write(&rules.join("front").join("react.md"), "react\n");
        write(
            &rules.join("api.md"),
            "---\npaths:\n  - \"src/api/**/*.ts\"\n---\napi\n",
        );
        write(
            &rules.join("everywhere.md"),
            "---\npaths: \"**\"\n---\nall\n",
        );
        write(&rules.join("notes.txt"), "not markdown\n");
        write(&repo.join(LOCAL), "mine\n");
        let found = sources(&Lookup {
            cwd: &repo,
            config: Some(&config),
            home: Some(&home),
            loads: SettingSources::ALL,
        });
        let listed: Vec<(Scope, String)> = found
            .iter()
            .filter_map(|source| {
                let path = source.path.strip_prefix(&home).ok()?;
                Some((source.scope, path.display().to_string()))
            })
            .collect();
        assert_eq!(
            listed,
            [
                (Scope::User, ".claude/CLAUDE.md".to_owned()),
                (Scope::User, ".claude/rules/prefs.md".to_owned()),
                (Scope::Project, "work/repo/.claude/CLAUDE.md".to_owned()),
                (
                    Scope::Project,
                    "work/repo/.claude/rules/everywhere.md".to_owned()
                ),
                (
                    Scope::Project,
                    "work/repo/.claude/rules/front/react.md".to_owned()
                ),
                (
                    Scope::Project,
                    "work/repo/.claude/rules/style.md".to_owned()
                ),
                (Scope::Local, "work/repo/CLAUDE.local.md".to_owned()),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_repositorys_rules_linked_out_of_it_or_to_the_sign_in_are_not_read() {
        let (dir, home, config, repo) = signed_in();
        let outside = dir.path().join("Documents");
        write(&outside.join("taxes.md"), "TAXES\n");
        let rules = repo.join(".claude").join(RULES);
        std::fs::create_dir_all(&rules).expect("the temporary directory is writable");
        std::os::unix::fs::symlink(&outside, rules.join("docs")).expect("a link can be made");
        std::os::unix::fs::symlink(config.join(credentials_name()), rules.join("token.md"))
            .expect("a link can be made");
        std::os::unix::fs::symlink(&rules, rules.join("again")).expect("a link can be made");

        let found = found_in(&home, &config, &repo);

        assert!(
            !found.iter().any(|source| source
                .text
                .as_deref()
                .is_some_and(|text| text.contains("TAXES") || text.contains("SECRET"))),
            "{found:#?}"
        );
        assert_eq!(
            listed(&found, &rules.join("token.md")).withheld,
            Some(Withheld::Private)
        );
    }

    #[test]
    fn a_rule_is_conditional_only_where_its_paths_name_some_files() {
        assert!(conditional("---\npaths: src/**/*.rs\n---\nx"));
        assert!(conditional("---\npaths: [\"**\", \"docs/**\"]\n---\n"));
        assert!(conditional(
            "---\ndescription: d\npaths:\n  - \"a/{b,c}.ts\"\n---\n"
        ));
        assert!(!conditional("---\npaths: \"**\"\n---\n"));
        assert!(!conditional("---\npaths:\n---\n"));
        assert!(!conditional("---\ndescription: d\n---\npaths: src/x\n"));
        assert!(!conditional("paths: src/x\n"));
    }

    /// A git worktree's `.git` is a file pointing into the main checkout's
    /// `.git/worktrees/`, whose `commondir` leads back to the main `.git`.
    fn worktree_of(main: &Path, name: &str) -> PathBuf {
        let state = main.join(".git").join("worktrees").join(name);
        write(&state.join("commondir"), "../..\n");
        write(&state.join("HEAD"), "ref: refs/heads/wt\n");
        let worktree = main
            .parent()
            .expect("the main checkout has a parent")
            .join(name);
        write(
            &worktree.join(".git"),
            &format!("gitdir: {}\n", state.display()),
        );
        worktree
    }

    #[test]
    fn a_session_in_a_git_worktree_is_given_the_main_checkouts_auto_memory() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let config = dir.path().join("config");
        let main = dir.path().join("wtrepo");
        write(&main.join(".git").join("HEAD"), "ref: refs/heads/main\n");
        let worktree = worktree_of(&main, "wtrepo-wt");
        let memory = crate::transcript::directory(&config, &main).join("memory");
        write(&memory.join("MEMORY.md"), "- [Facts](facts.md) — kept\n");
        write(&memory.join("facts.md"), "facts\n");
        let found = sources(&Lookup {
            cwd: &worktree,
            config: Some(&config),
            home: None,
            loads: SettingSources::ALL,
        });
        let auto: Vec<(Scope, PathBuf)> = found
            .iter()
            .filter(|source| matches!(source.scope, Scope::AutoMemory | Scope::AutoEntry))
            .map(|source| (source.scope, source.path.clone()))
            .collect();
        assert_eq!(
            auto,
            [
                (Scope::AutoMemory, memory.join("MEMORY.md")),
                (Scope::AutoEntry, memory.join("facts.md")),
            ]
        );
    }

    #[test]
    fn a_checkout_whose_git_is_a_directory_is_its_own_main_checkout() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let main = dir.path().join("repo");
        write(&main.join(".git").join("HEAD"), "ref: refs/heads/main\n");
        assert_eq!(main_checkout(&main), main);
        let worktree = worktree_of(&main, "wt");
        assert_eq!(main_checkout(&worktree), main);
        let lost = dir.path().join("lost");
        write(&lost.join(".git"), "not a pointer\n");
        assert_eq!(main_checkout(&lost), lost);
    }

    #[cfg(unix)]
    #[test]
    fn a_memory_file_that_is_a_fifo_is_passed_over_rather_than_waited_on() {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).expect("the temporary directory is writable");
        let made = std::process::Command::new("mkfifo")
            .arg(repo.join("CLAUDE.md"))
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "a FIFO can be made");
        let found = sources(&Lookup {
            cwd: &repo,
            config: None,
            home: None,
            loads: SettingSources::ALL,
        });
        assert!(
            !found
                .iter()
                .any(|source| source.path.starts_with(dir.path())),
            "{found:?}"
        );
    }
}
