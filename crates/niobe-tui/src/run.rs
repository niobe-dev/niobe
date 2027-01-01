// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The event loop.
//!
//! One loop, one thread, no async: the shell has nothing to wait on but the
//! keyboard while no bridge produces events, and a runtime it does not need is
//! a runtime in the binary and in the backtrace.

use std::collections::BTreeSet;
use std::io;
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::crossterm::event::{Event, KeyEventKind};
use ratatui::prelude::CrosstermBackend;

use niobe_core::event::Event as SessionEvent;

use crate::app::{App, Arrival};
use crate::bridge::{Bridge, Detached, Sent};
use crate::console::{Console, NoConsole};
use crate::desktop::{Desktop, Handoff, NoDesktop};
use crate::files::{Files, Unfiled};
use crate::history::{History, NoHistory, Target};
use crate::images::{Images, NoImages};
use crate::input::{Input, Wait};
use crate::journal::{Journal, Unrecorded};
use crate::logos::{Logos, NoLogos};
use crate::memory::{Memory, NoMemory};
use crate::overview::{NoOverview, Overview};
use crate::picture::{Drawing, Loaded, Named};
use crate::preferences::{Preferences, Unkept};
use crate::resources::{Resources, Unmeasured};
use crate::rules::{Forgotten, Reach, Rules};
use crate::shell::{Fate, NoShell, Shell};
use crate::terminal::{
    Shutdown, Stop, TerminalGuard, install_panic_hook, stop_until_continued, stops_can_be_continued,
};
use crate::trust;
use crate::ui;
use crate::updates::{NoUpdates, Updates};
use crate::watch::{Unwatched, Watch};

/// How long the loop waits for a key before looking at the shutdown flag.
///
/// A signal is noticed within one tick, so this is also the worst case between
/// a signal asking it to stop and the terminal being handed back, and between the terminal going
/// away and the session ending.
const TICK: Duration = Duration::from_millis(100);

/// How long it waits while a backend is producing.
///
/// A reply arrives as fragments on a channel the terminal's `poll(2)` cannot
/// see, so the loop finds them by looking — at `TICK` that is ten redraws a
/// second and text that arrives in visible steps. Thirty is smooth to read and
/// half the wakeups of a frame rate, and it is paid only while something is
/// actually arriving: a tick that drained nothing goes back to `TICK`, so an
/// idle shell and a session waiting on a tool call cost what they did before.
const BUSY_TICK: Duration = Duration::from_millis(33);

/// What the loop asks the machine about: whether the process has been told to
/// stop, whether the terminal has anything to read, and what time it is; and
/// how it suspends the process when asked to.
///
/// One value rather than four arguments, because the loop takes them all the
/// same way — once, at the top, before it looks at anything else.
struct Machine<'a> {
    shutdown: &'a Shutdown,
    wait: &'a mut Wait,
    clock: &'a crate::clock::Clock,
    /// Hands the terminal back, stops the process, and takes the terminal
    /// again once the process is continued, where no signal sent while it was
    /// stopped ends the session; or, for a stop the process could
    /// not catch, takes the terminal again as it finds it.
    suspend: &'a mut dyn FnMut(Hold) -> io::Result<()>,
    /// Whether anything could continue the process once it is stopped: see
    /// [`stops_can_be_continued`]. Where nothing could, a stop asked for is
    /// not made, as the kernel would not make a terminal's.
    stops: bool,
    /// Writes the bytes that call the operator back — a bell, a desktop
    /// notification — to the terminal the shell draws on.
    ring: &'a mut dyn FnMut(&str) -> io::Result<()>,
    /// Reads how many times taller than wide the terminal's cell is now;
    /// `None` where the terminal does not say.
    shape: fn() -> Option<f32>,
}

/// What the loop asks of the terminal around a stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// Hand it back, stop, and take it again when continued — unless a
    /// signal sent while stopped ends the session, which leaves it handed
    /// back.
    Suspend,
    /// Take it again after a stop nothing caught.
    Reassert,
    /// Hand it back for a program that runs on it, without stopping.
    Lend,
    /// Take it again once that program has ended.
    Retake,
}

/// Everything the loop hands what the operator does to, and takes what
/// happens elsewhere from: one value, because the loop hands every tick's work
/// to all of them.
pub struct Around<'a> {
    /// Where every event the operator produces is recorded.
    pub journal: &'a mut dyn Journal,
    /// The session's backend: what the operator produces goes to it, and
    /// what it produces is folded in.
    pub backend: &'a mut dyn Bridge,
    /// Where the standing answers the operator makes are kept.
    pub rules: &'a mut dyn Rules,
    /// Where the choices the operator makes — a theme, a model, an effort —
    /// are kept for the next session.
    pub preferences: &'a mut dyn Preferences,
    /// Where the state of the repository comes from. Asked once a tick and
    /// never waited on, so a read that is slow, that failed, or that has
    /// nothing new to say costs the frame nothing and leaves the last one on
    /// screen.
    pub watch: &'a mut dyn Watch,
    /// What reads the CPU, memory and disk the agent's work has taken, asked
    /// once a tick and never waited on, as the watch is.
    pub resources: &'a mut dyn Resources,
    /// What runs the commands the operator types after `!`, asked how they
    /// ended the same way.
    pub shell: &'a mut dyn Shell,
    /// What fetches the images the operator attaches, asked for them the
    /// same way too.
    pub images: &'a mut dyn Images,
    /// What copies the text the operator selects and opens the links they
    /// click.
    pub desktop: &'a mut dyn Desktop,
    /// What reads the repository's earlier sessions, for the prompts Up
    /// recalls and the history dialog lists, asked the same way.
    pub history: &'a mut dyn History,
    /// What reads the files the agent is given as its memory, for the Memory
    /// view, asked once each time the view opens and never waited on.
    pub memory: &'a mut dyn Memory,
    /// What writes the project overview, asked once each time it opens and
    /// never waited on.
    pub overview: &'a mut dyn Overview,
    /// What reads the repository's files the Editor opens, asked each time
    /// one is opened and never waited on.
    pub files: &'a mut dyn Files,
    /// What drives Logos, asked once a tick what it has to tell the operator
    /// and never waited on.
    pub logos: &'a mut dyn Logos,
    /// What runs the operator's own shell for the Terminal view, asked once
    /// a tick for its screen and never waited on.
    pub console: &'a mut dyn Console,
    /// What updates niobe, asked once a tick what it has to tell the
    /// operator and never waited on.
    pub updates: &'a mut dyn Updates,
}

// By hand, because not every one of them can say what it holds.
impl std::fmt::Debug for Around<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Around").finish_non_exhaustive()
    }
}

/// How a session ended.
///
/// The caller needs the difference to know whether there is still a terminal
/// to write to: a line printed after the shell closes goes to whatever the
/// shell was drawing on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// The operator quit, or the process was asked to stop.
    Quit,
    /// The terminal the shell drew on went away.
    TerminalGone,
    /// The operator chose another session to open in place of this one,
    /// which has ended as a quit does. Opening it is the caller's: the shell
    /// cannot start a backend.
    Open(Target),
}

/// Runs the shell on `app` until the operator quits, the process is asked to
/// stop or the terminal goes away, handing every event the operator produces to
/// the backend and to the journal `around` holds, the standing answers they
/// make to its rules, and folding in everything the backend produces. What
/// each of the others in `around` is for is said on [`Around`].
///
/// `app` may already hold a session: a resumed one is folded in by the caller
/// before the shell opens.
///
/// Installs the panic hook and the signal handlers first, so that every way out
/// of the function — including the ways that do not return from it — puts the
/// terminal back.
pub fn run(app: App, around: Around<'_>) -> io::Result<Ended> {
    open(app, around).map(|(ended, _)| ended)
}

/// Asks whether to trust the repository's config, on `app` drawn behind the
/// question, and returns the answer; `None` where the operator quit instead,
/// the process was asked to stop or the terminal went away.
///
/// The same loop as [`run`], with nothing attached and nothing recorded, so
/// that the question hands the terminal back on every way out that a session
/// does. It is a run of its own rather than a dialog inside the session's
/// because the answer decides what the backend is started with, and the
/// backend is started before the session's shell opens.
pub fn ask_trust(app: App, question: trust::Question) -> io::Result<Option<trust::Answer>> {
    let (ended, app) = open(
        app.asking_trust(question),
        Around {
            journal: &mut Unrecorded,
            backend: &mut Detached,
            rules: &mut Forgotten,
            preferences: &mut Unkept,
            watch: &mut Unwatched,
            resources: &mut Unmeasured,
            shell: &mut NoShell,
            images: &mut NoImages::default(),
            desktop: &mut NoDesktop,
            history: &mut NoHistory::default(),
            memory: &mut NoMemory::default(),
            overview: &mut NoOverview::default(),
            files: &mut Unfiled::default(),
            logos: &mut NoLogos,
            console: &mut NoConsole::default(),
            updates: &mut NoUpdates,
        },
    )?;
    Ok(match ended {
        Ended::Quit | Ended::Open(_) => app.trust_answer(),
        Ended::TerminalGone => None,
    })
}

/// [`run`], handing back the app as the loop left it.
fn open(app: App, around: Around<'_>) -> io::Result<(Ended, App)> {
    install_panic_hook();
    // Declared before the terminal guard so it is dropped after it: dropping
    // it hands the stopping signals back their own behaviour, which is safe
    // only once the terminal has been handed back.
    let shutdown = Shutdown::install()?.hands_back_signals_when_dropped()?;
    let mut wait = Wait::on_the_terminal();

    // It asks for the machine's timezone at each reading, so a zone changed
    // mid-session is the one the next frame is drawn in.
    let clock = crate::clock::Clock::system();
    // The same clock the loop stamps events with, so that a moment an event
    // names — when a window comes back — is read in the timezone the rest of
    // the shell is drawn in.
    let mut app = app.with_clock(clock.clone());
    // A seed of the process's own, so that one session's idle scene does not
    // play out as the last one's did: the standard hasher is keyed at random for each
    // process, and nothing else here draws on chance.
    app.seed_scene(std::hash::BuildHasher::hash_one(
        &std::collections::hash_map::RandomState::new(),
        0_u8,
    ));
    let app = app;

    let mut guard = TerminalGuard::enter(io::stdout(), app.pictures_drawn())?;
    // The bar names the key that opens a line, and on a terminal that cannot
    // tell Shift+Enter from Enter, naming it would be naming the key that
    // sends.
    let mut app = if guard.reports_shift_enter() {
        app.reports_shift_enter()
    } else {
        app
    };
    // Known by name to draw a picture's own pixels, and asked: a terminal that
    // does not say so is drawn coloured halves.
    app = app.with_pictures(guard.draws_pictures());
    // Keys typed while the terminal was asked about its keyboard were read
    // with its answer; they are the session's first keys, not lost ones.
    let mut typed = Vec::new();
    wait.prime(&guard.take_typed(), &mut typed);
    hand_over(&mut app, typed);
    // No `Terminal::clear` here: the alternate screen starts blank and the
    // first draw covers it. `clear` also asks the terminal where its cursor is
    // and waits for the reply, which never comes when stdin is a pipe.
    // Quietened, so a frame that changed nothing sends the terminal nothing:
    // most frames change no cell, and a terminal repaints for the cursor
    // shown and placed again as for anything else. Measured off standard
    // output, so that no frame waits on an open of the terminal.
    let mut terminal = Terminal::new(
        crate::quiet::Quiet::new(CrosstermBackend::new(io::stdout()))
            .measured_by(crate::quiet::stdout_size),
    )?;
    // What the session started — the CLI and the `!` commands, each in a
    // process group of its own — is not stopped with it: a turn goes on while
    // the operator is at their shell, and is on screen when they come back.
    let mut suspend = |hold: Hold| -> io::Result<()> {
        match hold {
            // A signal that ends the session, sent while it was stopped, ends
            // it where it stands: bash's `kill %1` sends a stopped job SIGTERM
            // and then SIGCONT, and a terminal that hangs up sends it SIGHUP
            // and SIGCONT. The terminal was handed back at the stop and is
            // the operator's shell's; taken again, the screen would be drawn
            // over their prompt for the moment before the quit, and a job in
            // the background that sets the terminal's modes is stopped again
            // by the SIGTTOU that sends it, so the signal would not end it.
            Hold::Suspend => {
                guard.suspend()?;
                stop_until_continued()?;
                match shutdown.requested_after_continue() {
                    Some(_) => Ok(()),
                    None => guard.resume(),
                }
            }
            Hold::Reassert => guard.reassert(),
            Hold::Lend => guard.suspend(),
            // A stop an editor asked of its whole process group, which the shell
            // is in, reached the shell while the terminal was lent. The editor
            // was stopped and continued — the desktop stops this process with
            // it, so that the operator's job-control shell sees the job stop
            // and its `fg` continues both — and has ended; stopping the shell
            // now would leave nothing to continue it, and under a wrapper that
            // waits on it the session hangs. So
            // did the Ctrl+C or Ctrl+\ typed at the cooked terminal to give up
            // on the editor: it was the editor's interrupt, and quitting on it
            // would end a session the operator only meant to leave unedited.
            //
            // A hangup that came meanwhile is the session's end, as it is
            // during a stop: the terminal stays handed back and the loop ends
            // the session without drawing. Taken again, the modes put back
            // first are refused by a terminal that has hung up, and the
            // session would end as that error rather than as the terminal
            // gone. Read with the same settling as after a stop, since the
            // hangup the editor ended on can reach this process's handler a
            // moment after the editor has been reaped.
            Hold::Retake => {
                if !retakes(shutdown.requested_after_continue()) {
                    return Ok(());
                }
                guard.resume()?;
                shutdown.take_suspend();
                shutdown.take_continued();
                shutdown.take_keyboard_interrupt();
                Ok(())
            }
        }
    };

    // Written beside the frames rather than through them: a bell is no cell
    // of the screen, and the draw before it has been flushed.
    let mut ring = |bytes: &str| -> io::Result<()> {
        use std::io::Write;
        let mut out = io::stdout();
        out.write_all(bytes.as_bytes())?;
        out.flush()
    };
    // What a resumed session left waiting was waiting before this shell
    // opened, and is on its first frame for the operator to see.
    app.alerts_seen();

    let ended = event_loop(
        &mut terminal,
        &mut app,
        around,
        &mut Machine {
            shutdown: &shutdown,
            wait: &mut wait,
            clock: &clock,
            suspend: &mut suspend,
            stops: stops_can_be_continued(),
            ring: &mut ring,
            shape: crate::quiet::stdout_cell_aspect,
        },
    );

    match &ended {
        Ok(Ended::Quit | Ended::Open(_)) => {}
        // The drawing surface is abandoned rather than dropped: ratatui's
        // `Terminal` shows the cursor again as it drops and, when it cannot,
        // prints that failure to standard error. Standard error is the terminal
        // that has just gone, so the print fails too — and an `eprintln!` that
        // fails panics, which would end a session that merely lost its terminal
        // as a crash. A loop that failed is abandoned too, because every error
        // it produces is the terminal refusing it. Nothing is lost by never
        // dropping the surface: the guard below writes the same sequence.
        Ok(Ended::TerminalGone) | Err(_) => std::mem::forget(terminal),
    }

    // Explicit, so that a restore failure is reported rather than swallowed by
    // `Drop`. Dropping the guard afterwards is a no-op.
    outcome(ended, guard.restore()).map(|ended| (ended, app))
}

/// What the session ended as, from how the loop ended and whether the terminal
/// could be handed back.
///
/// A terminal that has gone cannot be handed back: the sequences that would do
/// it fail with the same hangup that ended the session, and a session that
/// ended because its terminal closed did not fail — whatever started `niobe`
/// reads that from the exit status. Any other failure to restore is reported
/// with its error: a terminal left in raw mode on the alternate screen is the
/// operator's to fix by hand, and they are owed the reason.
///
/// The loop can fail rather than end, and everything it can fail at is the
/// terminal: it draws on it, waits on it and reads from it, and touches nothing
/// else. Which of those notices a terminal closing is a race — the wait reports
/// the hangup only if the close lands while the tick is being spent there, and
/// the draw at the top of the next tick fails otherwise. So a loop that failed
/// on a terminal that then could not be handed back either lost that terminal,
/// and ended the way the wait would have said it did. A loop that failed on a
/// terminal still there to take the sequences failed at something else, and the
/// operator is owed that error.
fn outcome(ended: io::Result<Ended>, restored: io::Result<()>) -> io::Result<Ended> {
    match ended {
        Ok(ended @ (Ended::Quit | Ended::Open(_))) => restored.map(|()| ended),
        Ok(Ended::TerminalGone) => Ok(Ended::TerminalGone),
        Err(_) if restored.is_err() => Ok(Ended::TerminalGone),
        Err(error) => Err(error),
    }
}

// `Backend::Error` is associated, so the loop names the one it propagates
// rather than being generic over an error it could not convert.
fn event_loop<B: Backend<Error = io::Error>>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    around: Around<'_>,
    machine: &mut Machine<'_>,
) -> io::Result<Ended> {
    let Around {
        journal,
        backend,
        rules,
        preferences,
        watch,
        resources,
        shell,
        images,
        desktop,
        history,
        memory,
        overview,
        files,
        logos,
        console,
        updates,
    } = around;
    let mut ended = Ended::Quit;
    app.set_logos_absent(logos.absent());
    // Whether a program that ran on the terminal since the last draw left
    // the screen as it drew it.
    let mut owed_frame = false;
    // The title last written to the terminal, so that a pass that changed
    // nothing writes none; forgotten whenever the terminal was handed back,
    // which put the title it had before back.
    let mut titled: Option<String> = None;
    // The progress last told the terminal and when, so that it is told again
    // only where it changed or is due again; forgotten as the title is, since
    // handing the terminal back took it away.
    let mut progressed: Option<Said> = None;
    // The pictures the terminal holds, so that each is sent once; taken back
    // whenever the terminal was handed back, since whatever had it meanwhile
    // may have cleared some of them.
    let mut pictures = Loaded::default();

    // A closure, so that a loop that fails — the terminal it draws on closing
    // under it — is still followed by what ends a session: the commands it
    // ran are ended in the record, and a turn left running is closed.
    let looped = (|| -> io::Result<()> {
        while !app.should_quit() {
            // First, so that everything this pass folds in — what the backend
            // produced and what the operator answered — is stamped with a clock
            // read this pass, rather than with the one before it.
            app.tick(std::time::Instant::now(), Some(machine.clock.now()));
            let producing = fold_backend(app, journal, backend, watch);
            fold_journal(app, journal);
            fold_commands(app, shell, watch);
            fold_images(app, images);
            fold_history(app, journal, history);
            fold_memory(app, memory);
            fold_overview(app, overview);
            fold_files(app, files);
            fold_logos(app, journal, logos);
            fold_console(app, console);
            fold_updates(app, journal, updates);
            fold_repository(app, watch);
            fold_commit(app, watch);
            // The same: a reading still being taken leaves the last one drawn.
            if let Some(reading) = resources.read() {
                app.set_resources(reading);
            }
            if let Some(agents) = resources.agents() {
                app.set_agent_processes(&agents);
            }
            if let Some(left) = resources.left_running() {
                app.set_left_running(left);
            }
            if let Some(followed) = resources.followed() {
                app.set_followed(followed);
            }
            // Before the draw, so that a prompt a standing rule already answers is
            // never on screen for the frame it takes to answer it.
            app.settle_rules();
            // After the backend's events have been recorded, so a prompt held
            // behind a clear is recorded after the clear, as it is folded.
            app.settle_clear();
            // After the fold and never inside it: the warning is about what this
            // session has spent under the budget this run was given, not about
            // what a recording being read back spent under one it knew nothing of.
            app.settle_budget();
            run_commands(app, shell);
            fetch_images(app, images);
            let lent = hand_off(app, desktop, machine.suspend)?;
            // A terminal that hung up while it was lent was left handed back,
            // and is not drawn on: the session ends here.
            if lent {
                quit_on_signal(app, machine.shutdown, &mut ended);
                if app.should_quit() {
                    continue;
                }
            }
            send_produced(app, journal, backend, rules);
            hand_commands(app, journal, backend);
            keep_preferences(app, preferences);
            say_what_was_not_kept(app, rules, preferences);
            // An editor drew on the screen while it had the terminal, and a draw
            // sends only what changed since the last frame: a resize to the same
            // size forgets that frame, as after a stop.
            if whole_frame_owed(lent, &mut owed_frame) {
                let area = terminal.size()?;
                terminal.resize(area.into())?;
                titled = None;
                progressed = None;
                take_back_pictures(&mut pictures, machine.ring)?;
            }
            // After the frame that names them: a terminal fills the cells of
            // a picture as it arrives, and only the frame says which are on
            // screen.
            let named = draw_frame(terminal, app, machine.shape)?;
            send_pictures(app, &mut pictures, &named, machine.ring)?;
            // After the draw, so that the question the operator is called back
            // for is on screen by the time the bell reaches them.
            ring_for(app, machine.ring)?;
            // After the call back, which is what marks a turn done.
            title_for(app, &mut titled, machine.ring)?;
            if let Some(shown) = progress_for(app, &mut progressed, Instant::now(), machine.ring)? {
                crate::terminal::progress_shown(shown);
            }

            match machine.wait.input(wait_for(producing, app))? {
                Input::Ready => {
                    read_input(app, machine.wait)?;
                    run_commands(app, shell);
                    fetch_images(app, images);
                    owed_frame |= hand_off(app, desktop, machine.suspend)?;
                    send_produced(app, journal, backend, rules);
                    keep_preferences(app, preferences);
                }
                Input::Idle => {
                    let mut events = Vec::new();
                    machine.wait.settle(&mut events);
                    if !events.is_empty() {
                        hand_over(app, events);
                        run_commands(app, shell);
                        fetch_images(app, images);
                        owed_frame |= hand_off(app, desktop, machine.suspend)?;
                        send_produced(app, journal, backend, rules);
                        keep_preferences(app, preferences);
                    }
                }
                // The terminal is gone: there is no one left to type and nothing
                // left to draw on, so the session ends the way a quit does and the
                // guard hands back what there is to hand back.
                Input::HungUp => {
                    ended = Ended::TerminalGone;
                    app.quit();
                }
            }

            quit_on_signal(app, machine.shutdown, &mut ended);

            // Both are read, so that a Ctrl+Z and a SIGTSTP arriving in one tick
            // are one stop rather than a second waiting for the continue.
            let suspend = app.take_suspend() | machine.shutdown.take_suspend();
            let suspend = suspend && !app.should_quit();
            let suspended = suspend && machine.stops;
            if suspend && !machine.stops {
                app.not_suspended();
            }
            if suspended {
                take_back_pictures(&mut pictures, machine.ring)?;
                (machine.suspend)(Hold::Suspend)?;
                // A signal sent while the shell was stopped is the session's
                // end, and the terminal it left handed back is not drawn on.
                quit_on_signal(app, machine.shutdown, &mut ended);
            }
            // After a stop the screen holds whatever was drawn on it meanwhile, and
            // a draw sends only what changed since the last frame. A resize to the
            // same size clears the screen and forgets that frame, without asking
            // the terminal where its cursor is the way `Terminal::clear` does.
            if machine.shutdown.take_continued() && !app.should_quit() {
                // A continue that did not follow a stop of the shell's own was
                // one nothing caught, and the terminal is as the operator's shell
                // left it.
                if !suspended {
                    (machine.suspend)(Hold::Reassert)?;
                }
                let area = terminal.size()?;
                terminal.resize(area.into())?;
                titled = None;
                progressed = None;
                take_back_pictures(&mut pictures, machine.ring)?;
            }
        }
        // A terminal that has gone has nothing to be tidied, and its error
        // would be read as the session failing.
        match ended {
            Ended::TerminalGone => Ok(()),
            Ended::Quit | Ended::Open(_) => take_back_pictures(&mut pictures, machine.ring),
        }
    })();

    close_out(app, shell, watch, journal, backend, rules);
    // After the last frame: what is kept may wait on the disk.
    files.keep(app.unsaved_to_keep());
    keep_preferences(app, preferences);
    looped?;

    // Asked for by the operator, and ended as a quit is: what the shell held
    // is recorded and the backend told, and the caller opens the other.
    if let (Ended::Quit, Some(target)) = (&ended, app.take_opening()) {
        ended = Ended::Open(target);
    }
    Ok(ended)
}

/// Draws the next frame of `app` on `terminal`, for cells of the shape
/// `shape` reads the terminal's to be now.
///
/// Read before every frame, as ratatui reads the size at the top of every
/// draw, rather than on a resize: a font made larger or smaller changes the
/// cell's shape, and where the shell reads the terminal itself no resize
/// reaches it as an event — nothing here handles SIGWINCH, and the window
/// size the frame is drawn at is the only word of one. The read is one
/// `ioctl` on the descriptor the shell draws on, which opens, starts and
/// signals nothing.
///
/// Hands back the pictures the frame left for the terminal to fill in, none
/// where it draws pictures as coloured cells.
fn draw_frame<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    shape: fn() -> Option<f32>,
) -> Result<BTreeSet<Named>, B::Error> {
    app.shape_cells(shape());
    let drawn = terminal.draw(|frame| ui::draw(frame, app))?;
    Ok(match app.pictures_drawn() {
        Drawing::Halves => BTreeSet::new(),
        Drawing::Pixels => crate::picture::named_in(drawn.buffer),
    })
}

/// Sends the terminal what it needs to fill in the pictures `named` by the
/// frame just drawn and does not hold, written beside the frames, as a bell
/// is, since a picture is no cell of the screen.
fn send_pictures(
    app: &App,
    pictures: &mut Loaded,
    named: &BTreeSet<Named>,
    ring: &mut dyn FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    let owed = pictures.owed(named, |id| app.sharp_picture(id));
    match owed.is_empty() {
        true => Ok(()),
        false => ring(&owed),
    }
}

/// Has the terminal let go of the pictures it holds, before it is handed back
/// and once it is taken again: see [`Loaded::taken_back`].
fn take_back_pictures(
    pictures: &mut Loaded,
    ring: &mut dyn FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    let back = pictures.taken_back();
    match back.is_empty() {
        true => Ok(()),
        false => ring(&back),
    }
}

/// How long the loop waits for a key before it draws again.
///
/// An image asked for is looked for again soon, as a reply is: the operator
/// is waiting to see it land in the prompt, and its tile moves until it does
/// and while it comes up. The scene in an empty session
/// pane is drawn at its own frame while it plays, and never less often than
/// an idle shell draws.
fn wait_for(producing: bool, app: &App) -> Duration {
    // A shell on screen echoes each key typed into it, which a tick of its
    // own would show a tenth of a second late.
    if producing || app.image_moving() || app.console_on_screen() {
        return BUSY_TICK;
    }
    app.scene_frame().map_or(TICK, |frame| frame.min(TICK))
}

/// Quits on what a signal has asked of the session, if one has, and says in
/// `ended` why the session ended.
fn quit_on_signal(app: &mut App, shutdown: &Shutdown, ended: &mut Ended) {
    match shutdown.requested() {
        None => {}
        Some(Stop::Requested) => app.quit(),
        // SIGHUP is the terminal going away, reported by the kernel rather
        // than by the wait: a session in the session that owns the terminal
        // is told twice, and whichever telling arrives first is the one that
        // says what this session ended as.
        Some(Stop::TerminalGone) => {
            *ended = Ended::TerminalGone;
            app.quit();
        }
    }
}

/// Calls the operator back, where something since the last pass calls for
/// it and the shell was asked to.
fn ring_for(app: &mut App, ring: &mut dyn FnMut(&str) -> io::Result<()>) -> io::Result<()> {
    let Some(alert) = app.take_alert() else {
        return Ok(());
    };
    let bytes = app.alerts().sequence(alert, &app.repo().name);
    match bytes.is_empty() {
        true => Ok(()),
        false => ring(&bytes),
    }
}

/// Titles the terminal for how the session stands, where the shell was asked
/// to and the title is not the one `titled` says was last written; written
/// beside the frames, as a bell is, since a title is no cell of the screen.
fn title_for(
    app: &App,
    titled: &mut Option<String>,
    ring: &mut dyn FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    let Some(title) = app
        .alerts()
        .title(app.situation(), &app.repo().name, app.session().title())
    else {
        return Ok(());
    };
    if titled.as_deref() == Some(title.as_str()) {
        return Ok(());
    }
    ring(&title)?;
    *titled = Some(title);
    Ok(())
}

/// A progress told the terminal, and when it was told.
type Said = (&'static str, Instant);

/// How long a progress the terminal shows goes before it is told again:
/// Ghostty takes one it has not heard of for about fifteen seconds as left
/// behind by a program that ended, and stops showing it.
const PROGRESS_AGAIN: Duration = Duration::from_secs(5);

/// Tells the terminal the progress that says how the session stands, where
/// the shell was asked to and it is not what `progressed` says was last told
/// — or is, but is still shown and due again by `now`. Hands back whether
/// the terminal shows progress after what was written, `None` where nothing
/// was; a terminal that was told nothing shows none, so none is cleared.
fn progress_for(
    app: &App,
    progressed: &mut Option<Said>,
    now: Instant,
    ring: &mut dyn FnMut(&str) -> io::Result<()>,
) -> io::Result<Option<bool>> {
    let Some(progress) = app.alerts().progress(app.situation()) else {
        return Ok(None);
    };
    let shown = progress != crate::alert::PROGRESS_CLEARED;
    let told = match *progressed {
        Some((said, at)) => said == progress && (!shown || now.duration_since(at) < PROGRESS_AGAIN),
        None => !shown,
    };
    if told {
        return Ok(None);
    }
    ring(progress)?;
    *progressed = Some((progress, now));
    Ok(Some(shown))
}

/// What ends a session, whether its loop ended or failed: a command still
/// running is stopped as the session ends, when whatever runs it is dropped,
/// and its call is ended here so that a session read back does not show it
/// running for ever; a turn still running ends with the session, and the
/// record says so rather than leaving the next session to join it; a turn
/// the backend still held is kept as one that never reached it.
fn close_out(
    app: &mut App,
    shell: &mut dyn Shell,
    watch: &mut dyn Watch,
    journal: &mut dyn Journal,
    backend: &mut dyn Bridge,
    rules: &mut dyn Rules,
) {
    fold_commands(app, shell, watch);
    // What was produced so far is kept first: the held turns are kept as
    // they are folded in, and the record keeps everything in the order the
    // session folded it.
    send_produced(app, journal, backend, rules);
    // Before the leaving, so that a turn a held prompt opened once it was
    // handed on is cut short with the session: the backend goes with it,
    // and what it still held never reached it.
    settle_held(app, journal, backend);
    for kept in app.held_abandoned("the session ended before the backend could take it") {
        journal.append(&kept);
    }
    app.abandon_commands();
    if app.is_attached() {
        app.leave();
    }
    send_produced(app, journal, backend, rules);
}

/// `prompt` as the backend is sent it: with the files the operator saved
/// since the agent was last told after it, where the shell has any to tell
/// ([`App::edits_note`]). The record keeps the prompt as typed, and the saves
/// as the events they were.
///
/// A command — a prompt that opens with `/` — is sent as typed: words after
/// it would be its arguments, and `/clear` or `/compact` would read them so.
fn told(app: &App, prompt: &str) -> String {
    match app.edits_note() {
        Some(note) if !prompt.starts_with('/') => format!("{prompt}\n\n{note}"),
        Some(_) | None => prompt.to_owned(),
    }
}

/// Sends the agent what the operator's commands did, as a turn, where the
/// shell has commands to hand and a turn can start: recorded and folded in
/// once the backend has it, as what the backend says is, so that a hand-off
/// that did not reach it is never drawn as one that did. One that did not is
/// said in the transcript instead.
///
/// Counted among what was sent to the conversation, as a prompt is, since
/// the backend counts it among the turns the files can be put back before.
fn hand_commands(app: &mut App, journal: &mut dyn Journal, backend: &mut dyn Bridge) {
    let Some((commands, text)) = app.take_handed() else {
        return;
    };
    let said = match backend.send(&text, &[]) {
        Ok(Sent::Held) => {
            app.handed_held(commands, text);
            return;
        }
        Ok(Sent::Taken) => {
            let first = commands.first().map(String::as_str).unwrap_or_default();
            app.sent_to_backend(&format!("! {first}"));
            SessionEvent::CommandsHanded { commands, text }
        }
        Err(error) => app.not_handed(&commands, &error.to_string()),
    };
    journal.append(&said);
    app.apply(&said);
}

/// Hands the choices the operator made to `preferences`. One it could not
/// keep is said before a frame ([`say_what_was_not_kept`]): it holds for this
/// session only.
fn keep_preferences(app: &mut App, preferences: &mut dyn Preferences) {
    for preference in app.take_preferences() {
        preferences.keep(&preference);
    }
}

/// Passes on a load of the earlier sessions the shell asked for, and hands it
/// what one found, with the number this session is recorded under so that
/// its own record is not listed as another.
fn fold_history(app: &mut App, journal: &dyn Journal, history: &mut dyn History) {
    app.set_recorded_as(journal.recorded_as());
    if app.take_history_request() {
        history.load();
    }
    if let Some(past) = history.drain() {
        app.set_past(past);
    }
}

/// Passes on the commit or the working-tree file the operator opened, and
/// hands its dialog what was read once it is, as [`fold_overview`] does the
/// overview's page.
fn fold_commit(app: &mut App, watch: &mut dyn Watch) {
    if let Some(id) = app.take_commit_request() {
        watch.show(&id);
    }
    if let Some(shown) = watch.shown() {
        app.set_commit(shown);
    }
    if let Some(file) = app.take_change_request() {
        watch.compare(&file);
    }
    if let Some(shown) = watch.compared() {
        app.set_change(shown);
    }
}

/// Says in the transcript, as a notice kept with the session, each thing
/// Logos has to tell the operator; passes on what the Logos view asked for,
/// and hands it each answer come. Nothing waits: the view says it is reading
/// until its answer lands.
/// Hands the operator's shell what the Terminal view asked of it since the
/// last pass — its start, a new size, what was typed — and takes in its
/// screen where that changed. Nothing here waits on the shell.
/// What the binary has to say of niobe updating itself, each a notice kept
/// with the session.
fn fold_updates(app: &mut App, journal: &mut dyn Journal, updates: &mut dyn Updates) {
    while let Some(message) = updates.said() {
        notice(app, journal, message);
    }
}

/// `message` said to the operator as a notice, kept with the session.
fn notice(app: &mut App, journal: &mut dyn Journal, message: String) {
    let said = SessionEvent::Notice { message };
    journal.append(&said);
    app.apply(&said);
}

fn fold_console(app: &mut App, console: &mut dyn Console) {
    if let Some(size) = app.take_console_start() {
        console.start(size);
    }
    if let Some(size) = app.take_console_resize() {
        console.resize(size);
    }
    let typed = app.take_console_typed();
    if !typed.is_empty() {
        console.write(&typed);
    }
    if let Some(screen) = console.screen() {
        app.console_heard(screen);
    }
}

fn fold_logos(app: &mut App, journal: &mut dyn Journal, logos: &mut dyn Logos) {
    while let Some(message) = logos.said() {
        notice(app, journal, message);
    }
    for asked in app.take_logos_asks() {
        logos.ask(asked);
    }
    while let Some(answer) = logos.answered() {
        app.logos_answered(answer);
    }
}

/// Passes on the overview the dialog asked for, and hands it the page once
/// written, as [`fold_memory`] does the agent's files.
fn fold_overview(app: &mut App, overview: &mut dyn Overview) {
    if app.take_overview_request() {
        overview.load();
    }
    if let Some(page) = overview.drain() {
        app.set_overview(&page);
    }
}

/// Passes on a read of the agent's memory the Memory view asked for, and
/// hands the view what one found. Neither waits: the view says it is reading
/// until the files land, and the frames go on being drawn meanwhile.
fn fold_memory(app: &mut App, memory: &mut dyn Memory) {
    if app.take_memory_request() {
        memory.load();
    }
    if let Some(files) = memory.drain() {
        app.set_memory(files);
    }
}

/// Passes on the files the Editor opened to the reader, those open that may
/// have changed and those it asked to be saved, and hands the Editor each
/// one read and what became of each save. None waits: a buffer says it is
/// being read until its file lands, one read again shows what it held until
/// then, and one being saved can be edited on.
fn fold_files(app: &mut App, files: &mut dyn Files) {
    for path in app.take_file_requests() {
        files.open(&path);
    }
    for path in app.take_file_refreshes() {
        files.refresh(&path);
    }
    while let Some(opened) = files.opened() {
        app.set_opened(opened);
    }
    for save in app.take_file_saves() {
        files.save(save);
    }
    while let Some(saved) = files.saved() {
        app.set_saved(saved);
    }
    for path in app.take_head_requests() {
        files.head(&path);
    }
    while let Some(headed) = files.headed() {
        app.set_headed(headed);
    }
    for search in app.take_searches() {
        files.search(search);
    }
    while let Some(searched) = files.searched() {
        app.set_searched(searched);
    }
    for replace in app.take_replaces() {
        files.replace(replace);
    }
    while let Some(replaced) = files.replaced() {
        app.set_replaced(replaced);
    }
}

/// Hands the app everything the terminal has for it.
fn read_input(app: &mut App, wait: &mut Wait) -> io::Result<()> {
    let mut events = Vec::new();
    wait.read(&mut events)?;
    hand_over(app, events);
    Ok(())
}

/// Hands the app `events`, all of them read from the terminal together.
fn hand_over(app: &mut App, events: Vec<Event>) {
    let arrival = arrival(&events, std::time::Instant::now());
    // The keys between two other events are handed over together, so that a
    // paste the terminal did not bracket is typed as one insert.
    let mut keys = Vec::new();
    for event in events {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => keys.push(key),
            // A release or a repeat is not typing, and ends no run of it.
            Event::Key(_) => {}
            Event::Mouse(mouse) => {
                app.on_keys_read(&std::mem::take(&mut keys), arrival);
                app.on_mouse(mouse);
            }
            Event::Paste(text) => {
                app.on_keys_read(&std::mem::take(&mut keys), arrival);
                app.on_paste(&text);
            }
            // A resize needs nothing: the next draw reads the size and the
            // cell's shape again, as every draw does.
            _ => {}
        }
    }
    app.on_keys_read(&keys, arrival);
}

/// How the keys among `events`, one read of the terminal made at `at`,
/// arrived.
///
/// A read that held several keys is a paste, or keys typed faster than a
/// person types, and a prompt must not take either as an answer. A mouse
/// event beside a key leaves the key alone: it is not something typed.
///
/// A paste beside a key does not. A terminal that leaves the closing marker
/// in the text it pastes sends a copied `ESC [201~ CR ESC [200~` on inside a
/// paste of its own, which reads as two pastes with an Enter between; the
/// Enter came in the paste's burst, and taken as pressed it would send the
/// prompt the paste had just typed.
fn arrival(events: &[Event], at: std::time::Instant) -> Arrival {
    let presses = events.iter().filter(|event| is_press(event)).count();
    let pasted = events.iter().any(|event| matches!(event, Event::Paste(_)));
    Arrival {
        at,
        alone: presses <= 1 && !pasted,
    }
}

/// Whether `event` is a key being pressed. Windows reports a press and a
/// release; acting on both would send every prompt twice.
fn is_press(event: &Event) -> bool {
    matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press)
}

/// Hands what the operator produced to the backend and to the journal, and
/// puts a failure on screen for anything either of them refused.
///
/// Neither failure ends the session. A store that stops writing leaves the
/// operator to decide whether to go on without it; a backend that will not take
/// a turn leaves the prompt on screen, said to be unsent rather than left
/// looking as though something were working on it.
fn send_produced(
    app: &mut App,
    journal: &mut dyn Journal,
    backend: &mut dyn Bridge,
    rules: &mut dyn Rules,
) {
    for event in app.take_produced() {
        // A prompt is kept once it is known whether it reached the backend,
        // as a prompt sent or as one that reached none; everything else as
        // it was produced.
        if !matches!(event, SessionEvent::UserMessage { .. }) || !app.is_attached() {
            journal.append(&event);
        }
        // Taken for every prompt, sent or not, so the next prompt's images
        // are never handed out with this one.
        let images = if matches!(
            event,
            SessionEvent::UserMessage { .. } | SessionEvent::PromptNotSent { .. }
        ) {
            app.take_turn_images()
        } else {
            Vec::new()
        };
        if !app.is_attached() {
            continue;
        }
        // Only what the backend is waiting on is sent on: a turn, and a
        // decision about a call it has stopped for. Everything else the shell
        // produces is a record of what happened here, and the backend has no
        // use for what it did not ask for.
        match &event {
            SessionEvent::UserMessage { text } => match backend.send(&told(app, text), &images) {
                Ok(Sent::Taken) => {
                    journal.append(&event);
                    app.sent_to_backend(text);
                    // Told only once a prompt carrying the words was taken
                    // in, and recorded so: one the backend holds can still
                    // be dropped, and the words told twice cost less than
                    // never.
                    if let Some(handed) = app.edits_handed().filter(|_| !text.starts_with('/')) {
                        journal.append(&handed);
                        app.apply(&handed);
                    }
                }
                // Kept once the backend says it handed it on, or as one that
                // reached no backend where it says it did not.
                Ok(Sent::Held) => {
                    if let Some(kept) = app.prompt_held(text) {
                        journal.append(&kept);
                    }
                }
                Err(error) => {
                    for kept in app.not_sent(text, &error.to_string()) {
                        journal.append(&kept);
                    }
                }
            },
            SessionEvent::PermissionResponse {
                id,
                decision,
                message,
                answers,
            } => {
                // The record keeps the words as they were produced; the agent
                // is told, with words the operator wrote, that the operator
                // wrote them, and nothing of the kind with Niobe's own.
                let refused = app.refusal_for_agent(id, message.as_deref());
                if let Err(error) = backend.answer(id, *decision, refused.as_deref(), answers) {
                    app.not_answered(&error.to_string());
                }
            }
            SessionEvent::ModeSelected { mode } => match backend.set_mode(*mode) {
                Ok(()) => app.mode_taken(),
                Err(error) => {
                    if let Some(back) = app.mode_not_taken(&error.to_string()) {
                        journal.append(&back);
                    }
                }
            },
            SessionEvent::ModelSelected { model } => {
                if let Err(error) = backend.set_model(model) {
                    journal.append(&app.model_not_taken(&error.to_string()));
                }
            }
            // Listed rather than left to a wildcard: an event the shell comes
            // to produce for the backend must be sent from here, and a new
            // variant fails to compile until someone decides whether it is.
            // Taken from the shell with `take_handed` and sent by
            // `hand_commands` instead, once the backend can start a turn:
            // the shell never produces it.
            // A record of the operator's save: what the agent is told of it
            // rides on the next prompt sent.
            SessionEvent::OperatorEdit { .. }
            | SessionEvent::EditsHanded { .. }
            | SessionEvent::CommandsHanded { .. }
            | SessionEvent::SessionMeta(_)
            | SessionEvent::PromptNotSent { .. }
            | SessionEvent::PromptUndelivered { .. }
            | SessionEvent::Looked
            | SessionEvent::Goal { .. }
            | SessionEvent::Titled { .. }
            | SessionEvent::SideAnswered { .. }
            | SessionEvent::PromptSuggested { .. }
            | SessionEvent::AssistantDelta { .. }
            | SessionEvent::AssistantMessage { .. }
            | SessionEvent::Narration { .. }
            | SessionEvent::ToolCallStart { .. }
            | SessionEvent::ToolCallEnd { .. }
            | SessionEvent::TurnEnded
            | SessionEvent::TurnFollows
            | SessionEvent::PromptTaken
            | SessionEvent::PromptWithdrawn
            | SessionEvent::Usage(_)
            | SessionEvent::UsageWindows(_)
            | SessionEvent::Billing { .. }
            | SessionEvent::ServedElsewhere
            | SessionEvent::Context(_)
            | SessionEvent::Cleared
            | SessionEvent::CompactionStarted
            | SessionEvent::CompactionEnded
            | SessionEvent::Compacted { .. }
            | SessionEvent::McpServers { .. }
            | SessionEvent::SessionLeft
            | SessionEvent::ProcessEnded
            | SessionEvent::PermissionRequest { .. }
            | SessionEvent::PermissionWithdrawn { .. }
            | SessionEvent::ModeUnknown
            | SessionEvent::ModelRefused { .. }
            | SessionEvent::ModelConfigured { .. }
            | SessionEvent::BaseContext(_)
            | SessionEvent::Account { .. }
            | SessionEvent::FileChange { .. }
            | SessionEvent::TestRun { .. }
            | SessionEvent::AgentSpawn { .. }
            | SessionEvent::AgentProgress { .. }
            | SessionEvent::AgentExit { .. }
            | SessionEvent::Addressed { .. }
            | SessionEvent::BackgroundCommandStarted { .. }
            | SessionEvent::BackgroundCommandEnded { .. }
            | SessionEvent::Wakeup { .. }
            | SessionEvent::Commands { .. }
            | SessionEvent::Models { .. }
            | SessionEvent::TurnTotalDiffers { .. }
            | SessionEvent::Notice { .. }
            | SessionEvent::LimitReached { .. }
            | SessionEvent::SignInNeeded { .. }
            | SessionEvent::Error { .. } => {}
        }
    }
    fold_journal(app, journal);

    // After the turn it is about has been sent, and before anything is
    // drawn, so a stop is on its way while the bar says it is.
    if app.take_interrupt()
        && app.is_attached()
        && let Err(error) = backend.interrupt()
    {
        app.not_stopped(&error.to_string());
    }

    // Asked for by a key in the MCP view, which costs no turn and is said in
    // the view: the server's new standing arrives through the drain.
    for server in app.take_mcp_reconnects() {
        if let Err(error) = backend.reconnect_mcp(&server) {
            app.not_reconnected(&server, &error.to_string());
        }
    }

    // Asked for from the F6 list; what went back arrives through the drain.
    for prompt in app.take_rewinds() {
        if let Err(error) = backend.rewind(prompt) {
            app.not_rewound(&error.to_string());
        }
    }

    // Asked with `/btw`, while a turn runs or not, and never a turn of its
    // own: the answer arrives through the drain.
    for (question, history) in app.take_asides() {
        if let Err(error) = backend.ask_aside(&question, &history) {
            app.not_asked(&question, &error.to_string());
        }
    }

    // After the answers, because a rule is made by answering. Handed over
    // and not waited on: how each was kept is said once it has been, before
    // a frame ([`say_what_was_not_kept`]).
    for rule in app.take_rules() {
        rules.remember(&rule);
    }
}

/// Says in the transcript how each rule `rules` has finished keeping, and
/// each choice `preferences` could not keep, since the last frame was drawn.
///
/// Asked only just before a frame, so what it says is drawn: an answer taken
/// after the last frame would be an entry nobody reads. Left untaken once the
/// loop has drawn its last, it is said by whoever ends the session, which
/// asks the keepers how everything handed to them went.
fn say_what_was_not_kept(app: &mut App, rules: &mut dyn Rules, preferences: &mut dyn Preferences) {
    say_how_rules_were_kept(app, rules);
    for (preference, error) in preferences.failed() {
        app.preference_not_kept(&preference, &error.to_string());
    }
}

/// Says in the transcript how each rule `rules` has finished keeping since
/// the last frame went, where the operator needs to know: one kept only until
/// its file is trusted, or whose trust was not recorded, and one not kept at
/// all. The rule stood in the session from the answer that made it, whatever
/// this says.
fn say_how_rules_were_kept(app: &mut App, rules: &mut dyn Rules) {
    for (rule, kept) in rules.kept() {
        match kept {
            Ok(Reach::NextSession) => {}
            Ok(Reach::UntilTrusted) => app.kept_until_trusted(&rule),
            Ok(Reach::TrustNotRecorded(why)) => app.kept_but_trust_not_recorded(&rule, &why),
            Err(error) => app.not_remembered(&rule, &error.to_string()),
        }
    }
}

/// Hands the commands the operator ran, and the sign-ins they asked for, to
/// `shell`, and records one it refused at once as a call that failed, so that
/// nothing typed after `!` is left looking as though it were running; then
/// hands it the commands the operator stopped. One that could not be started
/// after it was handed over says so through [`fold_commands`].
///
/// Before [`send_produced`], so a command refused at once is kept as a start
/// and a failed end in the one pass, in that order.
fn run_commands(app: &mut App, shell: &mut dyn Shell) {
    for (id, command) in app.take_commands() {
        if let Err(error) = shell.run(&id, &command) {
            app.not_run(&id, &error.to_string());
        }
    }
    for id in app.take_sign_ins() {
        if let Err(error) = shell.sign_in(&id) {
            app.not_run(&id, &error.to_string());
        }
    }
    // After the starts, so a command run and stopped between two ticks has
    // been started by the time it is stopped.
    for id in app.take_stops() {
        shell.stop(&id);
    }
}

/// Whether the terminal is taken again once the program it was lent to has
/// ended, by what a signal had asked of the session by then: not after a
/// hangup, which says there is no terminal left to take. A request to stop is
/// not one: the terminal is still there, an interrupt from its keyboard was
/// the editor's, and the loop quits on a SIGTERM once the terminal is back.
fn retakes(stop: Option<Stop>) -> bool {
    match stop {
        None | Some(Stop::Requested) => true,
        Some(Stop::TerminalGone) => false,
    }
}

/// Whether the next draw must send the whole frame: a program ran on the
/// terminal this pass (`lent`), or one ran in an earlier pass whose draw has
/// not happened yet (`owed`). Clears what was owed, since this draw pays it.
fn whole_frame_owed(lent: bool, owed: &mut bool) -> bool {
    std::mem::take(owed) | lent
}

/// Hands where the operator asked for an image to `images`, and a read of
/// the clipboard's text where one was asked for.
fn fetch_images(app: &mut App, images: &mut dyn Images) {
    if app.take_clipboard_ask() {
        images.read_text();
    }
    for source in app.take_image_requests() {
        images.fetch(&source);
    }
}

/// Hands what the operator asked of the desktop to `desktop`, and says on
/// the bar how it went — and how what was handed over earlier went, where it
/// failed only after it was handed over.
///
/// A file to edit goes to an editor that runs on the terminal, so the
/// terminal is lent to it through `hold` and taken again once it ends; what
/// the editor drew is then on the screen, which is why the loop is told, by
/// `true`, that it owes a whole frame.
fn hand_off(
    app: &mut App,
    desktop: &mut dyn Desktop,
    hold: &mut dyn FnMut(Hold) -> io::Result<()>,
) -> io::Result<bool> {
    for (handoff, reason) in desktop.failed() {
        app.handed_off(&handoff, Err(reason));
    }
    let mut lent = false;
    for handoff in app.take_handoffs() {
        if handoff.lends_the_terminal() {
            hold(Hold::Lend)?;
            lent = true;
        }
        let outcome = match &handoff {
            Handoff::Copy(text) => desktop.copy(text),
            Handoff::Open(link) => desktop.open(link),
            Handoff::Edit(path) => desktop.edit(path),
            Handoff::Report(link) => desktop.report(link),
        };
        if handoff.lends_the_terminal() {
            hold(Hold::Retake)?;
        }
        app.handed_off(&handoff, outcome);
    }
    Ok(lent)
}

/// Attaches each image fetched since the last tick, or says why it could not
/// be.
fn fold_images(app: &mut App, images: &mut dyn Images) {
    while let Some(read) = images.text_read() {
        app.set_clipboard_text(read);
    }
    for fetched in images.drain() {
        app.fetched(fetched);
    }
}

/// Records how each command that has ended since the last tick ended, and
/// each that could not be started as a call that failed. What
/// that produces is kept with everything else the operator produced, by the
/// next [`send_produced`].
///
/// Each one that ended tells `watch` the tree may have changed: a command can
/// write, move or delete any file, and nothing else reports what it did, so
/// waiting out the watch's own cadence would leave the pane behind it.
fn fold_commands(app: &mut App, shell: &mut dyn Shell, watch: &mut dyn Watch) {
    for fate in shell.drain() {
        match fate {
            Fate::Ran(ran) => {
                app.ran(ran);
                watch.changed();
            }
            Fate::NotRun { id, why } => app.not_run(&id, &why),
        }
    }
    // After the ends, so that what a command printed is never folded in as
    // printing once its end has been.
    for printing in shell.printing() {
        app.printing(printing);
    }
}

/// Takes in whatever a read of the repository has finished with since the
/// last tick, and asks for another where the Editor came on screen, whose
/// tree is the one place a file made elsewhere is looked for. Nothing is
/// waited on: an unfinished or failed read says nothing and the panes keep
/// what they had.
fn fold_repository(app: &mut App, watch: &mut dyn Watch) {
    if app.take_editor_shown() {
        watch.changed();
    }
    if let Some(repo) = watch.look() {
        app.set_repo(repo);
    }
}

/// Folds in everything the backend has produced and keeps it, and says whether
/// there was any so that the loop can look again sooner while a reply arrives.
///
/// The backend's events go to the journal as the operator's do: a resumed
/// session shows the whole conversation or it shows half of one. They do not go
/// through `take_produced`, which is the queue of what was done *here* and is
/// what gets sent back to the backend.
///
/// It is also where `watch` is told the backend changed a file, or ran a
/// command that may have, because this is the one place such a change is seen
/// arriving; the operator's own
/// commands tell it in [`fold_commands`].
fn fold_backend(
    app: &mut App,
    journal: &mut dyn Journal,
    backend: &mut dyn Bridge,
    watch: &mut dyn Watch,
) -> bool {
    let events = backend.drain();
    // Before what the drain handed back: a turn held is settled by now, and
    // the backend's events that follow it are about it, or come after it.
    let settled = settle_held(app, journal, backend);
    if events.is_empty() {
        if settled {
            fold_journal(app, journal);
        }
        return settled;
    }
    for event in &events {
        app.apply(event);
        // A file the session just wrote, or one a command of its own may have
        // made, is a file the repository now reports differently, and waiting
        // out the watch's own cadence would leave the panes behind what the
        // operator just watched happen.
        if app.moved_by(event).is_some() {
            watch.changed();
        }
        journal.append(event);
    }
    fold_journal(app, journal);
    true
}

/// Settles the turns the backend held, as far as it says what became of
/// them, keeping each as what it came to; whether there were any.
fn settle_held(app: &mut App, journal: &mut dyn Journal, backend: &mut dyn Bridge) -> bool {
    let outcomes: Vec<Result<(), String>> = backend
        .settled()
        .into_iter()
        .map(|outcome| outcome.map_err(|error| error.to_string()))
        .collect();
    if outcomes.is_empty() {
        return false;
    }
    for kept in app.held_settled(outcomes) {
        journal.append(&kept);
    }
    true
}

/// Puts on screen how the journal kept what it was handed, as far as it has
/// said: a failure for each event it could not keep, and a note when it keeps
/// one again after refusing.
///
/// Called every pass as well as after each hand-over, because a journal that
/// writes off the loop answers on a later pass than the one that handed the
/// event on, and a refusal nobody looked for would be a loss nobody was told
/// of.
fn fold_journal(app: &mut App, journal: &mut dyn Journal) {
    for outcome in journal.settled() {
        match outcome {
            Ok(()) => app.kept(),
            Err(error) => app.not_kept(&error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Answer, Repo};
    use crate::bridge::{BridgeError, Detached};
    use crate::images::{Fetched, Source};
    use crate::journal::JournalError;
    use crate::rules::{Forgotten, RulesError};
    use crate::watch::{Unwatched, Watch};
    use niobe_core::event::{Mode, PermissionDecision, ToolCallId, ToolOutcome};
    use niobe_core::image::Image;
    use niobe_core::permission::Rule;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::VecDeque;

    #[test]
    fn the_title_is_written_when_it_changes_and_again_once_the_terminal_was_handed_back() {
        let mut app = App::new(Repo {
            name: "shop".to_owned(),
            ..Repo::default()
        })
        .with_alerts(crate::alert::Alerts {
            title: true,
            ..crate::alert::Alerts::none()
        });
        let mut written = Vec::new();
        let mut titled = None;
        let mut ring = |bytes: &str| -> io::Result<()> {
            written.push(bytes.to_owned());
            Ok(())
        };
        title_for(&app, &mut titled, &mut ring).expect("the sink takes it");
        title_for(&app, &mut titled, &mut ring).expect("the sink takes it");
        app.on_paste("x");
        title_for(&app, &mut titled, &mut ring).expect("the sink takes it");
        titled = None;
        title_for(&app, &mut titled, &mut ring).expect("the sink takes it");
        let idle = "\x1b]2;\u{25cb} shop (Niobe)\x1b\\";
        assert_eq!(
            written,
            [idle, idle],
            "a title that did not change was written"
        );
    }

    /// A session that read a picture of 360 × 180 pixels, on a terminal that
    /// draws one as `drawing` says.
    fn read_a_picture(drawing: Drawing) -> App {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 360, 180);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("sides above zero");
        writer
            .write_image_data(&[200, 30, 30].repeat(360 * 180))
            .expect("as many pixels as the sides say");
        writer.finish().expect("an image written whole");
        let picture = niobe_core::thumbnail::Thumbnail::of(&bytes).expect("a PNG decodes");
        let mut app = App::new(Repo::default())
            .with_depth(crate::theme::Depth::TrueColour)
            .with_pictures(drawing);
        app.apply(&SessionEvent::ToolCallStart {
            id: ToolCallId::new("toolu_shot"),
            name: "Read".to_owned(),
            input: "{}".to_owned(),
            summary: None,
            agent: None,
            touches: Vec::new(),
        });
        app.apply(&SessionEvent::ToolCallEnd {
            id: ToolCallId::new("toolu_shot"),
            name: "Read".to_owned(),
            input: "{}".to_owned(),
            output: String::new(),
            bytes: 0,
            outcome: ToolOutcome::Ok,
            summary: None,
            exit_code: None,
            error: None,
            command: None,
            untrimmed: None,
            decided: None,
            images: vec![picture],
        });
        app
    }

    /// What the terminal is sent beside each of `frames` frames of a session
    /// that read a picture.
    fn sent_beside(drawing: Drawing, frames: usize) -> Vec<String> {
        let mut app = read_a_picture(drawing);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(120, 30))
            .expect("a test backend always opens");
        let mut pictures = Loaded::default();
        let mut written = Vec::new();
        let mut ring = |bytes: &str| -> io::Result<()> {
            written.push(bytes.to_owned());
            Ok(())
        };
        for _ in 0..frames {
            let named =
                draw_frame(&mut terminal, &mut app, || None).expect("a test backend always draws");
            send_pictures(&app, &mut pictures, &named, &mut ring).expect("the sink takes it");
        }
        take_back_pictures(&mut pictures, &mut ring).expect("the sink takes it");
        take_back_pictures(&mut pictures, &mut ring).expect("the sink takes it");
        written
    }

    #[test]
    fn a_picture_on_screen_is_sent_once_and_let_go_of_as_the_terminal_is_handed_back() {
        let written = sent_beside(Drawing::Pixels, 3);

        let [sent, back] = written.as_slice() else {
            panic!("sent once and taken back once: {written:?}");
        };
        assert!(sent.starts_with("\x1b_Ga=t,f=100,"), "{sent:?}");
        assert!(sent.ends_with("c=40,r=10\x1b\\"), "{sent:?}");
        assert!(back.starts_with("\x1b_Ga=d,d=I,"), "{back:?}");
    }

    #[test]
    fn a_terminal_that_draws_no_pixels_is_sent_no_picture() {
        assert_eq!(sent_beside(Drawing::Halves, 3), Vec::<String>::new());
    }

    /// Megabytes of a session's pictures would be held for nothing there.
    #[test]
    fn a_shell_holds_sharp_pictures_only_where_the_terminal_draws_them() {
        for (drawing, held) in [(Drawing::Pixels, 1), (Drawing::Halves, 0)] {
            let app = read_a_picture(drawing);

            let sharp = app
                .entries()
                .iter()
                .flat_map(|entry| &entry.calls)
                .flat_map(|call| &call.images)
                .filter(|picture| picture.sharp().is_some())
                .count();
            assert_eq!(sharp, held, "{drawing:?}");
        }
    }

    /// Ghostty stops showing a progress it has not heard of for about
    /// fifteen seconds, so one still shown is told again; one taken away is
    /// told once, and a terminal never told of any is not told it has none.
    #[test]
    fn progress_is_told_when_it_changes_again_while_it_is_shown_and_cleared_once() {
        let mut app = App::new(Repo::default())
            .attached()
            .with_alerts(crate::alert::Alerts {
                progress: true,
                ..crate::alert::Alerts::none()
            });
        let mut written = Vec::new();
        let mut shown = Vec::new();
        let mut progressed = None;
        let start = Instant::now();
        let mut tell = |app: &App, progressed: &mut Option<Said>, after: u64| {
            let mut ring = |bytes: &str| -> io::Result<()> {
                written.push(bytes.to_owned());
                Ok(())
            };
            let told = progress_for(
                app,
                progressed,
                start + Duration::from_secs(after),
                &mut ring,
            )
            .expect("the sink takes it");
            shown.push(told);
        };
        tell(&app, &mut progressed, 0);
        app.on_paste("go");
        app.submit();
        tell(&app, &mut progressed, 1);
        tell(&app, &mut progressed, 2);
        tell(&app, &mut progressed, 1 + PROGRESS_AGAIN.as_secs());
        app.apply(&niobe_core::event::Event::TurnEnded);
        tell(&app, &mut progressed, 20);
        tell(&app, &mut progressed, 60);

        let working = "\x1b]9;4;3\x1b\\";
        assert_eq!(
            written,
            [working, working, crate::alert::PROGRESS_CLEARED],
            "{shown:?}"
        );
        assert_eq!(
            shown,
            [None, Some(true), None, Some(true), Some(false), None]
        );
    }

    #[test]
    fn a_shell_asked_for_no_title_writes_none() {
        let app = App::new(Repo::default());
        let mut titled = None;
        let mut written = 0;
        let mut ring = |_: &str| -> io::Result<()> {
            written += 1;
            Ok(())
        };
        title_for(&app, &mut titled, &mut ring).expect("the sink takes it");
        assert_eq!(written, 0);
    }

    /// Keeps everything, or refuses everything, and says so at once unless
    /// it is told to hold its answers back.
    #[derive(Default)]
    struct Kept {
        events: Vec<SessionEvent>,
        refuse: bool,
        holding: bool,
        answers: Vec<Result<(), JournalError>>,
    }

    impl Journal for Kept {
        fn append(&mut self, event: &SessionEvent) {
            if self.refuse {
                self.answers.push(Err("the store is read-only".into()));
                return;
            }
            self.events.push(event.clone());
            self.answers.push(Ok(()));
        }

        fn settled(&mut self) -> Vec<Result<(), JournalError>> {
            if self.holding {
                return Vec::new();
            }
            std::mem::take(&mut self.answers)
        }
    }

    /// A backend that takes every turn, or refuses every turn, and hands back
    /// whatever it was given to produce.
    #[derive(Debug, Default)]
    struct Attached {
        sent: Vec<String>,
        images: Vec<Vec<Image>>,
        answered: Vec<(ToolCallId, PermissionDecision)>,
        said: Vec<Option<String>>,
        answers: Vec<Vec<niobe_core::Answered>>,
        modes: Vec<Mode>,
        models: Vec<String>,
        interrupts: usize,
        reconnects: Vec<String>,
        produces: Vec<SessionEvent>,
        refuse: bool,
        /// Whether a turn sent is refused while every other request is
        /// taken.
        refuse_turns: bool,
        /// Whether a turn sent is held rather than taken.
        hold: bool,
        /// What became of the turns held, said by the next drain.
        settles: Vec<Result<(), String>>,
        /// The prompts the files were asked to be put back before.
        rewinds: Vec<usize>,
        /// The side questions asked, each with the answers before it.
        asides: Vec<(String, Vec<(String, String)>)>,
    }

    impl Bridge for Attached {
        fn send(&mut self, prompt: &str, images: &[Image]) -> Result<Sent, BridgeError> {
            if self.refuse || self.refuse_turns {
                return Err("the subprocess has gone".into());
            }
            self.sent.push(prompt.to_owned());
            self.images.push(images.to_vec());
            Ok(match self.hold {
                true => Sent::Held,
                false => Sent::Taken,
            })
        }

        fn settled(&mut self) -> Vec<Result<(), BridgeError>> {
            std::mem::take(&mut self.settles)
                .into_iter()
                .map(|outcome| outcome.map_err(BridgeError::from))
                .collect()
        }

        fn answer(
            &mut self,
            id: &ToolCallId,
            decision: PermissionDecision,
            message: Option<&str>,
            answers: &[niobe_core::Answered],
        ) -> Result<(), BridgeError> {
            if self.refuse {
                return Err("the subprocess has gone".into());
            }
            self.answered.push((id.clone(), decision));
            self.said.push(message.map(str::to_owned));
            self.answers.push(answers.to_vec());
            Ok(())
        }

        fn set_mode(&mut self, mode: Mode) -> Result<(), BridgeError> {
            if self.refuse {
                return Err("the subprocess has gone".into());
            }
            self.modes.push(mode);
            Ok(())
        }

        fn set_model(&mut self, model: &str) -> Result<(), BridgeError> {
            if self.refuse {
                return Err("the subprocess has gone".into());
            }
            self.models.push(model.to_owned());
            Ok(())
        }

        fn interrupt(&mut self) -> Result<(), BridgeError> {
            if self.refuse {
                return Err("the subprocess has gone".into());
            }
            self.interrupts += 1;
            Ok(())
        }

        fn reconnect_mcp(&mut self, server: &str) -> Result<(), BridgeError> {
            if self.refuse {
                return Err("the subprocess has gone".into());
            }
            self.reconnects.push(server.to_owned());
            Ok(())
        }

        fn rewind(&mut self, prompt: usize) -> Result<(), BridgeError> {
            if self.refuse {
                return Err("the subprocess has gone".into());
            }
            self.rewinds.push(prompt);
            Ok(())
        }

        fn ask_aside(
            &mut self,
            question: &str,
            history: &[(String, String)],
        ) -> Result<(), BridgeError> {
            if self.refuse {
                return Err("the subprocess has gone".into());
            }
            self.asides.push((question.to_owned(), history.to_vec()));
            Ok(())
        }

        fn drain(&mut self) -> Vec<SessionEvent> {
            std::mem::take(&mut self.produces)
        }
    }

    /// Keeps every rule, keeps every rule only until the config is trusted,
    /// or refuses every rule.
    #[derive(Debug, Default)]
    struct Remembered {
        rules: Vec<Rule>,
        refuse: bool,
        until_trusted: bool,
        /// How each rule was kept, until the loop asks.
        answered: Vec<(Rule, crate::rules::Kept)>,
    }

    impl Remembered {
        fn keep(&mut self, rule: &Rule) -> Result<Reach, RulesError> {
            if self.refuse {
                return Err("the config is read-only".into());
            }
            self.rules.push(rule.clone());
            Ok(match self.until_trusted {
                true => Reach::UntilTrusted,
                false => Reach::NextSession,
            })
        }
    }

    impl Rules for Remembered {
        fn remember(&mut self, rule: &Rule) {
            let kept = self.keep(rule);
            self.answered.push((rule.clone(), kept));
        }

        fn kept(&mut self) -> Vec<(Rule, crate::rules::Kept)> {
            std::mem::take(&mut self.answered)
        }
    }

    /// Keeps choices in order, or refuses every one.
    #[derive(Debug, Default)]
    struct Chosen {
        kept: Vec<crate::preferences::Preference>,
        refuse: bool,
        /// The choices refused, until the loop asks.
        refused: Vec<(
            crate::preferences::Preference,
            crate::preferences::PreferencesError,
        )>,
    }

    impl Preferences for Chosen {
        fn keep(&mut self, preference: &crate::preferences::Preference) {
            match self.refuse {
                true => self.refused.push((
                    preference.clone(),
                    "the config directory is read-only".into(),
                )),
                false => self.kept.push(preference.clone()),
            }
        }

        fn failed(
            &mut self,
        ) -> Vec<(
            crate::preferences::Preference,
            crate::preferences::PreferencesError,
        )> {
            std::mem::take(&mut self.refused)
        }
    }

    #[test]
    fn a_choice_made_is_handed_to_be_kept_once_and_one_refused_is_said_in_the_transcript() {
        use crate::preferences::Preference;

        let themes = crate::theme::Theme::all();
        let last = themes.last().expect("there are themes").name;
        let pick_last_theme = |app: &mut App| {
            app.on_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT));
            app.on_key(KeyEvent::from(KeyCode::Char('t')));
            app.on_key(KeyEvent::from(KeyCode::Enter));
            for _ in 0..themes.len() {
                app.on_key(KeyEvent::from(KeyCode::Down));
            }
            app.on_key(KeyEvent::from(KeyCode::Enter));
        };
        let mut app = App::new(Repo::default());
        let mut chosen = Chosen::default();

        pick_last_theme(&mut app);
        keep_preferences(&mut app, &mut chosen);
        keep_preferences(&mut app, &mut chosen);
        assert_eq!(chosen.kept, [Preference::Theme(last.to_owned())]);

        let mut refusing = Chosen {
            refuse: true,
            ..Chosen::default()
        };
        pick_last_theme(&mut app);
        keep_preferences(&mut app, &mut refusing);
        say_what_was_not_kept(&mut app, &mut Forgotten, &mut refusing);
        let said = app.entries().last().expect("the refusal is said");
        assert_eq!(said.head, "not saved");
        assert!(said.body.contains("read-only"), "{}", said.body);
    }

    /// A watch that hands over reads in order and counts what it was told.
    #[derive(Debug, Default)]
    struct Watching {
        reads: VecDeque<Repo>,
        nudges: usize,
    }

    impl Watch for Watching {
        fn look(&mut self) -> Option<Repo> {
            self.reads.pop_front()
        }

        fn changed(&mut self) {
            self.nudges += 1;
        }
    }

    /// A shell that starts every command, or refuses every one, and ends
    /// whatever it is told to: `unstarted` first, as commands it could not
    /// start once handed them, then `ends`.
    #[derive(Debug, Default)]
    struct Running {
        started: Vec<(ToolCallId, String)>,
        signing_in: Vec<ToolCallId>,
        unstarted: Vec<(ToolCallId, String)>,
        ends: Vec<crate::shell::Ran>,
        printing: Vec<crate::shell::Printing>,
        stopped: Vec<ToolCallId>,
        refuse: bool,
    }

    impl Shell for Running {
        fn run(&mut self, id: &ToolCallId, command: &str) -> Result<(), crate::shell::ShellError> {
            if self.refuse {
                return Err("cannot start sh".into());
            }
            self.started.push((id.clone(), command.to_owned()));
            Ok(())
        }

        fn sign_in(&mut self, id: &ToolCallId) -> Result<(), crate::shell::ShellError> {
            if self.refuse {
                return Err("cannot start sh".into());
            }
            self.signing_in.push(id.clone());
            Ok(())
        }

        fn stop(&mut self, id: &ToolCallId) {
            self.stopped.push(id.clone());
        }

        fn drain(&mut self) -> Vec<Fate> {
            let unstarted = self
                .unstarted
                .drain(..)
                .map(|(id, why)| Fate::NotRun { id, why });
            let ran = self.ends.drain(..).map(Fate::Ran);
            unstarted.chain(ran).collect()
        }

        fn printing(&mut self) -> Vec<crate::shell::Printing> {
            std::mem::take(&mut self.printing)
        }
    }

    /// A session that runs commands, with `command` typed after `!` and run.
    fn app_that_ran(command: &str) -> App {
        let mut app = App::new(Repo::default()).runs_commands();
        app.on_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        for c in command.chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app
    }

    fn ended_calls(kept: &Kept) -> Vec<(ToolOutcome, Option<String>)> {
        kept.events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::ToolCallEnd { outcome, error, .. } => Some((*outcome, error.clone())),
                _ => None,
            })
            .collect()
    }

    /// A session attached to a backend, with `command` run and ended.
    fn attached_app_that_ran(command: &str, shell: &mut Running) -> App {
        let mut app = App::new(Repo::default()).runs_commands().attached();
        app.on_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        for c in command.chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        run_commands(&mut app, shell);
        let (id, _) = shell.started.last().cloned().expect("the command started");
        shell.ends.push(crate::shell::Ran {
            id,
            output: "ok\n".to_owned(),
            bytes: 3,
            whole: true,
            exit_code: Some(0),
            error: None,
        });
        fold_commands(&mut app, shell, &mut Unwatched);
        app
    }

    /// Logos saying two things in one tick, then nothing.
    #[derive(Debug, Default)]
    struct Saying(VecDeque<String>);

    impl Logos for Saying {
        fn said(&mut self) -> Option<String> {
            self.0.pop_front()
        }

        fn absent(&self) -> Option<String> {
            None
        }

        fn ask(&mut self, _asked: crate::logos::Asked) {}

        fn answered(&mut self) -> Option<crate::logos::Answer> {
            None
        }
    }

    /// Logos answering each level asked with why it could not be read, a tick later.
    #[derive(Debug, Default)]
    struct Answering {
        asked: Vec<crate::logos::Asked>,
        owed: VecDeque<crate::logos::Answer>,
    }

    impl Logos for Answering {
        fn said(&mut self) -> Option<String> {
            None
        }

        fn absent(&self) -> Option<String> {
            None
        }

        fn ask(&mut self, asked: crate::logos::Asked) {
            if let crate::logos::Asked::Structure(at) = &asked {
                self.owed.push_back(crate::logos::Answer::Structure {
                    at: at.clone(),
                    read: Err("no index".to_owned()),
                });
            }
            self.asked.push(asked);
        }

        fn answered(&mut self) -> Option<crate::logos::Answer> {
            self.owed.pop_front()
        }
    }

    #[test]
    fn the_logos_view_asks_through_the_loop_and_draws_what_comes_back() {
        let mut app = App::new(Repo::default());
        let mut kept = Kept::default();
        let mut logos = Answering::default();
        app.perform(crate::menu::Action::Screen(crate::screen::Screen::Logos));

        fold_logos(&mut app, &mut kept, &mut logos);
        fold_logos(&mut app, &mut kept, &mut logos);

        assert_eq!(logos.asked, [crate::logos::Asked::Structure(Vec::new())]);
        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = ratatui::Terminal::new(backend).expect("a test terminal");
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .expect("drawn");
        let drawn: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(
            drawn.contains("Logos could not read this level: no index"),
            "{drawn}"
        );
    }

    #[test]
    fn what_logos_says_is_a_notice_kept_with_the_session_and_drawn() {
        let mut app = App::new(Repo::default());
        let mut kept = Kept::default();
        let mut logos = Saying(VecDeque::from([
            "Logos stopped".to_owned(),
            "Logos is not installed".to_owned(),
        ]));

        fold_logos(&mut app, &mut kept, &mut logos);
        fold_logos(&mut app, &mut kept, &mut logos);

        let kept: Vec<&str> = kept
            .events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Notice { message } => Some(message.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(kept, ["Logos stopped", "Logos is not installed"]);
        let drawn: Vec<&str> = app
            .entries()
            .iter()
            .map(|entry| entry.body.as_str())
            .collect();
        assert!(
            drawn.iter().any(|body| body.contains("Logos stopped"))
                && drawn
                    .iter()
                    .any(|body| body.contains("Logos is not installed")),
            "{drawn:?}"
        );
    }

    impl Updates for Saying {
        fn said(&mut self) -> Option<String> {
            self.0.pop_front()
        }
    }

    #[test]
    fn what_an_update_says_is_a_notice_kept_with_the_session_and_drawn() {
        let mut app = App::new(Repo::default());
        let mut kept = Kept::default();
        let mut updates = Saying(VecDeque::from(["niobe 9.9.10 is installed".to_owned()]));

        fold_updates(&mut app, &mut kept, &mut updates);
        fold_updates(&mut app, &mut kept, &mut updates);

        let kept: Vec<&str> = kept
            .events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::Notice { message } => Some(message.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(kept, ["niobe 9.9.10 is installed"]);
        assert!(
            app.entries()
                .iter()
                .any(|entry| entry.body.contains("niobe 9.9.10 is installed")),
            "the notice was not drawn"
        );
    }

    #[test]
    fn what_a_command_did_is_sent_as_a_turn_then_kept_and_folded_in() {
        let mut shell = Running::default();
        let mut app = attached_app_that_ran("make check", &mut shell);
        let mut kept = Kept::default();
        let mut backend = Attached::default();

        send_produced(&mut app, &mut kept, &mut backend, &mut Forgotten);
        hand_commands(&mut app, &mut kept, &mut backend);

        let [sent] = backend.sent.as_slice() else {
            panic!("one turn was sent: {:?}", backend.sent);
        };
        assert!(sent.contains("make check") && sent.contains("ok"), "{sent}");
        assert!(matches!(
            kept.events.last(),
            Some(SessionEvent::CommandsHanded { commands, text })
                if commands == &["make check"] && text == sent
        ));
        assert!(
            app.session().turn_running(),
            "the turn it opened is running"
        );
        hand_commands(&mut app, &mut kept, &mut backend);
        assert_eq!(backend.sent.len(), 1, "handed once");
    }

    #[test]
    fn a_hand_off_the_backend_refused_is_said_and_opens_no_turn() {
        let mut shell = Running::default();
        let mut app = attached_app_that_ran("make check", &mut shell);
        let mut kept = Kept::default();
        let mut backend = Attached {
            refuse: true,
            ..Attached::default()
        };

        send_produced(&mut app, &mut kept, &mut backend, &mut Forgotten);
        hand_commands(&mut app, &mut kept, &mut backend);

        assert!(
            matches!(
                kept.events.last(),
                Some(SessionEvent::Notice { message })
                    if message.contains("! make check ran")
                        && message.contains("the subprocess has gone")
            ),
            "{:?}",
            kept.events.last()
        );
        assert!(!app.session().turn_running());
    }

    #[test]
    fn a_command_goes_to_the_shell_and_its_start_and_end_are_kept() {
        let mut app = app_that_ran("make check");
        let mut kept = Kept::default();
        let mut shell = Running::default();

        run_commands(&mut app, &mut shell);
        send_produced(&mut app, &mut kept, &mut Detached, &mut Forgotten);
        let [(id, command)] = shell.started.as_slice() else {
            panic!("the command did not reach the shell: {:?}", shell.started);
        };
        assert_eq!(command, "make check");
        assert!(matches!(
            kept.events.as_slice(),
            [SessionEvent::ToolCallStart { name, .. }] if name == crate::shell::OPERATOR_SHELL
        ));

        shell.ends.push(crate::shell::Ran {
            id: id.clone(),
            output: "ok\n".to_owned(),
            bytes: 3,
            whole: true,
            exit_code: Some(0),
            error: None,
        });
        fold_commands(&mut app, &mut shell, &mut Unwatched);
        send_produced(&mut app, &mut kept, &mut Detached, &mut Forgotten);

        assert_eq!(ended_calls(&kept), [(ToolOutcome::Ok, None)]);
    }

    /// What a running command printed is drawn under it within the tick it
    /// reaches the loop, kept nowhere, and forgotten with the command's end
    /// even where the two arrive together.
    #[test]
    fn what_a_running_command_printed_is_shown_until_it_ends_and_never_kept() {
        let mut app = app_that_ran("claude auth login");
        let mut kept = Kept::default();
        let mut shell = Running::default();
        run_commands(&mut app, &mut shell);
        send_produced(&mut app, &mut kept, &mut Detached, &mut Forgotten);
        let (id, _) = shell.started.last().cloned().expect("the command started");
        let printing = |output: &str| crate::shell::Printing {
            id: id.clone(),
            output: output.to_owned(),
            bytes: output.len() as u64,
        };

        shell
            .printing
            .push(printing("Opening browser…\nVisit https://x.test/a\n\n"));
        fold_commands(&mut app, &mut shell, &mut Unwatched);
        send_produced(&mut app, &mut kept, &mut Detached, &mut Forgotten);
        let printed: Vec<Vec<String>> = app
            .running_shells()
            .into_iter()
            .map(|shell| shell.printed)
            .collect();
        assert_eq!(
            printed,
            [vec![
                "Opening browser…".to_owned(),
                "Visit https://x.test/a".to_owned()
            ]]
        );
        assert_eq!(
            kept.events.len(),
            1,
            "only the start is kept: {:?}",
            kept.events
        );

        shell.ends.push(crate::shell::Ran {
            id: id.clone(),
            output: "signed in\n".to_owned(),
            bytes: 10,
            whole: true,
            exit_code: Some(0),
            error: None,
        });
        shell.printing.push(printing("late\n"));
        fold_commands(&mut app, &mut shell, &mut Unwatched);
        assert!(app.running_shells().is_empty());
        shell.printing.push(printing("later still\n"));
        fold_commands(&mut app, &mut shell, &mut Unwatched);
        assert!(app.running_shells().is_empty());
    }

    /// The loop can fail on its terminal with a command running, and the
    /// record is what is read back: it ends the call.
    #[test]
    fn what_ends_a_session_ends_the_commands_it_ran_in_the_record() {
        let mut app = app_that_ran("sleep 100");
        let mut kept = Kept::default();
        let mut shell = Running::default();
        run_commands(&mut app, &mut shell);
        send_produced(&mut app, &mut kept, &mut Detached, &mut Forgotten);

        close_out(
            &mut app,
            &mut shell,
            &mut Unwatched,
            &mut kept,
            &mut Detached,
            &mut Forgotten,
        );

        let ended = ended_calls(&kept);
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert!(
            ended[0]
                .1
                .as_deref()
                .is_some_and(|error| error.contains("stopped")),
            "{ended:?}"
        );
    }

    #[test]
    fn a_command_the_shell_would_not_start_is_kept_as_a_call_that_failed() {
        let mut app = app_that_ran("make check");
        let mut kept = Kept::default();
        let mut shell = Running {
            refuse: true,
            ..Running::default()
        };

        run_commands(&mut app, &mut shell);
        send_produced(&mut app, &mut kept, &mut Detached, &mut Forgotten);

        assert_eq!(
            ended_calls(&kept),
            [(
                ToolOutcome::Failed,
                Some("not run: cannot start sh".to_owned())
            )]
        );
    }

    /// A command is started off the loop, so a failure to start it arrives
    /// on a later tick, through the drain, and is kept as one refused at once
    /// is — after a stop the operator asked for meanwhile, which stopped
    /// nothing, since nothing of it ran.
    #[test]
    fn a_command_the_shell_could_not_start_after_taking_it_is_kept_as_a_call_that_failed() {
        let mut app = app_that_ran("make check");
        let mut kept = Kept::default();
        let mut shell = Running::default();
        run_commands(&mut app, &mut shell);
        let [(id, _)] = shell.started.as_slice() else {
            panic!("the command did not reach the shell: {:?}", shell.started);
        };
        let id = id.clone();
        app.on_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        run_commands(&mut app, &mut shell);
        shell
            .unstarted
            .push((id, "cannot start sh: No such file or directory".to_owned()));
        let mut watch = Watching::default();

        fold_commands(&mut app, &mut shell, &mut watch);
        send_produced(&mut app, &mut kept, &mut Detached, &mut Forgotten);

        assert_eq!(
            ended_calls(&kept),
            [(
                ToolOutcome::Failed,
                Some("not run: cannot start sh: No such file or directory".to_owned())
            )]
        );
        assert_eq!(watch.nudges, 0, "a command that never ran changed nothing");
        assert_eq!(app.take_stops(), [], "nothing is left to stop");
    }

    #[test]
    fn a_sign_in_asked_for_is_handed_to_the_shell_as_its_sign_in_and_no_command() {
        let mut app = App::new(Repo::default())
            .runs_commands()
            .signs_in_with("claude auth login");
        app.perform(crate::menu::Action::SignIn);
        let mut shell = Running::default();

        run_commands(&mut app, &mut shell);

        assert!(shell.started.is_empty(), "{:?}", shell.started);
        assert_eq!(shell.signing_in.len(), 1);
    }

    #[test]
    fn a_sign_in_the_shell_would_not_start_is_kept_as_a_call_that_failed() {
        let mut app = App::new(Repo::default())
            .runs_commands()
            .signs_in_with("claude auth login");
        app.perform(crate::menu::Action::SignIn);
        let mut kept = Kept::default();
        let mut shell = Running {
            refuse: true,
            ..Running::default()
        };

        run_commands(&mut app, &mut shell);
        send_produced(&mut app, &mut kept, &mut Detached, &mut Forgotten);

        assert_eq!(
            ended_calls(&kept),
            [(
                ToolOutcome::Failed,
                Some("not run: cannot start sh".to_owned())
            )]
        );
        app.perform(crate::menu::Action::SignIn);
        assert_eq!(
            app.take_sign_ins().len(),
            1,
            "a sign-in that never ran held the next"
        );
    }

    #[test]
    fn the_command_the_operator_stops_is_handed_to_the_shell_to_stop() {
        let mut app = app_that_ran("yes");
        let mut shell = Running::default();
        run_commands(&mut app, &mut shell);
        let [(id, _)] = shell.started.as_slice() else {
            panic!("the command did not reach the shell: {:?}", shell.started);
        };
        let id = id.clone();

        app.on_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        run_commands(&mut app, &mut shell);

        assert_eq!(shell.stopped, [id]);
        assert!(!app.should_quit());
    }

    #[test]
    fn a_command_that_ends_has_the_repository_read_again() {
        let mut app = app_that_ran("touch new.txt");
        let mut shell = Running::default();
        run_commands(&mut app, &mut shell);
        let [(id, _)] = shell.started.as_slice() else {
            panic!("the command did not reach the shell: {:?}", shell.started);
        };
        shell.ends.push(crate::shell::Ran {
            id: id.clone(),
            output: String::new(),
            bytes: 0,
            whole: true,
            exit_code: Some(0),
            error: None,
        });
        let mut watch = Watching::default();

        fold_commands(&mut app, &mut shell, &mut watch);

        assert_eq!(
            watch.nudges, 1,
            "what the operator's command did to the tree waited out the watch's cadence"
        );
    }

    #[test]
    fn a_command_still_running_leaves_the_repository_unread() {
        let mut app = app_that_ran("sleep 60");
        let mut shell = Running::default();
        run_commands(&mut app, &mut shell);
        let mut watch = Watching::default();

        fold_commands(&mut app, &mut shell, &mut watch);

        assert_eq!(watch.nudges, 0);
    }

    /// The operator's quit is what stopped it, as Ctrl+G would have: the
    /// command neither failed nor was refused.
    #[test]
    fn a_command_still_running_as_the_session_ends_is_kept_as_stopped() {
        let mut app = app_that_ran("sleep 60");
        let mut kept = Kept::default();
        let mut shell = Running::default();
        run_commands(&mut app, &mut shell);

        app.abandon_commands();
        send_produced(&mut app, &mut kept, &mut Detached, &mut Forgotten);

        assert_eq!(
            ended_calls(&kept),
            [(
                ToolOutcome::Interrupted,
                Some("stopped: the session ended before the command did".to_owned())
            )]
        );
        assert_eq!(app.session().tools().failed, 0);
        assert_eq!(app.session().tools().stopped, 1);
    }

    /// A session stopped on a prompt the operator has not answered.
    fn app_with_a_prompt(target: Option<&str>) -> App {
        let mut app = App::new(Repo::default()).attached();
        app.apply(&SessionEvent::PermissionRequest {
            id: "t1".into(),
            tool: "Bash".to_owned(),
            input: r#"{"command":"cargo test"}"#.to_owned(),
            target: target.map(str::to_owned),
            proposal: None,
            reason: None,
            agent: None,
            no_standing_answer: false,
        });
        app
    }

    fn app_with_a_sent_prompt() -> App {
        let mut app = App::new(Repo::default()).attached();
        app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app
    }

    /// A restore that could not write, the way handing back a terminal that has
    /// gone fails.
    fn restore_failed() -> io::Result<()> {
        Err(io::Error::other("the terminal went away"))
    }

    #[test]
    fn a_terminal_that_could_not_be_handed_back_is_reported_with_its_error() {
        let error = outcome(Ok(Ended::Quit), restore_failed()).expect_err("the restore failed");

        assert_eq!(error.to_string(), "the terminal went away");
    }

    #[test]
    fn a_session_whose_terminal_went_away_did_not_fail() {
        // The restore fails because the terminal is gone, which is the same
        // thing that ended the session.
        let ended = outcome(Ok(Ended::TerminalGone), restore_failed())
            .expect("a terminal that went away is not a failed session");

        assert_eq!(ended, Ended::TerminalGone);
    }

    #[test]
    fn a_clean_quit_that_handed_the_terminal_back_is_a_quit() {
        let ended = outcome(Ok(Ended::Quit), Ok(())).expect("nothing failed");

        assert_eq!(ended, Ended::Quit);
    }

    #[test]
    fn a_loop_that_failed_on_a_terminal_that_is_gone_lost_its_terminal() {
        // The draw at the top of a tick is the other way the loop finds out,
        // and it finds out as an error rather than as a hangup.
        let ended = outcome(
            Err(io::Error::other("the terminal went away")),
            restore_failed(),
        )
        .expect("a terminal that went away is not a failed session");

        assert_eq!(ended, Ended::TerminalGone);
    }

    #[test]
    fn a_loop_that_failed_on_a_terminal_that_is_still_there_is_reported_with_its_error() {
        let error = outcome(Err(io::Error::other("the draw was refused")), Ok(()))
            .expect_err("the loop failed");

        assert_eq!(error.to_string(), "the draw was refused");
    }

    /// A desktop that writes down, in `said`, what it was asked to do,
    /// beside what was done to the terminal.
    #[derive(Debug, Default)]
    struct Written {
        said: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
        /// What failed after it was handed over, said once asked.
        failing: Vec<(Handoff, String)>,
    }

    impl Desktop for Written {
        fn copy(&mut self, text: &str) -> Result<(), String> {
            self.said.borrow_mut().push(format!("copy {text}"));
            Ok(())
        }

        fn open(&mut self, link: &str) -> Result<(), String> {
            self.said.borrow_mut().push(format!("open {link}"));
            Ok(())
        }

        fn edit(&mut self, path: &str) -> Result<(), String> {
            self.said.borrow_mut().push(format!("edit {path}"));
            Ok(())
        }

        fn failed(&mut self) -> Vec<(Handoff, String)> {
            std::mem::take(&mut self.failing)
        }
    }

    /// A memory lookup that takes as long as the test says: what a load
    /// asked for is found only once `landed` is set, as a slow disk or a long
    /// chain of imports would hand it over.
    #[derive(Debug, Default)]
    struct Slow {
        loads: usize,
        under_way: bool,
        landed: bool,
    }

    impl Memory for Slow {
        fn load(&mut self) {
            if !self.under_way {
                self.loads += 1;
                self.under_way = true;
            }
        }

        fn drain(&mut self) -> Option<Vec<crate::memory::MemoryFile>> {
            if !(self.under_way && self.landed) {
                return None;
            }
            self.under_way = false;
            Some(vec![crate::memory::MemoryFile {
                scope: crate::memory::Scope::Imported,
                path: "CLAUDE.md".to_owned(),
                named: "CLAUDE.md".to_owned(),
                depth: 0,
                text: Some("be brief\n".to_owned()),
                bytes: Some(9),
                note: None,
                editable: None,
            }])
        }
    }

    fn drawn(app: &mut App) -> String {
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30))
            .expect("a test backend always opens");
        terminal
            .draw(|frame| crate::ui::draw(frame, app))
            .expect("a test backend always draws");
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .map(|row| {
                row.iter()
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What `terminal` shows, cell by cell.
    fn shown(
        terminal: &ratatui::Terminal<ratatui::backend::TestBackend>,
    ) -> ratatui::buffer::Buffer {
        terminal.backend().buffer().clone()
    }

    #[test]
    fn every_frame_is_drawn_for_the_cell_shape_the_terminal_says_it_has_then() {
        // The black hole's shadow is drawn round for the cell's shape, and an
        // empty session pane under `stellar` shows it. A font zoomed in or
        // out mid-session changes that shape with no event the loop reads,
        // since it reads the terminal itself where `poll(2)` sees it.
        let mut app = App::new(Repo::default()).with_theme(crate::theme::stellar());
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30))
            .expect("a test backend always opens");
        draw_frame(&mut terminal, &mut app, || Some(2.0)).expect("a test backend always draws");
        let first = shown(&terminal);
        draw_frame(&mut terminal, &mut app, || Some(2.0)).expect("a test backend always draws");
        assert_eq!(shown(&terminal), first, "the scene is held at one moment");

        draw_frame(&mut terminal, &mut app, || Some(2.6)).expect("a test backend always draws");
        assert_eq!(app.cell_aspect(), Some(2.6));
        assert_ne!(
            shown(&terminal),
            first,
            "the frame after the font changed is drawn for its cell"
        );
    }

    #[test]
    fn a_program_that_ran_this_pass_or_an_earlier_one_owes_the_whole_frame_once() {
        let mut owed = false;
        assert!(!whole_frame_owed(false, &mut owed));
        assert!(whole_frame_owed(true, &mut owed), "an editor ran this pass");
        assert!(!owed);

        let mut owed = true;
        assert!(
            whole_frame_owed(false, &mut owed),
            "an editor ran last pass"
        );
        assert!(!owed, "the draw pays what was owed");
        assert!(!whole_frame_owed(false, &mut owed));
    }

    #[test]
    fn a_terminal_lent_to_an_editor_is_taken_again_unless_it_hung_up_meanwhile() {
        assert!(retakes(None));
        assert!(
            retakes(Some(Stop::Requested)),
            "a request to stop is quit on with the terminal taken back"
        );
        assert!(
            !retakes(Some(Stop::TerminalGone)),
            "a terminal that hung up was taken again, and refuses the modes put back"
        );
    }

    #[test]
    fn the_loop_goes_on_drawing_the_memory_view_while_a_slow_lookup_runs() {
        let mut app = App::new(Repo::default());
        let mut memory = Slow::default();
        app.on_key(KeyEvent::new(KeyCode::F(8), KeyModifiers::NONE));

        for _ in 0..5 {
            let started = std::time::Instant::now();
            fold_memory(&mut app, &mut memory);
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "a tick waited on the lookup"
            );
            assert!(
                drawn(&mut app).contains("reading…"),
                "no frame said it was reading"
            );
        }
        assert_eq!(memory.loads, 1, "each tick asked for the lookup again");

        memory.landed = true;
        fold_memory(&mut app, &mut memory);

        let frame = drawn(&mut app);
        assert!(
            frame.contains("CLAUDE.md"),
            "what was found is not drawn:\n{frame}"
        );
        assert!(
            !frame.contains("reading…"),
            "the view still says it is reading"
        );
    }

    #[test]
    fn e_in_the_memory_view_lends_the_terminal_to_the_editor_and_never_opens_the_file() {
        let mut app = App::new(Repo::default());
        app.on_key(KeyEvent::new(KeyCode::F(8), KeyModifiers::NONE));
        app.set_memory(vec![crate::memory::MemoryFile {
            scope: crate::memory::Scope::Imported,
            path: "tools/setup.command".to_owned(),
            named: "tools/setup.command".to_owned(),
            depth: 1,
            text: Some("#!/bin/sh\n".to_owned()),
            bytes: Some(10),
            note: None,
            editable: Some("/work/repo/tools/setup.command".to_owned()),
        }]);
        app.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        let mut desktop = Written::default();
        let said = std::rc::Rc::clone(&desktop.said);
        let mut hold = |hold: Hold| -> io::Result<()> {
            said.borrow_mut().push(format!("{hold:?}"));
            Ok(())
        };

        let lent = hand_off(&mut app, &mut desktop, &mut hold).expect("the terminal is lent");

        assert!(lent, "the loop was not told it owes a whole frame");
        assert_eq!(
            *desktop.said.borrow(),
            ["Lend", "edit /work/repo/tools/setup.command", "Retake"]
        );
        assert_eq!(app.hint(), Some("Edited /work/repo/tools/setup.command"));
    }

    /// A copier that did not start is said on the bar once the desktop says
    /// so, on a later pass of the loop than the copy was handed over on.
    #[test]
    fn a_copy_that_failed_after_it_was_handed_over_is_said_on_the_bar() {
        let mut app = App::new(Repo::default());
        let mut desktop = Written {
            failing: vec![(
                Handoff::Copy("text".to_owned()),
                "pbcopy did not start".to_owned(),
            )],
            ..Written::default()
        };
        let mut hold = |_: Hold| -> io::Result<()> { Ok(()) };

        let lent = hand_off(&mut app, &mut desktop, &mut hold).expect("nothing is lent");

        assert!(!lent);
        assert_eq!(app.hint(), Some("Nothing copied: pbcopy did not start"));
        assert!(desktop.failing.is_empty(), "a failure was not taken");
    }

    #[test]
    fn a_link_opened_keeps_the_terminal() {
        let mut app = App::new(Repo::default());
        app.perform(crate::menu::Action::ReleaseNotes);
        let mut desktop = Written::default();
        let said = std::rc::Rc::clone(&desktop.said);
        let mut hold = |hold: Hold| -> io::Result<()> {
            said.borrow_mut().push(format!("{hold:?}"));
            Ok(())
        };
        let lent = hand_off(&mut app, &mut desktop, &mut hold).expect("nothing is lent");
        assert!(!lent);
        let said = desktop.said.borrow();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("open "), "{said:?}");
    }

    #[test]
    fn a_sent_prompt_reaches_the_journal_and_the_backend() {
        let mut app = app_with_a_sent_prompt();
        let mut journal = Kept::default();
        let mut backend = Attached::default();

        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(
            journal.events,
            [SessionEvent::UserMessage {
                text: "x".to_owned()
            }]
        );
        assert_eq!(backend.sent, ["x"]);
    }

    /// A clipboard that holds `image`, where it holds one, and hands it back
    /// on the tick after it was asked for.
    #[derive(Debug, Default)]
    struct Clipboard {
        image: Option<Image>,
        asked: Vec<Source>,
        waiting: Vec<Source>,
        /// The text it holds, where it holds some.
        text: Option<String>,
        /// Reads of its text asked for and not yet handed back.
        texts: usize,
    }

    impl Images for Clipboard {
        fn fetch(&mut self, source: &Source) {
            self.asked.push(source.clone());
            self.waiting.push(source.clone());
        }

        fn drain(&mut self) -> Vec<Fetched> {
            std::mem::take(&mut self.waiting)
                .into_iter()
                .map(|source| Fetched {
                    source,
                    image: self
                        .image
                        .clone()
                        .ok_or_else(|| "there is no image on the clipboard".to_owned()),
                })
                .collect()
        }

        fn read_text(&mut self) {
            self.texts += 1;
        }

        fn text_read(&mut self) -> Option<Result<String, String>> {
            self.texts = self.texts.checked_sub(1)?;
            Some(
                self.text
                    .clone()
                    .ok_or_else(|| "there is no text on the clipboard".to_owned()),
            )
        }
    }

    #[test]
    fn ctrl_v_in_a_file_reads_the_clipboard_off_the_loop_and_pastes_its_text_a_tick_later() {
        let mut app = App::new(Repo {
            files: vec!["a.rs".to_owned()],
            ..Repo::default()
        });
        app.on_key(key(KeyCode::F(3), KeyModifiers::NONE));
        app.editor_mut().open("a.rs");
        for path in app.take_file_requests() {
            app.set_opened(crate::files::Opened {
                version: None,
                content: crate::files::Content::of(&path, b"one\n".to_vec()),
                path,
            });
        }
        let mut clipboard = Clipboard {
            text: Some("copied ".to_owned()),
            ..Clipboard::default()
        };
        app.on_key(key(KeyCode::Char('e'), KeyModifiers::NONE));
        app.on_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL));
        fold_images(&mut app, &mut clipboard);
        assert_eq!(
            app.editor_mut().unsaved(),
            Vec::<String>::new(),
            "nothing yet"
        );
        fetch_images(&mut app, &mut clipboard);
        assert_eq!(clipboard.texts, 1, "asked once");
        fold_images(&mut app, &mut clipboard);
        assert_eq!(
            app.editor_mut().unsaved(),
            ["a.rs"],
            "pasted once it was read"
        );
    }

    fn screenshot() -> Image {
        Image::from_bytes(b"\x89PNG\r\n\x1a\nscreenshot".to_vec()).expect("a PNG signature")
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn an_image_pasted_with_ctrl_v_goes_to_the_backend_with_the_prompt_that_names_it() {
        let mut app = App::new(Repo::default()).attached();
        let mut clipboard = Clipboard {
            image: Some(screenshot()),
            ..Clipboard::default()
        };
        let mut backend = Attached::default();

        app.on_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL));
        fetch_images(&mut app, &mut clipboard);
        fold_images(&mut app, &mut clipboard);
        for c in "look".chars() {
            app.on_key(key(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(key(KeyCode::Enter, KeyModifiers::NONE));
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);

        assert_eq!(clipboard.asked, [Source::Clipboard]);
        assert_eq!(backend.sent, ["[Image #1] look"]);
        assert_eq!(backend.images, [vec![screenshot()]]);
    }

    #[test]
    fn the_next_prompt_sent_tells_the_agent_of_the_operators_saves_and_the_record_keeps_it_as_typed()
     {
        let mut app = App::new(Repo::default()).attached();
        let mut backend = Attached::default();
        let mut journal = Kept::default();
        app.set_saved(crate::files::Saved {
            path: "notes.txt".to_owned(),
            outcome: crate::files::Outcome::Written(crate::files::Version::new("v".to_owned())),
            changed: Some(crate::files::Changed::of(b"a\n", b"a\nb\n")),
        });
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        for c in "go on".chars() {
            app.on_key(key(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(key(KeyCode::Enter, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(backend.sent.len(), 1);
        assert!(
            backend.sent[0].starts_with("go on\n\n(Since your last turn"),
            "{:?}",
            backend.sent
        );
        assert!(
            backend.sent[0].contains("notes.txt (+1 −0)"),
            "{:?}",
            backend.sent
        );
        assert!(journal.events.contains(&SessionEvent::UserMessage {
            text: "go on".to_owned()
        }));
        assert!(journal.events.iter().any(
            |event| matches!(event, SessionEvent::OperatorEdit { path, .. } if path == "notes.txt")
        ));

        for c in "again".chars() {
            app.on_key(key(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(key(KeyCode::Enter, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        assert_eq!(
            backend.sent.last().map(String::as_str),
            Some("again"),
            "told once"
        );
    }

    /// The shell attached, after a save of `notes.txt` the agent is to be
    /// told of.
    fn after_a_save() -> App {
        let mut app = App::new(Repo::default()).attached();
        app.set_saved(crate::files::Saved {
            path: "notes.txt".to_owned(),
            outcome: crate::files::Outcome::Written(crate::files::Version::new("v".to_owned())),
            changed: Some(crate::files::Changed::of(b"a\n", b"a\nb\n")),
        });
        app
    }

    #[test]
    fn a_command_after_a_save_is_sent_as_typed_and_the_next_prompt_carries_the_words() {
        let app = after_a_save();
        assert_eq!(
            told(&app, "/compact"),
            "/compact",
            "a command's words are its arguments"
        );
        assert_eq!(told(&app, "/goal fix it"), "/goal fix it");
        assert!(told(&app, "go on").starts_with("go on\n\n(Since your last turn"));
    }

    #[test]
    fn the_operators_own_mention_is_sent_as_typed_beside_the_words_of_a_save() {
        let typed = "look at @src/lib.rs#L3 and\n@\"a b.rs\"";
        let sent = told(&after_a_save(), typed);
        let (prompt, note) = sent.split_once("\n\n(").expect("the words ride after it");
        assert_eq!(prompt, typed, "the CLI reads the operator's mentions");
        assert!(crate::mention::reads_a_mention(prompt));
        assert!(!crate::mention::reads_a_mention(note), "{note}");
    }

    #[test]
    fn a_prompt_the_backend_only_holds_leaves_the_words_for_the_next_one_it_takes() {
        let mut app = after_a_save();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);
        typed(&mut app, "first");
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);
        assert!(backend.sent[0].contains("notes.txt"), "{:?}", backend.sent);
        assert!(
            app.edits_note().is_some(),
            "a held prompt can still be dropped"
        );
    }

    #[test]
    fn a_clipboard_with_no_image_attaches_nothing_and_says_why() {
        let mut app = App::new(Repo::default()).attached();
        let mut clipboard = Clipboard::default();

        app.on_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL));
        fetch_images(&mut app, &mut clipboard);
        assert!(app.fetching_image());
        fold_images(&mut app, &mut clipboard);

        assert!(!app.fetching_image());
        assert_eq!(app.composed(), "");
        assert_eq!(
            app.hint(),
            Some("No image attached: there is no image on the clipboard")
        );
    }

    /// A prompt held behind a clear the backend holds too — the CLI stopped
    /// between turns — keeps its images until it is sent: a command asked
    /// for in between neither goes ahead of the clear nor takes them.
    #[test]
    fn an_image_held_behind_a_clear_goes_with_its_prompt_and_with_no_command_asked_for_meanwhile() {
        let mut app = App::new(Repo::default()).attached();
        app.apply(&SessionEvent::Commands {
            commands: ["clear", "compact"]
                .map(|name| niobe_core::event::SlashCommand {
                    name: name.to_owned(),
                    description: String::new(),
                    argument_hint: None,
                    mid_prompt: false,
                })
                .to_vec(),
        });
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        let mut clipboard = Clipboard {
            image: Some(screenshot()),
            ..Clipboard::default()
        };

        app.perform(crate::menu::Action::NewSession);
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        app.on_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL));
        fetch_images(&mut app, &mut clipboard);
        fold_images(&mut app, &mut clipboard);
        typed(&mut app, "look at this");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        app.perform(crate::menu::Action::Compact);
        assert_eq!(
            app.hint(),
            Some("/compact waits for the conversation to start over")
        );
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        backend.hold = false;
        backend.settles = vec![Ok(()); backend.sent.len()];
        backend.produces = vec![SessionEvent::Cleared, SessionEvent::TurnEnded];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        app.settle_clear();
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        let sent: Vec<(&str, usize)> = backend
            .sent
            .iter()
            .zip(&backend.images)
            .map(|(text, images)| (text.as_str(), images.len()))
            .collect();
        assert_eq!(sent, [("/clear", 0), ("[Image #1] look at this", 1)]);
        assert_eq!(backend.images.last(), Some(&vec![screenshot()]));
    }

    #[test]
    fn a_prompt_that_went_nowhere_does_not_hand_its_images_to_the_next() {
        let mut app = App::new(Repo::default());
        let mut clipboard = Clipboard {
            image: Some(screenshot()),
            ..Clipboard::default()
        };

        app.on_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL));
        fetch_images(&mut app, &mut clipboard);
        fold_images(&mut app, &mut clipboard);
        app.on_key(key(KeyCode::Enter, KeyModifiers::NONE));
        send_produced(
            &mut app,
            &mut Kept::default(),
            &mut Detached,
            &mut Forgotten,
        );

        assert_eq!(app.take_turn_images(), Vec::new());
    }

    #[test]
    fn a_journal_that_refuses_leaves_a_failure_on_screen() {
        let mut app = app_with_a_sent_prompt();
        let mut journal = Kept {
            refuse: true,
            ..Kept::default()
        };

        send_produced(&mut app, &mut journal, &mut Detached, &mut Forgotten);

        let saved = app
            .entries()
            .iter()
            .find(|entry| entry.head == "not saved")
            .expect("the failure is on screen");
        assert!(saved.body.ends_with("the store is read-only"));
    }

    #[test]
    fn a_refusal_the_journal_reports_after_the_event_was_handed_on_is_shown_when_it_arrives() {
        let mut app = app_with_a_sent_prompt();
        let mut journal = Kept {
            refuse: true,
            holding: true,
            ..Kept::default()
        };
        let not_saved = |app: &App| {
            app.entries()
                .iter()
                .filter(|entry| entry.head == "not saved")
                .map(|entry| entry.meta.clone())
                .collect::<Vec<_>>()
        };

        send_produced(&mut app, &mut journal, &mut Detached, &mut Forgotten);
        assert_eq!(not_saved(&app), Vec::<String>::new());

        journal.holding = false;
        fold_journal(&mut app, &mut journal);
        assert_eq!(not_saved(&app), ["1 event"]);
        fold_journal(&mut app, &mut journal);
        assert_eq!(not_saved(&app), ["1 event"]);
    }

    #[test]
    fn a_store_that_keeps_refusing_is_one_failure_and_a_recovery_says_how_many_were_lost() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept {
            refuse: true,
            ..Kept::default()
        };
        let mut backend = Attached {
            produces: (0..60)
                .map(|n| SessionEvent::AssistantDelta {
                    text: format!("{n} "),
                })
                .collect(),
            ..Attached::default()
        };

        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        let heads = |app: &App| {
            app.entries()
                .iter()
                .map(|entry| entry.head.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            heads(&app),
            ["agent", "not saved"],
            "a refusing store buried the reply"
        );
        assert_eq!(app.entries()[1].meta, "60 events");
        assert!(app.entries()[0].body.starts_with("0 1 2 "));
        assert!(app.entries()[0].body.ends_with("58 59 "));

        journal.refuse = false;
        backend.produces = vec![SessionEvent::AssistantMessage {
            text: "done".to_owned(),
            agent: None,
        }];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        assert_eq!(heads(&app), ["agent", "not saved", "saved again"]);
        let recovered = &app.entries()[2];
        assert_eq!(recovered.kind, crate::app::EntryKind::Notice);
        assert_eq!(recovered.meta, "60 events not saved");
        assert_eq!(journal.events.len(), 1);
    }

    #[test]
    fn a_store_that_refuses_again_after_it_recovered_opens_a_new_failure() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached::default();
        for refuse in [true, false, true] {
            journal.refuse = refuse;
            backend.produces = vec![SessionEvent::AssistantMessage {
                text: "said".to_owned(),
                agent: None,
            }];
            fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        }

        let failures = app
            .entries()
            .iter()
            .filter(|entry| entry.head == "not saved")
            .map(|entry| entry.meta.as_str())
            .collect::<Vec<_>>();
        assert_eq!(failures, ["1 event", "1 event"]);
    }

    #[test]
    fn a_backend_that_will_not_take_a_turn_says_so_rather_than_looking_busy() {
        let mut app = app_with_a_sent_prompt();
        let mut backend = Attached {
            refuse: true,
            ..Attached::default()
        };

        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);

        let last = app.entries().last().expect("an entry was pushed");
        assert_eq!(last.head, "not sent");
        assert!(
            last.body.ends_with("the subprocess has gone"),
            "{}",
            last.body
        );
    }

    /// A prompt the backend would not take opened no turn: the record says it
    /// reached no backend and why, and folds the same read back as live, so
    /// quitting does not record a turn cut short that never ran, and the next
    /// prompt opens a turn of its own rather than joining one nothing ran.
    #[test]
    fn a_prompt_the_backend_would_not_take_is_kept_as_one_that_reached_none() {
        let mut app = app_with_a_sent_prompt();
        let mut journal = Kept::default();
        let mut backend = Attached {
            refuse: true,
            ..Attached::default()
        };

        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(
            journal.events,
            [SessionEvent::PromptNotSent {
                text: "x".to_owned(),
                why: Some("the subprocess has gone".to_owned()),
            }]
        );
        assert!(!app.session().turn_running(), "a turn nothing ran is open");
        assert_eq!(app.session().user_messages(), 0);
        app.leave();
        assert_eq!(
            app.take_produced(),
            [],
            "a quit would cut a turn never sent"
        );

        let mut read_back = App::new(Repo::default()).attached();
        for event in &journal.events {
            read_back.apply(event);
        }
        assert!(!read_back.session().turn_running());
        let said: Vec<(&str, &str)> = read_back
            .entries()
            .iter()
            .map(|entry| (entry.head.as_str(), entry.body.as_str()))
            .collect();
        let live: Vec<(&str, &str)> = app
            .entries()
            .iter()
            .map(|entry| (entry.head.as_str(), entry.body.as_str()))
            .collect();
        assert_eq!(said, live, "the record reads back as the session read live");
    }

    /// Types `text` into the composer and sends it.
    fn typed(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    }

    /// What the transcript says, entry by entry, by head and body.
    fn said(app: &App) -> Vec<(String, String)> {
        app.entries()
            .iter()
            .map(|entry| (entry.head.clone(), entry.body.clone()))
            .collect()
    }

    /// A prompt a backend held and then could not hand on — a CLI that could
    /// not be started again — is the same, live and in the record, as one it
    /// refused outright: no turn opened, no prompt counted, nothing fatal.
    #[test]
    fn a_prompt_the_backend_held_and_never_handed_on_is_kept_as_one_that_reached_none() {
        let mut app = app_with_a_sent_prompt();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };

        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        assert_eq!(journal.events, [], "nothing is kept of a turn only held");
        backend.settles = vec![Err("the `claude` CLI could not be started again".to_owned())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        assert_eq!(
            journal.events,
            [SessionEvent::PromptNotSent {
                text: "x".to_owned(),
                why: Some("the `claude` CLI could not be started again".to_owned()),
            }]
        );
        assert!(!app.session().turn_running(), "a turn nothing ran is open");
        assert_eq!(app.session().user_messages(), 0);
        assert!(app.session().fatal_error().is_none());
        assert_eq!(
            app.entries().last().map(|entry| entry.head.as_str()),
            Some("not sent")
        );
        let mut read_back = App::new(Repo::default()).attached();
        for event in &journal.events {
            read_back.apply(event);
        }
        assert_eq!(
            said(&read_back),
            said(&app),
            "it reads back as it read live"
        );
    }

    /// F6 names a prompt to the backend by where it is among those the
    /// backend took: one it held and dropped is not among them, so the
    /// prompt after it is named as the backend counts it.
    #[test]
    fn a_held_prompt_never_handed_on_is_not_one_a_rewind_counts() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached::default();
        typed(&mut app, "one");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        backend.produces = vec![SessionEvent::TurnEnded];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        backend.hold = true;
        typed(&mut app, "two");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        backend.settles = vec![Err("stopped before the CLI was started again".to_owned())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        backend.hold = false;
        typed(&mut app, "three");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        backend.produces = vec![SessionEvent::TurnEnded];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        app.on_key(KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE));
        let offered: Vec<(&str, Option<&str>)> = app
            .picking()
            .expect("the prompts sent are offered")
            .options
            .iter()
            .map(|choice| (choice.value.as_str(), choice.name.as_deref()))
            .collect();
        assert_eq!(offered, [("1", Some("three")), ("0", Some("one"))]);
        assert_eq!(app.session().turns().len(), 2, "{:#?}", journal.events);
    }

    /// The prompts F6 offers, newest first, each by the number it is named
    /// to the backend by and its label; none where the list did not open.
    fn rewinds_offered(app: &mut App) -> Vec<(String, String)> {
        app.on_key(KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE));
        app.picking()
            .map(|picker| {
                picker
                    .options
                    .iter()
                    .map(|choice| {
                        (
                            choice.value.clone(),
                            choice.name.clone().unwrap_or_default(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A side question asked while a turn runs is put to the backend beside
    /// it — no turn sent, nothing stopped — and its answer, read in a dialog,
    /// reaches the prompt only by `p`, and is sent only by the operator.
    #[test]
    fn a_side_question_asked_mid_turn_is_answered_beside_it_and_sends_nothing() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached::default();
        typed(&mut app, "one");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        typed(&mut app, "/btw where is the fold?");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(backend.sent, ["one"], "a side question is no turn");
        assert_eq!(backend.interrupts, 0, "nor does it stop the turn running");
        assert_eq!(
            backend.asides,
            [("where is the fold?".to_owned(), Vec::new())]
        );
        assert_eq!(app.detail().map(|d| d.title()), Some(crate::aside::TITLE));

        backend.produces = vec![SessionEvent::SideAnswered {
            question: "where is the fold?".to_owned(),
            answer: niobe_core::event::SideAnswer::Said("In session.rs.".to_owned()),
        }];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        typed(&mut app, "/btw and the draw?");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        assert_eq!(
            backend.asides[1].1,
            [("where is the fold?".to_owned(), "In session.rs.".to_owned())],
            "the next side question follows on from the answered one"
        );
        app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        assert!(
            app.composer().is_empty(),
            "p on a question still waited on puts nothing in the prompt"
        );

        backend.produces = vec![SessionEvent::SideAnswered {
            question: "and the draw?".to_owned(),
            answer: niobe_core::event::SideAnswer::Said("In ui.rs.".to_owned()),
        }];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert!(app.detail().is_none(), "p closes the dialog");
        assert_eq!(
            app.composer().lines().join("\n"),
            "Side question: and the draw?\nAnswer: In ui.rs.\n\n"
        );
        assert_eq!(
            backend.sent,
            ["one"],
            "nothing is sent until the operator sends it"
        );
    }

    /// A side question the backend could not take is said on the bar and
    /// waited on no longer.
    #[test]
    fn a_side_question_the_backend_refuses_is_said_not_asked() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached {
            refuse: true,
            ..Attached::default()
        };
        typed(&mut app, "/btw why?");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert!(app.detail().is_none());
        assert_eq!(
            app.hint(),
            Some("the side question was not asked: the subprocess has gone")
        );
    }

    /// Sends `one` and lets its turn end, so that what follows is sent
    /// between turns.
    fn one_sent(app: &mut App, journal: &mut Kept, backend: &mut Attached) {
        typed(app, "one");
        send_produced(app, journal, backend, &mut Forgotten);
        backend.produces = vec![SessionEvent::TurnEnded];
        fold_backend(app, journal, backend, &mut Unwatched);
    }

    /// The backend hands its held turns on in the order they were sent, and
    /// a rewind names a prompt by where it is among those: a prompt kept as
    /// sent at once, since something was folded in after it, is still after
    /// the held prompt sent before it, however the two were folded in.
    #[test]
    fn a_rewind_names_held_prompts_in_the_order_the_backend_handed_them_on() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached::default();
        one_sent(&mut app, &mut journal, &mut backend);
        backend.hold = true;
        typed(&mut app, "two");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        typed(&mut app, "three");
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        backend.settles = vec![Ok(()), Ok(())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        assert_eq!(backend.sent, ["one", "two", "three"]);
        let offered = rewinds_offered(&mut app);
        let named = |at: &str, prompt: &str| (at.to_owned(), prompt.to_owned());
        assert_eq!(
            offered,
            [named("2", "three"), named("1", "two"), named("0", "one")]
        );
        app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        assert_eq!(backend.rewinds, [1], "before two, as the backend counts it");
    }

    /// Prompts kept as sent at once that the backend then never hands on
    /// leave the prompts a rewind counts as the backend counts them, however
    /// many there were.
    #[test]
    fn held_prompts_kept_as_sent_and_never_handed_on_are_none_a_rewind_counts() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached::default();
        one_sent(&mut app, &mut journal, &mut backend);
        backend.hold = true;
        for prompt in ["two", "three"] {
            typed(&mut app, prompt);
            app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
            send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        }
        let never = "the `claude` CLI could not be started again";
        backend.settles = vec![Err(never.to_owned()), Err(never.to_owned())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        assert_eq!(
            rewinds_offered(&mut app),
            [("0".to_owned(), "one".to_owned())]
        );
    }

    /// Without a hold, every prompt is counted as it is sent.
    #[test]
    fn prompts_the_backend_takes_at_once_are_named_in_the_order_they_were_sent() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached::default();
        one_sent(&mut app, &mut journal, &mut backend);
        typed(&mut app, "two");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        typed(&mut app, "three");
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        let named = |at: &str, prompt: &str| (at.to_owned(), prompt.to_owned());
        assert_eq!(
            rewinds_offered(&mut app),
            [named("2", "three"), named("1", "two"), named("0", "one")]
        );
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        assert_eq!(backend.rewinds, [2]);
    }

    /// Of turns held together, the backend can hand on the first and fail
    /// the next — a CLI started again that went at once: the one it took is
    /// kept and counted, the one after it said and kept as never sent.
    #[test]
    fn a_held_prompt_the_new_backend_would_not_take_after_one_it_took_is_said_not_sent() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        typed(&mut app, "two");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        typed(&mut app, "three");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        backend.settles = vec![Ok(()), Err("the CLI's input is closed".to_owned())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        assert_eq!(
            journal.events,
            [
                SessionEvent::UserMessage {
                    text: "two".to_owned()
                },
                SessionEvent::PromptNotSent {
                    text: "three".to_owned(),
                    why: Some("the CLI's input is closed".to_owned()),
                },
            ]
        );
        assert_eq!(app.session().user_messages(), 1);
        assert!(app.session().turn_running(), "two's turn runs");
        let mut read_back = App::new(Repo::default()).attached();
        for event in &journal.events {
            read_back.apply(event);
        }
        assert_eq!(
            said(&read_back),
            said(&app),
            "it reads back as it read live"
        );
    }

    /// Esc on a prompt the backend held stops it by its never being sent:
    /// the stop was for that turn, which never ran, and the next turn's Esc
    /// asks for a stop of its own.
    #[test]
    fn a_stop_asked_of_a_held_prompt_never_sent_does_not_hold_back_the_next_turns_stop() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        typed(&mut app, "two");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        assert_eq!(backend.interrupts, 1);
        backend.settles = vec![Err("it was stopped before it was sent".to_owned())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        backend.hold = false;
        typed(&mut app, "three");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(backend.interrupts, 2, "the second turn's stop was asked");
    }

    /// A session that ends with a turn still held records it as never sent,
    /// rather than end a turn whose prompt the record never kept.
    #[test]
    fn a_prompt_still_held_when_the_session_ends_is_kept_as_one_that_reached_none() {
        let mut app = app_with_a_sent_prompt();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        close_out(
            &mut app,
            &mut Running::default(),
            &mut Unwatched,
            &mut journal,
            &mut backend,
            &mut Forgotten,
        );

        assert!(
            matches!(
                journal.events.first(),
                Some(SessionEvent::PromptNotSent { text, .. }) if text == "x"
            ),
            "{:#?}",
            journal.events
        );
        assert!(
            !journal
                .events
                .iter()
                .any(|event| matches!(event, SessionEvent::UserMessage { .. })),
            "{:#?}",
            journal.events
        );
    }

    /// Folds `events` into a session of its own, as a record read back is.
    fn read_back(events: &[SessionEvent]) -> App {
        let mut app = App::new(Repo::default()).attached();
        for event in events {
            app.apply(event);
        }
        app
    }

    /// Types `command` after `!` and hands it to `shell` to run.
    fn ran_command(app: &mut App, shell: &mut Running, command: &str) -> ToolCallId {
        app.on_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        typed(app, command);
        run_commands(app, shell);
        let (id, _) = shell.started.last().cloned().expect("the command started");
        id
    }

    /// What is folded while a prompt is held — a mode changed — leaves it
    /// out of the session all the same: one the backend then drops opens no
    /// turn, and is kept and read back as one that reached none.
    #[test]
    fn a_prompt_held_while_the_mode_changed_and_never_handed_on_is_kept_as_one_that_reached_none() {
        let mut app = app_with_a_sent_prompt();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        backend.settles = vec![Err("the `claude` CLI could not be started again".to_owned())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        assert!(
            journal.events.iter().any(|event| matches!(
                event,
                SessionEvent::PromptNotSent { text, .. } if text == "x"
            )),
            "{:#?}",
            journal.events
        );
        assert!(
            !journal
                .events
                .iter()
                .any(|event| matches!(event, SessionEvent::UserMessage { .. })),
            "{:#?}",
            journal.events
        );
        assert!(!app.session().turn_running(), "a turn nothing ran is open");
        assert_eq!(app.session().user_messages(), 0);
        assert_eq!(said(&read_back(&journal.events)), said(&app));
    }

    /// A held prompt the backend hands on is folded in and kept when it is
    /// handed on, after what happened while it was held — a `!` command run
    /// and ended — so the record reads back in the order the screen showed.
    #[test]
    fn a_held_prompt_handed_on_after_a_command_ran_is_kept_after_it_as_it_was_shown() {
        let mut app = App::new(Repo::default()).runs_commands().attached();
        let mut shell = Running::default();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        typed(&mut app, "two");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        let id = ran_command(&mut app, &mut shell, "make check");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        shell.ends.push(crate::shell::Ran {
            id,
            output: "ok\n".to_owned(),
            bytes: 3,
            whole: true,
            exit_code: Some(0),
            error: None,
        });
        fold_commands(&mut app, &mut shell, &mut Unwatched);
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        hand_commands(&mut app, &mut journal, &mut backend);
        assert_eq!(
            backend.sent,
            ["two"],
            "what the command did waits for the turn the held prompt opens"
        );

        backend.settles = vec![Ok(())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        let order: Vec<&str> = journal
            .events
            .iter()
            .map(|event| match event {
                SessionEvent::ToolCallStart { .. } => "start",
                SessionEvent::ToolCallEnd { .. } => "end",
                SessionEvent::UserMessage { .. } => "prompt",
                _ => "other",
            })
            .collect();
        assert_eq!(order, ["start", "end", "prompt"], "{:#?}", journal.events);
        assert!(app.session().turn_running(), "the turn it opened runs");
        assert_eq!(said(&read_back(&journal.events)), said(&app));
    }

    /// A session that ends with a prompt held and a `!` command running
    /// keeps the prompt as never sent, whatever ending the command folds.
    #[test]
    fn a_prompt_held_when_the_session_ends_with_a_command_running_is_kept_as_never_sent() {
        let mut app = App::new(Repo::default()).runs_commands().attached();
        let mut shell = Running::default();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        typed(&mut app, "two");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        ran_command(&mut app, &mut shell, "sleep 9");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        close_out(
            &mut app,
            &mut shell,
            &mut Unwatched,
            &mut journal,
            &mut backend,
            &mut Forgotten,
        );

        assert!(
            journal.events.iter().any(|event| matches!(
                event,
                SessionEvent::PromptNotSent { text, .. } if text == "two"
            )),
            "{:#?}",
            journal.events
        );
        assert!(
            !journal
                .events
                .iter()
                .any(|event| matches!(event, SessionEvent::UserMessage { .. })),
            "{:#?}",
            journal.events
        );
        assert_eq!(said(&read_back(&journal.events)), said(&app));
    }

    /// Esc reaches the backend while it holds a prompt, though no turn runs
    /// in the session for it to stop: it is how a held prompt is dropped.
    #[test]
    fn esc_with_only_held_prompts_asks_the_backend_to_drop_them() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        typed(&mut app, "two");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        assert!(!app.session().turn_running(), "a held prompt opens no turn");

        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        assert_eq!(backend.interrupts, 1);
        backend.settles = vec![Err("it was stopped before it was sent".to_owned())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        assert!(
            matches!(
                journal.events.as_slice(),
                [SessionEvent::PromptNotSent { text, .. }] if text == "two"
            ),
            "{:#?}",
            journal.events
        );
        assert!(!app.session().turn_running());
    }

    /// The backend offering `/clear`, which the shell then sends.
    fn app_offering_clear() -> App {
        let mut app = App::new(Repo::default()).attached();
        app.apply(&SessionEvent::Commands {
            commands: vec![niobe_core::event::SlashCommand {
                name: "clear".into(),
                description: String::new(),
                argument_hint: None,
                mid_prompt: false,
            }],
        });
        app
    }

    /// What the record kept of each prompt, in order: its words and whether
    /// it was kept as never sent.
    fn prompts_kept(journal: &Kept) -> Vec<(&str, bool)> {
        journal
            .events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::UserMessage { text } => Some((text.as_str(), false)),
                SessionEvent::PromptNotSent { text, .. } => Some((text.as_str(), true)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn esc_drops_held_clear_but_sends_the_prompt_that_waited_for_it() {
        let mut app = app_offering_clear();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        typed(&mut app, "/clear");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        typed(&mut app, "fresh start question");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        backend.settles = vec![Err("stopped".into())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        app.settle_clear();
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(backend.sent, ["/clear"]);
        assert_eq!(
            prompts_kept(&journal),
            [("/clear", true), ("fresh start question", true)]
        );
        assert_eq!(app.held_label(), None);
        assert_eq!(app.session().user_messages(), 0);
    }

    #[test]
    fn a_clear_the_backend_refused_sends_nothing_that_waited_for_it() {
        let mut app = app_offering_clear();
        let mut journal = Kept::default();
        let mut backend = Attached {
            refuse_turns: true,
            ..Attached::default()
        };
        typed(&mut app, "/clear");
        typed(&mut app, "fresh start question");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        backend.refuse_turns = false;
        app.settle_clear();
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert!(backend.sent.is_empty(), "sent: {:?}", backend.sent);
        assert_eq!(
            prompts_kept(&journal),
            [("/clear", true), ("fresh start question", true)]
        );
        assert_eq!(app.held_label(), None);
    }

    /// A prompt the backend holds is not in the transcript, which shows what
    /// the backend has: the rule above the composer says it is held until
    /// the backend says what became of it, and the bubble is drawn then.
    #[test]
    fn a_held_prompt_is_said_on_the_rule_until_it_is_settled_and_drawn_then() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        typed(&mut app, "two");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        typed(&mut app, "three");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(
            app.held_label().as_deref(),
            Some("2 prompts held while the CLI starts again")
        );
        assert_eq!(said(&app), [], "nothing is drawn of what is only held");
        backend.settles = vec![Ok(()), Ok(())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        assert_eq!(app.held_label(), None);
        let bubbles: Vec<&str> = app
            .entries()
            .iter()
            .filter(|entry| entry.kind == crate::app::EntryKind::User)
            .map(|entry| entry.body.as_str())
            .collect();
        assert_eq!(bubbles, ["two", "three"]);
        assert_eq!(app.session().user_messages(), 2);
    }

    /// An image attached to a held prompt goes to the backend with it, and
    /// the next one attached is numbered after it, as it would be had the
    /// backend taken the prompt at once.
    #[test]
    fn a_held_prompt_keeps_its_image_and_the_next_image_is_numbered_after_it() {
        let mut app = App::new(Repo::default()).attached();
        let mut clipboard = Clipboard {
            image: Some(screenshot()),
            ..Clipboard::default()
        };
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        let paste = |app: &mut App, clipboard: &mut Clipboard| {
            app.on_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL));
            fetch_images(app, clipboard);
            fold_images(app, clipboard);
        };

        paste(&mut app, &mut clipboard);
        typed(&mut app, "look");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        paste(&mut app, &mut clipboard);

        assert_eq!(backend.sent, ["[Image #1] look"]);
        assert_eq!(backend.images, [vec![screenshot()]]);
        assert_eq!(app.composed(), "[Image #2] ");
    }

    /// A prompt something else was folded in after before the backend said
    /// it held it cannot be taken back out, and is kept as sent where it was
    /// folded, as a refused prompt then is; dropped, it is said never sent
    /// and leaves the prompts a rewind counts as the backend counts them.
    #[test]
    fn a_held_prompt_folded_under_something_else_is_kept_where_it_was_folded() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: true,
            ..Attached::default()
        };
        typed(&mut app, "two");
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert!(
            matches!(
                journal.events.as_slice(),
                [
                    SessionEvent::UserMessage { text },
                    SessionEvent::ModeSelected { .. },
                ] if text == "two"
            ),
            "{:#?}",
            journal.events
        );
        backend.settles = vec![Err("the `claude` CLI could not be started again".to_owned())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        assert_eq!(
            app.entries().last().map(|entry| entry.head.as_str()),
            Some("not sent")
        );
        app.on_key(KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE));
        assert!(app.picking().is_none(), "no prompt is offered to rewind to");
    }

    /// Sends "two" with a mode change folded after it, so that it is kept as
    /// sent, through a backend that then says it never reached it — held
    /// and settled as not handed on where `held`, refused outright where not
    /// — and then "three", whose turn the backend runs to its end.
    fn kept_prompt_never_handed_on(held: bool) -> (App, Kept) {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached {
            hold: held,
            refuse_turns: !held,
            ..Attached::default()
        };
        typed(&mut app, "two");
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        backend.settles = match held {
            true => vec![Err("the `claude` CLI could not be started again".to_owned())],
            false => Vec::new(),
        };
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        assert!(
            !app.session().turn_running(),
            "a turn nobody started is drawn running"
        );
        assert_eq!(
            app.caption(),
            None,
            "a prompt nothing read names the session"
        );

        backend.hold = false;
        backend.refuse_turns = false;
        typed(&mut app, "three");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        assert!(
            !app.entries().iter().any(|entry| entry.queued),
            "three is drawn queued behind a turn nobody started"
        );
        backend.produces = vec![SessionEvent::TurnEnded];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        (app, journal)
    }

    /// The prompts each turn the session ended was opened by.
    fn turn_prompts(session: &niobe_core::SessionState) -> Vec<Option<String>> {
        session
            .turns()
            .iter()
            .map(|turn| turn.prompt.clone())
            .collect()
    }

    /// A prompt kept as sent that the backend held and then could not hand
    /// on opens no turn, so the next prompt's turn is its own, live and in
    /// the record read back.
    /// A prompt sent while a turn from here runs, which reaches no backend,
    /// leaves that turn the operator's to watch and to stop.
    #[test]
    fn a_prompt_that_reaches_no_backend_behind_a_running_turn_leaves_it_stoppable() {
        for kept in [true, false] {
            let mut app = App::new(Repo::default()).attached();
            let mut journal = Kept::default();
            let mut backend = Attached::default();
            typed(&mut app, "first");
            send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
            backend.produces = vec![SessionEvent::AssistantDelta {
                text: "thinking".into(),
            }];
            fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
            assert!(app.activity().is_some(), "kept: {kept}");
            match kept {
                true => backend.hold = true,
                false => backend.refuse_turns = true,
            }
            typed(&mut app, "second");
            if kept {
                app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
            }
            send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
            if kept {
                backend.settles = vec![Err("dropped".to_owned())];
                fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
            }
            assert!(app.session().turn_running(), "kept: {kept}");
            assert!(
                app.activity().is_some(),
                "kept: {kept}: the working line is drawn"
            );

            app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

            assert_eq!(backend.interrupts, 1, "kept: {kept}: Esc stops the turn");
        }
    }

    #[test]
    fn a_kept_prompt_never_handed_on_opens_no_turn_and_takes_none_of_the_next() {
        let (app, journal) = kept_prompt_never_handed_on(true);

        assert_eq!(turn_prompts(app.session()), [Some("three".to_owned())]);
        let read = niobe_core::SessionState::replay(&journal.events);
        assert_eq!(turn_prompts(&read), turn_prompts(app.session()));
        assert_eq!(&read, app.session(), "it reads back as it was live");
        assert_eq!(said(&read_back(&journal.events)), said(&app));
    }

    /// The same for a prompt kept as sent that the backend refused outright.
    #[test]
    fn a_kept_prompt_the_backend_refused_opens_no_turn_and_takes_none_of_the_next() {
        let (app, journal) = kept_prompt_never_handed_on(false);

        assert_eq!(turn_prompts(app.session()), [Some("three".to_owned())]);
        let read = niobe_core::SessionState::replay(&journal.events);
        assert_eq!(turn_prompts(&read), turn_prompts(app.session()));
        assert_eq!(&read, app.session(), "it reads back as it was live");
        assert_eq!(said(&read_back(&journal.events)), said(&app));
    }

    #[test]
    fn a_session_with_nothing_attached_does_not_try_to_send() {
        let mut app = App::new(Repo::default());
        app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let mut journal = Kept::default();

        send_produced(&mut app, &mut journal, &mut Detached, &mut Forgotten);

        // The prompt is still recorded — it is what the operator did — as one
        // that reached no backend, and the transcript says plainly that
        // nothing received it.
        assert_eq!(
            journal.events,
            [SessionEvent::PromptNotSent {
                text: "x".to_owned(),
                why: None,
            }]
        );
        let notice = app
            .entries()
            .iter()
            .find(|entry| entry.head == "no backend")
            .expect("the shell said nothing is listening");
        assert_eq!(notice.meta, "not sent");
        assert!(
            !app.entries().iter().any(|entry| entry.head == "not sent"),
            "a session with nothing attached reported a send that was never tried"
        );
    }

    #[test]
    fn a_prompt_with_no_backend_reads_as_not_sent_when_the_session_is_resumed() {
        let mut app = App::new(Repo::default());
        for c in "hello".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let mut journal = Kept::default();
        send_produced(&mut app, &mut journal, &mut Detached, &mut Forgotten);

        let mut resumed = App::new(Repo::default());
        for event in &journal.events {
            resumed.apply(event);
        }

        assert!(
            resumed
                .entries()
                .iter()
                .any(|entry| entry.body.contains("the prompt above was not sent")),
            "{:#?}",
            journal.events
        );
    }

    #[test]
    fn a_prompt_with_no_backend_is_neither_a_turn_nor_the_caption_when_the_session_is_resumed() {
        let mut app = App::new(Repo::default());
        for c in "hello".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let mut journal = Kept::default();
        send_produced(&mut app, &mut journal, &mut Detached, &mut Forgotten);

        let mut resumed = App::new(Repo::default());
        for event in &journal.events {
            resumed.apply(event);
        }
        resumed.leave();

        assert_eq!(resumed.caption(), None, "{:#?}", journal.events);
        assert!(
            resumed.session().turns().is_empty(),
            "{:#?}",
            journal.events
        );
        assert!(
            resumed
                .entries()
                .iter()
                .any(|entry| entry.kind == crate::app::EntryKind::User && entry.body == "hello"),
            "the prompt is still shown, as what the operator typed"
        );
    }

    #[test]
    fn what_the_backend_produces_is_folded_in_and_kept() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached {
            produces: vec![
                SessionEvent::AssistantDelta {
                    text: "read".to_owned(),
                },
                SessionEvent::AssistantMessage {
                    text: "reading".to_owned(),
                    agent: None,
                },
            ],
            ..Attached::default()
        };

        let producing = fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        assert!(producing, "the loop did not notice a reply arriving");
        assert_eq!(
            journal.events.len(),
            2,
            "a resumed session would show half a reply"
        );
        assert_eq!(app.session().assistant_messages(), 1);
        assert_eq!(app.session().last_assistant(), Some("reading"));
        assert!(
            app.take_produced().is_empty(),
            "the backend's own events were queued to be sent back to it"
        );
    }

    #[test]
    fn a_decision_reaches_the_backend_the_call_is_waiting_in() {
        let mut app = app_with_a_prompt(Some("cargo test"));
        let mut journal = Kept::default();
        let mut backend = Attached::default();

        app.answer(Answer::Once);
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(
            backend.answered,
            [(ToolCallId::new("t1"), PermissionDecision::Allow)]
        );
        assert_eq!(
            journal.events,
            [SessionEvent::PermissionResponse {
                id: "t1".into(),
                decision: PermissionDecision::Allow,
                message: None,
                answers: Vec::new(),
            }],
            "a resumed session would not know the call was allowed"
        );
        assert!(app.asking().is_none(), "the prompt stayed on screen");
    }

    #[test]
    fn words_written_at_a_question_reach_the_agent_as_the_operators_and_are_kept_as_written() {
        let mut app = app_with_a_prompt(Some("cargo test"));
        let mut journal = Kept::default();
        let mut backend = Attached::default();

        app.answer_saying("open a PR instead");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(
            backend.said,
            [Some(
                "I denied this call in Niobe and answered instead: open a PR instead".to_owned()
            )]
        );
        assert_eq!(
            journal.events,
            [SessionEvent::PermissionResponse {
                id: "t1".into(),
                decision: PermissionDecision::Deny,
                message: Some("open a PR instead".to_owned()),
                answers: Vec::new(),
            }],
            "the record holds what the operator wrote, and nothing put in front of it"
        );
    }

    /// "Chat about this" refuses a question in Niobe's words, which are not
    /// the operator's and are not said to be.
    #[test]
    fn questions_talked_over_reach_the_agent_in_niobes_words_and_not_as_the_operators() {
        let mut app = App::new(Repo::default()).attached();
        app.apply(&SessionEvent::PermissionRequest {
            id: "q1".into(),
            tool: "AskUserQuestion".to_owned(),
            input: r#"{"questions":[]}"#.to_owned(),
            target: None,
            proposal: Some(niobe_core::Proposal::new(
                niobe_core::Action::Questions {
                    questions: vec![niobe_core::Question {
                        header: None,
                        text: "Cut a release?".to_owned(),
                        options: vec![niobe_core::Choice {
                            label: "Push only".to_owned(),
                            description: None,
                            preview: None,
                        }],
                        multiple: false,
                    }],
                },
                ["questions"],
            )),
            reason: None,
            agent: None,
            no_standing_answer: false,
        });
        let mut journal = Kept::default();
        let mut backend = Attached::default();

        app.answer(Answer::No);
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        let [Some(said)] = backend.said.as_slice() else {
            panic!("one refusal with words: {:?}", backend.said);
        };
        assert!(said.starts_with("The operator wants to talk"), "{said:?}");
        assert!(!said.contains("answered instead"), "{said:?}");
        assert!(
            matches!(
                journal.events.as_slice(),
                [SessionEvent::PermissionResponse { message: Some(kept), .. }] if kept == said
            ),
            "the record keeps the same words: {:?}",
            journal.events
        );
    }

    #[test]
    fn a_decision_the_backend_would_not_take_says_the_call_is_still_waiting() {
        let mut app = app_with_a_prompt(Some("cargo test"));
        let mut backend = Attached {
            refuse: true,
            ..Attached::default()
        };

        app.answer(Answer::No);
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);

        let entry = app
            .entries()
            .iter()
            .find(|entry| entry.head == "not answered")
            .expect("the failure is on screen");
        assert!(entry.body.ends_with("the subprocess has gone"), "{entry:?}");
    }

    #[test]
    fn an_always_answer_is_kept_so_the_prompt_does_not_come_back() {
        let mut app = app_with_a_prompt(Some("cargo test"));
        let mut remembered = Remembered::default();

        app.answer(Answer::AlwaysTarget);
        send_produced(
            &mut app,
            &mut Kept::default(),
            &mut Attached::default(),
            &mut remembered,
        );

        assert_eq!(remembered.rules, [Rule::targeted("Bash", "cargo test")]);
        assert!(app.allowed().allows("Bash", Some("cargo test")));
    }

    #[test]
    fn a_rule_kept_in_a_config_nobody_trusted_says_it_waits_on_niobe_trust() {
        let mut app = app_with_a_prompt(None);
        let mut remembered = Remembered {
            until_trusted: true,
            ..Remembered::default()
        };

        app.answer(Answer::AlwaysTool);
        send_produced(
            &mut app,
            &mut Kept::default(),
            &mut Attached::default(),
            &mut remembered,
        );

        say_what_was_not_kept(&mut app, &mut remembered, &mut Unkept);

        let entry = app
            .entries()
            .iter()
            .find(|entry| entry.head == "not kept" && entry.meta == "Bash")
            .expect("the notice names the rule that waits");
        assert!(
            entry
                .body
                .contains("`niobe trust` shows what the file sets"),
            "{entry:?}"
        );
        assert!(app.allowed().allows("Bash", Some("anything")));
    }

    /// The rule is in the file: a trust record that could not catch up with
    /// it is what the next session trips on, and that is what is said.
    #[test]
    fn a_rule_kept_where_the_trust_record_could_not_be_updated_says_the_config_is_asked_about_again()
     {
        let mut app = app_with_a_prompt(None);
        let mut rules = Unanswered::default();

        app.answer(Answer::AlwaysTool);
        send_produced(
            &mut app,
            &mut Kept::default(),
            &mut Attached::default(),
            &mut rules,
        );
        for rule in rules.handed.drain(..) {
            rules.answered.push((
                rule,
                Ok(Reach::TrustNotRecorded(
                    "another process held the lock on the trust record".to_owned(),
                )),
            ));
        }
        say_what_was_not_kept(&mut app, &mut rules, &mut Unkept);

        let entry = app
            .entries()
            .iter()
            .find(|entry| entry.head == "trust not recorded" && entry.meta == "Bash")
            .expect("the notice names the rule whose trust was not recorded");
        assert!(
            entry.body.contains("was kept in the repository's config")
                && entry
                    .body
                    .contains("asks about the repository's config again")
                && entry.body.contains("another process held the lock"),
            "{entry:?}"
        );
        assert!(!entry.body.contains("comes back"), "{entry:?}");
        assert!(app.allowed().allows("Bash", Some("anything")));
    }

    /// Rules handed over and answered for only when the test says, as a
    /// writer held up by a lock answers.
    #[derive(Debug, Default)]
    struct Unanswered {
        handed: Vec<Rule>,
        answered: Vec<(Rule, crate::rules::Kept)>,
    }

    impl Unanswered {
        /// Every rule handed over so far is answered for as not kept, `why`.
        fn refuse_all(&mut self, why: &str) {
            for rule in self.handed.drain(..) {
                self.answered.push((rule, Err(why.into())));
            }
        }
    }

    impl Rules for Unanswered {
        fn remember(&mut self, rule: &Rule) {
            self.handed.push(rule.clone());
        }

        fn kept(&mut self) -> Vec<(Rule, crate::rules::Kept)> {
            std::mem::take(&mut self.answered)
        }
    }

    #[test]
    fn a_rule_the_writer_answers_for_on_a_later_pass_stands_meanwhile_and_is_said_then() {
        let mut app = app_with_a_prompt(None);
        let mut rules = Unanswered::default();

        app.answer(Answer::AlwaysTool);
        send_produced(
            &mut app,
            &mut Kept::default(),
            &mut Attached::default(),
            &mut rules,
        );
        say_what_was_not_kept(&mut app, &mut rules, &mut Unkept);
        assert_eq!(rules.handed, [Rule::tool("Bash")]);
        assert!(app.allowed().allows("Bash", Some("anything")));
        assert!(!app.entries().iter().any(|entry| entry.head == "not saved"));

        rules.refuse_all("another process held the lock on its directory");
        send_produced(
            &mut app,
            &mut Kept::default(),
            &mut Attached::default(),
            &mut rules,
        );

        say_what_was_not_kept(&mut app, &mut rules, &mut Unkept);

        let entry = app
            .entries()
            .iter()
            .find(|entry| entry.head == "not saved" && entry.meta == "Bash")
            .expect("the failure names the rule that was not kept");
        assert!(entry.body.contains("another process"), "{entry:?}");
        assert!(app.allowed().allows("Bash", Some("anything")));
    }

    /// What a session's close hands over is kept, and how it went is left
    /// with whoever keeps it: no frame is drawn after the close, so an entry
    /// made of it would be one nobody reads, and the binary that asks once
    /// the shell has gone could not say it either.
    #[test]
    fn what_was_not_kept_is_left_unsaid_by_the_close_for_whoever_ends_the_session() {
        use crate::preferences::Preference;

        let mut app = app_with_a_prompt(None);
        let mut rules = Unanswered::default();
        app.answer(Answer::AlwaysTool);
        send_produced(
            &mut app,
            &mut Kept::default(),
            &mut Attached::default(),
            &mut rules,
        );
        rules.refuse_all("another process held the lock on its directory");
        let mut chosen = Chosen {
            refuse: true,
            ..Chosen::default()
        };
        chosen.keep(&Preference::Theme("neo".to_owned()));

        close_out(
            &mut app,
            &mut Running::default(),
            &mut Unwatched,
            &mut Kept::default(),
            &mut Attached::default(),
            &mut rules,
        );
        keep_preferences(&mut app, &mut chosen);

        assert!(
            !app.entries().iter().any(|entry| entry.head == "not saved"),
            "a failure was said in a transcript no frame draws again"
        );
        assert_eq!(rules.kept().len(), 1, "the rule's failure was taken");
        assert_eq!(chosen.failed().len(), 1, "the choice's failure was taken");
    }

    #[test]
    fn a_rule_that_could_not_be_kept_says_it_will_not_outlive_the_session() {
        let mut app = app_with_a_prompt(None);
        let mut remembered = Remembered {
            refuse: true,
            ..Remembered::default()
        };

        app.answer(Answer::AlwaysTool);
        send_produced(
            &mut app,
            &mut Kept::default(),
            &mut Attached::default(),
            &mut remembered,
        );

        say_what_was_not_kept(&mut app, &mut remembered, &mut Unkept);

        let entry = app
            .entries()
            .iter()
            .find(|entry| entry.head == "not saved" && entry.meta == "Bash")
            .expect("the failure names the rule that was not kept");
        assert!(entry.body.contains("comes back next time"), "{entry:?}");
        // The answer still stands for this session; only the keeping failed.
        assert!(app.allowed().allows("Bash", Some("anything")));
    }

    #[test]
    fn a_prompt_a_rule_already_answers_is_never_put_in_front_of_the_operator() {
        let mut app = App::new(Repo::default())
            .attached()
            .with_rules([Rule::targeted("Bash", "cargo test")].into_iter().collect());
        let mut backend = Attached {
            produces: vec![SessionEvent::PermissionRequest {
                id: "t1".into(),
                tool: "Bash".to_owned(),
                input: r#"{"command":"cargo test"}"#.to_owned(),
                target: Some("cargo test".to_owned()),
                proposal: None,
                reason: None,
                agent: None,
                no_standing_answer: false,
            }],
            ..Attached::default()
        };

        fold_backend(&mut app, &mut Kept::default(), &mut backend, &mut Unwatched);
        app.settle_rules();
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);

        assert!(
            app.asking().is_none(),
            "the transcript asked what was decided"
        );
        assert_eq!(
            backend.answered,
            [(ToolCallId::new("t1"), PermissionDecision::AllowByRule)]
        );
    }

    #[test]
    fn folding_a_recorded_session_answers_nothing_by_itself() {
        // `apply` is how a resumed session is read back. A rule that answered
        // prompts there would write decisions into a session that already
        // made its own.
        let mut app = App::new(Repo::default())
            .attached()
            .with_rules([Rule::tool("Bash")].into_iter().collect());

        app.apply(&SessionEvent::PermissionRequest {
            id: "t1".into(),
            tool: "Bash".to_owned(),
            input: r#"{"command":"cargo test"}"#.to_owned(),
            target: Some("cargo test".to_owned()),
            proposal: None,
            reason: None,
            agent: None,
            no_standing_answer: false,
        });

        assert!(app.take_produced().is_empty());
        assert!(app.asking().is_some());
    }

    #[test]
    fn a_mode_and_a_model_the_operator_chose_reach_the_backend_and_the_journal() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached::default();

        app.apply(&SessionEvent::ModeSelected { mode: Mode::Ask });
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(backend.modes, [Mode::Auto]);
        assert_eq!(
            journal.events,
            [SessionEvent::ModeSelected { mode: Mode::Auto }],
            "a resumed session would start the backend in the mode it was moved off"
        );
    }

    #[test]
    fn esc_during_a_running_turn_reaches_the_backend_as_one_stop() {
        let mut app = app_with_a_sent_prompt();
        let mut backend = Attached::default();
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);

        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);

        assert_eq!(backend.interrupts, 1);
        assert!(!app.should_quit());
    }

    /// Two prompts sent, the first turn ended saying another follows: the
    /// backend is already running the second, which no word of it has
    /// reached the shell from yet.
    fn app_owed_the_queued_turn() -> (App, Kept, Attached) {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached::default();
        typed(&mut app, "one");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        typed(&mut app, "two");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        backend.produces = vec![SessionEvent::TurnFollows, SessionEvent::TurnEnded];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        (app, journal, backend)
    }

    #[test]
    fn esc_between_a_turn_and_the_queued_turn_it_follows_with() {
        let (mut app, mut journal, mut backend) = app_owed_the_queued_turn();

        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(backend.interrupts, 1);
        assert!(app.pulse().working, "the queued turn is not shown working");
    }

    #[test]
    fn ctrl_c_and_stop_between_a_turn_and_the_queued_turn_stop_it_once() {
        let (mut app, mut journal, mut backend) = app_owed_the_queued_turn();

        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        app.perform(crate::menu::Action::Stop);
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(backend.interrupts, 1);
        assert!(!app.should_quit(), "Ctrl+C asked for a quit, not a stop");
    }

    #[test]
    fn a_stop_of_a_queued_turn_that_never_opened_does_not_hold_back_the_next_one() {
        let (mut app, mut journal, mut backend) = app_owed_the_queued_turn();
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        // The stop reached the queued turn before a word of it did.
        backend.produces = vec![SessionEvent::TurnEnded];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        assert!(!app.pulse().working, "the stopped turn still reads working");

        typed(&mut app, "three");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(backend.interrupts, 2, "the next turn's stop was not asked");
    }

    #[test]
    fn the_operator_is_called_back_once_the_queued_turn_ends_and_not_before() {
        let (mut app, mut journal, mut backend) = app_owed_the_queued_turn();
        app.alerts_seen();
        assert_eq!(app.take_alert(), None, "rung while the queued turn runs");

        backend.produces = vec![
            SessionEvent::AssistantMessage {
                text: "done".to_owned(),
                agent: None,
            },
            SessionEvent::TurnEnded,
        ];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);

        assert_eq!(app.take_alert(), Some(crate::alert::Alert::TurnEnded));
    }

    /// The backend's first word of the turn it owes, which opens it in the
    /// fold: the prompt it held taken in, then the reply.
    fn the_queued_turn_begins() -> Vec<SessionEvent> {
        vec![
            SessionEvent::PromptTaken,
            SessionEvent::AssistantMessage {
                text: "x".to_owned(),
                agent: None,
            },
        ]
    }

    #[test]
    fn a_prompt_refused_while_the_queued_turn_is_due_leaves_that_turn_stoppable() {
        let (mut app, mut journal, mut backend) = app_owed_the_queued_turn();
        assert!(app.pulse().working);
        backend.refuse_turns = true;
        typed(&mut app, "three");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        backend.refuse_turns = false;
        assert!(app.pulse().working, "the queued turn is drawn idle");

        backend.produces = the_queued_turn_begins();
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        assert!(app.pulse().working, "the queued turn is drawn idle");
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(backend.interrupts, 1, "Esc did not stop the queued turn");
    }

    /// The same for a prompt kept as sent, a mode change folded after it,
    /// that the backend held while it started again and then never read.
    #[test]
    fn a_held_prompt_never_read_while_the_queued_turn_is_due_leaves_that_turn_stoppable() {
        let (mut app, mut journal, mut backend) = app_owed_the_queued_turn();
        backend.hold = true;
        typed(&mut app, "three");
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        backend.hold = false;
        backend.settles = vec![Err("the `claude` CLI could not be started again".to_owned())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        assert_eq!(
            app.entries().last().map(|entry| entry.head.as_str()),
            Some("not sent")
        );
        assert!(app.pulse().working, "the queued turn is drawn idle");

        backend.produces = the_queued_turn_begins();
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(backend.interrupts, 1, "Esc did not stop the queued turn");
    }

    /// A prompt sent once the backend has taken in the one it held, before
    /// a word of the turn that runs it, waits behind that turn, and is drawn
    /// so until the backend takes it in too.
    #[test]
    fn a_prompt_sent_while_the_queued_turn_is_due_is_drawn_queued_behind_it() {
        let (mut app, mut journal, mut backend) = app_owed_the_queued_turn();
        backend.produces = vec![SessionEvent::PromptTaken];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        let three = |app: &App| {
            app.entries()
                .iter()
                .rev()
                .find(|entry| entry.kind == crate::app::EntryKind::User && entry.body == "three")
                .map(|entry| entry.queued)
        };

        typed(&mut app, "three");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        assert_eq!(three(&app), Some(true), "three is not drawn queued");

        backend.produces = vec![
            SessionEvent::AssistantMessage {
                text: "x".to_owned(),
                agent: None,
            },
            SessionEvent::PromptTaken,
        ];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        assert_eq!(
            three(&app),
            Some(false),
            "three is drawn queued once taken in"
        );
    }

    #[test]
    fn a_server_the_operator_asked_to_reconnect_reaches_the_backend_once() {
        let mut app = App::new(Repo::default()).attached();
        app.apply(&SessionEvent::McpServers {
            servers: vec![niobe_core::event::McpServer {
                name: "docs".to_owned(),
                status: niobe_core::event::McpStatus::Failed,
                source: None,
                tools: Vec::new(),
                scope: None,
                error: None,
                endpoint: None,
                reports_as: None,
            }],
        });
        let mut backend = Attached::default();

        app.on_key(KeyEvent::new(KeyCode::F(7), KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);
        assert_eq!(backend.reconnects, ["docs"]);
        assert!(backend.sent.is_empty(), "a reconnect sent a turn");

        backend.refuse = true;
        app.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);
        assert!(
            app.hint()
                .is_some_and(|hint| hint.contains("the subprocess has gone")),
            "{:?}",
            app.hint()
        );
    }

    #[test]
    fn a_stop_the_backend_would_not_take_says_the_turn_runs_on() {
        let mut app = app_with_a_sent_prompt();
        let mut backend = Attached::default();
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);
        backend.refuse = true;

        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);

        let entry = app
            .entries()
            .iter()
            .find(|entry| entry.head == "not stopped")
            .expect("the failure is on screen");
        assert!(entry.body.ends_with("the subprocess has gone"), "{entry:?}");
    }

    #[test]
    fn a_change_the_backend_would_not_take_says_the_session_is_running_as_it_was() {
        let mut app = App::new(Repo::default()).attached();
        let mut backend = Attached {
            refuse: true,
            ..Attached::default()
        };

        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);

        let entry = app
            .entries()
            .iter()
            .find(|entry| entry.head == "not changed")
            .expect("the failure is on screen");
        assert_eq!(entry.meta, "mode");
        assert!(entry.body.ends_with("the subprocess has gone"), "{entry:?}");
    }

    #[test]
    fn a_mode_the_backend_would_not_take_leaves_the_session_in_the_mode_it_was_in() {
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached {
            refuse: true,
            ..Attached::default()
        };
        app.apply(&SessionEvent::ModeSelected { mode: Mode::Plan });

        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(app.session().mode(), Some(Mode::Plan));
        assert_eq!(
            journal.events.last(),
            Some(&SessionEvent::ModeSelected { mode: Mode::Plan }),
            "a resumed session would read the refused mode as the one it ran in"
        );
        let mut chosen = Chosen::default();
        keep_preferences(&mut app, &mut chosen);
        assert_eq!(
            chosen.kept,
            [],
            "neither refused mode is the next session's"
        );
    }

    /// `ask` and `auto` are how the operator wants the project's calls gated
    /// from now on; `plan` is a step on the way to a change, and a session
    /// that opened in it would edit nothing until moved off it.
    #[test]
    fn ask_or_auto_taken_by_the_backend_is_kept_for_the_next_session_and_plan_is_not() {
        use crate::preferences::Preference;
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached::default();
        let mut chosen = Chosen::default();
        app.apply(&SessionEvent::ModeSelected { mode: Mode::Ask });

        for _ in 0..3 {
            app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
            send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
            keep_preferences(&mut app, &mut chosen);
        }

        assert_eq!(backend.modes, [Mode::Auto, Mode::Plan, Mode::Ask]);
        assert_eq!(
            chosen.kept,
            [Preference::Mode(Mode::Auto), Preference::Mode(Mode::Ask)]
        );
    }

    /// A session nothing has reported a mode for goes back, on a refusal, to
    /// the mode the backend was started in, which is where it still is.
    #[test]
    fn a_mode_refused_before_any_was_reported_goes_back_to_the_one_the_backend_started_in() {
        let mut app = App::new(Repo::default()).attached().started_in(Mode::Auto);
        let mut journal = Kept::default();
        let mut backend = Attached {
            refuse: true,
            ..Attached::default()
        };

        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(app.session().mode(), Some(Mode::Auto));
        assert_eq!(
            journal.events.last(),
            Some(&SessionEvent::ModeSelected { mode: Mode::Auto })
        );
    }

    #[test]
    fn a_model_the_backend_would_not_take_leaves_the_session_on_the_model_it_reported() {
        let mut app =
            App::new(Repo::default())
                .attached()
                .with_profile(crate::app::SelectedProfile {
                    name: "max".to_owned(),
                    backend: niobe_core::event::Backend::Claude,
                    models: vec!["opus".to_owned(), "haiku".to_owned()],
                    billing: None,
                });
        let mut journal = Kept::default();
        let mut backend = Attached {
            refuse: true,
            ..Attached::default()
        };
        app.apply(&SessionEvent::SessionMeta(niobe_core::event::SessionMeta {
            backend: niobe_core::event::Backend::Claude,
            profile: "max".to_owned(),
            model: Some("claude-opus-5".to_owned()),
            backend_session: None,
        }));

        app.perform(crate::menu::Action::SwitchModel);
        app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);

        assert_eq!(app.session().model(), Some("claude-opus-5"));
        assert_eq!(
            journal.events.last(),
            Some(&SessionEvent::ModelRefused { back_to: None })
        );
        assert!(
            app.entries()
                .iter()
                .any(|entry| entry.head == "not changed" && entry.meta == "model")
        );
        let mut chosen = Chosen::default();
        keep_preferences(&mut app, &mut chosen);
        assert_ne!(
            chosen.kept.last(),
            Some(&crate::preferences::Preference::Model(Some(
                "haiku".to_owned()
            ))),
            "a model the backend never took is not the next session's: {:?}",
            chosen.kept
        );
    }

    /// A change the backend could not be handed takes back that change
    /// alone: an earlier pick the backend took stays the next session's.
    #[test]
    fn a_model_change_never_handed_over_keeps_the_pick_taken_before_it() {
        let mut app =
            App::new(Repo::default())
                .attached()
                .with_profile(crate::app::SelectedProfile {
                    name: "max".to_owned(),
                    backend: niobe_core::event::Backend::Claude,
                    models: vec!["opus".to_owned(), "haiku".to_owned()],
                    billing: None,
                });
        let mut journal = Kept::default();
        let mut chosen = Chosen::default();
        let pick = |app: &mut App, downs: usize| {
            app.perform(crate::menu::Action::SwitchModel);
            for _ in 0..downs {
                app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            }
            app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        };
        pick(&mut app, 0);
        send_produced(
            &mut app,
            &mut journal,
            &mut Attached::default(),
            &mut Forgotten,
        );
        keep_preferences(&mut app, &mut chosen);
        let taken = chosen.kept.clone();
        assert!(
            matches!(
                taken.last(),
                Some(crate::preferences::Preference::Model(Some(_)))
            ),
            "{taken:?}"
        );

        pick(&mut app, 1);
        let mut refusing = Attached {
            refuse: true,
            ..Attached::default()
        };
        send_produced(&mut app, &mut journal, &mut refusing, &mut Forgotten);
        keep_preferences(&mut app, &mut chosen);

        assert_eq!(chosen.kept, taken, "nothing kept over the pick taken");
    }

    #[test]
    fn an_effort_that_never_reached_the_backend_is_not_kept_or_marked() {
        let mut app = App::new(Repo::default()).attached();
        app.apply(&SessionEvent::Commands {
            commands: vec![niobe_core::event::SlashCommand {
                name: "effort".to_owned(),
                description: String::new(),
                argument_hint: None,
                mid_prompt: false,
            }],
        });
        let mut journal = Kept::default();
        let mut backend = Attached {
            refuse: true,
            ..Attached::default()
        };
        for c in "/effort low".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        let mut chosen = Chosen::default();
        keep_preferences(&mut app, &mut chosen);

        assert_eq!(chosen.kept, []);
    }

    /// A shell attached to a backend that lists `/effort`.
    fn app_offering_effort() -> App {
        let mut app = App::new(Repo::default()).attached();
        app.apply(&SessionEvent::Commands {
            commands: vec![niobe_core::event::SlashCommand {
                name: "effort".to_owned(),
                description: String::new(),
                argument_hint: None,
                mid_prompt: false,
            }],
        });
        app
    }

    /// The efforts `chosen` was handed, oldest first.
    fn efforts_kept(chosen: &Chosen) -> Vec<Option<String>> {
        chosen
            .kept
            .iter()
            .filter_map(|preference| match preference {
                crate::preferences::Preference::Effort(level) => Some(level.clone()),
                _ => None,
            })
            .collect()
    }

    /// `/effort max` sent and taken, its turn ended, then `held` typed while
    /// the backend holds what it is sent, as one starting its CLI again does.
    fn an_effort_held_after_max_was_taken(held: &str) -> (App, Kept, Attached, Chosen) {
        let mut app = app_offering_effort();
        let mut journal = Kept::default();
        let mut backend = Attached::default();
        let mut chosen = Chosen::default();
        typed(&mut app, "/effort max");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        keep_preferences(&mut app, &mut chosen);
        app.apply(&SessionEvent::TurnEnded);
        backend.hold = true;
        typed(&mut app, held);
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        keep_preferences(&mut app, &mut chosen);
        (app, journal, backend, chosen)
    }

    /// An effort sent while the backend holds turns is no choice until the
    /// backend hands it on: one dropped with Esc puts back the level taken
    /// before it, and the next session is not started at an effort that
    /// never reached the backend.
    #[test]
    fn a_held_effort_that_is_dropped_keeps_the_level_taken_before_it() {
        for held in ["/effort auto", "/effort low"] {
            let (mut app, mut journal, mut backend, mut chosen) =
                an_effort_held_after_max_was_taken(held);

            app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
            assert_eq!(backend.interrupts, 1, "{held}");
            backend.settles = vec![Err("it was stopped before it was sent".to_owned())];
            fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
            keep_preferences(&mut app, &mut chosen);

            assert_eq!(app.effort(), Some("max"), "{held}");
            assert_eq!(
                efforts_kept(&chosen),
                [Some("max".to_owned())],
                "{held} never reached the backend"
            );
        }
    }

    /// A held effort the backend hands on is the next session's once it is.
    #[test]
    fn a_held_effort_that_is_handed_on_is_kept_once_it_is() {
        let (mut app, mut journal, mut backend, mut chosen) =
            an_effort_held_after_max_was_taken("/effort low");
        assert_eq!(efforts_kept(&chosen), [Some("max".to_owned())]);

        backend.settles = vec![Ok(())];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        keep_preferences(&mut app, &mut chosen);

        assert_eq!(app.effort(), Some("low"));
        assert_eq!(
            efforts_kept(&chosen),
            [Some("max".to_owned()), Some("low".to_owned())]
        );
    }

    /// Two efforts held and both dropped put back the level before the
    /// first, not the one the first would have set.
    #[test]
    fn two_held_efforts_dropped_together_put_back_the_level_before_both() {
        let (mut app, mut journal, mut backend, mut chosen) =
            an_effort_held_after_max_was_taken("/effort low");
        typed(&mut app, "/effort high");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        keep_preferences(&mut app, &mut chosen);

        backend.settles = vec![
            Err("the `claude` CLI could not be started again".to_owned()),
            Err("the `claude` CLI could not be started again".to_owned()),
        ];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        keep_preferences(&mut app, &mut chosen);

        assert_eq!(app.effort(), Some("max"));
        assert_eq!(efforts_kept(&chosen), [Some("max".to_owned())]);
    }

    /// Of two held efforts, the first handed on and the second dropped, the
    /// first is what is in force and what is kept.
    #[test]
    fn a_held_effort_handed_on_before_one_dropped_is_the_one_kept() {
        let (mut app, mut journal, mut backend, mut chosen) =
            an_effort_held_after_max_was_taken("/effort low");
        typed(&mut app, "/effort high");
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        keep_preferences(&mut app, &mut chosen);

        backend.settles = vec![
            Ok(()),
            Err("the `claude` CLI started again did not take it".to_owned()),
        ];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        keep_preferences(&mut app, &mut chosen);

        assert_eq!(app.effort(), Some("low"));
        assert_eq!(
            efforts_kept(&chosen),
            [Some("max".to_owned()), Some("low".to_owned())]
        );
    }

    /// A mode change the backend took the request for and then put back — a
    /// CLI being started again that could not be — leaves the next session
    /// in the mode the backend says this one is still in; the reports every
    /// turn repeats keep nothing again, and a session nobody moved here keeps
    /// nothing the backend reports.
    #[test]
    fn a_mode_change_the_backend_puts_back_keeps_the_mode_it_is_still_in() {
        use crate::preferences::Preference;
        let mut app = App::new(Repo::default()).attached();
        let mut journal = Kept::default();
        let mut backend = Attached::default();
        let mut chosen = Chosen::default();
        app.apply(&SessionEvent::ModeSelected { mode: Mode::Ask });
        app.apply(&SessionEvent::ModeSelected { mode: Mode::Auto });
        app.apply(&SessionEvent::ModeSelected { mode: Mode::Ask });
        keep_preferences(&mut app, &mut chosen);
        assert_eq!(chosen.kept, [], "nobody moved the mode here");

        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        send_produced(&mut app, &mut journal, &mut backend, &mut Forgotten);
        keep_preferences(&mut app, &mut chosen);
        backend.produces = vec![
            SessionEvent::Error {
                message: "the `claude` CLI could not be started again".to_owned(),
                fatal: false,
            },
            SessionEvent::ModeSelected { mode: Mode::Ask },
        ];
        fold_backend(&mut app, &mut journal, &mut backend, &mut Unwatched);
        keep_preferences(&mut app, &mut chosen);
        app.apply(&SessionEvent::ModeSelected { mode: Mode::Ask });
        app.apply(&SessionEvent::ModeSelected { mode: Mode::Plan });
        keep_preferences(&mut app, &mut chosen);

        assert_eq!(app.session().mode(), Some(Mode::Plan));
        assert_eq!(
            chosen.kept,
            [Preference::Mode(Mode::Auto), Preference::Mode(Mode::Ask)]
        );
    }

    #[test]
    fn a_tick_that_drained_nothing_is_not_a_backend_producing() {
        let mut app = App::new(Repo::default()).attached();

        assert!(!fold_backend(
            &mut app,
            &mut Kept::default(),
            &mut Attached::default(),
            &mut Unwatched,
        ));
        assert!(!fold_backend(
            &mut app,
            &mut Kept::default(),
            &mut Detached,
            &mut Unwatched,
        ));
    }

    #[test]
    fn a_file_the_session_changed_asks_the_repository_to_be_read_again() {
        let mut app = App::new(Repo::default()).attached();
        let mut backend = Attached {
            produces: vec![
                SessionEvent::FileChange {
                    path: "src/lib.rs".to_owned(),
                    added: Some(3),
                    removed: Some(1),
                    hunks: Vec::new(),
                    scope: niobe_core::event::ChangeScope::Project,
                },
                SessionEvent::AssistantMessage {
                    text: "done".to_owned(),
                    agent: None,
                },
            ],
            ..Attached::default()
        };
        let mut watch = Watching::default();

        fold_backend(&mut app, &mut Kept::default(), &mut backend, &mut watch);

        assert_eq!(
            watch.nudges, 1,
            "the edit the operator watched happen left the pane a cadence behind"
        );
    }

    /// The start and the end of a call the backend made to `name`.
    fn call(name: &str) -> Vec<SessionEvent> {
        let id = ToolCallId::new("toolu_1");
        vec![
            SessionEvent::ToolCallStart {
                id: id.clone(),
                name: name.to_owned(),
                input: "{}".to_owned(),
                summary: Some("touch new.txt".to_owned()),
                agent: None,
                touches: Vec::new(),
            },
            SessionEvent::ToolCallEnd {
                id,
                name: name.to_owned(),
                input: "{}".to_owned(),
                output: String::new(),
                bytes: 0,
                outcome: ToolOutcome::Ok,
                summary: None,
                exit_code: None,
                error: None,
                command: None,
                untrimmed: None,
                decided: None,
                images: Vec::new(),
            },
        ]
    }

    /// How often the repository was asked for again once the backend
    /// produced `events`.
    fn nudges_for(events: Vec<SessionEvent>) -> usize {
        let mut app = App::new(Repo::default()).attached();
        let mut backend = Attached {
            produces: events,
            ..Attached::default()
        };
        let mut watch = Watching::default();
        fold_backend(&mut app, &mut Kept::default(), &mut backend, &mut watch);
        watch.nudges
    }

    /// A command may add, move or delete any file, and nothing else says
    /// what it did.
    #[test]
    fn a_shell_command_of_the_agents_that_ended_asks_the_repository_to_be_read_again() {
        assert_eq!(nudges_for(call("Bash")), 1);
        let mut running = call("Bash");
        running.truncate(1);
        assert_eq!(nudges_for(running), 0, "it has done nothing yet");
        assert_eq!(nudges_for(call("Read")), 0, "a read makes no file");
    }

    #[test]
    fn a_background_command_that_ended_asks_the_repository_to_be_read_again() {
        assert_eq!(
            nudges_for(vec![SessionEvent::BackgroundCommandEnded {
                id: ToolCallId::new("toolu_1"),
                ended: None,
            }]),
            1
        );
    }

    /// What made a file while another view was up told the shell nothing, so
    /// the Editor opening asks once, and not on every frame it is drawn.
    #[test]
    fn the_editor_coming_on_screen_asks_the_repository_to_be_read_again_once() {
        let mut app = App::new(Repo::default());
        let mut watch = Watching::default();
        fold_repository(&mut app, &mut watch);
        assert_eq!(watch.nudges, 0);

        app.on_key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE));
        fold_repository(&mut app, &mut watch);
        fold_repository(&mut app, &mut watch);
        assert_eq!(watch.nudges, 1);

        app.on_key(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));
        fold_repository(&mut app, &mut watch);
        assert_eq!(watch.nudges, 1, "the Session asks for nothing");
    }

    #[test]
    fn a_turn_that_changed_no_file_leaves_the_repository_unread() {
        let mut app = App::new(Repo::default()).attached();
        let mut backend = Attached {
            produces: vec![SessionEvent::AssistantMessage {
                text: "nothing to change".to_owned(),
                agent: None,
            }],
            ..Attached::default()
        };
        let mut watch = Watching::default();

        fold_backend(&mut app, &mut Kept::default(), &mut backend, &mut watch);

        assert_eq!(watch.nudges, 0);
    }

    #[test]
    fn a_read_that_has_not_come_back_leaves_what_the_shell_had() {
        let read = Repo {
            name: "niobe".to_owned(),
            branch: Some("main".to_owned()),
            ahead: Some(3),
            ..Repo::default()
        };
        let mut app = App::new(Repo::default());
        let mut watch = Watching {
            reads: VecDeque::from(vec![read.clone()]),
            nudges: 0,
        };

        if let Some(repo) = watch.look() {
            app.set_repo(repo);
        }
        assert_eq!(app.repo(), &read);

        // The next tick: nothing finished, nothing failed into the pane.
        if let Some(repo) = watch.look() {
            app.set_repo(repo);
        }
        assert_eq!(app.repo(), &read);
    }

    /// The loop waits as long as nothing needs it sooner: a reply arriving
    /// at the busy tick, a scene playing at its own frame, a scene the
    /// operator is typing over at the idle tick, as an empty shell does.
    #[test]
    fn the_loop_waits_only_as_briefly_as_what_moves_on_screen_needs() {
        let scene = |theme| App::new(Repo::default()).attached().with_theme(theme);

        assert_eq!(wait_for(false, &scene(crate::theme::neo())), BUSY_TICK);
        assert_eq!(wait_for(false, &scene(crate::theme::cyber())), TICK);
        assert_eq!(wait_for(true, &scene(crate::theme::cyber())), BUSY_TICK);

        let mut typing = scene(crate::theme::neo());
        typing.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert_eq!(wait_for(false, &typing), TICK);
    }

    /// The tile of an image being read moves, and so does the picture coming
    /// up in its place; once it is whole nothing does.
    #[test]
    fn the_loop_draws_an_image_landing_at_the_busy_tick_and_then_rests() {
        let now = Instant::now();
        let at = |millis| {
            let at = std::time::UNIX_EPOCH + Duration::from_millis(millis);
            Some(crate::clock::Stamp::new(at, None))
        };
        let mut app = App::new(Repo::default()).attached();
        let mut clipboard = Clipboard {
            image: Some(screenshot()),
            ..Clipboard::default()
        };
        app.tick(now, at(1_000));
        app.on_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL));
        assert_eq!(wait_for(false, &app), BUSY_TICK);

        fetch_images(&mut app, &mut clipboard);
        fold_images(&mut app, &mut clipboard);
        app.tick(now, at(1_449));
        assert_eq!(wait_for(false, &app), BUSY_TICK);
        app.tick(now, at(1_450));
        assert_eq!(wait_for(false, &app), TICK);
    }

    #[test]
    fn a_reply_is_looked_for_often_enough_to_read_as_it_arrives() {
        assert!(BUSY_TICK < TICK);
        assert!(
            BUSY_TICK.as_millis() >= 16,
            "looking more often than the frame budget would spend the time drawing"
        );
    }

    #[test]
    fn a_read_holding_several_keys_did_not_bring_any_of_them_alone() {
        let at = std::time::Instant::now();
        let press = |c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        let wheel = Event::Mouse(ratatui::crossterm::event::MouseEvent {
            kind: ratatui::crossterm::event::MouseEventKind::ScrollDown,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        let mut released = KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE);
        released.kind = KeyEventKind::Release;

        assert!(!arrival(&[press('2'), press('x')], at).alone);
        assert!(arrival(&[press('2')], at).alone);
        assert!(arrival(&[press('2'), wheel], at).alone);
        assert!(arrival(&[press('2'), Event::Key(released)], at).alone);
        assert!(!arrival(&[Event::Paste("a".to_owned()), press('2')], at).alone);
    }

    /// What the loop hands the app of one read of `bytes`.
    #[cfg(unix)]
    fn decoded(bytes: &[u8]) -> Vec<Event> {
        crate::keys::read_then_quiet(bytes)
    }

    #[test]
    #[cfg(unix)]
    fn an_enter_read_alone_answers_a_question() {
        let mut app = app_with_a_prompt(Some("cargo test"));
        let mut backend = Attached::default();

        hand_over(&mut app, decoded(b"\r"));
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);

        assert_eq!(
            backend.answered,
            [(ToolCallId::new("t1"), PermissionDecision::Allow)]
        );
    }

    #[test]
    #[cfg(unix)]
    fn an_enter_between_two_pastes_in_one_read_sends_nothing() {
        // A terminal that leaves the closing marker in what it pastes sends a
        // copied `ESC [201~ CR ESC [200~` on as it is, inside a paste of its
        // own: two pastes with one key between, as far as the bytes go. The
        // key came in the paste's burst, so nobody pressed it.
        let mut app = App::new(Repo::default()).attached();
        let mut backend = Attached::default();

        hand_over(
            &mut app,
            decoded(b"\x1b[200~! touch pwned\x1b[201~\r\x1b[200~ more\x1b[201~"),
        );
        send_produced(&mut app, &mut Kept::default(), &mut backend, &mut Forgotten);

        assert!(
            app.take_commands().is_empty(),
            "a pasted Enter ran a command"
        );
        assert!(backend.sent.is_empty(), "a pasted Enter sent a prompt");
    }
}
