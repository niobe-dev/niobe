// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The operator's shell on a pseudo-terminal, for the Terminal view.
//!
//! The shell is started through `niobe` itself, with [`PTY_VAR`] naming the
//! terminal's other end ([`trampoline`]): that process leads a session of
//! its own, opens the terminal, makes it the session's controlling terminal
//! and its standard input and output, and becomes the shell. Every call it
//! makes is a safe one, so nothing runs between fork and exec, and the
//! shell's session is one process group the reaper is told of, ended with
//! the session as a `!` command's is.
//!
//! What the shell prints is read on a thread of its own into a `vt100`
//! screen, which the loop is handed as plain cells only when it changed;
//! what is typed is written on another, so a shell that does not read never
//! holds up the screen. Starting the shell is done off the loop too, since
//! starting a program can wait seconds where a security agent looks at it.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use niobe_tui::console::{Cell, Colour, Console, Screen, Size, State};

use crate::reaper::Reaper;

/// The environment variable that names the terminal's other end to the
/// `niobe` started as the trampoline, whose one argument is the shell.
pub const PTY_VAR: &str = "NIOBE_PTY";

/// What the shell's terminal says it is, which `vt100` reads as an xterm.
const TERM: &str = "xterm-256color";

/// The largest terminal the shell is given, whatever the view asks for: a
/// screen is copied whole each time it changes.
const MOST: Size = Size {
    columns: 1000,
    rows: 500,
};

/// How long the shell's session is given to end on its hangup before what
/// is left of it is killed.
const GRACE: Duration = Duration::from_millis(500);

/// Becomes the shell, where `niobe` was started as the trampoline with
/// [`PTY_VAR`] set and one argument; `None` otherwise. Before anything else
/// is read, so the shell starts as soon as it would have without it.
pub fn trampolined() -> Option<ExitCode> {
    let terminal = std::env::var_os(PTY_VAR)?;
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (Some(shell), None) => Some(trampoline(&terminal, &shell)),
        _ => None,
    }
}

/// Leads a session of its own, takes `terminal` as its controlling terminal
/// and its standard input, output and error, and becomes `shell` as a login
/// shell. Comes back only where it could not, with what to exit with.
fn trampoline(terminal: &OsStr, shell: &OsStr) -> ExitCode {
    use std::os::unix::process::CommandExt;

    if rustix::process::setsid().is_err() {
        return ExitCode::from(126);
    }
    let Ok(opened) = rustix::fs::open(
        terminal,
        rustix::fs::OFlags::RDWR,
        rustix::fs::Mode::empty(),
    ) else {
        return ExitCode::from(126);
    };
    // Linux makes the terminal a session leader opens its controlling one;
    // macOS needs asking. Without it the shell still runs, with no job
    // control, so a refusal is not the end of it.
    let _ = rustix::process::ioctl_tiocsctty(&opened);
    let put = rustix::stdio::dup2_stdin(&opened)
        .and_then(|()| rustix::stdio::dup2_stdout(&opened))
        .and_then(|()| rustix::stdio::dup2_stderr(&opened));
    if put.is_err() {
        return ExitCode::from(126);
    }
    drop(opened);
    let name = Path::new(shell)
        .file_name()
        .map_or_else(|| OsString::from("sh"), OsStr::to_owned);
    let mut login = OsString::from("-");
    login.push(name);
    let failed = Command::new(shell).arg0(login).env_remove(PTY_VAR).exec();
    let _ = writeln!(
        std::io::stderr(),
        "niobe: cannot start {}: {failed}",
        shell.display()
    );
    ExitCode::from(127)
}

/// The shell the operator logs in with, by its path: `SHELL` where it names
/// an absolute path, and `/bin/sh` otherwise.
fn login_shell(named: Option<OsString>) -> PathBuf {
    named
        .map(PathBuf::from)
        .filter(|shell| shell.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

/// What the loop asks of the thread that owns the shell's terminal.
#[derive(Debug)]
enum Order {
    Write(Vec<u8>),
    Resize(Size),
}

/// The most bytes of a title a program sets that are kept.
const LONGEST_TITLE: usize = 256;

/// What a program asks of its terminal beside drawing: the title it sets,
/// and the answers to what it asks the terminal, to be written back.
#[derive(Debug, Default)]
struct Heard {
    title: String,
    replies: Vec<u8>,
}

impl vt100::Callbacks for Heard {
    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        let title = String::from_utf8_lossy(title);
        self.title = title
            .chars()
            .filter(|c| !c.is_control())
            .scan(0, |taken, c| {
                *taken += c.len_utf8();
                (*taken <= LONGEST_TITLE).then_some(c)
            })
            .collect();
    }

    /// Answers where the cursor is and what the terminal is, which a shell
    /// or an editor may wait on before it draws anything.
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        first: Option<u8>,
        _second: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        let only = match params {
            [] => Some(0),
            [[one]] => Some(*one),
            _ => None,
        };
        match (first, c, only) {
            (None, 'n', Some(6)) => {
                let (row, column) = screen.cursor_position();
                let report = format!(
                    "\x1b[{};{}R",
                    row.saturating_add(1),
                    column.saturating_add(1)
                );
                self.replies.extend_from_slice(report.as_bytes());
            }
            (None, 'n', Some(5)) => self.replies.extend_from_slice(b"\x1b[0n"),
            (None, 'c', Some(0)) => self.replies.extend_from_slice(b"\x1b[?1;2c"),
            (Some(b'>'), 'c', Some(0)) => self.replies.extend_from_slice(b"\x1b[>0;0;0c"),
            _ => {}
        }
    }
}

/// What the threads share: the screen as read, and whether it moved since
/// the loop last took it.
struct Shared {
    parser: vt100::Parser<Heard>,
    state: State,
    changed: bool,
}

// By hand: the parser says nothing of itself.
impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("state", &self.state)
            .field("changed", &self.changed)
            .finish_non_exhaustive()
    }
}

/// A parser for a terminal of `size`, keeping no scrollback.
fn parser(size: Size) -> vt100::Parser<Heard> {
    vt100::Parser::new_with_callbacks(rows(size), columns(size), 0, Heard::default())
}

fn rows(size: Size) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(size.rows).unwrap_or(std::num::NonZeroU16::MIN)
}

fn columns(size: Size) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(size.columns).unwrap_or(std::num::NonZeroU16::MIN)
}

type Held = Arc<Mutex<Shared>>;

fn lock(held: &Held) -> std::sync::MutexGuard<'_, Shared> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The operator's shell on a pseudo-terminal, started in `root` the first
/// time the view asks.
#[derive(Debug)]
pub struct Pty {
    root: PathBuf,
    reaper: Option<Reaper>,
    held: Option<Held>,
    orders: Option<Sender<Order>>,
    /// The thread that owns each shell started, the one running last.
    owners: Vec<std::thread::JoinHandle<()>>,
}

impl Pty {
    /// A shell to start in `root`, its session told to `reaper` where there
    /// is one, so that a session killed outright leaves nothing of it.
    pub fn new(root: &Path, reaper: Option<Reaper>) -> Self {
        Self {
            root: root.to_owned(),
            reaper,
            held: None,
            orders: None,
            owners: Vec::new(),
        }
    }

    fn send(&self, order: Order) {
        if let Some(orders) = &self.orders {
            // A thread that has gone has a shell that has ended, which the
            // screen says.
            let _ = orders.send(order);
        }
    }
}

impl Console for Pty {
    fn start(&mut self, size: Size) {
        if self
            .held
            .as_ref()
            .is_some_and(|held| !matches!(lock(held).state, State::Ended(_) | State::Failed(_)))
        {
            return;
        }
        // The shell before ended: closing its orders lets its thread end what
        // it left in its session, which is not waited for here, on the loop.
        self.orders = None;
        self.owners.retain(|owner| !owner.is_finished());
        let size = bounded(size);
        let held: Held = Arc::new(Mutex::new(Shared {
            parser: parser(size),
            state: State::Starting,
            changed: true,
        }));
        let (orders, taken) = std::sync::mpsc::channel();
        let started = Started {
            root: self.root.clone(),
            reaper: self.reaper.clone(),
            held: Arc::clone(&held),
            size,
        };
        let owner = std::thread::Builder::new()
            .name("console".to_owned())
            .spawn(move || started.run(&taken));
        match owner {
            Ok(owner) => self.owners.push(owner),
            Err(error) => {
                let mut shared = lock(&held);
                shared.state = State::Failed(format!("cannot start a thread for it: {error}"));
                shared.changed = true;
            }
        }
        self.held = Some(held);
        self.orders = Some(orders);
    }

    fn write(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.send(Order::Write(bytes.to_owned()));
        }
    }

    fn resize(&mut self, size: Size) {
        self.send(Order::Resize(bounded(size)));
    }

    fn screen(&mut self) -> Option<Screen> {
        let held = self.held.as_ref()?;
        let mut shared = lock(held);
        if !std::mem::take(&mut shared.changed) {
            return None;
        }
        let title = shared.parser.callbacks().title.clone();
        Some(screen_of(
            shared.parser.screen(),
            &title,
            shared.state.clone(),
        ))
    }
}

impl Drop for Pty {
    /// Closes the orders, on which the owning thread hangs the shell's
    /// session up and kills what is left of it, and waits for that.
    fn drop(&mut self) {
        self.orders = None;
        for owner in self.owners.drain(..) {
            let _ = owner.join();
        }
    }
}

/// `size`, at least a cell and no more than [`MOST`].
fn bounded(size: Size) -> Size {
    Size {
        columns: size.columns.clamp(1, MOST.columns),
        rows: size.rows.clamp(1, MOST.rows),
    }
}

/// What the owning thread starts with.
struct Started {
    root: PathBuf,
    reaper: Option<Reaper>,
    held: Held,
    size: Size,
}

impl Started {
    /// Starts the shell and carries out what the loop asks until it lets
    /// go, then ends the shell's session.
    fn run(mut self, orders: &Receiver<Order>) {
        let (master, leader) = match self.spawn() {
            Ok(started) => started,
            Err(why) => {
                let mut shared = lock(&self.held);
                shared.state = State::Failed(why);
                shared.changed = true;
                return;
            }
        };
        let mut writer = master;
        for order in orders {
            match order {
                Order::Write(bytes) => {
                    // A shell that has gone takes nothing, which its screen
                    // already says.
                    let _ = writer.write_all(&bytes);
                }
                Order::Resize(size) => {
                    let _ = rustix::termios::tcsetwinsize(&writer, winsize(size));
                    let mut shared = lock(&self.held);
                    shared.parser.set_size(rows(size), columns(size));
                    shared.changed = true;
                }
            }
        }
        end_session(leader, self.reaper.as_ref());
    }

    /// Opens the terminal, starts the trampoline on it, and starts the
    /// threads that read what the shell prints and wait for its end. Gives
    /// back the terminal's end to write to and the leader of the shell's
    /// session.
    fn spawn(&mut self) -> Result<(std::fs::File, u32), String> {
        let master =
            rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
                .map_err(|error| format!("cannot open a terminal for it: {error}"))?;
        rustix::pty::grantpt(&master)
            .and_then(|()| rustix::pty::unlockpt(&master))
            .map_err(|error| format!("cannot open a terminal for it: {error}"))?;
        // macOS `posix_openpt` takes no O_CLOEXEC: a shell that inherited
        // this end would hold its own terminal open, and never see it close.
        rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC)
            .map_err(|error| format!("cannot open a terminal for it: {error}"))?;
        let name = rustix::pty::ptsname(&master, Vec::new())
            .map_err(|error| format!("cannot name its terminal: {error}"))?;
        // Sized through the other end, and held open until the shell has
        // ended: on macOS the end no one has opened the other of is not a
        // terminal to size, and a read of it in the moment before the shell
        // opens it is the end of the file, which would end the reader before
        // the shell had printed a thing.
        let other = rustix::fs::open(
            name.as_c_str(),
            rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NOCTTY | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|error| format!("cannot open its terminal: {error}"))?;
        let _ = rustix::termios::tcsetwinsize(&other, winsize(self.size));
        let master = std::fs::File::from(master);
        let reader = master
            .try_clone()
            .map_err(|error| format!("cannot read its terminal: {error}"))?;
        // The reader answers what the program asks its terminal on an end of
        // its own, so the orders close when the loop lets go of them and
        // nothing the reader holds keeps the owning thread waiting on them.
        let answerer = master
            .try_clone()
            .map_err(|error| format!("cannot read its terminal: {error}"))?;

        let niobe = std::env::current_exe()
            .map_err(|error| format!("cannot find niobe to start it with: {error}"))?;
        let shell = login_shell(std::env::var_os("SHELL"));
        let mut command = Command::new(niobe);
        niobe_bridge_claude::hand_path(&mut command, std::env::var_os("PATH").as_deref());
        let child = command
            .arg(&shell)
            .env(PTY_VAR, OsStr::from_bytes(name.as_bytes()))
            .env("TERM", TERM)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", shell.display()))?;
        let leader = child.id();
        if let Some(reaper) = &self.reaper {
            reaper.watch(leader);
        }
        {
            let mut shared = lock(&self.held);
            shared.state = State::Running;
            shared.changed = true;
        }
        let held = Arc::clone(&self.held);
        let read = std::thread::Builder::new()
            .name("console-read".to_owned())
            .spawn(move || read_into(reader, answerer, &held));
        let held = Arc::clone(&self.held);
        let waited = std::thread::Builder::new()
            .name("console-wait".to_owned())
            .spawn(move || {
                wait_for(child, &held);
                drop(other);
            });
        if read.is_err() || waited.is_err() {
            end_session(leader, self.reaper.as_ref());
            return Err("cannot start the threads that read it".to_owned());
        }
        Ok((master, leader))
    }
}

/// Reads what the shell prints into the screen until its terminal closes,
/// writing the answers to what the program asked its terminal to `answerer`.
fn read_into(mut terminal: std::fs::File, mut answerer: std::fs::File, held: &Held) {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match terminal.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => {
                let answers = {
                    let mut shared = lock(held);
                    shared.parser.process(&buffer[..read]);
                    shared.changed = true;
                    std::mem::take(&mut shared.parser.callbacks_mut().replies)
                };
                if !answers.is_empty() {
                    let _ = answerer.write_all(&answers);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            // EIO once the shell and everything it started have let go of
            // the terminal.
            Err(_) => return,
        }
    }
}

/// Waits for the shell to end and says how it did.
fn wait_for(mut child: std::process::Child, held: &Held) {
    let status = child.wait();
    let mut shared = lock(held);
    shared.state = State::Ended(status.ok().and_then(|status| status.code()));
    shared.changed = true;
}

/// Hangs up the shell's session, as a terminal closing does, and kills
/// whatever of it is left once [`GRACE`] has passed.
///
/// The session, not only the shell's process group: a job the shell put in
/// the background runs in a group of its own, and dash, unlike bash, does not
/// hang its jobs up as it is hung up. A process that left the session with
/// `setsid` is not told, as with any terminal closed.
fn end_session(leader: u32, reaper: Option<&Reaper>) {
    let Some(session) = i32::try_from(leader)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return;
    };
    let members = in_session(session);
    let hung = rustix::process::kill_process_group(session, rustix::process::Signal::HUP).is_ok();
    for member in &members {
        let _ = rustix::process::kill_process(*member, rustix::process::Signal::HUP);
    }
    if hung || !members.is_empty() {
        std::thread::sleep(GRACE);
        let _ = rustix::process::kill_process_group(session, rustix::process::Signal::KILL);
        for member in in_session(session) {
            let _ = rustix::process::kill_process(member, rustix::process::Signal::KILL);
        }
    }
    if let Some(reaper) = reaper {
        reaper.forget(leader);
    }
}

/// The processes still in `session`, found by asking each `ps` lists which
/// session it is in; none where `ps` cannot be run.
fn in_session(session: rustix::process::Pid) -> Vec<rustix::process::Pid> {
    let listed = crate::program::command("ps")
        .args(["-A", "-o", "pid="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Ok(listed) = listed else {
        return Vec::new();
    };
    members_of(&listed.stdout, session, session_of)
}

/// The session the process `pid` is in, or `None` where it has gone, may not
/// be asked about, or is in none: a Linux kernel thread's session is 0,
/// which rustix's `getsid` asserts no process has and panics on.
fn session_of(pid: rustix::process::Pid) -> Option<rustix::process::Pid> {
    nix::unistd::getsid(Some(nix::unistd::Pid::from_raw(pid.as_raw_nonzero().get())))
        .ok()
        .and_then(|session| rustix::process::Pid::from_raw(session.as_raw()))
}

/// The process ids `listed` names, one to a line, that `session_of` says are
/// in `session`.
fn members_of(
    listed: &[u8],
    session: rustix::process::Pid,
    session_of: impl Fn(rustix::process::Pid) -> Option<rustix::process::Pid>,
) -> Vec<rustix::process::Pid> {
    String::from_utf8_lossy(listed)
        .split_whitespace()
        .filter_map(|word| word.parse::<i32>().ok())
        .filter_map(rustix::process::Pid::from_raw)
        .filter(|pid| session_of(*pid) == Some(session))
        .collect()
}

fn winsize(size: Size) -> rustix::termios::Winsize {
    rustix::termios::Winsize {
        ws_row: size.rows,
        ws_col: size.columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

/// `screen` as the shell's plain cells, with the `title` its program set
/// and `state`.
fn screen_of(screen: &vt100::Screen, title: &str, state: State) -> Screen {
    let (rows, columns) = screen.size();
    let (rows, columns) = (rows.get(), columns.get());
    let cells = (0..rows)
        .map(|row| {
            (0..columns)
                .map(|column| screen.cell(row, column).map(cell_of).unwrap_or_default())
                .collect()
        })
        .collect();
    Screen {
        rows: cells,
        cursor: (!screen.hide_cursor()).then(|| screen.cursor_position()),
        application_cursor: screen.application_cursor(),
        bracketed_paste: screen.bracketed_paste(),
        title: title.to_owned(),
        state,
    }
}

fn cell_of(cell: &vt100::Cell) -> Cell {
    Cell {
        text: match cell.is_wide_continuation() {
            true => String::new(),
            false => cell.contents().to_owned(),
        },
        fg: colour_of(cell.fgcolor()),
        bg: colour_of(cell.bgcolor()),
        bold: cell.bold(),
        italic: cell.italic(),
        underline: cell.underline(),
        inverse: cell.inverse(),
    }
}

fn colour_of(colour: vt100::Color) -> Colour {
    match colour {
        vt100::Color::Default => Colour::Default,
        vt100::Color::Idx(index) => Colour::Indexed(index),
        vt100::Color::Rgb(red, green, blue) => Colour::Rgb(red, green, blue),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8], rows: u16, columns: u16) -> Screen {
        let mut parser = parser(Size { columns, rows });
        parser.process(bytes);
        screen_of(parser.screen(), &parser.callbacks().title, State::Running)
    }

    fn row_text(screen: &Screen, row: usize) -> String {
        screen.rows[row]
            .iter()
            .map(|cell| cell.text.as_str())
            .collect()
    }

    #[test]
    fn what_a_program_prints_is_read_into_cells_with_their_colours_and_the_cursor() {
        let screen = read(b"plain \x1b[1;31mred\x1b[0m\r\n\x1b[38;2;1;2;3mrgb", 3, 20);

        assert_eq!(row_text(&screen, 0).trim_end(), "plain red");
        let red = &screen.rows[0][6];
        assert_eq!(
            (red.text.as_str(), red.fg, red.bold),
            ("r", Colour::Indexed(1), true)
        );
        assert_eq!(screen.rows[1][0].fg, Colour::Rgb(1, 2, 3));
        assert_eq!(screen.cursor, Some((1, 3)));
        assert_eq!(screen.rows.len(), 3);
        assert!(screen.rows.iter().all(|row| row.len() == 20));
    }

    #[test]
    fn a_wide_character_takes_two_cells_the_second_empty() {
        let screen = read("漢x".as_bytes(), 1, 6);

        assert_eq!(screen.rows[0][0].text, "漢");
        assert_eq!(screen.rows[0][1].text, "");
        assert_eq!(screen.rows[0][2].text, "x");
    }

    #[test]
    fn the_modes_a_program_asks_for_and_its_title_are_read() {
        let screen = read(b"\x1b[?1h\x1b[?2004h\x1b[?25l\x1b]0;my\x07title\x07", 2, 10);

        assert!(screen.application_cursor);
        assert!(screen.bracketed_paste);
        assert_eq!(screen.cursor, None, "a hidden cursor");
        assert_eq!(screen.title, "my");
    }

    #[test]
    fn a_full_screen_program_draws_on_the_alternate_screen_and_gives_the_first_back() {
        let screen = read(b"prompt$ \x1b[?1049hTOP\x1b[?1049l", 2, 12);

        assert_eq!(row_text(&screen, 0).trim_end(), "prompt$");
    }

    #[test]
    fn what_a_program_asks_its_terminal_is_answered_and_nothing_else_is() {
        let mut parser = parser(Size {
            columns: 10,
            rows: 4,
        });
        parser.process(b"ab\r\nc\x1b[6n\x1b[c\x1b[>c\x1b[5n\x1b[2;3n");

        assert_eq!(
            parser.callbacks().replies,
            b"\x1b[2;2R\x1b[?1;2c\x1b[>0;0;0c\x1b[0n"
        );
    }

    #[test]
    fn a_title_is_kept_to_what_draws_and_cut_at_its_longest() {
        let mut parser = parser(Size {
            columns: 10,
            rows: 2,
        });
        let long = "t".repeat(LONGEST_TITLE * 2);
        parser.process(format!("\x1b]2;a\x01b{long}\x07").as_bytes());

        let title = &parser.callbacks().title;
        assert!(title.starts_with("ab"), "{title}");
        assert_eq!(title.len(), LONGEST_TITLE);
    }

    #[test]
    fn a_login_shell_is_the_one_shell_names_by_an_absolute_path_or_else_sh() {
        assert_eq!(
            login_shell(Some("/bin/zsh".into())),
            PathBuf::from("/bin/zsh")
        );
        assert_eq!(login_shell(Some("zsh".into())), PathBuf::from("/bin/sh"));
        assert_eq!(login_shell(None), PathBuf::from("/bin/sh"));
    }

    #[test]
    fn a_size_past_what_is_held_is_cut_and_none_is_a_cell() {
        assert_eq!(
            bounded(Size {
                columns: 60_000,
                rows: 0
            }),
            Size {
                columns: MOST.columns,
                rows: 1
            }
        );
    }

    #[test]
    fn the_session_is_every_process_listed_in_it_whatever_group_it_is_in() {
        let pid = |n: i32| rustix::process::Pid::from_raw(n).expect("a positive id");
        let listed = b"    1\n  700\n  701\n  702\nnot a pid\n  0\n  703\n";
        let session_of = |of: rustix::process::Pid| match of.as_raw_nonzero().get() {
            700..=702 => Some(pid(700)),
            703 => None,
            _ => Some(pid(1)),
        };

        assert_eq!(
            members_of(listed, pid(700), session_of),
            [pid(700), pid(701), pid(702)],
            "a process gone before it was asked about is passed over"
        );
    }

    /// Every process the system lists is asked its session, a kernel thread
    /// on Linux among them, whose session is 0.
    #[test]
    fn every_process_listed_is_asked_its_session_and_this_one_is_found_in_its_own() {
        let me = rustix::process::getpid();
        let session = rustix::process::getsid(None).expect("this process is in a session");

        let members = in_session(session);

        assert!(members.contains(&me), "{members:?}");
        assert_eq!(session_of(nobodys()), None);
    }

    /// A process id no process has.
    fn nobodys() -> rustix::process::Pid {
        rustix::process::Pid::from_raw(i32::MAX).expect("a positive id")
    }
}
