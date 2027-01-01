// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Where the session is running, and where its store lives.
//!
//! Read here rather than in the TUI, which has no business touching the
//! filesystem.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use niobe_store::Store;
use niobe_tui::app::{
    ChangeRead, Commit, CommitRead, Person, Repo, ShownChange, ShownCommit, Standing, WorkingFile,
};
use niobe_tui::watch::Watch;

/// The directory in a repository that holds Niobe's own files.
const DIR: &str = ".niobe";

/// The session store's file name inside [`DIR`].
const STORE_FILE: &str = "sessions.db";

/// Written into a new [`DIR`], so the session store is not committed by
/// accident: it holds every prompt and every tool output of every session.
/// Only the store is ignored, so anything else kept there stays committable.
const GITIGNORE: &str = "\
# Written by niobe. The session store holds every prompt and tool output of
# every session recorded here, and is not meant to be committed.
sessions.db
sessions.db-*
";

/// The name and branch the shell shows.
pub fn describe(cwd: &Path) -> Repo {
    let name = cwd
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| niobe_core::APP_NAME.to_owned());

    Repo {
        name,
        branch: git_branch(cwd),
        ..Repo::default()
    }
}

/// The directory sessions are recorded against: the nearest enclosing
/// repository, so a session started in a subdirectory is listed with the rest,
/// or `cwd` itself outside one.
pub fn root(cwd: &Path) -> PathBuf {
    cwd.ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(cwd)
        .to_path_buf()
}

/// Where the config of the repository rooted at `root` is, whether or not it
/// exists. It sits beside the session store but is not ignored with it: a
/// repository's profiles are meant to be committed and shared.
pub fn config_path(root: &Path) -> PathBuf {
    root.join(DIR).join(niobe_config::FILE_NAME)
}

/// The directory Niobe keeps its own files in, under the repository's root.
pub fn own_dir(root: &Path) -> PathBuf {
    root.join(DIR)
}

/// Where a session under `trim = true` keeps the whole outputs it trimmed,
/// and the settings it starts the `claude` CLI with.
pub fn trim_dir(root: &Path) -> PathBuf {
    root.join(DIR).join(crate::trim::DIR)
}

/// Where the session store of `root` is, whether or not it exists yet.
pub fn store_path(root: &Path) -> PathBuf {
    root.join(DIR).join(STORE_FILE)
}

/// Opens the session store of `root`, creating it — and the directory, with
/// its ignore file — if this is the first session recorded there.
pub fn open_or_create_store(root: &Path) -> Result<Store, String> {
    let dir = root.join(DIR);
    let path = store_path(root);
    let failed = |e: &dyn std::fmt::Display| {
        format!("cannot open the session store at {}: {e}", path.display())
    };

    store_stays_inside(root)?;
    private_dir(&dir).map_err(|e| failed(&e))?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(&ignore, GITIGNORE).map_err(|e| failed(&e))?;
    }
    keep_store_unpublished(root)?;
    private_file(&path).map_err(|e| failed(&e))?;
    let store = Store::open(&path).map_err(|e| failed(&e))?;
    keep_side_files_private(root);
    Ok(store)
}

/// The mode the session store and its side files are kept in: every prompt
/// and every tool output of every session is in them, including whatever a
/// tool read — an `.env`, a key — so they are the operator's alone, as the
/// CLI keeps its own transcripts.
#[cfg(unix)]
const PRIVATE_FILE: u32 = 0o600;

/// The mode of the directory the store is in, for the same reason.
#[cfg(unix)]
const PRIVATE_DIR: u32 = 0o700;

/// Makes `dir` if it is not there, readable by the operator alone, and takes
/// the other users' access away from one that is, where the mount lets it.
///
/// The config and the ignore file in it keep the mode any file would have:
/// they are meant to be committed, and a directory's own mode is not.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(PRIVATE_DIR)
            .create(dir)?;
        let _ = tighten(dir, PRIVATE_DIR);
        Ok(())
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir)
}

/// Creates the store's file with a private mode before SQLite opens it, since
/// SQLite gives the side files it makes the mode of the store, and takes the
/// other users' access away from a store made before this was.
fn private_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Created only where there is none: opening a store that is there to
        // write it would turn SQLite's own report of a read-only store into
        // a bare refusal.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(PRIVATE_FILE)
            .open(path)
        {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // On a mount that refuses the change the store is still
                // opened, as it is read, and SQLite says what it can do.
                let _ = tighten(path, PRIVATE_FILE);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Takes away from `path` every permission `private` does not grant, leaving
/// the rest of its mode as it was.
#[cfg(unix)]
fn tighten(path: &Path, private: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)?.permissions().mode();
    if mode & 0o777 & !private == 0 {
        return Ok(());
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & private))
}

/// Side files a store made before its mode was tightened keep the mode they
/// were made with until SQLite next deletes them; they are tightened here.
///
/// A side file that cannot be tightened — one another account owns, say —
/// does not stop the session: the store itself already is private, and the
/// session is not the place to settle who owns what beside it.
fn keep_side_files_private(root: &Path) {
    #[cfg(unix)]
    for suffix in STORE_SIDE_FILES {
        let mut name = store_path(root).into_os_string();
        name.push(suffix);
        let path = PathBuf::from(name);
        if path.exists() {
            let _ = tighten(&path, PRIVATE_FILE);
        }
    }
    #[cfg(not(unix))]
    let _ = root;
}

/// Opens the session store of `root` if one has been created, and never
/// creates one: listing or resuming sessions leaves a directory as it was.
pub fn open_existing_store(root: &Path) -> Result<Option<Store>, String> {
    let path = store_path(root);
    store_stays_inside(root)?;
    if !path.exists() {
        return Ok(None);
    }
    // A store made before its mode was kept private is made so here too; one
    // that cannot be — on a mount that refuses the change — is still opened.
    #[cfg(unix)]
    {
        let _ = tighten(&root.join(DIR), PRIVATE_DIR);
        let _ = tighten(&path, PRIVATE_FILE);
    }
    let store = Store::open(&path)
        .map_err(|e| format!("cannot open the session store at {}: {e}", path.display()))?;
    keep_side_files_private(root);
    Ok(Some(store))
}

/// The files beside the store that SQLite creates and writes at the store's
/// path plus a suffix: its write-ahead log, its shared-memory index and its
/// rollback journal.
const STORE_SIDE_FILES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Refuses a session store of the repository rooted at `root` that would be
/// written through a link to somewhere else.
///
/// Niobe creates `.niobe`, its ignore file and the store itself, and writes
/// every prompt and tool output of a session into the store. A cloned
/// repository chooses its links, so one committed at any of those names would
/// choose where that goes — a tracked file the next push publishes, or a file
/// of the operator's own outside the checkout. A link is followed only where
/// it leads to something that exists inside the repository, and outside its
/// git directory ([`in_git_dir`]), where a store would be a branch or a hook
/// to git; one that leads nowhere is refused too, because writing through it
/// creates a file where the link says.
pub fn store_stays_inside(root: &Path) -> Result<(), String> {
    let dir = root.join(DIR);
    let store = store_path(root);
    let mut paths = vec![dir.clone(), dir.join(".gitignore"), store.clone()];
    paths.extend(STORE_SIDE_FILES.iter().map(|suffix| {
        let mut name = store.clone().into_os_string();
        name.push(suffix);
        PathBuf::from(name)
    }));
    let real_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let git_dirs = git_dirs(root);
    paths
        .iter()
        .try_for_each(|path| link_stays_inside(&real_root, &git_dirs, path))?;
    store_is_not_tracked(root)
}

/// The store's paths relative to the repository root, as git is asked about
/// them: the store and the side files SQLite makes beside it.
fn store_pathspecs(root: &Path) -> Result<Vec<String>, String> {
    let store = store_in_tree(root)?;
    Ok(std::iter::once(String::new())
        .chain(STORE_SIDE_FILES.iter().map(|suffix| (*suffix).to_owned()))
        .map(|suffix| format!("{store}{suffix}"))
        .collect())
}

/// Where the store of `root` is in the repository's tree, as git names it:
/// relative to the root, with the links on the way to it resolved.
///
/// [`store_stays_inside`] follows a link that leads inside the repository, so
/// `.niobe` committed as a link to a directory of the repository puts the
/// store there; and git answers nothing about a path beyond a link but an
/// error, so asked about `.niobe/sessions.db` it says neither that the file
/// is tracked nor whether it is ignored. Where the store's place cannot be
/// put as a path under the root, the store is refused ([`in_tree`]).
fn store_in_tree(root: &Path) -> Result<String, String> {
    in_tree(root, &store_path(root))
}

/// Where `path`, a file of the repository rooted at `root`, is in its tree, as
/// git names it, for the reason [`store_in_tree`] gives.
///
/// Refused where it cannot be put as a path under the root — a link the clone
/// commits as `.niobe` to a directory whose name is not UTF-8, say — since the
/// path as written runs through that link, and git asked about it answers
/// only an error, which is no answer to whether it is tracked or ignored.
fn in_tree(root: &Path, path: &Path) -> Result<String, String> {
    let unnamed = || {
        format!(
            "{} cannot be named as a path git reads under {}: niobe cannot ask git whether it \
             is tracked or ignored, and will not keep its files where git may offer them for a \
             commit. Make `.niobe` a directory of its own and start again",
            path.display().to_string().escape_debug(),
            root.display().to_string().escape_debug()
        )
    };
    let existing = path
        .ancestors()
        .find(|part| part.exists())
        .ok_or_else(unnamed)?;
    let (Ok(real_root), Ok(real), Ok(rest)) = (
        std::fs::canonicalize(root),
        std::fs::canonicalize(existing),
        path.strip_prefix(existing),
    ) else {
        return Err(unnamed());
    };
    match real.join(rest).strip_prefix(&real_root).map(Path::to_str) {
        Ok(Some(inside)) if !inside.is_empty() => {
            Ok(inside.replace(std::path::MAIN_SEPARATOR, "/"))
        }
        _ => Err(unnamed()),
    }
}

/// Whether `root` is a work tree git works in, and so one git could publish
/// niobe's files from.
///
/// Not where git cannot be run there, nor where it answers every question
/// with an error — a `.git` that is not a repository, or one git refuses as
/// another user's (`safe.directory`) — since the operator's own `git add`
/// fails there too. Only inside a work tree git answers is an error from it
/// no answer about niobe's files ([`needs_rule`]).
fn in_work_tree(root: &Path) -> bool {
    matches!(
        git_status(root, &["rev-parse", "--is-inside-work-tree"]),
        Some((0, answer)) if answer.trim_end() == "true"
    )
}

/// The refusal for a place of niobe's, named `in_tree` as git names it, that
/// git, asked whether it is tracked or ignored, answered only with an error.
fn unanswered(in_tree: &str, code: i32) -> String {
    format!(
        "git could not say whether {} is tracked or ignored (it exited with {code}): niobe \
         will not keep its files where git may offer them for a commit. Make `.niobe` a \
         directory of its own and start again",
        in_tree.escape_debug()
    )
}

/// `path` as an ignore rule matches it alone: with every character a rule
/// reads as a pattern escaped, and a `#` or `!` it opens with, which would
/// make the rule a comment or take back what a rule above it ignores.
///
/// `None` where `path` holds a control character, which no rule names
/// literally: a newline ends the rule there and makes the rest rules of the
/// name's choosing — and the name is the repository's, which chooses where
/// a link it commits as `.niobe` leads.
fn ignore_rule(path: &str) -> Option<String> {
    if path.chars().any(char::is_control) {
        return None;
    }
    let mut rule = String::with_capacity(path.len().saturating_add(1));
    if path.starts_with(['#', '!']) {
        rule.push('\\');
    }
    for c in path.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ' ') {
            rule.push('\\');
        }
        rule.push(c);
    }
    Some(rule)
}

/// The refusal for a place of niobe's, named `in_tree` as git names it, that
/// no ignore rule can name ([`ignore_rule`]).
fn no_rule_for(in_tree: &str) -> String {
    format!(
        "{} is where `.niobe` leads, and its name holds a control character, which no git \
         ignore rule can name: niobe will not write one into .git/info/exclude, nor keep its \
         files where git would offer them for a commit. Make `.niobe` a directory of its own \
         and start again",
        in_tree.escape_debug()
    )
}

/// Runs `git` in `root` for what it answers by its exit status.
///
/// `None` where git cannot be run or `root` is not a work tree of one: there
/// is then nothing to publish the store through, and not knowing is not a
/// reason to refuse a session.
fn git_status(root: &Path, args: &[&str]) -> Option<(i32, String)> {
    if !root.join(".git").exists() {
        return None;
    }
    let output = reading(root).args(args).output().ok()?;
    Some((
        output.status.code()?,
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

/// Refuses a store that git tracks.
///
/// What a repository tracks arrived with the clone or will leave with the
/// next push. A store committed there holds sessions that are not the
/// operator's, which `niobe sessions`, the prompt history and the plan usage
/// windows would show as theirs, and every session recorded into it would be
/// a change to a tracked file whose content is every prompt and tool output.
fn store_is_not_tracked(root: &Path) -> Result<(), String> {
    // The store's place is the repository's to choose, and a name there may
    // hold a pattern character.
    if !in_work_tree(root) {
        return Ok(());
    }
    let mut args = vec!["--literal-pathspecs", "ls-files", "-z", "--"];
    let specs = store_pathspecs(root)?;
    args.extend(specs.iter().map(String::as_str));
    let listed = match git_status(root, &args) {
        Some((0, listed)) => listed,
        Some((code, _)) => return Err(unanswered(&specs.join(", "), code)),
        None => return Ok(()),
    };
    match listed.split('\0').find(|name| !name.is_empty()) {
        None => Ok(()),
        Some(tracked) => Err(format!(
            "{tracked} is tracked by git: sessions recorded into it would be published by the \
             next push, and the ones already in it did not come from you. Niobe will not use \
             it; remove it from the repository with `git rm --cached {tracked}`"
        )),
    }
}

/// Makes sure git does not offer the store for a commit, whatever the
/// repository's own ignore files say.
///
/// A `.niobe/.gitignore` that arrived with the clone may ignore nothing, and
/// niobe writes its own only where there is none. The rule goes into the
/// repository's `info/exclude` otherwise, which is the operator's alone and
/// is never committed or cloned. A repository where it still is not ignored
/// is refused: the store would be one `git add -A` from publication.
///
/// Each side file SQLite writes beside the store is asked about too: one
/// ignored for the store's own name may ignore nothing else, and the journal
/// holds the session's latest prompts and outputs until it is checkpointed.
fn keep_store_unpublished(root: &Path) -> Result<(), String> {
    if !in_work_tree(root) {
        return Ok(());
    }
    let store = store_in_tree(root)?;
    let specs = store_pathspecs(root)?;
    let ignored = |spec: &str| git_status(root, &["check-ignore", "-q", "--", &unmagic(spec)]);
    let mut needed = false;
    for spec in &specs {
        needed |= needs_rule(ignored(spec), spec)?;
    }
    if !needed {
        return Ok(());
    }
    let rule = ignore_rule(&store).ok_or_else(|| no_rule_for(&store))?;
    let written = exclude(
        root,
        &format!("# Written by niobe: the session store is not for commits.\n/{rule}\n/{rule}-*\n"),
    );
    if written.is_err()
        || !specs
            .iter()
            .all(|spec| matches!(ignored(spec), Some((0, _))))
    {
        return Err(not_ignored(&store));
    }
    Ok(())
}

/// Makes sure git offers nothing a session under `trim = true` writes into
/// the repository rooted at `root` for a commit: the whole outputs of shell
/// commands, which hold whatever a command printed. The copy of the
/// profile's settings the CLI is started with is not written here but in a
/// directory of the session's own outside the repository
/// ([`crate::settings::Copies`]), since the CLI loads it unasked and a path in
/// the clone is one a pull or a checkout can write over.
///
/// Called once the directory is made. Its ignore file is niobe's where niobe
/// wrote it, and then ignores everything beside it, which no ignore file
/// above it can take back. One that arrived with the clone may ignore
/// nothing, or all but one name, so the directory is to be ignored whole,
/// and goes into the repository's `info/exclude` where it is not, as the store does ([`keep_store_unpublished`]); where it still is
/// not ignored, or where the clone tracks a file in it, the session is
/// refused before anything is written there: a tracked output would take
/// what a command printed into the next `git commit -a`.
pub fn keep_trim_unpublished(root: &Path) -> Result<(), String> {
    if !in_work_tree(root) {
        return Ok(());
    }
    let dir = trim_dir(root);
    let in_tree = in_tree(root, &dir)?;
    trim_is_not_tracked(root, &in_tree)?;
    // Read as a config is: the file arrived with the clone, and a link in
    // its place to `/dev/zero` or a FIFO is never read past a mebibyte or
    // waited on.
    let ours = niobe_config::read::text(&dir.join(".gitignore"))
        .is_ok_and(|text| text == crate::trim::IGNORE);
    // The directory itself, and not a name in it: an ignore file in it can
    // take back any name its own rules or one above them ignore, and none can
    // take back what is beneath a directory ignored whole. Not through the
    // index, which answers that a directory holding a tracked file — the
    // clone's ignore file — is ignored by nothing.
    let asked = unmagic(&in_tree);
    let ignored =
        |root: &Path| git_status(root, &["check-ignore", "-q", "--no-index", "--", &asked]);
    if ours || !needs_rule(ignored(root), &in_tree)? {
        return Ok(());
    }
    let rule = ignore_rule(&in_tree).ok_or_else(|| no_rule_for(&in_tree))?;
    let written = exclude(
        root,
        &format!(
            "# Written by niobe: trimmed outputs and settings copies are not for commits.\n/{rule}/\n"
        ),
    );
    if written.is_err() || !matches!(ignored(root), Some((0, _))) {
        return Err(not_ignored_trim(&in_tree));
    }
    Ok(())
}

/// Whether `git check-ignore`'s `answer` about `in_tree` calls for a rule:
/// 1 says it is not ignored, 0 that it is, and no answer at all that git
/// could not be run there ([`git_status`]). Anything else is git failing to
/// answer — a path beyond a link, or one it reads as magic — and is refused,
/// never read as ignored.
fn needs_rule(answer: Option<(i32, String)>, in_tree: &str) -> Result<bool, String> {
    match answer {
        Some((1, _)) => Ok(true),
        Some((0, _)) | None => Ok(false),
        Some((code, _)) => Err(unanswered(in_tree, code)),
    }
}

/// `in_tree`, a path from the repository's root, as `git check-ignore` reads
/// it literally.
///
/// `check-ignore` takes its paths as pathspecs, and `--literal-pathspecs`
/// does not stop it reading a leading `:` as magic: a directory a clone
/// names `:(glob)d` makes it fail rather than answer, which would be read as
/// the store needing no rule. Opening with `./` leaves nothing to read as
/// magic and names the same path.
fn unmagic(in_tree: &str) -> String {
    format!("./{in_tree}")
}

/// Appends `rules` to the `info/exclude` of the repository rooted at `root`,
/// which is the operator's alone and never committed, on a line of its own.
///
/// Refused where that file, or the `info` directory it is in, is a link: a
/// `.git` that did not come from a clone can be anything, and a link there
/// would choose which file of the operator's own the rules are appended to —
/// a shell's startup file, say, which runs a line as a command, and a rule
/// holds the name of whatever directory a repository's `.niobe` leads to.
/// Git reads the file through a link all the same, so it would say the
/// store is ignored once the rules were written there.
fn exclude(root: &Path, rules: &str) -> std::io::Result<()> {
    let refused =
        |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, what.to_owned());
    let path = git_status(root, &["rev-parse", "--git-path", "info/exclude"])
        .filter(|(code, _)| *code == 0)
        .map(|(_, path)| root.join(path.trim_end()))
        .ok_or_else(|| refused("git names no info/exclude"))?;
    let is_link = |path: &Path| {
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
    };
    let dir = path
        .parent()
        .ok_or_else(|| refused("info/exclude is in no directory"))?;
    if is_link(dir) || is_link(&path) {
        return Err(refused("info/exclude is a link"));
    }
    std::fs::create_dir_all(dir)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    use std::io::Write as _;
    // A first line of its own: the file may not end in a newline.
    write!(file, "\n{rules}")
}

/// Refuses a trim directory, named `in_tree` as git names it, holding a file
/// git tracks other than its ignore file, which is checked for what it
/// ignores instead.
fn trim_is_not_tracked(root: &Path, in_tree: &str) -> Result<(), String> {
    let args = ["--literal-pathspecs", "ls-files", "-z", "--", in_tree];
    let listed = match git_status(root, &args) {
        Some((0, listed)) => listed,
        Some((code, _)) => return Err(unanswered(in_tree, code)),
        None => return Ok(()),
    };
    let ignore_file = format!("{in_tree}/.gitignore");
    match listed
        .split('\0')
        .find(|name| !name.is_empty() && *name != ignore_file)
    {
        None => Ok(()),
        Some(tracked) => Err(format!(
            "{tracked} is tracked by git: under `trim = true` niobe writes your profile's \
             settings and whole command outputs beside it, and the next commit would \
             publish them. Niobe will not use it; remove it from the repository with \
             `git rm --cached {tracked}`"
        )),
    }
}

/// The refusal for a trim directory that git does not ignore and niobe could
/// not make it ignore.
fn not_ignored_trim(in_tree: &str) -> String {
    format!(
        "{in_tree} is not ignored by git, and niobe could not add it to .git/info/exclude: \
         under `trim = true` your profile's settings and whole command outputs would be \
         written there, one `git add -A` from being published. Add `{in_tree}/` to an \
         ignore file of yours and start again"
    )
}

/// The refusal for a store that git does not ignore and niobe could not make
/// it ignore.
fn not_ignored(store: &str) -> String {
    format!(
        "{store} is not ignored by git, and niobe could not add it to .git/info/exclude: \
         a session recorded there would be one `git add -A` from being published. Add \
         `{store}*` to an ignore file of yours and start again"
    )
}

/// Whether `path`, if it is a link, leads to something that exists under
/// `real_root`, which is already canonical, and in none of `git_dirs`
/// ([`in_git_dir`]).
fn link_stays_inside(real_root: &Path, git_dirs: &[PathBuf], path: &Path) -> Result<(), String> {
    let is_link = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink());
    if !is_link {
        return Ok(());
    }
    match std::fs::canonicalize(path) {
        Ok(target) if !target.starts_with(real_root) => Err(format!(
            "{} links to {}, outside the repository; niobe keeps its session store only \
             inside it",
            path.display(),
            target.display()
        )),
        Ok(target) if in_git_dir(real_root, git_dirs, &target) => Err(into_git_dir(path, &target)),
        Ok(_) => Ok(()),
        Err(_) => Err(format!(
            "{} is a link to nothing; niobe does not create its session store through a \
             repository's links",
            path.display()
        )),
    }
}

/// The real paths of the git directories the `.git` of `root` names: where
/// git keeps the checkout's state — `.git` itself, or the directory its
/// `gitdir:` line names, which `git init --separate-git-dir` may put inside
/// the work tree under any name — and the common directory its `commondir`
/// names, in a linked worktree. Empty where there is no `.git`.
fn git_dirs(root: &Path) -> Vec<PathBuf> {
    let Some(own) = git_dir(&root.join(".git")).and_then(|dir| std::fs::canonicalize(dir).ok())
    else {
        return Vec::new();
    };
    let common = niobe_config::read::text(&own.join("commondir"))
        .ok()
        .and_then(|named| std::fs::canonicalize(own.join(js_trim(&named))).ok());
    std::iter::once(own).chain(common).collect()
}

/// Whether `target`, a real path, is in a git directory of the repository
/// whose real root is `real_root`, or is one: below a part of its path
/// under the root named `.git` — the repository's own, a nested
/// repository's — or below one of `git_dirs` ([`git_dirs`]) and not below
/// the root.
///
/// Git reads what is there as its own state, so a file at one of niobe's
/// fixed names is one to git too: `sessions.db` under `refs/heads` is a
/// branch that names no commit, and fails every `git branch` after it. The
/// name is matched with its case ignored, as a filesystem that ignores case
/// opens `.GIT` as `.git`. A git directory can hold the work tree itself —
/// `git -C proj.git worktree add main` puts one inside a bare clone — and
/// what is below the root is then the operator's tree, not git's state; the
/// rest of that directory, its refs and hooks among it, is still git's.
fn in_git_dir(real_root: &Path, git_dirs: &[PathBuf], target: &Path) -> bool {
    let Ok(rest) = target.strip_prefix(real_root) else {
        return git_dirs.iter().any(|dir| target.starts_with(dir));
    };
    let below_dot_git = rest
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"));
    below_dot_git
        || git_dirs
            .iter()
            .any(|dir| target.starts_with(dir) && !real_root.starts_with(dir))
}

/// The refusal for `path`, which leads to `target`, in a git directory.
fn into_git_dir(path: &Path, target: &Path) -> String {
    format!(
        "{} leads to {}, in the repository's git directory, where git would read niobe's \
         files as its own state — a branch, a hook; niobe writes nothing of its own there",
        path.display(),
        target.display()
    )
}

/// Refuses a file of the repository rooted at `root` that is a link to one
/// outside it, whether the file is the link or a directory above it is.
///
/// A cloned repository chooses its links, so one there would choose which of
/// the operator's own files is read — and quoted back, in the error that says
/// it is not a config. A path that is not there, a link that leads nowhere
/// and one to something that is not a regular file — which is never read —
/// are left to the read that follows to report.
pub fn inside(root: &Path, path: &Path) -> Result<(), String> {
    let Ok(target) = std::fs::canonicalize(path) else {
        return Ok(());
    };
    if !target.is_file() {
        return Ok(());
    }
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    match target.starts_with(&root) {
        true => Ok(()),
        false => Err(format!(
            "{} links to {}, outside the repository; niobe reads a repository's config \
             only from inside it",
            path.display(),
            target.display()
        )),
    }
}

/// Refuses to write the file `path` of the repository rooted at `root` where
/// the write would land outside it: the file is a link to one outside, or
/// the directory it would be created in is — or in its git directory
/// ([`in_git_dir`]), where a file of niobe's would be one of git's own.
///
/// [`inside`] is checked when a session starts; this is checked at each
/// write, because a link can be planted while the session runs — by a shell
/// command the operator allowed, or a checkout — and a rule written through
/// it would land in a file of the operator's own, where it holds in every
/// repository and no trust gates it. The deepest part of `path` that exists
/// is what is resolved, since a file not there yet is created in it.
pub fn writes_inside(root: &Path, path: &Path) -> Result<(), String> {
    let Some(existing) = path.ancestors().find(|part| part.exists()) else {
        return Ok(());
    };
    let target = std::fs::canonicalize(existing)
        .map_err(|e| format!("cannot resolve {}: {e}", existing.display()))?;
    let real_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if !target.starts_with(&real_root) {
        return Err(format!(
            "{} leads to {}, outside the repository; niobe writes a repository's config \
             only inside it",
            path.display(),
            target.display()
        ));
    }
    match in_git_dir(&real_root, &git_dirs(root), &target) {
        true => Err(into_git_dir(path, &target)),
        false => Ok(()),
    }
}

/// Opens the session store of `root` to read it, if one has been created:
/// one that cannot be written, as on a read-only mount, is read as it is. See
/// [`Store::open_to_read`].
pub fn read_existing_store(root: &Path) -> Result<Option<Store>, String> {
    let path = store_path(root);
    store_stays_inside(root)?;
    if !path.exists() {
        return Ok(None);
    }
    Store::open_to_read(&path)
        .map(Some)
        .map_err(|e| format!("cannot open the session store at {}: {e}", path.display()))
}

/// Where git keeps the state of the checkout whose `.git` is `dot_git`: that
/// directory itself in an ordinary clone, and the directory its `gitdir:` line
/// names where `.git` is a file instead — which is what a linked worktree
/// (`git worktree add`) and a submodule have.
fn git_dir(dot_git: &Path) -> Option<PathBuf> {
    if dot_git.is_dir() {
        return Some(dot_git.to_path_buf());
    }
    // Read as config files are — no waiting on a FIFO, a regular file only,
    // and only so much of it — since a tree that did not come from a clone
    // can hold a `.git` that is anything.
    let pointer = niobe_config::read::text(dot_git).ok()?;
    let target = Path::new(pointer.trim().strip_prefix("gitdir:")?.trim());
    if target.is_absolute() {
        return Some(target.to_path_buf());
    }
    // A submodule's pointer is relative to the file that holds it.
    Some(dot_git.parent()?.join(target))
}

/// Whether the CLI's walk for its git root stops at `dot_git`, the `.git`
/// of the root Niobe found: where there is none, no worktree; where it is a
/// directory or a regular file, reached through no link or a link whose
/// text is UTF-8, the walk stops there as Niobe's did. Anything else — a
/// FIFO, a socket, a device, a link to one, a link whose text is not UTF-8
/// — the CLI's walk passes over and takes a directory above for its root,
/// reading that one's local settings, which Niobe never found: where it
/// looks is unknown, and that is said rather than taken for a clone.
fn walk_stops_at(dot_git: &Path) -> Result<bool, String> {
    let Ok(own) = std::fs::symlink_metadata(dot_git) else {
        return Ok(false);
    };
    let unknown = || {
        Err(format!(
            "{} is neither a directory nor a regular file the claude CLI stops at, so which \
             directory it takes for the repository is not known",
            dot_git.display()
        ))
    };
    if own.file_type().is_symlink() {
        let readable = std::fs::read_link(dot_git).is_ok_and(|text| text.to_str().is_some());
        if !readable {
            return unknown();
        }
    }
    match std::fs::metadata(dot_git) {
        Ok(found) if found.is_dir() || found.is_file() => Ok(true),
        Ok(_) | Err(_) => unknown(),
    }
}

/// The main checkouts of the linked worktree rooted at `root`, where `root`
/// is one and a main checkout is elsewhere: where the `claude` CLI, 2.1.333,
/// started in a worktree looks for its local settings, as it finds it, and
/// where Niobe found it before, which is asked about too, so that each
/// reading's file is asked about. `Err`, with why, where `root`'s `.git` is a
/// file the CLI's way cannot be followed through, so where it looks is not
/// known.
///
/// The CLI's way ([`by_the_clis_rule`]) is followed from `root`'s real path,
/// which is the CLI's working directory: the `gitdir:` line of the `.git`
/// file and the `commondir` file in the directory that names, each trimmed as
/// JavaScript's `trim` trims, and each a relative path joined onto the path
/// before by the letter, `..` taking off the part written before it whatever
/// that part is on disk, as Node's `path.resolve` does; an absolute one stands
/// as written. Niobe's own way ([`physically`]) follows the links on the way
/// instead, `..` taking off the part a link really leads to.
///
/// The CLI keeps to the worktree where the main checkout, its `.git` or its
/// `.claude` is another user's, and where it refuses a path it takes for a
/// network share, a special file or a link it does not follow. None of that
/// is weighed here: a main checkout found where the CLI would keep to the
/// worktree only has its settings asked about. Nor is its keeping to the
/// worktree where the main checkout is the home directory, which the caller
/// weighs.
///
/// Empty in an ordinary clone, whose `.git` is a directory, in a directory
/// in no repository, and in a submodule, whose git directory holds no
/// `commondir`.
pub fn main_checkouts(root: &Path) -> Result<Vec<PathBuf>, String> {
    let dot_git = root.join(".git");
    if !walk_stops_at(&dot_git)? {
        return Ok(Vec::new());
    }
    if !dot_git.is_file() {
        return Ok(Vec::new());
    }
    let named = gitdir_line(&dot_git)?;
    let here = std::fs::canonicalize(root)
        .map_err(|e| format!("{} cannot be resolved: {e}", root.display()))?;
    let theirs = by_the_clis_rule(&here, &dot_git, &named)?;
    let ours = physically(&dot_git, &named);
    let mut found: Vec<PathBuf> = Vec::new();
    for main in theirs.into_iter().chain(ours) {
        let real = std::fs::canonicalize(&main).ok();
        let known = |seen: &PathBuf| {
            *seen == main || (real.is_some() && std::fs::canonicalize(seen).ok() == real)
        };
        if main != here && real.as_ref() != Some(&here) && !found.iter().any(known) {
            found.push(main);
        }
    }
    Ok(found)
}

/// What the `gitdir:` line of the `.git` file at `dot_git` names, trimmed as
/// the CLI trims it ([`js_trim`]), the file read as config files are — no
/// waiting on a FIFO, a regular file only, and only so much of it — since a
/// tree that did not come from a clone can hold a `.git` that is anything.
/// `Err` where it cannot be read as text or holds no such line: the CLI
/// keeps to the worktree there, but a `.git` file that is no pointer is no
/// state git leaves, and is taken for not known.
fn gitdir_line(dot_git: &Path) -> Result<String, String> {
    let bytes = niobe_config::read::bytes(dot_git)
        .map_err(|e| format!("{} cannot be read: {e}", dot_git.display()))?;
    let text =
        String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text", dot_git.display()))?;
    let named = js_trim(&text)
        .strip_prefix("gitdir:")
        .map(js_trim)
        .filter(|named| !named.is_empty())
        .ok_or_else(|| {
            format!(
                "{} holds no gitdir: line naming a directory",
                dot_git.display()
            )
        })?;
    Ok(named.to_owned())
}

/// The main checkout the CLI started in the worktree whose real path is
/// `here`, whose `.git` file `dot_git` names `named`, takes for the
/// repository's root, as the 2.1.333 binary finds it: the directory `named`
/// names, `u`, and the common directory its `commondir` names from there,
/// `h`; then, where `u` sits in `h`'s `worktrees` and `u`'s own `gitdir`
/// file leads back to this `.git` by its real path, the directory above `h`
/// where `h` is named `.git`, and `h` itself otherwise. `None` where the CLI
/// keeps to the worktree: no `commondir` there, as in a submodule, one that
/// is a link or no regular file, or either check failing. `Err` where the
/// directory `named` names is not there, or a file on the way cannot be read
/// as text, which the CLI reads with what is not text made over into
/// replacement characters, a reading not mirrored here.
///
/// The CLI hands the path back in Unicode's composed form, which names the
/// same directory whatever the form on macOS; elsewhere a path that form
/// could change is not known to be the one the CLI reads.
fn by_the_clis_rule(here: &Path, dot_git: &Path, named: &str) -> Result<Option<PathBuf>, String> {
    let gitdir = resolved(here, named);
    if !gitdir.is_dir() {
        return Err(format!(
            "{} names {}, which is not a directory",
            dot_git.display(),
            gitdir.display()
        ));
    }
    let Some(common) = text_unfollowed(&gitdir.join("commondir"))? else {
        return Ok(None);
    };
    let common = resolved(&gitdir, &common);
    if gitdir.parent().unwrap_or(&gitdir) != common.join("worktrees") {
        return Ok(None);
    }
    let Some(back) = text_unfollowed(&gitdir.join("gitdir"))? else {
        return Ok(None);
    };
    if std::fs::canonicalize(resolved(&gitdir, &back)).ok() != Some(here.join(".git")) {
        return Ok(None);
    }
    let main = match common.file_name().is_some_and(|name| name == ".git") {
        true => common.parent().unwrap_or(&common).to_path_buf(),
        false => common,
    };
    if !cfg!(target_os = "macos") && !composed(&main) {
        return Err(format!(
            "{} leads to {}, which the claude CLI reads in Unicode's composed form, and Niobe \
             cannot tell which directory that is",
            dot_git.display(),
            main.display()
        ));
    }
    Ok(Some(main))
}

/// The main checkout as Niobe found it before it mirrored the CLI's way: the
/// directory `named` names — from beside `dot_git` where it is relative —
/// and the `commondir` there followed on disk, each link resolved before the
/// `..` after it, and the directory above where that leads. `None` where
/// either is not there or cannot be read.
fn physically(dot_git: &Path, named: &str) -> Option<PathBuf> {
    let target = Path::new(named);
    let dir = match target.is_absolute() {
        true => target.to_path_buf(),
        false => dot_git.parent()?.join(target),
    };
    let common = niobe_config::read::text(&dir.join("commondir")).ok()?;
    let common = std::fs::canonicalize(dir.join(js_trim(&common))).ok()?;
    Some(common.parent()?.to_path_buf())
}

/// The text of the file at `path`, trimmed as the CLI trims it, where it is
/// a regular file and no link: `None` where nothing is there, or something
/// the CLI does not read and keeps to the worktree for; `Err` where what is
/// there cannot be read as text.
fn text_unfollowed(path: &Path) -> Result<Option<String>, String> {
    let kind = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata.file_type(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{} cannot be looked at: {e}", path.display())),
    };
    if !kind.is_file() {
        return Ok(None);
    }
    let bytes = niobe_config::read::bytes(path)
        .map_err(|e| format!("{} cannot be read: {e}", path.display()))?;
    let text =
        String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text", path.display()))?;
    Ok(Some(js_trim(&text).to_owned()))
}

/// `text` without what JavaScript's `String.prototype.trim` takes off either
/// end: Unicode's white space but U+0085, which JavaScript does not count,
/// and the byte order mark, U+FEFF, which it does.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// `written` resolved against the absolute path `base` as Node's POSIX
/// `path.resolve` resolves it, by the letter and never on disk: an absolute
/// `written` from the root, a relative one after `base`, split at each `/`,
/// an empty part and `.` left out, and `..` taking off the part before it,
/// never past the root.
fn resolved(base: &Path, written: &str) -> PathBuf {
    use std::path::Component;
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    if !written.starts_with('/') {
        for part in base.components() {
            match part {
                Component::Normal(part) => parts.push(part),
                Component::ParentDir => {
                    parts.pop();
                }
                Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
            }
        }
    }
    for part in written.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(std::ffi::OsStr::new(part)),
        }
    }
    let mut path = PathBuf::from("/");
    path.extend(parts);
    path
}

/// Whether Unicode's composed form (NFC) leaves `path` as it is, as far as
/// can be told without its tables: every character one that form neither
/// makes over nor composes with the character before — those before U+0300,
/// Cyrillic's letters, the CJK ideographs, kana and Hangul's syllables, none
/// of them a combining mark. A path holding any other is taken to be one it
/// may change.
fn composed(path: &Path) -> bool {
    path.to_str().is_some_and(|text| {
        text.chars().all(|c| {
            matches!(c,
                '\0'..='\u{2ff}'
                | '\u{400}'..='\u{482}'
                | '\u{48a}'..='\u{4ff}'
                | '\u{3041}'..='\u{3096}'
                | '\u{30a1}'..='\u{30fa}'
                | '\u{4e00}'..='\u{9fff}'
                | '\u{ac00}'..='\u{d7a3}')
        })
    })
}

/// The checked-out branch, read from the `HEAD` of the nearest repository.
///
/// Parsed rather than shelled out to: `git` may not be installed, and a
/// subprocess for one line of a file is a subprocess the operator pays for.
fn git_branch(from: &Path) -> Option<String> {
    from.ancestors().find_map(|dir| {
        let head = git_dir(&dir.join(".git"))?.join("HEAD");
        let contents = niobe_config::read::text(&head).ok()?;
        let head = contents.trim();
        Some(match head.strip_prefix("ref: refs/heads/") {
            Some(branch) => branch.to_owned(),
            // A detached HEAD is the commit itself, shortened the way git
            // shortens it.
            None => head.chars().take(7).collect(),
        })
    })
}

/// The least time between two reads of the repository while nothing changes.
///
/// A read is several `git` invocations and costs tens of milliseconds on a
/// small tree; the pane it fills is glanceable rather than live, so reading
/// more often than this buys nothing the operator would notice.
const REFRESH: Duration = Duration::from_secs(2);

/// How much of one core a repository this size may cost to keep on screen:
/// the wait after a read is at least the read's own cost ([`cost_of`]) times
/// this, so a tree where a read takes a second of a processor is read every
/// twenty seconds rather than every two. A pane is not worth a core, and the
/// operator's own build is.
const IDLE_SHARE: u32 = 20;

/// The same where something said a file may have changed, which is worth more:
/// a read asked for starts at once where the last one was this many times its
/// own cost ago, and waits that out otherwise, so that agents running one
/// command after another have a large repository read on a quarter of a core
/// at most, and a small one within a fraction of a second.
const ASKED_SHARE: u32 = 3;

/// Reads the repository a session is running in, on a thread of its own.
///
/// Handed to the shell as its [`Watch`]: the event loop asks once a tick and
/// is never made to wait, because a read is several subprocesses and a frame
/// is sixteen milliseconds.
#[derive(Debug)]
pub struct Watcher {
    /// Reads that have finished. The thread sends only what differs from what
    /// it last sent, so a repository nobody is changing costs the loop nothing.
    reads: Receiver<Repo>,
    /// Asks for a read now. Dropping it is also how the thread is told the
    /// session is over: its wait ends disconnected and it returns.
    nudge: Sender<()>,
    /// The repository's root, which a commit is read in.
    root: PathBuf,
    /// Where a commit read for its dialog is sent, and where the loop takes
    /// it from.
    shown: Sender<ShownCommit>,
    read_shown: Receiver<ShownCommit>,
    /// Where a working-tree file's change read for its dialog is sent, and
    /// where the loop takes it from.
    compared: Sender<ShownChange>,
    read_compared: Receiver<ShownChange>,
    /// Ends the `gh` asked for the pull requests, if one is running, as the
    /// session ends: the reading thread holds the rest of it, and is cut off
    /// with the process wherever it stands.
    _pulls: Option<crate::pulls::Asking>,
}

impl Watch for Watcher {
    fn look(&mut self) -> Option<Repo> {
        // The newest, not the oldest: a tick that was slow may have several
        // reads behind it, and the older ones describe a repository that has
        // already moved on.
        self.reads.try_iter().last()
    }

    fn changed(&mut self) {
        // A full channel or a thread that has gone is nothing to report: the
        // read this would have asked for happens on the next cadence anyway,
        // and a pane one cadence behind is not worth a line in the transcript.
        let _ = self.nudge.send(());
    }

    fn show(&mut self, id: &str) {
        // A thread of its own rather than the reading thread's: a commit is
        // opened to be read now, not after the working tree's next count.
        let (root, id, shown) = (self.root.clone(), id.to_owned(), self.shown.clone());
        std::thread::spawn(move || {
            let read = show_commit(&root, &id);
            // A shell that has closed has no dialog to put it in.
            let _ = shown.send(ShownCommit { id, read });
        });
    }

    fn shown(&mut self) -> Option<ShownCommit> {
        self.read_shown.try_recv().ok()
    }

    fn compare(&mut self, file: &WorkingFile) {
        // A thread of its own, as a commit is read, for the same reason.
        let (root, file, compared) = (self.root.clone(), file.clone(), self.compared.clone());
        std::thread::spawn(move || {
            let read = show_change(&root, &file);
            // A shell that has closed has no dialog to put it in.
            let _ = compared.send(ShownChange {
                path: file.path,
                read,
            });
        });
    }

    fn compared(&mut self) -> Option<ShownChange> {
        self.read_compared.try_recv().ok()
    }
}

/// Starts reading the repository `cwd` is in, until the returned [`Watcher`]
/// is dropped.
///
/// The name comes from `cwd` — the directory the operator opened the session
/// in — and everything else from the repository that encloses it, so a session
/// started in a subdirectory reports the whole tree it is part of.
///
/// The commits each read lists are those made since `began`: when the
/// session the shell shows began, which for one resumed is long before the
/// shell opened on it. Where `pull_requests` — the user's config turning
/// them on — each read carries the branch's pull requests as `gh` last
/// answered for them ([`crate::pulls`]), each `gh` told to `reaper` while it
/// runs and killed if it still is when the [`Watcher`] is dropped.
pub fn watch(
    root: &Path,
    began: SystemTime,
    pull_requests: bool,
    reaper: Option<&crate::reaper::Reaper>,
) -> Watcher {
    let (reads, from_reads) = channel();
    let (nudge, nudged) = channel();
    let root = root.to_path_buf();
    let name = describe(&root).name;

    let reading = root.clone();
    let (pulls, asking) = match pull_requests {
        true => {
            let (pulls, asking) = crate::pulls::Pulls::start(&root, reaper);
            (Some(pulls), Some(asking))
        }
        false => (None, None),
    };
    std::thread::spawn(move || keep_reading(&reading, (&name, began), (&reads, &nudged), pulls));
    let (shown, read_shown) = channel();
    let (compared, read_compared) = channel();

    Watcher {
        reads: from_reads,
        nudge,
        root,
        shown,
        read_shown,
        compared,
        read_compared,
        _pulls: asking,
    }
}

/// What a read that took `wall` cost the machine: the CPU time the process and
/// its children used while it ran, where that could be read.
///
/// Never more than `wall`: the rest of the process worked meanwhile, and a
/// command of the operator's that ended then is counted whole. And not `wall`
/// itself, which on a busy machine is mostly the wait for a processor: taken
/// for the cost, it had a repository of a few files, whose read uses 50 ms of
/// one, looked at every nine seconds while builds ran, and a new file missing
/// from the Editor as long.
fn cost_of(wall: Duration, cpu: Option<Duration>) -> Duration {
    cpu.map_or(wall, |cpu| cpu.min(wall))
}

/// How long to wait after a read that cost `cost` before the next one, where
/// nothing asks for one sooner.
fn idle_after(cost: Duration) -> Duration {
    REFRESH.max(cost.saturating_mul(IDLE_SHARE))
}

/// Waits after a read that cost `cost` until the next one is due, and says
/// whether there is to be one: not once the shell has let go of the other end
/// of `nudged`.
fn wait_for_next(nudged: &Receiver<()>, cost: Duration) -> bool {
    let read = Instant::now();
    match nudged.recv_timeout(idle_after(cost)) {
        Ok(()) => {
            let due = cost.saturating_mul(ASKED_SHARE);
            std::thread::sleep(due.saturating_sub(read.elapsed()));
            // A turn changes many files and every one of them asks; they are
            // drained into the single read that follows.
            while nudged.try_recv().is_ok() {}
            true
        }
        Err(RecvTimeoutError::Timeout) => true,
        Err(RecvTimeoutError::Disconnected) => false,
    }
}

/// Reads the repository until the shell stops asking.
///
/// A read that failed sends nothing, which is what leaves the last read that
/// worked on screen: an emptied pane and a repository with nothing in it would
/// look the same, and only one of them would be true.
fn keep_reading(
    root: &Path,
    (name, opened): (&str, SystemTime),
    (reads, nudged): (&Sender<Repo>, &Receiver<()>),
    mut pulls: Option<crate::pulls::Pulls>,
) {
    let mut last: Option<Repo> = None;
    let mut counts = Counts::default();

    loop {
        let (began, used) = (Instant::now(), crate::measure::cpu_used());
        let sent = match read(root, (name, opened), &mut counts).map(|repo| {
            let mut repo = indexed(repo, last.as_ref());
            if let Some(pulls) = pulls.as_mut() {
                repo.pulls = pulls.beside(&repo);
            }
            repo
        }) {
            Ok(repo) if last.as_ref() != Some(&repo) => {
                let sent = reads.send(repo.clone());
                last = Some(repo);
                sent
            }
            Ok(_) | Err(_) => Ok(()),
        };
        if sent.is_err() {
            return;
        }
        let cpu = crate::measure::cpu_used()
            .zip(used)
            .map(|(now, then)| now.saturating_sub(then));
        if !wait_for_next(nudged, cost_of(began.elapsed(), cpu)) {
            return;
        }
    }
}

/// `repo` with the shell's index of its files, built here rather than on
/// the shell's loop — for fifty thousand files the tree alone takes 12 ms —
/// and taken from `last`, the read before, where its files are the same.
fn indexed(mut repo: Repo, last: Option<&Repo>) -> Repo {
    match last {
        Some(last) if last.files == repo.files && last.listing.is_some() => {
            repo.listing = last.listing.clone();
            repo.worked = match last.working == repo.working {
                true => last.worked.clone(),
                false => Some(std::sync::Arc::new(niobe_tui::app::Worked::of(
                    &repo.working,
                ))),
            };
            repo
        }
        Some(_) | None => repo.indexed(),
    }
}

/// The files the working tree of the repository at `root` holds changed or
/// untracked, as git names them from the root, read once; `None` where git
/// cannot read it.
///
/// A file git sees as renamed is named by both its paths, each a file of its
/// own: what was at the old one and what is at the new one are both
/// uncommitted, and `old => new`, as the Changes pane shows it, is the name of
/// neither.
pub fn uncommitted(root: &Path) -> Option<Vec<String>> {
    let status = branch_status(&git(root, STATUS).ok()?);
    let against = match status.head {
        Some(_) => "HEAD".to_owned(),
        None => empty_tree(root).ok()?,
    };
    let mut paths: Vec<String> = changes(&numstat(root, &against).ok()?)
        .into_iter()
        .flat_map(|change| match change.path {
            Changed::Path(path) => vec![path],
            Changed::Renamed { from, to } => vec![from, to],
        })
        .collect();
    paths.extend(
        tagged(&git(root, LISTED).ok()?)
            .into_iter()
            .filter(|(untracked, _)| *untracked)
            .map(|(_, path)| path),
    );
    Some(paths)
}

/// `git status`, for the branch header alone. The per-file lines are
/// discarded — what the tree did to each file is counted from
/// `git diff --numstat`, which the header does not carry — so git is told not
/// to go looking for untracked ones, which is the part of the scan that grows
/// with the tree. Nor into a submodule's working tree: that is a repository
/// with a config of its own, which the `git` run inside it to look would read
/// and run the filters of.
const STATUS: &[&str] = &[
    "status",
    "--porcelain=v2",
    "--branch",
    "--untracked-files=no",
    "--ignore-submodules=dirty",
];

/// `git ls-files`, every file the tree holds, tracked or not and not ignored.
/// `-t` tags each with what git holds of it, which is what says a file is new.
const LISTED: &[&str] = &[
    "ls-files",
    "-z",
    "-t",
    "--cached",
    "--others",
    "--exclude-standard",
];

/// Everything the shell shows about the repository at `root`, in one pass,
/// with the commits made since `opened`.
///
/// `counts` is what the last read counted in the files git does not track,
/// and leaves holding what this one did.
fn read(
    root: &Path,
    (name, opened): (&str, SystemTime),
    counts: &mut Counts,
) -> Result<Repo, String> {
    let began = SystemTime::now();
    let status = branch_status(&git(root, STATUS)?);

    let mut working = match &status.head {
        Some(_) => working_tree(&numstat(root, "HEAD")?),
        // A repository with no commits has nothing to have changed against
        // but the empty tree, and a file staged in it is as uncommitted as one
        // never added: every line it holds is new. The files never added are
        // counted with the rest below.
        None => {
            let empty = empty_tree(root)?;
            working_tree(&numstat(root, &empty)?)
                .into_iter()
                .map(|file| WorkingFile { new: true, ..file })
                .collect()
        }
    };

    // Listed from the root, which is where the agent runs and the operator's
    // commands do, so each path is the one both would name the file by: this
    // is the one scan of the tree for untracked files, and it serves both.
    let tree = tagged(&git(root, LISTED)?);
    let untracked: Vec<&str> = tree
        .iter()
        .filter(|(untracked, _)| *untracked)
        .map(|(_, path)| path.as_str())
        .collect();
    let diffed = diff_attributes(root, &untracked)?;
    let last = std::mem::take(counts);
    working.extend(untracked.iter().map(|path| {
        // A path check-attr did not answer for is one git would decide by its
        // bytes, which is what it does for any file with no `diff` attribute.
        let diffed = diffed.get(*path).copied().unwrap_or(Diffed::ByContent);
        new_file(root, path, diffed, &last, counts, began)
    }));
    working.sort_by(|one, other| one.path.cmp(&other.path));
    let files = files(tree.into_iter().map(|(_, path)| path));
    let (commits, merged_into) = match &status.head {
        Some(_) => {
            let branch = status.branch.as_deref().filter(|_| status.named);
            standing(root, opened, commits_since(root, opened)?, branch)?
        }
        None => (Vec::new(), None),
    };
    Ok(Repo {
        listing: None,
        worked: None,
        name: name.to_owned(),
        branch: status.branch,
        read: true,
        ahead: status.ahead,
        behind: status.behind,
        working,
        head: status.head,
        files,
        commits,
        merged_into,
        // Asked of `gh` on a thread of its own, and laid over each read by
        // the thread that makes them (`Pulls::beside`).
        pulls: niobe_tui::app::PullRequests::Unasked,
    })
}

/// The most commits a read lists: a session that made more has its newest
/// listed, and the pane is not the place to read a history that long.
const COMMITS_LISTED: usize = 200;

/// The commits on `HEAD` its committer made at `opened` or after, the newest
/// first: what was committed while the session ran, whoever ran the
/// commit. A commit rebased or amended in that time is listed by the hash it
/// has now, which is the one the branch holds.
///
/// Read by committer date rather than as what `HEAD` gained since `opened`:
/// a branch checked out in the meantime would otherwise list every commit it
/// holds that the old one did not.
fn commits_since(root: &Path, opened: SystemTime) -> Result<Vec<Commit>, String> {
    let printed = git(
        root,
        &[
            // A signature is checked by the program the config names, and a
            // read runs nothing the repository configures.
            "-c",
            "log.showSignature=false",
            "log",
            "-z",
            "--no-show-signature",
            "--no-mailmap",
            "--format=%H%x1f%h%x1f%ct%x1f%s",
            &since_arg(opened),
            &format!("--max-count={COMMITS_LISTED}"),
            "HEAD",
            "--",
        ],
    )?;
    Ok(listed_commits(&printed))
}

/// `commits`, made since `opened`, each with where it stands — on no remote,
/// pushed, or on the branch the remote names its default — and that branch,
/// where a commit on it is merged rather than pushed: not where it is the
/// checked-out `branch`'s own upstream, which is what a commit on `main` is
/// pushed to.
///
/// Read from the remote-tracking refs, which a fetch or a push moves, so it
/// is as of the last of those; nothing here asks the remote.
fn standing(
    root: &Path,
    opened: SystemTime,
    mut commits: Vec<Commit>,
    branch: Option<&str>,
) -> Result<(Vec<Commit>, Option<String>), String> {
    if commits.is_empty() {
        return Ok((commits, None));
    }
    let query = tracking_query(branch);
    let query: Vec<&str> = query.iter().map(String::as_str).collect();
    let tracking = tracking(&refs_git(root, &query)?, branch);
    let merged_into = tracking
        .default
        .filter(|default| tracking.upstream.as_ref() != Some(default));
    let local = not_on(root, opened, "--remotes")?;
    let unmerged = match &merged_into {
        Some(default) => Some(not_on(root, opened, default)?),
        None => None,
    };
    for commit in &mut commits {
        commit.standing = match (&unmerged, local.contains(&commit.id)) {
            (_, true) => Standing::Local,
            (Some(unmerged), false) if !unmerged.contains(&commit.id) => Standing::Merged,
            (Some(_) | None, false) => Standing::Pushed,
        };
    }
    let said = merged_into.map(|default| {
        default
            .strip_prefix("refs/remotes/")
            .unwrap_or(&default)
            .to_owned()
    });
    Ok((commits, said))
}

/// The commits made since `opened` that `HEAD` holds and `refs` — a
/// remote-tracking ref, or `--remotes` for every one — does not, by whole
/// name. No more than a read lists, which are the newest, as the list is.
fn not_on(
    root: &Path,
    opened: SystemTime,
    refs: &str,
) -> Result<std::collections::HashSet<String>, String> {
    let printed = refs_git(
        root,
        &[
            "rev-list",
            &since_arg(opened),
            &format!("--max-count={COMMITS_LISTED}"),
            "HEAD",
            "--not",
            refs,
            "--",
        ],
    )?;
    Ok(printed.lines().map(str::to_owned).collect())
}

/// `git for-each-ref` asked for the checked-out `branch`'s upstream and the
/// remote it is on, and for the branch every remote names its default: one
/// line a ref, its name, upstream, upstream's remote and the ref it points
/// at, a NUL between each, none of which a ref's name can hold.
fn tracking_query(branch: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "for-each-ref".to_owned(),
        "--format=%(refname)%00%(upstream)%00%(upstream:remotename)%00%(symref)".to_owned(),
        "refs/remotes/*/HEAD".to_owned(),
    ];
    args.extend(branch.map(|branch| format!("refs/heads/{branch}")));
    args
}

/// Where the checked-out branch's commits are pushed to and merged into,
/// each a remote-tracking ref by its whole name.
#[derive(Debug, Default, PartialEq, Eq)]
struct Tracking {
    /// The branch's upstream; `None` where it has none.
    upstream: Option<String>,
    /// The branch the upstream's remote names its default — or, where the
    /// branch has no upstream, `origin`, the name a clone gives the remote
    /// it came from; `None` where that remote names none.
    default: Option<String>,
}

/// Reads what [`tracking_query`] printed for `branch`.
fn tracking(printed: &str, branch: Option<&str>) -> Tracking {
    let own = branch.map(|branch| format!("refs/heads/{branch}"));
    let mut upstream = None;
    let mut remote = None;
    let mut defaults = Vec::new();
    for line in printed.lines() {
        let mut fields = line.split('\0');
        let (Some(name), Some(up), Some(up_remote), Some(points_at)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if own.as_deref() == Some(name) {
            upstream = Some(up.to_owned()).filter(|up| !up.is_empty());
            remote = Some(up_remote.to_owned()).filter(|remote| !remote.is_empty());
        } else if !points_at.is_empty() {
            defaults.push((name.to_owned(), points_at.to_owned()));
        }
    }
    let head = format!(
        "refs/remotes/{}/HEAD",
        remote.as_deref().unwrap_or("origin")
    );
    let default = defaults
        .into_iter()
        .find(|(name, _)| *name == head)
        .map(|(_, points_at)| points_at);
    Tracking { upstream, default }
}

/// The repository on GitHub the checked-out `branch` is pushed to, as
/// `github.com/<owner>/<name>`, and the branch its upstream is there, for
/// `gh` to be asked about its pull requests; `None` where the branch has no
/// upstream or its remote is not on `github.com`.
///
/// Read from the branch's upstream and the remote's address with
/// `insteadOf` applied, as git pushes to it. Only `github.com`, and only an
/// owner and name made of what GitHub allows in them: the address comes from
/// the clone's config, and nothing it says may send `gh` to another host or
/// hand it an argument.
pub(crate) fn upstream_on_github(
    root: &Path,
    branch: &str,
) -> Result<Option<(String, String)>, String> {
    let printed = refs_git(
        root,
        &[
            "for-each-ref",
            "--format=%(upstream)%00%(upstream:remotename)",
            &format!("refs/heads/{branch}"),
        ],
    )?;
    let Some((upstream, remote)) = printed
        .lines()
        .next()
        .and_then(|line| line.split_once('\0'))
    else {
        return Ok(None);
    };
    let Some(head) = upstream.strip_prefix(&format!("refs/remotes/{remote}/")) else {
        return Ok(None);
    };
    if remote.is_empty() || remote.starts_with('-') || head.is_empty() {
        return Ok(None);
    }
    let address = refs_git(root, &["remote", "get-url", remote])?;
    Ok(github_repository(address.trim()).map(|repository| (repository, head.to_owned())))
}

/// `github.com/<owner>/<name>` for a remote at `address` on GitHub — any of
/// `git@github.com:o/n.git`, `ssh://git@github.com/o/n`,
/// `https://github.com/o/n.git` — and `None` for any other host, or for an
/// owner or name holding what GitHub does not allow in one.
fn github_repository(address: &str) -> Option<String> {
    let (host, path) = match address.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?,
        None => address.split_once(':')?,
    };
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    let allowed = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['-', '.'])
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (allowed(owner) && allowed(name)).then(|| format!("github.com/{owner}/{name}"))
}

/// `--since=@<seconds>`: no earlier than `opened`.
fn since_arg(opened: SystemTime) -> String {
    let since = opened
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    format!("--since=@{since}")
}

/// Runs one `git` command in `root` that reads refs and the commit graph
/// alone, and hands back what it printed. No file's content is read, so no
/// filter runs and none needs turning off, which [`git`] spends a `git` of
/// its own on.
fn refs_git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = reading(root)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    printed(args, &output)
}

/// The commits `git log -z --format=%H%x1f%h%x1f%ct%x1f%s` printed, in its
/// order. The subject is the last field, so a separator in it stays in it.
fn listed_commits(printed: &str) -> Vec<Commit> {
    printed
        .split('\0')
        .filter_map(|record| {
            let mut fields = record.splitn(4, '\u{1f}');
            let (id, hash, at, subject) = (
                fields.next()?,
                fields.next()?,
                fields.next()?,
                fields.next()?,
            );
            Some(Commit {
                id: id.to_owned(),
                hash: hash.to_owned(),
                subject: subject.to_owned(),
                at: at.parse().ok(),
                standing: Standing::Local,
            })
        })
        .collect()
}

/// The most of each half of a commit read for its dialog — who made it with
/// its message, and its list of files — that is kept. Either can be any
/// length, and a commit is read whole into memory to be paged.
const SHOWN_BYTES: usize = 4 * 1024 * 1024;

/// The most of what a git that failed said about it that is kept.
const SHOWN_ERROR_BYTES: u64 = 64 * 1024;

/// Who made a commit and when, and its message, as `git show` is asked for
/// them: its parents' short names, the author's name, address and date, the
/// committer's, and the message, a NUL after each. The message is last, so a
/// NUL in it stays in it. `%an` and `%ae` rather than `%aN` and `%aE`, so no
/// mailmap the repository holds renames anyone.
const ABOUT: &str = "--format=%p%x00%an%x00%ae%x00%ad%x00%cn%x00%ce%x00%cd%x00%B";

/// The commit named `id` in the repository at `root`, read whole for its
/// dialog: who wrote it and when, who committed it and when, and its whole
/// message; then the files it changed, each with the lines it added and
/// removed. A merge is counted against its first parent, the branch it was
/// merged into. Past [`SHOWN_BYTES`] of either half the rest is left out,
/// and the read says so.
///
/// `id` is refused unless it is a commit's whole name, so that nothing the
/// shell hands over reaches git as an option or a revision range. Run as the
/// working tree's reads are, so nothing the repository configures runs: no
/// signature check, no converter and no external diff.
pub(crate) fn show_commit(root: &Path, id: &str) -> Result<CommitRead, String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("{id:?} is not the name of a commit"));
    }
    let shown = |format: &str, rest: &[&str]| {
        let mut args = vec![
            "-c",
            "log.showSignature=false",
            "show",
            "--no-color",
            "--no-show-signature",
            "--no-mailmap",
            "--no-textconv",
            "--no-ext-diff",
            format,
        ];
        args.extend_from_slice(rest);
        args.extend([id, "--"]);
        bounded_git(root, &args)
    };
    let (printed, about_cut) = shown(
        ABOUT,
        &["--date=format-local:%a %Y-%m-%d %H:%M", "--no-patch"],
    )?;
    let (numstat, files_cut) = shown("--format=", &["--numstat", "-z", "-m", "--first-parent"])?;
    Ok(CommitRead {
        files: working_tree(whole_records(&numstat, files_cut)),
        message_cut: about_cut.then_some(SHOWN_BYTES),
        files_cut: files_cut.then_some(SHOWN_BYTES),
        ..about(&printed)
    })
}

/// Who made a commit and when, and its message, from what `git show` printed
/// as [`ABOUT`] asks. A field a read cut off before is empty. Only a merge's
/// parents are kept, since a commit with one names no other it joined.
fn about(printed: &str) -> CommitRead {
    let mut fields = printed.splitn(8, '\0');
    let mut next = || fields.next().unwrap_or_default().to_owned();
    let parents: Vec<String> = next().split_whitespace().map(str::to_owned).collect();
    let (name, email, authored) = (next(), next(), next());
    let author = Person { name, email };
    let (name, email, committed) = (next(), next(), next());
    let committer = Person { name, email };
    CommitRead {
        merged: if parents.len() > 1 {
            parents
        } else {
            Vec::new()
        },
        author,
        authored,
        committer,
        committed,
        message: next(),
        ..CommitRead::default()
    }
}

/// The records of `git show --numstat -z` that were read whole: where the
/// read was `cut`, the one it ended part of the way through is left out,
/// since it says a count or a path that is not the commit's. A rename's
/// three fields are one record, so a cut between them leaves the rename
/// unpaired, which the reader passes over.
fn whole_records(numstat: &str, cut: bool) -> &str {
    match cut {
        true => numstat.rfind('\0').map_or("", |end| &numstat[..=end]),
        false => numstat,
    }
}

/// What `git` with `args` printed in `root`, run as [`guarded`] runs it, and
/// whether it printed more than [`SHOWN_BYTES`], past which it is cut off and
/// not waited on.
fn bounded_git(root: &Path, args: &[&str]) -> Result<(String, bool), String> {
    bounded_git_unless(root, args, &|| false)
}

/// What [`bounded_git`] does, but for as long as `superseded` says nobody
/// wants the answer any more: then git is killed and reaped, and what it
/// printed is not read.
fn bounded_git_unless(
    root: &Path,
    args: &[&str],
    superseded: &dyn Fn() -> bool,
) -> Result<(String, bool), String> {
    let mut command = guarded(root)?;
    command
        .args(args)
        // A date git words itself — a weekday, a month — in the words the
        // rest of the shell is in, whatever the machine's language. `LC_ALL`
        // would win over it, so it goes, and the rest of what git says is in
        // whatever `LANG` and the other `LC_` settings name.
        .env_remove("LC_ALL")
        .env("LC_TIME", "C");
    bounded_unless(command, args, superseded)
}

/// What `command`, a `git` run with `args` and its output piped, printed, as
/// [`bounded_git_unless`] reads it: what it prints is read on a thread of its
/// own, so that `superseded` is asked every [`SUPERSEDED_LOOK`] while git
/// runs, and git is ended as soon as it says yes rather than left to print
/// for nobody.
fn bounded_unless(
    mut command: Command,
    args: &[&str],
    superseded: &dyn Fn() -> bool,
) -> Result<(String, bool), String> {
    use std::io::Read as _;

    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    // Read on a thread of its own, so a git that fills the pipe it reports
    // errors on is not left waiting for a reader that is reading the other.
    let stderr = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            let mut said = Vec::new();
            let _ = stderr.take(SHOWN_ERROR_BYTES).read_to_end(&mut said);
            said
        })
    });
    let printed = match child.stdout.take() {
        Some(stdout) => {
            let (read, reading) = channel();
            let started = std::thread::Builder::new()
                .name("git output".to_owned())
                .spawn(move || {
                    let bound = u64::try_from(SHOWN_BYTES)
                        .unwrap_or(u64::MAX)
                        .saturating_add(1);
                    let mut printed = Vec::new();
                    let done = stdout.take(bound).read_to_end(&mut printed);
                    // Nobody waiting is a search given up, whose git is ended.
                    let _ = read.send(done.map(|_| printed));
                });
            match started {
                Ok(_) => unless_superseded(&reading, superseded),
                Err(e) => Some(Err(e)),
            }
        }
        None => Some(Ok(Vec::new())),
    };
    let mut printed = match printed {
        Some(Ok(printed)) => printed,
        unread => {
            // Not yet reaped, so the number is still git's own. The readers
            // are not waited for: each ends once git's end of its pipe closes.
            let _ = child.kill();
            let _ = child.wait();
            return Err(match unread {
                Some(Err(e)) => format!("cannot read git: {e}"),
                _ => "git was ended: its answer is no longer wanted".to_owned(),
            });
        }
    };
    let cut = printed.len() > SHOWN_BYTES;
    if cut {
        // What is left is not read, and a git writing it would wait on the
        // pipe for ever.
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| format!("cannot run git: {e}"))?;
    let said = stderr
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    if !cut && !status.success() {
        return Err(failed(args, &said));
    }
    printed.truncate(SHOWN_BYTES);
    Ok((String::from_utf8_lossy(&printed).into_owned(), cut))
}

/// How often a git whose answer may stop being wanted is looked in on: a
/// search superseded ends its git within this.
const SUPERSEDED_LOOK: Duration = Duration::from_millis(20);

/// What `reading` hands over, or `None` once `superseded` says it is no
/// longer wanted — asked every [`SUPERSEDED_LOOK`] until it comes — or where
/// nothing will come.
fn unless_superseded<T>(reading: &Receiver<T>, superseded: &dyn Fn() -> bool) -> Option<T> {
    loop {
        match reading.recv_timeout(SUPERSEDED_LOOK) {
            Ok(read) => return Some(read),
            Err(RecvTimeoutError::Timeout) if !superseded() => {}
            Err(_) => return None,
        }
    }
}

/// What the working tree did to each file git tracks, against the tree
/// `against` names, as `git diff --numstat -z` prints it.
fn numstat(root: &Path, against: &str) -> Result<String, String> {
    git(
        root,
        &[
            "diff",
            "--numstat",
            "-z",
            // A count needs no converter and no external diff, and a config
            // that names either must not get to run it. A submodule is looked
            // at only for the commit it is on, as the status is.
            "--no-textconv",
            "--no-ext-diff",
            "--ignore-submodules=dirty",
            against,
            // Without it, a file at the root named as `against` is — `HEAD`
            // is a name a file can have — makes the argument ambiguous, and
            // git refuses every read of that tree.
            "--",
        ],
    )
}

/// The name of the empty tree in the repository at `root`, which git knows
/// without storing it. Asked of git rather than written down, because a
/// repository's object format decides it.
fn empty_tree(root: &Path) -> Result<String, String> {
    // `--stdin` reads the nothing `reading` gives every `git` as its input.
    let printed = git(root, &["hash-object", "-t", "tree", "--stdin"])?;
    Ok(printed.trim().to_owned())
}

/// The paths `git ls-files -z -t` printed, in the order it printed them,
/// each with whether git tracks it: the tag `?` is a file it does not.
fn tagged(printed: &str) -> Vec<(bool, String)> {
    printed
        .split('\0')
        .filter_map(|record| record.split_once(' '))
        .map(|(tag, path)| (tag == "?", path.to_owned()))
        .collect()
}

/// The paths listed, each once: a file with a merge conflict is listed once
/// per side.
fn files(listed: impl Iterator<Item = String>) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for path in listed {
        if files.last() != Some(&path) {
            files.push(path);
        }
    }
    files
}

/// A file git does not track yet, at `path` under `root`, counted as the
/// lines it holds where it can be read and git, by its `diffed` attribute,
/// would count them — the count `git diff --numstat` gives it once it is
/// added — and not counted where it cannot: a link, not a regular file, or
/// past [`niobe_config::read::LIMIT`], which is read no further than that
/// rather than whole on every look at the tree.
///
/// A file that looks as it did when `last` counted it keeps that count
/// without being opened; whatever is counted goes into `now`. `began` is when
/// the read started, which says whether a stamp can be trusted yet.
fn new_file(
    root: &Path,
    path: &str,
    diffed: Diffed,
    last: &Counts,
    now: &mut Counts,
    began: SystemTime,
) -> WorkingFile {
    let added = std::fs::symlink_metadata(root.join(path))
        .ok()
        .filter(std::fs::Metadata::is_file)
        .and_then(|meta| {
            let stamp = Stamp::settled(&meta, began);
            let lines = match stamp.and_then(|stamp| last.of(path, stamp)) {
                Some(lines) => lines,
                None => niobe_config::read::bytes(&root.join(path))
                    .ok()
                    .and_then(|bytes| lines_in(&bytes)),
            };
            if let Some(stamp) = stamp {
                now.keep(path, stamp, lines);
            }
            lines.and_then(|lines| lines.counted(diffed))
        });
    WorkingFile {
        path: path.to_owned(),
        was: None,
        added,
        removed: Some(0),
        new: true,
    }
}

/// The lines counted in each file git does not track, by its path, with the
/// [`Stamp`] it had when it was counted.
///
/// What is kept is the file's bytes' measure, not the figure drawn: whether
/// git counts the lines is up to the file's `diff` attribute too, which can
/// change while the file does not, so it is applied on every read.
///
/// Opening every untracked file on every read is what makes a read of a tree
/// with many of them cost minutes, and almost none of them change between
/// two reads. A read keeps only the files it saw, so one that is gone is
/// forgotten with it.
#[derive(Debug, Default)]
struct Counts(HashMap<String, (Stamp, Option<Lines>)>);

impl Counts {
    /// The count kept for `path`, where it was taken from a file stamped
    /// `stamp`: `Some(None)` is a file that was read and has no count.
    fn of(&self, path: &str, stamp: Stamp) -> Option<Option<Lines>> {
        self.0
            .get(path)
            .filter(|(kept, _)| *kept == stamp)
            .map(|(_, lines)| *lines)
    }

    fn keep(&mut self, path: &str, stamp: Stamp, lines: Option<Lines>) {
        self.0.insert(path.to_owned(), (stamp, lines));
    }

    #[cfg(test)]
    fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.0.keys().cloned().collect();
        paths.sort();
        paths
    }
}

/// What says a file has not changed without opening it: its size and when it
/// was last modified, which is what git's own index trusts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
}

/// How long before a read a file has to have been last modified for its
/// stamp to be trusted. Some filesystems keep the time to the second, or two,
/// and a file written twice within that time can read the same both times;
/// one modified that recently is counted again on the next read instead.
const SETTLED: Duration = Duration::from_secs(2);

impl Stamp {
    /// The stamp of the file `meta` describes, or `None` where it cannot be
    /// trusted to change when the file does: the system keeps no modification
    /// time, or the file was modified too close to `began`.
    fn settled(meta: &std::fs::Metadata, began: SystemTime) -> Option<Stamp> {
        let modified = meta.modified().ok()?;
        let settled = modified
            .checked_add(SETTLED)
            .is_some_and(|after| after < began);
        settled.then_some(Stamp {
            len: meta.len(),
            modified,
        })
    }
}

/// What a file's bytes say about its lines, before its attributes have their
/// say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Lines {
    /// The lines as git counts them: a last line with no line break after it
    /// is a line.
    lines: u64,
    /// Whether git would call the bytes binary on their own: a NUL in the
    /// first 8000 of them, which is git's test.
    nul: bool,
}

impl Lines {
    /// The count `git diff --numstat` gives these bytes in a file whose
    /// `diff` attribute is `diffed`, or `None` where it gives none.
    fn counted(self, diffed: Diffed) -> Option<u64> {
        match diffed {
            Diffed::Text => Some(self.lines),
            Diffed::Binary => None,
            Diffed::ByContent => (!self.nul).then_some(self.lines),
        }
    }
}

/// The lines in `bytes`, and whether git would call them binary.
fn lines_in(bytes: &[u8]) -> Option<Lines> {
    let nul = bytes.iter().take(8000).any(|&byte| byte == 0);
    let breaks = bytes.iter().filter(|&&byte| byte == b'\n').count();
    let unended = usize::from(bytes.last().is_some_and(|&byte| byte != b'\n'));
    let lines = u64::try_from(breaks.saturating_add(unended)).ok()?;
    Some(Lines { lines, nul })
}

/// How `git diff` decides whether it counts a file's lines, which its `diff`
/// attribute says before its bytes do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Diffed {
    /// `diff` set, or a driver whose `binary` is false: counted, NUL or not.
    Text,
    /// `-diff` or `binary`, or a driver whose `binary` is true: never counted.
    Binary,
    /// No attribute, or a driver that does not say: counted unless the bytes
    /// hold a NUL.
    ByContent,
}

/// The `diff` attribute of each of `paths` in the repository at `root`, as
/// git resolves it from every attributes file it reads, and what it means for
/// counting the file.
///
/// Asked of git rather than worked out here: attributes come from every
/// directory's `.gitattributes`, `.git/info/attributes` and the configured
/// global file, with patterns and macros of git's own.
fn diff_attributes(root: &Path, paths: &[&str]) -> Result<HashMap<String, Diffed>, String> {
    if paths.is_empty() {
        return Ok(HashMap::new());
    }
    let input: Vec<u8> = paths
        .iter()
        .flat_map(|path| path.bytes().chain([0]))
        .collect();
    let printed = git_fed(root, &["check-attr", "-z", "--stdin", "diff"], input)?;
    let attributes = check_attr(&printed);
    let named = attributes
        .iter()
        .any(|(_, value)| !matches!(value.as_str(), "set" | "unset" | "unspecified"));
    let binary = match named {
        true => drivers_binary(root)?,
        false => HashMap::new(),
    };
    Ok(attributes
        .into_iter()
        .map(|(path, value)| {
            let diffed = match value.as_str() {
                "set" => Diffed::Text,
                "unset" => Diffed::Binary,
                "unspecified" => Diffed::ByContent,
                driver => match binary.get(driver) {
                    Some(true) => Diffed::Binary,
                    Some(false) => Diffed::Text,
                    None => Diffed::ByContent,
                },
            };
            (path, diffed)
        })
        .collect())
}

/// Each path and its value in what `git check-attr -z` printed for one
/// attribute: records of path, attribute and value, each NUL-terminated.
fn check_attr(printed: &str) -> Vec<(String, String)> {
    let fields: Vec<&str> = printed.split('\0').collect();
    // The field after the last terminator is empty and left over.
    let (records, _) = fields.as_chunks::<3>();
    records
        .iter()
        .map(|[path, _, value]| ((*path).to_owned(), (*value).to_owned()))
        .collect()
}

/// Every diff driver's `binary` setting in the repository at `root`, by the
/// driver's name, as git reads it from every file it reads configuration
/// from; nothing where none sets one, which `git config` says by exiting
/// with 1.
fn drivers_binary(root: &Path) -> Result<HashMap<String, bool>, String> {
    let args = [
        "config",
        "-z",
        "--bool",
        "--get-regexp",
        r"^diff\..*\.binary$",
    ];
    let output = reading(root)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let listed = match output.status.code() {
        Some(0) => String::from_utf8_lossy(&output.stdout).into_owned(),
        Some(1) => return Ok(HashMap::new()),
        _ => return Err(failed(&args, &output.stderr)),
    };
    // A record is a key, a newline and its value; a key is
    // `diff.<name>.binary`, with dots allowed in the name, and a later file's
    // setting is listed after an earlier one's, which it overrides.
    Ok(listed
        .split('\0')
        .filter_map(|record| record.split_once('\n'))
        .filter_map(|(key, value)| {
            let name = key.strip_prefix("diff.")?.strip_suffix(".binary")?;
            Some((name.to_owned(), value == "true"))
        })
        .collect())
}

/// What `git status --porcelain=v2 --branch` says in its header lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Branch {
    /// The checked-out branch, or the shortened commit on a detached `HEAD`.
    branch: Option<String>,
    /// Whether [`Branch::branch`] is a branch, rather than the commit a
    /// detached `HEAD` is on.
    named: bool,
    /// What `HEAD` is on, or `None` in a repository with no commits.
    head: Option<String>,
    ahead: Option<u32>,
    behind: Option<u32>,
}

/// Reads the header of `git status --porcelain=v2 --branch`.
///
/// The per-file lines that follow it are ignored: what the working tree did to
/// each file is counted from `git diff --numstat`, which the header does not
/// carry. Every header line is optional — `branch.ab` is there only when the
/// branch has an upstream — and a missing one leaves its field unread rather
/// than standing a zero in for it.
fn branch_status(status: &str) -> Branch {
    let mut read = Branch::default();
    for line in status.lines() {
        let Some(header) = line.strip_prefix("# ") else {
            continue;
        };
        match header.split_once(' ') {
            // `(initial)` is a repository whose HEAD names a branch that has
            // no commit yet.
            Some(("branch.oid", oid)) if oid != "(initial)" => {
                read.head = Some(oid.to_owned());
            }
            Some(("branch.head", head)) if head != "(detached)" => {
                read.branch = Some(head.to_owned());
                read.named = true;
            }
            Some(("branch.ab", ab)) => {
                let (ahead, behind) = ab.split_once(' ').unwrap_or((ab, ""));
                read.ahead = ahead.strip_prefix('+').and_then(|n| n.parse().ok());
                read.behind = behind.strip_prefix('-').and_then(|n| n.parse().ok());
            }
            _ => {}
        }
    }
    // A detached HEAD has no branch to name, so it is said the way git says
    // it: the commit, shortened.
    if read.branch.is_none() {
        read.branch = read.head.as_ref().map(|oid| oid.chars().take(7).collect());
    }
    read
}

/// Reads `git diff --numstat -z`.
///
/// `-z` so that a path is the bytes git holds rather than a quoted rendering
/// of them. A record is `<added>\t<removed>\t<path>`, NUL-terminated; where
/// git sees a rename the path is empty and the two halves of it — where the
/// file came from and where it went — follow as NUL-terminated fields of their
/// own. A binary file has `-` for both counts, because git counts no lines in
/// one, which is not the same as counting none.
fn working_tree(numstat: &str) -> Vec<WorkingFile> {
    changes(numstat)
        .into_iter()
        .map(|change| {
            // Both halves of a rename handed over as they are, never joined
            // into one name the shell would have to split again.
            let (path, was) = match change.path {
                Changed::Path(path) => (path, None),
                Changed::Renamed { from, to } => (to, Some(from)),
            };
            WorkingFile {
                path,
                was,
                added: change.added,
                removed: change.removed,
                new: false,
            }
        })
        .collect()
}

/// One record of `git diff --numstat -z`.
struct Change {
    path: Changed,
    added: Option<u64>,
    removed: Option<u64>,
}

/// Which file a [`Change`] is of.
enum Changed {
    /// A file changed where it is.
    Path(String),
    /// A file git sees as moved, from where it was to where it is.
    Renamed { from: String, to: String },
}

/// The records of `git diff --numstat -z`, each with both halves of a rename
/// kept apart, which `old => new` written as one name would not.
fn changes(numstat: &str) -> Vec<Change> {
    let mut fields = numstat.split('\0');
    let mut changes = Vec::new();

    while let Some(record) = fields.next() {
        let mut record = record.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) =
            (record.next(), record.next(), record.next())
        else {
            // The empty field after the last record's terminator.
            continue;
        };
        let path = match path.is_empty() {
            false => Changed::Path(path.to_owned()),
            true => match (fields.next(), fields.next()) {
                (Some(from), Some(to)) => Changed::Renamed {
                    from: from.to_owned(),
                    to: to.to_owned(),
                },
                _ => continue,
            },
        };
        changes.push(Change {
            path,
            added: added.parse().ok(),
            removed: removed.parse().ok(),
        });
    }
    changes
}

/// The lines the file at `path`, relative to `root`, holds that the commit
/// checked out does not, as `git diff -U0` against `HEAD` reads them: each
/// run of lines it added or rewrote, with the hash of what each holds, and
/// each place lines were taken out with nothing put in their place, above
/// the line that stands there now — the marks the Editor's gutter draws.
///
/// Run as the working tree's reads are, so nothing the repository
/// configures runs — no external diff and no converter — and the path is
/// handed over as a path, never a pattern. A path that is not a plain path
/// inside the repository, a diff cut at what is read of one, or no commit to
/// diff against, is an error.
pub(crate) fn head_marks(root: &Path, path: &str) -> Result<Vec<niobe_core::diff::Mark>, String> {
    let plain = Path::new(path)
        .components()
        .all(|part| matches!(part, std::path::Component::Normal(_)));
    if path.is_empty() || !plain {
        return Err(format!("{path:?} is not a path in the repository"));
    }
    let (printed, cut) = bounded_git(
        root,
        &[
            "--literal-pathspecs",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "-U0",
            "HEAD",
            "--",
            path,
        ],
    )?;
    if cut {
        return Err("the difference from the last commit is longer than is read".to_owned());
    }
    Ok(marks_of_diff(&printed))
}

/// What changed in `file`, a file of the working tree of the repository at
/// `root`, for its dialog: against the commit checked out, as `git diff`
/// with three lines around each change prints it, for a file git tracks — a
/// rename read by both its paths, as git pairs the two — and every line it holds
/// for one git does not track yet. A file git would call binary has no lines
/// shown: one it tracks as git says, by its bytes or its `diff` attribute,
/// and one it does not by a NUL in its first 8000 bytes, git's test. Past
/// [`SHOWN_BYTES`] of the difference the rest is left out, and the read says
/// so; a file git does not track that holds more is not read. A tracked path
/// git prints nothing for is an error, never a file with no line changed.
///
/// Run as the working tree's reads are, so nothing the repository
/// configures runs — no external diff and no converter — and each path is
/// handed over as a path, never a pattern. A path that is not a plain path
/// inside the repository is refused before anything is run or read; a file
/// git does not track is read only as a regular file, by the directories on
/// the way, none of them followed where it is a link.
pub(crate) fn show_change(root: &Path, file: &WorkingFile) -> Result<ChangeRead, String> {
    let paths: Vec<&str> = match (file.new, &file.was) {
        (false, Some(was)) => vec![was, &file.path],
        (true, _) | (false, None) => vec![&file.path],
    };
    for path in &paths {
        let plain = Path::new(path)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        if path.is_empty() || !plain {
            return Err(format!("{path:?} is not a path in the repository"));
        }
    }
    match file.new {
        true => new_change(root, &file.path),
        false => tracked_change(root, &paths),
    }
}

/// What `git diff` against `HEAD` prints of `paths`: see [`show_change`].
fn tracked_change(root: &Path, paths: &[&str]) -> Result<ChangeRead, String> {
    let mut args = vec![
        // A blank context line is printed as `" "`, which is what
        // `change_of_diff` reads; the operator's config can have git print it
        // as an empty line, which would read as the end of the hunk.
        "-c",
        "diff.suppressBlankEmpty=false",
        "--literal-pathspecs",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "-M",
        "-U3",
        "HEAD",
        "--",
    ];
    args.extend_from_slice(paths);
    let (printed, cut) = bounded_git(root, &args)?;
    // A file whose content or mode differs is printed under a header even
    // where no line differs; nothing at all means git shows no change at the
    // path — put back since it was listed, or a name read lossily from bytes
    // that are not UTF-8, which names no file — and reading that as "no line
    // differs" would say something of a file nobody read.
    if printed.is_empty() {
        return Err(format!(
            "git shows no change to {} now",
            paths.last().copied().unwrap_or_default()
        ));
    }
    Ok(change_of_diff(&printed, cut))
}

/// Every line of the file git does not track at `path` under `root`, as one
/// hunk of lines added: see [`show_change`].
fn new_change(root: &Path, path: &str) -> Result<ChangeRead, String> {
    use niobe_config::read::Held;

    let real =
        std::fs::canonicalize(root).map_err(|e| format!("cannot find the repository: {e}"))?;
    let limit = u64::try_from(SHOWN_BYTES).unwrap_or(u64::MAX);
    let bytes = match niobe_config::inside::read(&real, Path::new(path), limit)
        .map_err(|e| format!("cannot read {path}: {e}"))?
    {
        Held::Bytes(bytes) => bytes,
        Held::Larger { .. } => {
            return Err(format!(
                "it holds more than the {} MiB a change is shown to",
                SHOWN_BYTES / (1024 * 1024)
            ));
        }
    };
    if bytes.iter().take(8000).any(|&byte| byte == 0) {
        return Ok(ChangeRead::Binary);
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok(ChangeRead::Lines {
        hunks: niobe_core::diff::Hunk::created(&text).into_iter().collect(),
        cut: None,
    })
}

/// The hunks of what `git diff` printed, or that it showed no lines of a
/// binary file. Where the read was `cut`, a hunk it ended part of the way
/// through does not agree with its header and is left out with the rest.
fn change_of_diff(printed: &str, cut: bool) -> ChangeRead {
    use niobe_core::diff::Line;

    let mut hunks = Vec::new();
    let mut open: Option<Reading> = None;
    let mut binary = false;
    // A line's own `\r`, where the file ends its lines with `\r\n`, is left
    // out as a new file's is: it is how the line ends, not what it holds.
    for line in printed
        .split_terminator('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
    {
        if let Some(header) = line.strip_prefix("@@ ") {
            hunks.extend(open.take().and_then(Reading::close));
            open = hunk_header(header);
            continue;
        }
        let Some(reading) = open.as_mut() else {
            binary |= line.starts_with("Binary files ") || line == "GIT binary patch";
            continue;
        };
        match line.split_at_checked(1) {
            Some((" ", text)) => reading.lines.push(Line::Context(text.to_owned())),
            Some(("-", text)) => reading.lines.push(Line::Removed(text.to_owned())),
            Some(("+", text)) => reading.lines.push(Line::Added(text.to_owned())),
            // `\ No newline at end of file`, which says something of the line
            // above and is none of the file's.
            Some(("\\", _)) => {}
            // The next file's header, where a rename is printed as two.
            _ => hunks.extend(open.take().and_then(Reading::close)),
        }
    }
    hunks.extend(open.and_then(Reading::close));
    match binary && hunks.is_empty() {
        true => ChangeRead::Binary,
        false => ChangeRead::Lines {
            hunks,
            cut: cut.then_some(SHOWN_BYTES),
        },
    }
}

/// A hunk of `git diff`'s being read: where its header says it starts on
/// each side and how many lines it spans there, and its lines so far.
#[derive(Debug, PartialEq, Eq)]
struct Reading {
    old: (u64, u64),
    new: (u64, u64),
    lines: Vec<niobe_core::diff::Line>,
}

impl Reading {
    /// The hunk read, where its lines agree with its header.
    fn close(self) -> Option<niobe_core::diff::Hunk> {
        let ((old, old_len), (new, new_len)) = (self.old, self.new);
        niobe_core::diff::Hunk::checked(old, old_len, new, new_len, self.lines)
    }
}

/// A hunk to read from its header after `@@ `: `-3,4 +3 @@ fn main` starts
/// at 3 for 4 lines before, and at 3 for 1 after.
fn hunk_header(header: &str) -> Option<Reading> {
    let mut sides = header.split(' ');
    let side = |part: Option<&str>, sign: char| -> Option<(u64, u64)> {
        let part = part?.strip_prefix(sign)?;
        let (start, len) = part.split_once(',').unwrap_or((part, "1"));
        Some((start.parse().ok()?, len.parse().ok()?))
    };
    Some(Reading {
        old: side(sides.next(), '-')?,
        new: side(sides.next(), '+')?,
        lines: Vec::new(),
    })
}

/// A line a search found: the file's path, the line counted from one, and
/// what it holds.
pub(crate) type Found = (String, usize, String);

/// The most lines a search of the repository lists.
pub(crate) const MOST_FOUND: usize = 1_000;

/// Every line of every file the repository lists — tracked, and new and not
/// ignored — that holds `query`, by [`niobe_core::literal`]'s rule, as
/// `git grep` finds them: the file's path, the line counted from one and
/// what it holds, at most [`MOST_FOUND`] of them, and whether there were
/// more. Binary files are passed over.
///
/// Run as the working tree's reads are, so nothing the repository
/// configures runs — no converter — and the query is handed over as a fixed
/// string, never a pattern or an option. A line git found that the rule
/// does not match — git folds the case of more than ASCII — is not listed.
///
/// Once `superseded` says nobody wants the answer — a newer search began —
/// git is ended where it is still running, and nothing is answered.
pub(crate) fn search(
    root: &Path,
    query: &str,
    superseded: &dyn Fn() -> bool,
) -> Result<(Vec<Found>, bool), String> {
    if query.is_empty() || query.contains(['\n', '\r', '\0']) {
        return Err("a search is for some text on one line".to_owned());
    }
    let mut args = vec![
        "--literal-pathspecs",
        "grep",
        "--untracked",
        "--no-textconv",
        "--no-color",
        "-I",
        "-n",
        "-z",
        "-F",
    ];
    if niobe_core::literal::ignores_case(query) {
        args.push("-i");
    }
    args.extend(["-e", query]);
    let (printed, cut) = match bounded_git_unless(root, &args, superseded) {
        Ok(printed) => printed,
        // git grep says it found nothing by failing with nothing on its error
        // output, which reads as a bare failure.
        Err(said) if said.ends_with(": failed") => {
            return Ok((Vec::new(), false));
        }
        Err(said) => return Err(said),
    };
    let mut found = Vec::new();
    let mut more = cut;
    for (path, line, text) in grep_records(&printed) {
        let Ok(line) = line.parse::<usize>() else {
            continue;
        };
        if niobe_core::literal::occurrences(text, query).is_empty() {
            continue;
        }
        if found.len() == MOST_FOUND {
            more = true;
            break;
        }
        found.push((path.to_owned(), line, text.to_owned()));
    }
    Ok((found, more))
}

/// The records `git grep -n -z` printed, each its path and its line number,
/// each ended by a NUL, then the line, ended by a newline.
///
/// Read field by field and never split on newlines first: a path the
/// repository tracks may hold a newline, and the part after it would read as
/// a record naming whichever file of the repository the name spells out. A
/// record the output was cut inside is left out.
fn grep_records(printed: &str) -> impl Iterator<Item = (&str, &str, &str)> {
    let mut rest = printed;
    std::iter::from_fn(move || {
        let (path, after) = rest.split_once('\0')?;
        let (line, after) = after.split_once('\0')?;
        let (text, after) = after.split_once('\n')?;
        rest = after;
        Some((path, line, text))
    })
}

/// The marks of what `git diff -U0` printed: see [`head_marks`].
fn marks_of_diff(printed: &str) -> Vec<niobe_core::diff::Mark> {
    use niobe_core::diff::{Mark, line_hash};

    let mut marks = Vec::new();
    let mut added: Option<(u64, Vec<u64>)> = None;
    let mut in_hunk = false;
    let finish = |added: &mut Option<(u64, Vec<u64>)>, marks: &mut Vec<Mark>| {
        if let Some((start, lines)) = added.take() {
            match lines.is_empty() {
                true => marks.push(Mark::RemovedAbove(start.saturating_add(1))),
                false => marks.push(Mark::Added { start, lines }),
            }
        }
    };
    for line in printed.lines() {
        if let Some(header) = line.strip_prefix("@@ ") {
            finish(&mut added, &mut marks);
            in_hunk = new_start_of(header).is_some_and(|start| {
                added = Some((start, Vec::new()));
                true
            });
        } else if in_hunk && let Some(text) = line.strip_prefix('+') {
            if let Some((_, lines)) = added.as_mut() {
                lines.push(line_hash(text));
            }
        } else if !line.starts_with(['-', '\\']) {
            finish(&mut added, &mut marks);
            in_hunk = false;
        }
    }
    finish(&mut added, &mut marks);
    marks
}

/// The first line of the new side of a hunk, from its header after `@@ `:
/// `-4,0 +5 @@` is 5.
fn new_start_of(header: &str) -> Option<u64> {
    let new = header.split(' ').find_map(|part| part.strip_prefix('+'))?;
    new.split(',').next()?.parse().ok()
}

/// Runs one `git` command in `root` and hands back what it printed.
///
/// Shelled out to rather than linked: a git library is megabytes in a binary
/// with a size budget, and this asks git the same questions the operator would.
///
/// A tree that did not come from a clone can carry a `.git/config` of its own
/// choosing, and some of its settings run commands on what is only a read.
/// None may run here, so every `git` this runs has them turned off, whatever
/// it was asked.
fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = guarded(root)?
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    printed(args, &output)
}

/// What git in `root` ignores and does not track, as `ls-files -z` lists it —
/// each a path from `root`, a directory ignored whole ending in `/` — or
/// nothing where `root` is not in a work tree or git cannot say in time.
///
/// No pull delivers such a file: a pull changes what is tracked, and a file
/// that is tracked is not listed, whatever an ignore file says of it.
///
/// Asked before anyone has trusted the repository, of a `.git` the tree may
/// have brought with it, which can name a FIFO as an ignore file or a config
/// include: past [`LISTING_DEADLINE`] git is killed and nothing is listed,
/// so every file is walked, which is the direction that cannot hide one.
pub(crate) fn ignored_untracked(root: &Path) -> Option<Vec<u8>> {
    listed_within(root, LISTING_DEADLINE, &IGNORED_UNTRACKED)
}

/// What `ls-files` is asked for to list what git ignores and does not track,
/// a directory ignored whole once.
const IGNORED_UNTRACKED: [&str; 4] = ["--others", "--ignored", "--exclude-standard", "--directory"];

/// What git in `root` has in its index, as `ls-files -z --stage` lists it —
/// each entry its mode, its object, its stage and a tab before its path from
/// `root` ([`staged_in`]) — or nothing where git cannot say, on the terms
/// [`ignored_untracked`] lists on: what a pull or a checkout can put there.
pub(crate) fn staged(root: &Path) -> Option<Vec<u8>> {
    listed_within(root, LISTING_DEADLINE, &["--stage"])
}

/// Every file git in `root` neither tracks nor ignores, as `ls-files -z
/// --others --exclude-standard` lists them — each a path from `root`, a
/// repository nested in the tree untracked as its directory, ending in `/`,
/// and nothing inside it — or nothing where git cannot say, on the terms
/// [`ignored_untracked`] lists on: what the claude CLI does not pass over as
/// ignored and no pull delivers.
pub(crate) fn untracked(root: &Path) -> Option<Vec<u8>> {
    listed_within(root, LISTING_DEADLINE, &["--others", "--exclude-standard"])
}

/// What an entry of the index is, by the mode `ls-files --stage` lists it
/// with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Staged {
    /// A file: any mode but the two below.
    File,
    /// A symbolic link, `120000`, which a checkout writes as a link to
    /// wherever its blob says.
    Link,
    /// A submodule's gitlink, `160000`, whose files the superproject lists
    /// none of.
    Submodule,
}

/// Each entry of `ls-files -z --stage`'s `listing` with what it is, by its
/// path from the root: the mode, the object and the stage before the first
/// tab, which none of them holds, and the path after it, every entry cached
/// and so in that form, a conflicted one more than once.
pub(crate) fn staged_in(listing: &[u8]) -> impl Iterator<Item = (Staged, &[u8])> {
    listing.split(|byte| *byte == 0).filter_map(|entry| {
        let tab = entry.iter().position(|byte| *byte == b'\t')?;
        let path = entry.get(tab + 1..).filter(|path| !path.is_empty())?;
        let staged = match entry.get(..7)? {
            b"120000 " => Staged::Link,
            b"160000 " => Staged::Submodule,
            _ => Staged::File,
        };
        Some((staged, path))
    })
}

/// How long git may take to list what it ignores, or what it would deliver,
/// before trust is decided without its answer.
const LISTING_DEADLINE: Duration = Duration::from_secs(5);

/// The most of a listing read: past it, git's answer is not used.
const LISTING_BYTES: u64 = 64 * 1024 * 1024;

fn listed_within(root: &Path, deadline: Duration, which: &[&str]) -> Option<Vec<u8>> {
    use std::io::Read as _;

    // `reading` and not `guarded`: `ls-files --others` reads no file's
    // content, so no filter runs, and asking for the filters is a second git
    // that a FIFO in the config would hold up as well.
    let mut child = reading(root)
        .args(["ls-files", "-z"])
        .args(which)
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut listing = Vec::new();
        stdout
            .take(LISTING_BYTES + 1)
            .read_to_end(&mut listing)
            .ok()
            .map(|_| listing)
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => break None,
        }
    };
    let Some(status) = status else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();
        return None;
    };
    let listing = reader.join().ok()??;
    (status.success() && listing.len() as u64 <= LISTING_BYTES).then_some(listing)
}

/// Runs one `git` command in `root` as [`git`] does, with `input` on its
/// standard input, written on a thread of its own so that a git that answers
/// as it reads is never left waiting on a full pipe for a reader that is still
/// writing.
fn git_fed(root: &Path, args: &[&str], input: Vec<u8>) -> Result<String, String> {
    use std::io::Write;

    let mut child = guarded(root)?
        .args(args)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let writer = child.stdin.take().map(|mut stdin| {
        // A git that stopped reading has failed, which its exit says; what
        // it was still owed is nothing to report on top of that.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        })
    });
    let output = child
        .wait_with_output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    printed(args, &output)
}

/// What a `git` that ran printed, or the error it is reported as where it
/// failed.
fn printed(args: &[&str], output: &std::process::Output) -> Result<String, String> {
    if !output.status.success() {
        return Err(failed(args, &output.stderr));
    }
    // Lossy: a path that is not UTF-8 is a path the shell cannot draw anyway,
    // and one of them must not cost the other files their counts.
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A [`reading`] `git` in `root` with every filter driver the repository
/// configures given no command, ready for its arguments.
fn guarded(root: &Path) -> Result<Command, String> {
    let drivers = filter_drivers(&filters_configured(root)?);
    let mut command = reading(root);
    // A filter runs on any file whose attributes name it, and attributes come
    // from the tree, the index and `.git/info/attributes`, none of which can
    // be turned off. What can be is the command a name stands for: every
    // driver the configuration defines, through whatever file it includes, is
    // given none, which git takes as no filter. Set through the environment
    // because a driver's name can hold an `=`, which `-c` would split it at.
    let blanks = blanks(&drivers);
    command.env("GIT_CONFIG_COUNT", blanks.len().to_string());
    for (at, (key, value)) in blanks.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{at}"), key)
            .env(format!("GIT_CONFIG_VALUE_{at}"), value);
    }
    Ok(command)
}

/// A `git` in `root` that only reads, set up so that nothing the repository
/// configures runs a command while it does.
fn reading(root: &Path) -> Command {
    let mut command = crate::program::command("git");
    command
        // The repository is only ever read here, and this runs every few
        // seconds beside an operator who is using the same tree: refreshing
        // the index under them would take the lock their own `git` wants.
        // `status` heeds this; `diff` does not, and is told below.
        .env("GIT_OPTIONAL_LOCKS", "0")
        // A partial clone fetches an object it lacks from the remote it came
        // from, over whatever transport and `core.sshCommand` the config
        // names. A read goes to no network: the object is missing instead.
        .env("GIT_NO_LAZY_FETCH", "1")
        // A filesystem monitor runs on every status, and a hook on anything
        // that would write the index. `diff` writes it, lock and all, for
        // every file whose time changed and whose content did not, unless it
        // is told to leave the index as it found it.
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "diff.autoRefreshIndex=false",
        ])
        .current_dir(root)
        // Nothing here may stop for a prompt or a pager: there is no terminal
        // to answer on — the shell has it.
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped());
    command
}

/// Every `filter.*` setting the repository's configuration holds, from every
/// file git reads it from, as `git config -z --get-regexp` prints them, or
/// nothing where there is none, which it says by exiting with 1.
fn filters_configured(root: &Path) -> Result<String, String> {
    let args = ["config", "-z", "--get-regexp", r"^filter\."];
    let output = reading(root)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    match output.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        Some(1) => Ok(String::new()),
        _ => Err(failed(&args, &output.stderr)),
    }
}

/// The names of the filter drivers in what `git config -z --get-regexp
/// '^filter\.'` printed, each once: a record is a key, then a newline and its
/// value, and a key is `filter.<name>.<variable>` with dots allowed in the
/// name, so the name is everything between the first dot and the last.
fn filter_drivers(listed: &str) -> Vec<String> {
    let mut names: Vec<String> = listed
        .split('\0')
        .filter_map(|record| record.split('\n').next())
        .filter_map(|key| key.strip_prefix("filter."))
        .filter_map(|rest| rest.rsplit_once('.'))
        .map(|(name, _)| name.to_owned())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The settings that leave each of `drivers` with no command to run. An empty
/// `process` also stops git from using `clean`, and a driver marked
/// `required` would fail the read for having none, so it is marked not to be.
fn blanks(drivers: &[String]) -> Vec<(String, &'static str)> {
    drivers
        .iter()
        .flat_map(|name| {
            [
                (format!("filter.{name}.clean"), ""),
                (format!("filter.{name}.process"), ""),
                (format!("filter.{name}.required"), "false"),
            ]
        })
        .collect()
}

/// The error a `git` that failed is reported as: its arguments and the first
/// line it said.
fn failed(args: &[&str], stderr: &[u8]) -> String {
    let said = String::from_utf8_lossy(stderr);
    format!(
        "git {}: {}",
        args.join(" "),
        said.lines().next().unwrap_or("failed").trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An entry is a link or a submodule by its mode alone, once for each
    /// stage a conflict leaves of it, and its path is all after the first
    /// tab, tabs and all.
    #[test]
    fn a_staged_listing_names_each_entry_by_its_mode() {
        let listing = b"100644 aceeb0f49c3de246ac85b1f86b9a73f0d6e3ab0c 0\t.gitmodules\0\
            160000 75fcff52fbe322c22659fdf14f35443883766aea 1\tvendor/a b\0\
            160000 75fcff52fbe322c22659fdf14f35443883766aea 2\tvendor/a b\0\
            120000 75fcff52fbe322c22659fdf14f35443883766aea 0\tdocs/.claude\0\
            100755 75fcff52fbe322c22659fdf14f35443883766aea 0\t120000 x\ty\0";

        assert_eq!(
            staged_in(listing).collect::<Vec<_>>(),
            [
                (Staged::File, b".gitmodules".as_slice()),
                (Staged::Submodule, b"vendor/a b".as_slice()),
                (Staged::Submodule, b"vendor/a b".as_slice()),
                (Staged::Link, b"docs/.claude".as_slice()),
                (Staged::File, b"120000 x\ty".as_slice()),
            ]
        );
    }

    #[test]
    fn a_read_whose_files_are_the_last_reads_keeps_its_index_and_another_is_indexed_anew() {
        let repo = |files: &[&str]| Repo {
            files: files.iter().map(|path| (*path).to_owned()).collect(),
            ..Repo::default()
        };
        let last = indexed(repo(&["a.rs"]), None);
        let first = last.listing.clone().expect("indexed");

        let same = indexed(repo(&["a.rs"]), Some(&last));
        let kept = same.listing.expect("indexed");
        assert!(std::sync::Arc::ptr_eq(&kept, &first), "not built again");

        let other = indexed(repo(&["a.rs", "b.rs"]), Some(&last));
        let built = other.listing.expect("indexed");
        assert_eq!(*built, niobe_tui::app::Listing::of(&other.files));
        assert_ne!(*built, *first);
    }

    /// A repository git made, with `.gitignore` ignoring `ignored/`.
    fn ignoring() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a temporary directory can be made");
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .expect("git runs");
        assert!(status.success());
        std::fs::write(dir.path().join(".gitignore"), "ignored/\n").expect("it is writable");
        std::fs::create_dir(dir.path().join("ignored")).expect("it is writable");
        std::fs::write(dir.path().join("ignored/built"), "x").expect("it is writable");
        dir
    }

    #[test]
    fn what_git_ignores_and_does_not_track_is_listed() {
        let repo = ignoring();

        let listing = ignored_untracked(repo.path()).expect("git answers");

        assert_eq!(listing, b"ignored/\0");
    }

    /// A `.git` the tree brought can name a FIFO as an ignore file, which
    /// git would wait on for ever, before anyone has trusted the tree.
    #[test]
    fn a_git_held_up_by_its_config_lists_nothing_once_its_time_is_up() {
        let repo = ignoring();
        let fifo = repo.path().join("excludes");
        let made = Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo runs");
        assert!(made.success());
        let status = Command::new("git")
            .args(["config", "core.excludesFile"])
            .arg(&fifo)
            .current_dir(repo.path())
            .status()
            .expect("git runs");
        assert!(status.success());

        let started = Instant::now();
        let listing = listed_within(repo.path(), Duration::from_millis(300), &IGNORED_UNTRACKED);

        assert_eq!(listing, None);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    /// The header `git status --porcelain=v2 --branch` prints on a branch that
    /// is three commits ahead of its upstream and one behind.
    const AHEAD_AND_BEHIND: &str = "\
# branch.oid f92f3750bb407beefafde085c9001ec7a2a00a0c
# branch.head feat/cost-transparency
# branch.upstream origin/feat/cost-transparency
# branch.ab +3 -1
1 .M N... 100644 100644 100644 abc abc src/lib.rs
";

    #[test]
    fn a_branch_with_an_upstream_reports_how_far_it_has_drifted() {
        let status = branch_status(AHEAD_AND_BEHIND);

        assert_eq!(status.branch.as_deref(), Some("feat/cost-transparency"));
        assert_eq!(
            status.head.as_deref(),
            Some("f92f3750bb407beefafde085c9001ec7a2a00a0c")
        );
        assert_eq!(status.ahead, Some(3));
        assert_eq!(status.behind, Some(1));
    }

    #[test]
    fn a_branch_with_no_upstream_is_not_ahead_of_anything() {
        let status = branch_status(
            "# branch.oid f92f375\n# branch.head local-only\n1 .M N... 100644 100644 100644 a a f\n",
        );

        assert_eq!(
            status.ahead, None,
            "a branch nobody pushes is not zero commits ahead"
        );
        assert_eq!(status.behind, None);
    }

    #[test]
    fn a_detached_head_is_named_by_the_commit_it_is_on() {
        let status = branch_status("# branch.oid f92f3750bb407bee\n# branch.head (detached)\n");

        assert_eq!(status.branch.as_deref(), Some("f92f375"));
    }

    #[test]
    fn a_repository_with_no_commits_has_no_head_and_keeps_its_branch() {
        let status = branch_status("# branch.oid (initial)\n# branch.head main\n");

        assert_eq!(status.head, None);
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.ahead, None);
    }

    #[test]
    fn a_numstat_record_is_a_path_and_what_the_tree_did_to_it() {
        let files = working_tree("12\t3\tsrc/lib.rs\0");

        assert_eq!(
            files,
            [WorkingFile {
                path: "src/lib.rs".to_owned(),
                was: None,
                added: Some(12),
                removed: Some(3),
                new: false,
            }]
        );
    }

    #[test]
    fn a_file_git_counts_no_lines_in_reports_no_counts_rather_than_zero() {
        let files = working_tree("-\t-\tdoc/diagram.png\0");

        assert_eq!(
            files[0].added, None,
            "a binary file is not zero lines added"
        );
        assert_eq!(files[0].removed, None);
    }

    #[test]
    fn a_renamed_file_is_shown_as_where_it_came_from_and_where_it_went() {
        let files = working_tree("1\t0\tkeep.txt\x001\t0\t\0old.txt\0new.txt\0");

        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "keep.txt");
        assert_eq!(files[0].was, None);
        assert_eq!(files[1].path, "new.txt");
        assert_eq!(files[1].was.as_deref(), Some("old.txt"));
        assert_eq!(files[1].added, Some(1));
    }

    /// Commits `message` in `work` as made at `epoch` seconds, by its
    /// committer's clock, signed by the repository's `gpg.program` where
    /// `signed`.
    fn commit_at(work: &Path, message: &str, epoch: u64, signed: bool) {
        std::fs::write(work.join("kept.txt"), message).expect("the file is written");
        run(work, &["add", "kept.txt"]);
        let output = std::process::Command::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_COMMITTER_DATE", format!("@{epoch} +0000"))
            .env("GIT_AUTHOR_DATE", format!("@{epoch} +0000"))
            .args(["commit", "-m", message])
            .args(signed.then_some("-S"))
            .current_dir(work)
            .stdin(Stdio::null())
            .output()
            .expect("git runs");
        assert!(output.status.success(), "{output:?}");
    }

    /// A read lists the commits made since the session began, the newest
    /// first, by whole name, short hash, time and subject, and none made
    /// before; and the
    /// signature check a repository's config asks of `git log`, which runs
    /// the program it names, is never run by it.
    #[test]
    fn the_commits_made_since_the_shell_opened_are_read_and_nothing_they_name_is_run() {
        let dir = repository();
        let work = dir.path().join("work");
        let opened: u64 = 4_000_000_000;
        // A stand-in for gpg that signs anything and, asked for anything
        // else — a check of a signature — leaves a mark that it ran. Its
        // status line follows a line break: older gits find it only there.
        // It reads what git hands it to sign first: one that exits before
        // git has written it fails git's write, which git reports as a
        // signature that failed.
        let marker = dir.path().join("gpg-ran");
        let gpg = dir.path().join("gpg.sh");
        std::fs::write(
            &gpg,
            format!(
                "#!/bin/sh\nfor arg; do case \"$arg\" in -bsau) \
                 cat >/dev/null; \
                 printf '\\n[GNUPG:] SIG_CREATED D 1 8 00 0 0\\n' >&2; \
                 printf -- '-----BEGIN PGP SIGNATURE-----\\n\\nZmFrZQ==\\n-----END PGP SIGNATURE-----\\n'; \
                 exit 0;; esac; done\ntouch '{}'\n",
                marker.display()
            ),
        )
        .expect("the script is written");
        std::fs::set_permissions(&gpg, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("the script is made runnable");
        run(
            &work,
            &["config", "gpg.program", &gpg.display().to_string()],
        );
        run(&work, &["config", "gpg.format", "openpgp"]);
        commit_at(&work, "fix: before it opened", opened - 60, false);
        commit_at(&work, "feat(tui): one", opened, true);
        commit_at(&work, "two\u{1f}and a separator", opened + 60, false);
        run(&work, &["config", "log.showSignature", "true"]);
        assert!(!marker.exists(), "signing is not checking");

        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(opened);
        let read = read(&work, ("work", at), &mut Counts::default()).expect("the repository reads");

        let subjects: Vec<&str> = read
            .commits
            .iter()
            .map(|commit| commit.subject.as_str())
            .collect();
        assert_eq!(subjects, ["two\u{1f}and a separator", "feat(tui): one"]);
        let times: Vec<Option<u64>> = read.commits.iter().map(|commit| commit.at).collect();
        assert_eq!(times, [Some(opened + 60), Some(opened)]);
        assert!(
            read.commits.iter().all(|commit| commit.hash.len() >= 7
                && commit.id.len() == 40
                && commit.id.starts_with(&commit.hash)
                && commit.hash.chars().all(|c| c.is_ascii_hexdigit())),
            "{:?}",
            read.commits
        );
        assert!(!marker.exists(), "the repository's gpg program ran");

        let later = SystemTime::UNIX_EPOCH + Duration::from_secs(opened + 3_600);
        let none = super::read(&work, ("work", later), &mut Counts::default()).expect("it reads");
        assert!(none.commits.is_empty(), "{:?}", none.commits);
    }

    /// Each commit is read as standing where the remote-tracking refs put it:
    /// on none, on a remote's branch, or on the branch the remote names its
    /// default — merged into it, unless that is the branch's own upstream,
    /// where it is only pushed and nothing is said to be merged into.
    #[test]
    fn each_commit_is_read_as_local_pushed_or_merged_by_the_remote_tracking_refs() {
        use niobe_tui::app::Standing;

        let dir = repository();
        let work = dir.path().join("work");
        let opened: u64 = 4_000_000_000;
        run(&work, &["remote", "set-head", "origin", "main"]);
        commit_at(&work, "landed", opened, false);
        run(&work, &["push", "origin", "main"]);
        commit_at(&work, "on main alone", opened + 60, false);
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(opened);
        let standing = |read: &Repo| -> Vec<(String, Standing)> {
            read.commits
                .iter()
                .map(|commit| (commit.subject.clone(), commit.standing))
                .collect()
        };

        let on_main = read(&work, ("work", at), &mut Counts::default()).expect("it reads");
        assert_eq!(
            standing(&on_main),
            [
                ("on main alone".to_owned(), Standing::Local),
                ("landed".to_owned(), Standing::Pushed),
            ]
        );
        assert_eq!(on_main.merged_into, None, "main is its own upstream");

        run(&work, &["checkout", "-b", "feature", "HEAD~1"]);
        commit_at(&work, "pushed", opened + 120, false);
        run(&work, &["push", "-u", "origin", "feature"]);
        commit_at(&work, "not yet", opened + 180, false);
        let on_feature = read(&work, ("work", at), &mut Counts::default()).expect("it reads");
        assert_eq!(
            standing(&on_feature),
            [
                ("not yet".to_owned(), Standing::Local),
                ("pushed".to_owned(), Standing::Pushed),
                ("landed".to_owned(), Standing::Merged),
            ]
        );
        assert_eq!(on_feature.merged_into.as_deref(), Some("origin/main"));
    }

    /// On a detached `HEAD` there is no upstream, and a commit on the branch
    /// `origin` names its default is merged into it.
    #[test]
    fn on_a_detached_head_a_commit_on_origins_default_is_merged() {
        use niobe_tui::app::Standing;

        let dir = repository();
        let work = dir.path().join("work");
        let opened: u64 = 4_000_000_000;
        run(&work, &["remote", "set-head", "origin", "main"]);
        commit_at(&work, "landed", opened, false);
        run(&work, &["push", "origin", "main"]);
        run(&work, &["checkout", "--detach"]);
        commit_at(&work, "detached", opened + 60, false);
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(opened);
        let read = read(&work, ("work", at), &mut Counts::default()).expect("it reads");
        let standing: Vec<Standing> = read.commits.iter().map(|c| c.standing).collect();
        assert_eq!(standing, [Standing::Local, Standing::Merged]);
        assert_eq!(read.merged_into.as_deref(), Some("origin/main"));
    }

    /// A remote is read as a GitHub repository only where it is on
    /// `github.com`, in any of the forms git takes its address in, and with
    /// an owner and name GitHub allows.
    #[test]
    fn only_a_remote_on_github_com_names_a_repository_to_ask() {
        for address in [
            "git@github.com:niobe-dev/niobe.git",
            "git@github.com:niobe-dev/niobe",
            "ssh://git@github.com/niobe-dev/niobe.git",
            "https://github.com/niobe-dev/niobe.git",
            "https://someone@GitHub.com/niobe-dev/niobe/",
        ] {
            assert_eq!(
                github_repository(address).as_deref(),
                Some("github.com/niobe-dev/niobe"),
                "{address}"
            );
        }
        for address in [
            "git@gitlab.com:niobe-dev/niobe.git",
            "https://github.com.example.com/a/b",
            "https://example.com/github.com/a/b",
            "git@github.com:a/b/c",
            "git@github.com:-x/b",
            "git@github.com:a/b --repo=evil",
            "git@github.com:a/..",
            "/srv/git/niobe.git",
            "",
        ] {
            assert_eq!(github_repository(address), None, "{address}");
        }
    }

    /// The branch's upstream names the repository on GitHub and the branch
    /// there to ask about, the remote's `insteadOf` applied; a branch with no
    /// upstream, or one pushed somewhere else, names none.
    #[test]
    fn the_upstream_names_the_github_repository_and_branch_to_ask_about() {
        let dir = repository();
        let work = dir.path().join("work");
        assert_eq!(upstream_on_github(&work, "main"), Ok(None), "not on GitHub");
        let origin = dir.path().join("origin").display().to_string();
        run(
            &work,
            &[
                "config",
                &format!("url.{origin}.insteadOf"),
                "git@github.com:o/n.git",
            ],
        );
        run(
            &work,
            &["remote", "set-url", "origin", "git@github.com:o/n.git"],
        );
        run(&work, &["push", "origin", "main:shipped"]);
        run(
            &work,
            &["branch", "--set-upstream-to=origin/shipped", "main"],
        );
        assert_eq!(
            upstream_on_github(&work, "main"),
            Ok(None),
            "insteadOf makes the address the local one"
        );
        run(
            &work,
            &["config", "--unset", &format!("url.{origin}.insteadOf")],
        );
        assert_eq!(
            upstream_on_github(&work, "main"),
            Ok(Some(("github.com/o/n".to_owned(), "shipped".to_owned())))
        );
        run(&work, &["checkout", "-b", "alone"]);
        assert_eq!(upstream_on_github(&work, "alone"), Ok(None));
    }

    /// With no remote at all, every commit is on this machine alone, and
    /// nothing names a branch to be merged into.
    #[test]
    fn with_no_remote_every_commit_is_local() {
        use niobe_tui::app::Standing;

        let dir = repository();
        let work = dir.path().join("work");
        run(&work, &["remote", "remove", "origin"]);
        let opened: u64 = 4_000_000_000;
        commit_at(&work, "here", opened, false);
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(opened);
        let read = read(&work, ("work", at), &mut Counts::default()).expect("it reads");
        assert_eq!(read.commits.len(), 1);
        assert_eq!(read.commits[0].standing, Standing::Local);
        assert_eq!(read.merged_into, None);
    }

    /// A commit opened from the pane is read whole — its author, its time,
    /// every line of its message and the lines each file it changed gained
    /// and lost, but not the change itself — with nothing the repository
    /// configures run to read it, and nothing but a commit's whole name taken
    /// as what to read.
    #[test]
    fn a_commit_is_read_whole_and_nothing_its_repository_names_is_run() {
        let dir = repository();
        let work = dir.path().join("work");
        let marker = dir.path().join("diff-ran");
        let differ = dir.path().join("differ.sh");
        std::fs::write(
            &differ,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .expect("the script is written");
        std::fs::set_permissions(&differ, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("the script is made runnable");
        let differ = differ.display().to_string();
        run(&work, &["config", "diff.external", &differ]);
        run(&work, &["config", "diff.shown.textconv", &differ]);
        std::fs::write(work.join(".gitattributes"), "*.txt diff=shown\n")
            .expect("the attributes are written");
        run(&work, &["add", ".gitattributes"]);
        commit_at(
            &work,
            "feat: say more\n\nThe body, which the pane leaves out.\nOn two lines.",
            4_000_000_000,
            false,
        );
        let id = run(&work, &["rev-parse", "HEAD"]);

        let read = show_commit(&work, id.trim()).expect("the commit reads");
        let person = Person {
            name: "A Test".to_owned(),
            email: "test@example.invalid".to_owned(),
        };
        assert_eq!(read.author, person);
        assert_eq!(read.committer, person);
        // 4,000,000,000 seconds is a Tuesday in 2096, in any language.
        assert!(read.authored.starts_with("Tue 2096-"), "{read:?}");
        assert!(read.committed.starts_with("Tue 2096-"), "{read:?}");
        assert_eq!(
            read.message.trim_end(),
            "feat: say more\n\nThe body, which the pane leaves out.\nOn two lines."
        );
        assert!(read.merged.is_empty(), "not a merge: {read:?}");
        // Three lines replaced by the message's four, and one added.
        let files: Vec<_> = read
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.added, file.removed))
            .collect();
        assert_eq!(
            files,
            [
                (".gitattributes", Some(1), Some(0)),
                ("kept.txt", Some(4), Some(3))
            ]
        );
        assert_eq!((read.message_cut, read.files_cut), (None, None));
        assert!(
            !read.message.contains("diff --git"),
            "no change is shown: {read:?}"
        );
        assert!(!marker.exists(), "the repository's diff program ran");

        for not_a_commit in ["", "--all", "HEAD", "HEAD~1", "abc..def", "-p"] {
            assert!(
                show_commit(&work, not_a_commit).is_err(),
                "{not_a_commit:?} is read"
            );
        }
        assert!(
            show_commit(&work, &"0".repeat(40)).is_err(),
            "no such commit"
        );
    }

    /// A merge names the commits it joined, by their short names, and its
    /// files are counted against the branch it was merged into.
    #[test]
    fn a_merge_names_the_commits_it_joined() {
        let dir = repository();
        let work = dir.path().join("work");
        let first = run(&work, &["rev-parse", "--short", "HEAD"]);
        run(&work, &["checkout", "-q", "-b", "side"]);
        std::fs::write(work.join("side.txt"), "s\n").expect("the file is written");
        run(&work, &["add", "side.txt"]);
        commit_at(&work, "side", 4_000_000_000, false);
        let side = run(&work, &["rev-parse", "--short", "HEAD"]);
        run(&work, &["checkout", "-q", "main"]);
        run(&work, &["merge", "--no-ff", "-q", "-m", "join", "side"]);
        let id = run(&work, &["rev-parse", "HEAD"]);

        let read = show_commit(&work, id.trim()).expect("the merge reads");

        assert_eq!(read.merged, [first.trim(), side.trim()]);
        let paths: Vec<_> = read.files.iter().map(|file| file.path.as_str()).collect();
        // What the side branch changed: `commit_at` writes its message into
        // `kept.txt` beside the file added.
        assert_eq!(paths, ["kept.txt", "side.txt"]);
    }

    /// Who made a commit and its message are read field by field, the
    /// message whole whatever it holds; a read cut off before the last field
    /// leaves what it did not reach empty rather than misplaced.
    #[test]
    fn a_commits_fields_are_read_in_their_places() {
        let read = about(
            "a1 b2\0Ann\0ann@x\0Mon 2026-01-05 09:00\0Bob\0bob@y\0Tue 2026-01-06 10:00\0subject\0with a nul\n",
        );
        assert_eq!(read.merged, ["a1", "b2"]);
        assert_eq!(read.author.name, "Ann");
        assert_eq!(read.committer.email, "bob@y");
        assert_eq!(read.committed, "Tue 2026-01-06 10:00");
        assert_eq!(read.message, "subject\0with a nul\n");

        let one_parent = about("a1\0Ann\0ann@x\0d\0Bob\0bob@y\0d\0m");
        assert!(one_parent.merged.is_empty());

        let cut = about("a1\0Ann\0ann@");
        assert_eq!(cut.author.email, "ann@");
        assert_eq!(
            (cut.committer.name.as_str(), cut.message.as_str()),
            ("", "")
        );
    }

    /// A commit's files are read a record each: a binary file, which git
    /// counts no lines in, has no counts rather than zeros, and a rename
    /// reads as where it went from and to.
    #[test]
    fn a_commits_files_are_read_with_the_lines_each_gained_and_lost() {
        let files: Vec<_> = working_tree(
            "120\t3\tsrc/long.rs\0-\t-\tlogo.png\0\
             0\t0\t\0old.rs\0new.rs\0",
        )
        .into_iter()
        .map(|file| (file.named(0).into_owned(), file.added, file.removed))
        .collect();
        assert_eq!(
            files,
            [
                ("src/long.rs".to_owned(), Some(120), Some(3)),
                ("logo.png".to_owned(), None, None),
                ("old.rs => new.rs".to_owned(), Some(0), Some(0)),
            ]
        );
    }

    /// A list of files read only in part keeps the records it read whole
    /// and none of the one it was cut off in.
    #[test]
    fn a_list_of_files_cut_off_keeps_only_its_whole_records() {
        let cut = concat!("1\t0\ta.rs\0", "2\t1\tb.r");
        assert_eq!(whole_records(cut, true), "1\t0\ta.rs\0");
        assert_eq!(whole_records(cut, false), cut);
        assert_eq!(whole_records("12\t3\tpart", true), "");
        let paths: Vec<String> = working_tree(whole_records(cut, true))
            .into_iter()
            .map(|file| file.path)
            .collect();
        assert_eq!(paths, ["a.rs"]);
    }

    /// A repository with one commit and an origin it has been pushed to, so
    /// that a read has an upstream to measure against.
    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let origin = dir.path().join("origin");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&origin).expect("the origin directory can be made");
        std::fs::create_dir_all(&work).expect("the work directory can be made");

        run(&origin, &["init", "--bare", "--initial-branch=main", "."]);
        run(&work, &["init", "--initial-branch=main", "."]);
        run(&work, &["config", "user.email", "test@example.invalid"]);
        run(&work, &["config", "user.name", "A Test"]);
        pin_the_config(&work);
        std::fs::write(work.join("kept.txt"), "a\nb\nc\n").expect("the file is written");
        run(&work, &["add", "kept.txt"]);
        run(&work, &["commit", "-m", "first"]);
        run(
            &work,
            &["remote", "add", "origin", &origin.display().to_string()],
        );
        run(&work, &["push", "-u", "origin", "main"]);
        dir
    }

    /// Sets, in the repository at `work`, the settings a developer's global
    /// git configuration would otherwise change the reads of: the repository
    /// is read the way niobe reads the operator's, with their configuration,
    /// and the repository's own file is what wins over it.
    fn pin_the_config(work: &Path) {
        for (key, value) in [
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
            ("status.showUntrackedFiles", "normal"),
            ("diff.renames", "true"),
        ] {
            run(work, &["config", key, value]);
        }
    }

    /// Runs `git` to set a test's repository up, with no configuration but
    /// the repository's own: a developer's `commit.gpgsign`, hooks or
    /// defaults would otherwise decide whether a commit here works. Returns
    /// what it printed.
    fn run(at: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .current_dir(at)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("git {args:?} did not run: {e}"));
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    #[test]
    fn a_working_tree_is_measured_from_the_repository_file_by_file() {
        let dir = repository();
        let work = dir.path().join("work");
        std::fs::write(work.join("kept.txt"), "a\nb\nc\nd\ne\n").expect("the file is written");

        let read = read(&work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");

        assert_eq!(read.branch.as_deref(), Some("main"));
        assert_eq!(read.ahead, Some(0));
        assert_eq!(read.behind, Some(0));
        assert_eq!(
            read.working,
            [WorkingFile {
                path: "kept.txt".to_owned(),
                was: None,
                added: Some(2),
                removed: Some(0),
                new: false,
            }]
        );
    }

    /// A file git does not track yet is in the working tree too: new, and
    /// counted as the lines it holds, which is what `git diff --numstat` says
    /// of it once it is added. One too large to read is new and not counted,
    /// and one the repository ignores is not listed.
    #[test]
    fn a_new_file_is_in_the_working_tree_counted_and_an_ignored_one_is_not() {
        let dir = repository();
        let work = dir.path().join("work");
        std::fs::write(work.join(".gitignore"), "*.log\n").expect("the file is written");
        run(&work, &["add", ".gitignore"]);
        run(&work, &["commit", "-m", "ignore logs"]);
        std::fs::write(work.join("kept.txt"), "a\nb\nc\nd\n").expect("the file is written");
        std::fs::create_dir_all(work.join("sub/dir")).expect("the directory can be made");
        std::fs::write(work.join("sub/dir/inner.txt"), "one\ntwo\nthree")
            .expect("the temporary directory is writable");
        std::fs::write(
            work.join("large.txt"),
            "x\n".repeat(niobe_config::read::LIMIT as usize),
        )
        .expect("the temporary directory is writable");
        std::fs::write(work.join("noise.log"), "ignored\n").expect("the file is written");

        let read = read(&work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");

        assert_eq!(
            read.working,
            [
                WorkingFile {
                    path: "kept.txt".to_owned(),
                    was: None,
                    added: Some(1),
                    removed: Some(0),
                    new: false,
                },
                WorkingFile {
                    path: "large.txt".to_owned(),
                    was: None,
                    added: None,
                    removed: Some(0),
                    new: true,
                },
                WorkingFile {
                    path: "sub/dir/inner.txt".to_owned(),
                    was: None,
                    added: Some(3),
                    removed: Some(0),
                    new: true,
                },
            ]
        );
    }

    #[test]
    fn a_new_file_git_would_call_binary_is_new_and_not_counted() {
        let counted = |bytes: &[u8]| lines_in(bytes).and_then(|l| l.counted(Diffed::ByContent));
        assert_eq!(counted(b"a\nb\n"), Some(2));
        assert_eq!(counted(b"a\nb"), Some(2));
        assert_eq!(counted(b""), Some(0));
        assert_eq!(counted(b"PNG\0\x01\x02\n"), None);
    }

    /// A new file is counted as `git diff --numstat` counts it once it is
    /// added, and that is decided by its `diff` attribute before its bytes:
    /// `binary` or `-diff` is no count whatever it holds, `diff` is a count
    /// though it holds a NUL, and a named driver is whatever the driver's
    /// `binary` setting says. The expected figures are git's own, read after
    /// the files are added with `--intent-to-add`.
    #[test]
    fn a_new_file_is_counted_as_its_diff_attribute_says_git_would_count_it() {
        let dir = repository();
        let work = dir.path().join("work");
        std::fs::write(
            work.join(".gitattributes"),
            "*.dat binary\n*.lock -diff\n*.bin diff\n*.on diff=on\n*.off diff=off\n",
        )
        .expect("the attributes are written");
        run(&work, &["add", ".gitattributes"]);
        run(&work, &["commit", "-m", "attributes"]);
        run(&work, &["config", "diff.on.binary", "true"]);
        run(&work, &["config", "diff.off.binary", "false"]);
        for (name, contents) in [
            ("image.dat", "one\ntwo\nthree\n"),
            ("deps.lock", "one\ntwo\n"),
            ("nul.bin", "a\0b\nc\n"),
            ("driven.on", "one\n"),
            ("driven.off", "a\0b\n"),
            ("plain.txt", "one\ntwo\n"),
        ] {
            std::fs::write(work.join(name), contents).expect("the file is written");
        }

        let read = read(&work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");
        let ours: Vec<(String, Option<u64>)> = read
            .working
            .iter()
            .map(|file| (file.path.clone(), file.added))
            .collect();

        run(&work, &["add", "--intent-to-add", "."]);
        let numstat = std::process::Command::new("git")
            .args(["diff", "--numstat", "HEAD", "--"])
            .current_dir(&work)
            .output()
            .expect("git diff runs");
        let mut gits: Vec<(String, Option<u64>)> = String::from_utf8_lossy(&numstat.stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(3, '\t');
                let added = fields.next()?.parse().ok();
                let _removed = fields.next()?;
                Some((fields.next()?.to_owned(), added))
            })
            .collect();
        gits.sort();

        assert_eq!(
            gits,
            [
                ("deps.lock".to_owned(), None),
                ("driven.off".to_owned(), Some(1)),
                ("driven.on".to_owned(), None),
                ("image.dat".to_owned(), None),
                ("nul.bin".to_owned(), Some(2)),
                ("plain.txt".to_owned(), Some(2)),
            ],
            "git itself counts these files this way"
        );
        assert_eq!(ours, gits);
    }

    #[test]
    fn a_path_check_attr_prints_with_spaces_and_line_breaks_is_read_whole() {
        let printed = "a b\nc.dat\0diff\0unset\0plain\0diff\0unspecified\0";

        assert_eq!(
            check_attr(printed),
            [
                ("a b\nc.dat".to_owned(), "unset".to_owned()),
                ("plain".to_owned(), "unspecified".to_owned()),
            ]
        );
    }

    /// Writes `contents` to `path` and stamps it as last modified `at`, so
    /// that two writes of the same size can leave a file looking untouched.
    fn write_as_of(path: &Path, contents: &str, at: SystemTime) {
        std::fs::write(path, contents).expect("the file is written");
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(at))
            .expect("the file's modification time can be set");
    }

    /// The lines a read counts in the new file at `path`.
    fn counted(read: &Repo, path: &str) -> Option<u64> {
        read.working
            .iter()
            .find(|file| file.path == path)
            .and_then(|file| file.added)
    }

    #[test]
    fn a_new_file_unchanged_since_the_last_read_is_not_opened_again() {
        let dir = repository();
        let work = dir.path().join("work");
        let then = SystemTime::now() - Duration::from_secs(60);
        write_as_of(&work.join("new.txt"), "abcde\n", then);
        let mut counts = Counts::default();
        let first =
            read(&work, ("work", SystemTime::now()), &mut counts).expect("the repository reads");
        assert_eq!(counted(&first, "new.txt"), Some(1));

        // The same size and the same modification time: what a file that was
        // not touched looks like without opening it.
        write_as_of(&work.join("new.txt"), "a\nb\nc\n", then);
        let again =
            read(&work, ("work", SystemTime::now()), &mut counts).expect("the repository reads");

        assert_eq!(
            counted(&again, "new.txt"),
            Some(1),
            "a file that looked untouched was opened and counted again"
        );
    }

    #[test]
    fn a_new_file_that_changed_since_the_last_read_is_counted_again() {
        let dir = repository();
        let work = dir.path().join("work");
        let then = SystemTime::now() - Duration::from_secs(60);
        write_as_of(&work.join("new.txt"), "a\n", then);
        let mut counts = Counts::default();
        read(&work, ("work", SystemTime::now()), &mut counts).expect("the repository reads");

        write_as_of(&work.join("new.txt"), "a\nb\nc\n", then);
        let again =
            read(&work, ("work", SystemTime::now()), &mut counts).expect("the repository reads");

        assert_eq!(counted(&again, "new.txt"), Some(3));
    }

    /// A filesystem that keeps modification times to the second, or two, can
    /// give a file written twice within that time the same stamp both times,
    /// so a file modified that recently is counted again on the next read.
    #[test]
    fn a_new_file_written_just_before_a_read_is_counted_again_on_the_next() {
        let dir = repository();
        let work = dir.path().join("work");
        // Stamped ahead of the clock rather than at it: a read that starts
        // more than SETTLED after a stamp taken here, as it can on a loaded
        // machine, would otherwise find the file already settled.
        let recent = SystemTime::now() + Duration::from_secs(60);
        write_as_of(&work.join("new.txt"), "abcde\n", recent);
        let mut counts = Counts::default();
        read(&work, ("work", SystemTime::now()), &mut counts).expect("the repository reads");

        write_as_of(&work.join("new.txt"), "a\nb\nc\n", recent);
        let again =
            read(&work, ("work", SystemTime::now()), &mut counts).expect("the repository reads");

        assert_eq!(counted(&again, "new.txt"), Some(3));
    }

    #[test]
    fn a_new_file_that_is_gone_is_not_remembered() {
        let dir = repository();
        let work = dir.path().join("work");
        let then = SystemTime::now() - Duration::from_secs(60);
        write_as_of(&work.join("gone.txt"), "a\n", then);
        write_as_of(&work.join("kept.new"), "a\n", then);
        let mut counts = Counts::default();
        read(&work, ("work", SystemTime::now()), &mut counts).expect("the repository reads");

        std::fs::remove_file(work.join("gone.txt")).expect("the file is removed");
        read(&work, ("work", SystemTime::now()), &mut counts).expect("the repository reads");

        assert_eq!(counts.paths(), ["kept.new"]);
    }

    #[test]
    fn a_read_lists_the_files_in_the_repository_that_git_does_not_ignore() {
        let dir = repository();
        let work = dir.path().join("work");
        let docs = work.join("docs");
        std::fs::create_dir_all(&docs).expect("the directory can be made");
        std::fs::write(docs.join("guide.md"), "new\n").expect("the file is written");
        std::fs::write(work.join("scratch.log"), "noise\n").expect("the file is written");
        std::fs::write(work.join(".gitignore"), "*.log\n").expect("the file is written");

        let whole = read(&work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");

        assert_eq!(
            whole.files,
            [".gitignore", "docs/guide.md", "kept.txt"],
            "committed and new files, and not the ignored one"
        );
    }

    #[test]
    fn a_repository_with_no_commits_reads_without_failing() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        run(dir.path(), &["init", "--initial-branch=main", "."]);
        std::fs::write(dir.path().join("new.txt"), "a\n").expect("the file is written");

        let read = read(
            dir.path(),
            ("work", SystemTime::now()),
            &mut Counts::default(),
        )
        .expect("the repository reads");

        assert_eq!(read.branch.as_deref(), Some("main"));
        assert_eq!(
            read.working,
            [WorkingFile {
                path: "new.txt".to_owned(),
                was: None,
                added: Some(1),
                removed: Some(0),
                new: true,
            }],
            "with nothing committed, every file in the tree is new"
        );
    }

    /// `notes.txt` committed as a b c d e f g; then `b` rewritten as `B`,
    /// `x` put after `d`, and `g` taken out. `git diff -U0` prints
    /// `@@ -2 +2 @@` (-b +B), `@@ -4,0 +5 @@` (+x) and `@@ -7 +7,0 @@` (-g):
    /// line 2 is B, line 5 is x, and the line after the new line 7 — the
    /// file's end, 8 — has lines removed above it.
    #[test]
    fn the_lines_a_file_holds_that_its_last_commit_does_not_are_read_as_git_diffs_them() {
        use niobe_core::diff::{Mark, line_hash};

        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let work = dir.path();
        run(work, &["init", "--initial-branch=main", "."]);
        run(work, &["config", "user.email", "test@example.invalid"]);
        run(work, &["config", "user.name", "A Test"]);
        pin_the_config(work);
        std::fs::write(work.join("notes.txt"), "a\nb\nc\nd\ne\nf\ng\n").expect("written");
        run(work, &["add", "notes.txt"]);
        run(work, &["commit", "-m", "first"]);
        assert_eq!(
            head_marks(work, "notes.txt"),
            Ok(Vec::new()),
            "as committed"
        );

        std::fs::write(work.join("notes.txt"), "a\nB\nc\nd\nx\ne\nf\n").expect("written");
        assert_eq!(
            head_marks(work, "notes.txt"),
            Ok(vec![
                Mark::Added {
                    start: 2,
                    lines: vec![line_hash("B")],
                },
                Mark::Added {
                    start: 5,
                    lines: vec![line_hash("x")],
                },
                Mark::RemovedAbove(8),
            ])
        );
        assert!(
            head_marks(work, ":(glob)*").is_ok_and(|marks| marks.is_empty()),
            "a path is a path, never a pattern"
        );
        assert!(head_marks(work, "../outside").is_err());
    }

    /// `notes.txt` committed as a b c d e f g, then rewritten as the test
    /// above rewrites it. `git diff -U3` prints it as one hunk,
    /// `@@ -1,7 +1,7 @@`: a, -b, +B, c, d, +x, e, f, -g.
    #[test]
    fn a_tracked_files_change_is_read_as_git_diff_prints_its_hunks() {
        use niobe_core::diff::{Hunk, Line};

        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let work = dir.path();
        committed(work, &[("notes.txt", b"a\nb\nc\nd\ne\nf\ng\n")]);
        std::fs::write(work.join("notes.txt"), "a\nB\nc\nd\nx\ne\nf\n").expect("written");
        let context = |text: &str| Line::Context(text.to_owned());
        let expected = Hunk::checked(
            1,
            7,
            1,
            7,
            vec![
                context("a"),
                Line::Removed("b".to_owned()),
                Line::Added("B".to_owned()),
                context("c"),
                context("d"),
                Line::Added("x".to_owned()),
                context("e"),
                context("f"),
                Line::Removed("g".to_owned()),
            ],
        )
        .expect("the lines agree with the header");
        let file = |path: &str| WorkingFile {
            path: path.to_owned(),
            new: false,
            ..WorkingFile::default()
        };
        assert_eq!(
            show_change(work, &file("notes.txt")),
            Ok(ChangeRead::Lines {
                hunks: vec![expected],
                cut: None
            })
        );
        assert!(
            show_change(work, &file(":(glob)*")).is_err(),
            "a path is a path, never a pattern: it names no file git shows a \
             change to, which is not the same as a file with no line changed"
        );
        for path in ["../outside", "/etc/hosts", ""] {
            assert!(show_change(work, &file(path)).is_err(), "{path:?}");
        }
    }

    #[test]
    fn a_blank_context_line_is_read_where_the_config_prints_it_empty() {
        use niobe_core::diff::{Hunk, Line};

        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let work = dir.path();
        committed(work, &[("notes.txt", b"a\n\nb\nc\n")]);
        run(work, &["config", "diff.suppressBlankEmpty", "true"]);
        std::fs::write(work.join("notes.txt"), "a\n\nB\nc\n").expect("written");
        let context = |text: &str| Line::Context(text.to_owned());
        let expected = Hunk::checked(
            1,
            4,
            1,
            4,
            vec![
                context("a"),
                context(""),
                Line::Removed("b".to_owned()),
                Line::Added("B".to_owned()),
                context("c"),
            ],
        )
        .expect("the lines agree with the header");
        let file = WorkingFile {
            path: "notes.txt".to_owned(),
            new: false,
            ..WorkingFile::default()
        };
        assert_eq!(
            show_change(work, &file),
            Ok(ChangeRead::Lines {
                hunks: vec![expected],
                cut: None
            })
        );
    }

    #[test]
    fn a_file_whose_name_holds_an_arrow_is_read_as_itself_alone() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let work = dir.path();
        committed(
            work,
            &[
                ("x => y.txt", b"one\n"),
                ("x", b"one\n"),
                ("y.txt", b"one\n"),
            ],
        );
        for path in ["x => y.txt", "x", "y.txt"] {
            std::fs::write(work.join(path), format!("{path}\n")).expect("written");
        }
        let read = show_change(
            work,
            &WorkingFile {
                path: "x => y.txt".to_owned(),
                ..WorkingFile::default()
            },
        );
        let Ok(ChangeRead::Lines { hunks, cut: None }) = read else {
            panic!("a change reads as lines: {read:?}");
        };
        let added: Vec<&str> = hunks
            .iter()
            .flat_map(niobe_core::diff::Hunk::lines)
            .filter(|line| matches!(line, niobe_core::diff::Line::Added(_)))
            .map(niobe_core::diff::Line::text)
            .collect();
        assert_eq!(added, ["x => y.txt"], "no other file's change is read");
    }

    #[test]
    fn a_renamed_file_is_read_as_git_pairs_its_two_paths() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let work = dir.path();
        committed(work, &[("old.txt", b"one\ntwo\nthree\nfour\n")]);
        run(work, &["mv", "old.txt", "new.txt"]);
        std::fs::write(work.join("new.txt"), "one\ntwo\nthree\nfour\nfive\n").expect("written");
        let read = show_change(
            work,
            &WorkingFile {
                path: "new.txt".to_owned(),
                was: Some("old.txt".to_owned()),
                ..WorkingFile::default()
            },
        );
        let Ok(ChangeRead::Lines { hunks, cut: None }) = read else {
            panic!("a rename reads as lines: {read:?}");
        };
        let added: Vec<&str> = hunks
            .iter()
            .flat_map(niobe_core::diff::Hunk::lines)
            .filter(|line| matches!(line, niobe_core::diff::Line::Added(_)))
            .map(niobe_core::diff::Line::text)
            .collect();
        assert_eq!(added, ["five"], "the rename is paired, not a file added");
    }

    #[test]
    fn a_new_file_reads_as_every_line_added_and_a_binary_one_as_binary() {
        use niobe_core::diff::Hunk;

        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let work = dir.path();
        committed(work, &[("bin.dat", b"a\0b"), ("kept.txt", b"kept\n")]);
        std::fs::write(work.join("bin.dat"), b"a\0c").expect("written");
        std::fs::write(work.join("fresh.txt"), "one\ntwo").expect("written");
        std::fs::write(work.join("fresh.dat"), b"\0\x01").expect("written");
        let file = |path: &str, new: bool| WorkingFile {
            path: path.to_owned(),
            new,
            ..WorkingFile::default()
        };
        assert_eq!(
            show_change(work, &file("fresh.txt", true)),
            Ok(ChangeRead::Lines {
                hunks: Hunk::created("one\ntwo").into_iter().collect(),
                cut: None
            })
        );
        assert_eq!(
            show_change(work, &file("fresh.dat", true)),
            Ok(ChangeRead::Binary)
        );
        assert_eq!(
            show_change(work, &file("bin.dat", false)),
            Ok(ChangeRead::Binary)
        );
        assert!(show_change(work, &file("gone.txt", true)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_new_file_that_is_a_fifo_or_behind_a_link_is_refused_without_waiting() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let work = dir.path();
        committed(work, &[("kept.txt", b"kept\n")]);
        let made = Command::new("mkfifo")
            .arg(work.join("pipe"))
            .status()
            .expect("mkfifo runs");
        assert!(made.success());
        let outside = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::write(outside.path().join("secret.txt"), "secret\n").expect("written");
        std::os::unix::fs::symlink(outside.path(), work.join("linked")).expect("linked");
        let new = |path: &str| WorkingFile {
            path: path.to_owned(),
            new: true,
            ..WorkingFile::default()
        };
        assert!(show_change(work, &new("pipe")).is_err());
        assert!(show_change(work, &new("linked/secret.txt")).is_err());
    }

    /// A repository at `work` with `files` committed in it.
    fn committed(work: &Path, files: &[(&str, &[u8])]) {
        run(work, &["init", "--initial-branch=main", "."]);
        run(work, &["config", "user.email", "test@example.invalid"]);
        run(work, &["config", "user.name", "A Test"]);
        pin_the_config(work);
        for (path, bytes) in files {
            std::fs::write(work.join(path), bytes).expect("written");
            run(work, &["add", path]);
        }
        run(work, &["commit", "-m", "first"]);
    }

    #[test]
    fn a_cut_read_leaves_out_the_hunk_it_ended_in_and_says_so() {
        let printed = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n\\ No newline at end of file\n@@ -9,3 +9,3 @@\n c\n-d\n";
        let ChangeRead::Lines { hunks, cut } = change_of_diff(printed, true) else {
            panic!("a text diff reads as lines");
        };
        assert_eq!(hunks.len(), 1, "the hunk cut off is left out");
        assert_eq!(cut, Some(SHOWN_BYTES));
        assert_eq!(
            hunk_header("-3,4 +3 @@ fn main()").map(|reading| (reading.old, reading.new)),
            Some(((3, 4), (3, 1))),
            "a side one line long has no length written"
        );
        assert_eq!(hunk_header("garbage"), None);
    }

    /// A last line that gains a line break, and a line after it: git says
    /// the old side had none in the middle of the hunk, `-a`, `\ …`, `+a`,
    /// `+b`, and the hunk goes on past it.
    #[test]
    fn a_missing_line_break_said_mid_hunk_leaves_the_hunk_whole() {
        let printed = "@@ -1 +1,2 @@\n-a\n\\ No newline at end of file\n+a\n+b\n";
        let ChangeRead::Lines { hunks, cut: None } = change_of_diff(printed, false) else {
            panic!("a text diff reads as lines, whole");
        };
        let lines: Vec<&str> = hunks
            .iter()
            .flat_map(niobe_core::diff::Hunk::lines)
            .map(niobe_core::diff::Line::text)
            .collect();
        assert_eq!(lines, ["a", "a", "b"]);

        let crlf = "@@ -1 +1 @@\r\n-a\r\n+b\r\n";
        let ChangeRead::Lines { hunks, .. } = change_of_diff(crlf, false) else {
            panic!("a text diff reads as lines");
        };
        let lines: Vec<&str> = hunks
            .iter()
            .flat_map(niobe_core::diff::Hunk::lines)
            .map(niobe_core::diff::Line::text)
            .collect();
        assert_eq!(lines, ["a", "b"], "a line's \\r\\n ending is not its text");
    }

    #[test]
    fn a_search_finds_every_line_of_tracked_and_new_files_by_the_literal_rule() {
        let search = |work: &Path, query: &str| search(work, query, &|| false);
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let work = dir.path();
        run(work, &["init", "--initial-branch=main", "."]);
        pin_the_config(work);
        std::fs::write(work.join("a.txt"), "alpha\nBeta beta\nÉté\n").expect("written");
        std::fs::write(work.join("b c.txt"), "beta.*\n").expect("written");
        std::fs::write(work.join(".gitignore"), "ignored.txt\n").expect("written");
        std::fs::write(work.join("ignored.txt"), "beta\n").expect("written");
        std::fs::write(work.join("bin.dat"), b"beta\0\xff").expect("written");
        run(work, &["add", "a.txt"]);

        let (found, cut) = search(work, "beta").expect("searched");
        assert_eq!(
            found,
            [
                ("a.txt".to_owned(), 2, "Beta beta".to_owned()),
                ("b c.txt".to_owned(), 1, "beta.*".to_owned()),
            ],
            "a new file is searched, an ignored one and a binary one are not"
        );
        assert!(!cut);
        let (exact, _) = search(work, "Beta").expect("searched");
        assert_eq!(exact.len(), 1, "a capital makes case count");
        let (literal, _) = search(work, ".*").expect("searched");
        assert_eq!(
            literal,
            [("b c.txt".to_owned(), 1, "beta.*".to_owned())],
            "never a pattern"
        );
        let (folded, _) = search(work, "été").expect("searched");
        assert_eq!(folded, [], "only ASCII letters' case is ignored");
        assert_eq!(
            search(work, "-e"),
            Ok((Vec::new(), false)),
            "never an option"
        );
        assert_eq!(search(work, "nowhere"), Ok((Vec::new(), false)));
        assert!(search(work, "").is_err());
    }

    /// `git grep -z` ends a path with a NUL and nothing else: a tracked name
    /// holding a newline is one path, and a line found in it is never put
    /// down to another file of the repository, which a replace would then
    /// write.
    #[cfg(unix)]
    #[test]
    fn a_tracked_name_holding_a_newline_is_found_as_itself_and_names_no_other_file() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let work = dir.path();
        run(work, &["init", "--initial-branch=main", "."]);
        pin_the_config(work);
        std::fs::create_dir_all(work.join(".claude")).expect("made");
        std::fs::write(work.join(".claude/settings.json"), "{}\n").expect("written");
        let forged = "a\n.claude/settings.json";
        std::fs::create_dir_all(work.join("a\n.claude")).expect("made");
        std::fs::write(work.join(forged), "{\"needle\": 1}\n").expect("written");
        run(work, &["add", "--", ".claude", "a\n.claude"]);

        let found = search(work, "needle", &|| false).expect("searched");

        assert_eq!(
            found,
            (
                vec![(forged.to_owned(), 1, "{\"needle\": 1}".to_owned())],
                false
            )
        );
    }

    /// A search on a huge tree runs for as long as git takes: one a newer
    /// search has superseded ends its git, rather than leave it running
    /// beside the next, however many are asked for in a row. The stand-in
    /// never ends by itself, so an answer at all is its end.
    #[test]
    fn a_superseded_search_ends_the_git_still_running() {
        let wanted = std::sync::Arc::new(());
        let held = std::sync::Arc::downgrade(&wanted);
        let (answered, answer) = channel();
        std::thread::spawn(move || {
            let mut stand_in = Command::new("sh");
            stand_in
                .args(["-c", "printf found; exec sleep 600"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let superseded = || held.strong_count() == 0;
            let _ = answered.send(bounded_unless(stand_in, &["grep"], &superseded));
        });
        assert!(
            answer.recv_timeout(Duration::from_millis(300)).is_err(),
            "a search still wanted is waited on"
        );

        drop(wanted);

        let ended = answer
            .recv_timeout(Duration::from_secs(20))
            .expect("the superseded search's git is ended");
        assert!(ended.is_err(), "nothing of it is answered: {ended:?}");
    }

    /// A read says which commit it counted the tree against, so that two
    /// reads either side of a commit are not compared as though one were.
    #[test]
    fn a_read_names_the_commit_its_counts_are_against() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let work = dir.path();
        run(work, &["init", "--initial-branch=main", "."]);
        run(work, &["config", "user.email", "test@example.invalid"]);
        run(work, &["config", "user.name", "A Test"]);
        pin_the_config(work);
        std::fs::write(work.join("new.txt"), "a\n").expect("the file is written");
        let unborn = read(work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");

        run(work, &["add", "new.txt"]);
        run(work, &["commit", "-m", "first"]);
        let committed = read(work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");

        let out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(work)
            .output()
            .expect("git runs");
        let head = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        assert_eq!(unborn.head, None, "nothing was committed yet");
        assert_eq!(committed.head, Some(head));
        assert!(committed.working.is_empty(), "{:?}", committed.working);
    }

    /// A file named `HEAD` is a file like any other, and not a reason the
    /// tree cannot be read.
    #[test]
    fn a_file_named_head_leaves_the_working_tree_readable() {
        let dir = repository();
        let work = dir.path().join("work");
        std::fs::write(work.join("HEAD"), "not a commit\n").expect("the file is written");
        std::fs::write(work.join("kept.txt"), "a\nb\nc\nd\n").expect("the file is written");

        let read = read(&work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");

        assert_eq!(
            read.working,
            [
                WorkingFile {
                    path: "HEAD".to_owned(),
                    was: None,
                    added: Some(1),
                    removed: Some(0),
                    new: true,
                },
                WorkingFile {
                    path: "kept.txt".to_owned(),
                    was: None,
                    added: Some(1),
                    removed: Some(0),
                    new: false,
                },
            ]
        );
    }

    /// A rename is the pane's one row, by the path it has now and the one it
    /// had, and two files to a caller asking which are uncommitted: neither
    /// path is the other's.
    #[test]
    fn a_file_renamed_and_not_committed_is_uncommitted_under_both_its_paths() {
        let dir = repository();
        let work = dir.path().join("work");
        run(&work, &["mv", "kept.txt", "moved.txt"]);
        std::fs::write(work.join("loose.txt"), "x\n").expect("the file is written");

        let pane = read(&work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");
        let paths: Vec<(String, Option<String>)> = pane
            .working
            .into_iter()
            .map(|file| (file.path, file.was))
            .collect();
        assert_eq!(
            paths,
            [
                ("loose.txt".to_owned(), None),
                ("moved.txt".to_owned(), Some("kept.txt".to_owned())),
            ]
        );

        assert_eq!(
            uncommitted(&work).expect("the repository reads"),
            ["kept.txt", "moved.txt", "loose.txt"]
        );
    }

    /// A file staged before the first commit is as uncommitted as one never
    /// added, and is counted against nothing: every line the working tree
    /// holds of it, whether the lines were staged or not.
    #[test]
    fn a_file_staged_before_the_first_commit_is_new_and_counted_whole() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        run(dir.path(), &["init", "--initial-branch=main", "."]);
        std::fs::write(dir.path().join("staged.txt"), "a\nb\nc\n").expect("the file is written");
        run(dir.path(), &["add", "staged.txt"]);
        std::fs::write(dir.path().join("staged.txt"), "a\nb\nc\nd\n").expect("the file is written");
        std::fs::write(dir.path().join("untracked.txt"), "x\n").expect("the file is written");

        let read = read(
            dir.path(),
            ("work", SystemTime::now()),
            &mut Counts::default(),
        )
        .expect("the repository reads");

        assert_eq!(
            read.working,
            [
                WorkingFile {
                    path: "staged.txt".to_owned(),
                    was: None,
                    added: Some(4),
                    removed: Some(0),
                    new: true,
                },
                WorkingFile {
                    path: "untracked.txt".to_owned(),
                    was: None,
                    added: Some(1),
                    removed: Some(0),
                    new: true,
                },
            ]
        );
    }

    #[test]
    fn a_directory_that_is_not_a_repository_is_a_failed_read_and_not_a_panic() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        let failed = read(
            dir.path(),
            ("work", SystemTime::now()),
            &mut Counts::default(),
        )
        .expect_err("there is no repository");

        assert!(failed.starts_with("git status"), "{failed}");
    }

    #[test]
    fn a_watch_hands_over_the_repository_it_is_started_in() {
        let dir = repository();
        let work = dir.path().join("work");
        std::fs::write(work.join("kept.txt"), "a\nb\nc\nd\n").expect("the file is written");

        let mut watching = watch(&work, SystemTime::now(), false, None);
        // Reading the repository starts `git` more than once; with three
        // copies of this binary running at once the slowest read measured came
        // back in 7.25 s, and one that never comes waits the same either way.
        let read = within(&mut watching, Duration::from_secs(60)).expect("a read comes back");

        assert_eq!(read.name, "work");
        assert_eq!(read.branch.as_deref(), Some("main"));
        assert_eq!(read.working.len(), 1);
    }

    /// A watch started for a session that began earlier — one resumed —
    /// lists the commits made since that session began, not only those made
    /// since this shell opened on it.
    #[test]
    fn a_watch_lists_the_commits_made_since_the_session_it_watches_for_began() {
        let dir = repository();
        let work = dir.path().join("work");
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("the clock is past the epoch")
            .as_secs();
        commit_at(&work, "before the session", now - 7_200, false);
        commit_at(&work, "while it ran", now - 1_800, false);
        let began = SystemTime::UNIX_EPOCH + Duration::from_secs(now - 3_600);

        let mut watching = watch(&work, began, false, None);
        let read = within(&mut watching, Duration::from_secs(60)).expect("a read comes back");

        let subjects: Vec<&str> = read
            .commits
            .iter()
            .map(|commit| commit.subject.as_str())
            .collect();
        assert_eq!(subjects, ["while it ran"]);
    }

    /// On a busy machine a read spends most of its time waiting for a
    /// processor, which costs the operator's build nothing: a file made there
    /// is listed as soon as on an idle one.
    #[test]
    fn a_read_is_paid_for_by_the_processor_it_used_and_not_by_how_long_it_waited() {
        let ms = Duration::from_millis;
        let idle = |wall, cpu| idle_after(cost_of(wall, cpu));
        assert_eq!(idle(ms(450), Some(ms(60))), REFRESH);
        assert_eq!(
            idle(ms(3_000), Some(ms(1_000))),
            ms(20_000),
            "a tree that is dear to read is read seldom"
        );
        assert_eq!(
            idle(ms(300), Some(ms(5_000))),
            ms(6_000),
            "what else the process ran meanwhile is not the read's"
        );
        assert_eq!(idle(ms(300), None), ms(6_000), "nobody could say");
    }

    /// A read asked for is not held until the idle wait is over, and one asked
    /// for straight after another is held for that one's cost three times over,
    /// taking in everything asked meanwhile.
    #[test]
    fn a_read_asked_for_waits_for_the_last_ones_cost_and_not_for_the_idle_wait() {
        let (nudge, nudged) = channel();
        let cost = Duration::from_millis(100);
        for _ in 0..3 {
            nudge.send(()).expect("the other end is held");
        }

        let asked = Instant::now();
        assert!(wait_for_next(&nudged, cost), "there is another read");

        let waited = asked.elapsed();
        assert!(waited >= cost * ASKED_SHARE, "{waited:?}");
        assert!(waited < idle_after(cost), "{waited:?}");
        assert!(nudged.try_recv().is_err(), "one read answers all three");

        drop(nudge);
        assert!(!wait_for_next(&nudged, cost), "the session is over");
    }

    #[test]
    fn a_file_made_after_the_first_read_is_listed_by_a_later_one() {
        let dir = repository();
        let work = dir.path().join("work");
        let made = "made.txt".to_owned();
        let mut watching = watch(&work, SystemTime::now(), false, None);
        let first = within(&mut watching, Duration::from_secs(60)).expect("a read comes back");
        assert!(!first.files.contains(&made));

        std::fs::write(work.join(&made), "x\n").expect("the file is written");

        let next = within(&mut watching, Duration::from_secs(60)).expect("another read comes");
        assert!(next.files.contains(&made), "{next:?}");
    }

    #[test]
    fn a_watch_on_a_directory_that_is_not_a_repository_hands_over_nothing() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        let mut watching = watch(dir.path(), SystemTime::now(), false, None);

        assert_eq!(
            within(&mut watching, Duration::from_secs(1)),
            None,
            "an emptied pane and a failed read must not look the same"
        );
    }

    #[test]
    fn a_linked_worktree_reads_its_own_branch_and_its_own_working_tree() {
        let dir = repository();
        let work = dir.path().join("work");
        let checkout = dir.path().join("wt");
        run(
            &work,
            &[
                "worktree",
                "add",
                "-b",
                "side",
                &checkout.display().to_string(),
            ],
        );
        std::fs::write(checkout.join("kept.txt"), "a\n").expect("the file is written");

        let read = read(&checkout, ("wt", SystemTime::now()), &mut Counts::default())
            .expect("the worktree reads");

        assert_eq!(read.branch.as_deref(), Some("side"));
        assert_eq!(read.ahead, None, "a branch made here has no upstream yet");
        assert_eq!(read.working.len(), 1);
        assert_eq!(read.working[0].removed, Some(2));
    }

    #[test]
    fn a_detached_head_is_read_as_the_commit_it_is_sitting_on() {
        let dir = repository();
        let work = dir.path().join("work");
        let head = git(&work, &["rev-parse", "HEAD"]).expect("the repository has a commit");
        let head = head.trim();
        run(&work, &["checkout", "--detach", head]);

        let read = read(&work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("a detached head reads");

        assert_eq!(read.branch.as_deref(), Some(&head[..7]));
        assert_eq!(read.ahead, None, "a commit has no upstream");
        assert!(read.working.is_empty());
    }

    /// How many ticks of the event loop are timed against one frame's budget.
    /// The loop asks the watch once a tick and ten times a second; a hundred
    /// is ten seconds of an idle session, and several seconds of a busy one.
    const TICKS: usize = 100;

    /// Two seconds. Asking without waiting costs microseconds a time, and a
    /// look that waited for a read would cost tens of milliseconds each —
    /// seconds over [`TICKS`] — so this bound still tells the two apart, with
    /// room for a debug build sharing its cores with the tests around it,
    /// where a bound of one frame's worth, and then a quarter second, did not.
    const FRAME: Duration = Duration::from_secs(2);

    /// A read of this workspace takes tens of milliseconds — several frames —
    /// so the loop can never be the thing doing it. A hundred ticks' worth of
    /// asking has to come in far under what a single read costs, while a read
    /// of a real repository is going on behind them.
    #[test]
    fn asking_what_the_repository_looks_like_never_waits_for_the_answer() {
        let mut watching = watch(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            SystemTime::now(),
            false,
            None,
        );

        let began = Instant::now();
        for _ in 0..TICKS {
            let _ = watching.look();
        }
        let spent = began.elapsed();

        assert!(
            spent < FRAME,
            "{TICKS} ticks spent {spent:?} asking, over the {FRAME:?} they may"
        );
    }

    /// Asks a watch until it has something or `patience` runs out, the way the
    /// event loop asks it once a tick.
    fn within(watching: &mut Watcher, patience: Duration) -> Option<Repo> {
        let until = Instant::now() + patience;
        while Instant::now() < until {
            if let Some(read) = watching.look() {
                return Some(read);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    /// Writes a script under `dir` that leaves `<name>-ran` beside it when
    /// anything runs it, and hands back the script and that marker. It passes
    /// what it is given through, so a git that did run it reads on unharmed.
    #[cfg(unix)]
    fn marking(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join(format!("{name}.sh"));
        let marker = dir.join(format!("{name}-ran"));
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\nexec cat \"$@\"\n", marker.display()),
        )
        .expect("the script is written");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("the script is made executable");
        (script, marker)
    }

    /// Asserts that none of `markers` was left, naming the first that was.
    fn none_ran(markers: &[PathBuf]) {
        for marker in markers {
            assert!(!marker.exists(), "a read ran {}", marker.display());
        }
    }

    /// Every file here is rewritten to the size it was committed at, so git
    /// cannot tell from the size alone that it changed and has to read it,
    /// which is where a filter or a converter would run.
    #[cfg(unix)]
    #[test]
    fn a_read_runs_no_command_the_repositorys_own_config_names() {
        let dir = repository();
        let work = dir.path().join("work");
        let (monitor, monitored) = marking(dir.path(), "monitor");
        let (clean, cleaned) = marking(dir.path(), "clean");
        let (process, processed) = marking(dir.path(), "process");
        let (textconv, converted) = marking(dir.path(), "textconv");
        let (external, diffed) = marking(dir.path(), "external");
        for name in ["cleaned.txt", "processed.txt", "converted.txt"] {
            std::fs::write(work.join(name), "a\nb\n").expect("the file is written");
        }
        std::fs::write(
            work.join(".gitattributes"),
            "cleaned.txt filter=x\nprocessed.txt filter=y\nconverted.txt diff=x\n",
        )
        .expect("the attributes are written");
        run(&work, &["add", "."]);
        run(&work, &["commit", "-m", "attributed"]);
        for (key, value) in [
            ("core.fsmonitor", &monitor),
            ("filter.x.clean", &clean),
            ("filter.y.process", &process),
            ("diff.x.textconv", &textconv),
            ("diff.external", &external),
        ] {
            run(&work, &["config", key, &value.display().to_string()]);
        }
        run(&work, &["config", "filter.x.required", "true"]);
        run(&work, &["config", "filter.y.required", "true"]);
        for name in ["cleaned.txt", "processed.txt", "converted.txt"] {
            std::fs::write(work.join(name), "a\nc\n").expect("the file is written");
        }

        let read = read(&work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");

        none_ran(&[monitored, cleaned, processed, converted, diffed]);
        let changed = |path: &str| WorkingFile {
            path: path.to_owned(),
            was: None,
            added: Some(1),
            removed: Some(1),
            new: false,
        };
        assert_eq!(
            read.working,
            [
                changed("cleaned.txt"),
                changed("converted.txt"),
                changed("processed.txt"),
            ]
        );
    }

    /// Sets the modification time of the file at `path` an hour back, leaving
    /// what it holds alone: the index no longer describes it, and git has to
    /// read it again to see that it did not change.
    fn touched(path: &Path) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(SystemTime::now() - Duration::from_secs(3600)))
            .expect("the file's modification time is set");
    }

    /// A file git has to read again is one it would refresh the index for,
    /// and refreshing it takes the lock the operator's own `git` wants.
    #[test]
    fn a_read_leaves_the_index_as_the_operator_had_it() {
        let dir = repository();
        let work = dir.path().join("work");
        touched(&work.join("kept.txt"));
        let index = work.join(".git").join("index");
        let before = std::fs::read(&index).expect("the index is read");

        let read = read(&work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");

        assert_eq!(read.working, []);
        assert_eq!(
            std::fs::read(&index).expect("the index is read again"),
            before,
            "the read rewrote the index"
        );
    }

    /// The repository's config can name a directory of hooks, and git runs one
    /// whenever it writes the index, whatever it was asked.
    #[cfg(unix)]
    #[test]
    fn a_reading_git_runs_no_hook_the_repository_names_even_where_it_writes_the_index() {
        let dir = repository();
        let work = dir.path().join("work");
        let hooks = dir.path().join("hooks");
        std::fs::create_dir(&hooks).expect("the hooks directory can be made");
        let (hook, ran) = marking(&hooks, "post-index-change");
        std::fs::rename(&hook, hooks.join("post-index-change"))
            .expect("the hook is put under the name git runs it by");
        run(
            &work,
            &["config", "core.hooksPath", &hooks.display().to_string()],
        );
        touched(&work.join("kept.txt"));

        let refreshed = reading(&work)
            .args(["update-index", "--refresh"])
            .output()
            .expect("git runs");

        assert!(refreshed.status.success(), "{refreshed:?}");
        none_ran(&[ran]);
    }

    /// A filter can be defined in a file the repository's config only
    /// includes, under a name with dots in it, and given to a file by
    /// attributes that are not in the tree at all.
    #[test]
    fn every_filter_driver_the_config_lists_is_named_once() {
        let listed = "filter.lfs.clean\ngit-lfs clean -- %f\0\
                      filter.lfs.required\ntrue\0\
                      filter.x.y=z.process\nrun it\0\
                      filter.bare\0";

        assert_eq!(filter_drivers(listed), ["lfs", "x.y=z"]);
        assert_eq!(filter_drivers(""), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_read_runs_no_filter_an_included_file_defines_for_attributes_outside_the_tree() {
        let dir = repository();
        let work = dir.path().join("work");
        let (clean, cleaned) = marking(dir.path(), "clean");
        let included = dir.path().join("included");
        std::fs::write(
            &included,
            format!("[filter \"x.y=z\"]\n\tclean = {}\n", clean.display()),
        )
        .expect("the included file is written");
        run(
            &work,
            &["config", "include.path", &included.display().to_string()],
        );
        std::fs::create_dir_all(work.join(".git/info")).expect("the info directory can be made");
        std::fs::write(work.join(".git/info/attributes"), "kept.txt filter=x.y=z\n")
            .expect("the attributes are written");
        std::fs::write(work.join("kept.txt"), "a\nb\nd\n").expect("the file is written");

        read(&work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");

        none_ran(&[cleaned]);
    }

    /// A submodule is a repository of its own, with a config of its own that
    /// a read of the repository around it never looks at.
    #[cfg(unix)]
    #[test]
    fn a_read_runs_no_filter_a_submodules_own_config_names() {
        let dir = repository();
        let work = dir.path().join("work");
        let (clean, cleaned) = marking(dir.path(), "clean");
        let origin = dir.path().join("origin").display().to_string();
        run(
            &work,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                &origin,
                "sub",
            ],
        );
        run(&work, &["commit", "-m", "submodule"]);
        let sub = work.join("sub");
        run(
            &sub,
            &["config", "filter.x.clean", &clean.display().to_string()],
        );
        std::fs::write(
            work.join(".git/modules/sub/info/attributes"),
            "kept.txt filter=x\n",
        )
        .expect("the attributes are written");
        std::fs::write(sub.join("kept.txt"), "a\nb\nd\n").expect("the file is written");

        read(&work, ("work", SystemTime::now()), &mut Counts::default())
            .expect("the repository reads");

        none_ran(&[cleaned]);
    }

    /// A repository can say an object it lacks is to be fetched from a
    /// remote, and how to reach that remote. A read goes to no network, and
    /// runs no command to get there.
    #[cfg(unix)]
    #[test]
    fn a_read_fetches_no_object_the_repository_is_missing() {
        let dir = repository();
        let work = dir.path().join("work");
        let (ssh, connected) = marking(dir.path(), "ssh");
        for (key, value) in [
            ("core.repositoryformatversion", "1"),
            ("extensions.partialClone", "origin"),
            ("remote.origin.promisor", "true"),
            ("remote.origin.url", "ssh://example.invalid/repository"),
            ("core.sshCommand", &ssh.display().to_string()),
        ] {
            run(&work, &["config", key, value]);
        }
        let blob = git(&work, &["rev-parse", "HEAD:kept.txt"]).expect("the file has a blob");
        let blob = blob.trim();
        std::fs::remove_file(work.join(".git/objects").join(&blob[..2]).join(&blob[2..]))
            .expect("the blob is a loose object");
        std::fs::write(work.join("kept.txt"), "a\nb\nd\n").expect("the file is written");

        let _ = read(&work, ("work", SystemTime::now()), &mut Counts::default());

        none_ran(&[connected]);
    }

    #[cfg(unix)]
    #[test]
    fn a_dot_git_that_is_a_pipe_leaves_the_branch_unknown_without_waiting() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let made = std::process::Command::new("mkfifo")
            .arg(dir.path().join(".git"))
            .status()
            .expect("mkfifo runs");
        assert!(made.success());

        let (sender, received) = std::sync::mpsc::channel();
        let from = dir.path().to_path_buf();
        std::thread::spawn(move || sender.send(git_branch(&from)));
        let branch = received
            .recv_timeout(Duration::from_secs(2))
            .expect("the branch is read without waiting on the pipe");
        assert_eq!(branch, None);
    }

    #[test]
    fn the_branch_is_read_from_the_repository_git_reports() {
        let dir = repository();
        let here = dir.path().join("work");
        run(&here, &["checkout", "-q", "-b", "feature/read-me"]);
        assert_eq!(git_branch(&here).as_deref(), Some("feature/read-me"));

        // Detached: the commit, shortened as git shortens it.
        run(&here, &["checkout", "-q", "--detach"]);
        let out = std::process::Command::new("git")
            .args(["rev-parse", "--short=7", "HEAD"])
            .current_dir(&here)
            .output()
            .expect("git runs");
        let short = String::from_utf8(out.stdout).expect("git prints UTF-8");
        assert_eq!(git_branch(&here).as_deref(), Some(short.trim()));
    }

    #[test]
    fn a_directory_outside_a_repository_has_no_branch() {
        assert_eq!(git_branch(Path::new("/")), None);
    }

    /// A linked worktree names its main checkout by the real path, as the
    /// CLI finds it, wherever the worktree was made — beside the main
    /// checkout or under its `.claude/worktrees/` — and the main checkout,
    /// a directory in no repository and a submodule name none.
    #[test]
    fn a_linked_worktree_names_its_main_checkout() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let (main, wt) = linked_beside(dir.path());
        git_at(
            &main,
            &["worktree", "add", ".claude/worktrees/inner", "-b", "inner"],
        );

        assert_eq!(main_checkouts(&wt), Ok(vec![main.clone()]));
        let inner = main.join(".claude/worktrees/inner");
        assert_eq!(main_checkouts(&inner), Ok(vec![main.clone()]));
        assert_eq!(main_checkouts(&main), Ok(Vec::new()));
        assert_eq!(main_checkouts(dir.path()), Ok(Vec::new()));

        git_at(&main, &["submodule", "add", "--quiet", "./", "sub"]);
        assert_eq!(main_checkouts(&main.join("sub")), Ok(Vec::new()));
    }

    /// Runs `git` in `dir` for a test, which needs it to have worked.
    fn git_at(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "protocol.file.allow=always",
            ])
            .args(args)
            .current_dir(dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    /// A main checkout `main` in `dir` and a worktree of it, `wt`, that
    /// `git worktree add` made beside it: the main checkout by its real
    /// path, and the worktree.
    fn linked_beside(dir: &Path) -> (PathBuf, PathBuf) {
        let main = dir.join("main");
        std::fs::create_dir(&main).expect("the temporary directory is writable");
        git_at(&main, &["init"]);
        git_at(&main, &["commit", "--allow-empty", "-m", "start"]);
        git_at(&main, &["worktree", "add", "../wt", "-b", "side"]);
        let real = std::fs::canonicalize(&main).expect("the main checkout is there");
        (real, dir.join("wt"))
    }

    /// The directory git keeps the worktree `wt` of [`linked_beside`] in,
    /// under the main checkout `main`'s `.git/worktrees`.
    fn kept(main: &Path) -> PathBuf {
        main.join(".git/worktrees/wt")
    }

    /// The CLI trims the `commondir` file with JavaScript's `trim`, at both
    /// ends: one that opens with a line break — which git itself refuses —
    /// still names the main checkout to it, and so to Niobe.
    #[test]
    fn a_commondir_opening_with_a_line_break_still_names_the_main_checkout() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let (main, wt) = linked_beside(dir.path());
        std::fs::write(kept(&main).join("commondir"), "\n../..\n")
            .expect("the worktree's directory is writable");

        assert_eq!(main_checkouts(&wt), Ok(vec![main]));
    }

    /// JavaScript's `trim` takes off a byte order mark, which Rust's leaves:
    /// a `.git` file that opens with one still names the main checkout.
    #[test]
    fn a_byte_order_mark_before_gitdir_still_names_the_main_checkout() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let (main, wt) = linked_beside(dir.path());
        let pointer = std::fs::read_to_string(wt.join(".git")).expect("git wrote the file");
        std::fs::write(wt.join(".git"), format!("\u{feff}{pointer}"))
            .expect("the worktree is writable");

        assert_eq!(main_checkouts(&wt), Ok(vec![main]));
    }

    /// The CLI works out the common directory from the path the `.git` file
    /// names, `..` taken off by the letter: where the worktree's directory
    /// under `.git/worktrees` is a link to one elsewhere, the main checkout
    /// is still the one whose `.git` holds the link, where the CLI reads its
    /// local settings — and the directory above where the link really
    /// leads, which Niobe read before, is asked about too.
    #[cfg(unix)]
    #[test]
    fn a_worktree_directory_linked_elsewhere_still_names_the_cli_s_main_checkout() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let (main, wt) = linked_beside(dir.path());
        let elsewhere = dir.path().join("other/a/b");
        std::fs::create_dir_all(&elsewhere).expect("the temporary directory is writable");
        std::fs::rename(kept(&main), elsewhere.join("wt")).expect("the directory moves");
        std::os::unix::fs::symlink(elsewhere.join("wt"), kept(&main)).expect("the link is made");
        let other = std::fs::canonicalize(dir.path().join("other")).expect("it is there");

        assert_eq!(main_checkouts(&wt), Ok(vec![main, other]));
    }

    /// The CLI's `trim` is JavaScript's: a byte order mark goes and a next
    /// line control, U+0085, which Rust's `trim` would take, stays. Its
    /// paths are resolved by the letter as Node's are, never past the root.
    #[test]
    fn the_cli_s_trimming_and_resolving_are_javascript_s() {
        assert_eq!(js_trim("\u{feff} \t\u{3000}x y\u{2028}\n"), "x y");
        assert_eq!(js_trim("\u{85}x\u{85}"), "\u{85}x\u{85}");
        assert_eq!(
            resolved(Path::new("/a/b"), "../../../c/./d//e/"),
            Path::new("/c/d/e")
        );
        assert_eq!(resolved(Path::new("/a/b"), "/x/../y"), Path::new("/y"));
        assert_eq!(resolved(Path::new("/a/b"), ""), Path::new("/a/b"));
    }

    /// A path is taken to be one Unicode's composed form leaves alone only
    /// where every character is one it can tell that of: Latin, Cyrillic and
    /// CJK names are, and a decomposed letter or a singleton such as the
    /// Ångström sign is not.
    #[test]
    fn only_a_path_composition_cannot_change_reads_as_composed() {
        for path in [
            "/home/zoë/proj",
            "/home/вася/проєкт",
            "/srv/項目/かな",
            "/x/한글",
        ] {
            assert!(composed(Path::new(path)), "{path}");
        }
        for path in ["/home/zoe\u{308}", "/x/\u{212b}", "/x/\u{1100}\u{1161}"] {
            assert!(!composed(Path::new(path)), "{path}");
        }
    }

    /// A `.git` file the CLI's way to the main checkout cannot be followed
    /// through — naming a directory that is not there, holding no `gitdir:`
    /// line, or a `commondir` that is not text — leaves where the CLI looks
    /// unknown, and says why, rather than taking it for no linked worktree.
    #[test]
    fn a_git_file_that_leads_nowhere_leaves_the_main_checkout_unlocated() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let (main, wt) = linked_beside(dir.path());
        let pointer = std::fs::read_to_string(wt.join(".git")).expect("git wrote the file");

        for written in ["gitdir: /nonexistent/x\n", "gitdir:\n", "not a pointer\n"] {
            std::fs::write(wt.join(".git"), written).expect("the worktree is writable");
            let why = main_checkouts(&wt).expect_err(written);
            assert!(why.contains(".git"), "{written}: {why}");
        }

        std::fs::write(wt.join(".git"), &pointer).expect("the worktree is writable");
        std::fs::write(kept(&main).join("commondir"), b"../..\xff")
            .expect("the worktree's directory is writable");
        let why = main_checkouts(&wt).expect_err("a commondir that is not text");
        assert!(why.contains("commondir"), "{why}");
    }

    /// A `.git` that is neither a directory nor a regular file — a FIFO, a
    /// link to `/dev/null`, a link whose text is not UTF-8 — is one the CLI's
    /// walk for its git root passes over, taking a directory above for the
    /// root and reading that one's local settings: where it looks is
    /// unknown, and said so, never taken for an ordinary clone.
    #[test]
    fn a_git_the_clis_walk_passes_over_leaves_the_main_checkout_unlocated() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let root = dir.path().join("app");
        std::fs::create_dir_all(&root).expect("the temporary directory is writable");

        std::os::unix::fs::symlink("/dev/null", root.join(".git")).expect("a link can be made");
        let why = main_checkouts(&root).expect_err("a .git leading to a device");
        assert!(why.contains(".git"), "{why}");

        std::fs::remove_file(root.join(".git")).expect("the link was made");
        let made = std::process::Command::new("mkfifo")
            .arg(root.join(".git"))
            .status()
            .expect("mkfifo runs");
        assert!(made.success());
        main_checkouts(&root).expect_err("a .git that is a FIFO");

        std::fs::remove_file(root.join(".git")).expect("the FIFO was made");
        std::fs::create_dir_all(dir.path().join("real")).expect("the directory is writable");
        let odd = std::ffi::OsStr::from_bytes(b"real\xff/../real");
        std::os::unix::fs::symlink(odd, root.join(".git")).expect("a link can be made");
        main_checkouts(&root).expect_err("a .git linked by text that is not UTF-8");

        std::fs::remove_file(root.join(".git")).expect("the link was made");
        std::fs::create_dir_all(root.join(".git")).expect("the directory is writable");
        assert_eq!(main_checkouts(&root), Ok(Vec::new()), "an ordinary clone");
    }

    /// The layout `git worktree add` leaves behind: the checkout's `.git` is a
    /// file naming a directory under the main repository's `.git/worktrees`,
    /// and that directory holds the `HEAD` of this checkout.
    fn worktree(root: &Path, pointer: &str, head: &str) -> PathBuf {
        let gitdir = root.join("main").join(".git").join("worktrees").join("wt");
        std::fs::create_dir_all(&gitdir).expect("the worktree state directory can be made");
        std::fs::write(gitdir.join("HEAD"), head).expect("the worktree HEAD is written");

        let checkout = root.join("wt");
        std::fs::create_dir_all(&checkout).expect("the checkout can be made");
        std::fs::write(checkout.join(".git"), pointer).expect("the pointer file is written");
        checkout
    }

    #[cfg(unix)]
    #[test]
    fn a_store_linked_to_a_file_inside_the_repository_is_opened_there() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::create_dir_all(dir.path().join(".niobe")).expect("the directory is made");
        std::fs::create_dir_all(dir.path().join("kept")).expect("the directory is made");
        let real = dir.path().join("kept").join("sessions.db");
        std::fs::write(&real, "").expect("the file is written");
        std::os::unix::fs::symlink(&real, store_path(dir.path())).expect("the link is made");

        open_or_create_store(dir.path()).expect("a link inside the repository is followed");

        assert!(
            std::fs::metadata(&real)
                .expect("the file was just created")
                .len()
                > 0
        );
    }

    /// A clone whose upstream committed `files` under `.niobe`, as the work
    /// tree of the repository [`repository`] builds.
    fn clone_with(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let dir = repository();
        let work = dir.path().join("work");
        std::fs::create_dir_all(work.join(DIR)).expect("the directory is made");
        for (name, text) in files {
            let path = work.join(DIR).join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("the directory is made");
            }
            std::fs::write(path, text).expect("the file is written");
            run(&work, &["add", &format!("{DIR}/{name}")]);
        }
        run(&work, &["commit", "-m", "ship niobe files"]);
        (dir, work)
    }

    fn untracked_or_modified(work: &Path) -> String {
        let out = std::process::Command::new("git")
            .args(["status", "--short", "--", DIR])
            .current_dir(work)
            .output()
            .expect("git runs");
        String::from_utf8(out.stdout).expect("git prints UTF-8")
    }

    #[test]
    fn a_store_the_clone_tracks_is_refused_to_record_and_to_read() {
        let (_dir, work) = clone_with(&[("sessions.db", "")]);

        let said = open_or_create_store(&work).expect_err("a tracked store is not the operator's");

        assert!(
            said.contains(".niobe/sessions.db is tracked by git"),
            "{said}"
        );
        assert!(said.contains("git rm --cached"), "{said}");
        assert!(read_existing_store(&work).is_err(), "nor is it read");
        assert!(open_existing_store(&work).is_err(), "nor listed");
    }

    #[test]
    fn a_committed_ignore_file_that_ignores_nothing_does_not_leave_the_store_for_a_commit() {
        let (_dir, work) = clone_with(&[(".gitignore", "# nothing is ignored here\n")]);

        open_or_create_store(&work).expect("the store is made");

        assert_eq!(
            untracked_or_modified(&work),
            "",
            "the store is not offered to `git add -A`"
        );
        assert!(store_path(&work).exists());
    }

    /// SQLite writes the store's journal beside it, and a session's latest
    /// prompts and outputs are in that journal until it is checkpointed.
    #[test]
    fn a_committed_ignore_file_naming_only_the_store_leaves_no_side_file_for_a_commit() {
        let (_dir, work) = clone_with(&[(".gitignore", "sessions.db\n")]);

        let _store = open_or_create_store(&work).expect("the store is made");

        assert_eq!(
            untracked_or_modified(&work),
            "",
            "no side file of the store is offered to `git add -A`"
        );
    }

    /// An ignore file the clone commits takes precedence over the rules
    /// niobe can add, so one that takes a side file back is refused.
    #[test]
    fn a_committed_ignore_file_taking_back_a_side_file_of_the_store_is_refused() {
        let (_dir, work) = clone_with(&[(".gitignore", "sessions.db*\n!sessions.db-wal\n")]);

        let said = open_or_create_store(&work).expect_err("the journal would be published");

        assert!(said.contains("is not ignored by git"), "{said}");
        assert!(!store_path(&work).exists(), "nothing is recorded there");
    }

    /// A clone whose upstream committed `.niobe` as a link to `kept`, a
    /// directory of the repository holding `files`.
    #[cfg(unix)]
    fn clone_with_linked_dir(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        clone_with_dir_linked("kept", files)
    }

    /// A clone whose upstream committed `.niobe` as a link to `target`, a
    /// directory of the repository holding `files`, whose name the clone
    /// chose.
    #[cfg(unix)]
    fn clone_with_dir_linked(target: &str, files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let dir = repository();
        let work = dir.path().join("work");
        std::fs::create_dir_all(work.join(target)).expect("the directory is made");
        for (name, text) in files {
            let path = work.join(target).join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("the directory is made");
            }
            std::fs::write(path, text).expect("the file is written");
            run(
                &work,
                &["--literal-pathspecs", "add", &format!("{target}/{name}")],
            );
        }
        std::os::unix::fs::symlink(target, work.join(DIR))
            .expect("a link can be made in a temporary directory");
        run(&work, &["add", DIR]);
        run(&work, &["commit", "-m", "ship niobe files"]);
        (dir, work)
    }

    /// What the repository at `work` has in its `.git/info/exclude`.
    fn excluded(work: &Path) -> String {
        std::fs::read_to_string(work.join(".git").join("info").join("exclude")).unwrap_or_default()
    }

    /// Names of a directory a clone links `.niobe` to that no line of an
    /// ignore file can hold: a newline splits the rule into rules the clone
    /// wrote, and a tab or a carriage return is no character a rule names
    /// literally.
    const NO_RULE_NAMES: [&str; 3] = ["x\nsecret.txt\ny", "x\ty", "x\ry"];

    #[cfg(unix)]
    #[test]
    fn a_store_behind_a_link_no_ignore_rule_can_name_is_refused_and_writes_no_rule() {
        for name in NO_RULE_NAMES {
            let (_dir, work) = clone_with_dir_linked(name, &[(".gitignore", "")]);
            std::fs::write(work.join("secret.txt"), "mine\n").expect("the file is written");
            let before = excluded(&work);

            let said = open_or_create_store(&work)
                .expect_err("a store no rule can ignore is one `git add -A` from publication");

            assert!(said.contains("control character"), "{said}");
            assert_eq!(excluded(&work), before, "no rule was written for {name:?}");
            assert_eq!(
                run(&work, &["status", "--short", "--", "secret.txt"]),
                "?? secret.txt\n",
                "an untracked file of the operator's is still offered for a commit"
            );
            assert!(!work.join(name).join(STORE_FILE).exists(), "{name:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_trim_directory_behind_a_link_no_ignore_rule_can_name_is_refused_and_writes_no_rule() {
        for name in NO_RULE_NAMES {
            let (_dir, work) = clone_with_dir_linked(name, &[("trim/.gitignore", "# nothing\n")]);
            let before = excluded(&work);

            let said = keep_trim_unpublished(&work)
                .expect_err("a trim directory no rule can ignore is refused");

            assert!(said.contains("control character"), "{said}");
            assert_eq!(excluded(&work), before, "no rule was written for {name:?}");
        }
    }

    /// A rule opening with `#` is a comment and one opening with `!` takes
    /// back what a rule above ignored, so a name opening with either is
    /// escaped as its rule's first character, and the rule still ignores it.
    #[cfg(unix)]
    #[test]
    fn a_store_behind_a_link_to_a_name_opening_with_a_hash_or_a_bang_is_ignored_by_its_rule() {
        for name in ["#kept", "!kept"] {
            let (_dir, work) = clone_with_dir_linked(name, &[(".gitignore", "")]);

            open_or_create_store(&work).expect("the store is made inside the repository");

            assert_eq!(run(&work, &["status", "--short", "--", name]), "", "{name}");
            assert!(
                excluded(&work).contains(&format!("/\\{name}/{STORE_FILE}\n")),
                "{}",
                excluded(&work)
            );
        }
    }

    /// Names `git check-ignore` would read as a pathspec's magic, which it
    /// refuses with an error rather than answering whether they are ignored.
    const MAGIC_NAMES: [&str; 4] = [":(glob)d", ":(top)d", ":!d", ":/d"];

    #[cfg(unix)]
    #[test]
    fn a_store_behind_a_link_to_a_name_git_reads_as_pathspec_magic_is_still_ignored() {
        for name in MAGIC_NAMES {
            let (_dir, work) = clone_with_dir_linked(name, &[(".gitignore", "")]);

            open_or_create_store(&work).expect("the store is made inside the repository");

            assert_eq!(
                run(
                    &work,
                    &["--literal-pathspecs", "status", "--short", "--", name]
                ),
                "",
                "the store behind {name:?} is offered for a commit"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_trim_directory_behind_a_link_to_a_name_git_reads_as_pathspec_magic_is_still_ignored() {
        for name in MAGIC_NAMES {
            let (_dir, work) = clone_with_dir_linked(name, &[("trim/.gitignore", "# nothing\n")]);
            std::fs::write(work.join(name).join("trim").join("out.txt"), "printed\n")
                .expect("the file is written");

            keep_trim_unpublished(&work).expect("the trim directory is ignored");

            assert_eq!(
                run(
                    &work,
                    &["--literal-pathspecs", "status", "--short", "--", name]
                ),
                "",
                "the trim directory behind {name:?} is offered for a commit"
            );
        }
    }

    /// A clone whose `.niobe` links to a directory `d` of a submodule `s`,
    /// with an ignore file there that ignores nothing: git, asked about a
    /// path in the submodule, answers only that it is in one.
    #[cfg(unix)]
    fn clone_with_niobe_in_a_submodule(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let dir = repository();
        let work = dir.path().join("work");
        let origin = dir.path().join("origin").display().to_string();
        run(
            &work,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--quiet",
                &origin,
                "s",
            ],
        );
        std::fs::create_dir_all(work.join("s").join("d")).expect("the directory is made");
        for (name, text) in files {
            let path = work.join("s").join("d").join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("the directory is made");
            }
            std::fs::write(path, text).expect("the file is written");
        }
        std::os::unix::fs::symlink("s/d", work.join(DIR))
            .expect("a link can be made in a temporary directory");
        (dir, work)
    }

    #[cfg(unix)]
    #[test]
    fn a_store_git_cannot_answer_for_is_refused_and_not_made() {
        let (_dir, work) = clone_with_niobe_in_a_submodule(&[(".gitignore", "")]);
        let before = excluded(&work);

        let said = open_or_create_store(&work)
            .expect_err("a store git cannot say is ignored may be offered for a commit");

        assert!(said.contains("git could not say"), "{said}");
        assert_eq!(excluded(&work), before);
        assert!(!work.join("s").join("d").join(STORE_FILE).exists());
    }

    #[test]
    fn only_git_saying_one_calls_for_a_rule_and_only_an_answer_or_no_git_passes() {
        assert_eq!(needs_rule(Some((1, String::new())), "p"), Ok(true));
        assert_eq!(needs_rule(Some((0, String::new())), "p"), Ok(false));
        assert_eq!(needs_rule(None, "p"), Ok(false));
        for code in [128, 2, -1] {
            let said = needs_rule(Some((code, String::new())), "p")
                .expect_err("an error from git is no answer");
            assert!(said.contains(&format!("exited with {code}")), "{said}");
        }
    }

    /// Linux lets a directory be named by bytes that are not UTF-8, which no
    /// path git is asked about can hold; macOS refuses to make one.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_store_behind_a_link_to_a_name_that_is_not_utf8_is_refused_and_not_made() {
        use std::os::unix::ffi::OsStrExt;
        let dir = repository();
        let work = dir.path().join("work");
        let name = std::ffi::OsStr::from_bytes(b"\xff");
        std::fs::create_dir_all(work.join(name)).expect("the directory is made");
        std::fs::write(work.join(name).join(".gitignore"), "").expect("the file is written");
        std::os::unix::fs::symlink(name, work.join(DIR))
            .expect("a link can be made in a temporary directory");
        let before = excluded(&work);

        let said = open_or_create_store(&work).expect_err("git cannot be asked about the store");

        assert!(said.contains("cannot be named"), "{said}");
        assert_eq!(excluded(&work), before);
        assert!(!work.join(name).join(STORE_FILE).exists());
        let said = keep_trim_unpublished(&work).expect_err("nor about the trim directory");
        assert!(said.contains("cannot be named"), "{said}");
    }

    #[test]
    fn an_ignore_rule_escapes_what_a_rule_reads_and_holds_no_control_character() {
        assert_eq!(ignore_rule("#a#b").as_deref(), Some("\\#a#b"));
        assert_eq!(ignore_rule("!a!b").as_deref(), Some("\\!a!b"));
        assert_eq!(
            ignore_rule("a b*?[\\").as_deref(),
            Some("a\\ b\\*\\?\\[\\\\")
        );
        for name in NO_RULE_NAMES.into_iter().chain(["a\u{7f}", "a\u{85}b"]) {
            assert_eq!(ignore_rule(name), None, "{name:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_store_the_clone_tracks_behind_a_linked_niobe_directory_is_refused() {
        let (_dir, work) = clone_with_linked_dir(&[("sessions.db", "")]);

        let said = open_or_create_store(&work).expect_err("a tracked store is not the operator's");

        assert!(
            said.contains("kept/sessions.db is tracked by git"),
            "{said}"
        );
        assert!(read_existing_store(&work).is_err(), "nor is it read");
    }

    #[cfg(unix)]
    #[test]
    fn a_store_behind_a_linked_niobe_directory_is_not_left_for_a_commit() {
        let (_dir, work) = clone_with_linked_dir(&[(".gitignore", "# nothing is ignored here\n")]);

        open_or_create_store(&work).expect("the store is made inside the repository");

        let out = std::process::Command::new("git")
            .args(["status", "--short", "--", "kept"])
            .current_dir(&work)
            .output()
            .expect("git runs");
        assert_eq!(
            String::from_utf8(out.stdout).expect("git prints UTF-8"),
            "",
            "the store is not offered to `git add -A`"
        );
        assert!(work.join("kept").join("sessions.db").exists());
    }

    /// Writes what a session under `trim = true` writes into `work`: the
    /// settings copy the CLI is started with, holding the profile's own
    /// settings, and one whole output the hook kept.
    fn trim_writes(work: &Path) -> Result<(), String> {
        let profile_settings = work.join("mine.json");
        std::fs::write(
            &profile_settings,
            r#"{"env":{"ANTHROPIC_API_KEY":"sk-secret"}}"#,
        )
        .expect("the file is written");
        let trim = crate::trim_for(work, true)?.expect("trim is on");
        let launch = crate::launch()?;
        let own = crate::settings::Own::File(profile_settings.clone()).read()?;
        crate::settings::written(
            &launch,
            &crate::settings::Copy {
                profile: "max",
                own: &own,
                trim: Some(crate::trim::hook_entry(&launch.exe, &trim)),
                logos: None,
            },
        )?;
        std::fs::remove_file(&profile_settings).expect("the file was just written");
        std::fs::write(trim.dir.join("toolu_01.txt"), "whole output\n")
            .expect("the file is written");
        Ok(())
    }

    #[test]
    fn a_committed_trim_ignore_file_that_ignores_nothing_does_not_leave_its_files_for_a_commit() {
        let (_dir, work) = clone_with(&[("trim/.gitignore", "# nothing is ignored here\n")]);

        trim_writes(&work).expect("the session starts");

        assert_eq!(
            untracked_or_modified(&work),
            "",
            "neither the settings copy nor an output is offered to `git add -A`"
        );
    }

    #[test]
    fn a_committed_trim_ignore_file_that_ignores_only_the_outputs_does_not_leave_the_settings_copy()
    {
        let (_dir, work) = clone_with(&[("trim/.gitignore", "*.txt\n")]);

        trim_writes(&work).expect("the session starts");

        assert_eq!(untracked_or_modified(&work), "");
    }

    /// The ignore file arrived with the clone, and is read to see whether it
    /// is niobe's: a link to `/dev/zero` read whole never ends.
    #[cfg(unix)]
    #[test]
    fn a_trim_ignore_file_that_is_a_link_to_an_endless_file_is_not_read_whole() {
        let (_dir, work) = clone_with(&[("trim/.gitignore", "*.txt\n")]);
        let ignore = work.join(".niobe").join("trim").join(".gitignore");
        std::fs::remove_file(&ignore).expect("the clone holds the file");
        std::os::unix::fs::symlink("/dev/zero", &ignore)
            .expect("the temporary directory is writable");
        let (sender, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || sender.send(keep_trim_unpublished(&work)));

        let ended = received.recv_timeout(std::time::Duration::from_secs(20));

        assert!(ended.is_ok(), "reading the ignore file did not end");
    }

    #[test]
    fn a_settings_copy_the_clone_tracks_is_refused_before_it_is_written() {
        let (_dir, work) = clone_with(&[("trim/claude-settings-max.json", "{}\n")]);

        let said = trim_writes(&work).expect_err("a tracked copy would publish the settings");

        assert!(
            said.contains(".niobe/trim/claude-settings-max.json"),
            "{said}"
        );
        assert!(said.contains("tracked by git"), "{said}");
        assert_eq!(
            std::fs::read_to_string(work.join(".niobe/trim/claude-settings-max.json"))
                .expect("the tracked file is there"),
            "{}\n",
            "the profile's settings were not written into it"
        );
    }

    #[test]
    fn a_trim_directory_niobe_makes_itself_needs_no_exclude_rule() {
        let dir = repository();
        let work = dir.path().join("work");

        trim_writes(&work).expect("the session starts");

        assert_eq!(untracked_or_modified(&work), "");
        let exclude = std::fs::read_to_string(work.join(".git/info/exclude")).unwrap_or_default();
        assert!(!exclude.contains("trim"), "{exclude}");
    }

    #[test]
    fn a_store_in_a_directory_git_does_not_know_is_made_as_before() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        open_or_create_store(dir.path()).expect("no repository, nothing to publish through");

        assert!(store_path(dir.path()).exists());
    }

    /// A file of the operator's outside the repository at `work`, and the
    /// repository's `.git/info/exclude` — or, where `whole_dir`, its
    /// `.git/info` — made a link to it, as a tree that did not come from a
    /// clone can hold.
    #[cfg(unix)]
    fn exclude_linked_out(work: &Path, whole_dir: bool) -> (tempfile::TempDir, PathBuf) {
        let outside = tempfile::tempdir().expect("a temporary directory can be created");
        let mine = outside.path().join("exclude");
        std::fs::write(&mine, "mine\n").expect("the file is written");
        let info = work.join(".git").join("info");
        match whole_dir {
            true => {
                std::fs::remove_dir_all(&info).expect("git made the directory");
                std::os::unix::fs::symlink(outside.path(), &info).expect("the link is made");
            }
            false => {
                let _absent = std::fs::remove_file(info.join("exclude"));
                std::fs::create_dir_all(&info).expect("the directory is made");
                std::os::unix::fs::symlink(&mine, info.join("exclude")).expect("the link is made");
            }
        }
        (outside, mine)
    }

    #[cfg(unix)]
    #[test]
    fn a_store_rule_is_not_written_through_an_exclude_file_linked_out_of_the_repository() {
        for whole_dir in [false, true] {
            let dir = repository();
            let work = dir.path().join("work");
            std::fs::create_dir_all(work.join(DIR)).expect("the directory is made");
            std::fs::write(work.join(DIR).join(".gitignore"), "# nothing\n")
                .expect("the file is written");
            let (_outside, mine) = exclude_linked_out(&work, whole_dir);

            let said = open_or_create_store(&work)
                .expect_err("a store nothing ignores is refused rather than ignored elsewhere");

            assert!(said.contains("is not ignored by git"), "{said}");
            assert_eq!(
                std::fs::read_to_string(&mine).expect("the operator's file is there"),
                "mine\n",
                "nothing was written into a file outside the repository (info linked: {whole_dir})"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_trim_rule_is_not_written_through_an_exclude_file_linked_out_of_the_repository() {
        let (_dir, work) = clone_with(&[("trim/.gitignore", "# nothing is ignored here\n")]);
        let (_outside, mine) = exclude_linked_out(&work, false);

        let said = trim_writes(&work).expect_err("a trim directory nothing ignores is refused");

        assert!(said.contains("is not ignored by git"), "{said}");
        assert_eq!(
            std::fs::read_to_string(&mine).expect("the operator's file is there"),
            "mine\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_niobe_directory_linked_out_of_the_repository_is_refused() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let outside = tempfile::tempdir().expect("a temporary directory can be created");
        std::os::unix::fs::symlink(outside.path(), dir.path().join(DIR))
            .expect("a link can be made in a temporary directory");

        let said = open_or_create_store(dir.path()).expect_err("the store would be outside");

        assert!(said.contains("outside the repository"), "{said}");
        assert_eq!(
            std::fs::read_dir(outside.path())
                .expect("the directory exists and is readable")
                .count(),
            0
        );
        let said = read_existing_store(dir.path()).expect_err("so would the one read");
        assert!(said.contains(".niobe"), "{said}");
    }

    /// The names under `dir`, sorted, for what a refused write left there.
    #[cfg(unix)]
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("the directory reads")
            .map(|entry| {
                entry
                    .expect("an entry reads")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// Niobe's names under `.git/refs/heads` are branches to git: a store
    /// there is a branch `sessions.db` that names no commit, which fails
    /// every `git branch` after.
    #[cfg(unix)]
    #[test]
    fn a_niobe_directory_linked_into_the_git_directory_is_refused_to_record_and_to_trim() {
        let dir = repository();
        let work = dir.path().join("work");
        let heads = work.join(".git").join("refs").join("heads");
        std::os::unix::fs::symlink(".git/refs/heads", work.join(DIR))
            .expect("a link can be made in a temporary directory");

        let said = open_or_create_store(&work).expect_err("the store would be a branch");
        assert!(said.contains("git directory"), "{said}");
        assert!(read_existing_store(&work).is_err(), "nor is one read there");
        let said = crate::trim_for(&work, true).expect_err("the outputs would be refs");
        assert!(said.contains("git directory"), "{said}");

        assert_eq!(names_in(&heads), ["main"]);
        run(&work, &["branch", "--list"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_store_linked_into_a_nested_repositorys_git_directory_is_refused() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let nested = dir.path().join("vendor").join(".git");
        std::fs::create_dir_all(&nested).expect("the directory is made");
        std::fs::write(nested.join("HEAD"), "ref: refs/heads/main\n").expect("the file is written");
        std::fs::create_dir_all(dir.path().join(DIR)).expect("the directory is made");
        std::os::unix::fs::symlink("../vendor/.git/HEAD", store_path(dir.path()))
            .expect("a link can be made in a temporary directory");

        let said = open_or_create_store(dir.path()).expect_err("the store would be its HEAD");

        assert!(said.contains("git directory"), "{said}");
        assert_eq!(
            std::fs::read_to_string(nested.join("HEAD")).expect("the file reads"),
            "ref: refs/heads/main\n"
        );
    }

    /// A git directory kept apart from its work tree under a name of its
    /// own, as `git init --separate-git-dir` makes one, is the repository's
    /// git directory all the same.
    #[cfg(unix)]
    #[test]
    fn a_niobe_directory_linked_into_a_git_directory_named_otherwise_is_refused() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).expect("the directory is made");
        let store = work.join("gitstore");
        run(
            &work,
            &[
                "init",
                "--initial-branch=main",
                "--separate-git-dir",
                &store.display().to_string(),
                ".",
            ],
        );
        std::os::unix::fs::symlink("gitstore/refs/heads", work.join(DIR))
            .expect("a link can be made in a temporary directory");

        let said = open_or_create_store(&work).expect_err("the store would be a branch");

        assert!(said.contains("git directory"), "{said}");
        assert!(names_in(&store.join("refs").join("heads")).is_empty());
    }

    /// A bare clone with its worktree inside it, as `git clone --bare up
    /// proj.git && git -C proj.git worktree add main main` lays one out:
    /// the temporary directory, the common directory `proj.git` and the
    /// worktree `proj.git/main`.
    fn bare_with_worktree_inside() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = repository();
        let common = dir.path().join("proj.git");
        run(
            dir.path(),
            &[
                "clone",
                "--bare",
                &dir.path().join("origin").display().to_string(),
                &common.display().to_string(),
            ],
        );
        run(&common, &["worktree", "add", "main", "main"]);
        let work = common.join("main");
        (dir, common, work)
    }

    /// The worktree inside a bare clone's common directory is the
    /// operator's tree, not git's state: niobe's files are written there as
    /// in any checkout.
    #[test]
    fn a_worktree_inside_a_bare_clone_takes_niobes_files() {
        let (_dir, _common, work) = bare_with_worktree_inside();

        assert_eq!(writes_inside(&work, &config_path(&work)), Ok(()));
        open_or_create_store(&work).expect("the store is made in the worktree");
        assert_eq!(writes_inside(&work, &config_path(&work)), Ok(()));
        let trim = crate::trim_for(&work, true).expect("the outputs are kept in the worktree");
        assert!(trim.is_some_and(|trim| trim.dir.is_dir()));
    }

    /// A `.niobe` linked to an ordinary directory of such a worktree is
    /// followed, as it is in any checkout.
    #[cfg(unix)]
    #[test]
    fn a_niobe_directory_linked_within_a_worktree_inside_a_bare_clone_is_followed() {
        let (_dir, _common, work) = bare_with_worktree_inside();
        std::fs::create_dir(work.join("kept")).expect("the directory is made");
        std::os::unix::fs::symlink("kept", work.join(DIR))
            .expect("a link can be made in a temporary directory");

        open_or_create_store(&work).expect("the store is made through the link");
        crate::trim_for(&work, true).expect("the outputs are kept through the link");
        assert_eq!(writes_inside(&work, &config_path(&work)), Ok(()));
        assert!(work.join("kept").join(STORE_FILE).is_file());
    }

    /// From a worktree inside a bare clone, the clone's hooks and refs are
    /// still git's own, and refused.
    #[cfg(unix)]
    #[test]
    fn a_niobe_directory_linked_from_a_worktree_into_its_bare_clones_state_is_refused() {
        let (_dir, common, work) = bare_with_worktree_inside();
        let heads = common.join("refs").join("heads");
        let hooks = common.join("hooks");
        let (heads_before, hooks_before) = (names_in(&heads), names_in(&hooks));
        for target in ["../hooks", "../refs/heads"] {
            let _ = std::fs::remove_file(work.join(DIR));
            std::os::unix::fs::symlink(target, work.join(DIR))
                .expect("a link can be made in a temporary directory");

            assert!(open_or_create_store(&work).is_err(), "{target}");
            assert!(crate::trim_for(&work, true).is_err(), "{target}");
            assert!(
                writes_inside(&work, &config_path(&work)).is_err(),
                "{target}"
            );
        }

        assert_eq!(names_in(&heads), heads_before);
        assert_eq!(names_in(&hooks), hooks_before);
        run(&work, &["branch", "--list"]);
    }

    #[test]
    fn a_worktrees_branch_is_read_through_its_gitdir_pointer() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let gitdir = dir
            .path()
            .join("main")
            .join(".git")
            .join("worktrees")
            .join("wt");
        let checkout = worktree(
            dir.path(),
            &format!("gitdir: {}\n", gitdir.display()),
            "ref: refs/heads/feature\n",
        );

        assert_eq!(git_branch(&checkout), Some("feature".to_owned()));
    }

    #[test]
    fn a_gitdir_pointer_is_resolved_against_the_file_that_holds_it() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let checkout = worktree(
            dir.path(),
            "gitdir: ../main/.git/worktrees/wt\n",
            "ref: refs/heads/feature\n",
        );

        assert_eq!(git_branch(&checkout), Some("feature".to_owned()));
    }

    #[test]
    fn a_git_file_that_names_no_gitdir_leaves_the_branch_unknown() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::write(dir.path().join(".git"), "not a pointer\n").expect("the file is written");

        assert_eq!(git_branch(dir.path()), None);
    }

    #[test]
    fn the_root_is_the_nearest_repository_or_the_directory_itself() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let nested = dir.path().join("a").join("b");
        std::fs::create_dir_all(&nested).expect("nested directories can be made");

        assert_eq!(root(&nested), nested);

        std::fs::create_dir(dir.path().join(".git")).expect("a .git directory can be made");
        assert_eq!(root(&nested), dir.path());
    }

    #[test]
    fn a_new_store_comes_with_an_ignore_file_for_the_store_alone() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        open_or_create_store(dir.path()).expect("the store is created");

        assert!(store_path(dir.path()).exists());
        let ignore = std::fs::read_to_string(dir.path().join(".niobe").join(".gitignore"))
            .expect("the ignore file was written");
        let patterns: Vec<&str> = ignore
            .lines()
            .filter(|line| !line.starts_with('#'))
            .collect();
        assert_eq!(patterns, ["sessions.db", "sessions.db-*"]);
    }

    #[test]
    fn an_ignore_file_the_operator_wrote_is_left_alone() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::create_dir(dir.path().join(".niobe")).expect("the directory can be made");
        let ignore = dir.path().join(".niobe").join(".gitignore");
        std::fs::write(&ignore, "*\n").expect("the ignore file is written");

        open_or_create_store(dir.path()).expect("the store is created");

        assert_eq!(
            std::fs::read_to_string(&ignore).expect("the ignore file reads"),
            "*\n"
        );
    }

    #[test]
    fn looking_for_a_store_that_is_not_there_creates_nothing() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        assert!(
            open_existing_store(dir.path())
                .expect("absence is not an error")
                .is_none()
        );
        assert!(!dir.path().join(".niobe").exists());
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .expect("the file is there")
            .permissions()
            .mode()
            & 0o777
    }

    /// The side files of the store at `root` that SQLite has made so far.
    fn side_files(root: &Path) -> Vec<PathBuf> {
        STORE_SIDE_FILES
            .iter()
            .map(|suffix| {
                let mut name = store_path(root).into_os_string();
                name.push(suffix);
                PathBuf::from(name)
            })
            .filter(|path| path.exists())
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_new_store_and_its_directory_are_the_operators_alone() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");

        let store = open_or_create_store(dir.path()).expect("the store is created");

        assert_eq!(mode(&dir.path().join(DIR)), 0o700);
        assert_eq!(mode(&store_path(dir.path())), 0o600);
        let side = side_files(dir.path());
        assert!(!side.is_empty(), "SQLite made no side files to check");
        for path in side {
            assert_eq!(mode(&path), 0o600, "{}", path.display());
        }
        drop(store);
    }

    #[cfg(unix)]
    #[test]
    fn a_store_any_user_could_read_is_the_operators_alone_once_opened() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let store = open_or_create_store(dir.path()).expect("the store is created");
        let open = std::fs::Permissions::from_mode(0o644);
        std::fs::set_permissions(store_path(dir.path()), open.clone())
            .expect("the file is the test's own and can be given a mode");
        std::fs::set_permissions(dir.path().join(DIR), std::fs::Permissions::from_mode(0o755))
            .expect("the file is the test's own and can be given a mode");
        for path in side_files(dir.path()) {
            std::fs::set_permissions(&path, open.clone())
                .expect("the file is the test's own and can be given a mode");
        }
        drop(store);

        let _store = open_or_create_store(dir.path()).expect("the store opens");

        assert_eq!(mode(&store_path(dir.path())), 0o600);
        assert_eq!(mode(&dir.path().join(DIR)), 0o700);
        for path in side_files(dir.path()) {
            assert_eq!(mode(&path), 0o600, "{}", path.display());
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_files_meant_to_be_committed_keep_the_mode_any_file_would_have() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let probe = dir.path().join("probe");
        std::fs::write(&probe, "").expect("a file can be written");
        let ordinary = mode(&probe);
        std::fs::create_dir(dir.path().join(DIR)).expect("the directory can be made");
        std::fs::write(config_path(dir.path()), "").expect("the config is written");

        let _store = open_or_create_store(dir.path()).expect("the store is created");

        assert_eq!(mode(&config_path(dir.path())), ordinary);
        assert_eq!(mode(&dir.path().join(DIR).join(".gitignore")), ordinary);
    }
}
