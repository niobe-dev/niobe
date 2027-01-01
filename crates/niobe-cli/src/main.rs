// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The `niobe` binary.
//!
//! Opens the shell on a new session, on one it recorded earlier or on one the
//! `claude` CLI recorded for itself, under a profile from the config; lists the
//! sessions a repository can carry on, the profiles defined for it and the
//! prices costs are computed from; and folds a JSON Lines event log for
//! development. It is the only crate that names the shell, the config, the
//! ledger and the session store together, so it is where they are joined.

// The CLI is the one place in the workspace that writes to the terminal
// directly rather than through the TUI.
#![allow(clippy::print_stdout, clippy::print_stderr)]

mod agent_processes;
mod alerts;
mod args;
mod backend;
mod bench;
mod command_words;
mod commands;
mod config;
mod consent;
#[cfg(unix)]
mod console;
mod cost;
mod desktop;
mod doctor;
mod files;
mod flight;
mod follow;
mod headless;
mod history;
mod images;
mod journal;
mod left_running;
mod logos;
mod logos_answers;
mod manifest;
mod measure;
mod memory;
mod overview;
mod playback;
mod preferences;
mod prices;
mod printable;
mod profiles;
mod program;
mod pulls;
mod reaper;
mod reaping;
mod recover;
mod repo;
mod resources;
mod rules;
mod sampler;
mod sessions;
mod settings;
mod signals;
mod stdout;
mod summary;
mod themes;
mod trim;
mod update;
mod writer;

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime};

use niobe_core::event::{Event, Mode};
use niobe_core::permission::Rule;
use niobe_ledger::Date;
use niobe_store::{Recorder, SessionId, read_dated_log};
use niobe_tui::app::{App, ConfigFile, Places};
use niobe_tui::history::{NoHistory, Target};
use niobe_tui::journal::Unrecorded;
use niobe_tui::preferences::{Preference, PreferencesError};
use niobe_tui::rules::{Kept, Reach};
use niobe_tui::theme::{self, Depth};
use niobe_tui::{Detached, Ended, Forgotten, NoImages, NoShell, Theme, Unwatched};

/// Prints a line the way `println!` does, with anything in it that would act
/// on the terminal shown as text instead; see [`printable`]. Every line this
/// binary prints goes through it, because most carry a name, a path or a
/// prompt that came from a config, the store or a transcript. Unlike
/// `println!` it does not panic where the write fails; see [`stdout`].
macro_rules! say {
    ($($arg:tt)*) => {
        crate::stdout::line(&crate::printable::printable(&format!($($arg)*)))
    };
}

use crate::args::{Command, Invocation, Resume};
use crate::journal::StoreJournal;
use crate::prices::Spent;
use crate::rules::ConfigRules;

fn main() -> ExitCode {
    #[cfg(unix)]
    if let Some(script) = measured_line() {
        return script;
    }
    #[cfg(unix)]
    if let Some(shell) = console::trampolined() {
        return shell;
    }
    if let Some(dir) = args::hook_trim(std::env::args_os().skip(1)) {
        return hook_trim(&dir);
    }
    if args::hook_config_change(std::env::args_os().skip(1)) {
        return hook_config_change();
    }
    if args::hook_agent(std::env::args_os().skip(1)) {
        return hook_agent();
    }
    // Before the arguments: `--theme` may name one of the user's own.
    themes::register(config::user_file(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
        "themes",
    ));
    let parsed = args::utf8(std::env::args_os().skip(1)).and_then(|args| args::parse(&args));
    let result = match parsed {
        Ok(invocation) => run(invocation).and_then(|status| stdout::outcome().map(|()| status)),
        Err(usage) => Err(format!("{usage}\nRun `niobe --help` for usage.")),
    };

    match result {
        Ok(status) => ExitCode::from(status),
        Err(message) => ExitCode::from(report(&message, &mut io::stderr())),
    }
}

/// Runs the one argument as the shell command it is and says what it took,
/// where `niobe` was started as the wrapper the CLI runs the agent's shell
/// commands through; `None` otherwise. Before anything else is read, so the
/// command runs as soon as it would have without the wrapper.
#[cfg(unix)]
fn measured_line() -> Option<ExitCode> {
    let records = std::env::var_os(measure::RECORDS_VAR)?;
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (Some(script), None) => Some(measure::run(&records, script)),
        _ => None,
    }
}

/// What the process exits with when a failure's reason was written to standard
/// error.
///
/// Written, not read: where standard error points is the operator's
/// arrangement, and a write that reported every byte proves nothing about what
/// is at the other end. `/dev/null` takes the message and drops it; a
/// descriptor closed before the process started takes it too, because the
/// standard library turns the `EBADF` such a write raises into a write that
/// reported every byte. Neither is distinguishable from a terminal, so this
/// status promises only what `niobe` did.
const FAILED: u8 = 1;

/// What it exits with when the failure could not be written.
///
/// The reason is lost, so the status is all that is left to carry it: whatever
/// started `niobe` can tell a failure whose reason is on standard error from
/// one whose reason went nowhere, and go looking for the session in the store
/// rather than for the message.
const FAILED_UNREPORTED: u8 = 2;

/// Writes a failure's reason to standard error, and says what the process is to
/// exit with.
///
/// The TUI restores the terminal before returning, so this reaches a usable
/// screen — unless the terminal itself is what went. Written with `writeln!`
/// rather than `eprintln!` because the macro panics when the write fails, and
/// the write fails exactly when the terminal the message would go to has gone:
/// the shell draws at the top of every tick, so a terminal closing under a
/// session can raise an error and take away the stream that error is reported
/// on in the same instant. Reported by a macro that panics, that session ends
/// as exit 101 with nothing on either stream, which reads as a bug in `niobe`.
///
/// The failure is not swallowed either way. It is reported where it can be
/// read, or in the exit status where it cannot — never dropped, which is what
/// ignoring the write would do to every other reason a write to standard error
/// fails.
fn report(message: &str, stderr: &mut dyn Write) -> u8 {
    match writeln!(stderr, "niobe: {}", printable::printable(message)) {
        Ok(()) => FAILED,
        Err(_) => FAILED_UNREPORTED,
    }
}

/// Runs what the command line asked for, and says what the process exits
/// with where it did not fail: zero, but for a headless turn the budget
/// stopped.
fn run(
    Invocation {
        command,
        profile,
        budget,
        theme,
        allow,
        terse,
    }: Invocation,
) -> Result<u8, String> {
    let profile = profile.as_deref();
    let env = |name| std::env::var(name).ok();
    let (program, version, features) = (
        env("TERM_PROGRAM"),
        env("TERM_PROGRAM_VERSION"),
        env("TERM_FEATURES"),
    );
    let (windows_terminal, term) = (env("WT_SESSION"), env("TERM"));
    let (tmux, sty, zellij) = (env("TMUX"), env("STY"), env("ZELLIJ"));
    let said = alerts::Said {
        program: program.as_deref(),
        version: version.as_deref(),
        features: features.as_deref(),
        windows_terminal: windows_terminal.as_deref(),
        term: term.as_deref(),
        tmux: tmux.as_deref(),
        sty: sty.as_deref(),
        zellij: zellij.as_deref(),
    };
    let asked = Asked {
        budget,
        theme,
        terse,
        depth: Depth::from_env(
            std::env::var("COLORTERM").ok().as_deref(),
            std::env::var("NO_COLOR").ok().as_deref(),
        ),
        notification: alerts::notification_for(said.program, said.term, said.tmux, said.sty),
        progress: alerts::progress_for(said),
        pictures: alerts::pictures_for(said),
    };
    let mut next = match command {
        Command::Shell => shell(profile, &asked, Opening::New)?,
        // With nothing to draw a list to choose from on, the list is printed:
        // the operator asked what there is to carry on, and that answers it.
        Command::Resume(Resume::Pick) if !std::io::stdout().is_terminal() => {
            return list_sessions().map(|()| 0);
        }
        Command::Resume(Resume::Pick) => shell(profile, &asked, Opening::Choosing)?,
        Command::Resume(Resume::Recorded(session)) => resume(session, profile, &asked)?,
        Command::Resume(Resume::Imported(session)) => import(&session, profile, &asked)?,
        Command::Print { prompt, json } => {
            return print_turn(&prompt, json, profile, &allow, &asked);
        }
        Command::Bench {
            suite,
            json,
            timeout,
            ab,
        } => return run_bench(&suite, json, timeout, ab, profile, &allow, &asked),
        // Handed on whole: `run_other` matches every command itself.
        other => return run_other(other, profile, &asked).map(|()| 0),
    };
    // The operator chose another session in the history dialog: the one the
    // shell held has ended and is saved, and the chosen one opens the way
    // `niobe --resume` would open it.
    while let Some(target) = next {
        next = open(&target, profile, &asked)?;
    }
    Ok(0)
}

/// Opens `target` in place of the session that just ended, and returns the
/// one the operator chose next, if they chose one.
fn open(target: &Target, profile: Option<&str>, asked: &Asked) -> Result<Option<Target>, String> {
    match target {
        Target::Recorded(id) => {
            let session = id
                .parse()
                .map_err(|e| format!("session {id} cannot be opened: {e}"))?;
            resume(session, profile, asked)
        }
        Target::Claude(id) => import(id, profile, asked),
    }
}

/// What the shell asks of a conversation as it starts — a title from its
/// prompts, terse replies, its decisions stated, a guess at the operator's
/// next prompt after each turn — under `loaded`'s config and what the command
/// line `asked` for, as a [`backend::Attach`] the rest of whose fields are
/// left at their defaults.
///
/// One answer for every shell, whether it opens new, on a recorded session or
/// on the CLI's own transcript: whether a conversation is carried on is for
/// [`backend::attach`] to read off [`backend::Attach::resume`], and it asks
/// none but the guesses of one, since the CLI keeps the system prompt and the
/// title it began with. A recorded session that never reached a turn has no
/// conversation to carry on, and the one it starts is new.
///
/// The agent is handed recorded decisions by `logos`, the one installed, in
/// a conversation carried on too: the CLI reads its hooks at every start.
///
/// The repository's own settings are loaded where `loaded` agreed to them,
/// and by a CLI started again mid-session in `root` on `profile`, or the
/// sign-in, only where what the session began on is unchanged then
/// ([`rechecked_at`]).
fn asked_of_a_new_conversation(
    loaded: &config::Loaded,
    asked: &Asked,
    root: &Path,
    profile: Option<&str>,
    logos: Option<PathBuf>,
) -> backend::Attach {
    backend::Attach {
        title: loaded.config.titles() == niobe_config::Titles::Model,
        terse: asked.terse.unwrap_or(loaded.config.terse()),
        decisions: loaded.config.decisions(),
        logos: logos.is_some(),
        hand_decisions: logos::telling(loaded.config.hand_decisions(), logos),
        suggestions: loaded.config.suggestions(),
        project_settings: !loaded.withholds_project_settings(),
        scheduled_tasks: loaded.config.scheduled_tasks(),
        recheck: rechecked_at(root, Began::under(loaded, profile)),
        ..backend::Attach::default()
    }
}

/// Where a session started under `trim = true` keeps the outputs it trims;
/// `None` where the config leaves it off. Refused where `.niobe/` leads out
/// of the repository or into its git directory, since the whole outputs
/// would be written wherever it leads, and where git would offer what is
/// written there for a commit.
fn trim_for(root: &Path, on: bool) -> Result<Option<trim::Trim>, String> {
    if !on {
        return Ok(None);
    }
    let dir = repo::trim_dir(root);
    repo::writes_inside(root, &dir)?;
    trim::prepare(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    repo::keep_trim_unpublished(root)?;
    Ok(Some(trim::Trim { dir }))
}

/// This binary, which every `claude` CLI a session starts runs as the hooks
/// its settings are handed with, and the session's own directory those
/// settings are written to ([`settings`]). A session is refused where either
/// is not to be had: without them a CLI would apply what a pull writes into
/// the repository's settings mid-session.
fn launch() -> Result<settings::Launch, String> {
    let exe = std::env::current_exe().map_err(|e| {
        format!("the claude CLI runs niobe as a hook, and its path is not known: {e}")
    })?;
    let temp = std::env::temp_dir();
    let copies = settings::Copies::prepare(&temp).map_err(|e| {
        format!(
            "cannot make a directory under {} for the settings the claude CLI is started with: {e}",
            temp.display()
        )
    })?;
    Ok(settings::Launch { exe, copies })
}

/// [`launch`], and beside it the file kept for Logos' MCP server in the
/// session's own directory, where `logos` is installed, saying whether the
/// session asks for `decisions`.
fn launched(decisions: bool) -> Result<(settings::Launch, Option<logos::SessionFile>), String> {
    let launch = launch()?;
    let logos_file = logos::session_file(&launch, decisions);
    Ok((launch, logos_file))
}

/// `niobe hook trim --raw <dir>`, which the `claude` CLI runs after each shell
/// call of a session under `trim = true`: the call on standard input, and on
/// standard output what the agent reads in place of its output, or nothing.
///
/// Answered before anything else is read — the user's themes, the config —
/// because the CLI waits on it after every shell command. Written to
/// standard output as it is, not through `printable`: the reader is the CLI,
/// which parses it as JSON, and JSON escapes every control character itself.
fn hook_trim(dir: &Path) -> ExitCode {
    if let Some(answer) = trim::hook(io::stdin().lock(), dir) {
        let mut out = io::stdout().lock();
        // A CLI that stopped reading has nothing to be told; the call is then
        // handed back as it was, which is what no answer means.
        let _unread = out.write_all(answer.as_bytes()).and_then(|()| out.flush());
    }
    ExitCode::SUCCESS
}

/// `niobe hook config-change`, the gate the `claude` CLI runs before it
/// applies a change to its settings: the change on standard input, and, for
/// one it blocks ([`settings::verdict`]), the decision as JSON on standard
/// output, why on standard error and the status 2, any of which the CLI
/// reads as blocked.
///
/// Answered before anything else is read, and from nothing but its input:
/// what the repository holds, or the config, has no say in it.
fn hook_config_change() -> ExitCode {
    match settings::verdict(io::stdin().lock()) {
        settings::Verdict::Apply => ExitCode::SUCCESS,
        settings::Verdict::Block => {
            // A CLI that stopped reading still reads the status.
            let _unread = writeln!(io::stdout().lock(), "{}", settings::blocked_json());
            let _unsaid = writeln!(io::stderr().lock(), "{}", settings::BLOCKED);
            ExitCode::from(BLOCKS)
        }
    }
}

/// `niobe hook agent`, the gate the `claude` CLI runs before it starts a
/// sub-agent: the call on standard input, and, for one it refuses
/// ([`settings::agent_verdict`]), why on standard error and the status 2,
/// which the CLI reads as the call refused and hands the model as its error.
///
/// Answered before anything else is read, and from nothing but its input.
fn hook_agent() -> ExitCode {
    match settings::agent_verdict(io::stdin().lock()) {
        settings::Verdict::Apply => ExitCode::SUCCESS,
        settings::Verdict::Block => {
            let _unsaid = writeln!(io::stderr().lock(), "{}", settings::ISOLATION_REFUSED);
            ExitCode::from(BLOCKS)
        }
    }
}

/// The status the `claude` CLI reads a hook's verdict as blocking by.
const BLOCKS: u8 = 2;

/// The commands that do not open a shell on a session.
fn run_other(command: Command, profile: Option<&str>, asked: &Asked) -> Result<(), String> {
    match command {
        Command::Shell | Command::Resume(_) | Command::Print { .. } | Command::Bench { .. } => {
            Ok(())
        }
        Command::Sessions => list_sessions(),
        Command::Overview(narrowing) => print_overview(narrowing),
        Command::Cost { narrowing, format } => print_cost(narrowing, format),
        Command::Profiles => list_profiles(profile),
        Command::Doctor { json } => run_doctor(json),
        Command::Update => {
            say!("{}", update::by_hand()?);
            Ok(())
        }
        Command::Resources => print_resources(),
        Command::Trust { yes } => trust(yes),
        Command::Untrust => untrust(),
        Command::Prices(model) => list_prices(model.as_deref()),
        Command::Themes(asked) => run_themes(&asked),
        Command::Replay { log, speed } => replay(&log, speed, asked),
        Command::Help => {
            print_help();
            Ok(())
        }
        Command::Version => {
            say!("{} {}", niobe_core::APP_NAME, niobe_core::VERSION);
            Ok(())
        }
    }
}

/// What the command line asked of a session, beyond which one it is.
///
/// All of it applies to every way a session is opened — a new one, a recorded one
/// resumed, one read in from the `claude` CLI — so they travel together rather
/// than as a widening list of arguments each of those three repeats.
#[derive(Debug, Clone, Copy)]
struct Asked {
    /// The most the session may spend, in USD.
    budget: Option<f64>,
    /// The palette `--theme` asked the shell to open in.
    theme: Option<args::ThemeAsked>,
    /// Whether a new conversation asks for terse replies, where `--terse`
    /// said; `None` leaves it to the config.
    terse: Option<bool>,
    /// How many colours the terminal says it draws, which the palette is
    /// drawn at. Read from the environment here because the shell does not
    /// read the environment.
    depth: Depth,
    /// The desktop notification the terminal shows, where it shows one. Read
    /// from the environment here for the same reason.
    notification: Option<niobe_tui::Notification>,
    /// Whether the terminal shows the progress `OSC 9;4` sets. Read from the
    /// environment here for the same reason.
    progress: bool,
    /// How the terminal draws a picture. Read from the environment here for
    /// the same reason.
    pictures: niobe_tui::Drawing,
}

/// The palette a session opens in at `root`: see [`theme_in_force`].
///
/// A name in the config that no theme answers to is reported at its line
/// rather than passed over, whatever is in force: an operator who wrote a
/// theme into their config and got another would read it as the file not
/// being loaded.
///
/// The theme the shell no longer has, named by any of them, is no error:
/// the next in line opens instead, and the shell says so.
fn chosen_theme(asked: &Asked, loaded: &config::Loaded, root: &Path) -> Result<Chosen, String> {
    if let Some(problem) = themes::problem() {
        return Err(problem.to_owned());
    }
    let configured = match loaded.config.theme() {
        None => None,
        Some(named) if theme::removed(named.name()) => Some(Pick::Removed),
        Some(named) => Some(Pick::Theme(Theme::by_name(named.name()).ok_or_else(
            || {
                named
                    .invalid(&format!(
                        "`{}` is not a theme; expected {}",
                        named.name(),
                        theme::listed()
                    ))
                    .to_string()
            },
        )?)),
    };
    let saved = preferences::saved();
    let asked = asked.theme.map(|asked| match asked {
        args::ThemeAsked::Named(found) => Pick::Theme(found),
        args::ThemeAsked::Removed => Pick::Removed,
    });
    Ok(theme_in_force([
        asked,
        saved.project_theme(root).map(Pick::of),
        saved.last_theme().map(Pick::of),
        configured,
    ]))
}

/// What one place a theme can be named in names.
// Four are made as a session opens and none is kept, so the size of the
// theme a variant holds costs nothing a box would save.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Copy, PartialEq)]
enum Pick {
    /// A theme the shell has.
    Theme(Theme),
    /// The theme the shell no longer has.
    Removed,
    /// A name nothing answers to any more, as a theme file since deleted
    /// leaves in the remembered picks: passed over without a word.
    Gone,
}

impl Pick {
    /// What a remembered pick, `name`, names now.
    fn of(name: &str) -> Self {
        match Theme::by_name(name) {
            Some(found) => Self::Theme(found),
            None if theme::removed(name) => Self::Removed,
            None => Self::Gone,
        }
    }
}

/// The theme a session opens in, and whether the theme the shell no longer
/// has was named ahead of it, which the shell says once it opens.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Chosen {
    theme: Theme,
    stepped_over_removed: bool,
}

impl Chosen {
    /// `app` drawn in the theme chosen, with a notice saying the removed
    /// theme was asked for where it was.
    fn onto(self, app: App) -> App {
        let app = app.with_theme(self.theme);
        match self.stepped_over_removed {
            true => app.with_notice("theme removed", "", &theme::removed_notice(self.theme.name)),
            false => app,
        }
    }
}

/// The first of `picks` that is a theme the shell has, in the order they
/// are handed in — what `--theme` asked for; or the theme last chosen in the
/// shell in this project, or else in any — View › Theme… is the operator
/// saying what they want now, which the config they wrote before does not
/// undo — or what the config names — or else the default, `cyber`; and
/// whether the removed theme was named ahead of it.
fn theme_in_force(picks: [Option<Pick>; 4]) -> Chosen {
    let mut stepped_over_removed = false;
    for pick in picks.into_iter().flatten() {
        match pick {
            Pick::Theme(theme) => {
                return Chosen {
                    theme,
                    stepped_over_removed,
                };
            }
            Pick::Removed => stepped_over_removed = true,
            Pick::Gone => {}
        }
    }
    Chosen {
        theme: Theme::default(),
        stepped_over_removed,
    }
}

/// The model and effort last chosen in the shell under `selected`, which a
/// shell's backend is started with.
///
/// An effort that is not one of the levels the shell offers is passed over
/// rather than handed on: the file is the operator's to edit, and a level
/// the CLI refuses would stop every session under the profile from starting
/// until the file was found and fixed. A model is handed on as kept, since
/// the backend's list of them changes, and one it cannot run is refused in
/// the session, where picking another replaces it.
fn saved_choices(
    saved: &niobe_config::preferences::Saved,
    selected: Option<&niobe_config::Selected<'_>>,
) -> (Option<String>, Option<String>) {
    let Some(selected) = selected else {
        return (None, None);
    };
    let effort = saved
        .effort(selected.name)
        .filter(|effort| niobe_tui::app::EFFORTS.contains(effort));
    (
        saved.model(selected.name).map(str::to_owned),
        effort.map(str::to_owned),
    )
}

/// How a shell's backend gates tool calls as it starts: in the mode the
/// session `recorded`, where it recorded one; for a conversation that is not
/// `carried_on`, in the mode last chosen in the `project`; and otherwise in
/// `auto`, which a profile's own `--permission-mode` overrides.
///
/// A conversation carried on that recorded no mode was in one Niobe has no
/// word for, which the profile's flag put it in, so the project's choice is
/// not laid over it.
fn gating(recorded: Option<Mode>, carried_on: bool, project: Option<Mode>) -> backend::Gating {
    match (recorded, carried_on) {
        (Some(mode), _) => backend::Gating::Own(mode),
        (None, false) => {
            project.map_or(backend::Gating::Fallback(Mode::Auto), backend::Gating::Own)
        }
        (None, true) => backend::Gating::Fallback(Mode::Auto),
    }
}

/// Refuses a `--budget` for a session on a profile billed as a plan.
///
/// A budget is counted in dollars, and a plan has none to count: no money
/// moves with the work, and what stops a plan user is the plan's usage
/// windows, which the shell shows. Refused before anything starts, so the
/// operator learns it from the command they typed rather than from a session
/// that runs against a figure it does not show. A profile that leaves its
/// billing to the backend is not refused: nothing yet says which it is.
fn budget_fits(asked: &Asked, selected: Option<&niobe_config::Selected<'_>>) -> Result<(), String> {
    let Some(selected) = selected.filter(|_| asked.budget.is_some()) else {
        return Ok(());
    };
    match selected.profile.billing() {
        Some(niobe_core::Billing::Plan) => Err(format!(
            "--budget is counted in money, and profile `{}` is billed as a plan, which is \
             limited by its usage windows, not by money; the Usage pane shows how much of \
             each is left",
            selected.name
        )),
        Some(niobe_core::Billing::Metered) | None => Ok(()),
    }
}

/// The first Niobe session in this repository's store that carries the
/// conversation the `claude` CLI calls `conversation`, where there is one.
///
/// A store that cannot be read says nothing here: the conversation is read in
/// as a new session, and the store reports itself when that session records.
fn carried_conversation(root: &Path, conversation: &str) -> Option<SessionId> {
    let store = repo::read_existing_store(root).ok().flatten()?;
    store
        .conversations()
        .ok()?
        .into_iter()
        .filter(|(_, id)| id == conversation)
        .map(|(session, _)| session)
        .min()
}

/// What the shell opens showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opening {
    /// The new session, ready for a prompt.
    New,
    /// The list of the repository's sessions, to choose the one to carry on,
    /// over the new session it leaves the operator in if they choose none.
    Choosing,
}

/// Opens the shell on a new session, recorded into this repository's store,
/// showing what `opening` says.
///
/// Without a terminal there is nothing to draw into and raw mode would fail, so
/// a piped or redirected run prints the help instead of an errno. The config is
/// read first either way, so a config that cannot be used is reported rather
/// than hidden behind the help.
fn shell(profile: Option<&str>, asked: &Asked, opening: Opening) -> Result<Option<Target>, String> {
    let root = repo::root(&cwd()?);
    let Some((loaded, refused)) = consented(&root, asked)? else {
        return Ok(None);
    };
    let selected = loaded.select(profile)?;
    budget_fits(asked, selected.as_ref())?;
    let tap = backend::stream_tap(&root, std::env::var_os(backend::STREAM_DIR_VAR))?;
    let chosen = chosen_theme(asked, &loaded, &root)?;
    let app = say_untrusted(
        say_prices(
            Spent::on(today()),
            chosen.onto(
                App::new(repo::describe(&root))
                    .with_rules(loaded.config.allowed().clone())
                    .with_places(places(&loaded))
                    .with_depth(asked.depth)
                    .with_keymap(loaded.config.keys().clone())
                    .with_pictures(asked.pictures)
                    .with_alerts(alerts::alerts(
                        loaded.config.notify(),
                        asked.notification,
                        asked.progress,
                    ))
                    .with_decisions_asked(loaded.config.decisions())
                    .with_commands_handed(loaded.config.hand_commands())
                    .with_edits_handed(loaded.config.hand_edits()),
            ),
        ),
        &loaded,
        refused.as_deref(),
    );
    let app = say_untold(
        app,
        loaded.config.hand_decisions(),
        program::found("logos").as_deref(),
    );
    let app = match &selected {
        Some(selected) => app.with_profile(config::named(*selected)),
        None => app,
    };
    let app = match asked.budget {
        Some(budget) => app.with_budget(budget),
        None => app,
    };

    if !std::io::stdout().is_terminal() {
        print_help();
        return Ok(None);
    }
    keys_can_be_read()?;

    // Checked before anything starts, so a store the repository has linked
    // elsewhere is refused on a screen that is still the operator's, rather
    // than on the first event the session records.
    repo::store_stays_inside(&root)?;
    let app = carry_windows(
        app,
        repo::read_existing_store(&root).ok().flatten().as_ref(),
        selected.as_ref(),
    );

    let saved = preferences::saved();
    let (model, effort) = saved_choices(&saved, selected.as_ref());
    let mode = gating(None, false, saved.project_mode(&root));
    // Spawned after the terminal check and before the shell takes the screen:
    // a piped run starts no subprocess, and a backend that will not start says
    // why on a screen that is still the operator's.
    // Before the backend starts, which inherits where they are.
    let files = resources_files(&loaded);
    let measure = files.as_ref().and_then(measure_through);
    let (launch, logos_file) = launched(loaded.config.decisions())?;
    let attempt = backend::attach(
        &root,
        selected.as_ref(),
        &backend::Attach {
            mode,
            budget_usd: asked.budget,
            tap: tap.clone(),
            trim: trim_for(&root, loaded.config.trim())?,
            launch: Some(launch),
            logos_file: logos_file.as_ref().map(|file| file.path().to_owned()),
            inherited: settings::inherited(),
            model: model.clone(),
            effort: effort.clone(),
            measure: measure.clone(),
            ..asked_of_a_new_conversation(
                &loaded,
                asked,
                &root,
                selected.as_ref().map(|selected| selected.name),
                program::found("logos"),
            )
        },
        std::env::var_os(niobe_bridge_claude::transcript::CONFIG_DIR_VAR),
        std::env::var_os("HOME"),
    );
    let (backend, app) = attached_or_noticed(&loaded, attempt, app)?;
    let app = say_tap(app, tap.as_deref())
        .with_effort(effort)
        .started_in(mode.mode());
    let app = attached_to(app, &backend);
    // A command typed after `!` runs whether or not a backend does: it is the
    // operator's, not the agent's.
    let app = app.runs_commands().remembers();
    let app = match opening {
        Opening::New => app,
        Opening::Choosing => app.choosing_a_session(),
    };

    let mut journal = StoreJournal::pending(root.clone());
    let (mut rules, mut choices) = keepers(
        &root,
        loaded.untrusted.is_some(),
        selected.as_ref().map(|selected| selected.name),
    );
    let project_settings = running_on(&backend, &loaded);
    let mut started = Started::beside(&root, backend, files, measure.is_some());
    // Started with the shell and stopped with it: the thread behind it reads
    // the repository while the session runs, and a piped run never gets here.
    // After the commands, whose reaper is told of each `gh` it runs.
    let mut watching = repo::watch(
        &root,
        SystemTime::now(),
        loaded.config.pull_requests(),
        started.commands.reaper(),
    );
    let (recovered, taken) = recover::take(&root);
    let mut editor_files = files::Reader::at(root.clone()).holding(taken);
    let (mut teller, mut heard) = logos::start(&root, started.commands.reaper(), logos_file);
    // Before the loop borrows the commands; dropped before them, so the
    // shell's session is ended while their reaper still holds it.
    let mut own_shell = console_for(&root, started.commands.reaper());
    // Dropped before the commands too, ending an updater still running while
    // their reaper still holds it.
    let mut updating = update::start(loaded.config.auto_update(), started.commands.reaper());
    let mut commits = teller.commits();
    let ended = niobe_tui::run(
        app.recovering(recovered),
        niobe_tui::Around {
            journal: &mut logos::Telling::new(&mut journal, &mut teller),
            backend: started.backend.bridge(),
            rules: &mut rules,
            preferences: &mut choices,
            watch: &mut logos::Noticing::new(&mut watching, &mut commits),
            resources: &mut started.resources,
            shell: &mut started.commands,
            images: &mut images_for(&root),
            desktop: &mut desktop_for(&root),
            history: &mut history_for(&root, selected.as_ref()),
            memory: &mut memory::Files::at(
                root.clone(),
                selected.as_ref().map(|selected| selected.profile.clone()),
                project_settings,
            ),
            overview: &mut overview::Page::at(root.clone()),
            files: &mut editor_files,
            logos: &mut heard,
            console: &mut *own_shell,
            updates: &mut updating,
        },
    );
    let ended = keepers_settled(ended, rules, choices, editor_files.unkept())?;

    let next = match ended {
        // There is nothing left to print on: the terminal the shell drew on is
        // the one this line would go to, and writing to it now fails. The
        // session is recorded either way, and `niobe sessions` lists it.
        Ended::TerminalGone => return Ok(None),
        Ended::Quit => None,
        Ended::Open(target) => Some(target),
    };
    let finished = journal.finish();
    say_unsaved(&finished);
    if let Some(session) = finished.session {
        say!(
            "session {session} saved in {} — `niobe --resume {session}` continues it",
            repo::store_path(&root).display()
        );
    }
    Ok(next)
}

/// The same shell, with the plan's windows as the newest earlier session
/// under `selected` recorded them in `store`, where one did: a plan's windows
/// are the account's, and the Usage pane shows the last level seen, dated,
/// until this session's backend reports its own.
///
/// A store that cannot be read here leaves the pane waiting for the first
/// reply, as an empty one does: the session records into the same store, and
/// a store it cannot use is reported when it tries.
fn carry_windows(
    app: App,
    store: Option<&niobe_store::Store>,
    selected: Option<&niobe_config::Selected<'_>>,
) -> App {
    let found = store
        .zip(selected)
        .and_then(|(store, selected)| store.last_usage_windows(selected.name).ok().flatten());
    match found {
        Some((at, windows)) => app.with_carried_windows(windows, at),
        None => app,
    }
}

/// The earlier sessions of `root`, and the `claude` CLI's own there where the
/// profile's environment, or this process's, says where it keeps them.
fn history_for(
    root: &Path,
    selected: Option<&niobe_config::Selected<'_>>,
) -> history::StoreHistory {
    history::StoreHistory::new(
        root,
        backend::transcripts(
            selected,
            root,
            std::env::var_os(niobe_bridge_claude::transcript::CONFIG_DIR_VAR),
            std::env::var_os("HOME"),
        ),
        niobe_tui::clock::Clock::system(),
    )
}

/// The images the operator attaches, where a relative path is `root`'s, as it
/// is the agent's.
/// The operator's own shell for the Terminal view, started in `root` and
/// its session told to `reaper`, or none where no pseudo-terminal is
/// opened.
fn console_for(root: &Path, reaper: Option<&reaper::Reaper>) -> Box<dyn niobe_tui::Console> {
    #[cfg(unix)]
    {
        Box::new(console::Pty::new(root, reaper.cloned()))
    }
    #[cfg(not(unix))]
    {
        let _ = (root, reaper);
        Box::new(niobe_tui::NoConsole::default())
    }
}

fn images_for(root: &Path) -> images::Clipboard {
    images::Clipboard::at(root, std::env::var_os("HOME").map(PathBuf::from))
}

/// The desktop a session at `root` runs on, able to report a bug with the
/// diagnostics `niobe doctor` gathers there: a session carried on, or opened
/// from the history dialog, is as much the operator's as a new one, and
/// Help › Report a bug is offered in each.
fn desktop_for(root: &Path) -> desktop::System {
    let root = root.to_path_buf();
    desktop::System::new()
        .reporting(move |stopped| doctor::block(&root, backend::claude_release_recorded, stopped))
}

/// The backend a session started and the operator's `!` commands beside it,
/// held so that they are let go of in the one order that leaves nothing
/// running however the process ends.
///
/// The backend first, as fields drop in the order they are declared: letting
/// go of it waits for the CLI to leave — asking a CLI busy with a turn to,
/// with SIGTERM, on which it ends the commands it runs in sessions of their
/// own — and then stops the CLI's process group, and the shell has handed
/// the terminal back by then, so a second SIGTERM or Ctrl+C in that wait
/// ends the process outright. What ends the CLI's group and its commands'
/// then is the reaper behind the commands, told of those groups, so it has
/// to outlive the wait: let go of first, it is killed as a session ending
/// by its own way out kills it, and the groups are left running.
///
/// The commands next: a CLI killed — by something else, or here past its
/// grace — has ended none of its commands, each in a group of its own that
/// the end of the CLI's does not reach, and letting go of the commands asks
/// every such group still occupied to end, and kills it after a short grace,
/// before the reaper goes with them.
struct Started {
    backend: backend::Attachment,
    commands: commands::Commands,
    /// Last, so that the files the wrapper writes to outlive every command
    /// the CLI was running as it was let go of.
    resources: sampler::Sampler,
}

impl Started {
    /// `backend`, with the `!` commands run at `root` beside it, and what
    /// reads the CPU, memory and disk its work takes through `files` —
    /// `measured` where the backend was started with every shell command
    /// measured as it ends.
    fn beside(
        root: &Path,
        mut backend: backend::Attachment,
        files: Option<sampler::Files>,
        measured: bool,
    ) -> Self {
        let commands = commands_for(root, &mut backend);
        // The groups the agent's commands lead go where the backend's own
        // do: to the commands, whose quit ends what is still in them, and
        // to the reaper, where there is one, which ends them if the session
        // is killed outright.
        let led = backend.take_led_groups();
        let resources = match backend.take_leaders() {
            Some(leaders) => {
                sampler::Sampler::start(root.to_path_buf(), leaders, led, files, measured)
            }
            None => sampler::Sampler::idle(files),
        };
        Self {
            backend,
            commands,
            resources,
        }
    }
}

/// Where a session's readings of what its agent's work takes go, made where
/// the config leaves `resources` on; `None` otherwise, and where they cannot
/// be made, which leaves the commands unmeasured and the agent untold.
fn resources_files(loaded: &config::Loaded) -> Option<sampler::Files> {
    if !loaded.config.resources() {
        return None;
    }
    sampler::Files::prepare(&std::env::temp_dir(), std::process::id())
}

/// What the CLI is started with to measure each shell command through
/// `files`: this binary as the wrapper, and the prefix Niobe's own
/// environment already names, which the wrapper keeps. `None` where the
/// binary's path is not known.
fn measure_through(files: &sampler::Files) -> Option<backend::Measure> {
    Some(backend::Measure {
        exe: std::env::current_exe().ok()?,
        records: files.records(),
        published: files.published(),
        before: std::env::var(measure::PREFIX_VAR).ok(),
    })
}

/// `app`, told what `backend` lets it do: send prompts where a backend is
/// listening, and sign the backend in again where it has a sign-in niobe can
/// run — and why the CLI runs without the repository's settings where they
/// were agreed to and it does.
fn attached_to(app: App, backend: &backend::Attachment) -> App {
    let app = match backend.gate_withheld() {
        Some(why) => app.with_notice("project settings left out", "", why),
        None => app,
    };
    let app = match backend.sign_in_shown() {
        Some(shown) => app.signs_in_with(shown),
        None => app,
    };
    match backend.attached() {
        true => app.attached(),
        false => app,
    }
}

/// The operator's `!` commands, run at `root` — where the agent runs, so a
/// path means the same thing to both — with a reaper told of their groups and
/// of the backend's.
///
/// A session whose reaper cannot be started still stops what it started on
/// every way out it is given, the backend's groups among them; only SIGKILL
/// gives it none.
fn commands_for(root: &Path, backend: &mut backend::Attachment) -> commands::Commands {
    let commands = match backend.take_sign_in() {
        Some(sign_in) => commands::Commands::at(root).signing_in_with(sign_in),
        None => commands::Commands::at(root),
    };
    // Reaped first, so that the reaper is told of the group the backend
    // leads already as the commands are given it.
    let commands = match reaper::Reaper::start() {
        Ok(reaper) => commands.reaped_by(reaper),
        Err(_) => commands,
    };
    match backend.take_process_groups() {
        Some(groups) => commands.reaping_the_backend(groups),
        None => commands,
    }
}

/// How `--resume` has the session's store: only to read it, where it prints
/// the session, or holding the session, to carry it on.
enum Taken {
    /// Read, and nothing held.
    Read(niobe_store::Store),
    /// Held by this recorder, which the shell goes on recording through.
    Held(Recorder),
}

/// Opens the shell on a recorded session and keeps recording into it. Without
/// a terminal, prints what the session folds to.
fn resume(
    session: SessionId,
    profile: Option<&str>,
    asked: &Asked,
) -> Result<Option<Target>, String> {
    let root = repo::root(&cwd()?);
    let Some((loaded, refused)) = consented(&root, asked)? else {
        return Ok(None);
    };
    let selected = loaded.select(profile)?;
    budget_fits(asked, selected.as_ref())?;
    let tap = backend::stream_tap(&root, std::env::var_os(backend::STREAM_DIR_VAR))?;
    let chosen = chosen_theme(asked, &loaded, &root)?;

    let started = Instant::now();
    // Without a terminal the session is only read and printed, so the store
    // is opened as a reader: one on a read-only mount still prints.
    let piped = !std::io::stdout().is_terminal();
    let opened = match piped {
        true => repo::read_existing_store(&root)?,
        false => repo::open_existing_store(&root)?,
    };
    let store = opened.ok_or_else(|| {
        format!(
            "no session {session}: nothing has been recorded in {}",
            root.display()
        )
    })?;
    if !store.has_session(session).map_err(|e| e.to_string())? {
        return Err(niobe_store::StoreError::NoSuchSession(session).to_string());
    }
    // A shell takes the session's hold before reading it, so that what it
    // folds is all the session holds — a niobe quitting it at this moment
    // writes its last events before it lets go — and what it appends follows
    // what it showed. A piped run only reads, and holds nothing.
    let taken = match piped {
        true => Taken::Read(store),
        false => Taken::Held(Recorder::resume(store, session).map_err(|e| e.to_string())?),
    };
    let stored = match &taken {
        Taken::Read(store) => store.events(session),
        Taken::Held(recorder) => recorder.events(),
    }
    .map_err(|e| e.to_string())?;
    // A conversation a clear opened is a session of its own in the store,
    // but it went on with what the session the clear was typed in still had
    // running, as the shell folded it live: that session is folded first, so
    // an agent's call that ends here has the start it had on screen.
    let carried = match stored.first() {
        Some(first) if matches!(first.event, Event::Cleared) => {
            let store = match &taken {
                Taken::Read(store) => store,
                Taken::Held(recorder) => recorder.store(),
            };
            overview::carried_into(store, session, first.at)?
        }
        Some(_) | None => Vec::new(),
    };
    let spent = Spent::of(
        usage_times(stored.iter().map(|s| (&s.event, Some(s.at)))),
        (!piped).then(today),
    );
    let mut app = say_untrusted(
        say_prices(
            spent,
            chosen.onto(
                App::new(repo::describe(&root))
                    .with_rules(loaded.config.allowed().clone())
                    .with_places(places(&loaded))
                    .with_depth(asked.depth)
                    .with_keymap(loaded.config.keys().clone())
                    .with_pictures(asked.pictures)
                    .with_alerts(alerts::alerts(
                        loaded.config.notify(),
                        asked.notification,
                        asked.progress,
                    )),
            ),
        ),
        &loaded,
        refused.as_deref(),
    );
    app = say_untold(
        app,
        loaded.config.hand_decisions(),
        program::found("logos").as_deref(),
    );
    if let Some(selected) = &selected {
        app = app.with_profile(config::named(*selected));
    }
    if let Some(budget) = asked.budget {
        app = app.with_budget(budget);
    }
    // At the times the store recorded, not at the time it was read: a session
    // resumed on Thursday did not happen on Thursday.
    let clock = niobe_tui::clock::Clock::system();
    app.extend_at(
        carried
            .iter()
            .chain(&stored)
            .map(|s| (&s.event, clock.at(s.at))),
    );
    // What the record says the plan's windows stood at is a reading from
    // when it was recorded, drawn dated until the backend reports again.
    app.resumed();
    let elapsed = started.elapsed();

    let recorder = match taken {
        Taken::Read(_) => {
            print_summary(
                &format!(
                    "session {session} · {} events · loaded and folded in {}",
                    stored.len(),
                    millis(elapsed)
                ),
                &app,
            );
            return Ok(None);
        }
        Taken::Held(recorder) => recorder,
    };
    keys_can_be_read()?;
    app = carry_windows(app, Some(recorder.store()), selected.as_ref());
    let recorded = app.session().meta().map(|meta| meta.profile.clone());
    let selected_name = selected.as_ref().map(|selected| selected.name);
    if let Some(said) = profile_changed(recorded.as_deref(), selected_name) {
        app = app.with_notice("another profile", "", &said);
    }
    // A record that stops in the middle of a turn is one whose process was
    // killed under it; the turn is closed where it stops, and the prompt the
    // operator is about to type opens a turn of its own.
    app.leave();

    // The recorded session says what the backend called it, which is the only
    // id that can hand its transcript back: Niobe's session id names the
    // recording, not the conversation.
    let continuing = app
        .session()
        .meta()
        .and_then(|meta| meta.backend_session.clone());
    // The recorded session also says how it was gating tool calls when it
    // stopped, and the backend is started that way: a session that came back
    // asking about everything it had been told to stop asking about would have
    // lost a decision the operator made.
    let saved = preferences::saved();
    let (model, effort) = saved_choices(&saved, selected.as_ref());
    let mode = gating(
        app.session().mode(),
        continuing.is_some(),
        saved.project_mode(&root),
    );
    // Before the backend starts, which inherits where they are.
    let files = resources_files(&loaded);
    let measure = files.as_ref().and_then(measure_through);
    let (launch, logos_file) = launched(loaded.config.decisions())?;
    let attempt = backend::attach(
        &root,
        selected.as_ref(),
        &backend::Attach {
            // `None` where the session never reached a turn, and the CLI
            // then starts a conversation of its own, asked what a new one is.
            resume: continuing,
            mode,
            budget_usd: asked.budget,
            tap: tap.clone(),
            trim: trim_for(&root, loaded.config.trim())?,
            launch: Some(launch),
            logos_file: logos_file.as_ref().map(|file| file.path().to_owned()),
            inherited: settings::inherited(),
            model: model.clone(),
            effort: effort.clone(),
            one_turn: false,
            measure: measure.clone(),
            ..asked_of_a_new_conversation(
                &loaded,
                asked,
                &root,
                selected.as_ref().map(|selected| selected.name),
                program::found("logos"),
            )
        },
        std::env::var_os(niobe_bridge_claude::transcript::CONFIG_DIR_VAR),
        std::env::var_os("HOME"),
    );
    let (backend, app) = attached_or_noticed(&loaded, attempt, app)?;
    let app = say_tap(app, tap.as_deref())
        .with_effort(effort)
        .started_in(mode.mode());
    let app = attached_to(app, &backend);
    // A command typed after `!` runs whether or not a backend does: it is the
    // operator's, not the agent's.
    let mut app = app.runs_commands().remembers();

    let mut journal = StoreJournal::open(recorder);
    journal.keep_taking_up(&mut app);
    let (mut rules, mut choices) = keepers(
        &root,
        loaded.untrusted.is_some(),
        selected.as_ref().map(|selected| selected.name),
    );
    let project_settings = running_on(&backend, &loaded);
    let mut started = Started::beside(&root, backend, files, measure.is_some());
    let mut watching = repo::watch(
        &root,
        began(stored.iter().map(|stored| stored.at)),
        loaded.config.pull_requests(),
        started.commands.reaper(),
    );
    let (recovered, taken) = recover::take(&root);
    let mut editor_files = files::Reader::at(root.clone()).holding(taken);
    let (mut teller, mut heard) = logos::start(&root, started.commands.reaper(), logos_file);
    // Before the loop borrows the commands; dropped before them, so the
    // shell's session is ended while their reaper still holds it.
    let mut own_shell = console_for(&root, started.commands.reaper());
    // Dropped before the commands too, ending an updater still running while
    // their reaper still holds it.
    let mut updating = update::start(loaded.config.auto_update(), started.commands.reaper());
    let mut commits = teller.commits();
    let ended = niobe_tui::run(
        app.recovering(recovered),
        niobe_tui::Around {
            journal: &mut logos::Telling::new(&mut journal, &mut teller),
            backend: started.backend.bridge(),
            rules: &mut rules,
            preferences: &mut choices,
            watch: &mut logos::Noticing::new(&mut watching, &mut commits),
            resources: &mut started.resources,
            shell: &mut started.commands,
            images: &mut images_for(&root),
            desktop: &mut desktop_for(&root),
            history: &mut history_for(&root, selected.as_ref()),
            memory: &mut memory::Files::at(
                root.clone(),
                selected.as_ref().map(|selected| selected.profile.clone()),
                project_settings,
            ),
            overview: &mut overview::Page::at(root.clone()),
            files: &mut editor_files,
            logos: &mut heard,
            console: &mut *own_shell,
            updates: &mut updating,
        },
    );
    let ended = keepers_settled(ended, rules, choices, editor_files.unkept())?;
    let next = match ended {
        Ended::TerminalGone => return Ok(None),
        Ended::Quit => None,
        Ended::Open(target) => Some(target),
    };
    say_unsaved(&journal.finish());
    Ok(next)
}

/// When a session began, from the times its events are dated by: the
/// earliest of them, since an event is dated by when it happened, which need
/// not follow the order it was recorded in; now, for a session with none.
/// What the Changes pane lists the session's commits from.
fn began(times: impl IntoIterator<Item = SystemTime>) -> SystemTime {
    times.into_iter().min().unwrap_or_else(SystemTime::now)
}

/// Says how many of a session's last events the store refused after the
/// shell had closed, which the shell could no longer put on screen: a resumed
/// session will not show them, and the operator is owed knowing that.
fn say_unsaved(finished: &journal::Finished) {
    if finished.unsaved == 0 {
        return;
    }
    let events = if finished.unsaved == 1 {
        "event"
    } else {
        "events"
    };
    say!(
        "the session store did not save the last {} {events}: {}",
        finished.unsaved,
        finished
            .error
            .as_deref()
            .unwrap_or("the session store stopped")
    );
}

/// What keeps the standing answers and the choices a session at `root`
/// makes under `profile`, each on a thread of its own so the shell never waits
/// on a lock or the disk: the repository's config, which the load withheld
/// where `withheld` says, and the user's `choices.toml`.
fn keepers(
    root: &Path,
    withheld: bool,
    profile: Option<&str>,
) -> (rules::Background, preferences::Background) {
    (
        rules::Background::start(ConfigRules::at(root).withheld(withheld)),
        preferences::Background::start(preferences::ChoicesFile::for_session(root, profile)),
    )
}

/// How the shell ended, once the standing answers and choices it handed over
/// are written or a short while ([`writer::AT_QUIT`]) has passed, on every
/// way out: the process ending first would end a write still under way, and
/// a hangup or a loop that failed is as much the end of a session as a quit.
///
/// Each that was not kept, or may not have been — which the shell closed too
/// soon to say — and each file of `edits`, whose unsaved edits the Editor
/// handed over and could not be kept, is said where there is a terminal to
/// say it on, and not
/// where it hung up: the line would go to the terminal that has gone.
fn keepers_settled(
    ended: io::Result<Ended>,
    rules: rules::Background,
    choices: preferences::Background,
    edits: Vec<recover::Unkept>,
) -> Result<Ended, String> {
    let deadline = Instant::now()
        .checked_add(writer::AT_QUIT)
        .unwrap_or_else(Instant::now);
    let rules = rules.finish(deadline);
    let choices = choices.finish(deadline);
    match &ended {
        Ok(Ended::TerminalGone) => {}
        Ok(Ended::Quit | Ended::Open(_)) | Err(_) => {
            say_rules_unkept(rules);
            say_choices_unkept(choices);
            say_edits_unkept(edits);
        }
    }
    ended.map_err(|error| error.to_string())
}

/// Says each file of `unkept` whose unsaved edits do not reach the next
/// session, with why.
fn say_edits_unkept(unkept: Vec<recover::Unkept>) {
    for recover::Unkept { path, why } in unkept {
        say!("the unsaved edits to {path} were not kept for the next session: {why}");
    }
}

/// Says each rule of `kept` that does not reach the next session, and how
/// many of them, `unwritten`, were still being written.
fn say_rules_unkept((kept, unwritten): (Vec<(niobe_core::permission::Rule, Kept)>, usize)) {
    for (rule, kept) in kept {
        match kept {
            Ok(Reach::NextSession) => {}
            Ok(Reach::UntilTrusted) => say!(
                "the rule {rule} was kept in the repository's config, which is not trusted: \
                 the next session does not use it until you trust it with `niobe trust`"
            ),
            Ok(Reach::TrustNotRecorded(why)) => say!(
                "the rule {rule} was kept in the repository's config, but the trust record could \
                 not be updated, so the next session asks about the repository's config again: \
                 {why}"
            ),
            Err(why) => say!(
                "the rule {rule} was not written to the config, so its prompt comes back next \
                 session: {why}"
            ),
        }
    }
    if unwritten > 0 {
        let answers = if unwritten == 1 {
            "answer was"
        } else {
            "answers were"
        };
        say!(
            "{unwritten} standing {answers} still being written to the config as the session \
             ended, and may not have been"
        );
    }
}

/// Says each choice of `failed` that was not saved, with why, and how many
/// more, `unwritten`, were still being saved.
fn say_choices_unkept((failed, unwritten): (Vec<(Preference, PreferencesError)>, usize)) {
    for (preference, why) in failed {
        say!(
            "the {} was not saved, so the next session opens without it: {why}",
            preference.described()
        );
    }
    if unwritten > 0 {
        let choices = if unwritten == 1 {
            "choice was"
        } else {
            "choices were"
        };
        say!("{unwritten} {choices} still being saved as the session ended, and may not have been");
    }
}

/// The time each of `events` read from a transcript is dated by: the time
/// its record was written, so that `niobe --resume` shows the session when it
/// happened rather than when it was imported.
///
/// An event the transcript gave no time — the CLI's bookkeeping records, such
/// as the `cost-state` whose usage closes a process, and what the reader says
/// itself — is dated at the last recorded time before it, or where none comes
/// before it, the first after it: beside the records it was read among, which
/// keeps the times in the transcript's order. A transcript that records no
/// time at all leaves every event undated.
///
/// The import folds at these times as well as storing them, so what it shows
/// is what the stored session shows once resumed: one undated usage record
/// leaves the whole session's tokens unpriced, and an import that read the
/// `cost-state` undated billed a session its stored copy priced.
fn read_at(events: &[(Event, Option<SystemTime>)]) -> Vec<Option<SystemTime>> {
    let mut last = events.iter().find_map(|(_, at)| *at);
    events
        .iter()
        .map(|(_, at)| {
            if at.is_some() {
                last = *at;
            }
            last
        })
        .collect()
}

/// The time each of `events` is stored at: [`read_at`]'s, and `now` where the
/// transcript records no time at all, since the store dates every event.
fn stored_at(events: &[(Event, Option<SystemTime>)], now: SystemTime) -> Vec<SystemTime> {
    read_at(events)
        .into_iter()
        .map(|at| at.unwrap_or(now))
        .collect()
}

/// Opens the shell on a session the `claude` CLI recorded, reading its history
/// into a session of Niobe's own and asking the CLI to carry the conversation
/// on. Without a terminal, prints what the transcript folds to.
///
/// Nothing is written back to the CLI's own store. What is read becomes a
/// Niobe session like any other, so from here on `niobe --resume <number>`
/// continues it and every total on screen is a fold over the same events.
fn import(session: &str, profile: Option<&str>, asked: &Asked) -> Result<Option<Target>, String> {
    let root = repo::root(&cwd()?);
    // A conversation some Niobe session already carries is continued there:
    // reading it in again would list one conversation twice, with only one of
    // the two being added to.
    if let Some(carried) = carried_conversation(&root, session) {
        return resume(carried, profile, asked);
    }
    let Some((loaded, refused)) = consented(&root, asked)? else {
        return Ok(None);
    };
    let selected = loaded.select(profile)?;
    budget_fits(asked, selected.as_ref())?;
    let tap = backend::stream_tap(&root, std::env::var_os(backend::STREAM_DIR_VAR))?;
    let chosen = chosen_theme(asked, &loaded, &root)?;

    let started = Instant::now();
    let events = backend::history(
        selected.as_ref(),
        &root,
        session,
        std::env::var_os(niobe_bridge_claude::transcript::CONFIG_DIR_VAR),
        std::env::var_os("HOME"),
    )?;
    let piped = !std::io::stdout().is_terminal();
    // A piped run stores nothing, so what it shows is dated by the transcript
    // alone; one carried on is stored, and shown at the times it is stored at.
    let times: Vec<Option<SystemTime>> = match piped {
        true => read_at(&events),
        false => stored_at(&events, SystemTime::now())
            .into_iter()
            .map(Some)
            .collect(),
    };
    let spent = Spent::of(
        usage_times(
            events
                .iter()
                .map(|(event, _)| event)
                .zip(times.iter().copied()),
        ),
        (!piped).then(today),
    );
    let mut app = say_untrusted(
        say_prices(
            spent,
            chosen.onto(
                App::new(repo::describe(&root))
                    .with_rules(loaded.config.allowed().clone())
                    .with_places(places(&loaded))
                    .with_depth(asked.depth)
                    .with_keymap(loaded.config.keys().clone())
                    .with_pictures(asked.pictures)
                    .with_alerts(alerts::alerts(
                        loaded.config.notify(),
                        asked.notification,
                        asked.progress,
                    )),
            ),
        ),
        &loaded,
        refused.as_deref(),
    );
    app = say_untold(
        app,
        loaded.config.hand_decisions(),
        program::found("logos").as_deref(),
    );
    if let Some(selected) = &selected {
        app = app.with_profile(config::named(*selected));
    }
    if let Some(budget) = asked.budget {
        app = app.with_budget(budget);
    }
    // At the times the CLI recorded, as a stored session is resumed at the
    // times the store recorded: an entry the transcript gives no time is
    // shown beside the records it was read among, as it is stored, and a
    // piped look at a transcript that records no time shows none rather
    // than the moment it was read.
    let clock = niobe_tui::clock::Clock::system();
    app.reading_back(|app| {
        for ((event, _), at) in events.iter().zip(&times) {
            match at {
                Some(at) => app.apply_at(event, clock.at(*at)),
                None => app.apply(event),
            }
        }
    });
    // Read back from the CLI's record as a resumed session is from the
    // store's: any plan windows it holds are a reading from when they were
    // recorded, and are dated.
    app.resumed();
    let elapsed = started.elapsed();

    if piped {
        print_summary(
            &format!(
                "claude session {session} · {} events · read and folded in {}",
                events.len(),
                millis(elapsed)
            ),
            &app,
        );
        return Ok(None);
    }
    keys_can_be_read()?;

    let (model, effort) = saved_choices(&preferences::saved(), selected.as_ref());
    let mode = gating(app.session().mode(), true, None);
    // Before the backend starts, which inherits where they are.
    let files = resources_files(&loaded);
    let measure = files.as_ref().and_then(measure_through);
    let (launch, logos_file) = launched(loaded.config.decisions())?;
    let attempt = backend::attach(
        &root,
        selected.as_ref(),
        &backend::Attach {
            // The CLI's own id, which is the only thing that can hand the
            // conversation back.
            resume: Some(session.to_owned()),
            mode,
            budget_usd: asked.budget,
            tap: tap.clone(),
            trim: trim_for(&root, loaded.config.trim())?,
            launch: Some(launch),
            logos_file: logos_file.as_ref().map(|file| file.path().to_owned()),
            inherited: settings::inherited(),
            model: model.clone(),
            effort: effort.clone(),
            one_turn: false,
            measure: measure.clone(),
            ..asked_of_a_new_conversation(
                &loaded,
                asked,
                &root,
                selected.as_ref().map(|selected| selected.name),
                program::found("logos"),
            )
        },
        std::env::var_os(niobe_bridge_claude::transcript::CONFIG_DIR_VAR),
        std::env::var_os("HOME"),
    );
    let (backend, app) = attached_or_noticed(&loaded, attempt, app)?;
    let mut app = say_tap(app, tap.as_deref())
        .with_effort(effort)
        .started_in(mode.mode());

    // Recorded only once there is a terminal to continue it on and a backend
    // started to continue it with: a piped run is a look at the transcript,
    // and a resume that failed is one nobody carried on — recorded, either
    // would put a conversation in the list, and each retry another copy.
    let store = repo::open_or_create_store(&root)?;
    app = carry_windows(app, Some(&store), selected.as_ref());
    let mut recorder = Recorder::new(store);
    recorder
        .record_all_at(
            events
                .iter()
                .zip(&times)
                .map(|((event, _), at)| (event, at.unwrap_or_else(SystemTime::now))),
        )
        .map_err(|e| e.to_string())?;
    // A transcript can stop in the middle of a turn — the CLI was quit or
    // killed under it — and the turn is closed there, as a resumed one is.
    app.leave();
    let app = attached_to(app, &backend);
    // A command typed after `!` runs whether or not a backend does: it is the
    // operator's, not the agent's.
    let mut app = app.runs_commands().remembers();

    // The session the CLI's id is carried in from here on, which is the one
    // `niobe --resume <id>` reaches: a `/clear` moves the journal on to a
    // session of its own, and the transcript did not go into that one.
    let imported = recorder.session();
    let mut journal = StoreJournal::open(recorder);
    journal.keep_taking_up(&mut app);
    let (mut rules, mut choices) = keepers(
        &root,
        loaded.untrusted.is_some(),
        selected.as_ref().map(|selected| selected.name),
    );
    let project_settings = running_on(&backend, &loaded);
    let mut started = Started::beside(&root, backend, files, measure.is_some());
    let mut watching = repo::watch(
        &root,
        began(times.iter().flatten().copied()),
        loaded.config.pull_requests(),
        started.commands.reaper(),
    );
    let (recovered, taken) = recover::take(&root);
    let mut editor_files = files::Reader::at(root.clone()).holding(taken);
    let (mut teller, mut heard) = logos::start(&root, started.commands.reaper(), logos_file);
    // Before the loop borrows the commands; dropped before them, so the
    // shell's session is ended while their reaper still holds it.
    let mut own_shell = console_for(&root, started.commands.reaper());
    // Dropped before the commands too, ending an updater still running while
    // their reaper still holds it.
    let mut updating = update::start(loaded.config.auto_update(), started.commands.reaper());
    let mut commits = teller.commits();
    let ended = niobe_tui::run(
        app.recovering(recovered),
        niobe_tui::Around {
            journal: &mut logos::Telling::new(&mut journal, &mut teller),
            backend: started.backend.bridge(),
            rules: &mut rules,
            preferences: &mut choices,
            watch: &mut logos::Noticing::new(&mut watching, &mut commits),
            resources: &mut started.resources,
            shell: &mut started.commands,
            images: &mut images_for(&root),
            desktop: &mut desktop_for(&root),
            history: &mut history_for(&root, selected.as_ref()),
            memory: &mut memory::Files::at(
                root.clone(),
                selected.as_ref().map(|selected| selected.profile.clone()),
                project_settings,
            ),
            overview: &mut overview::Page::at(root.clone()),
            files: &mut editor_files,
            logos: &mut heard,
            console: &mut *own_shell,
            updates: &mut updating,
        },
    );
    let ended = keepers_settled(ended, rules, choices, editor_files.unkept())?;

    let next = match ended {
        Ended::TerminalGone => return Ok(None),
        Ended::Quit => None,
        Ended::Open(target) => Some(target),
    };
    let finished = journal.finish();
    say_unsaved(&finished);
    let newest = finished.session;
    if let Some(recorded) = imported.or(newest) {
        say!(
            "claude session {session} is niobe session {recorded} in {} — \
             `niobe --resume {recorded}` continues it",
            repo::store_path(&root).display()
        );
        if let Some(cleared) = newest.filter(|newest| *newest != recorded) {
            say!(
                "the conversation started over in session {cleared} — \
                 `niobe --resume {cleared}` continues that one"
            );
        }
    }
    Ok(next)
}

/// Prints the sessions this repository can carry on, newest first: the ones
/// Niobe recorded, and the ones the `claude` CLI recorded for itself.
///
/// The config is read because a profile can point the CLI at another
/// configuration directory, which is where its own sessions would then be —
/// but a config that cannot be read does not stop the list. What a repository
/// can be carried on with is the one question that has to have an answer while
/// the config is being fixed, and where the CLI keeps its sessions is then read
/// from this process's own environment alone.
/// Every session niobe recorded in this repository, folded, as one Markdown
/// page on standard output.
/// `niobe -p`: one turn under the selected profile with no terminal, its
/// reply on standard output — or with `--json` its outcome, reply and spend —
/// and what the operator is owed knowing on standard error, so that a reply
/// piped on stays the reply.
///
/// A repository's config nobody trusted cannot be agreed to here, since
/// nobody is at the terminal: what only a trusted file may set stays out, as
/// it does in the shell until the operator says otherwise, and the run says
/// so.
fn print_turn(
    prompt: &str,
    json: bool,
    profile: Option<&str>,
    allow: &[Rule],
    asked: &Asked,
) -> Result<u8, String> {
    let root = repo::root(&cwd()?);
    let loaded = config::load(&root)?;
    let selected = loaded.select(profile)?;
    budget_fits(asked, selected.as_ref())?;
    repo::store_stays_inside(&root)?;
    if loaded.untrusted.is_some() {
        note(
            "this repository's config is not trusted, so what only a trusted file may set is \
             left out; `niobe trust` shows it",
        );
    }
    if loaded.withholds_project_settings() {
        note(&withheld(&loaded));
    }
    if loaded.config.hand_decisions() && program::found("logos").is_none() {
        note(UNTOLD);
    }
    let tap = backend::stream_tap(&root, std::env::var_os(backend::STREAM_DIR_VAR))?;
    let terse = asked.terse.unwrap_or(loaded.config.terse());
    let (launch, logos_file) = launched(false)?;
    let backend = backend::attach(
        &root,
        selected.as_ref(),
        &backend::Attach {
            budget_usd: asked.budget,
            // Not titled: a title is one more request to the model, billed on
            // every run of a job, and it answers after the turn this run ends
            // on. The history shows the session by its prompt instead.
            title: false,
            terse,
            // Not asked: a run with no shell has no pane to list them in,
            // and the words would be spent on every run of a job.
            decisions: false,
            // Every question the agent puts is refused, and nobody reads a
            // question it asks in its reply before the run ends.
            unattended: true,
            tap,
            trim: trim_for(&root, loaded.config.trim())?,
            hand_decisions: logos::telling(loaded.config.hand_decisions(), program::found("logos")),
            launch: Some(launch),
            logos_file: logos_file.as_ref().map(|file| file.path().to_owned()),
            inherited: settings::inherited(),
            // A CLI stopped while the run waits on work it left in the
            // background takes that work with it, and no prompt follows to
            // start it again: its end is the run's.
            one_turn: true,
            project_settings: !loaded.withholds_project_settings(),
            scheduled_tasks: loaded.config.scheduled_tasks(),
            ..backend::Attach::default()
        },
        std::env::var_os(niobe_bridge_claude::transcript::CONFIG_DIR_VAR),
        std::env::var_os("HOME"),
    )?;
    if let Some(why) = backend.gate_withheld() {
        note(why);
    }
    if !backend.attached() {
        return Err(
            "the selected profile runs no backend niobe can start yet, so the prompt has \
             nowhere to go; `niobe profiles` lists them"
                .to_owned(),
        );
    }

    let mut allowed = loaded.config.allowed().clone();
    for rule in allow {
        allowed.insert(rule.clone());
    }
    // No `!` command runs here, but the reaper behind the commands is what
    // ends the CLI's process group when this run is ended by a signal it
    // never answers — a CI job's timeout, or `niobe bench` at a task's
    // deadline — so that what the agent started is not left running with
    // nobody to see it. Each pause lets go of a group the CLI left empty.
    let mut started = Started::beside(&root, backend, None, false);
    // Caught from here, so that a CI job's timeout or Ctrl+C stops the turn
    // and the run still records, prints and reports it; see `signals`.
    let signals = signals::Signals::watch()
        .map_err(|error| format!("the signals that stop a run could not be caught: {error}"))?;
    let mut journal = StoreJournal::pending(root.clone());
    let turn = headless::run(
        started.backend.bridge(),
        &mut journal,
        &allowed,
        prompt,
        asked.budget,
        &mut || {
            let _ = niobe_tui::shell::Shell::drain(&mut started.commands);
            std::thread::sleep(Duration::from_millis(10));
        },
        &mut || {
            signals
                .received()
                .map(|signal| format!("{} asked the run to stop", signal.name()))
        },
    );
    // The backend is ended before the journal is closed, so that nothing it
    // says while going is written into a session the store has finished; the
    // reaper is let go of after it, as `Started` holds them.
    drop(started);
    let finished = journal.finish();
    if finished.unsaved > 0 {
        note(&format!(
            "the session store did not save {} of the turn's events: {}",
            finished.unsaved,
            finished
                .error
                .as_deref()
                .unwrap_or("the session store stopped")
        ));
    }

    let session = finished.session.map(SessionId::get);
    match json {
        true => say!("{}", printable::json(&print_json(&turn, session, terse))),
        false if !turn.reply.is_empty() => say!("{}", turn.reply),
        false => {}
    }
    if let Some(session) = session {
        note(&format!(
            "session {session} saved — `niobe --resume {session}` continues it"
        ));
    }
    if let Some(left) = turn.left_running() {
        note(&left);
    }
    match &turn.outcome {
        headless::Outcome::Finished => Ok(0),
        headless::Outcome::Budget(why) => {
            note(&format!("the turn stopped on its budget: {why}"));
            Ok(headless::BUDGET_STOPPED)
        }
        headless::Outcome::Failed(why) => Err(format!("the turn failed: {why}")),
        headless::Outcome::Stopped(why) => {
            note(&format!("the turn was stopped before it ended: {why}"));
            let signal = signals.received().unwrap_or(signals::Stopping::Terminated);
            signals::end_by(signal);
            Ok(signal.status())
        }
    }
}

/// A headless turn in the shape `schema/print.schema.json` publishes.
fn print_json(turn: &headless::Turn, session: Option<i64>, terse: bool) -> serde_json::Value {
    let mut fields = serde_json::Map::from_iter([
        (
            "schema_version".to_owned(),
            serde_json::json!(headless::SCHEMA_VERSION),
        ),
        ("outcome".to_owned(), serde_json::json!(turn.outcome.name())),
        (
            "reason".to_owned(),
            serde_json::json!(turn.outcome.reason()),
        ),
        ("reply".to_owned(), serde_json::json!(turn.reply)),
        ("session".to_owned(), serde_json::json!(session)),
        ("terse".to_owned(), serde_json::json!(terse)),
        (
            "started_at".to_owned(),
            serde_json::json!(cost::rfc3339(turn.started_at)),
        ),
    ]);
    fields.extend(cost::figures(&turn.state));
    let windows = turn.state.usage_windows().map(|windows| {
        serde_json::json!({
            "five_hour": windows.five_hour.map(|window| window.utilization),
            "seven_day": windows.seven_day.map(|window| window.utilization),
        })
    });
    fields.insert("windows".to_owned(), serde_json::json!(windows));
    serde_json::Value::Object(fields)
}

fn on_off(on: bool) -> &'static str {
    match on {
        true => "on",
        false => "off",
    }
}

/// `niobe bench`: every task of the suite at `suite` run as its own `niobe -p`
/// under the profile and budget this run was given, then the results.
///
/// It exits 0 once the suite has run, whatever passed: a bench measures, and
/// a pass rate is a figure to compare rather than a verdict to stop a job on.
fn run_bench(
    suite: &Path,
    json: bool,
    timeout: Option<Duration>,
    ab: Option<bench::Technique>,
    profile: Option<&str>,
    allow: &[Rule],
    asked: &Asked,
) -> Result<u8, String> {
    let tasks = bench::tasks(suite)?;
    bench_runs_turns(profile, asked)?;
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot find the niobe binary to run each task with: {e}"))?;
    let timeout = timeout.unwrap_or(bench::TURN_TIMEOUT);
    let mut flags = Vec::new();
    if let Some(profile) = profile {
        flags.extend(["--profile".to_owned(), profile.to_owned()]);
    }
    if let Some(budget) = asked.budget {
        flags.extend(["--budget".to_owned(), budget.to_string()]);
    }
    for rule in allow {
        flags.extend(["--allow".to_owned(), rule.to_string()]);
    }
    if let Some(terse) = asked.terse {
        if let Some(technique) = ab {
            return Err(format!(
                "`--ab {}` runs the suite with it off and then on; leave `{}` out",
                technique.name(),
                technique.flag()
            ));
        }
        flags.extend(["--terse".to_owned(), on_off(terse).to_owned()]);
    }
    let name = suite
        .canonicalize()
        .ok()
        .and_then(|dir| {
            dir.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| suite.display().to_string());
    // Caught, so that a job's timeout or Ctrl+C ends the task's turn running
    // then, and the CLI under it, rather than leave them running with no
    // deadline once the bench is gone; see `bench::run`.
    let signals = signals::Signals::watch()
        .map_err(|error| format!("the signals that stop a bench could not be caught: {error}"))?;
    let stopped = || signals.received();

    let Some(technique) = ab else {
        let started_at = SystemTime::now();
        let ran = match run_suite(&exe, &tasks, &flags, timeout, "", &stopped) {
            Ok(ran) => ran,
            Err(status) => return Ok(status),
        };
        match json {
            true => say!(
                "{}",
                printable::json(&bench::document(&name, started_at, &ran, timeout))
            ),
            false => {
                for line in bench::table(&ran, timeout) {
                    say!("{line}");
                }
            }
        }
        return Ok(0);
    };
    let side = |on: bool| {
        let mut flags = flags.clone();
        flags.extend([technique.flag().to_owned(), on_off(on).to_owned()]);
        flags
    };
    let started_without = SystemTime::now();
    let without = match run_suite(&exe, &tasks, &side(false), timeout, "without-", &stopped) {
        Ok(ran) => ran,
        Err(status) => return Ok(status),
    };
    let started_with = SystemTime::now();
    let with = match run_suite(&exe, &tasks, &side(true), timeout, "with-", &stopped) {
        Ok(ran) => ran,
        Err(status) => return Ok(status),
    };
    match json {
        true => say!(
            "{}",
            printable::json(&bench::ab_document(
                technique,
                bench::document(&name, started_without, &without, timeout),
                bench::document(&name, started_with, &with, timeout),
            ))
        ),
        false => {
            for line in bench::ab_table(technique, &without, &with, timeout) {
                say!("{line}");
            }
        }
    }
    Ok(0)
}

/// Refuses a bench whose turns could not run: one under a profile nobody
/// defined, one whose backend niobe cannot start, or one given a `--budget`
/// on a profile billed as a plan.
///
/// Each task's `niobe -p` would refuse it the same way, and the suite would
/// then report every task failed — a pass rate of nothing, read as the
/// agent's. The profile is selected from the user's config alone, which is
/// the config each turn runs under in its copy outside any repository.
fn bench_runs_turns(profile: Option<&str>, asked: &Asked) -> Result<(), String> {
    let config = config::load_user()?;
    let selected = config.select(profile).map_err(|e| e.to_string())?;
    budget_fits(asked, selected.as_ref())?;
    match selected {
        Some(selected) if backend::starts(selected.profile.backend()) => Ok(()),
        Some(selected) => Err(format!(
            "the profile `{}` runs the {} backend, which niobe cannot start yet, so no task's \
             turn would run; `niobe profiles` lists the profiles",
            selected.name,
            selected.profile.backend()
        )),
        None => Err(
            "no profile is selected, so no task's turn would run; name one with `--profile`"
                .to_owned(),
        ),
    }
}

/// Every task of a suite, run in turn with `flags`, each saying on standard
/// error which it is as it starts.
///
/// A signal that stops the bench stops it at the task running then: where
/// that task's copy is kept is said, and the bench ends by that signal, as it
/// would have uncaught, with no results printed.
fn run_suite(
    exe: &Path,
    tasks: &[bench::Task],
    flags: &[String],
    timeout: Duration,
    side: &str,
    stopped: bench::Stopped,
) -> Result<Vec<bench::Ran>, u8> {
    let mut ran = Vec::with_capacity(tasks.len());
    for (number, task) in tasks.iter().enumerate() {
        note(&format!(
            "task {} of {}: {side}{}",
            number + 1,
            tasks.len(),
            task.name
        ));
        let task = bench::run(exe, task, flags, timeout, side, stopped);
        if let Some(signal) = stopped() {
            let kept = task
                .kept
                .as_ref()
                .map(|kept| format!("; its copy is kept at {}", kept.display()))
                .unwrap_or_default();
            note(&format!(
                "{} stopped the bench at {side}{}{kept}",
                signal.name(),
                task.name
            ));
            signals::end_by(signal);
            return Err(signal.status());
        }
        ran.push(task);
    }
    Ok(ran)
}

/// Says something the operator is owed knowing on standard error, where a
/// headless run's notes go so as not to land in the reply it prints. A note
/// that cannot be written is let go: the outcome is in the exit status.
fn note(text: &str) {
    let _ = writeln!(io::stderr(), "niobe: {}", printable::printable(text));
}

fn print_overview(narrowing: args::Narrowing) -> Result<(), String> {
    let root = repo::root(&cwd()?);
    let folded = overview::narrowed(overview::read(&root)?, narrowing);
    let uncommitted = repo::uncommitted(&root);
    for line in overview::markdown(
        &repo::describe(&root).name,
        &folded,
        narrowing,
        uncommitted.as_deref(),
    ) {
        say!("{line}");
    }
    Ok(())
}

fn print_cost(narrowing: args::Narrowing, format: cost::Format) -> Result<(), String> {
    let root = repo::root(&cwd()?);
    let folded = overview::narrowed(overview::read(&root)?, narrowing);
    for line in cost::lines(&repo::describe(&root).name, &folded, narrowing, format) {
        say!("{line}");
    }
    Ok(())
}

fn list_sessions() -> Result<(), String> {
    let root = repo::root(&cwd()?);
    let loaded = config::load(&root).ok();
    let selected = loaded
        .as_ref()
        .and_then(|loaded| loaded.select(None).ok().flatten());

    let (recorded, carried) = match repo::read_existing_store(&root)? {
        Some(store) => (
            store.sessions().map_err(|e| e.to_string())?,
            store.conversations().map_err(|e| e.to_string())?,
        ),
        None => (Vec::new(), Vec::new()),
    };
    // The CLI's sessions are listed where they can be read; where they
    // cannot, that is said under niobe's own rather than hiding them. A
    // conversation a niobe session carries is listed once, as that session:
    // its id opens that session rather than reading it in again.
    let (imported, unread) = match backend::recorded(
        selected.as_ref(),
        &root,
        std::env::var_os(niobe_bridge_claude::transcript::CONFIG_DIR_VAR),
        std::env::var_os("HOME"),
    ) {
        Ok(imported) => (
            imported
                .into_iter()
                .filter(|session| !carried.iter().any(|(_, id)| *id == session.id))
                .collect::<Vec<_>>(),
            None,
        ),
        Err(error) => (Vec::new(), Some(error)),
    };

    if recorded.is_empty() && imported.is_empty() {
        say!("no sessions recorded in {}", root.display());
        if let Some(error) = unread {
            say!("{error}");
        }
        return Ok(());
    }
    let mut lines = match recorded.is_empty() {
        true => vec![format!("nothing recorded by niobe in {}", root.display())],
        false => sessions::table(&recorded),
    };
    if !imported.is_empty() {
        lines.push(String::new());
        lines.extend(sessions::recorded(&imported));
    }
    if let Some(error) = unread {
        lines.push(String::new());
        lines.push(error);
    }
    for line in lines {
        say!("{line}");
    }
    Ok(())
}

/// What the shell opens on when the operator chose to open it without
/// trusting this repository's config.
///
/// Said in the transcript rather than printed: the shell draws on the
/// alternate screen, and a line printed before it takes the terminal is gone
/// before anyone reads it. Said at all because a session running without the
/// environment its profile names is a session whose behaviour has no other
/// explanation on screen.
const UNTRUSTED: &str = "\
Opened without what it sets that needs your trust. The next session asks \
again, and `niobe trust` shows what it sets, values included, and asks too.";

/// What is said where the `claude` CLI was started without the settings the
/// repository holds for it, since nobody trusted them: what goes with them
/// is more than their hooks, and a session missing the project's
/// instructions has no other explanation on screen.
const PROJECT_WITHHELD: &str = "\
The claude CLI was started without this repository's settings for it (.claude/settings.json, \
.claude/settings.local.json, .mcp.json): none of its hooks, MCP servers, environment, permission \
rules, CLAUDE.md, skills, agents or commands are in force. Its scheduler was started off too \
(CLAUDE_CODE_DISABLE_CRON=1).";

/// What a session began on: whether under a repository config trusted as
/// it stood, the profile it runs, and what it read of the repository then.
#[derive(Debug, Clone)]
struct Began {
    trusted: bool,
    profile: Option<String>,
    snapshot: config::Snapshot,
}

impl Began {
    /// What a session under `loaded` and `profile` begins on.
    fn under(loaded: &config::Loaded, profile: Option<&str>) -> Self {
        Self {
            trusted: loaded.untrusted.is_none(),
            profile: profile.map(str::to_owned),
            snapshot: loaded.snapshot.clone(),
        }
    }

    /// The repository profile it runs on what that profile names of, where
    /// it does: only one in force with all it set, its config trusted.
    fn repository_profile(&self) -> Option<&str> {
        self.profile
            .as_deref()
            .filter(|profile| self.trusted && self.snapshot.defines(profile))
    }
}

/// What a `claude` CLI started again mid-session, or the backend's sign-in,
/// may do under the config read again, `now`, in a session that `began`:
/// both run on what the session began with, so it is that, and not whether
/// the repository is trusted now, that is compared ([`config::Snapshot::changed`]).
///
/// One on a repository profile, trusted, ran on what that profile names —
/// its settings file, a plugin directory, an MCP config — and nothing is
/// started once any of it, or the config it is defined in, differs from
/// what it began on, or the config cannot be read to say. Any other session
/// ran on nothing of the repository's but the CLI's own settings, and is
/// kept off those once they differ, or cannot be read.
fn since_the_start(began: &Began, now: Result<config::Loaded, String>) -> backend::Rechecked {
    let profile = began.repository_profile();
    let now = match now {
        Ok(now) => now,
        Err(error) if profile.is_some() => {
            return backend::Rechecked::Refuse(format!(
                "this repository's config could not be read to tell whether what the session \
                 runs on is what was trusted when it began: {error}. Until it can, no claude \
                 CLI is started on it"
            ));
        }
        Err(error) => {
            return backend::Rechecked::Withhold(format!(
                "The claude CLI stopped and was started again, and whether this repository's \
                 settings for it are what the session began on could not be read: {error}. \
                 {PROJECT_WITHHELD}"
            ));
        }
    };
    match began.snapshot.changed(&now.snapshot, profile) {
        config::Changed::Nothing => backend::Rechecked::Go,
        config::Changed::CliSettings => {
            backend::Rechecked::Withhold(format!("{CHANGED_SINCE_TRUSTED} {}", withheld(&now)))
        }
        config::Changed::Profile => backend::Rechecked::Refuse(CONFIG_CHANGED.to_owned()),
    }
}

/// Why nothing is started on the config a session began under, once what
/// its profile names changed.
const CONFIG_CHANGED: &str = "a file this session's profile runs on — a settings file, a \
plugin, an MCP config — is not what was trusted when the session began: a pull, a checkout or \
an edit has changed it since. This session starts no claude CLI on it while it differs; a new \
session asks about it as it stands now where it needs asking, and `niobe trust` shows it";

/// What is said where the `claude` CLI is started again mid-session without
/// the repository's own settings that the session began on, before what
/// [`withheld`] says of any session started without them.
const CHANGED_SINCE_TRUSTED: &str = "\
The claude CLI stopped and was started again, and this repository's settings for it are not \
what the session began on: a pull, a checkout or an edit has changed them since. `niobe trust` \
shows them and asks, as the next session does; this one loads them no more.";

/// How a `claude` CLI started again mid-session in the repository at `root`,
/// or the backend's sign-in, is told what it may still load of what the
/// session `began` on: by the config read again as the
/// session's start read it ([`since_the_start`]), on the thread that starts
/// the CLI or runs the sign-in, since the read can wait seconds on `git`.
fn rechecked_at(root: &Path, began: Began) -> backend::Recheck {
    let root = root.to_path_buf();
    backend::Recheck::new(move || since_the_start(&began, config::load(&root)))
}

/// Whether the CLI `backend` runs loads the repository's own settings, as it
/// stands whenever the Memory view reads it; where no CLI runs, whether one
/// would under `loaded`, as the view lists what it would be given.
fn running_on(backend: &backend::Attachment, loaded: &config::Loaded) -> backend::ProjectSettings {
    backend
        .project_settings()
        .unwrap_or_else(|| backend::ProjectSettings::new(!loaded.withholds_project_settings()))
}

/// The backend `attempt` opened, or, where the profile is the implied one and
/// the backend would not start, no backend and a line in the shell saying why.
///
/// An operator who wrote a profile asked for its backend, so a backend that
/// will not start is a failure they are told of before the shell opens. One
/// who wrote nothing asked for nothing: opening on what is missing, and how
/// to get it, is what a first run is owed instead of an error about a file.
fn attached_or_noticed(
    loaded: &config::Loaded,
    attempt: Result<backend::Attachment, String>,
    app: App,
) -> Result<(backend::Attachment, App), String> {
    match attempt {
        Ok(attachment) => Ok((attachment, app)),
        Err(said) if loaded.implied => {
            let cause = said.strip_prefix(backend::CANNOT_START).unwrap_or(&said);
            let body = format!(
                "With no config file naming a profile niobe runs the `claude` CLI found on PATH, and it \
                 would not start: {cause} `niobe doctor` checks the rest of the setup."
            );
            Ok((
                backend::detached(),
                app.with_notice("no backend to run", "", &body),
            ))
        }
        Err(said) => Err(said),
    }
}

/// The shell, saying where the backend's stream is being copied to, once, where
/// it is: the files hold the whole conversation.
fn say_tap(app: App, tap: Option<&Path>) -> App {
    match tap {
        None => app,
        Some(directory) => app.with_notice(
            "stream kept",
            &directory.display().to_string(),
            "A copy of everything that crosses the claude CLI's pipes is being written here, \
             one file per process. It holds the whole conversation; read it before it is shared.",
        ),
    }
}

/// The shell with a price sheet, so that a turn the backend has not priced yet
/// shows what it is costing rather than nothing.
///
/// A price file that will not read does not stop the session: the estimate is
/// a convenience, the session is the point. It is said in the transcript
/// rather than swallowed, because an operator who wrote a price file is owed
/// the reason it is not in force.
///
/// `spent` is the days the session's tokens were spent on: today for a live
/// one, and for one read back the days its records were made, so that a rate
/// changed since is not laid over tokens bought before it.
fn say_prices(spent: Spent, app: App) -> App {
    match prices::load() {
        Ok(loaded) => app.with_prices(Box::new(prices::Sheet::new(loaded.table, spent, today()))),
        Err(error) => app.with_notice(
            "no running cost estimate",
            "price table",
            &format!(
                "The price table did not read, so a turn shows a figure only once the \
                 backend reports one: {error}"
            ),
        ),
    }
}

/// The UTC day it is now, which the price table is read on.
fn today() -> Date {
    Date::of(SystemTime::now())
}

/// The times of a session's usage records, which the days its tokens were
/// spent on are read from.
fn usage_times<'a>(
    events: impl Iterator<Item = (&'a Event, Option<SystemTime>)>,
) -> impl Iterator<Item = Option<SystemTime>> {
    events.filter_map(|(event, at)| matches!(event, Event::Usage(_)).then_some(at))
}

/// The files the shell may name or hand to the desktop: the config files the
/// session was looked for in.
///
/// Only a regular file that is not a link is offered to be opened: what a
/// repository's file is, is the repository's choice, and the desktop runs
/// some files rather than showing them.
fn places(loaded: &config::Loaded) -> Places {
    let openable =
        |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file());
    Places {
        config_files: loaded
            .searched
            .iter()
            .map(|path| ConfigFile {
                path: path.display().to_string(),
                exists: path.exists(),
                openable: openable(path),
            })
            .collect(),
    }
}

/// The shell, saying so when this repository's config has not been trusted —
/// and why trusting it recorded nothing, where the operator asked to and it
/// could not be, `refused` — and what the CLI was started without where that
/// is its own settings too.
fn say_untrusted(app: App, loaded: &config::Loaded, refused: Option<&str>) -> App {
    let app = match &loaded.untrusted {
        Some(untrusted) => app.with_notice(
            "config not trusted",
            &untrusted.shown().display().to_string(),
            &match refused {
                Some(refused) => format!("Trusting it recorded nothing: {refused}. {UNTRUSTED}"),
                None => UNTRUSTED.to_owned(),
            },
        ),
        None => app,
    };
    match loaded.withholds_project_settings() {
        true => app.with_notice("project settings left out", "", &withheld(loaded)),
        false => app,
    }
}

/// The shell, saying so where the config asks that the agent be handed
/// recorded decisions (`asked`) and no `logos` is installed to hand them over:
/// a switch turned on that does nothing would read as one that works.
fn say_untold(app: App, asked: bool, logos: Option<&Path>) -> App {
    match asked && logos.is_none() {
        true => app.with_notice("decisions not handed over", "", UNTOLD),
        false => app,
    }
}

/// What [`say_untold`] says.
const UNTOLD: &str = "hand_decisions is on, and Logos is not installed: `logos` is on none of \
PATH's absolute entries, so the agent is told of no decision. It is installed from \
https://github.com/niobe-dev/logos.";

/// What is said where the CLI is started without the repository's own
/// settings ([`PROJECT_WITHHELD`]), and, before it, where some of them
/// cannot be agreed to as they stand, which and why: no question about them
/// comes again until they can be agreed to or are gone, so this is where the
/// operator learns it, and it is what they can put right.
fn withheld(loaded: &config::Loaded) -> String {
    let left_out = consent::left_out(&loaded.unagreeable);
    match left_out.is_empty() {
        true => PROJECT_WITHHELD.to_owned(),
        false => format!(
            "Not trusted, and not asked about again while it stands like this: {}. \
             {PROJECT_WITHHELD}",
            left_out.join("; ")
        ),
    }
}

/// What the transcript says when a session recorded under one profile is
/// resumed under another: the account behind it may be billed another way,
/// and what was spent before is not what is spent from here on. Nothing where
/// the profile is the one it was recorded under, or either is not known.
fn profile_changed(recorded: Option<&str>, selected: Option<&str>) -> Option<String> {
    let (recorded, selected) = (recorded?, selected?);
    (recorded != selected).then(|| {
        format!(
            "This session was recorded under the profile `{recorded}` and goes on under \
             `{selected}`. Where the two are billed differently, its cost is drawn as both \
             from here on, since part of it was spent each way."
        )
    })
}

/// The config a session opens under, once the operator has been asked whether
/// to trust a repository config nobody has trusted; `None` where they quit
/// from the question.
///
/// Asked before anything is started, because the answer decides what the
/// backend is started with. Asked only where there is a terminal to ask on
/// and keys to answer with: a piped run says nothing and asks nothing, and
/// opens under the config with the file withheld, as before.
///
/// Asked again where the file changed between being read and being trusted:
/// what is recorded is the text the question showed, so a file changed since
/// is one nobody has read.
///
/// A trust that cannot be recorded — the file names something nobody could
/// be shown — opens the session as declining does, with why beside the
/// config: the operator asked for a session, and the file is withheld either
/// way. Where only the CLI's own settings cannot be agreed to, the config is
/// recorded without them and the session opens under it, the CLI kept off
/// them ([`config::Loaded::unagreeable`]).
fn consented(
    root: &Path,
    asked: &Asked,
) -> Result<Option<(config::Loaded, Option<String>)>, String> {
    let mut loaded = config::load(root)?;
    if !std::io::stdout().is_terminal() || keys_can_be_read().is_err() {
        return Ok(Some((loaded, None)));
    }
    while let Some(untrusted) = &loaded.untrusted {
        let behind = App::new(repo::describe(root))
            .with_depth(asked.depth)
            .with_theme(chosen_theme(asked, &loaded, root)?.theme);
        let answer = niobe_tui::ask_trust(behind, consent::question(untrusted))
            .map_err(|e| e.to_string())?;
        match answer {
            None => return Ok(None),
            Some(niobe_tui::trust::Answer::NotNow) => break,
            Some(niobe_tui::trust::Answer::Trust) => {
                if let Err(refused) = consent::record(untrusted).map(|_| ()) {
                    return Ok(Some((loaded, Some(refused))));
                }
                loaded = config::load(root)?;
            }
        }
    }
    Ok(Some((loaded, None)))
}

/// Shows what this repository's config would put in force, values included,
/// and records it as one the operator has read once they agree, so that the
/// `env`, `args`, `settings`, `auth_refresh` and `billing` of the profiles it
/// defines take effect, along with its `default_profile`, its `[permissions]`
/// rules and the profiles it defines under names the user's config already
/// uses.
///
/// `yes` is the operator agreeing on the command line. Without it they are
/// asked on the terminal under the listing, and where standard input is not
/// one nothing is recorded: a trust nobody was shown the values of is the one the question
/// in the shell exists to prevent. What is recorded is the text the listing
/// was made from, so a file changed while the question waited is not trusted
/// unread.
fn trust(yes: bool) -> Result<(), String> {
    let (path, text) = repo_config()?;
    let written = text.is_some();
    let untrusted = config::as_written(&path, text.unwrap_or_default(), written)?;
    if !written && untrusted.attached.is_empty() {
        let (prompts, settings): (Vec<&str>, Vec<&str>) = config::PROJECT_FILES
            .into_iter()
            .partition(|name| config::Prompts::named(name).is_some());
        return Err(format!(
            "no config to trust: {} does not exist, and neither the repository nor a \
             directory above it holds any of the claude CLI's own settings ({}, and in a \
             linked worktree the main checkout's .claude/settings.local.json), its agents, \
             skills, commands or workflows ({}), or, where the CLI's scheduler may run, the prompts it \
             fires by itself ({})",
            path.display(),
            settings.join(", "),
            config::ITEM_DIRS.join(", "),
            prompts.join(", ")
        ));
    }
    let path = untrusted.shown();
    let listing = consent::listing(&untrusted);
    for line in &listing {
        say!("{line}");
    }
    if !yes && !agreed(&path)? {
        say!("{} is not trusted; nothing was recorded", path.display());
        return Ok(());
    }
    let left_out = consent::left_out(consent::record(&untrusted)?);

    if written || left_out.is_empty() {
        say!("trusted {}", path.display());
    }
    if written {
        say!(
            "the profiles it defines are in force here as it defines them, env, args, \
             settings, auth_refresh and billing included, and so are its default_profile, its \
             permissions, its titles, its hand_commands, hand_edits and hand_decisions, and \
             its suggestions; `niobe profiles` lists them, and \
             editing the file asks again"
        );
    }
    if !left_out.is_empty() {
        for line in &left_out {
            say!("not trusted: {line}");
        }
        return Err(
            "the claude CLI starts without this repository's own settings: what is listed as \
             not trusted cannot be agreed to as it stands, and a session asks about none of the \
             CLI's own settings until it can be agreed to or is gone"
                .to_owned(),
        );
    }
    if untrusted.attached.iter().any(config::Attached::is_project) {
        say!(
            "the claude CLI starts with this repository's own settings from the next session, \
             as listed above; editing them, or a script they run, asks again"
        );
    }
    Ok(())
}

/// Whether the operator, asked on the terminal whether to trust the config at
/// `path`, answered yes. Anything but a yes, the end of input included, is a
/// no.
fn agreed(path: &Path) -> Result<bool, String> {
    if !io::stdin().is_terminal() {
        return Err(format!(
            "{} is not trusted: there is no terminal to ask on; read what it puts in force \
             above, and `niobe trust --yes` trusts it as it stands",
            path.display()
        ));
    }
    let mut out = io::stdout().lock();
    write!(out, "trust it? [y/N] ")
        .and_then(|()| out.flush())
        .map_err(|e| format!("the question could not be asked: {e}"))?;
    drop(out);
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|e| format!("no answer was read: {e}"))?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Takes that back. The file stays where it is; what it may start a backend
/// with is what goes.
fn untrust() -> Result<(), String> {
    let path = repo::config_path(&repo::root(&cwd()?));
    let record = consent::record_path()?;
    let forgotten =
        niobe_config::trust::Trusted::update(&record, |trusted| Ok(trusted.forget(&path)))
            .map_err(|e| e.to_string())?;

    if !forgotten {
        say!("{} was not trusted", path.display());
        return Ok(());
    }
    say!(
        "{} is no longer trusted; the env, args, settings, auth_refresh and billing of the \
         profiles it defines are not in force, nor its default_profile, nor its permissions, \
         nor a titles = \"model\", nor a hand_commands, hand_edits, hand_decisions or \
         suggestions = true, nor a profile it names like \
         one of yours, and the claude CLI starts without the repository's own settings",
        path.display()
    );
    Ok(())
}

/// This repository's config and what is in it, for a command that acts on the
/// file rather than on what it parses to; `None` where there is no such file.
fn repo_config() -> Result<(PathBuf, Option<String>), String> {
    let root = repo::root(&cwd()?);
    let path = repo::config_path(&root);
    repo::inside(&root, &path)?;
    match niobe_config::read::text(&path) {
        Ok(text) => Ok((path, Some(text))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok((path, None)),
        Err(error) => Err(format!("cannot read {}: {error}", path.display())),
    }
}

/// Prints the profiles the config defines for this repository, the selected one
/// marked.
///
/// The `claude` CLI's own settings are read here, and only here, so that a
/// profile which names no settings file of its own says what this machine is
/// running it on.
fn list_profiles(profile: Option<&str>) -> Result<(), String> {
    let loaded = config::load(&repo::root(&cwd()?))?;
    let selected = loaded.selected(profile)?;

    if loaded.config.profiles().is_empty() {
        say!("{}", profiles::none_defined(&loaded.searched));
        return Ok(());
    }
    let bedrock = backend::bedrock_settings(
        std::env::var_os(niobe_bridge_claude::transcript::CONFIG_DIR_VAR),
        std::env::var_os("HOME"),
    );
    for line in profiles::table(
        &loaded.config,
        selected.as_ref().map(|s| s.name.as_str()),
        bedrock.as_deref(),
    ) {
        say!("{line}");
    }
    if loaded.implied {
        for line in profiles::implied_note(&loaded.searched) {
            say!("{line}");
        }
    }
    Ok(())
}

/// Prints what a first session needs and what is missing, as text or as the
/// JSON an issue carries, and fails where a session could not run. A config
/// that does not load is one of the rows, not the end of the report.
/// `niobe resources`: the reading the session this runs under published.
fn print_resources() -> Result<(), String> {
    let published = std::env::var_os(sampler::PUBLISHED_VAR).map(PathBuf::from);
    for line in resources::lines(published.as_deref(), SystemTime::now())? {
        say!("{line}");
    }
    Ok(())
}

fn run_doctor(json: bool) -> Result<(), String> {
    let root = repo::root(&cwd()?);
    let loaded = config::load(&root).ok();
    // Caught, so that Ctrl+C, Ctrl+\ or the terminal closing ends the CLI
    // being asked as well as the doctor: it runs in a process group of its
    // own, which none of them reaches. The doctor then ends by the signal, as
    // it would have.
    let signals = signals::Signals::watch_with_the_terminal().map_err(|error| {
        format!("the signals that stop the doctor could not be caught: {error}")
    })?;
    let facts = doctor::gather(
        loaded.as_ref(),
        &root,
        backend::claude_release_recorded,
        &|| signals.received().is_some(),
    );
    if let Some(signal) = signals.received() {
        signals::end_by(signal);
        return Err(format!("{} stopped the doctor", signal.name()));
    }
    let rows = doctor::rows(&facts);
    if json {
        say!("{}", printable::json(&doctor::json(&rows, &facts)));
    } else {
        for line in doctor::text(&rows) {
            say!("{line}");
        }
    }
    match doctor::failed(&rows) {
        true => Err("a session cannot run until the rows marked fail are fixed".to_owned()),
        false => Ok(()),
    }
}

/// Prints the prices in force today, or every price `model` has had.
fn list_prices(model: Option<&str>) -> Result<(), String> {
    let loaded = prices::load()?;
    let lines = match model {
        None => prices::table(&loaded.table, Date::of(SystemTime::now())),
        Some(model) => match loaded.table.schedule(model) {
            Some(schedule) => prices::schedule(model, schedule),
            None => return Err(loaded.unpriced(model)),
        },
    };
    for line in lines {
        say!("{line}");
    }
    Ok(())
}

/// Lists the themes, prints one's file or checks one, as `niobe themes` was
/// asked; a file checked that would be refused fails the command.
fn run_themes(asked: &args::Themes) -> Result<(), String> {
    let lines = match asked {
        args::Themes::List => themes::listing(),
        args::Themes::Show(name) => themes::shown(name)?.lines().map(str::to_owned).collect(),
        args::Themes::Check(path) => vec![themes::check(path)?],
    };
    for line in lines {
        say!("{line}");
    }
    Ok(())
}

/// Folds a JSON Lines event log into the shell, for development. Nothing typed
/// into a replayed log is recorded. Without a terminal, prints the fold.
fn replay(log: &Path, speed: Option<playback::Speed>, asked: &Asked) -> Result<(), String> {
    let text = log_text(log)?;

    let started = Instant::now();
    let events = read_dated_log(&text).map_err(|e| format!("{}: {e}", log.display()))?;
    // The same price sheet the shell and `--resume` get, read for the days the
    // log's lines say: a replayed log and a resumed session that fold to the
    // same totals on the same days must print the same cost, or one of the
    // two figures is teaching the operator to distrust both.
    let spent = Spent::of(
        usage_times(events.iter().map(|(event, at)| (event, *at))),
        None,
    );
    let app = say_prices(
        spent,
        App::new(repo::describe(&cwd()?))
            .with_depth(asked.depth)
            .with_pictures(asked.pictures),
    );
    let mut app = match asked.theme {
        Some(args::ThemeAsked::Named(theme)) => app.with_theme(theme),
        Some(args::ThemeAsked::Removed) => {
            theme_in_force([Some(Pick::Removed), None, None, None]).onto(app)
        }
        None => app,
    };
    let clock = niobe_tui::clock::Clock::system();
    let terminal = std::io::stdout().is_terminal();
    // At a speed the shell is handed the events as it would a live session's,
    // so it opens on none of them; without one, or with no terminal to watch
    // on, they are folded here at once.
    let at_speed = speed.filter(|_| terminal);
    if at_speed.is_none() {
        app.reading_back(|app| {
            for (event, at) in &events {
                match at {
                    Some(at) => app.apply_at(event, clock.at(*at)),
                    None => app.apply(event),
                }
            }
        });
        // Read back from a record as a resumed session is from the store's:
        // any plan windows it holds are a reading from when they were
        // recorded, and are dated.
        app.resumed();
    }
    let elapsed = started.elapsed();

    if !terminal {
        print_summary(
            &format!(
                "replayed {} events from {} in {}",
                events.len(),
                log.display(),
                millis(elapsed)
            ),
            &app,
        );
        return Ok(());
    }
    keys_can_be_read()?;

    // A recorded log is being looked at, not continued: nothing is attached
    // and nothing is kept.
    let mut detached = Detached;
    let mut playback;
    let backend: &mut dyn niobe_tui::Bridge = match at_speed {
        Some(speed) => {
            playback = playback::Playback::new(events, speed);
            &mut playback
        }
        None => &mut detached,
    };
    niobe_tui::run(
        app,
        niobe_tui::Around {
            journal: &mut Unrecorded,
            backend,
            rules: &mut Forgotten,
            preferences: &mut niobe_tui::preferences::Unkept,
            watch: &mut Unwatched,
            resources: &mut niobe_tui::Unmeasured,
            shell: &mut NoShell,
            images: &mut NoImages::default(),
            desktop: &mut desktop::System::new(),
            history: &mut NoHistory::default(),
            memory: &mut niobe_tui::NoMemory::default(),
            overview: &mut niobe_tui::NoOverview::default(),
            files: &mut niobe_tui::Unfiled::default(),
            logos: &mut niobe_tui::NoLogos,
            console: &mut niobe_tui::NoConsole::default(),
            updates: &mut niobe_tui::NoUpdates,
        },
    )
    .map_err(|e| e.to_string())
    .map(|_| ())
}

fn print_summary(header: &str, app: &App) {
    say!("{header}");
    for line in summary::lines(app) {
        say!("{line}");
    }
}

/// Fails, before anything is started, where the shell would have no keys to
/// read: standard input is not a terminal and there is no controlling one to
/// read from instead — a job with no terminal, input redirected from a file.
/// Found out later, a backend would have been started and the screen taken
/// for a frame, only for the shell to stop at its first read.
///
/// Standard input that is not a terminal is fine where the process has one,
/// as in `echo prompt | niobe`: the terminal is made the standard input, by
/// [`read_keys_from_the_screen`].
fn keys_can_be_read() -> Result<(), String> {
    if std::io::stdin().is_terminal() {
        return Ok(());
    }
    if !draws_on_its_controlling_terminal() {
        return Err(
            "standard input is not a terminal, and there is no terminal to read keys from; \
             run niobe in one"
                .to_owned(),
        );
    }
    read_keys_from_the_screen().map_err(|error| {
        format!(
            "standard input is not a terminal, and the terminal niobe draws on cannot be read \
             from: {error}"
        )
    })
}

/// Whether standard output is this process's controlling terminal.
#[cfg(unix)]
fn draws_on_its_controlling_terminal() -> bool {
    rustix::termios::tcgetsid(std::io::stdout()).is_ok()
}

/// There is no controlling terminal off the POSIX side, and keys are read
/// from standard input alone.
#[cfg(not(unix))]
fn draws_on_its_controlling_terminal() -> bool {
    false
}

/// Makes the terminal standard output draws on, the controlling one, the
/// standard input, opened by its own name.
///
/// The shell reads its keys from standard input. Left to read them from
/// `/dev/tty`, it would hand that to crossterm, which cannot wait on it
/// safely: macOS's kqueue refuses `/dev/tty`, so the shell failed at its first
/// read with the backend started and the screen taken, and elsewhere crossterm
/// reads a terminal that has closed for ever, at a whole core and deaf to
/// SIGTERM, with the CLI and every `!` command still running. Through its own
/// name the device is one `poll(2)` sees, and the shell's own wait reads it,
/// keyboard query, hangup and stop included, as it reads a terminal on
/// standard input. What came in on the pipe is read by nothing, as before.
///
/// Only the controlling terminal, and only where the screen is drawn on it
/// ([`draws_on_its_controlling_terminal`]), so that the keys come from the
/// terminal the shell is run in.
#[cfg(unix)]
fn read_keys_from_the_screen() -> std::io::Result<()> {
    use rustix::fs::{Mode, OFlags};

    let name = rustix::termios::ttyname(std::io::stdout(), Vec::new())?;
    // Opened without blocking, since a serial line's open otherwise waits for
    // its carrier, and made blocking again once open: this is the standard
    // input the editor the terminal is lent to inherits, and reads.
    let tty = rustix::fs::open(
        name.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    if !rustix::termios::isatty(&tty) {
        return Err(std::io::Error::other(format!(
            "{} is not a terminal",
            name.to_string_lossy()
        )));
    }
    rustix::fs::fcntl_setfl(&tty, rustix::fs::fcntl_getfl(&tty)? - OFlags::NONBLOCK)?;
    rustix::stdio::dup2_stdin(&tty)?;
    Ok(())
}

/// Never asked off the POSIX side, where
/// [`draws_on_its_controlling_terminal`] finds no controlling terminal.
#[cfg(not(unix))]
fn read_keys_from_the_screen() -> std::io::Result<()> {
    Err(std::io::Error::other(
        "standard input is the only place keys are read",
    ))
}

/// The most of a log `niobe replay` reads. The longest recorded session in
/// the repository's fixtures is under a megabyte; a log a hundred times that
/// is more than anyone replays to look at.
const LOG_LIMIT: u64 = 128 * 1024 * 1024;

/// The text of the event log at `log`: a regular file, read without waiting
/// on it and no further than [`LOG_LIMIT`], so that a FIFO or a device named
/// by mistake is refused at once rather than read for ever.
fn log_text(log: &Path) -> Result<String, String> {
    let failed = |e: &dyn std::fmt::Display| format!("cannot read {}: {e}", log.display());
    // Looked at before it is opened: opening a FIFO waits for a writer.
    if !std::fs::metadata(log).map_err(|e| failed(&e))?.is_file() {
        return Err(failed(&"not a regular file"));
    }
    let file = std::fs::File::open(log).map_err(|e| failed(&e))?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(file, LOG_LIMIT.saturating_add(1)),
        &mut bytes,
    )
    .map_err(|e| failed(&e))?;
    if bytes.len() as u64 > LOG_LIMIT {
        return Err(failed(&format!(
            "larger than {} MiB",
            LOG_LIMIT / (1024 * 1024)
        )));
    }
    String::from_utf8(bytes).map_err(|e| failed(&e))
}

fn cwd() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|e| format!("cannot read the working directory: {e}"))
}

/// A duration the way the summary header prints it: milliseconds, to two
/// decimals, which is the resolution a 50 ms replay budget is read at.
fn millis(elapsed: Duration) -> String {
    format!("{:.2} ms", elapsed.as_secs_f64() * 1_000.0)
}

fn print_help() {
    say!(
        "\
{name} {version}
A terminal coding agent that keeps you aware of what is being built and how:
what the agent did, decided and touched, what it is doing now and what it cost.

USAGE:
    niobe                  Open the shell on a new session
    niobe --resume <id>    Open the shell on an earlier session and continue it
    niobe --resume         Open the shell on the list of earlier sessions, to choose one;
                           piped, print the list `niobe sessions` prints
    niobe -p <prompt>      Run one turn with no terminal and print the reply; --json prints
                           its outcome, reply and spend in the shape schema/print.schema.json
                           publishes. [permissions] rules answer the calls they allow and
                           every other call is refused. The session is saved as any other
    niobe bench <suite>    Run each task of a suite as one -p turn in a copy of its files and
                           judge it by its check.sh; --json in the shape
                           schema/bench.schema.json publishes, --timeout <seconds> per turn
                           (900 by default). Each turn may edit and write inside its copy
                           and, beyond --allow, nowhere else. --ab terse runs the suite
                           without terse, then with it, and sets the two side by side.
                           bench/ in niobe's repository is a suite
    niobe sessions         List the sessions this repository can carry on
    niobe overview         Print what every session here built and how it went, as Markdown;
                           --last <n> keeps the newest n, --since <YYYY-MM-DD> those from that
                           UTC day on
    niobe cost             List each session here with its tokens and the money its backend
                           reported; --json in the shape schema/cost.schema.json publishes,
                           --csv as rows, --by-day as each UTC day's tokens summed by profile,
                           --by-turn as each turn's tokens; --last and --since as for overview
    niobe profiles         List the profiles the config defines, the selected one marked
    niobe resources        Say what the agent's work has taken from the machine — CPU,
                           memory, how much the repository grew — in the session this runs
                           under; what the agent runs from its own shell commands
    niobe doctor [--json]  Check what a session needs — the CLIs, their sign-in, the config,
                           the terminal — and say how to fix what is missing
    niobe update           Install niobe's newest release, and logos's where logos is beside
                           niobe, through the updater install.sh left there; a shell checks
                           once a day unless [update] auto = false or NIOBE_NO_UPDATE is set
    niobe trust [--yes]    Show what this repository's config sets and let it start a
                           backend with that, once you agree
    niobe untrust          Take that back
    niobe prices [model]   List the prices in force today, or every price a model has had
    niobe themes           List the themes, built in and your own, and any file refused
    niobe themes show <name>
                           Print a theme's whole file, to start one of your own from
    niobe themes check <file>
                           Say whether a theme file can be used, or what is wrong at which line
    niobe replay <file>    Fold a JSON Lines event log into the shell (development);
                           --speed <n> plays it into the panes at n times the pace it was
                           recorded at, no gap longer than two seconds

OPTIONS:
    --profile <name>       Run under this profile instead of the default one
    --budget <amount>      Stop the session once it has cost this many dollars
                           (refused on a profile billed as a plan)
    --theme <name>         Draw the shell in this palette: cyber, classic, neo,
                           stellar or nexus
    --terse <on|off>       Ask a new conversation for terse replies, or not, beating the
                           config's terse
    --allow <rule>         For -p and bench: answer the calls this rule covers, as a
                           [permissions] rule would, for this run alone; may be repeated
    -h, --help             Print this help
    -V, --version          Print the version

ENVIRONMENT:
    NIOBE_STREAM_DIR       A directory, outside the repository, to keep a copy of what
                           crosses the claude CLI's pipes in, one file per process, for
                           recording a fixture. It holds the whole conversation; the
                           shell says so once when it is on. Off by default.

EXIT STATUS:
    0   The session ended, including because the terminal it drew on went away;
        for -p, the turn finished
    1   Something failed, a -p turn included; the reason was written to standard
        error, which discards it when standard error is closed or /dev/null
    2   Something failed and the reason could not be written to standard error
    3   A -p turn stopped because it had spent what --budget allowed

KEYS:
    Each of the F-key bar's ten actions has its own function key, and a
    digit after Esc. A terminal that eats one can give the action another key
    in the config, in a [keys] table:

        [keys]
        mcp = \"f11\"
        memory = \"f12\"

    The actions are
    {actions};
    session, editor, logos and terminal open those views. A key is any of
    the twelve function keys, written as the letter f and its number. Every
    Ctrl letter is the shell's own: Ctrl+L goes back to the last view, and
    Ctrl+S saves in the Editor. A key that two actions would share, or
    that is another action's own function key, is refused at its line. The
    bar, the menus and the help sheet draw the new key. Not gated on trust: a
    key is nothing a backend is started with. A repository's [keys] replace
    the user's whole.

THEMES:
    A theme of your own is a file in ~/.config/niobe/themes ($XDG_CONFIG_HOME
    when that is set), named for the theme, and is offered by --theme, the
    config key and the theme list beside the built-in ones. The built-in
    themes are written in the same format; start from one:

        niobe themes show nexus > ~/.config/niobe/themes/dusk.toml

    and change its name and what you like:

        name = \"dusk\"
        base = \"nexus\"        # where the rest comes from; cyber where left out
        scene = \"rain\"        # rain, skyline, rubik, blackhole, sprawl or
                                # none; the base's where left out
        [colors]
        hot = \"#ff8800\"       # 24-bit, drawn on a terminal that says it can
        fg = \"light-cyan\"     # one of the sixteen names, drawn everywhere
        [sixteen]
        hot = \"yellow\"        # what a terminal of sixteen colours draws
        [borders]
        border = \"rounded\"

    A scene may instead be frames of text, shown in turn: a [scene] table
    with frames, a list of strings, interval_ms and the colour key to draw
    them in. Nothing in a theme file is run.

    Every colour left out is the base's. A colour or key that is not one, a
    pairing drawn on top of its own colour and text under 3 to 1 against its
    background at 24 bits are each refused at the file and line, and the
    shell does not open on the file; niobe themes check says so before.
    Only your own config directory is looked in: a repository cannot change
    how the shell is drawn. docs/themes.md in Niobe's repository describes
    every key.

PROFILES:
    A profile is a backend plus the environment and arguments it runs with,
    defined in TOML:

        default_profile = \"personal\"

        [profiles.personal]
        backend = \"claude\"

        [profiles.work]
        backend = \"claude\"
        env = {{ CLAUDE_CODE_USE_BEDROCK = \"1\", AWS_PROFILE = \"work-sso\" }}
        auth_refresh = \"aws sso login --profile work-sso\"

        [profiles.personal-account]
        backend = \"claude\"
        settings = \"~/.config/niobe/claude-personal.json\"

    The user's config is ~/.config/niobe/config.toml ($XDG_CONFIG_HOME/niobe
    when that is set); a repository's is .niobe/config.toml at its root, and
    overrides the user's, replacing any profile of the same name whole. The
    env of a profile is passed on exactly as written. Model › Switch model…
    offers every model the backend says the signed-in account can run, each
    by its name and the id it is taken by. A profile's models, such as
    models = [\"fable\", \"claude-opus-4-8\"], narrow that list to those, in
    that order, and are what is offered where the backend lists none, named
    the way it takes them; niobe never invents a model id.

    billing says how the account behind a profile is billed, \"plan\" or
    \"metered\". It decides what the Usage pane leads with: a plan's usage
    windows and tokens, with no dollar figure, since no money moves with the
    work, or the money a metered account is spending. Left out, the backend
    works it out where it can — an API key or a cloud provider is metered, a
    claude.ai login a plan — and until it has, the pane shows no dollar
    figure. A seat billed by use signs in exactly as a plan does, so that is
    the one to set.

    settings names a file the backend runs under, passed to the claude CLI as
    --settings <path>: its own settings file, which that CLI reads in front of
    the one it would otherwise use. That is what keeps a second account on a
    machine whose own settings configure the first — the CLI's settings env
    wins over the environment a process is started with, so a profile's env
    cannot take back what that file sets, and a file of your own can. Niobe
    merges nothing and rewrites nothing: the path is passed on, the CLI reads
    it. A ~ at the front is your home directory, and a relative path is read
    from beside the config that names it: your config's directory, or a
    repository's root for its own .niobe/config.toml. The file has to be
    there, and a path that is not is reported at its line in the config
    before anything is started. args are passed as written, and the CLI reads
    a relative path among them from the repository's root, so one in your own
    profile that names a file the repository holds is refused: write it as an
    absolute path. niobe profiles shows which profiles name one — and, where this
    machine's own claude settings set CLAUDE_CODE_USE_BEDROCK, which do not.

    auth_refresh names the command that renews a backend's credentials, such
    as a single sign-on login. It is read, trust-gated and listed, and not run
    yet: niobe cannot yet tell a backend whose credentials have expired from
    one that failed another way, which is when it would run the command, and
    running a login before every session would ask you to sign in each time.
    Run it yourself when a session will not sign in.

    titles = \"first-prompt\", at the top of a config, leaves a new session
    captioned by the first line of its first prompt. Left out, or \"model\",
    the backend is asked once, at that prompt, for a few words on what it
    asks, which the claude CLI answers from its small model and bills into
    the session: some nine hundred tokens. A repository's config nobody has
    trusted can turn it off and not on.

    terse = true, at the top of a config, asks each new conversation for
    terse replies, with code, commands, paths, errors and security warnings
    kept whole; --terse on or off beats it for one run. Off by default. On
    niobe's bench of twenty tasks it cut output tokens by 14% and the
    replies' length by a quarter, with every task still passing. A
    conversation carried on keeps the prompt it began with.

    decisions = false, at the top of a config, stops asking each new
    conversation to state the choices it makes — work left out of scope, one
    approach taken over another — each on a line that opens DECISION:. On by
    default. The project overview — niobe overview, or o in a side pane —
    lists them as the agent's own account of its reasoning, which it may
    have wrong. A run with -p never asks.

    hand_decisions = true, at the top of a config, has the agent handed the
    decisions Logos holds on a file, and on the folders it is in, as it opens
    it, so before most edits. No call is refused for one, and each waits five
    seconds for it at most. Each decision is told once a session, once to
    each sub-agent and again after a compaction, as a quotation with whose it
    is; code with none adds nothing. Off by default, and it needs logos
    installed. Turned on in your own config it holds in every repository you
    open, trusted or not. A repository's config nobody has trusted can turn
    it off and not on.

    resources = false, at the top of a config, stops running the agent's
    shell commands through niobe, which says what each took as it ends, and
    stops telling each new conversation it can read what its work took with
    niobe resources. On by default. The Usage pane then counts only the CPU
    time it saw running, marked ≥.

    suggestions = false, at the top of a config, stops asking the backend to
    guess your next prompt once each turn ends, which an empty prompt shows
    until you type, and Tab puts in it. On by default. The claude CLI makes
    the guess with a request of its own on the session's model, from the
    conversation's cache, and bills it into the session, where the next turn
    counts it: some thirty-four thousand cached tokens and four written, on
    Sonnet. It makes none after a session's first turn, none while the cache
    is cold or in plan mode, and none where its own promptSuggestionEnabled
    setting is off. A repository's config nobody has trusted can turn it off
    and not on.

    trim = true, at the top of a config, has the agent read a cargo command's
    output without cargo's build progress and the tests that passed; every
    failure, error and test result is kept, and the whole output is written
    to .niobe/trim/, until deleted, and named under what the agent reads. Off
    by default. On the recorded cargo runs in niobe's tests it left 7% of the
    bytes, before the line naming where the rest is. Only a
    command that succeeds is trimmed: the claude CLI hands a failing one to
    the agent as it is, and lets no hook change it.

    [notify] bell = false and notification = false turn off how niobe calls
    you back when a question waits on you or a turn you sent ends: the
    terminal's bell, and a desktop notification on a terminal that shows one
    (iTerm2, WezTerm, Ghostty and kitty; foot and rxvt-unicode). Inside tmux
    only the bell is sent.

TRUST:
    A repository's config arrives with the clone, and env, args, settings and
    auth_refresh are what a backend is started with — enough to point the
    official CLI at a host the repository chose, to sign it in as something
    else, or to name a command of its own to sign in with. So those four, and
    the rest that choose the account or its bill or let calls run unasked — a
    profile's billing, the default_profile, a profile named like one of yours,
    and [permissions] rules — do nothing until you have read the file and said
    so:

        niobe trust        this repository's config, as it now stands
        niobe untrust      take it back

    niobe trust prints what trusting the file would put in force, values
    included, and asks; only a yes records it. Where standard input is not a
    terminal there is no one to ask, and it records nothing unless --yes says
    you have read what it prints.

    The user's own config is never gated; it is the file you write. What was
    trusted is recorded as the config's SHA-256 in
    ~/.config/niobe/trusted.list, so editing the file — a pull, a rebase, your
    own edit — asks again. The shell asks as it opens, before the backend
    starts: it shows the file and what trusting it would put in force, values
    included, and Enter on \"Yes\" trusts it as niobe trust would. Answered
    \"No\", or until it is trusted, the profiles it defines keep their
    backend and their models and lose the rest, the transcript says so, and
    niobe profiles names what trusting would put in force.

    The claude CLI's own settings a clone commits — .claude/settings.json,
    .claude/settings.local.json and .mcp.json, and in a linked worktree the
    main checkout's .claude/settings.local.json, which the CLI loads there —
    are asked about the same way,
    with every script their commands run, config or no config: run without
    a terminal, the CLI runs their hooks, MCP servers, helpers and
    environment without asking. Until they are trusted the CLI starts with
    the profile's --setting-sources less project and local (user where it
    names none), which leaves out the project's CLAUDE.md, skills, agents,
    commands and permission rules too.
    Every claude niobe starts has its scheduler off
    (CLAUDE_CODE_DISABLE_CRON=1), so scheduled tasks, /loop and the
    model's CronCreate tool do nothing, unless your own config says
    scheduled_tasks = true under [claude], which a repository's cannot.
    With it on, the tasks in .claude/scheduled_tasks.json and the loop
    prompt in .claude/loop.md, which the CLI reads whatever its setting
    sources, are asked about with the settings, shown whole, and the
    scheduler stays off until they are trusted; the CLI rewrites the
    schedule as tasks are kept, fire or are deleted, which asks again. A
    settings file's env can set CLAUDE_CODE_DISABLE_CRON back: where one the
    repository hands the CLI names it, with any value, the schedule and the
    loop prompt are asked about too, whatever your config says. Wherever the
    scheduler runs, a task a pull brings in mid-session fires unasked.
    Answering \"always\" in the shell adds a rule to the repository's config.
    That write is niobe's own and can add no env, no args, no settings and no
    auth_refresh, so a file you had trusted stays trusted across it.

PRICES:
    Costs are computed from a price table bundled into niobe: USD per million
    tokens for each model id, each price dated from the day it took effect.
    They value the tokens a backend reported no cost for, at the rates in
    force on the days they were spent: a session resumed later is estimated
    at the rates of the days it ran, and one whose rates changed while it ran,
    or a replayed log whose lines carry no \"at\", is shown as a floor. A cost
    the backend reported is shown
    as it reported it. A model id the table does not list is unpriced;
    nothing is guessed from a similar id.
    ~/.config/niobe/prices.toml ($XDG_CONFIG_HOME/niobe when that is set) has
    the same shape and replaces the whole price history of every id it lists.

SESSIONS:
    Every session is recorded, append-only, into .niobe/sessions.db at the root
    of the repository it runs in, or of the working directory outside one.
    With standard output redirected, --resume and replay print what the session
    folds to instead of opening the shell.

    niobe sessions lists two kinds. The first is niobe's own, by the number the
    store gave them. The second is the sessions the claude CLI recorded at the
    root of this repository, by the id it calls them by, but for those a niobe
    session carries on, which are listed once, by its number. The CLI keeps a
    session under the directory it was started in and resumes it only from
    there, and niobe runs it at the root, so one started in a subdirectory is
    not listed and cannot be carried on here. --resume with one of those
    reads the CLI's own transcript in as the history of a new niobe session and
    asks the CLI to carry the conversation on, so a session started in plain
    Claude Code continues here. From then on it is a niobe session like any
    other and its number resumes it.

    Nothing is ever written back into the CLI's own store. Its transcripts are
    under ~/.claude/projects (CLAUDE_CONFIG_DIR/projects when that is set), one
    directory per working directory it has run in; niobe reads the transcripts
    there and nothing else in that directory.

    The history an import brings in is the transcript's, so it carries what the
    CLI wrote down: the turns, the tool calls, the files they changed, the
    tokens each message was billed and what the session had cost when the CLI
    last closed it. A session the CLI has not closed yet has no cost recorded
    in it, and niobe shows what it can count rather than a figure nobody
    reported.

IN THE SHELL:
    Enter                  Send what is in the composer
    Shift+Enter            Open a new line in the composer, on a terminal that
                           can tell it from Enter, and under tmux with
                           extended-keys on (the bar names it only there)
    Ctrl+J                 Open a new line in the composer, on any terminal
    Alt+Enter              The same, where the terminal sends Option as Meta
    PgUp / PgDn            Scroll the pane that has the keyboard
    Up / Down              On the composer's first row, the prompt sent before
                           the one shown, from this session and then earlier
                           ones; on its last row, the one after, and past the
                           newest, what was being written
    Ctrl+R                 The history: every prompt sent here, filtered by
                           what is typed, Enter putting one in the composer
                           unsent; Tab turns it to the sessions, where Enter
                           ends this one and opens the chosen one in its place
    Ctrl+F                 Search the transcript: Up and Enter step to the
                           match above, Down to the one below, Esc puts the
                           view back where it was
    /                      At the start of a prompt, offer the commands and
                           skills the backend listed; at the start of a later
                           word, a skill the backend takes anywhere in a
                           prompt: Up / Down choose, Tab or Enter put the
                           name in the prompt, Esc leaves it as typed
    @                      At the start of a word, offer the files git lists
                           in the repository, by their paths from its root,
                           where the agent runs: Up / Down choose,
                           Tab or Enter put the path in the prompt, Esc leaves
                           the word as typed
    !                      On an empty composer, run a command at the
                           repository's root, where the agent runs, instead
                           of sending a prompt:
                           Enter runs it, Esc goes back, and a second ! types
                           a prompt that starts with one
    Ctrl+G                 Stop the newest ! command still running, with
                           everything it started; again, the one before it

    A command run with ! is yours: no rule is consulted and no mode applies,
    as in any other terminal. It has no terminal of its own and nothing to
    read, runs until it ends, Ctrl+G stops it or niobe quits, and is kept in
    the session as a call, with the end of what it printed shown under it. A
    stopped command's shell is ended at once, so nothing more of its line
    runs; what it started is asked to end, and killed if it has not two
    seconds later. Its call ends as stopped by the operator. Ctrl+C does not stop one.
    Once it ends and no turn is running, the agent is sent the command, how
    it ended and the last {handed} bytes of what it printed, as a turn of its
    own, and carries on from there; one that ends while a turn runs waits for
    it. A command stopped, or one that could not start, is sent to nobody,
    and hand_commands = false, at the top of a config, sends none; a
    repository's config nobody has trusted can turn it off and not on.
    Esc, Ctrl+C            While a turn runs, stop it: the call it is running
                           or the reply it is writing is cut off, and the
                           session stays for the next prompt. Ctrl+C closes
                           an open menu or dialog as Esc does; otherwise,
                           with no turn left to stop, a second Ctrl+C within
                           1.5 seconds quits, and one alone leaves what is
                           typed as it was. Esc leads to an F-key
    Shift+Tab              Cycle how tool calls are gated: plan, ask, auto
    Esc, then a digit      Press that F-key, 0 for the tenth; Esc and a menu's
                           letter opens that menu
    Alt+letter             Open the menu that starts with that letter
    Ctrl+L                 The Editor, or back to the view on screen before
                           this one; each view has a key on the bar too
    Ctrl+W                 Delete the word before the cursor
    Ctrl+U, Ctrl+K         Delete to the start, or to the end, of the line
    Tab                    Move the keyboard between the transcript and the
                           side panes; in an empty prompt that shows the
                           backend's guess at your next one, put it in the
                           prompt to send or edit
    Up / Down, Enter       In a side pane, move the cursor and fold the
                           section under it
    a                      In a side pane, group sub-agent rows by agent
    n                      In a side pane, leave the routine entries (reads,
                           searches, notices) out of the transcript, each run
                           of them counted where it was
    s                      In a side pane, show one sub-agent's entries alone;
                           again shows everything
    o                      In a side pane, every session recorded here: what
                           was built, what went wrong, what was left open
    t                      In the Activity pane, count tools by name or by
                           kind of work
    Ctrl+End               Back to the newest line of the transcript
    Ctrl+O                 Draw every tool call a row of its own, or again
                           the calls between two replies as one line
    Ctrl+T                 Open every diff cut at twenty rows, show the whole
                           command under a shell call's row, and a call's
                           arguments as they were sent
    Ctrl+V                 Attach the image on the clipboard to the prompt;
                           a dropped image file attaches it, and a relative
                           path pasted stays text
    drag                   Copy what it covers
    click                  Open the link under it
    Ctrl+Z                 Suspend niobe, handing the terminal back
{fkeys}
    Ctrl+Q                 Quit

IN THE EDITOR:
    The repository's files, as git lists them, in a tree beside the file open.
    A file opens to be read, the foot of its pane saying VIEW: what is typed
    changes nothing until e edits it where it is drawn, the foot then saying
    EDIT, and Esc goes back to reading it. A save writes the file only where it
    still holds what it was edited from: where the agent changed it since,
    nothing is written, and the shell asks whether to compare the two, write
    over the change or take it. Quitting, or opening another session, with
    unsaved edits asks first. The session runs on while the Editor is on
    screen; a question it waits on is said at the file's foot, and the
    Session's key on the bar goes back to it.
    Tab                    Move the keyboard between the tree and a file
                           being read; in a file being edited, it indents
    Ctrl+B                 Move the keyboard between the tree and the file,
                           read or edited
    e                      Edit the file being read
    Enter, Right           In the tree, open a directory or a file
    Left                   In the tree, fold a directory, or go up to it
    Ctrl+P                 Open a file by a few letters of its path; :42 goes
                           to line 42 of the file open
    Ctrl+F                 Find in the file: Enter the next match, Up the one
                           before, Esc closes it; case counts once the search
                           holds a capital
    Alt+Left, Alt+Right    The file opened before or after this one
    Ctrl+W                 Close the file, as a click on the × after its name
                           does; with unsaved edits, only when asked again
    f                      Follow the agents, from the tree or a file being
                           read: open the file
                           the newest call works in, and its first changed
                           line once read again; any other key stops it
    Home, End              The start or end of the line; with Ctrl, of the file
    Shift+arrows           Select; Ctrl+A selects the whole file, and a drag
                           of the mouse what it covers
    Ctrl+S                 Save the file, only over what it was read as; the
                           session records the save as yours, and the agent
                           is told of it with the next prompt, which
                           hand_edits = false in a config turns off
    Ctrl+Z, Ctrl+Y         Undo, and do again; in a file being edited,
                           Ctrl+Z does not suspend niobe
    Ctrl+C, Ctrl+X         Copy the selection to the clipboard, or cut it
                           while editing; Ctrl+C with nothing selected stops a
                           turn as elsewhere
    Ctrl+V                 Paste the clipboard's text, or where it cannot be
                           read, what was last cut or copied in the Editor
    Tab, Shift+Tab         While editing, indent the lines selected, or put
                           in the file's indentation; outdent
    Ctrl+/                 Make the lines a comment, or code again
    Ctrl+E                 Search every file the repository lists; Enter
                           opens a line found at it, Tab writes what to
                           replace it with, and Ctrl+R replaces it in every
                           file listed that is still as it was searched
    Ctrl+K                 Put the lines selected, or the cursor's, in the
                           prompt as @path#L3-4 and show the Session, to ask
                           about them; nothing is sent. Save first: the agent
                           reads the lines from disk
    Esc                    Let go of the selection, then go back to reading
                           the file; in a file it stops no turn, which Esc
                           from the tree or the Session does

    Typed as a prompt, /model, /memory, /resume, /help, /config, /exit and
    /quit do what the shell has for them — the model list, the Memory view,
    the history's sessions, this list of keys, Settings and quitting — rather
    than go to the backend.

    Every F-key is also Esc and then its digit, 0 for the tenth, which is how
    the bar at the foot of the shell names them: on a Mac the top row is media
    keys unless Fn is held, and Esc and a digit reach every terminal. Alt and
    the digit does the same where the terminal sends Option as Meta. Esc and a
    menu's first letter, or Alt and the letter, open that menu, which holds
    every action the shell has, F-keys and all.

    When a backend stops for permission, the question is asked at the foot of
    the transcript and the turn waits on it:

    1-4, Up / Down         Choose: allow this call once, allow every call to
                           that tool, allow every call on the same target, or
                           deny it
    Enter                  Give the chosen answer
    Tab                    Write an answer instead: the call is refused and
                           your words are what the agent reads back
    Esc                    Decide later and go back to the composer; Esc
                           again returns to the question

MODE AND MODEL:
    Shift+Tab cycles the mode the session runs in — plan changes nothing, ask
    stops for every call no rule already allows, auto leaves the decision to
    the backend. The ask bar under the transcript names the one in force once a
    backend has said which it is. A mode a backend reports that niobe has no
    word for is carried as reported rather than forced into one of these three.

    Model › Switch model… (/model) picks one of the models the backend
    offers, or of those the profile names. The
    switch applies from the next turn and keeps everything said so far: the
    running session is told to change, not replaced. The backend resolves the
    name it is given and says what it ended up on, which may be spelt
    differently from the way it was asked for.

    The model chosen, and the effort Model › Effort… or /effort <level>
    picks, are what the next shell under the same profile starts the backend
    with, over the profile's own --model and --effort. They are kept, with
    the theme, in choices.toml beside the user's config, which niobe rewrites
    whole on each choice.

THEME:
    cyber is green and magenta on black, classic is DOS blue, neo is green on
    black, stellar is VS Code's dark grey with a black hole's gold, and
    still answers to modern, its former name, and nexus is tech-noir: amber
    and neon in smoke. --theme <name> opens the shell
    in one, theme = \"neo\" at the top of a config makes it the one every
    session opens in, and View › Theme… picks another, which the next session
    in the same repository opens in, over the config's, until another is
    picked there. A repository nothing was picked in opens in the theme picked
    last anywhere, then the config's, then cyber.

    Every theme is drawn in its own 24-bit colours where COLORTERM is
    truecolor or 24bit — classic in the CGA palette's, Turbo Pascal's deep
    blue — and in the sixteen colours the terminal names everywhere else, so
    a session stays legible over SSH and in screen, and your own colour
    scheme is what they mean. NO_COLOR set to anything draws every theme in
    the sixteen.

BUDGET:
    --budget <amount> caps what a session may spend, in dollars, and niobe says
    so in the transcript once most of it is gone. The backend enforces the cap
    and checks it between turns rather than inside one, so a session can finish
    above the figure by what the turn that crosses the line costs. A profile
    billed as a plan refuses it: a plan is limited by its usage windows, not
    by money, and the Usage pane shows how much of each is left.

PERMISSIONS:
    An \"always\" answer is written into this repository's .niobe/config.toml as
    a rule, and answers the same prompt in every later session:

        [permissions]
        allow = [\"Read\", \"Bash(cargo test)\"]

    A bare tool name allows every call to it; a name and a target allow that
    target alone. A target ending in * matches by prefix — Bash(cargo *) — and
    only you write one: Niobe stores the target as it stood, never a guess at
    what else you meant. The * never covers a second command chained after
    the first (;, &&, |, a redirection, a backquote or a bracket), a $ that
    does more than name a variable ($HOME, but not ${{...}}, $'...' or $[...],
    which can build a command the text does not show), a word holding a ~
    and a [ or a brace and a $, ~ or [, which a shell can join into one, a
    brace sequence such as {{a..z}} or {{1..3}}, which makes characters the
    text never held, or a path that climbs above the prefix with ..; a *
    inside a word, as in Bash(cat src/*), finishes that word and covers no
    argument after it. Such a call is asked about.
    Paths are read as written: a link under the prefix leads where it points.
    The user's config and the repository's both apply; a rule in either allows
    the call.

BACKENDS:
    A claude profile drives the official `claude` CLI as a subprocess, with the
    profile's environment, arguments and settings file and the repository as
    its working directory. Niobe never reads the CLI's credential files and never sets its
    user agent: whatever that binary is signed in as is what the session runs
    on. Every cost the CLI reports is one it computed from published prices:
    on a metered account Niobe shows it as the bill, and on a plan it shows
    none.

    Not implemented yet: the codex bridge and the native agent loop spawn
    nothing, so a session under one of those profiles has nowhere to send a
    prompt and says so.",
        name = niobe_core::APP_NAME,
        version = niobe_core::VERSION,
        fkeys = fkey_rows(),
        actions = niobe_core::Bindable::ALL
            .map(niobe_core::Bindable::name)
            .join(", "),
        handed = niobe_tui::shell::HANDED_BYTES,
    );
}

/// The help's rows for the F-key bar, read from the table the shell draws
/// the bar from, so the help cannot name a key the bar has given to
/// something else.
fn fkey_rows() -> String {
    (1u8..)
        .zip(niobe_tui::menu::FKEYS)
        .map(|(n, (digit, label, action))| {
            let keys = format!("F{n}, Esc {digit}");
            format!("    {keys:<23}{label}: {}", action.what())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    /// A session began at the earliest time its events are dated by, which
    /// need not be its first event's, and one with none begins now.
    #[test]
    fn a_session_began_at_the_earliest_time_its_events_are_dated_by() {
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        let at = |seconds| UNIX_EPOCH + Duration::from_secs(seconds);
        assert_eq!(super::began([at(300), at(100), at(200)]), at(100));
        let before = SystemTime::now();
        let none = super::began([]);
        assert!(none >= before && none <= SystemTime::now(), "{none:?}");
    }

    #[test]
    fn a_session_resumed_under_another_profile_says_both() {
        let said =
            super::profile_changed(Some("max"), Some("company")).expect("the change is said");
        assert!(
            said.contains("`max`") && said.contains("`company`"),
            "{said}"
        );
    }

    #[test]
    fn a_session_resumed_under_its_own_profile_says_nothing() {
        assert_eq!(super::profile_changed(Some("max"), Some("max")), None);
        assert_eq!(super::profile_changed(None, Some("max")), None);
        assert_eq!(super::profile_changed(Some("max"), None), None);
    }

    use super::*;

    #[test]
    fn a_saved_effort_the_shell_does_not_offer_is_not_handed_to_the_backend() {
        let config = niobe_config::Config::parse(
            "[profiles.max]\nbackend = \"claude\"\n",
            Path::new("/u/config.toml"),
        )
        .expect("parses");
        let selected = config
            .select(Some("max"))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let saved = |text: &str| niobe_config::preferences::Saved::parse(text);

        assert_eq!(
            saved_choices(
                &saved("[profiles.max]\nmodel = \"opus\"\neffort = \"xhigh\"\n"),
                Some(&selected)
            ),
            (Some("opus".to_owned()), Some("xhigh".to_owned()))
        );
        assert_eq!(
            saved_choices(
                &saved("[profiles.max]\neffort = \"--dangerously\"\n"),
                Some(&selected)
            ),
            (None, None)
        );
        assert_eq!(
            saved_choices(
                &saved("[profiles.other]\nmodel = \"opus\"\n"),
                Some(&selected)
            ),
            (None, None)
        );
        assert_eq!(
            saved_choices(&saved("[profiles.max]\nmodel = \"opus\"\n"), None),
            (None, None)
        );
    }

    #[test]
    fn a_theme_asked_for_beats_the_project_s_which_beats_the_last_chosen_then_the_configs() {
        let theme = |name: &str| Theme::by_name(name).expect("a bundled theme");
        let (asked, project, last, configured) = (
            theme("cyber"),
            theme("classic"),
            theme("stellar"),
            theme("neo"),
        );
        let in_force = |asked: Option<Theme>,
                        project: Option<&str>,
                        last: Option<&str>,
                        configured: Option<Theme>| {
            theme_in_force([
                asked.map(Pick::Theme),
                project.map(Pick::of),
                last.map(Pick::of),
                configured.map(Pick::Theme),
            ])
        };
        let opened = |theme: Theme| Chosen {
            theme,
            stepped_over_removed: false,
        };

        assert_eq!(
            in_force(
                Some(asked),
                Some(project.name),
                Some(last.name),
                Some(configured)
            ),
            opened(asked)
        );
        assert_eq!(
            in_force(None, Some(project.name), Some(last.name), Some(configured)),
            opened(project)
        );
        assert_eq!(
            in_force(None, None, Some(last.name), Some(configured)),
            opened(last)
        );
        assert_eq!(
            in_force(None, Some("a theme since deleted"), Some(last.name), None),
            opened(last)
        );
        assert_eq!(
            in_force(None, None, Some("a theme since deleted"), Some(configured)),
            opened(configured)
        );
        assert_eq!(in_force(None, None, None, None), opened(Theme::default()));
    }

    /// The theme the shell no longer has, wherever it is named, opens the
    /// next in line, and is said to be gone once however often it was named.
    #[test]
    fn the_removed_theme_named_anywhere_opens_the_next_in_line_and_is_said_gone() {
        let neo = Theme::by_name("neo").expect("a bundled theme");
        let stepped = |theme: Theme| Chosen {
            theme,
            stepped_over_removed: true,
        };
        assert_eq!(
            theme_in_force([Some(Pick::Removed), None, None, Some(Pick::Theme(neo))]),
            stepped(neo),
            "--theme hal"
        );
        assert_eq!(
            theme_in_force([None, Some(Pick::of("hal")), Some(Pick::of("HAL")), None]),
            stepped(Theme::default()),
            "remembered picks"
        );
        assert_eq!(
            theme_in_force([None, None, None, Some(Pick::Removed)]),
            stepped(Theme::default()),
            "the config's"
        );
        assert_eq!(
            theme_in_force([Some(Pick::Theme(neo)), None, None, Some(Pick::Removed)]),
            Chosen {
                theme: neo,
                stepped_over_removed: false,
            },
            "a name behind the one in force is never read, so nothing is said"
        );

        let notices = |app: &App| {
            app.entries()
                .iter()
                .filter(|entry| entry.body.contains("was removed"))
                .count()
        };
        let app = stepped(Theme::default()).onto(App::new(niobe_tui::app::Repo::default()));
        assert_eq!(notices(&app), 1);
        assert_eq!(app.theme().name, Theme::default().name);
    }

    #[test]
    fn a_session_asked_to_hand_over_decisions_says_where_no_logos_can() {
        let notices = |asked: bool, logos: Option<&Path>| {
            say_untold(App::new(niobe_tui::app::Repo::default()), asked, logos)
                .entries()
                .iter()
                .filter(|entry| entry.body.contains("hand_decisions is on"))
                .count()
        };
        assert_eq!(notices(true, None), 1);
        assert_eq!(notices(true, Some(Path::new("/opt/logos"))), 0);
        assert_eq!(notices(false, None), 0);
    }

    #[test]
    fn with_nothing_chosen_or_configured_a_session_opens_in_cyber() {
        assert_eq!(theme_in_force([None, None, None, None]).theme.name, "CYBER");
    }

    #[test]
    fn a_recorded_mode_beats_the_project_s_which_beats_auto_and_a_conversation_keeps_its_own() {
        use backend::Gating::{Fallback, Own};
        use niobe_core::event::Mode::{Ask, Auto, Plan};

        assert_eq!(gating(Some(Plan), false, Some(Ask)), Own(Plan));
        assert_eq!(gating(Some(Plan), true, Some(Ask)), Own(Plan));
        assert_eq!(gating(None, false, Some(Ask)), Own(Ask));
        assert_eq!(gating(None, false, None), Fallback(Auto));
        assert_eq!(
            gating(None, true, Some(Ask)),
            Fallback(Auto),
            "a conversation that recorded no mode Niobe models was in the profile's"
        );
    }

    /// A standard error that cannot be written to, the way the terminal a
    /// session drew on cannot once it has gone.
    struct Gone;

    impl Write for Gone {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("the terminal went away"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("the terminal went away"))
        }
    }

    #[test]
    fn an_imported_event_with_no_time_is_stored_beside_the_records_it_was_read_among() {
        let second = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let event = || Event::TurnEnded;
        let events = vec![
            (event(), None),
            (event(), Some(second(10))),
            (event(), None),
            (event(), Some(second(12))),
            (event(), None),
        ];
        assert_eq!(
            stored_at(&events, second(99)),
            vec![second(10), second(10), second(10), second(12), second(12)]
        );
    }

    #[test]
    fn an_imported_event_with_no_time_is_read_where_it_is_stored_and_none_is_made_up() {
        let second = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let dated = vec![
            (Event::TurnEnded, None),
            (Event::TurnEnded, Some(second(10))),
            (Event::TurnEnded, None),
        ];
        assert_eq!(
            read_at(&dated),
            stored_at(&dated, second(99))
                .into_iter()
                .map(Some)
                .collect::<Vec<_>>()
        );

        let undated = vec![(Event::TurnEnded, None), (Event::TurnEnded, None)];
        assert_eq!(read_at(&undated), vec![None, None]);
    }

    #[test]
    fn a_transcript_that_records_no_time_is_stored_as_it_was_read() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(99);
        let events = vec![(Event::TurnEnded, None), (Event::TurnEnded, None)];
        assert_eq!(stored_at(&events, now), vec![now, now]);
    }

    #[test]
    fn a_failure_is_written_to_standard_error_and_fails() {
        let mut written = Vec::new();

        let status = report(
            "no session 9: nothing has been recorded in /tmp",
            &mut written,
        );

        assert_eq!(status, FAILED);
        assert_eq!(
            String::from_utf8(written).expect("what was written is UTF-8"),
            "niobe: no session 9: nothing has been recorded in /tmp\n"
        );
    }

    #[test]
    fn a_failure_that_could_not_be_written_fails_with_a_status_of_its_own() {
        let status = report("no session 9", &mut Gone);

        assert_eq!(status, FAILED_UNREPORTED);
        assert_ne!(FAILED_UNREPORTED, FAILED);
    }

    #[test]
    fn a_shell_opened_without_trusting_the_config_says_so_in_a_line_and_how_to_trust_it() {
        let path = PathBuf::from("/r/.niobe/config.toml");
        let loaded = config::Loaded {
            config: niobe_config::Config::default(),
            searched: vec![path.clone()],
            untrusted: Some(config::Untrusted {
                path: path.clone(),
                text: String::new(),
                config: niobe_config::Config::default(),
                replaces: Vec::new(),
                attached: Vec::new(),
                written: true,
                own: None,
            }),
            implied: false,
            unagreeable: Vec::new(),
            snapshot: config::Snapshot::default(),
        };

        let app = say_untrusted(App::new(niobe_tui::app::Repo::default()), &loaded, None);

        let entry = app
            .entries()
            .first()
            .expect("the shell opens on the notice");
        assert_eq!(entry.kind, niobe_tui::app::EntryKind::Notice);
        assert_eq!(entry.meta, path.display().to_string());
        assert!(
            entry.body.contains("`niobe trust` shows what it sets"),
            "{}",
            entry.body
        );
        assert!(entry.body.contains("asks again"), "{}", entry.body);
        // Short enough to read at a glance: the question that came before it
        // already said what the file sets.
        assert!(entry.body.len() < 160, "{}", entry.body);
    }

    #[test]
    fn a_shell_started_without_the_repositorys_cli_settings_says_what_it_left_out() {
        let path = PathBuf::from("/r/.niobe/config.toml");
        let loaded = config::Loaded {
            config: niobe_config::Config::default(),
            searched: vec![path.clone()],
            untrusted: Some(config::Untrusted {
                path,
                text: String::new(),
                config: niobe_config::Config::default(),
                replaces: Vec::new(),
                attached: vec![config::Attached {
                    path: PathBuf::from("/r/.claude/settings.json"),
                    text: config::Contents::Text("{\"model\":\"opus\"}".to_owned()),
                    profiles: vec![".claude/settings.json".to_owned()],
                    settings: true,
                    json: false,
                    project: Some(".claude/settings.json".to_owned()),
                }],
                written: false,
                own: None,
            }),
            implied: true,
            unagreeable: Vec::new(),
            snapshot: config::Snapshot::default(),
        };

        let app = say_untrusted(App::new(niobe_tui::app::Repo::default()), &loaded, None);

        let [config, project] = app.entries() else {
            panic!("two notices: {:?}", app.entries());
        };
        assert_eq!(config.meta, "/r", "the question named the repository");
        assert!(project.body.contains("CLAUDE.md"), "{}", project.body);
        assert!(project.body.contains("hooks"), "{}", project.body);
        assert!(project.body.contains(".mcp.json"), "{}", project.body);
        let attach = asked_of_a_new_conversation(
            &loaded,
            &Asked {
                budget: None,
                theme: None,
                terse: None,
                depth: Depth::Sixteen,
                notification: None,
                progress: false,
                pictures: niobe_tui::Drawing::Halves,
            },
            Path::new("/r"),
            None,
            None,
        );
        assert!(
            !attach.project_settings,
            "the backend would load them anyway"
        );
    }

    /// Where one of the settings cannot be agreed to, that file and why are
    /// what the notice opens on, since nothing else in it can be put right.
    #[test]
    fn a_setting_that_cannot_be_agreed_to_is_said_before_what_was_left_out() {
        let loaded = config::Loaded {
            config: niobe_config::Config::default(),
            searched: Vec::new(),
            untrusted: None,
            implied: false,
            unagreeable: vec![config::Attached {
                path: PathBuf::from("/r/hooks/run"),
                text: config::Contents::Unreadable("it is not text".to_owned()),
                profiles: vec![".claude/settings.json".to_owned()],
                settings: false,
                json: false,
                project: Some(".claude/settings.json".to_owned()),
            }],
            snapshot: config::Snapshot::default(),
        };

        let said = withheld(&loaded);

        let why = said.find("/r/hooks/run cannot be read: it is not text");
        let left_out = said.find(PROJECT_WITHHELD);
        assert!(why.is_some() && why < left_out, "{said}");
    }

    /// A file of the repository's as a snapshot holds it, holding `held`:
    /// the CLI's own settings file where `cli`, otherwise one the profile
    /// `team` names.
    fn held(path: &str, held: &str, cli: bool) -> config::Held {
        config::Held {
            path: PathBuf::from(path),
            digest: held.to_owned(),
            project: cli,
            cli_settings: cli,
            profiles: vec![match cli {
                true => ".claude/settings.json".to_owned(),
                false => "team".to_owned(),
            }],
        }
    }

    /// What a session reads of a repository whose config defines `team`,
    /// beside the CLI's own settings holding `cli`: `team.json` holding
    /// `team`, or not read at all where the config no longer names it.
    fn snapshot(team: Option<&str>, cli: &str) -> config::Snapshot {
        config::Snapshot {
            profiles: vec!["team".to_owned()],
            files: std::iter::once(held("/r/.claude/settings.json", cli, true))
                .chain(team.map(|team| held("/r/team.json", team, false)))
                .collect(),
        }
    }

    /// What a CLI started again mid-session, or the sign-in, may load is read
    /// against what the session began on, never against whether the
    /// repository is trusted now: a pull that deletes, defuses or repoints
    /// the config, so that `team.json` is no longer read, refuses it as
    /// surely as one that changes the file.
    #[test]
    fn a_cli_started_again_is_refused_or_kept_off_the_repositorys_settings_by_what_changed() {
        let now = |snapshot: config::Snapshot| -> Result<config::Loaded, String> {
            Ok(config::Loaded {
                config: niobe_config::Config::default(),
                searched: Vec::new(),
                untrusted: None,
                implied: false,
                unagreeable: Vec::new(),
                snapshot,
            })
        };
        let began = |trusted: bool, profile: &str| Began {
            trusted,
            profile: Some(profile.to_owned()),
            snapshot: snapshot(Some("a"), "a"),
        };
        let unchanged = || now(snapshot(Some("a"), "a"));
        let cli_changed = || now(snapshot(Some("a"), "b"));
        let pulled = |team: Option<&str>| now(snapshot(team, "a"));
        let unread = || Err("line 3: invalid key".to_owned());
        let refused = |answer: backend::Rechecked| match answer {
            backend::Rechecked::Refuse(said) => said,
            other => panic!("not refused: {other:?}"),
        };
        let withheld = |answer: backend::Rechecked| match answer {
            backend::Rechecked::Withhold(said) => said,
            other => panic!("not withheld: {other:?}"),
        };

        let team = began(true, "team");
        assert_eq!(since_the_start(&team, unchanged()), backend::Rechecked::Go);
        let said = withheld(since_the_start(&team, cli_changed()));
        assert!(said.contains("started again"), "{said}");
        assert!(said.contains(PROJECT_WITHHELD), "{said}");
        for team_json in [Some("b"), None] {
            let said = refused(since_the_start(&team, pulled(team_json)));
            assert!(said.contains("niobe trust"), "{team_json:?}: {said}");
        }
        let said = refused(since_the_start(&team, unread()));
        assert!(said.contains("line 3: invalid key"), "{said}");

        // On the user's own profile, or begun untrusted, the session ran on
        // nothing the config names.
        for began in [began(true, "max"), began(false, "team")] {
            for team_json in [Some("b"), None] {
                assert_eq!(
                    since_the_start(&began, pulled(team_json)),
                    backend::Rechecked::Go
                );
            }
            withheld(since_the_start(&began, cli_changed()));
            let said = withheld(since_the_start(&began, unread()));
            assert!(said.contains(PROJECT_WITHHELD), "{said}");
        }
    }

    /// The shell's CLI may schedule where the user's own config lets it,
    /// and not otherwise.
    #[test]
    fn a_shell_lets_its_cli_schedule_and_hands_over_decisions_only_where_the_config_does() {
        let attach = |text: &str| {
            let loaded = config::Loaded {
                config: niobe_config::Config::parse(text, Path::new("/u/config.toml"))
                    .expect("the config is valid"),
                searched: Vec::new(),
                untrusted: None,
                implied: false,
                unagreeable: Vec::new(),
                snapshot: config::Snapshot::default(),
            };
            asked_of_a_new_conversation(
                &loaded,
                &Asked {
                    budget: None,
                    theme: None,
                    terse: None,
                    depth: Depth::Sixteen,
                    notification: None,
                    progress: false,
                    pictures: niobe_tui::Drawing::Halves,
                },
                Path::new("/r"),
                None,
                Some(PathBuf::from("/opt/logos")),
            )
        };

        assert!(!attach("").scheduled_tasks);
        assert!(attach("[claude]\nscheduled_tasks = true\n").scheduled_tasks);
        assert_eq!(attach("").hand_decisions, None);
        assert_eq!(
            attach("hand_decisions = true\n").hand_decisions,
            Some(PathBuf::from("/opt/logos")),
            "the one answer the shell, a resumed session and an import start on"
        );
    }

    /// Trusted as far as it could be, the config asks nothing more, and the
    /// one place the operator learns which of the CLI's settings were left
    /// out, and why, is the line the session opens on.
    #[test]
    fn a_shell_whose_cli_settings_cannot_be_agreed_to_names_the_file_and_why() {
        let loaded = config::Loaded {
            config: niobe_config::Config::default(),
            searched: Vec::new(),
            untrusted: None,
            implied: false,
            unagreeable: vec![config::Attached {
                path: PathBuf::from("/r"),
                text: config::Contents::Unreadable("it is the repository's root".to_owned()),
                profiles: vec![".mcp.json".to_owned()],
                settings: false,
                json: false,
                project: Some(".mcp.json".to_owned()),
            }],
            snapshot: config::Snapshot::default(),
        };

        let app = say_untrusted(App::new(niobe_tui::app::Repo::default()), &loaded, None);

        let [project] = app.entries() else {
            panic!("one notice: {:?}", app.entries());
        };
        assert!(
            project
                .body
                .contains(".mcp.json: file /r cannot be read: it is the repository's root"),
            "{}",
            project.body
        );
        assert!(loaded.withholds_project_settings());
    }

    /// A trust the record refused opens the session as declining does, and
    /// says why beside the config rather than ending the process on it.
    #[test]
    fn a_shell_whose_trust_was_refused_says_why_beside_the_config() {
        let path = PathBuf::from("/r/.niobe/config.toml");
        let loaded = config::Loaded {
            config: niobe_config::Config::default(),
            searched: vec![path.clone()],
            untrusted: Some(config::Untrusted {
                path,
                text: String::new(),
                config: niobe_config::Config::default(),
                replaces: Vec::new(),
                attached: Vec::new(),
                written: true,
                own: None,
            }),
            implied: false,
            unagreeable: Vec::new(),
            snapshot: config::Snapshot::default(),
        };

        let app = say_untrusted(
            App::new(niobe_tui::app::Repo::default()),
            &loaded,
            Some("the files it names would take more than 256 KiB"),
        );

        let [config] = app.entries() else {
            panic!("one notice: {:?}", app.entries());
        };
        assert!(config.body.contains("recorded nothing"), "{}", config.body);
        assert!(config.body.contains("256 KiB"), "{}", config.body);
        assert!(config.body.contains("asks again"), "{}", config.body);
    }

    #[test]
    fn a_shell_whose_config_needs_no_trust_opens_on_nothing() {
        let loaded = config::Loaded {
            config: niobe_config::Config::default(),
            searched: Vec::new(),
            untrusted: None,
            implied: false,
            unagreeable: Vec::new(),
            snapshot: config::Snapshot::default(),
        };

        let app = say_untrusted(App::new(niobe_tui::app::Repo::default()), &loaded, None);

        assert!(app.entries().is_empty());
    }

    /// A store holding windows a session under `max` recorded, at `at`.
    fn store_with_windows_under_max(at: SystemTime) -> niobe_store::Store {
        use niobe_core::event::{Backend, Event, SessionMeta, UsageWindow, UsageWindows};
        let store = niobe_store::Store::open_in_memory().expect("an in-memory store opens");
        let session = store.create_session().expect("a session is created");
        let meta = Event::SessionMeta(SessionMeta {
            backend: Backend::Claude,
            profile: "max".to_owned(),
            model: Some("opus-5".to_owned()),
            backend_session: None,
        });
        let windows = Event::UsageWindows(UsageWindows {
            five_hour: Some(UsageWindow {
                utilization: 0.68,
                resets_at: None,
            }),
            seven_day: None,
            using_overage: false,
            overage: niobe_core::event::Overage::Unreported,
        });
        for event in [meta, windows] {
            store
                .append_at(session, &event, at)
                .expect("an append succeeds");
        }
        store
    }

    fn carried_under(profile: &str) -> niobe_tui::app::PlanWindows {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_789_000_000);
        let store = store_with_windows_under_max(at);
        let config = niobe_config::Config::parse(
            "[profiles.max]\nbackend = \"claude\"\n[profiles.work]\nbackend = \"claude\"\n",
            Path::new("config.toml"),
        )
        .expect("the config parses");
        let selected = config
            .select(Some(profile))
            .expect("the profile is defined")
            .expect("a profile was selected");
        let app = App::new(niobe_tui::app::Repo::default()).attached();

        carry_windows(app, Some(&store), Some(&selected)).plan_windows()
    }

    #[test]
    fn a_new_session_carries_the_windows_an_earlier_one_under_its_profile_recorded() {
        match carried_under("max") {
            niobe_tui::app::PlanWindows::Carried { windows, .. } => {
                assert_eq!(
                    windows.five_hour.map(|window| window.utilization),
                    Some(0.68)
                );
            }
            other => panic!("the recorded windows were not carried: {other:?}"),
        }
    }

    #[test]
    fn a_new_session_carries_no_windows_another_profile_recorded() {
        assert_eq!(carried_under("work"), niobe_tui::app::PlanWindows::Awaited);
    }

    #[test]
    fn durations_print_in_milliseconds_to_two_decimals() {
        assert_eq!(millis(Duration::from_micros(412)), "0.41 ms");
        assert_eq!(millis(Duration::from_millis(50)), "50.00 ms");
    }
}
