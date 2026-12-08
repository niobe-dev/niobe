// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Copies the text the operator selects, opens the links they click, and
//! opens the memory files they ask to edit in a text editor.
//!
//! What is selected, and what a click opens, is written down in
//! [`niobe_tui::desktop`]; this is the part that runs the programs, which the
//! shell may not.
//!
//! Text goes on the clipboard through the program the platform has for it:
//! `pbcopy` on macOS, and on Linux `wl-copy` where `WAYLAND_DISPLAY` names a
//! compositor and `xclip` or `xsel` where `DISPLAY` names an X server, the
//! first of those that is installed. A copier whose display server is not
//! running would start, take the text and lose it. A link is opened with
//! `open` on macOS and `xdg-open` on Linux, and only an `http` or `https`
//! one, or a config file that is a regular file and not a link as it is
//! handed over: the opener runs what a `file:` link or a script names and
//! mounts what an `smb:` one does.
//! Each runs with no terminal — its output and errors dropped — so nothing it
//! says can land on the screen the shell draws on, and in a process group of
//! its own, so a browser it starts is not ended with the session's terminal.
//! None is started, let alone waited on, on the loop's thread, where starting
//! a program can take a second while a security agent looks at it: each is
//! started on a thread of its own, which reaps it when it ends and says,
//! through [`Desktop::failed`], where it did not start. Copies, and the
//! diagnostics block a report of a problem copies, are handed to one thread,
//! which starts a copier for each in the order they were asked for and reaps
//! it before the next, so what was copied last is what the clipboard keeps
//! however slow a copier was to start or a block was to gather. A program that
//! started is taken to do what it is for; a copier that has not taken its
//! text and ended within ten seconds has hung, and is ended with what it left
//! in its group and said, so the copies after it go on. The session's end waits a moment,
//! two seconds at most, for a copy not yet handed to its copier, which the
//! process ending would otherwise lose with the thread holding it, and then
//! tells a report's diagnostics still being gathered to stop, and waits as
//! long again for the CLI they were asking to be ended with its group.
//!
//! A file to edit is the exception to all of that. It goes to `$VISUAL` or
//! `$EDITOR` — read into words with its quotes as a shell would, and run with
//! no shell, the path its last argument — on the terminal the shell lends it,
//! in the session's own process group so that it may read the terminal, and
//! is waited on — this
//! process stopping whenever the editor stops, so that the operator's
//! job-control shell sees the job stop and can continue it. Where
//! neither is set it goes to `open -t` on macOS, which opens a file in the
//! text editor whatever kind it is, and to `vi` elsewhere. It never goes to
//! the opener: `open` and `xdg-open` dispatch on the file's kind, and run a
//! `.command`, `.tool` or `.desktop` file a repository named rather than show
//! it.

use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use niobe_tui::desktop::{Desktop, Handoff};

/// A program and the arguments it is run with.
#[derive(Debug, Clone)]
struct Program {
    name: String,
    args: Vec<String>,
}

impl Program {
    fn new(name: &str, args: &[&str]) -> Self {
        Self {
            name: name.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }

    /// The program, started with no terminal and in a group of its own, with
    /// its input piped where `input` says so and closed otherwise.
    fn start(&self, extra: &[&str], input: bool) -> std::io::Result<Child> {
        crate::program::command(&self.name)
            .args(&self.args)
            .args(extra)
            .stdin(if input { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
    }

    /// The program run on the terminal as it is, with `path` as its last
    /// argument, waited on until it ends.
    fn run_on_the_terminal(&self, path: &str) -> Result<(), String> {
        let child = crate::program::command(&self.name)
            .args(&self.args)
            .arg(path)
            .spawn()
            .map_err(|error| format!("{} did not start: {error}", self.name))?;
        let status = ended_stopping_with(&child)
            .map_err(|error| format!("{} could not be waited on: {error}", self.name))?;
        match status.success() {
            true => Ok(()),
            false => Err(format!("{} ended with {status}", self.name)),
        }
    }
}

/// Waits for `child`, run on the terminal the shell lent it, to end, and
/// stops this process whenever it stops.
///
/// An editor stopped by Ctrl+Z — vim signals its whole process group, which
/// this process is in, and stops — holds a terminal it will read nothing
/// from until it is continued. The shell catches that signal, so without
/// this nothing the operator's job-control shell waits on would stop: it
/// waits on `niobe` alone, never takes the terminal back, and the session
/// hangs with every key going to an editor that cannot read it. Stopped
/// with the editor, `niobe` is the job the operator's shell sees stop, and
/// the `fg` that continues the job's group continues both. The editor is
/// continued as well once this process is, for a SIGCONT sent to `niobe`
/// alone.
///
/// With SIGSTOP rather than SIGTSTP for the reason the shell's own stop
/// gives in `niobe_tui::terminal::stop_until_continued`: the kernel throws
/// away a SIGTSTP that would stop a process in an orphaned group.
fn ended_stopping_with(child: &Child) -> std::io::Result<std::process::ExitStatus> {
    use std::os::unix::process::ExitStatusExt;

    let pid = rustix::process::Pid::from_child(child);
    loop {
        match rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::UNTRACED) {
            Ok(Some((_, status))) if status.stopped() => {
                // Neither can fail on a process that is this one or its own
                // unreaped child, and were one to, waiting on is still the
                // only way to the editor's end: returning would leave it
                // stopped and unreaped.
                let _ = rustix::process::kill_process(
                    rustix::process::getpid(),
                    rustix::process::Signal::STOP,
                );
                // Continued: so is the editor, whoever was sent the SIGCONT.
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::CONT);
            }
            Ok(Some((_, status))) => {
                return Ok(std::process::ExitStatus::from_raw(status.as_raw()));
            }
            // Asked without NOHANG, so only a child already reaped says
            // nothing, which cannot be: it is this function's to reap.
            Ok(None) => return Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// The text editor a file is edited in: the first of `visual` and `editor`
/// that names a program, read into words as [`shell_words`] reads them, and
/// otherwise the platform's, `open -t` on macOS and `vi` elsewhere.
fn editor_from(visual: Option<&str>, editor: Option<&str>, macos: bool) -> Program {
    let named = [visual, editor].into_iter().flatten().find_map(|named| {
        let mut words = shell_words(named).into_iter();
        let name = words.next().filter(|name| !name.is_empty())?;
        Some(Program {
            name,
            args: words.collect(),
        })
    });
    match (named, macos) {
        (Some(named), _) => named,
        (None, true) => Program::new("open", &["-t"]),
        (None, false) => Program::new("vi", &[]),
    }
}

/// The words of `line` as a POSIX shell splits and unquotes them, with
/// nothing expanded: separated by unquoted whitespace, a single-quoted run
/// taken as written, a double-quoted one with a backslash escaping only `$`,
/// `` ` ``, `"`, `\` and a line break, and a backslash outside quotes
/// escaping whatever follows it.
///
/// `$VISUAL` and `$EDITOR` are written for a shell — git, `crontab -e` and
/// `less` hand them to one — so an editor at a path with a space in it is
/// quoted, as is the empty alternate editor of `emacsclient -a ''`. Read
/// here rather than by `sh`, so that nothing else in the value, a `$` or a
/// `;`, does anything. A quote left open is closed at the end.
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    // `None` between words; `Some` from the first character of one, a quote
    // included, so that `''` is a word that is empty.
    let mut word: Option<String> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => words.extend(word.take()),
            '\'' => {
                let word = word.get_or_insert_with(String::new);
                word.extend(chars.by_ref().take_while(|&c| c != '\''));
            }
            '"' => {
                let word = word.get_or_insert_with(String::new);
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some(next @ ('$' | '`' | '"' | '\\')) => word.push(next),
                            Some('\n') => {}
                            Some(next) => {
                                word.push('\\');
                                word.push(next);
                            }
                            None => word.push('\\'),
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => match chars.next() {
                Some('\n') => {}
                Some(next) => word.get_or_insert_with(String::new).push(next),
                None => word.get_or_insert_with(String::new).push('\\'),
            },
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    words.extend(word);
    words
}

/// The text editor this process's environment names, or the platform's.
fn platform_editor() -> Program {
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    editor_from(
        visual.as_deref(),
        editor.as_deref(),
        cfg!(target_os = "macos"),
    )
}

/// The programs that put text on the clipboard on this platform, in the order
/// they are tried.
fn platform_copiers() -> Vec<Program> {
    copiers_for(
        cfg!(target_os = "macos"),
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        std::env::var_os("DISPLAY").as_deref(),
    )
}

/// The copiers for a session on macOS where `macos` says so, or else under
/// the Wayland compositor `wayland` names and the X server `display` names.
///
/// A Linux copier is tried only where its display server is running: one
/// that cannot reach a clipboard still starts and takes the text, then exits
/// with an error nothing reports. `wl-copy` installed beside an X
/// session, or either over SSH, would then be the copier chosen and the text
/// would be lost, while the next copier, which could have taken it, is never
/// tried. A variable that is set and empty names no display.
fn copiers_for(macos: bool, wayland: Option<&OsStr>, display: Option<&OsStr>) -> Vec<Program> {
    if macos {
        return vec![Program::new("pbcopy", &[])];
    }
    let named = |var: Option<&OsStr>| var.is_some_and(|value| !value.is_empty());
    let mut copiers = Vec::new();
    if named(wayland) {
        copiers.push(Program::new("wl-copy", &[]));
    }
    if named(display) {
        copiers.push(Program::new("xclip", &["-selection", "clipboard"]));
        copiers.push(Program::new("xsel", &["--clipboard", "--input"]));
    }
    copiers
}

/// The program that opens a link on this platform.
fn platform_opener() -> Program {
    if cfg!(target_os = "macos") {
        Program::new("open", &[])
    } else {
        Program::new("xdg-open", &[])
    }
}

/// The schemes a link is handed to the opener in. Every other scheme is
/// refused, because the opener dispatches on it: `file:` runs an application
/// or a `.command`, `smb:` and `afp:` mount a share and offer it the
/// operator's credentials, and an application's own scheme does what that
/// application lets a link do.
const SCHEMES: [&str; 2] = ["https://", "http://"];

/// The kind of file the opener is handed: a config file, the only file the
/// shell offers to open. Every other kind is refused, since the opener runs
/// a `.command`, `.terminal`, `.fileloc` or `.desktop` file rather than
/// show it.
const OPENED_FILES: &str = "toml";

/// Whether `link` may go to the opener, as far as the link itself says: a
/// web link with nothing in it that is not printable ASCII, so what opens is
/// what was drawn, or the whole path of a config file — which
/// [`still_openable`] looks at on the disk, off the loop's thread.
fn may_open(link: &str) -> Result<(), String> {
    if !link.chars().all(|c| c.is_ascii() && !c.is_ascii_control()) {
        return Err("it holds characters a link is not drawn with".to_owned());
    }
    if is_web(link) {
        return Ok(());
    }
    let path = std::path::Path::new(link);
    if !path.is_absolute() {
        return Err("only a web link or a config file is opened".to_owned());
    }
    if path.extension().and_then(std::ffi::OsStr::to_str) != Some(OPENED_FILES) {
        return Err("only a config file is opened".to_owned());
    }
    Ok(())
}

/// Whether `link` is a web link, in a scheme of [`SCHEMES`].
fn is_web(link: &str) -> bool {
    SCHEMES.iter().any(|scheme| link.starts_with(scheme))
}

/// Whether `link`, which [`may_open`] let through, may go to the opener
/// now: a web link, or a config file that is, now, a regular file and not a
/// link.
///
/// The shell hands over only such things, but it looked at a file when the
/// session started, and the repository can have replaced it since — a branch
/// switched mid-session can make a committed config file a link to a script.
/// So it is looked at again as it is handed to the opener, on the thread
/// that starts it: a look at the disk can wait on a security agent, which
/// the loop would spend not drawing.
fn still_openable(link: &str) -> Result<(), String> {
    if is_web(link) {
        return Ok(());
    }
    match std::fs::symlink_metadata(link) {
        Ok(meta) if meta.file_type().is_file() => Ok(()),
        Ok(_) => Err("it is no longer a file, but a link or a directory".to_owned()),
        Err(error) => Err(format!("it cannot be read: {error}")),
    }
}

/// The desktop the session runs on.
#[derive(Debug)]
pub struct System {
    copiers: Vec<Program>,
    opener: Program,
    editor: Program,
    diagnostics: Option<Diagnostics>,
    /// Where the threads that start the programs say which did not start,
    /// and where the loop reads it.
    failures: (Sender<Failure>, Receiver<Failure>),
    /// The thread that hands copies to a copier one at a time, started with
    /// the first copy.
    copying: Option<Sender<Queued>>,
    /// The copies asked for and not yet handed to their copier, which the
    /// session's end waits a moment for.
    handing: Handing,
}

/// How long the session's end waits for the copies not yet handed over. A
/// copier starts in a few milliseconds, and in more than a second where a
/// security agent looks at each program started; the end waits only while a
/// copy is on its way, so a quit with none is not held at all.
const HANDING_PATIENCE: Duration = Duration::from_secs(2);

/// How many copies are on their way to a copier, shared with the threads
/// handing them over.
#[derive(Debug, Default, Clone)]
struct Handing(Arc<(Mutex<usize>, Condvar)>);

impl Handing {
    /// One more copy on its way, until what is returned is dropped.
    fn started(&self) -> Handed {
        if let Ok(mut count) = self.0.0.lock() {
            *count = count.saturating_add(1);
        }
        Handed(self.clone())
    }

    /// Waits up to `patience` for every copy on its way to be handed over.
    fn settled(&self, patience: Duration) {
        let (count, changed) = &*self.0;
        if let Ok(count) = count.lock() {
            // Poisoned or timed out, the session ends all the same.
            let _ = changed.wait_timeout_while(count, patience, |count| *count > 0);
        }
    }
}

/// A copy on its way to a copier, until dropped: once it has been handed
/// over, or could not be.
#[derive(Debug)]
struct Handed(Handing);

impl Drop for Handed {
    fn drop(&mut self) {
        let (count, changed) = &*self.0.0;
        if let Ok(mut count) = count.lock() {
            *count = count.saturating_sub(1);
        }
        changed.notify_all();
    }
}

impl Drop for System {
    /// The session is ending, and the process with it: a copy whose thread
    /// has not yet handed the text to its copier would be lost with it, the
    /// operator having copied and quit at once. A report's diagnostics still
    /// being gathered after that are told to stop, and waited for while the
    /// CLI they were asking is ended, which would otherwise outlive the
    /// process in a process group of its own.
    fn drop(&mut self) {
        self.handing.settled(HANDING_PATIENCE);
        if let Some(diagnostics) = &self.diagnostics {
            diagnostics.ending.store(true, Ordering::SeqCst);
            diagnostics.making.settled(HANDING_PATIENCE);
        }
    }
}

/// What was handed over and did not start, and why, in the operator's words.
type Failure = (Handoff, String);

/// What the clipboard is asked to take, in its turn.
enum Clip {
    /// Text the operator copied.
    Text(String),
    /// A report of a problem: its diagnostics block, made by `diagnostics`
    /// once its turn comes, and the form at `link`, opened with `opener` once
    /// the block is on the clipboard.
    Report {
        diagnostics: Diagnostics,
        opener: Program,
        link: String,
    },
}

impl Clip {
    /// What goes on the clipboard: for a report, gathered now, on the
    /// clipboard's thread, which takes seconds — and nothing where the
    /// session ended meanwhile, which cut the block short and leaves nobody
    /// to paste it.
    fn text(&self) -> Option<String> {
        match self {
            Self::Text(text) => Some(text.clone()),
            Self::Report { diagnostics, .. } => {
                let block = diagnostics.gather();
                (!diagnostics.has_ended()).then_some(block)
            }
        }
    }

    /// What is said where no copier would start, for `reason`.
    fn refused(self, reason: String) -> Failure {
        match self {
            Self::Text(text) => (Handoff::Copy(text), reason),
            Self::Report { link, .. } => (Handoff::Report(link), pasted(reason)),
        }
    }

    /// What follows once a copier has taken it: a report's form is opened,
    /// since a form the operator cannot paste into asks for the very thing
    /// they were not given. The opener is waited on by a thread of its own:
    /// `xdg-open` can wait as long as the browser it starts runs, which the
    /// copies after it would wait on too.
    fn taken(self) {
        match self {
            Self::Text(_) => {}
            Self::Report {
                diagnostics,
                opener,
                link,
            } => {
                if diagnostics.has_ended() || still_openable(&link).is_err() {
                    return;
                }
                if let Ok(mut opened) = opener.start(&[&link], false) {
                    // Without a thread to reap it, it is reaped with this
                    // process.
                    let _ = std::thread::Builder::new()
                        .name("opener".to_owned())
                        .spawn(move || opened.wait());
                }
            }
        }
    }
}

/// `reason` a report could not be put on the clipboard, with where else the
/// operator finds its block.
fn pasted(reason: String) -> String {
    format!("{reason}; `niobe doctor --json` prints the same block to paste")
}

/// Something on its way to a copier, and its place among those the
/// session's end waits for.
type Queued = (Clip, Handed);

/// Hands each of `clips` to the first of `copiers` that is installed, one
/// at a time in the order they come, each copier reaped before the next
/// starts, and says through `failures` which could not be handed over.
fn copy_in_turn(copiers: &[Program], clips: &Receiver<Queued>, failures: &Sender<Failure>) {
    for (clip, handed) in clips {
        // Made before a copier starts, since a copier closed with nothing
        // written empties the clipboard.
        let Some(text) = clip.text() else {
            continue;
        };
        let copied = match start_copier(copiers) {
            Ok(mut copier) => copied_by(&mut copier, &text, handed),
            Err(reason) => {
                drop(handed);
                Err(reason)
            }
        };
        match copied {
            Ok(true) => clip.taken(),
            Ok(false) => {}
            // The session has ended, with nobody left to tell.
            Err(reason) => {
                let _ = failures.send(clip.refused(reason));
            }
        }
    }
}

/// How long a copier is given to take its text and end. `pbcopy` takes a few
/// milliseconds, and `xclip` and `wl-copy` as long, since each leaves a child
/// behind to serve the selection and ends; one still at it past this has
/// hung — on an X server that stopped answering, say — and every copy after
/// it would wait behind it until the session ended.
const COPIER_PATIENCE: Duration = Duration::from_secs(10);

/// Hands `text` to `copier` and waits for it to end, both by
/// [`COPIER_PATIENCE`] from now: whether it said it took the text, or, where
/// it was still at either by then, why — once it and what it left in its
/// group have been ended. On time, its group is left alone: what is left in
/// it is the child serving the selection. `handed` is let go of once the text
/// is written or given up on.
fn copied_by(copier: &mut Child, text: &str, handed: Handed) -> Result<bool, String> {
    let until = Instant::now()
        .checked_add(COPIER_PATIENCE)
        .unwrap_or_else(Instant::now);
    let written = hand_over(copier, text, until);
    drop(handed);
    match written.and_then(|()| ended_by(copier, until)) {
        Ok(status) => Ok(status.success()),
        Err(reason) => {
            let _ = crate::reaping::end_and_reap(copier);
            Err(reason)
        }
    }
}

/// Why a copier was given up on.
fn gave_up() -> String {
    format!(
        "the copier did not take it within {} seconds, and was ended",
        COPIER_PATIENCE.as_secs()
    )
}

/// How `copier` ended, looked at until `until`.
fn ended_by(copier: &mut Child, until: Instant) -> Result<std::process::ExitStatus, String> {
    loop {
        match copier.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() < until => std::thread::sleep(LOOK_AGAIN),
            Ok(None) => return Err(gave_up()),
            Err(error) => return Err(format!("the copier could not be waited on: {error}")),
        }
    }
}

/// How long the clipboard's thread waits before it looks again at a copier
/// that is not reading or has not ended.
const LOOK_AGAIN: Duration = Duration::from_millis(5);

/// What makes the diagnostics block of a report of a problem, handed what
/// says the session is ending. Shared with the thread that gathers it, since
/// gathering asks the CLIs' own status commands, which take seconds.
type Gather = dyn Fn(&dyn Fn() -> bool) -> String + Send + Sync;

/// The diagnostics block of a report of a problem: what makes it, and what
/// tells it, and the session's end, that the other is done.
#[derive(Clone)]
struct Diagnostics {
    make: Arc<Gather>,
    /// Set as the session ends: a CLI being asked for the block is ended,
    /// its process group with it, and none is asked after it.
    ending: Arc<AtomicBool>,
    /// The blocks being made, which the session's end waits for once it has
    /// said it is ending, so that no CLI asked outlives the process.
    making: Handing,
}

impl Diagnostics {
    /// The block, made now, until the session says it is ending.
    fn gather(&self) -> String {
        let _making = self.making.started();
        (self.make)(&|| self.has_ended())
    }

    /// Whether the session has said it is ending.
    fn has_ended(&self) -> bool {
        self.ending.load(Ordering::SeqCst)
    }
}

impl std::fmt::Debug for Diagnostics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Diagnostics")
    }
}

impl System {
    /// The programs this platform has for the clipboard and for links, and
    /// the text editor the environment names.
    pub fn new() -> Self {
        Self {
            copiers: platform_copiers(),
            opener: platform_opener(),
            editor: platform_editor(),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        }
    }

    /// This desktop, able to put a report's diagnostics on the clipboard:
    /// `diagnostics` makes the block when a report is asked for.
    #[must_use]
    ///
    /// `diagnostics` is handed what says the session is ending, after which
    /// it is to start nothing more and end what it started.
    pub fn reporting(
        mut self,
        diagnostics: impl Fn(&dyn Fn() -> bool) -> String + Send + Sync + 'static,
    ) -> Self {
        self.diagnostics = Some(Diagnostics {
            make: Arc::new(diagnostics),
            ending: Arc::new(AtomicBool::new(false)),
            making: Handing::default(),
        });
        self
    }

    /// The copiers to try, or why there is no clipboard to copy to, which is
    /// known without starting any.
    fn copiers(&self) -> Result<Vec<Program>, String> {
        match self.copiers.is_empty() {
            true => Err(
                "neither WAYLAND_DISPLAY nor DISPLAY names a display whose clipboard to copy to"
                    .to_owned(),
            ),
            false => Ok(self.copiers.clone()),
        }
    }

    /// Puts `clip` on its way to a copier, after everything asked for before
    /// it. Started, written to and reaped on the clipboard's thread, so
    /// neither a copier slow to start nor one slow to read holds up the
    /// frame.
    fn clip(&mut self, copiers: Vec<Program>, clip: Clip) -> Result<(), String> {
        let handed = self.handing.started();
        self.copying(copiers)?
            .send((clip, handed))
            .map_err(|_| "the thread that hands copies over has ended".to_owned())
    }

    /// Where copies go to be handed to a copier, `copiers`, in turn: the
    /// thread [`copy_in_turn`] runs on, started the first time it is asked
    /// for.
    fn copying(&mut self, copiers: Vec<Program>) -> Result<Sender<Queued>, String> {
        if let Some(copying) = &self.copying {
            return Ok(copying.clone());
        }
        let (copying, copies) = channel();
        let failures = self.failures.0.clone();
        std::thread::Builder::new()
            .name("clipboard".to_owned())
            .spawn(move || copy_in_turn(&copiers, &copies, &failures))
            .map_err(|error| format!("no thread could be started to do it: {error}"))?;
        Ok(self.copying.insert(copying).clone())
    }

    /// Does `work` on a thread of its own, saying through [`Desktop::failed`]
    /// why it failed, as `handoff`, where it does: starting a program can
    /// take a second where a security agent looks at each one, which the
    /// loop that asked would spend not drawing.
    fn off_the_loop(
        &self,
        handoff: Handoff,
        work: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) -> Result<(), String> {
        let failures = self.failures.0.clone();
        std::thread::Builder::new()
            .name("desktop".to_owned())
            .spawn(move || {
                if let Err(reason) = work() {
                    // The session has ended, with nobody left to tell.
                    let _ = failures.send((handoff, reason));
                }
            })
            .map(drop)
            .map_err(|error| format!("no thread could be started to do it: {error}"))
    }
}

/// The first of `copiers` that is installed, started with its input piped,
/// or why none could be.
fn start_copier(copiers: &[Program]) -> Result<Child, String> {
    for copier in copiers {
        match copier.start(&[], true) {
            Ok(child) => return Ok(child),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("{} did not start: {error}", copier.name)),
        }
    }
    let names: Vec<&str> = copiers.iter().map(|c| c.name.as_str()).collect();
    Err(format!("this needs one of {} installed", names.join(", ")))
}

/// Writes `text` to `copier`'s input and closes it, giving up at `until`: a
/// copier that stops reading would otherwise hold the write, and the
/// clipboard's thread with it, for good. A write the copier refused some
/// other way, by ending, is left for how it ended to say.
///
/// Written without waiting, on this end of the pipe alone: the copier reads
/// its end as it would have.
fn hand_over(copier: &mut Child, text: &str, until: Instant) -> Result<(), String> {
    let Some(input) = copier.stdin.take() else {
        return Ok(());
    };
    rustix::io::ioctl_fionbio(&input, true)
        .map_err(|error| format!("the copier's input could not be written: {error}"))?;
    let mut left = text.as_bytes();
    while !left.is_empty() {
        match (&input).write(left) {
            Ok(0) => return Ok(()),
            Ok(written) => left = left.get(written..).unwrap_or_default(),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= until {
                    return Err(gave_up());
                }
                std::thread::sleep(LOOK_AGAIN);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Ok(()),
        }
    }
    Ok(())
}

impl Desktop for System {
    fn copy(&mut self, text: &str) -> Result<(), String> {
        let copiers = self.copiers()?;
        self.clip(copiers, Clip::Text(text.to_owned()))
    }

    fn open(&mut self, link: &str) -> Result<(), String> {
        may_open(link)?;
        let opener = self.opener.clone();
        let opened = link.to_owned();
        self.off_the_loop(Handoff::Open(link.to_owned()), move || {
            still_openable(&opened)?;
            let mut child = opener
                .start(&[&opened], false)
                .map_err(|error| format!("{} did not start: {error}", opener.name))?;
            let _ = child.wait();
            Ok(())
        })
    }

    fn edit(&mut self, path: &str) -> Result<(), String> {
        // The memory view hands over a whole path, which cannot read as an
        // option; anything else is refused rather than passed to the editor.
        if !std::path::Path::new(path).is_absolute() {
            return Err("it is not a file's whole path".to_owned());
        }
        self.editor.run_on_the_terminal(path)
    }

    fn report(&mut self, link: &str) -> Result<(), String> {
        let Some(diagnostics) = &self.diagnostics else {
            return Err("this session has no diagnostics to put in a report".to_owned());
        };
        may_open(link)?;
        let report = Clip::Report {
            diagnostics: diagnostics.clone(),
            opener: self.opener.clone(),
            link: link.to_owned(),
        };
        let copiers = self.copiers().map_err(pasted)?;
        // Gathered off the draw path, in its turn among the copies: the
        // block asks each CLI for its version and its login, each given
        // seconds to answer, and reads the store; a copy asked for meanwhile
        // goes on the clipboard after it, as it was asked for after it.
        self.clip(copiers, report)
    }

    fn failed(&mut self) -> Vec<(Handoff, String)> {
        self.failures.1.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    /// How long a test waits for a program it started to write what it
    /// writes. Starting `sh` takes seconds on a loaded Mac, and ten of them
    /// have run out there; the wait returns as soon as the file is written.
    const PATIENCE: Duration = Duration::from_secs(60);

    /// A directory of its own under the system's temporary one, removed when
    /// dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "niobe-desktop-{name}-{}-{:?}",
                std::process::id(),
                Instant::now()
            ));
            std::fs::create_dir_all(&dir).expect("the temporary directory is writable");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sh(script: &str) -> Program {
        Program::new("sh", &["-c", script, "sh"])
    }

    /// What `path` holds once something has written it, waiting a while for
    /// the program writing it on another thread.
    fn written(path: &std::path::Path) -> String {
        let started = Instant::now();
        while started.elapsed() < PATIENCE {
            if let Ok(text) = std::fs::read_to_string(path)
                && !text.is_empty()
            {
                return text;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("nothing was written to {}", path.display());
    }

    /// What the copier logged to `path` once it holds `lines` whole lines,
    /// waiting a while for the copiers writing it on another thread.
    fn logged(path: &std::path::Path, lines: usize) -> String {
        let started = Instant::now();
        loop {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if text.matches('\n').count() >= lines {
                return text;
            }
            assert!(
                started.elapsed() < PATIENCE,
                "the copies never reached the copier"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn text_is_handed_to_the_first_copier_that_is_installed() {
        let scratch = Scratch::new("copy");
        let out = scratch.0.join("copied");
        let mut desktop = System {
            copiers: vec![
                Program::new("niobe-no-such-copier", &[]),
                sh(&format!(
                    "cat > '{0}.part' && mv '{0}.part' '{0}'",
                    out.display()
                )),
            ],
            opener: sh("true"),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };
        assert_eq!(desktop.copy("line one\nline two"), Ok(()));
        assert_eq!(written(&out), "line one\nline two");
    }

    /// Two copies in a row leave the second on the clipboard, even where the
    /// copier the first started is slow to take it: handed over out of
    /// order, the text the operator copied last would be overwritten by the
    /// one before it.
    #[test]
    fn copies_reach_the_copier_in_the_order_they_were_asked_for() {
        let scratch = Scratch::new("order");
        let (first, log) = (scratch.0.join("first"), scratch.0.join("log"));
        let mut desktop = System {
            copiers: vec![sh(&format!(
                "if mkdir '{first}' 2>/dev/null; then sleep 2; fi\n\
                 cat >> '{log}'; echo >> '{log}'",
                first = first.display(),
                log = log.display()
            ))],
            opener: sh("true"),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };

        assert_eq!(desktop.copy("older"), Ok(()));
        assert_eq!(desktop.copy("newer"), Ok(()));

        assert_eq!(logged(&log, 2), "older\nnewer\n");
    }

    /// A copier that hangs — an X server that stopped answering — is given
    /// up on at a deadline, with what it left in its group, and said: the
    /// copies after it are not held behind it until the session ends.
    #[test]
    fn a_copier_that_hangs_is_ended_and_said_and_the_copies_after_it_go_on() {
        copies_go_on_past_a_copier_that_hangs("stuck");
    }

    /// The same, where the text is more than the pipe holds and the copier
    /// never reads it: the write itself is what is given up on.
    #[test]
    fn a_copier_that_never_reads_a_long_text_is_ended_and_said_and_the_copies_after_it_go_on() {
        copies_go_on_past_a_copier_that_hangs(&"stuck".repeat(1 << 18));
    }

    /// Copies `stuck` to a copier that hangs without reading it, then another
    /// text, and checks that the second reaches the clipboard, the first is
    /// said to have failed, and the hung copier's group is gone.
    fn copies_go_on_past_a_copier_that_hangs(stuck: &str) {
        let scratch = Scratch::new("hung");
        let (first, log, group) = (
            scratch.0.join("first"),
            scratch.0.join("log"),
            scratch.0.join("group"),
        );
        let mut desktop = System {
            copiers: vec![sh(&format!(
                "if mkdir '{first}' 2>/dev/null; then \
                 echo $$ > '{group}.new'; mv '{group}.new' '{group}'; sleep 600; fi\n\
                 cat >> '{log}'; echo >> '{log}'",
                first = first.display(),
                group = group.display(),
                log = log.display()
            ))],
            opener: sh("true"),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };

        assert_eq!(desktop.copy(stuck), Ok(()));
        assert_eq!(desktop.copy("after"), Ok(()));

        assert_eq!(logged(&log, 1), "after\n");
        let (handoff, why) = failure(&mut desktop);
        assert_eq!(handoff, Handoff::Copy(stuck.to_owned()));
        assert!(why.contains("did not take"), "{why}");
        let group = std::fs::read_to_string(&group)
            .ok()
            .and_then(|read| read.trim().parse().ok())
            .and_then(rustix::process::Pid::from_raw)
            .expect("the hung copier wrote its number");
        assert_eq!(
            rustix::process::test_kill_process_group(group),
            Err(rustix::io::Errno::SRCH),
            "what the hung copier left running outlived it"
        );
    }

    /// Where the copy that [`a_copy_asked_for_as_the_session_ends_still_reaches_the_copier`]
    /// runs again goes, naming the file its copier writes.
    const COPIED_AS_IT_ENDED: &str = "NIOBE_TEST_COPIED_AS_IT_ENDED";

    /// A copy asked for just before the session ends still reaches its
    /// copier: the copier is started on a thread of its own, which the
    /// process ending would take with it, so the end waits a moment for a
    /// copy not yet handed over. Run again as a process of its own, which
    /// copies and then exits at once, as a quit does.
    #[test]
    fn a_copy_asked_for_as_the_session_ends_still_reaches_the_copier() {
        if let Some(out) = std::env::var_os(COPIED_AS_IT_ENDED) {
            let out = PathBuf::from(out);
            let mut desktop = System {
                copiers: vec![sh(&format!(
                    "cat > '{0}.part' && mv '{0}.part' '{0}'",
                    out.display()
                ))],
                opener: sh("true"),
                editor: sh("true"),
                diagnostics: None,
                failures: channel(),
                copying: None,
                handing: Handing::default(),
            };
            let copied = desktop.copy("copied as the session ended");
            drop(desktop);
            std::process::exit(i32::from(copied.is_err()));
        }
        let scratch = Scratch::new("ended");
        let out = scratch.0.join("copied");
        let status = std::process::Command::new(
            std::env::current_exe().expect("a test binary knows where it is"),
        )
        .args([
            "--exact",
            "desktop::tests::a_copy_asked_for_as_the_session_ends_still_reaches_the_copier",
        ])
        .env(COPIED_AS_IT_ENDED, &out)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("the test binary runs again");

        assert!(status.success(), "{status}");
        assert_eq!(written(&out), "copied as the session ended");
    }

    fn copier_names(macos: bool, wayland: Option<&str>, display: Option<&str>) -> Vec<String> {
        copiers_for(macos, wayland.map(OsStr::new), display.map(OsStr::new))
            .iter()
            .map(|program| program.name.clone())
            .collect()
    }

    #[test]
    fn a_linux_copier_is_tried_only_where_its_display_server_is_running() {
        assert_eq!(
            copier_names(false, None, Some(":0")),
            ["xclip", "xsel"],
            "under X, wl-copy is installed alongside but cannot reach a clipboard"
        );
        assert_eq!(copier_names(false, Some("wayland-0"), None), ["wl-copy"]);
        assert_eq!(
            copier_names(false, Some("wayland-0"), Some(":0")),
            ["wl-copy", "xclip", "xsel"]
        );
        assert_eq!(
            copier_names(false, Some(""), Some("")),
            Vec::<String>::new(),
            "an empty variable names no display"
        );
        assert_eq!(copier_names(true, None, None), ["pbcopy"]);
    }

    #[test]
    fn a_session_with_no_display_to_copy_to_says_so_rather_than_name_programs() {
        let mut desktop = System {
            copiers: copiers_for(false, None, None),
            opener: sh("true"),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };
        let refused = desktop
            .copy("text")
            .expect_err("there is no clipboard to copy to");
        assert!(refused.contains("WAYLAND_DISPLAY"), "{refused}");
        assert!(refused.contains("DISPLAY"), "{refused}");
    }

    /// What `desktop` says failed after it was handed over, waiting a while
    /// for the thread that starts the program to say it.
    fn failure(desktop: &mut System) -> (Handoff, String) {
        let started = Instant::now();
        while started.elapsed() < PATIENCE {
            if let Some(failed) = desktop.failed().into_iter().next() {
                return failed;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("nothing was said to have failed");
    }

    /// The copier is started off the caller's thread, the loop's, where
    /// starting a program can take a second: the copy returns before it is
    /// known whether one is installed, and which it needs is said after.
    #[test]
    fn a_clipboard_with_no_copier_installed_says_which_it_needs() {
        let mut desktop = System {
            copiers: vec![Program::new("niobe-no-such-copier", &[])],
            opener: sh("true"),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };

        assert_eq!(desktop.copy("text"), Ok(()));

        let (handoff, refused) = failure(&mut desktop);
        assert_eq!(handoff, Handoff::Copy("text".to_owned()));
        assert!(refused.contains("niobe-no-such-copier"), "{refused}");
    }

    /// The opener is started off the caller's thread too, and one that does
    /// not start is said after.
    #[test]
    fn an_opener_that_does_not_start_is_said_after_the_open_returns() {
        let mut desktop = System {
            copiers: Vec::new(),
            opener: Program::new("niobe-no-such-opener", &[]),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };

        assert_eq!(desktop.open("https://example.com/"), Ok(()));

        let (handoff, said) = failure(&mut desktop);
        assert_eq!(handoff, Handoff::Open("https://example.com/".to_owned()));
        assert!(
            said.contains("niobe-no-such-opener did not start"),
            "{said}"
        );
    }

    #[test]
    fn a_link_is_handed_to_the_opener_as_one_argument() {
        let scratch = Scratch::new("open");
        let out = scratch.0.join("opened");
        let mut desktop = System {
            copiers: Vec::new(),
            opener: sh(&format!("printf '%s' \"$1\" > '{}'", out.display())),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };
        assert_eq!(desktop.open("https://example.com/a b"), Ok(()));
        assert_eq!(written(&out), "https://example.com/a b");
    }

    #[test]
    fn an_argument_that_would_read_as_an_option_is_not_opened() {
        let mut desktop = System {
            copiers: Vec::new(),
            opener: sh("true"),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };
        assert!(desktop.open("--help").is_err());
    }

    #[test]
    fn a_link_in_a_scheme_that_runs_a_program_or_mounts_a_share_is_not_opened() {
        let scratch = Scratch::new("schemes");
        let out = scratch.0.join("opened");
        let mut desktop = System {
            copiers: Vec::new(),
            opener: sh(&format!("printf '%s' \"$1\" > '{}'", out.display())),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };
        for link in [
            "file:///Applications/Calculator.app",
            "smb://attacker.example/share",
            "afp://attacker.example/share",
            "vscode://file/etc/passwd",
            "x-apple.systempreferences:com.apple.preference.security",
            "ssh://attacker.example",
            "tel:+15555550100",
            "javascript:alert(1)",
            "HTTPS://example.com",
            "https://example.com/\u{1b}]8;;smb://x\u{7}",
            "https://example.com/\u{202e}gpj.command",
            "tools/setup.command",
            "-a Terminal",
        ] {
            assert!(desktop.open(link).is_err(), "{link:?} was handed over");
        }
        assert!(!out.exists(), "the opener ran");
    }

    #[test]
    fn a_file_is_opened_only_where_it_is_a_config_file_and_not_a_link_when_it_is_asked_for() {
        let scratch = Scratch::new("files");
        let out = scratch.0.join("opened");
        let mut desktop = System {
            copiers: Vec::new(),
            opener: sh(&format!("printf '%s' \"$1\" > '{}'", out.display())),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };
        let script = scratch.0.join("setup.command");
        std::fs::write(&script, "#!/bin/sh\n").expect("the scratch directory is writable");
        assert!(desktop.open(&script.display().to_string()).is_err());

        // Looked at when the session started, a regular file; replaced by a
        // link to something the opener runs by the time the key is pressed,
        // as a branch switched mid-session can replace it.
        let config = scratch.0.join("config.toml");
        std::os::unix::fs::symlink(&script, &config).expect("a link can be made");
        assert_eq!(desktop.open(&config.display().to_string()), Ok(()));
        let (_, refused) = failure(&mut desktop);
        assert_eq!(refused, "it is no longer a file, but a link or a directory");
        assert!(!out.exists(), "the opener ran");

        std::fs::remove_file(&config).expect("the link is removed");
        std::fs::write(&config, "theme = \"cyber\"\n").expect("the scratch directory is writable");
        assert_eq!(desktop.open(&config.display().to_string()), Ok(()));
        assert_eq!(written(&out), config.display().to_string());
    }

    /// Whether a config file is still a file is looked at on the opener's
    /// thread, not the caller's — the loop's, where a look at the disk can
    /// wait a second on a security agent: the open returns before it is
    /// known, and a refusal is said after, in the words it always had.
    #[test]
    fn a_config_file_is_looked_at_off_the_callers_thread_and_refused_after() {
        let scratch = Scratch::new("looked");
        let out = scratch.0.join("opened");
        let mut desktop = System {
            copiers: Vec::new(),
            opener: sh(&format!("printf '%s' \"$1\" > '{}'", out.display())),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };
        let gone = scratch.0.join("gone.toml").display().to_string();

        assert_eq!(desktop.open(&gone), Ok(()));

        let (handoff, said) = failure(&mut desktop);
        assert_eq!(handoff, Handoff::Open(gone));
        assert!(said.starts_with("it cannot be read: "), "{said}");
        assert!(!out.exists(), "the opener ran");
    }

    fn named(program: &Program) -> (String, Vec<String>) {
        (program.name.clone(), program.args.clone())
    }

    #[test]
    fn a_file_is_edited_in_the_editor_the_environment_names_and_never_by_the_opener() {
        assert_eq!(
            named(&editor_from(Some("code --wait"), Some("vim"), true)),
            ("code".to_owned(), vec!["--wait".to_owned()])
        );
        assert_eq!(
            named(&editor_from(Some("  "), Some("nvim"), false)),
            ("nvim".to_owned(), Vec::new())
        );
        assert_eq!(
            named(&editor_from(None, None, true)),
            ("open".to_owned(), vec!["-t".to_owned()]),
            "macOS's opener is asked for its text editor, whatever the file's kind"
        );
        assert_eq!(
            named(&editor_from(None, None, false)),
            ("vi".to_owned(), Vec::new())
        );
        for program in [
            editor_from(None, None, true),
            editor_from(None, None, false),
        ] {
            let run = named(&program);
            assert_ne!(run, ("open".to_owned(), Vec::new()));
            assert_ne!(run, ("xdg-open".to_owned(), Vec::new()));
        }
    }

    #[test]
    fn an_editor_is_read_with_its_quotes_as_a_shell_reads_the_variable() {
        assert_eq!(
            named(&editor_from(
                Some("'/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl' -w"),
                None,
                true
            )),
            (
                "/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl".to_owned(),
                vec!["-w".to_owned()]
            ),
            "a quoted path with a space in it is one program"
        );
        assert_eq!(
            named(&editor_from(None, Some("emacsclient -t -a ''"), false)),
            (
                "emacsclient".to_owned(),
                vec!["-t".to_owned(), "-a".to_owned(), String::new()]
            ),
            "an empty quoted word is an empty argument, not two quote marks"
        );
        assert_eq!(
            named(&editor_from(
                Some(r#""/opt/my editor/bin/ed" --title "a \"b\" c" one\ two"#),
                None,
                false
            )),
            (
                "/opt/my editor/bin/ed".to_owned(),
                vec![
                    "--title".to_owned(),
                    "a \"b\" c".to_owned(),
                    "one two".to_owned()
                ]
            ),
            "double quotes, escaped quotes inside them and a backslash-escaped space"
        );
        assert_eq!(
            named(&editor_from(Some("''"), Some("nano"), false)),
            ("nano".to_owned(), Vec::new()),
            "a variable whose program is an empty word names none"
        );
    }

    #[test]
    fn a_file_to_edit_is_the_editors_last_argument_and_is_waited_on() {
        let scratch = Scratch::new("edit");
        let out = scratch.0.join("edited");
        let mut desktop = System {
            copiers: Vec::new(),
            opener: sh("exit 1"),
            editor: sh(&format!("printf '%s' \"$1\" > '{}'", out.display())),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };
        let path = scratch.0.join("tools").join("setup.command");
        assert_eq!(desktop.edit(&path.display().to_string()), Ok(()));
        // Waited on: written by the time the edit returns.
        assert_eq!(
            std::fs::read_to_string(&out).expect("the editor ran before edit returned"),
            path.display().to_string()
        );
    }

    #[test]
    fn an_editor_that_fails_or_a_path_that_is_not_whole_says_so() {
        let mut desktop = System {
            copiers: Vec::new(),
            opener: sh("true"),
            editor: sh("exit 3"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        };
        let failed = desktop
            .edit("/work/CLAUDE.md")
            .expect_err("the editor failed");
        assert!(failed.contains("sh ended"), "{failed}");
        assert!(desktop.edit("--help").is_err());
        assert!(desktop.edit("CLAUDE.md").is_err());
    }

    /// Quitting while a report's diagnostics are gathered ends what gathers
    /// them: the session's end tells the gathering to stop, and waits for it
    /// to, so no CLI it asked — in a process group of its own — outlives the
    /// process.
    #[test]
    fn a_report_still_gathering_as_the_session_ends_is_told_to_stop_and_waited_for() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (began, gathering) = std::sync::mpsc::channel::<()>();
        let began = std::sync::Mutex::new(began);
        let stopped = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&stopped);
        let mut desktop = System {
            copiers: vec![sh("cat > /dev/null")],
            opener: sh("true"),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        }
        .reporting(move |ending| {
            if let Ok(began) = began.lock() {
                let _ = began.send(());
            }
            // A CLI that never answers, asked until the session ends.
            let until = Instant::now() + PATIENCE;
            while !ending() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            // Ending it takes a moment, which the session's end waits for.
            std::thread::sleep(Duration::from_millis(100));
            seen.store(ending(), Ordering::SeqCst);
            String::new()
        });
        assert_eq!(desktop.report("https://example.com/issues/new"), Ok(()));
        gathering
            .recv_timeout(PATIENCE)
            .expect("the diagnostics began to be gathered");

        drop(desktop);

        assert!(
            stopped.load(Ordering::SeqCst),
            "the gathering was not told to stop, or not waited for"
        );
    }

    /// A report cut short by the session's end has only part of its block:
    /// that part is not put on the clipboard over what the operator had
    /// there, nor the form opened as the process goes.
    #[test]
    fn a_report_cut_short_by_the_sessions_end_is_neither_copied_nor_opened() {
        let scratch = Scratch::new("report-cut");
        let copied = scratch.0.join("copied");
        let opened = scratch.0.join("opened");
        let (began, gathering) = std::sync::mpsc::channel::<()>();
        let began = std::sync::Mutex::new(began);
        let mut desktop = System {
            copiers: vec![sh(&format!("cat > '{}'", copied.display()))],
            opener: sh(&format!("printf '%s' \"$1\" > '{}'", opened.display())),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        }
        .reporting(move |ending| {
            if let Ok(began) = began.lock() {
                let _ = began.send(());
            }
            let until = Instant::now() + PATIENCE;
            while !ending() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            "part of the diagnostics".to_owned()
        });
        assert_eq!(desktop.report("https://example.com/issues/new"), Ok(()));
        gathering
            .recv_timeout(PATIENCE)
            .expect("the diagnostics began to be gathered");

        drop(desktop);

        // Whatever the clipboard's thread would do next it does at once.
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until {
            assert!(!copied.exists(), "the part gathered was copied");
            assert!(!opened.exists(), "the form was opened");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_report_returns_before_its_diagnostics_are_gathered_and_opens_the_form_once_they_are_copied()
     {
        let scratch = Scratch::new("report");
        let copied = scratch.0.join("copied");
        let opened = scratch.0.join("opened");
        // The diagnostics wait for a word the test sends only once `report`
        // has returned, as gathering them waits on the CLIs' status commands,
        // which take seconds: a report that gathered them on the draw path
        // would hold the screen until they gave up.
        let (go, gathering) = std::sync::mpsc::channel::<()>();
        let gathering = std::sync::Mutex::new(gathering);
        let mut desktop = System {
            copiers: vec![sh(&format!(
                "cat > '{0}.part' && mv '{0}.part' '{0}'",
                copied.display()
            ))],
            opener: sh(&format!(
                "test -f '{}' && printf '%s' \"$1\" > '{}'",
                copied.display(),
                opened.display()
            )),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        }
        .reporting(move |_| {
            let waited = gathering
                .lock()
                .map(|gathering| gathering.recv_timeout(Duration::from_secs(5)));
            match waited {
                Ok(Ok(())) => "the diagnostics".to_owned(),
                _ => "gathered while the screen waited".to_owned(),
            }
        });

        assert_eq!(desktop.report("https://example.com/issues/new"), Ok(()));
        let _ = go.send(());

        assert_eq!(written(&copied), "the diagnostics");
        assert_eq!(written(&opened), "https://example.com/issues/new");
    }

    /// A copy asked for while a report gathers its diagnostics is what the
    /// clipboard keeps: the report was asked for first, so its block, slow
    /// as it is to make, must not land on top of the text copied after it.
    #[test]
    fn a_copy_made_while_a_report_gathers_is_not_overwritten_by_it() {
        let scratch = Scratch::new("report-order");
        let log = scratch.0.join("log");
        let mut desktop = System {
            copiers: vec![sh(&format!("cat >> '{0}'; echo >> '{0}'", log.display()))],
            opener: sh("true"),
            editor: sh("true"),
            diagnostics: None,
            failures: channel(),
            copying: None,
            handing: Handing::default(),
        }
        .reporting(|_| {
            std::thread::sleep(Duration::from_secs(2));
            "the diagnostics".to_owned()
        });

        assert_eq!(desktop.report("https://example.com/issues/new"), Ok(()));
        assert_eq!(desktop.copy("copied after"), Ok(()));

        assert_eq!(logged(&log, 2), "the diagnostics\ncopied after\n");
    }

    #[test]
    fn a_report_is_refused_by_a_desktop_that_cannot_make_the_diagnostics() {
        let mut desktop = System::new();

        let said = desktop
            .report("https://example.invalid/issues/new")
            .expect_err("there is nothing to put in a report");

        assert!(said.contains("no diagnostics"), "{said}");
    }
}
