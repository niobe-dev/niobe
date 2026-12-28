// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The palette the shell draws in.
//!
//! Every colour the drawing code uses is a field of the one [`Theme`] struct,
//! so that adding a theme is a file rather than a sweep through the drawing
//! code. Every theme is written as a theme file ([`file`]): the shell's own
//! are the files in this crate's `themes/` directory, bundled into the binary
//! and read the first time one is asked for, and a user's are read from
//! their config directory by the binary and handed in as text. [`builtins`]
//! lists the shell's own in the order the View menu's theme list offers
//! them; the reasons behind each colour are written in its file.
//!
//! Every theme has a table in the sixteen ANSI names, and it is what the shell
//! draws in unless the terminal says it can do better. Naming the sixteen
//! means the shell is legible over SSH, in `screen` and in a terminal with no
//! truecolor, and that a user's own sixteen-colour scheme is honoured. The
//! price is that a design's near-neighbours collapse: two shades a designer
//! distinguished by a few points of lightness have to become one of the
//! sixteen or a different one, and which of the two moves is a decision made
//! per theme and written down where it was made.
//!
//! Every theme also carries 24-bit values, and a terminal at
//! [`Depth::TrueColour`] draws those instead, overriding the user's scheme.
//! The designed themes — `neo`, `cyber`, `stellar`, `nexus`, `hal` — carry
//! their design's own: their greens and magentas are specific ones, and the
//! sixteen-colour reduction is a different palette rather than the same one
//! approximated.
//! `classic` carries the CGA palette's, which the sixteen names were made
//! from, so its two tables are one palette: the sixteen in [`cga`]'s values.
//!
//! A theme also sets the line its panes are drawn in, because a design's
//! frame is part of its look and the focused pane's line is the one mark of
//! focus a monochrome terminal keeps.

use std::sync::OnceLock;

pub mod file;

use ratatui::style::Color;
use ratatui::widgets::BorderType;

pub use crate::scene::Flipbook;

/// A colour of a theme, as a theme file's reader hands it on.
pub type Colour = Color;
/// A line a theme draws its panes in, as a theme file's reader hands it on.
pub type Line = BorderType;

/// How many colours the terminal can draw, which decides whether a designed
/// theme is drawn in its own 24-bit values or in its sixteen-colour table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Depth {
    /// The sixteen ANSI names, and nothing else. What a terminal is assumed to
    /// be until it says otherwise.
    #[default]
    Sixteen,
    /// 24-bit colour.
    TrueColour,
}

impl Depth {
    /// The depth the `COLORTERM` environment variable announces.
    ///
    /// `truecolor` and `24bit` are the two values terminals that draw 24-bit
    /// colour set; anything else, or nothing, is sixteen. The terminal is not
    /// asked directly: a query waits for a reply that a pipe or a terminal
    /// that does not understand it never sends, and a terminal that says
    /// nothing gets the sixteen, which are legible by construction.
    pub fn from_colorterm(colorterm: Option<&str>) -> Self {
        Self::from_env(colorterm, None)
    }

    /// The depth `COLORTERM` announces, unless `NO_COLOR` is set to anything
    /// but nothing: then the sixteen, whatever `COLORTERM` says. The sixteen
    /// are the operator's own terminal colours, which is the nearest a shell
    /// that marks what it draws by colour can come to using none of its own.
    pub fn from_env(colorterm: Option<&str>, no_color: Option<&str>) -> Self {
        if no_color.is_some_and(|value| !value.is_empty()) {
            return Depth::Sixteen;
        }
        Self::announced(colorterm)
    }

    fn announced(colorterm: Option<&str>) -> Self {
        match colorterm {
            Some(value)
                if value.eq_ignore_ascii_case("truecolor")
                    || value.eq_ignore_ascii_case("24bit") =>
            {
                Depth::TrueColour
            }
            _ => Depth::Sixteen,
        }
    }
}

/// What the session pane shows while nothing has happened in it, drawn in
/// the theme's colours.
///
/// A theme file names one of the animations the shell draws, by a word
/// ([`Scene::NAMED`]), or nothing, or holds frames of text of its own; one
/// that says none keeps its base's. Every scene is drawn from the theme's
/// colours rather than a palette of its own, so any theme may show any of
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scene {
    /// Glyphs falling down the pane in the accent, as on the terminal of a
    /// film about a simulated world.
    Rain,
    /// A night city at street level: two rows of towers standing still,
    /// lit windows, neon signs, blinking masts and craft crossing between.
    Skyline,
    /// A Rubik's cube turning on the pane's own colour, two pixels to a cell
    /// in half blocks, that solves itself a face turn at a time, rests
    /// solved while its pieces drift apart and back, and shuffles itself
    /// again.
    Rubik,
    /// A black hole seen from just above its accretion disk, ray traced in
    /// half-block pixels: the disk's far side bent over and under the
    /// shadow, a ring of light round it, the stars behind pulled into arcs
    /// and the disk's gas flowing round.
    BlackHole,
    /// A night city seen from high above, running to the horizon: avenues
    /// of light with traffic on them, slab towers, flare stacks bursting,
    /// an advertising airship drifting over with its searchlights, flying
    /// cars and patrol cars crossing, and rain.
    Sprawl,
    /// The Earth rising over the Moon's horizon into black space, half of
    /// it in daylight, its clouds drifting as it turns, over grey ground
    /// pitted with craters, under still stars.
    Earthrise,
    /// Nothing: the pane's own colour, under the greeting.
    None,
    /// Frames of text a theme file holds, shown in turn and centred: a
    /// picture where there is one frame. Data, never code, so a theme file
    /// can carry a scene of its own without anything in it being run.
    Flipbook(&'static Flipbook),
}

impl Scene {
    /// The scenes a theme file names by a word, by that word.
    pub const NAMED: [(&'static str, Scene); 7] = [
        ("rain", Scene::Rain),
        ("skyline", Scene::Skyline),
        ("rubik", Scene::Rubik),
        ("blackhole", Scene::BlackHole),
        ("sprawl", Scene::Sprawl),
        ("earthrise", Scene::Earthrise),
        ("none", Scene::None),
    ];

    /// The word a theme file names this scene by; `None` for a flipbook,
    /// which a file spells as a table of its frames.
    pub fn word(self) -> Option<&'static str> {
        Self::NAMED
            .iter()
            .find(|(_, scene)| *scene == self)
            .map(|(word, _)| *word)
    }
}

/// What a pane's scrollbar runs along, down the pane's right border.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Track {
    /// The border's own line, in the border's colour, so a pane with
    /// something to scroll is framed as one with nothing is; the thumb is a
    /// block in [`Theme::scroll_thumb`].
    Border,
    /// A shaded band of this colour checkered `▒` with the panes'
    /// background, with an arrow at either end, as Turbo Vision drew its
    /// scroll bars: the thumb is a solid run of [`Theme::scroll_thumb`] and
    /// the arrows are cells of it marked in the panes' background. Every
    /// cell has the band's colour, or the thumb's, behind it, so the band
    /// runs unbroken on a terminal that spaces its lines.
    Shaded(Color),
}

/// The colours code is highlighted in: one for each kind of token a
/// highlighter tells apart ([`crate::syntax::TokenKind`]). What is none of
/// them is drawn in the colour of what holds it — [`Theme::code`] in a
/// reply's code block, the line's own in a diff — and a diff's added and
/// removed lines, read as a diff, in [`Theme::add`] and [`Theme::del`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Syntax {
    /// A reserved word: `fn`, `if`, `return`; a markup tag's name.
    pub keyword: Color,
    /// A type's name.
    pub type_name: Color,
    /// A function's name, where it is declared or called.
    pub function: Color,
    /// A key a value is written under, and a variable a sigil marks.
    pub property: Color,
    /// A string.
    pub string: Color,
    /// A number.
    pub number: Color,
    /// A value the language names: `true`, `None`, `self`.
    pub constant: Color,
    /// A comment.
    pub comment: Color,
    /// A decorator, an attribute, a preprocessor directive.
    pub attribute: Color,
}

/// Every colour the shell draws with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Theme {
    /// The name shown in the menu bar.
    pub name: &'static str,
    /// What the session pane shows before anything has happened in it.
    pub scene: Scene,

    /// The line every pane but the focused one is drawn in.
    pub border: BorderType,
    /// The line the pane with the keyboard is drawn in. It differs from
    /// [`Theme::border`] in every theme, because it is the one mark of focus
    /// a terminal with no colour still draws.
    pub border_focus: BorderType,

    /// Behind the panes.
    pub pane_bg: Color,
    /// Pane borders.
    pub frame: Color,
    /// The border of the pane that has the keyboard. It is one of three
    /// marks the focused pane carries — its border is [`Theme::border_focus`]
    /// where the others are [`Theme::border`], and its title is inverted — so
    /// a terminal that collapses this colour into [`Theme::frame`] still shows
    /// which pane it is.
    pub frame_focus: Color,
    /// Pane titles.
    pub title: Color,
    /// Body text: the agent's replies, the brightest text in the transcript.
    pub fg: Color,
    /// Labels and anything secondary, and the machinery under the replies:
    /// what each tool call does, what a command printed, a sub-agent's words.
    pub dim: Color,
    /// The accent: hot keys, the session cost, the selected item.
    pub hot: Color,
    /// Something running low that has not run out: a plan's usage window past
    /// half gone, the context or the machine past seven tenths, a budget near
    /// spent. What has run out is drawn in [`Theme::del`], the theme's colour
    /// for an error, so the two read as one scale (`meter::colour`).
    pub warn: Color,

    /// The menu bar, and behind an open menu.
    pub menu_bg: Color,
    /// Text on the menu bar.
    pub menu_fg: Color,
    /// The hot letter of a menu's name on the menu bar, and of an item of an
    /// open menu: a field of its own rather than [`Theme::hot`], because a
    /// theme can draw its menus on a colour its accent does not read on.
    pub menu_hot: Color,
    /// The line an open menu is framed in.
    pub menu_border: BorderType,
    /// An open menu's items.
    pub pulldown_fg: Color,
    /// An open menu's frame.
    pub pulldown_frame: Color,
    /// An item of an open menu that can do nothing in this session.
    pub pulldown_dim: Color,
    /// Behind the item an open menu has its cursor on, which Enter chooses.
    /// A field of its own rather than [`Theme::cursor_bg`], because a theme
    /// can draw an open menu in the colour it draws a dialog's cursor row in.
    pub menu_cursor_bg: Color,
    /// The text of the item an open menu has its cursor on.
    pub menu_cursor_fg: Color,
    /// Behind the F-key bar, and the gaps between its keys.
    pub keybar_bg: Color,
    /// An F-key's number, and the Esc in front of them.
    pub keybar_fg: Color,
    /// The label half of an F-key.
    pub fkey_bg: Color,
    /// Text on an F-key label.
    pub fkey_fg: Color,

    /// Added lines.
    pub add: Color,
    /// Removed lines, and errors.
    pub del: Color,
    /// Behind a diff in the transcript, so the block reads as a file's lines
    /// rather than as the session's prose.
    pub diff_bg: Color,
    /// Behind an added line of a diff.
    ///
    /// A design fills changed lines with a wash of the added or removed
    /// colour over the diff's background. A terminal has no alpha, so a wash
    /// is an opaque colour chosen per theme. A truecolor palette mixes it
    /// ([`wash`]); none of the sixteen names is a faint green or red — the
    /// plain ones are as loud as the text drawn on them — so every
    /// sixteen-colour table fills changed lines with [`Theme::diff_bg`] and
    /// leaves the change to the line's colour and its `+`/`-` sign, which is
    /// also what reads on a monochrome terminal.
    pub add_bg: Color,
    /// Behind a removed line of a diff; see [`Theme::add_bg`].
    pub del_bg: Color,

    /// The operator's own messages.
    pub user: Color,
    /// Behind the operator's own messages: the bubble a sent prompt is drawn
    /// in, as a messenger draws the messages one sends, and the colour of
    /// its top and bottom. A wash of one of the theme's colours over the
    /// panes where the theme is drawn in 24-bit colour; in the sixteen
    /// names, a grey or a black that sets the bubble off from the panes and
    /// keeps the operator's colour legible on it.
    pub user_bg: Color,
    /// The prompt the backend guesses the operator sends next, shown in the
    /// empty composer: quieter than [`Theme::user`], since it is words the
    /// operator has not written, and never [`Theme::dim`], which the key
    /// hints beside it are drawn in, since it is no key to press.
    pub suggestion: Color,
    /// The assistant's messages.
    pub agent: Color,
    /// A tool call's glyph and name: an accent of their own, never the
    /// body text's colour, so a call does not read as a reply.
    pub tool: Color,
    /// A directory in the Editor's tree, so the folders read apart from the
    /// files in them: never the body text's colour, nor the colours that say
    /// an agent is editing or reading a file now.
    pub dir: Color,
    /// Code in the assistant's replies: a code span, a code block, and in a
    /// highlighted block what is none of the kinds [`Theme::syntax`] colours.
    pub code: Color,
    /// What highlighted code is drawn in, in a reply's code block and in a
    /// diff.
    pub syntax: Syntax,
    /// A `/` command or skill the backend reads where a prompt names it, in
    /// the composer and in a sent prompt, so what will run reads apart from
    /// the words around it.
    pub command: Color,

    /// A dialog's face: the model list, drawn on a
    /// colour of their own so they read as a question laid over the panes
    /// rather than as one more pane.
    pub dialog_bg: Color,
    /// Text in a dialog.
    pub dialog_fg: Color,
    /// What is secondary in a dialog: where an MCP server is configured, a
    /// memory file's size, a model's note in a list. A field of its own
    /// rather than [`Theme::dim`], because a dialog's face is not the panes'
    /// background, and a theme can draw its dialog in the very colour its
    /// secondary text is.
    pub dialog_dim: Color,
    /// A dialog's border, and what its bottom edge says.
    pub dialog_frame: Color,
    /// The title on a dialog's top edge.
    pub dialog_title: Color,
    /// The row a dialog's list has its cursor on, which Enter chooses.
    pub cursor_bg: Color,
    /// The text of the row the cursor is on.
    pub cursor_fg: Color,
    /// Behind what a dialog's shadow falls on.
    pub shadow: Color,
    /// What a dialog's shadow falls on, redrawn in this colour with its own
    /// characters, so the text under it recedes and still reads. Where
    /// [`Theme::shadow`] is the panes' own colour, as on a black desk in
    /// sixteen colours, this dimming is all the shadow is; the dialog's edge
    /// is then told by its own face, which no theme draws in the panes'
    /// colour.
    pub shadow_fg: Color,

    /// What a pane's scrollbar runs along.
    pub scroll_track: Track,
    /// A scrollbar's thumb, which says where the view is in what the pane
    /// holds; see [`Track`] for how it is drawn on each.
    pub scroll_thumb: Color,
}

/// The sixteen names, in the order of the ANSI colour numbers.
const SIXTEEN: [Color; 16] = [
    Color::Black,
    Color::Red,
    Color::Green,
    Color::Yellow,
    Color::Blue,
    Color::Magenta,
    Color::Cyan,
    Color::Gray,
    Color::DarkGray,
    Color::LightRed,
    Color::LightGreen,
    Color::LightYellow,
    Color::LightBlue,
    Color::LightMagenta,
    Color::LightCyan,
    Color::White,
];

/// `colour` in the value CGA gave it where it is one of the sixteen names,
/// and as it is otherwise. Dark yellow is CGA's brown: the adapter halved
/// its green rather than draw an olive.
pub(crate) const fn cga(colour: Color) -> Color {
    match colour {
        Color::Black => hex(0x000000),
        Color::Red => hex(0xaa0000),
        Color::Green => hex(0x00aa00),
        Color::Yellow => hex(0xaa5500),
        Color::Blue => hex(0x0000aa),
        Color::Magenta => hex(0xaa00aa),
        Color::Cyan => hex(0x00aaaa),
        Color::Gray => hex(0xaaaaaa),
        Color::DarkGray => hex(0x555555),
        Color::LightRed => hex(0xff5555),
        Color::LightGreen => hex(0x55ff55),
        Color::LightYellow => hex(0xffff55),
        Color::LightBlue => hex(0x5555ff),
        Color::LightMagenta => hex(0xff55ff),
        Color::LightCyan => hex(0x55ffff),
        Color::White => hex(0xffffff),
        other => other,
    }
}

/// Whether `colour` is one of CGA's sixteen values, which is what a terminal
/// of sixteen names draws on a scheme that keeps them.
fn in_cga(colour: Color) -> bool {
    SIXTEEN.iter().any(|name| cga(*name) == colour)
}

/// A colour written as the design writes it, `0xRRGGBB`.
const fn hex(rgb: u32) -> Color {
    let [_, r, g, b] = rgb.to_be_bytes();
    Color::Rgb(r, g, b)
}

/// The names a built-in theme went by before, and the name it goes by now:
/// `stellar` was `modern` until it took VS Code's newer palette and a black
/// hole for its scene.
const FORMER_NAMES: [(&str, &str); 1] = [("modern", "stellar")];

impl Theme {
    /// The theme `name` selects — a built-in one, `cyber`, `classic`, `neo`,
    /// `stellar`, `nexus`, `hal`, or one of the user's — as its
    /// sixteen-colour table, or `None` where no theme is called that.
    ///
    /// Case is ignored: the name is written in a config file and on a command
    /// line, and the menu bar shows a built-in one in capitals.
    pub fn by_name(name: &str) -> Option<Self> {
        Self::builtin(name).or_else(|| {
            user_themes()
                .iter()
                .map(|user| user.sixteen)
                .find(|theme| theme.name.eq_ignore_ascii_case(name))
        })
    }

    /// The built-in theme `name` selects, as its sixteen-colour table: by
    /// its name, or by a name it was called before, so that a config, a
    /// theme file's base or a remembered pick written under that name still
    /// opens in it rather than being refused.
    pub fn builtin(name: &str) -> Option<Self> {
        let name = FORMER_NAMES
            .iter()
            .find(|(former, _)| former.eq_ignore_ascii_case(name))
            .map_or(name, |(_, now)| now);
        builtin_palettes()
            .iter()
            .map(|palettes| palettes.sixteen)
            .find(|theme| theme.name.eq_ignore_ascii_case(name))
    }

    /// Every theme the shell offers, the built-in ones first and then the
    /// user's, each as its sixteen-colour table: the order the theme list and
    /// the cycle go in.
    pub fn all() -> Vec<Self> {
        builtin_palettes()
            .iter()
            .chain(user_themes())
            .map(|palettes| palettes.sixteen)
            .collect()
    }

    /// This theme drawn at `depth`: its design's own values on a terminal
    /// that can draw them and the theme has them, its sixteen-colour table
    /// otherwise.
    pub fn at(self, depth: Depth) -> Self {
        let found = builtin_palettes()
            .iter()
            .chain(user_themes())
            .find(|palettes| palettes.sixteen.name.eq_ignore_ascii_case(self.name));
        match (found, depth) {
            (Some(palettes), Depth::Sixteen) => palettes.sixteen,
            (Some(palettes), Depth::TrueColour) => palettes.deep,
            (None, Depth::Sixteen | Depth::TrueColour) => self,
        }
    }

    /// The next theme in the cycle, as its sixteen-colour table, wrapping at
    /// the end.
    ///
    /// A theme is found in the cycle by its name, so a palette drawn at any
    /// depth moves to the theme after it.
    pub fn next(self) -> Self {
        let all = Self::all();
        let at = all.iter().position(|theme| theme.name == self.name);
        // A theme that is not in the table can only come from a caller that
        // built one by hand; cycling from it starts the cycle rather than
        // failing, because there is nothing for the operator to do about it.
        let next = at.map_or(0, |at| (at + 1) % all.len());
        all.get(next).copied().unwrap_or_default()
    }
}

/// The shell's own themes, each as its sixteen-colour table, in the order
/// the theme list offers them: the first is the default.
pub fn builtins() -> Vec<Theme> {
    builtin_palettes()
        .iter()
        .map(|palettes| palettes.sixteen)
        .collect()
}

/// The built-in theme `name` names, as its sixteen-colour table; the
/// terminal's own colours were its file not readable, which the tests rule
/// out.
fn bundled(name: &str) -> Theme {
    Theme::builtin(name).unwrap_or(BLANK)
}

/// `cyber`, the default: jade, rose and bronze gold on near-black.
pub fn cyber() -> Theme {
    bundled("cyber")
}

/// `classic`: the DOS-blue of Turbo Pascal's IDE, in CGA's palette.
pub fn classic() -> Theme {
    bundled("classic")
}

/// `neo`: green on black, a hacker's terminal.
pub fn neo() -> Theme {
    bundled("neo")
}

/// `stellar`: VS Code's Dark Modern with a black hole's gold.
pub fn stellar() -> Theme {
    bundled("stellar")
}

/// `nexus`: tech-noir, sodium amber and steel teal on smoke black.
pub fn nexus() -> Theme {
    bundled("nexus")
}

/// `hal`: the space age's white and black with an indicator's red.
pub fn hal() -> Theme {
    bundled("hal")
}

/// The theme names as a config file and `--theme` spell them, in a sentence
/// that lists them all, so an unknown name is reported with the known ones.
pub fn listed() -> String {
    let names: Vec<String> = Theme::all()
        .iter()
        .map(|theme| format!("`{}`", theme.name.to_lowercase()))
        .collect();
    match names.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

impl Theme {
    /// Every foreground the drawing code puts on a background, and the one
    /// pairing that is not a foreground on a background: where an F-key's
    /// number is drawn in its label's colour, the label's block has to stand
    /// out from the bar it sits in, or nothing marks where one label ends and
    /// the next key begins. A pair of one colour is a pair nothing can be read
    /// in, which is the whole way a palette loses its readability in sixteen
    /// colours.
    fn pairings(&self) -> Vec<(Color, Color, &'static str)> {
        let t = self;
        let mut pairs = vec![
            (t.fg, t.pane_bg, "body text"),
            (t.dim, t.pane_bg, "secondary text"),
            (t.frame, t.pane_bg, "a pane border"),
            (t.frame_focus, t.pane_bg, "the focused pane's border"),
            (t.title, t.pane_bg, "a pane title"),
            (t.hot, t.pane_bg, "the accent"),
            (t.warn, t.pane_bg, "a usage window running low"),
            (t.add, t.pane_bg, "an added line"),
            (t.dir, t.pane_bg, "a directory in the Editor's tree"),
            (t.del, t.pane_bg, "a removed line"),
            (t.fg, t.diff_bg, "a diff's unchanged line"),
            (t.dim, t.diff_bg, "a diff's line numbers"),
            (t.add, t.add_bg, "a diff's added line"),
            (t.del, t.del_bg, "a diff's removed line"),
            (t.user, t.pane_bg, "the operator's own message"),
            (t.user, t.user_bg, "the operator's message in its bubble"),
            (t.user_bg, t.pane_bg, "the bubble of the operator's message"),
            (t.suggestion, t.pane_bg, "the suggested prompt"),
            (t.command, t.user_bg, "a command named in a sent prompt"),
            (
                t.dim,
                t.user_bg,
                "a queued prompt, or the question an answer quotes",
            ),
            (t.agent, t.pane_bg, "an assistant message"),
            (t.tool, t.pane_bg, "a tool call"),
            (t.code, t.pane_bg, "code in a reply"),
            (t.command, t.pane_bg, "a command named in a prompt"),
            (t.menu_fg, t.menu_bg, "the menu bar"),
            (t.menu_hot, t.menu_bg, "a menu hot key"),
            (t.pulldown_fg, t.menu_bg, "an open menu's item"),
            (t.pulldown_frame, t.menu_bg, "an open menu's frame"),
            (
                t.pulldown_dim,
                t.menu_bg,
                "an open menu's item that can do nothing",
            ),
            (t.menu_hot, t.menu_bg, "an open menu's hot key"),
            (t.menu_cursor_bg, t.menu_bg, "an open menu's cursor row"),
            (
                t.menu_cursor_fg,
                t.menu_cursor_bg,
                "an open menu's cursor row's text",
            ),
            (t.keybar_fg, t.keybar_bg, "an F-key's number"),
            (t.fkey_fg, t.fkey_bg, "an F-key label"),
            (label_block(t), t.keybar_bg, "an F-key label block"),
            // The menu row carries the session's identity beside the
            // menus, so what it says there is checked against the menu
            // background as well.
            (t.del, t.menu_bg, "an error count in the menu row"),
            (t.menu_bg, t.menu_hot, "the project's name in the menu row"),
            (t.dialog_bg, t.pane_bg, "a dialog over the panes"),
            (t.dialog_fg, t.dialog_bg, "dialog text"),
            (t.dialog_dim, t.dialog_bg, "secondary text in a dialog"),
            (t.warn, t.dialog_bg, "a failure in a dialog"),
            (t.hot, t.dialog_bg, "a hint in a dialog"),
            (t.dialog_frame, t.dialog_bg, "a dialog's border"),
            (t.dialog_title, t.dialog_bg, "a dialog's title"),
            (t.cursor_bg, t.dialog_bg, "a dialog's cursor row"),
            (t.cursor_fg, t.cursor_bg, "the cursor row's text"),
            // A question's selected answer is drawn inverted, in the pane
            // background on the title colour.
            (t.pane_bg, t.title, "a question's selected answer"),
            (t.shadow, t.dialog_bg, "a dialog's shadow"),
            (t.shadow_fg, t.shadow, "what a dialog's shadow falls on"),
            (t.scroll_thumb, t.pane_bg, "a scrollbar's thumb"),
        ];
        if let Track::Shaded(track) = t.scroll_track {
            pairs.push((track, t.pane_bg, "a scrollbar's track"));
        }
        pairs.extend(self.syntax_pairings());
        pairs
    }

    /// The pairings a person reads text in, which have to be told apart by
    /// more than being different colours at 24-bit: every text pairing of
    /// [`Theme::pairings`] but those dimmed on purpose — an open menu's item
    /// that can do nothing, what a shadow falls on — and a dialog's title,
    /// drawn bold in its border's colour.
    fn legible_pairings(&self) -> Vec<(Color, Color, &'static str)> {
        let t = self;
        let mut pairs = vec![
            (t.fg, t.pane_bg, "body text"),
            (t.dim, t.pane_bg, "secondary text"),
            (t.title, t.pane_bg, "a pane title"),
            (t.hot, t.pane_bg, "the accent"),
            (t.warn, t.pane_bg, "a usage window running low"),
            (t.add, t.pane_bg, "an added line"),
            (t.dir, t.pane_bg, "a directory in the Editor's tree"),
            (t.del, t.pane_bg, "a removed line"),
            (t.user, t.pane_bg, "the operator's own message"),
            (t.user, t.user_bg, "the operator's message in its bubble"),
            (t.command, t.user_bg, "a command named in a sent prompt"),
            (t.suggestion, t.pane_bg, "the suggested prompt"),
            (t.agent, t.pane_bg, "an assistant message"),
            (t.tool, t.pane_bg, "a tool call"),
            (t.code, t.pane_bg, "code in a reply"),
            (t.command, t.pane_bg, "a command named in a prompt"),
            (t.fg, t.diff_bg, "a diff's unchanged line"),
            (t.dim, t.diff_bg, "a diff's line numbers"),
            (t.add, t.add_bg, "a diff's added line"),
            (t.del, t.del_bg, "a diff's removed line"),
            (t.menu_fg, t.menu_bg, "the menu bar"),
            (t.menu_hot, t.menu_bg, "a menu hot key"),
            (t.del, t.menu_bg, "an error count in the menu row"),
            (t.menu_bg, t.menu_hot, "the project's name in the menu row"),
            (t.fkey_fg, t.fkey_bg, "an F-key label"),
            (t.keybar_fg, t.keybar_bg, "an F-key's number"),
            (t.pulldown_fg, t.menu_bg, "an open menu's item"),
            (
                t.menu_cursor_fg,
                t.menu_cursor_bg,
                "an open menu's cursor row's text",
            ),
            (t.dialog_fg, t.dialog_bg, "dialog text"),
            (t.dialog_dim, t.dialog_bg, "secondary text in a dialog"),
            (t.warn, t.dialog_bg, "a failure in a dialog"),
            (t.hot, t.dialog_bg, "a hint in a dialog"),
            (t.cursor_fg, t.cursor_bg, "the cursor row's text"),
        ];
        pairs.extend(self.syntax_pairings());
        pairs
    }

    /// Each colour highlighted code is drawn in, on what it is drawn on: a
    /// reply's code block sits on the panes, and a diff's lines on its own
    /// background and on the washes of its added and removed lines.
    fn syntax_pairings(&self) -> Vec<(Color, Color, &'static str)> {
        let s = &self.syntax;
        let kinds = [
            (
                s.keyword,
                "a keyword in a code block",
                "a keyword in a diff",
            ),
            (s.type_name, "a type in a code block", "a type in a diff"),
            (
                s.function,
                "a function in a code block",
                "a function in a diff",
            ),
            (s.property, "a key in a code block", "a key in a diff"),
            (s.string, "a string in a code block", "a string in a diff"),
            (s.number, "a number in a code block", "a number in a diff"),
            (
                s.constant,
                "a constant in a code block",
                "a constant in a diff",
            ),
            (
                s.comment,
                "a comment in a code block",
                "a comment in a diff",
            ),
            (
                s.attribute,
                "an attribute in a code block",
                "an attribute in a diff",
            ),
        ];
        kinds
            .into_iter()
            .flat_map(|(colour, in_block, in_diff)| {
                [
                    (colour, self.pane_bg, in_block),
                    (colour, self.diff_bg, in_diff),
                    (colour, self.add_bg, in_diff),
                    (colour, self.del_bg, in_diff),
                ]
            })
            .collect()
    }

    /// What this theme draws on top of its own colour, by what it is: empty
    /// for a palette that can be read.
    pub fn invisible(&self) -> Vec<&'static str> {
        self.pairings()
            .into_iter()
            .filter(|(on, over, _)| on == over)
            .map(|(_, _, what)| what)
            .collect()
    }

    /// What this theme draws at less than 3 to 1 against its background, by
    /// what it is and the ratio, where both are 24-bit colours: WCAG's bar for
    /// large text. A palette of the sixteen names is not measured, since their
    /// values are the user's scheme's, and nor is a pairing of two of CGA's
    /// values, which is those names on the scheme they were made in: CGA's
    /// blue and grey are a shade apart that no one colour reads on both of.
    pub fn illegible(&self) -> Vec<(&'static str, f64)> {
        self.legible_pairings()
            .into_iter()
            .filter(|(on, over, _)| !(in_cga(*on) && in_cga(*over)))
            .filter_map(|(on, over, what)| {
                let ratio = contrast(on, over)?;
                (ratio < 3.0).then_some((what, ratio))
            })
            .collect()
    }
}

/// What an F-key's label block is told from the bar by: its own colour, or
/// where the key's number has a colour of its own, as on Turbo Pascal's flat
/// status line, that number — which is never the bar's, since it is drawn on
/// it.
fn label_block(theme: &Theme) -> Color {
    match theme.keybar_fg == theme.fkey_fg {
        true => theme.fkey_bg,
        false => theme.keybar_fg,
    }
}

/// WCAG's contrast ratio of two 24-bit colours, and `None` where either is
/// not one.
fn contrast(a: Color, b: Color) -> Option<f64> {
    let luminance = |colour: Color| {
        let Color::Rgb(r, g, b) = colour else {
            return None;
        };
        let channel = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.039_28 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        Some(0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b))
    };
    let (a, b) = (luminance(a)?, luminance(b)?);
    let (light, dark) = if a > b { (a, b) } else { (b, a) };
    Some((light + 0.05) / (dark + 0.05))
}

/// A theme at both depths, as a theme file spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palettes {
    /// What a terminal that draws the sixteen names gets.
    pub sixteen: Theme,
    /// What a terminal that draws 24-bit colour gets.
    pub deep: Theme,
}

static USER: OnceLock<Vec<Palettes>> = OnceLock::new();

/// The themes the user wrote, as [`register_user`] was given them: none until
/// it is called, and the same for the rest of the process.
pub fn user_themes() -> &'static [Palettes] {
    USER.get().map_or(&[], Vec::as_slice)
}

static BUILTIN: OnceLock<Vec<Palettes>> = OnceLock::new();

/// The shell's own themes, read from the files bundled into the binary the
/// first time one is asked for, in the order the theme list offers them.
///
/// A bundled file that cannot be read is left out rather than stopping the
/// shell; the tests read every one, so none ever is.
pub(crate) fn builtin_palettes() -> &'static [Palettes] {
    BUILTIN.get_or_init(|| {
        file::BUNDLED
            .iter()
            .filter_map(|text| file::read_bundled(text).ok())
            .collect()
    })
}

/// What a bundled theme's tables start from before its file sets every
/// colour and line in them, what the shell would draw in were none of the
/// bundled files readable — the terminal's own colours throughout — and what
/// text is laid out in where only the text is read.
pub(crate) const BLANK: Theme = Theme {
    name: "PLAIN",
    scene: Scene::None,
    border: BorderType::Plain,
    border_focus: BorderType::Thick,
    pane_bg: Color::Reset,
    frame: Color::Reset,
    frame_focus: Color::Reset,
    title: Color::Reset,
    fg: Color::Reset,
    dim: Color::Reset,
    hot: Color::Reset,
    warn: Color::Reset,
    menu_bg: Color::Reset,
    menu_fg: Color::Reset,
    menu_hot: Color::Reset,
    menu_border: BorderType::Plain,
    pulldown_fg: Color::Reset,
    pulldown_frame: Color::Reset,
    pulldown_dim: Color::Reset,
    menu_cursor_bg: Color::Reset,
    menu_cursor_fg: Color::Reset,
    keybar_bg: Color::Reset,
    keybar_fg: Color::Reset,
    fkey_bg: Color::Reset,
    fkey_fg: Color::Reset,
    add: Color::Reset,
    del: Color::Reset,
    diff_bg: Color::Reset,
    add_bg: Color::Reset,
    del_bg: Color::Reset,
    user: Color::Reset,
    user_bg: Color::Reset,
    suggestion: Color::Reset,
    agent: Color::Reset,
    tool: Color::Reset,
    dir: Color::Reset,
    code: Color::Reset,
    syntax: Syntax {
        keyword: Color::Reset,
        type_name: Color::Reset,
        function: Color::Reset,
        property: Color::Reset,
        string: Color::Reset,
        number: Color::Reset,
        constant: Color::Reset,
        comment: Color::Reset,
        attribute: Color::Reset,
    },
    command: Color::Reset,
    dialog_bg: Color::Reset,
    dialog_fg: Color::Reset,
    dialog_dim: Color::Reset,
    dialog_frame: Color::Reset,
    dialog_title: Color::Reset,
    cursor_bg: Color::Reset,
    cursor_fg: Color::Reset,
    shadow: Color::Reset,
    shadow_fg: Color::Reset,
    scroll_track: Track::Border,
    scroll_thumb: Color::Reset,
};

/// Makes `themes` offered alongside the built-in ones, by name, in the theme
/// list, the cycle, `--theme` and the config key. Done once, before anything
/// is drawn; a second call changes nothing and says so.
///
/// A name is the caller's to keep apart from the built-in ones: a theme named
/// like one of them would be found second and never chosen.
pub fn register_user(themes: Vec<Palettes>) -> bool {
    USER.set(themes).is_ok()
}

impl Theme {
    /// The colours a theme file may set, by the key it spells them with.
    pub const COLOUR_KEYS: [&'static str; 53] = [
        "pane_bg",
        "frame",
        "frame_focus",
        "title",
        "fg",
        "dim",
        "hot",
        "warn",
        "menu_bg",
        "menu_fg",
        "menu_hot",
        "pulldown_fg",
        "pulldown_frame",
        "pulldown_dim",
        "menu_cursor_bg",
        "menu_cursor_fg",
        "keybar_bg",
        "keybar_fg",
        "fkey_bg",
        "fkey_fg",
        "add",
        "del",
        "diff_bg",
        "add_bg",
        "del_bg",
        "user",
        "user_bg",
        "suggestion",
        "agent",
        "tool",
        "dir",
        "code",
        "command",
        "dialog_bg",
        "dialog_fg",
        "dialog_dim",
        "dialog_frame",
        "dialog_title",
        "cursor_bg",
        "cursor_fg",
        "shadow",
        "shadow_fg",
        "syntax_keyword",
        "syntax_type",
        "syntax_function",
        "syntax_property",
        "syntax_string",
        "syntax_number",
        "syntax_constant",
        "syntax_comment",
        "syntax_attribute",
        "scroll_track",
        "scroll_thumb",
    ];

    /// The lines a theme file may set, by the key it spells them with.
    pub const BORDER_KEYS: [&'static str; 3] = ["border", "border_focus", "menu_border"];

    /// This theme with the colour `key` set to `colour`, or `None` where no
    /// colour is called that. `scroll_track` shades the track in `colour`,
    /// in place of the border's line.
    #[must_use]
    pub fn with_colour(mut self, key: &str, colour: Color) -> Option<Self> {
        if key == "scroll_track" {
            self.scroll_track = Track::Shaded(colour);
            return Some(self);
        }
        *self.slot(key)? = colour;
        Some(self)
    }

    /// The colour this theme spells by `key`, or `None` where no colour is
    /// called that. `scroll_track` is the shaded band's colour, and `None`
    /// where the track is the border's own line.
    pub fn colour(mut self, key: &str) -> Option<Color> {
        match (key, self.scroll_track) {
            ("scroll_track", Track::Shaded(colour)) => Some(colour),
            ("scroll_track", Track::Border) => None,
            _ => self.slot(key).map(|slot| *slot),
        }
    }

    /// This theme with its scrollbar running along `track`.
    #[must_use]
    pub fn with_scroll_track(mut self, track: Track) -> Self {
        self.scroll_track = track;
        self
    }

    /// The line this theme spells by `key`, or `None` where no line is
    /// called that.
    pub fn line(&self, key: &str) -> Option<BorderType> {
        match key {
            "border" => Some(self.border),
            "border_focus" => Some(self.border_focus),
            "menu_border" => Some(self.menu_border),
            _ => None,
        }
    }

    /// This theme showing `scene` before anything has happened in a session.
    #[must_use]
    pub fn with_scene(mut self, scene: Scene) -> Self {
        self.scene = scene;
        self
    }

    /// Where the colour `key` names is kept, for every key but
    /// `scroll_track`, which is a [`Track`] rather than a colour.
    fn slot(&mut self, key: &str) -> Option<&mut Color> {
        let slot = match key {
            "scroll_thumb" => &mut self.scroll_thumb,
            "pane_bg" => &mut self.pane_bg,
            "frame" => &mut self.frame,
            "frame_focus" => &mut self.frame_focus,
            "title" => &mut self.title,
            "fg" => &mut self.fg,
            "dim" => &mut self.dim,
            "hot" => &mut self.hot,
            "warn" => &mut self.warn,
            "menu_bg" => &mut self.menu_bg,
            "menu_fg" => &mut self.menu_fg,
            "menu_hot" => &mut self.menu_hot,
            "pulldown_fg" => &mut self.pulldown_fg,
            "pulldown_frame" => &mut self.pulldown_frame,
            "pulldown_dim" => &mut self.pulldown_dim,
            "menu_cursor_bg" => &mut self.menu_cursor_bg,
            "menu_cursor_fg" => &mut self.menu_cursor_fg,
            "keybar_bg" => &mut self.keybar_bg,
            "keybar_fg" => &mut self.keybar_fg,
            "fkey_bg" => &mut self.fkey_bg,
            "fkey_fg" => &mut self.fkey_fg,
            "add" => &mut self.add,
            "del" => &mut self.del,
            "diff_bg" => &mut self.diff_bg,
            "add_bg" => &mut self.add_bg,
            "del_bg" => &mut self.del_bg,
            "user" => &mut self.user,
            "user_bg" => &mut self.user_bg,
            "suggestion" => &mut self.suggestion,
            "agent" => &mut self.agent,
            "tool" => &mut self.tool,
            "dir" => &mut self.dir,
            "code" => &mut self.code,
            "command" => &mut self.command,
            "dialog_bg" => &mut self.dialog_bg,
            "dialog_fg" => &mut self.dialog_fg,
            "dialog_dim" => &mut self.dialog_dim,
            "dialog_frame" => &mut self.dialog_frame,
            "dialog_title" => &mut self.dialog_title,
            "cursor_bg" => &mut self.cursor_bg,
            "cursor_fg" => &mut self.cursor_fg,
            "shadow" => &mut self.shadow,
            "shadow_fg" => &mut self.shadow_fg,
            "syntax_keyword" => &mut self.syntax.keyword,
            "syntax_type" => &mut self.syntax.type_name,
            "syntax_function" => &mut self.syntax.function,
            "syntax_property" => &mut self.syntax.property,
            "syntax_string" => &mut self.syntax.string,
            "syntax_number" => &mut self.syntax.number,
            "syntax_constant" => &mut self.syntax.constant,
            "syntax_comment" => &mut self.syntax.comment,
            "syntax_attribute" => &mut self.syntax.attribute,
            _ => return None,
        };
        Some(slot)
    }

    /// This theme with the line `key` set to `line`, or `None` where no line
    /// is called that.
    #[must_use]
    pub fn with_border(mut self, key: &str, line: BorderType) -> Option<Self> {
        match key {
            "border" => self.border = line,
            "border_focus" => self.border_focus = line,
            "menu_border" => self.menu_border = line,
            _ => return None,
        }
        Some(self)
    }

    /// The colour the open menu's hot letter is drawn in, on the inverted
    /// title's [`Theme::menu_fg`]: the accent, unless the accent is that very
    /// colour, as Neo's 24-bit table has it, when the letter would vanish.
    /// Then it is the title's own text colour, and the bold underline it is
    /// drawn with still marks it, as a menu's cursor row marks its hot letter.
    pub fn open_menu_hot(&self) -> Color {
        match self.hot == self.menu_fg {
            true => self.menu_bg,
            false => self.hot,
        }
    }

    /// This theme under another name, which is how the menu bar and the theme
    /// list call it.
    #[must_use]
    pub fn named(mut self, name: &'static str) -> Self {
        self.name = name;
        self
    }

    /// The design's own 24-bit table of this built-in theme, where it has
    /// one; its sixteen-colour table otherwise.
    pub fn deep(self) -> Self {
        self.at(Depth::TrueColour)
    }
}

/// The colour a theme file spells as `text`: `#rrggbb`, or one of the sixteen
/// names — `black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`,
/// `white`, `gray`, `dark-gray` and `light-` before the first six — and
/// whether it is a 24-bit one, which a terminal of sixteen cannot draw.
pub fn parse_colour(text: &str) -> Option<(Color, bool)> {
    let text = text.trim().to_ascii_lowercase();
    if let Some(hex) = text.strip_prefix('#') {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let channel = |at: usize| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok();
        return Some((Color::Rgb(channel(0)?, channel(2)?, channel(4)?), true));
    }
    let named = match text.as_str() {
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "white" => Color::White,
        "gray" | "grey" => Color::Gray,
        "dark-gray" | "dark-grey" => Color::DarkGray,
        "light-red" => Color::LightRed,
        "light-green" => Color::LightGreen,
        "light-yellow" => Color::LightYellow,
        "light-blue" => Color::LightBlue,
        "light-magenta" => Color::LightMagenta,
        "light-cyan" => Color::LightCyan,
        _ => return None,
    };
    Some((named, false))
}

/// The line a theme file spells as `text`.
pub fn parse_border(text: &str) -> Option<BorderType> {
    match text.trim().to_ascii_lowercase().as_str() {
        "plain" => Some(BorderType::Plain),
        "rounded" => Some(BorderType::Rounded),
        "double" => Some(BorderType::Double),
        "thick" => Some(BorderType::Thick),
        _ => None,
    }
}

impl Default for Theme {
    /// The first built-in theme, `cyber`.
    fn default() -> Self {
        builtin_palettes()
            .first()
            .map_or(BLANK, |palettes| palettes.sixteen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every colour of one theme, so that a field added to [`Theme`] and left
    /// out of a check here is a field the checks below do not cover.
    fn colours(t: &Theme) -> [Color; 41] {
        [
            t.pane_bg,
            t.frame,
            t.frame_focus,
            t.title,
            t.fg,
            t.dim,
            t.hot,
            t.warn,
            t.menu_bg,
            t.menu_fg,
            t.pulldown_fg,
            t.pulldown_frame,
            t.pulldown_dim,
            t.menu_cursor_bg,
            t.menu_cursor_fg,
            t.keybar_bg,
            t.keybar_fg,
            t.fkey_bg,
            t.fkey_fg,
            t.add,
            t.del,
            t.diff_bg,
            t.add_bg,
            t.del_bg,
            t.user,
            t.user_bg,
            t.suggestion,
            t.agent,
            t.tool,
            t.code,
            t.command,
            t.dialog_bg,
            t.dialog_fg,
            t.dialog_dim,
            t.dialog_frame,
            t.dialog_title,
            t.cursor_bg,
            t.cursor_fg,
            t.shadow,
            t.shadow_fg,
            t.scroll_thumb,
        ]
    }

    /// The bundled files were written out from the tables the shell drew
    /// in before they were files; each reads back as exactly those tables.
    #[test]
    fn every_bundled_file_reads_as_the_tables_it_was_written_from() {
        let pairs: Vec<(Theme, Theme)> = vec![
            (cyber(), cyber().deep()),
            (classic(), classic().deep()),
            (neo(), neo().deep()),
            (stellar(), stellar().deep()),
            (nexus(), nexus().deep()),
            (hal(), hal().deep()),
        ];
        assert_eq!(file::BUNDLED.len(), pairs.len());
        for (text, (sixteen, deep)) in file::BUNDLED.iter().zip(pairs) {
            let read = file::read_bundled(text)
                .unwrap_or_else(|refusal| panic!("{}: {refusal}", sixteen.name));
            assert_eq!(read.sixteen, sixteen, "{}", sixteen.name);
            assert_eq!(read.deep, deep, "{}", sixteen.name);
        }
    }

    #[test]
    fn the_default_theme_is_cyber() {
        assert_eq!(Theme::default(), cyber());
        assert_eq!(cyber().name, "CYBER");
        assert_eq!(builtins().first(), Some(&cyber()));
    }

    #[test]
    fn every_colour_of_every_sixteen_colour_table_is_one_of_the_sixteen_names() {
        // These are what a terminal that cannot draw 24-bit colour gets. A
        // truecolor value here would be drawn as an approximation, or not at
        // all, and would override a user's own scheme.
        for theme in builtins() {
            for colour in colours(&theme) {
                assert!(
                    !matches!(colour, Color::Rgb(..) | Color::Indexed(_)),
                    "{}: {colour:?} is not one of the sixteen named ANSI colours",
                    theme.name
                );
            }
        }
    }

    /// Readability in sixteen colours is the whole reason every theme has a
    /// named table, and the way to lose it is to put a colour on top of
    /// itself. Every pairing the drawing code makes is checked, at both
    /// depths, including the one that is not a foreground on a background: an
    /// F-key's label block has to stand out from the bar it sits in.
    #[test]
    fn nothing_any_theme_draws_is_drawn_on_top_of_its_own_colour() {
        for t in every_palette() {
            assert!(
                t.invisible().is_empty(),
                "{}: {:?} is invisible",
                t.name,
                t.invisible()
            );
        }
    }

    /// The transcript colours a glyph by what produced the line, so two kinds
    /// the operator has to tell apart cannot share a colour.
    #[test]
    fn every_theme_tells_the_operator_their_own_messages_from_the_agents() {
        for t in every_palette() {
            assert_ne!(t.user, t.agent, "{}", t.name);
            assert_ne!(t.agent, t.del, "{}", t.name);
        }
    }

    /// The transcript has four voices — the operator, the agent, the calls
    /// it made and everything secondary — and a reader scrolling back tells
    /// them apart by colour alone, so no two share one. A tool's name is the
    /// machinery's accent and is never drawn as the reply's own text colour.
    #[test]
    fn every_theme_draws_the_transcripts_four_voices_in_four_colours() {
        for t in every_palette() {
            let voices = [
                ("user", t.user),
                ("agent", t.agent),
                ("tool", t.tool),
                ("dim", t.dim),
            ];
            for (at, (one, a)) in voices.iter().enumerate() {
                for (other, b) in &voices[at + 1..] {
                    assert_ne!(a, b, "{}: {one} and {other} are one colour", t.name);
                }
            }
            assert_ne!(t.tool, t.fg, "{}: a tool reads as a reply", t.name);
        }
    }

    /// On a deep terminal "not the reply's colour" is not enough: a tool's
    /// name a shade off the body text still reads as loud as it. It is
    /// drawn darker than the reply, so what the agent ran recedes behind
    /// what it said.
    #[test]
    fn every_truecolor_palette_draws_a_tool_darker_than_a_reply() {
        for theme in [cyber(), neo(), stellar(), nexus(), hal()] {
            let t = theme.at(Depth::TrueColour);
            assert!(
                contrast(t.tool, t.pane_bg) < contrast(t.fg, t.pane_bg),
                "{}: a tool is as bright as a reply",
                t.name
            );
        }
    }

    /// The focused pane's border is brighter than the others'. The double
    /// border and the inverted title say which pane it is on their own; the
    /// colour is what makes it the first thing the eye finds.
    #[test]
    fn every_theme_draws_the_focused_pane_in_a_frame_of_its_own() {
        for t in every_palette() {
            assert_ne!(t.frame_focus, t.frame, "{}", t.name);
        }
    }

    /// Every theme in both depths it can be drawn in, which is what every
    /// check of a palette has to cover.
    fn every_palette() -> Vec<Theme> {
        builtins()
            .into_iter()
            .flat_map(|t| [t.at(Depth::Sixteen), t.at(Depth::TrueColour)])
            .collect()
    }

    /// On a terminal that draws 24-bit colour, `classic` is the CGA
    /// palette's own values, the blue Turbo Pascal's editor was drawn in
    /// rather than whatever the user's scheme calls blue; elsewhere it is
    /// the sixteen names, and the scheme decides.
    #[test]
    fn classic_on_a_deep_terminal_is_drawn_in_the_cga_palettes_own_values() {
        let deep = classic().at(Depth::TrueColour);
        assert_eq!(deep.name, "CLASSIC");
        assert_eq!(deep.scene, classic().scene);
        for (drawn, cga, what) in [
            (deep.pane_bg, 0x0000aa, "the editor's blue"),
            (deep.fg, 0xffff55, "the editor's yellow"),
            (deep.menu_bg, 0xaaaaaa, "the menu bar's grey"),
            (deep.menu_hot, 0xaa0000, "a hot letter's red"),
            (deep.cursor_bg, 0x00aa00, "the cursor bar's green"),
            (deep.frame_focus, 0xffffff, "the active window's white"),
            (deep.shadow, 0x000000, "a shadow's black"),
            (deep.shadow_fg, 0x555555, "what a shadow falls on"),
            (deep.warn, 0xaa5500, "the dark yellow CGA draws brown"),
            (deep.tool, 0x55ffff, "light cyan"),
            (deep.command, 0xff55ff, "light magenta"),
            (deep.del, 0xff5555, "light red"),
        ] {
            assert_eq!(drawn, hex(cga), "{what}");
        }
        assert_eq!(deep.border_focus, classic().border_focus);
        assert_eq!(deep.at(Depth::Sixteen), classic());
        assert_eq!(classic().at(Depth::Sixteen), classic());
    }

    /// The adapter's sixteen as IBM's technical reference lists them: each
    /// channel off, at two thirds or full, with a third added to every
    /// channel of the bright half, and the dark yellow's green halved.
    #[test]
    fn each_of_the_sixteen_names_is_the_value_the_cga_adapter_drew() {
        let drawn: Vec<Color> = SIXTEEN.into_iter().map(cga).collect();
        let adapter = [
            0x000000, 0xaa0000, 0x00aa00, 0xaa5500, 0x0000aa, 0xaa00aa, 0x00aaaa, 0xaaaaaa,
            0x555555, 0xff5555, 0x55ff55, 0xffff55, 0x5555ff, 0xff55ff, 0x55ffff, 0xffffff,
        ];
        assert_eq!(drawn, adapter.map(hex));
        assert_eq!(
            cga(hex(0x123456)),
            hex(0x123456),
            "a value is left as it is"
        );
    }

    /// `classic`'s scroll bars are Turbo Pascal's: a cyan shaded band whose
    /// thumb and arrows are cyan cells, in CGA's cyan on a deep terminal.
    #[test]
    fn classic_scrolls_on_turbo_pascals_cyan_band() {
        assert_eq!(classic().scroll_track, Track::Shaded(Color::Cyan));
        assert_eq!(classic().scroll_thumb, Color::Cyan);
        let deep = classic().at(Depth::TrueColour);
        assert_eq!(deep.scroll_track, Track::Shaded(hex(0x00aaaa)));
        assert_eq!(deep.scroll_thumb, hex(0x00aaaa));
    }

    /// Every other theme scrolls on the pane's own border, at either depth,
    /// with a thumb in its accent — or, in `cyber`, in what is secondary,
    /// since its accent marks what is live and a thumb on every pane drew
    /// more of it than anything live did.
    #[test]
    fn every_other_theme_scrolls_on_its_border_with_its_accent_for_a_thumb() {
        for t in every_palette()
            .into_iter()
            .filter(|t| t.name != classic().name)
        {
            assert_eq!(t.scroll_track, Track::Border, "{}", t.name);
            let thumb = match t.name {
                "CYBER" => t.dim,
                _ => t.hot,
            };
            assert_eq!(t.scroll_thumb, thumb, "{}", t.name);
        }
    }

    /// A theme file colours a thumb by `scroll_thumb`, and by `scroll_track`
    /// shades the track in a colour of its own instead of the border's line.
    #[test]
    fn a_theme_file_shades_the_track_and_colours_the_thumb() {
        let shaded = cyber()
            .with_colour("scroll_track", Color::Cyan)
            .and_then(|t| t.with_colour("scroll_thumb", Color::Yellow))
            .expect("both are colours a theme file may set");
        assert_eq!(shaded.scroll_track, Track::Shaded(Color::Cyan));
        assert_eq!(shaded.scroll_thumb, Color::Yellow);
        assert!(Theme::COLOUR_KEYS.contains(&"scroll_track"));
        assert!(Theme::COLOUR_KEYS.contains(&"scroll_thumb"));
        let lost = shaded
            .with_colour("scroll_track", shaded.pane_bg)
            .expect("a colour");
        assert!(lost.invisible().contains(&"a scrollbar's track"));
        let thumbless = cyber()
            .with_colour("scroll_thumb", cyber().pane_bg)
            .expect("a colour");
        assert!(thumbless.invisible().contains(&"a scrollbar's thumb"));
    }

    /// Each of the sixteen names has the one value CGA gave it, so the 24-bit
    /// table is the sixteen-colour one read through it, field for field.
    #[test]
    fn every_colour_of_classics_deep_table_is_its_named_colour_in_cga() {
        let deep = classic().at(Depth::TrueColour);
        let every = |t: &Theme| {
            let s = t.syntax;
            let mut all = colours(t).to_vec();
            all.extend([t.menu_hot, s.keyword, s.type_name, s.function, s.property]);
            all.extend([s.string, s.number, s.constant, s.comment, s.attribute]);
            all
        };
        for (named, drawn) in every(&classic()).into_iter().zip(every(&deep)) {
            assert!(!matches!(named, Color::Rgb(..)), "{named:?}");
            assert_eq!(drawn, cga(named), "{named:?}");
        }
    }

    /// Turbo Pascal's status line is one flat grey, its keys told from their
    /// labels by their red. A bar like that leaves nothing drawn on its own
    /// colour, since the key's number marks where each label starts; a flat
    /// bar whose numbers are the labels' own colour runs them together.
    #[test]
    fn a_flat_status_line_is_read_by_its_keys_colour_and_not_without_it() {
        let flat = Theme {
            keybar_bg: Color::Gray,
            fkey_bg: Color::Gray,
            keybar_fg: Color::Red,
            fkey_fg: Color::Black,
            ..cyber()
        };
        assert!(
            !flat.invisible().contains(&"an F-key label block"),
            "{:?}",
            flat.invisible()
        );
        let unmarked = Theme {
            keybar_fg: Color::Black,
            ..flat
        };
        assert!(
            unmarked.invisible().contains(&"an F-key label block"),
            "{:?}",
            unmarked.invisible()
        );
    }

    /// Two of the CGA sixteen against each other are what the sixteen names
    /// draw on a scheme with CGA's values, which is not measured; a colour
    /// that is not one of them is, whatever it is drawn on.
    #[test]
    fn a_pairing_of_two_cga_colours_is_not_measured_and_any_other_is() {
        let deep = classic().at(Depth::TrueColour);
        assert!(deep.illegible().is_empty(), "{:?}", deep.illegible());
        let near = deep
            .with_colour("hot", hex(0xb0b0b0))
            .expect("hot is a colour a theme file may set");
        assert!(
            near.illegible()
                .iter()
                .any(|(what, _)| *what == "a hint in a dialog"),
            "{:?}",
            near.illegible()
        );
    }

    /// `classic` is Turbo Pascal's IDE, role for role, where the shell has
    /// the role: each pair here is the foreground and background Turbo
    /// Pascal draws that part of its screen in.
    #[test]
    fn classic_draws_each_part_of_the_screen_in_turbo_pascals_colours() {
        let t = classic();
        for (ours, turbo, what) in [
            (
                (t.fg, t.pane_bg),
                (Color::LightYellow, Color::Blue),
                "the editor's text",
            ),
            (
                (t.code, t.pane_bg),
                (Color::White, Color::Blue),
                "the editor's words that stand out",
            ),
            (
                (t.frame, t.pane_bg),
                (Color::Gray, Color::Blue),
                "a window's frame",
            ),
            (
                (t.frame_focus, t.pane_bg),
                (Color::White, Color::Blue),
                "the active window's frame",
            ),
            (
                (t.title, t.pane_bg),
                (Color::White, Color::Blue),
                "a window's title",
            ),
            (
                (t.menu_fg, t.menu_bg),
                (Color::Black, Color::Gray),
                "the menu bar",
            ),
            (
                (t.menu_hot, t.menu_bg),
                (Color::Red, Color::Gray),
                "a menu's hot letter",
            ),
            (
                (t.pulldown_fg, t.menu_bg),
                (Color::Black, Color::Gray),
                "an open menu",
            ),
            (
                (t.pulldown_frame, t.menu_bg),
                (Color::Black, Color::Gray),
                "an open menu's frame",
            ),
            (
                (t.pulldown_dim, t.menu_bg),
                (Color::DarkGray, Color::Gray),
                "a greyed item",
            ),
            (
                (t.menu_cursor_fg, t.menu_cursor_bg),
                (Color::Black, Color::Green),
                "the selected item",
            ),
            (
                (t.fkey_fg, t.fkey_bg),
                (Color::Black, Color::Gray),
                "the status line",
            ),
            (
                (t.keybar_fg, t.keybar_bg),
                (Color::Red, Color::Gray),
                "a key on the status line",
            ),
            (
                (t.cursor_fg, t.cursor_bg),
                (Color::Black, Color::Green),
                "the cursor bar",
            ),
            (
                (t.dialog_fg, t.dialog_bg),
                (Color::Black, Color::Gray),
                "dialog text",
            ),
            (
                (t.dialog_dim, t.dialog_bg),
                (Color::DarkGray, Color::Gray),
                "a greyed line of a dialog",
            ),
            (
                (t.dialog_frame, t.dialog_bg),
                (Color::White, Color::Gray),
                "a dialog's frame",
            ),
            (
                (t.dialog_title, t.dialog_bg),
                (Color::White, Color::Gray),
                "a dialog's title",
            ),
            (
                (t.shadow_fg, t.shadow),
                (Color::DarkGray, Color::Black),
                "a shadow",
            ),
        ] {
            assert_eq!(ours, turbo, "{what}");
        }
        assert_eq!(t.menu_border, BorderType::Plain, "an open menu's frame");
        assert_eq!(t.border_focus, BorderType::Double, "the active window");
    }

    #[test]
    fn the_designed_themes_draw_their_own_colours_where_the_terminal_can() {
        let deep = cyber().at(Depth::TrueColour);
        assert_eq!(deep.name, "CYBER");
        assert_eq!(deep.hot, Color::Rgb(0x3e, 0xe6, 0x9a));
        assert_eq!(deep.frame_focus, deep.hot);
        assert_eq!(deep.title, Color::Rgb(0xff, 0x4f, 0xc0));
        assert_eq!(deep.user, Color::Rgb(0xe8, 0xb4, 0x5a));
        assert_eq!(deep.fg, Color::Rgb(0xe9, 0xe6, 0xe1));
        assert_eq!(neo().at(Depth::TrueColour).fg, Color::Rgb(0x9b, 0xff, 0xb0));
        assert_eq!(
            stellar().at(Depth::TrueColour).frame_focus,
            Color::Rgb(0x00, 0x78, 0xd4)
        );
        // And the way back is the sixteen-colour table itself.
        assert_eq!(deep.at(Depth::Sixteen), cyber());
    }

    /// `nexus` lights a room as noir photography did, warm in front and
    /// cold behind: everything the operator acts on in the lamp's amber,
    /// the chrome around it in the teal of light through smoke, at both
    /// depths.
    #[test]
    fn nexus_lights_what_the_operator_acts_on_amber_and_its_chrome_teal() {
        let deep = nexus().at(Depth::TrueColour);
        assert_eq!(deep.name, "NEXUS");
        for (t, amber, teal, neon) in [
            (deep, hex(0xff9a3c), hex(0x3fd2d8), hex(0xff5c8a)),
            (
                nexus(),
                Color::Yellow,
                Color::LightCyan,
                Color::LightMagenta,
            ),
        ] {
            for (drawn, what) in [
                (t.hot, "the accent"),
                (t.frame_focus, "the focused pane"),
                (t.keybar_fg, "the keys"),
                (t.cursor_bg, "a dialog's cursor"),
                (t.menu_cursor_bg, "a menu's cursor"),
                (t.scroll_thumb, "a scrollbar's thumb"),
            ] {
                assert_eq!(drawn, amber, "{}: {what}", t.name);
            }
            assert_eq!(t.title, teal, "{}: the titles", t.name);
            assert_eq!(t.command, neon, "{}: a command", t.name);
        }
        assert_eq!(deep.at(Depth::Sixteen), nexus());
        assert_eq!(deep.scene, Scene::Sprawl);
    }

    #[test]
    fn a_designed_theme_on_a_deep_terminal_is_drawn_in_nothing_but_its_design() {
        for theme in builtins() {
            let deep = theme.at(Depth::TrueColour);
            for colour in colours(&deep) {
                assert!(
                    matches!(colour, Color::Rgb(..)),
                    "{}: {colour:?} is a named colour in the truecolor palette, \
                     so the user's own scheme would repaint part of the design",
                    theme.name
                );
            }
        }
    }

    /// A 24-bit palette can put two colours a few points apart, so for it
    /// "not the same colour" is not enough: text has to stand off what it is
    /// drawn on by a contrast a reader can see. Three to one is the WCAG floor
    /// for large text; a terminal cell is small, but the check is against a
    /// palette choosing near-neighbours, not a certification.
    #[test]
    fn every_truecolor_palette_draws_its_text_legibly() {
        for theme in [cyber(), neo(), stellar(), nexus(), hal()] {
            let t = theme.at(Depth::TrueColour);
            assert!(
                t.illegible().is_empty(),
                "{}: {:?} is under 3 to 1 against its background",
                t.name,
                t.illegible()
            );
        }
    }

    /// The pairs the panes tell apart by colour as well as by a mark. The
    /// mark — a glyph, a sign, a line — is what a monochrome terminal keeps
    /// (`the_pane_with_the_keyboard_is_the_one_drawn_in_the_focus_line` and
    /// the glyph tests beside each pane prove that); these are the same
    /// distinctions checked in colour, at both depths, so no palette drops
    /// one of them to the mark alone.
    #[test]
    fn every_palette_keeps_the_distinctions_the_panes_rely_on() {
        for t in every_palette() {
            for (one, other, what) in [
                (t.frame_focus, t.frame, "focused and unfocused panes"),
                (t.add, t.del, "added and removed lines"),
                (t.hot, t.dim, "unpushed and pushed commits"),
                (t.agent, t.del, "a running agent and a failed one"),
                (t.tool, t.del, "a tool call and a failed one"),
                (t.fg, t.warn, "a usage window and one running low"),
                (t.command, t.fg, "a command named in a prompt and its words"),
                (
                    t.command,
                    t.hot,
                    "the composer holding a command and a prompt",
                ),
                (
                    t.command,
                    t.frame,
                    "the rule over a command and over a prompt",
                ),
                (
                    t.command,
                    t.user,
                    "a command named in a sent prompt and the prompt around it",
                ),
                (t.warn, t.del, "a usage window running low and one run out"),
                (t.dir, t.fg, "a directory of the Editor's tree and a file"),
                (t.dir, t.hot, "a directory and a file an agent is editing"),
                (t.dir, t.tool, "a directory and a file an agent is reading"),
                (
                    t.suggestion,
                    t.dim,
                    "the suggested prompt and the key hints beside it",
                ),
            ] {
                assert_ne!(one, other, "{}: {what} are one colour", t.name);
            }
        }
    }

    /// The border line is the mark of the pane with the keyboard that a
    /// monochrome terminal keeps, so no theme may draw it in the line the
    /// other panes are drawn in.
    #[test]
    fn every_theme_draws_the_focused_pane_in_a_line_of_its_own() {
        for t in every_palette() {
            assert_ne!(t.border_focus, t.border, "{}", t.name);
        }
    }

    #[test]
    fn the_border_is_the_designs_turbo_vision_doubles_and_editor_single_lines() {
        for t in [classic(), neo(), nexus()] {
            assert_eq!(
                (t.border, t.border_focus),
                (BorderType::Plain, BorderType::Double)
            );
        }
        for t in [cyber(), stellar(), hal()] {
            assert_eq!(
                (t.border, t.border_focus),
                (BorderType::Plain, BorderType::Thick)
            );
        }
    }

    /// `hal` is black and white with one red: the indicator's, on everything
    /// the operator acts on and on the agent's mark, at both depths, and an
    /// error in another red, so a failure never reads as the accent.
    #[test]
    fn hal_marks_what_the_operator_acts_on_and_the_agent_in_one_red() {
        let deep = hal().at(Depth::TrueColour);
        assert_eq!(deep.name, "HAL");
        assert_eq!(deep.scene, Scene::Earthrise);
        for (t, red) in [(deep, hex(0xff3d1f)), (hal(), Color::LightRed)] {
            for (drawn, what) in [
                (t.hot, "the accent"),
                (t.frame_focus, "the focused pane"),
                (t.keybar_fg, "the keys"),
                (t.cursor_bg, "a dialog's cursor"),
                (t.menu_cursor_bg, "a menu's cursor"),
                (t.agent, "the agent's mark"),
            ] {
                assert_eq!(drawn, red, "{}: {what}", t.name);
            }
            assert_ne!(t.del, red, "{}: an error reads as the accent", t.name);
        }
        assert_eq!(deep.at(Depth::Sixteen), hal());
    }

    #[test]
    fn cycling_from_a_truecolor_palette_moves_to_the_next_theme() {
        assert_eq!(cyber().at(Depth::TrueColour).next(), classic());
        assert_eq!(stellar().at(Depth::TrueColour).next(), nexus());
        assert_eq!(nexus().at(Depth::TrueColour).next(), hal());
        assert_eq!(hal().at(Depth::TrueColour).next(), cyber());
    }

    #[test]
    fn a_terminal_is_deep_when_colorterm_says_so_and_sixteen_otherwise() {
        assert_eq!(Depth::from_colorterm(Some("truecolor")), Depth::TrueColour);
        assert_eq!(Depth::from_colorterm(Some("24bit")), Depth::TrueColour);
        assert_eq!(Depth::from_colorterm(Some("TrueColor")), Depth::TrueColour);
        assert_eq!(Depth::from_colorterm(Some("")), Depth::Sixteen);
        assert_eq!(Depth::from_colorterm(Some("yes")), Depth::Sixteen);
        assert_eq!(Depth::from_colorterm(None), Depth::Sixteen);
    }

    #[test]
    fn a_theme_is_selected_by_its_name_however_it_is_capitalised() {
        assert_eq!(Theme::by_name("classic"), Some(classic()));
        assert_eq!(Theme::by_name("cyber"), Some(cyber()));
        assert_eq!(Theme::by_name("stellar"), Some(stellar()));
        assert_eq!(Theme::by_name("neo"), Some(neo()));
        assert_eq!(Theme::by_name("nexus"), Some(nexus()));
        assert_eq!(Theme::by_name("Nexus"), Some(nexus()));
        assert_eq!(Theme::by_name("hal"), Some(hal()));
        assert_eq!(Theme::by_name("HAL"), Some(hal()));
        assert_eq!(Theme::by_name("NEO"), Some(neo()));
        assert_eq!(Theme::by_name("Neo"), Some(neo()));
        assert_eq!(Theme::by_name("matrix"), None);
        assert_eq!(Theme::by_name(""), None);
    }

    /// `stellar` was called `modern`, and a config, a theme file's base or a
    /// remembered pick written then still says so: it opens in `stellar`
    /// rather than refusing to start, while the theme list offers only the
    /// name it has now.
    #[test]
    fn a_theme_is_still_found_by_the_name_it_went_by_before() {
        assert_eq!(Theme::by_name("modern"), Some(stellar()));
        assert_eq!(Theme::by_name("MODERN"), Some(stellar()));
        assert_eq!(Theme::builtin("Modern"), Some(stellar()));
        assert!(Theme::all().iter().all(|theme| theme.name != "MODERN"));
        assert!(!listed().contains("modern"));
    }

    /// The stellar theme is VS Code's Dark Modern where the editor has the
    /// role: each pair here is the value the editor's own theme file gives
    /// that part of its window.
    #[test]
    fn stellar_draws_each_part_of_the_screen_in_vs_codes_dark_modern_colours() {
        let t = stellar().at(Depth::TrueColour);
        let rgb = |value: u32| {
            let [_, r, g, b] = value.to_be_bytes();
            Color::Rgb(r, g, b)
        };
        for (ours, code, what) in [
            (t.pane_bg, 0x1f1f1f, "editor.background"),
            (t.menu_bg, 0x181818, "titleBar.activeBackground"),
            (t.keybar_bg, 0x181818, "statusBar.background"),
            (t.frame, 0x2b2b2b, "sideBar.border"),
            (t.frame_focus, 0x0078d4, "focusBorder"),
            (t.fg, 0xcccccc, "foreground"),
            (t.dim, 0x9d9d9d, "descriptionForeground"),
            (t.hot, 0x4daafc, "textLink.foreground"),
            (t.del, 0xf85149, "errorForeground"),
            (t.warn, 0xcca700, "editorWarning.foreground"),
            (t.add, 0x2ea043, "editorGutter.addedBackground"),
            (
                t.title,
                0xe2c08d,
                "gitDecoration.modifiedResourceForeground",
            ),
            (t.fkey_bg, 0x313131, "button.secondaryBackground"),
            (t.dialog_bg, 0x222222, "quickInput.background"),
            (t.menu_cursor_bg, 0x0078d4, "menu.selectionBackground"),
        ] {
            assert_eq!(ours, rgb(code), "{what}");
        }
    }

    #[test]
    fn cycling_reaches_every_theme_and_comes_back_to_where_it_started() {
        let mut theme = Theme::default();
        let mut seen = vec![theme];
        for _ in 1..builtins().len() {
            theme = theme.next();
            assert!(!seen.contains(&theme), "{} came round twice", theme.name);
            seen.push(theme);
        }
        assert_eq!(seen.len(), builtins().len());
        assert_eq!(theme.next(), Theme::default());
    }

    #[test]
    fn the_names_are_listed_the_way_a_sentence_lists_them() {
        assert_eq!(
            listed(),
            "`cyber`, `classic`, `neo`, `stellar`, `nexus` or `hal`"
        );
    }

    #[test]
    fn no_color_draws_the_sixteen_whatever_colorterm_says() {
        assert_eq!(Depth::from_env(Some("truecolor"), None), Depth::TrueColour);
        assert_eq!(
            Depth::from_env(Some("truecolor"), Some("1")),
            Depth::Sixteen
        );
        assert_eq!(Depth::from_env(Some("24bit"), Some("")), Depth::TrueColour);
        assert_eq!(Depth::from_env(None, Some("1")), Depth::Sixteen);
    }
}
