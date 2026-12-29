// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The menus and the F-key bar: everything the shell can be asked to do, and
//! the key that does each.
//!
//! The menus are the whole catalogue, each item with the key or command that
//! reaches it without the menu; the F-key bar is the ten used most. Both are
//! read from the tables here, so an action cannot be in the bar and missing
//! from the menus, and the menu cannot name a key the bar does something else
//! with. `niobe --help` prints its F-keys from the same table, with what each
//! action does in [`Action::what`]'s words.
//!
//! What is here is what each entry is called, where it is drawn and how the
//! cursor moves through an open menu. What an action does is
//! [`crate::app::App`]'s, because it is done to the session.

use crate::screen::Screen;
use niobe_core::event::SlashCommand;

/// Something the operator can ask of the shell from a menu or an F-key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Says what this program is and which release it is.
    About,
    /// Shows what the session runs under and the config files it was read
    /// from.
    Settings,
    /// Shows the standing answers permission prompts are answered with.
    Permissions,
    /// Signs the backend in again, with its own CLI's sign-in, where the
    /// session has one to run; says how to otherwise.
    SignIn,
    /// Says how to sign the backend out, which only its own CLI does.
    SignOut,
    /// The backend's own health check.
    Doctor,
    /// Ends the session.
    Quit,
    /// Starts a conversation with empty context in the same session.
    NewSession,
    /// Has the backend summarise the conversation to free context.
    Compact,
    /// Opens the history dialog on the sessions, to carry an earlier one on.
    Resume,
    /// Opens the history dialog on the prompts sent before.
    History,
    /// Going back to an earlier point in the session.
    Rewind,
    /// Lists the questions the agent asked in its replies rather than
    /// through the question dialog, to answer one.
    Questions,
    /// Stops the turn that is running.
    Stop,
    /// Copies the transcript to the clipboard.
    Export,
    /// Opens the Memory view: every file the agent is given as memory —
    /// the user's, each directory's, their imports and the backend's notes.
    Memory,
    /// Starts naming a file for the prompt.
    AddFile,
    /// Lists the backend's MCP servers, as it last reported them.
    Mcp,
    /// Opens the list of models the backend offers, or the profile names.
    SwitchModel,
    /// Moves the session to the next permission mode.
    CycleMode,
    /// Opens the list of effort levels.
    Effort,
    /// Opens a search through the transcript.
    Find,
    /// Opens every cut diff, or cuts them again.
    Diff,
    /// Groups each turn's sub-agent rows under their agent, or interleaves
    /// them again.
    GroupByAgent,
    /// Leaves the transcript's routine entries out, or shows them again.
    NotableOnly,
    /// Narrows the transcript to one sub-agent's entries, or draws them all
    /// again.
    OneAgent,
    /// Shows every session recorded here, folded: what was built and how
    /// it went.
    Overview,
    /// Shows what every request of a fresh conversation carries, part by
    /// part and file by file.
    BaseContext,
    /// Shows a pane of the right-hand stack, or hides it.
    Pane(SidePane),
    /// Opens the list of themes.
    Theme,
    /// Lists the keys the shell answers to.
    Shortcuts,
    /// Starts a backend command in the prompt, with the list of them open.
    Commands,
    /// Opens the page each release is described on.
    ReleaseNotes,
    /// Copies the diagnostics block and opens the page an issue is filed on.
    ReportBug,
    /// Puts a view of the shell on screen.
    Screen(crate::screen::Screen),
}

impl Action {
    /// What it does, in the few words `niobe --help` prints beside the key
    /// that does it, so the help cannot describe an F-key the bar has since
    /// given to something else.
    pub const fn what(self) -> &'static str {
        match self {
            Action::About => "say what this program is and which release",
            Action::Settings => "the profile and config files in force",
            Action::Permissions => "the standing answers prompts are given",
            Action::SignIn => "sign the backend in again with its own CLI",
            Action::SignOut => "say how the backend signs out",
            Action::Doctor => "the backend's own health check",
            Action::Quit => "end the session",
            Action::NewSession => "start over with empty context, as /clear",
            Action::Compact => "have the backend summarise, as /compact",
            Action::Resume => "carry an earlier session on",
            Action::History => "the prompts sent before",
            Action::Rewind => "put the files back as they were before a prompt",
            Action::Questions => "list the questions the agent asked in its replies, to answer one",
            Action::Stop => "stop the running turn",
            Action::Export => "copy the transcript to the clipboard",
            Action::Memory => "show what the agent is told and remembers",
            Action::AddFile => "name a file for the prompt",
            Action::Mcp => "list the MCP servers, why one failed, and reconnect one",
            Action::SwitchModel => "pick one of the models the backend offers",
            Action::CycleMode => "the next permission mode",
            Action::Effort => "pick an effort level",
            Action::Find => "search the transcript",
            Action::Diff => "open every cut diff and whole command, or cut them again",
            Action::GroupByAgent => "group sub-agent rows by agent",
            Action::NotableOnly => "leave routine entries out of the transcript",
            Action::OneAgent => "show one sub-agent's entries alone, or all of them again",
            Action::Overview => "what every session here built and how it went",
            Action::BaseContext => "what every prompt carries, part by part and file by file",
            Action::Pane(_) => "show or hide that pane",
            Action::Theme => "pick the palette the shell draws in",
            Action::Shortcuts => "list the keys the shell answers to",
            Action::Commands => "the backend's commands and skills",
            Action::ReleaseNotes => "open the page releases are described on",
            Action::ReportBug => "copy the diagnostics and open the page an issue is filed on",
            Action::Screen(crate::screen::Screen::Session) => "the transcript and the prompt",
            Action::Screen(crate::screen::Screen::Editor) => {
                "browse and read the repository's files"
            }
            Action::Screen(crate::screen::Screen::Logos) => {
                "the code graph Logos keeps, and what it knows of each part"
            }
            Action::Screen(crate::screen::Screen::Terminal) => {
                "your own shell, which every key but the F-keys goes to"
            }
        }
    }
}

/// A pane of the right-hand stack, which the View menu shows and hides. Each
/// is shown until it is hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SidePane {
    /// The plan's windows, the tokens and the context.
    Usage,
    /// The branch, the commits made since the session began — grouped by
    /// whether they are pushed — and the working tree.
    Changes,
}

impl SidePane {
    /// Every pane of the stack, top to bottom.
    pub const ALL: [SidePane; 2] = [SidePane::Usage, SidePane::Changes];
}

/// One line of a menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item {
    /// What it is called.
    pub label: &'static str,
    /// Which character of the label is its hot key, counted in characters.
    /// Not always the first: two items of one menu may start alike.
    pub hot: usize,
    /// The key or command that does the same without the menu, or nothing.
    pub keys: &'static str,
    /// What it does.
    pub action: Action,
}

impl Item {
    /// Its hot key, lower-cased.
    pub fn hot_key(&self) -> Option<char> {
        self.label
            .chars()
            .nth(self.hot)
            .map(|c| c.to_ascii_lowercase())
    }
}

/// One menu of the bar: its name, whose first letter opens it, and its
/// items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Menu {
    /// What the bar calls it.
    pub name: &'static str,
    /// What it holds, top to bottom.
    pub items: &'static [Item],
}

const fn item(label: &'static str, hot: usize, keys: &'static str, action: Action) -> Item {
    Item {
        label,
        hot,
        keys,
        action,
    }
}

/// The menus, left to right. Each name's first letter opens it after Esc or
/// with Alt, and no two start alike.
///
/// A backend command is named by the command the backend runs it with: it is
/// what the menu sends, and what typing it at the start of a prompt does.
pub const MENUS: [Menu; 6] = [
    Menu {
        name: "Niobe",
        items: &[
            item("About", 0, "", Action::About),
            item("Settings", 0, "F9", Action::Settings),
            item("Permissions", 0, "", Action::Permissions),
            item("Login", 0, "/login", Action::SignIn),
            item("Doctor", 0, "/doctor", Action::Doctor),
            item("Quit", 0, "F10", Action::Quit),
        ],
    },
    Menu {
        name: "Session",
        items: &[
            item("New session", 0, "/clear", Action::NewSession),
            item("Compact context", 0, "/compact", Action::Compact),
            item("Resume…", 0, "", Action::Resume),
            item("History…", 0, "Ctrl+R", Action::History),
            item("Find in transcript", 0, "Ctrl+F", Action::Find),
            item("Rewind files…", 2, "F6", Action::Rewind),
            item("Questions asked…", 0, "/questions", Action::Questions),
            item("Stop current run", 0, "Esc", Action::Stop),
            item("Export transcript", 0, "", Action::Export),
        ],
    },
    Menu {
        name: "Context",
        items: &[
            item("Memory…", 0, "F8", Action::Memory),
            item("Add file…", 0, "@", Action::AddFile),
            item("MCP servers", 1, "F7  /mcp", Action::Mcp),
        ],
    },
    Menu {
        name: "Model",
        items: &[
            item("Switch model…", 0, "/model", Action::SwitchModel),
            item("Next mode", 0, "⇧Tab", Action::CycleMode),
            item("Effort…", 0, "/effort", Action::Effort),
        ],
    },
    Menu {
        name: "View",
        items: &[
            item("Session", 0, "F2  Ctrl+L", Action::Screen(Screen::Session)),
            item("Editor", 0, "F3  Ctrl+L", Action::Screen(Screen::Editor)),
            item("Logos", 0, "F4  Ctrl+L", Action::Screen(Screen::Logos)),
            item(
                "Terminal",
                2,
                "F5  Ctrl+L",
                Action::Screen(Screen::Terminal),
            ),
            item("Diff", 0, "Ctrl+T", Action::Diff),
            item("Group by agent", 0, "a", Action::GroupByAgent),
            item("Notable only", 0, "n", Action::NotableOnly),
            item("Just one agent…", 0, "s", Action::OneAgent),
            item("Project overview…", 0, "o", Action::Overview),
            item("Base context…", 0, "b", Action::BaseContext),
            item("Usage pane", 0, "", Action::Pane(SidePane::Usage)),
            item("Changes pane", 0, "", Action::Pane(SidePane::Changes)),
            item("Theme…", 0, "", Action::Theme),
        ],
    },
    Menu {
        name: "Help",
        items: &[
            item("Shortcuts", 0, "F1", Action::Shortcuts),
            item("Commands & skills", 0, "/", Action::Commands),
            item("Release notes", 0, "", Action::ReleaseNotes),
            item("Report a bug", 9, "", Action::ReportBug),
        ],
    },
];

/// What the menus call the item that performs `action`, where one does.
pub fn label(action: Action) -> Option<&'static str> {
    MENUS
        .iter()
        .flat_map(|menu| menu.items)
        .find(|item| item.action == action)
        .map(|item| item.label)
}

/// A command the shell answers itself when a prompt is that command, so that
/// typing it does what its menu item and its F-key do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Typed {
    /// The command, without its `/`.
    pub name: &'static str,
    /// What it does.
    pub action: Action,
    /// Whether the action is the backend's own command of that name, sent to
    /// it: then what is typed after the name goes with it, and the command is
    /// refused where the backend does not list it or a turn is running, as
    /// the menu item refuses it. Otherwise the action is the shell's own, and
    /// the name with anything after it goes to the backend as typed.
    pub backend: bool,
}

const fn typed(name: &'static str, action: Action, backend: bool) -> Typed {
    Typed {
        name,
        action,
        backend,
    }
}

/// Every command typed at the start of a prompt that the shell answers as
/// one of its actions: those the menus name as an item's command, and the
/// names Claude Code gives the dialogs the shell has instead of its own —
/// `/model`, `/memory`, `/mcp`, `/resume`, `/help`, `/config`, `/status`,
/// `/permissions`, `/export`, `/bug`, `/release-notes`, `/login`, `/logout`,
/// `/theme`, `/exit` and `/quit`, none of which the CLI lists to a session
/// it is driven in.
///
/// One table, so a command and the menu item that does the same cannot drift
/// apart: whichever way the operator asks, the action runs one path. A
/// command not here goes to the backend as typed.
pub const TYPED: [Typed; 26] = [
    typed("bug", Action::ReportBug, false),
    typed("clear", Action::NewSession, true),
    typed("compact", Action::Compact, true),
    typed("config", Action::Settings, false),
    typed("doctor", Action::Doctor, true),
    typed("editor", Action::Screen(Screen::Editor), false),
    typed("effort", Action::Effort, true),
    typed("exit", Action::Quit, false),
    typed("export", Action::Export, false),
    typed("help", Action::Shortcuts, false),
    typed("login", Action::SignIn, false),
    typed("logos", Action::Screen(Screen::Logos), false),
    typed("logout", Action::SignOut, false),
    typed("mcp", Action::Mcp, false),
    typed("memory", Action::Memory, false),
    typed("model", Action::SwitchModel, false),
    typed("permissions", Action::Permissions, false),
    typed("questions", Action::Questions, false),
    typed("quit", Action::Quit, false),
    typed("release-notes", Action::ReleaseNotes, false),
    typed("resume", Action::Resume, false),
    typed("rewind", Action::Rewind, false),
    typed("session", Action::Screen(Screen::Session), false),
    typed("status", Action::Settings, false),
    typed("terminal", Action::Screen(Screen::Terminal), false),
    typed("theme", Action::Theme, false),
];

/// The command `prompt` is, where the shell answers it, with what was typed
/// after the name: the prompt opens with `/` and a name in [`TYPED`], and
/// holds nothing after it unless the command is the backend's own.
pub fn typed_command(prompt: &str) -> Option<(Typed, Option<&str>)> {
    let command = prompt.strip_prefix('/')?;
    let (name, rest) = match command.split_once(char::is_whitespace) {
        Some((name, rest)) => (name, rest.trim()),
        None => (command, ""),
    };
    let found = TYPED.into_iter().find(|typed| typed.name == name)?;
    match (rest.is_empty(), found.backend) {
        (true, _) => Some((found, None)),
        (false, true) => Some((found, Some(rest))),
        (false, false) => None,
    }
}

/// The commands in [`TYPED`] the shell answers itself, and `/btw`, which
/// takes words no action does ([`crate::aside`]), as the list under a `/`
/// offers them beside the backend's, each described by what it does.
///
/// The `claude` CLI lists none of these to a session it is driven in, so
/// without them `/mem` would open no list for Tab to complete. The backend's
/// own commands in [`TYPED`] are left out: offered here, a command the
/// backend does not list would be completed only to be refused.
pub(crate) fn own_commands() -> &'static [SlashCommand] {
    static OWN: std::sync::LazyLock<Vec<SlashCommand>> = std::sync::LazyLock::new(|| {
        let mut own: Vec<SlashCommand> = TYPED
            .iter()
            .filter(|typed| !typed.backend)
            .map(|typed| SlashCommand {
                name: typed.name.to_owned(),
                description: typed.action.what().to_owned(),
                argument_hint: None,
                mid_prompt: false,
            })
            .collect();
        own.push(crate::aside::command());
        own.sort_by(|a, b| a.name.cmp(&b.name));
        own
    });
    &OWN
}

/// The F-key bar, F1 to F10: the digit that follows Esc for each, `0` being
/// F10, what the bar calls it and what it does.
pub const FKEYS: [(&str, &str, Action); 10] = [
    ("1", "Help", Action::Shortcuts),
    ("2", "Session", Action::Screen(Screen::Session)),
    ("3", "Editor", Action::Screen(Screen::Editor)),
    ("4", "Logos", Action::Screen(Screen::Logos)),
    ("5", "Term", Action::Screen(Screen::Terminal)),
    ("6", "Rewind", Action::Rewind),
    ("7", "MCP", Action::Mcp),
    ("8", "Memory", Action::Memory),
    ("9", "Settings", Action::Settings),
    ("0", "Quit", Action::Quit),
];

/// What the F-key bar starts with: the key that stops a running turn, which
/// is also the key that makes each digit after it the F-key of that number.
///
/// The bar names Esc and a digit rather than F1 to F10 because on a Mac the
/// top row is media keys unless Fn is held or the system is set to send
/// function keys, so an F-key the bar named would not reach the shell on a
/// default setup. Esc and a digit reach every terminal as two plain bytes, and
/// the F-keys still work where they arrive.
pub const STOP: (&str, &str) = ("Esc", "Stop");

/// What F-key `n` does, F1 to F10.
pub fn fkey(n: u8) -> Option<Action> {
    let at = match n {
        10 => 9,
        n => usize::from(n).checked_sub(1)?,
    };
    FKEYS.get(at).map(|(_, _, action)| *action)
}

/// The menu a letter opens, by its name's first letter, ignoring case.
pub fn menu_of(letter: char) -> Option<usize> {
    let letter = letter.to_ascii_lowercase();
    MENUS.iter().position(|menu| {
        menu.name
            .chars()
            .next()
            .is_some_and(|first| first.to_ascii_lowercase() == letter)
    })
}

/// Where each menu's name is drawn on the bar: its first column and its
/// width, a column of space either side of the name included, so an open
/// menu's name is drawn as a block and a click a column off its name still
/// lands on it.
pub fn title_columns() -> [(u16, u16); MENUS.len()] {
    let mut columns = [(0, 0); MENUS.len()];
    let mut at: u16 = 0;
    for (slot, menu) in columns.iter_mut().zip(MENUS) {
        let width = u16::try_from(menu.name.chars().count() + 2).unwrap_or(u16::MAX);
        *slot = (at, width);
        at = at.saturating_add(width);
    }
    columns
}

/// The menu whose name is drawn at `column` of the bar.
pub fn title_at(column: u16) -> Option<usize> {
    title_columns()
        .iter()
        .position(|(start, width)| (*start..start.saturating_add(*width)).contains(&column))
}

/// Columns the Esc key and its label take at the start of the F-key bar, the
/// column after them included.
pub fn stop_columns() -> u16 {
    let (key, label) = STOP;
    u16::try_from(key.chars().count() + label.chars().count() + 1).unwrap_or(u16::MAX)
}

/// How wide each of the ten keys is drawn on an F-key bar `width` wide.
///
/// Each key is as wide as its digit, its label and a column after them — but
/// the last, which ends at the bar's edge and needs no column to stand off
/// the next — and
/// whatever the bar has over that is shared out evenly, the first keys taking
/// the columns that do not divide. Sized to their labels rather than in equal
/// slots, all ten are whole on the narrowest terminal the shell draws in,
/// where equal slots would cut the longest. Narrower than that, the keys
/// share what there is and their labels are cut.
pub fn fkey_widths(width: u16) -> [u16; FKEYS.len()] {
    fkey_widths_for(width, &default_labels())
}

/// The key each of the ten is drawn with where nothing was rebound: the
/// digit that follows Esc.
pub fn default_labels() -> [String; FKEYS.len()] {
    FKEYS.map(|(digit, _, _)| digit.to_owned())
}

/// The action an F-key slot's bar entry belongs to, as a rebindable action:
/// the one a config's `[keys]` table names it by.
pub fn bindable(action: Action) -> Option<niobe_core::Bindable> {
    niobe_core::Bindable::ALL
        .into_iter()
        .find(|bound| fkey(bound.slot()) == Some(action))
}

/// [`fkey_widths`], with each key drawn as `keys` says rather than as its
/// digit, so that a key rebound to one that is wider is given the room.
pub fn fkey_widths_for(width: u16, keys: &[String; FKEYS.len()]) -> [u16; FKEYS.len()] {
    let natural = std::array::from_fn(|at| {
        let label = FKEYS.get(at).map_or("", |(_, label, _)| *label);
        let key = keys.get(at).map_or(0, |key| key.chars().count());
        u16::try_from(key + label.chars().count() + fkey_gap(at)).unwrap_or(u16::MAX)
    });
    let room = width.saturating_sub(stop_columns());
    let count = u16::try_from(FKEYS.len()).unwrap_or(u16::MAX);
    let needed: u16 = natural.iter().sum();
    let Some(spare) = room.checked_sub(needed) else {
        return [room / count; FKEYS.len()];
    };
    let mut widths = natural;
    for (at, width) in (0u16..).zip(widths.iter_mut()) {
        *width += spare / count + u16::from(at < spare % count);
    }
    widths
}

/// The column drawn after the key at `at` to stand it off the next: one for
/// every key but the last.
pub fn fkey_gap(at: usize) -> usize {
    usize::from(at + 1 < FKEYS.len())
}

/// What a click at `column` of an F-key bar `width` wide presses.
pub fn fkey_at(width: u16, column: u16) -> Option<Action> {
    fkey_at_for(width, column, &default_labels())
}

/// [`fkey_at`], for a bar whose keys are drawn as `keys` says.
pub fn fkey_at_for(width: u16, column: u16, keys: &[String; FKEYS.len()]) -> Option<Action> {
    let mut start = stop_columns();
    if column < start {
        return Some(Action::Stop);
    }
    for ((_, _, action), key) in FKEYS.iter().zip(fkey_widths_for(width, keys)) {
        if column < start.saturating_add(key) {
            return Some(*action);
        }
        start = start.saturating_add(key);
    }
    None
}

/// An open menu, and the item its cursor is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Open {
    /// Which menu, by its place on the bar.
    pub menu: usize,
    /// Which of its items the cursor is on.
    pub item: usize,
}

impl Open {
    /// Menu `menu`, with the cursor on its first item.
    pub fn at(menu: usize) -> Self {
        Open {
            menu: menu.min(MENUS.len() - 1),
            item: 0,
        }
    }

    /// The menu that is open.
    pub fn menu(&self) -> &'static Menu {
        &MENUS[self.menu.min(MENUS.len() - 1)]
    }

    /// The item the cursor is on.
    pub fn item(&self) -> Option<&'static Item> {
        self.menu().items.get(self.item)
    }

    /// The menu to the left, or the last from the first.
    pub fn left(self) -> Self {
        Self::at((self.menu + MENUS.len() - 1) % MENUS.len())
    }

    /// The menu to the right, or the first from the last.
    pub fn right(self) -> Self {
        Self::at((self.menu + 1) % MENUS.len())
    }

    /// The cursor one item up, round to the last from the first.
    pub fn up(self) -> Self {
        let count = self.menu().items.len().max(1);
        Open {
            item: (self.item + count - 1) % count,
            ..self
        }
    }

    /// The cursor one item down, round to the first from the last.
    pub fn down(self) -> Self {
        let count = self.menu().items.len().max(1);
        Open {
            item: (self.item + 1) % count,
            ..self
        }
    }

    /// The cursor on the item whose hot key is `letter`, or where it was if
    /// none is.
    ///
    /// The letter moves the cursor and runs nothing: Enter does. A menu
    /// opens on Esc and a letter, and an operator who pressed Esc and went on
    /// typing a word would otherwise run whatever its letters named — a
    /// `/clear` of the conversation among them.
    pub fn to_letter(self, letter: char) -> Self {
        let letter = letter.to_ascii_lowercase();
        match self
            .menu()
            .items
            .iter()
            .position(|item| item.hot_key() == Some(letter))
        {
            Some(item) => Open { item, ..self },
            None => self,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An item whose whole effect was a line saying where to go instead —
    /// the sub-agents listed at the transcript's foot, the plan's windows the
    /// Usage pane already draws, a `/hooks` the backend lists to no session
    /// niobe drives — taught that the menus are decoration, so none is
    /// offered, by the menus or as a typed command.
    #[test]
    fn the_menus_offer_no_item_that_only_says_where_to_go_instead() {
        let labels: Vec<&str> = MENUS
            .iter()
            .flat_map(|menu| menu.items)
            .map(|item| item.label)
            .collect();

        for gone in ["Sub-agents", "Hooks", "Cost & usage"] {
            assert!(
                !labels.contains(&gone),
                "{gone} is still offered: {labels:?}"
            );
        }
        assert!(typed_command("/hooks").is_none());
    }

    #[test]
    fn claude_codes_names_for_what_the_shell_has_its_own_of_are_the_shells() {
        for (name, action) in [
            ("/permissions", Action::Permissions),
            ("/status", Action::Settings),
            ("/export", Action::Export),
            ("/bug", Action::ReportBug),
            ("/release-notes", Action::ReleaseNotes),
            ("/login", Action::SignIn),
            ("/logout", Action::SignOut),
            ("/theme", Action::Theme),
        ] {
            assert_eq!(
                typed_command(name).map(|(typed, _)| (typed.action, typed.backend)),
                Some((action, false)),
                "{name}"
            );
        }
    }

    #[test]
    fn no_two_menus_open_on_the_same_letter() {
        let letters: Vec<char> = MENUS
            .iter()
            .filter_map(|menu| menu.name.chars().next())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        let mut unique = letters.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), letters.len(), "{letters:?}");
    }

    #[test]
    fn no_two_items_of_a_menu_share_a_hot_key() {
        for menu in MENUS {
            let mut keys: Vec<char> = menu.items.iter().filter_map(Item::hot_key).collect();
            let count = keys.len();
            keys.sort_unstable();
            keys.dedup();
            assert_eq!(keys.len(), count, "{}: {:?}", menu.name, menu.items);
        }
    }

    #[test]
    fn every_hot_key_is_a_letter_of_its_label() {
        for menu in MENUS {
            for item in menu.items {
                assert!(
                    item.hot_key().is_some_and(|c| c.is_alphanumeric()),
                    "{}: {}",
                    menu.name,
                    item.label
                );
            }
        }
    }

    #[test]
    fn every_f_key_is_in_a_menu_under_its_own_number() {
        for (n, (digit, label, action)) in (1u8..).zip(FKEYS) {
            let named = format!("F{n}");
            let item = MENUS
                .iter()
                .flat_map(|menu| menu.items)
                .find(|item| item.action == action)
                .unwrap_or_else(|| panic!("{label} is in no menu"));
            assert!(
                item.keys.split_whitespace().any(|key| key == named),
                "{} says {:?}, the bar has it as {digit} {label}",
                item.label,
                item.keys
            );
        }
    }

    #[test]
    fn no_menu_names_an_f_key_the_bar_gives_to_something_else() {
        for item in MENUS.iter().flat_map(|menu| menu.items) {
            for key in item.keys.split_whitespace() {
                if let Some(n) = key.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()) {
                    assert_eq!(fkey(n), Some(item.action), "{} names {key}", item.label);
                }
            }
        }
    }

    #[test]
    fn a_digit_and_its_f_key_are_the_same_key() {
        assert_eq!(fkey(1), Some(Action::Shortcuts));
        assert_eq!(fkey(10), Some(Action::Quit));
        assert_eq!(fkey(0), None);
        assert_eq!(fkey(11), None);
    }

    #[test]
    fn the_views_have_f2_to_f4_and_a_command_each_and_compact_clear_and_model_keep_theirs() {
        assert_eq!(fkey(2), Some(Action::Screen(Screen::Session)));
        assert_eq!(fkey(3), Some(Action::Screen(Screen::Editor)));
        assert_eq!(fkey(4), Some(Action::Screen(Screen::Logos)));
        let typed = |name: &str| typed_command(name).map(|(typed, _)| typed.action);
        assert_eq!(typed("/session"), Some(Action::Screen(Screen::Session)));
        assert_eq!(typed("/editor"), Some(Action::Screen(Screen::Editor)));
        assert_eq!(typed("/logos"), Some(Action::Screen(Screen::Logos)));
        assert_eq!(typed("/model"), Some(Action::SwitchModel));
        assert_eq!(typed("/compact"), Some(Action::Compact));
        assert_eq!(typed("/clear"), Some(Action::NewSession));
        assert!(
            FKEYS
                .iter()
                .all(|(_, _, action)| !matches!(action, Action::Compact | Action::NewSession)),
            "compact and clear are reached by their commands and the Session menu"
        );
    }

    #[test]
    fn a_menus_letter_opens_it_whatever_its_case() {
        assert_eq!(menu_of('n'), Some(0));
        assert_eq!(menu_of('V'), Some(4));
        assert_eq!(menu_of('x'), None);
    }

    #[test]
    fn the_titles_sit_side_by_side_from_the_first_column() {
        let columns = title_columns();
        assert_eq!(columns[0], (0, 7), "\" Niobe \"");
        for pair in columns.windows(2) {
            assert_eq!(pair[0].0 + pair[0].1, pair[1].0);
        }
        assert_eq!(title_at(0), Some(0));
        assert_eq!(title_at(7), Some(1));
        assert_eq!(title_at(200), None);
    }

    #[test]
    fn the_cursor_walks_round_a_menu_and_the_bar() {
        let open = Open::at(0);
        assert_eq!(open.up().item, MENUS[0].items.len() - 1);
        assert_eq!(open.down().item, 1);
        assert_eq!(open.left().menu, MENUS.len() - 1);
        assert_eq!(open.right().menu, 1);
        assert_eq!(open.down().right().item, 0, "a new menu opens on its top");
    }

    #[test]
    fn a_letter_moves_the_cursor_to_its_item_and_runs_nothing() {
        let session = Open::at(1);
        let moved = session.to_letter('W');
        assert_eq!(moved.item().map(|item| item.action), Some(Action::Rewind));
        assert_eq!(session.to_letter('z'), session);
    }

    #[test]
    fn a_click_on_the_bar_presses_the_key_drawn_there() {
        let width = 120;
        let widths = fkey_widths(width);
        let lead = stop_columns();
        assert_eq!(fkey_at(width, 0), Some(Action::Stop));
        assert_eq!(fkey_at(width, lead), Some(Action::Shortcuts));
        let tenth = lead + widths[..9].iter().sum::<u16>();
        assert_eq!(fkey_at(width, tenth), Some(Action::Quit));
        assert_eq!(fkey_at(width, width), None);
    }

    #[test]
    fn every_key_is_whole_on_the_narrowest_terminal_and_the_bar_fills_any_width() {
        for width in [80, 81, 99, 120, 200] {
            let widths = fkey_widths(width);
            assert_eq!(
                stop_columns() + widths.iter().sum::<u16>(),
                width,
                "{width}"
            );
            for (at, ((digit, label, _), key)) in FKEYS.iter().zip(widths).enumerate() {
                assert!(
                    usize::from(key) >= digit.len() + label.chars().count() + fkey_gap(at),
                    "{digit}{label} is cut at {width} columns"
                );
            }
        }
    }

    #[test]
    fn every_command_a_menu_item_names_does_what_the_item_does_when_typed() {
        for item in MENUS.iter().flat_map(|menu| menu.items) {
            // A bare `/` is the key that starts naming a command, not one.
            let commands = item
                .keys
                .split_whitespace()
                .filter_map(|key| key.strip_prefix('/'))
                .filter(|command| !command.is_empty());
            for command in commands {
                let typed = TYPED.iter().find(|typed| typed.name == command);
                assert_eq!(
                    typed.map(|typed| typed.action),
                    Some(item.action),
                    "{} names /{command}",
                    item.label
                );
            }
        }
    }

    #[test]
    fn a_prompt_is_a_command_the_shell_answers_only_as_the_table_says() {
        fn named(prompt: &str) -> Option<(Action, Option<&str>)> {
            typed_command(prompt).map(|(typed, argument)| (typed.action, argument))
        }
        assert_eq!(named("/model"), Some((Action::SwitchModel, None)));
        assert_eq!(named("/model "), Some((Action::SwitchModel, None)));
        assert_eq!(named("/model haiku"), None, "the shell's own takes nothing");
        assert_eq!(
            named("/compact keep the plan "),
            Some((Action::Compact, Some("keep the plan")))
        );
        assert_eq!(named("/models"), None);
        assert_eq!(named(" /model"), None, "a command opens the prompt");
        assert_eq!(named("/review"), None);
        assert_eq!(named("model"), None);
    }

    #[test]
    fn no_command_is_typed_two_ways() {
        for (at, typed) in TYPED.iter().enumerate() {
            assert!(
                TYPED[at + 1..].iter().all(|other| other.name != typed.name),
                "/{}",
                typed.name
            );
        }
    }
}
