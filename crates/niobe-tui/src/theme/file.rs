// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A theme file: the one way a theme is written, whether it is one of the
//! shell's own or one a user wrote.
//!
//! ```toml
//! name = "midnight"     # what the menu calls it; the file's name where left out
//! base = "cyber"        # a built-in theme what the file leaves out is taken
//!                       # from; `cyber` where left out
//! scene = "rain"        # a built-in scene, or "none"; the base's where left out
//!
//! [borders]
//! border = "rounded"
//!
//! [colors]              # both tables, or the 24-bit one alone for a hex value
//! hot = "#ff8800"
//! fg = "white"
//!
//! [sixteen]             # the sixteen-colour table alone, in the sixteen names
//! hot = "light-yellow"
//! ```
//!
//! A theme has two tables: the sixteen ANSI names, which a terminal draws in
//! its own scheme, and 24-bit values, which a terminal that says it can draw
//! them gets instead. A colour in `[colors]` spelled as a name is set in
//! both; one spelled `#rrggbb` only in the 24-bit table, since a terminal of
//! sixteen cannot draw it. `[sixteen]` sets the sixteen-colour table alone,
//! and is laid over `[colors]` wherever in the file it is written.
//!
//! `scene` may instead be a table of text frames, which the session pane
//! shows in turn while nothing has happened in it — see [`Flipbook`]:
//!
//! ```toml
//! [scene]
//! frames = ['''
//!  (o_o)
//! ''', '''
//!  (-_-)
//! ''']
//! interval_ms = 800     # how long each frame is shown; 500 where left out
//! color = "hot"         # the theme colour it is drawn in; `hot` where left out
//! ```
//!
//! `docs/themes.md` at the repository's root is this format written out for
//! the people, and the agents, who write themes.
//!
//! The shell's own themes are files of this kind, bundled into the binary,
//! and read by [`read_bundled`], which holds them to setting everything: a
//! colour left out of one would otherwise be some other theme's without
//! anyone deciding it. A user's file is read by [`read`]. Either is refused
//! where a key is unknown, a value is not one, the file is not TOML, or the
//! theme draws something on top of its own colour or, in 24-bit, at less
//! than 3 to 1 against what it is drawn on — at the key's line where there
//! is one.

use std::fmt;

use ratatui::style::Color;
use ratatui::widgets::BorderType;
use toml::de::{DeTable, DeValue};

use super::{Flipbook, Palettes, Scene, Theme, Track};

/// The shell's own themes, as the files they are written in, in the order
/// the theme list offers them: the first is the default.
pub(crate) const BUNDLED: [&str; 5] = [
    include_str!("../../themes/cyber.toml"),
    include_str!("../../themes/classic.toml"),
    include_str!("../../themes/neo.toml"),
    include_str!("../../themes/stellar.toml"),
    include_str!("../../themes/nexus.toml"),
];

/// How long a flipbook's frame is shown where its file does not say.
const DEFAULT_INTERVAL_MS: u64 = 500;
/// The colour a flipbook is drawn in where its file does not say.
const DEFAULT_SCENE_COLOUR: &str = "hot";

/// Why a theme file was not taken: what is wrong, and the line it is on
/// where it is on one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    line: Option<usize>,
    message: String,
}

impl Refusal {
    /// The line of the file the problem is on, counted from one; `None` where
    /// it is with the file as a whole.
    pub fn line(&self) -> Option<usize> {
        self.line
    }

    /// What is wrong.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The refusal as said of the file at `path`: `path:line: what`, or
    /// `path: what` where it is on no line.
    pub fn at(&self, path: &str) -> String {
        match self.line {
            Some(line) => format!("{path}:{line}: {}", self.message),
            None => format!("{path}: {}", self.message),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {line}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

/// The text of the shell's own theme called `name`, case ignored, as it is
/// bundled: what `niobe themes show` prints for a user to start from.
pub fn bundled(name: &str) -> Option<&'static str> {
    let wanted = super::Theme::builtin(name)?;
    BUNDLED
        .into_iter()
        .find(|text| read_bundled(text).is_ok_and(|read| read.sixteen.name == wanted.name))
}

/// The theme a user's file holds, `stem` being the file's name without its
/// extension, which names the theme where the file does not.
///
/// What the file leaves out is its base's, `cyber` where it names none. Its
/// name may not be a built-in theme's.
pub fn read(text: &str, stem: &str) -> Result<Palettes, Refusal> {
    let spelled = spell(text)?;
    let base = match &spelled.base {
        Some((wanted, at)) => base_called(wanted, *at)?,
        None => super::builtin_palettes()
            .first()
            .copied()
            .ok_or_else(|| whole("there is no built-in theme to lay this one over"))?,
    };
    let called = match &spelled.name {
        Some((name, _)) => name.clone(),
        None => stem.to_owned(),
    };
    if !is_a_name(&called) {
        return Err(whole("the theme has no name; set `name` or name the file"));
    }
    if Theme::builtin(&called).is_some() {
        let line = spelled.name.as_ref().map(|(_, at)| *at);
        return Err(Refusal {
            line,
            message: format!("`{called}` is the name of a built-in theme"),
        });
    }
    finish(base, &spelled, called)
}

/// The shell's own theme in `text`, which has to set its name, its scene,
/// every line and every colour at both depths, and names no base.
pub(crate) fn read_bundled(text: &str) -> Result<Palettes, Refusal> {
    let spelled = spell(text)?;
    // Never looked up here: the built-in themes are what is being read.
    if let Some((_, at)) = spelled.base {
        return Err(said(at, "base: a bundled theme is written whole"));
    }
    let Some((called, _)) = spelled.name.clone() else {
        return Err(whole("a bundled theme names itself"));
    };
    if spelled.scene.is_none() {
        return Err(whole("a bundled theme names its scene"));
    }
    for key in Theme::BORDER_KEYS {
        if !spelled.borders.iter().any(|(set, _)| *set == key) {
            return Err(whole(&format!("borders.{key} is not set")));
        }
    }
    for key in Theme::COLOUR_KEYS {
        if !spelled.colours.iter().any(|set| set.key == key) {
            return Err(whole(&format!("colors.{key} is not set")));
        }
        let named = |set: &&Set| set.key == key && !set.value.is_hex();
        let in_sixteen = spelled.sixteen.iter().any(|set| set.key == key)
            || spelled.colours.iter().any(|set| named(&set));
        if !in_sixteen {
            return Err(whole(&format!("sixteen.{key} is not set")));
        }
    }
    let blank = Palettes {
        sixteen: super::BLANK,
        deep: super::BLANK,
    };
    finish(blank, &spelled, called)
}

/// What a file spelled, read but not yet laid over anything.
struct Spelled {
    name: Option<(String, usize)>,
    /// The built-in theme `base` named, and its line, not yet looked up.
    base: Option<(String, usize)>,
    scene: Option<Scene>,
    colours: Vec<Set>,
    sixteen: Vec<Set>,
    borders: Vec<(&'static str, BorderType)>,
}

/// A colour a file set, under the key it spelled it with.
struct Set {
    key: &'static str,
    value: Value,
    line: usize,
}

/// What a colour key was set to.
#[derive(Clone, Copy)]
enum Value {
    /// A colour, and whether it was spelled `#rrggbb`.
    Colour(Color, bool),
    /// `scroll_track = "border"`: the scrollbar runs along the border's line.
    Border,
}

impl Value {
    fn is_hex(self) -> bool {
        matches!(self, Value::Colour(_, true))
    }
}

/// Reads `text` into what it spells, refusing what is not a theme.
fn spell(text: &str) -> Result<Spelled, Refusal> {
    let line = |at: usize| line_of(text, at);
    let root = DeTable::parse(text).map_err(|error| Refusal {
        line: Some(line(error.span().map_or(0, |span| span.start))),
        message: error.message().to_owned(),
    })?;
    let mut spelled = Spelled {
        name: None,
        base: None,
        scene: None,
        colours: Vec::new(),
        sixteen: Vec::new(),
        borders: Vec::new(),
    };
    for (key, value) in root.get_ref() {
        let at = line(key.span().start);
        let at_value = line(value.span().start);
        match key.get_ref().as_ref() {
            "name" => {
                let wanted = string(value, at, "name")?;
                if !is_a_name(wanted) {
                    return Err(said(
                        at_value,
                        "name: a name has to be one line of text, read as written",
                    ));
                }
                spelled.name = Some((wanted.to_owned(), at));
            }
            "base" => {
                let wanted = string(value, at, "base")?;
                spelled.base = Some((wanted.to_owned(), at_value));
            }
            "scene" => spelled.scene = Some(scene(value, text)?),
            "colors" | "colours" => {
                spelled.colours = colours(value, text, "colors", true)?;
            }
            "sixteen" => spelled.sixteen = colours(value, text, "sixteen", false)?,
            "borders" => spelled.borders = borders(value, text)?,
            other => {
                return Err(said(
                    at,
                    &format!(
                        "{other}: unknown key; expected `name`, `base`, `scene`, `colors`, \
                         `sixteen` or `borders`"
                    ),
                ));
            }
        }
    }
    Ok(spelled)
}

/// Both tables of the built-in theme a file's `base` names, at line `at`.
fn base_called(wanted: &str, at: usize) -> Result<Palettes, Refusal> {
    if super::removed(wanted) {
        return Err(said(
            at,
            &format!(
                "base: the `{wanted}` theme was removed from Niobe; expected {}",
                builtin_names()
            ),
        ));
    }
    Theme::builtin(wanted)
        .and_then(|theme| {
            super::builtin_palettes()
                .iter()
                .copied()
                .find(|palettes| palettes.sixteen.name == theme.name)
        })
        .ok_or_else(|| {
            said(
                at,
                &format!(
                    "base: `{wanted}` is not a built-in theme; expected {}",
                    builtin_names()
                ),
            )
        })
}

/// The colours a `[colors]` or `[sixteen]` table sets; `hex` is whether it
/// may spell a 24-bit one.
fn colours(
    value: &toml::Spanned<DeValue<'_>>,
    text: &str,
    table: &str,
    hex: bool,
) -> Result<Vec<Set>, Refusal> {
    let DeValue::Table(entries) = value.get_ref() else {
        return Err(said(
            line_of(text, value.span().start),
            &format!("{table}: expected a table of colours"),
        ));
    };
    let mut set = Vec::new();
    for (key, value) in entries {
        let at = line_of(text, key.span().start);
        let shown = format!("{table}.{}", key.get_ref());
        let key = Theme::COLOUR_KEYS
            .into_iter()
            .find(|known| *known == key.get_ref().as_ref())
            .ok_or_else(|| {
                said(
                    at,
                    &format!(
                        "{shown}: unknown colour; expected one of {}",
                        Theme::COLOUR_KEYS.join(", ")
                    ),
                )
            })?;
        let spelled = string(value, at, &shown)?;
        let at_value = line_of(text, value.span().start);
        let parsed = match (key, spelled.trim().to_ascii_lowercase().as_str()) {
            ("scroll_track", "border") => Value::Border,
            _ => {
                let (colour, is_hex) = super::parse_colour(spelled).ok_or_else(|| {
                    said(
                        at_value,
                        &format!(
                            "{shown}: `{spelled}` is not a colour; expected {}",
                            expected(hex, key)
                        ),
                    )
                })?;
                if is_hex && !hex {
                    return Err(said(
                        at_value,
                        &format!(
                            "{shown}: `{spelled}` is a 24-bit colour; the sixteen-colour table \
                             takes {}",
                            expected(false, key)
                        ),
                    ));
                }
                Value::Colour(colour, is_hex)
            }
        };
        set.push(Set {
            key,
            value: parsed,
            line: at_value,
        });
    }
    Ok(set)
}

/// What a colour key takes, in words.
fn expected(hex: bool, key: &str) -> String {
    let names = "black, red, green, yellow, blue, magenta, cyan, white, gray, dark-gray, \
                 light-red, light-green, light-yellow, light-blue, light-magenta, light-cyan";
    let border = match key {
        "scroll_track" => ", or `border` for the border's own line",
        _ => "",
    };
    match hex {
        true => format!("#rrggbb or one of {names}{border}"),
        false => format!("one of {names}{border}"),
    }
}

/// The lines a `[borders]` table sets.
fn borders(
    value: &toml::Spanned<DeValue<'_>>,
    text: &str,
) -> Result<Vec<(&'static str, BorderType)>, Refusal> {
    let DeValue::Table(entries) = value.get_ref() else {
        return Err(said(
            line_of(text, value.span().start),
            "borders: expected a table of lines",
        ));
    };
    let mut set = Vec::new();
    for (key, value) in entries {
        let at = line_of(text, key.span().start);
        let shown = format!("borders.{}", key.get_ref());
        let key = Theme::BORDER_KEYS
            .into_iter()
            .find(|known| *known == key.get_ref().as_ref())
            .ok_or_else(|| {
                said(
                    at,
                    &format!(
                        "{shown}: unknown line; expected one of {}",
                        Theme::BORDER_KEYS.join(", ")
                    ),
                )
            })?;
        let spelled = string(value, at, &shown)?;
        let line = super::parse_border(spelled).ok_or_else(|| {
            said(
                line_of(text, value.span().start),
                &format!(
                    "{shown}: `{spelled}` is not a line; expected plain, rounded, double or thick"
                ),
            )
        })?;
        set.push((key, line));
    }
    Ok(set)
}

/// The scene `scene` names: a word, or a table of frames.
fn scene(value: &toml::Spanned<DeValue<'_>>, text: &str) -> Result<Scene, Refusal> {
    let at = line_of(text, value.span().start);
    let words = || {
        Scene::NAMED
            .iter()
            .map(|(word, _)| format!("`{word}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match value.get_ref() {
        DeValue::String(word) => Scene::NAMED
            .iter()
            .find(|(named, _)| named.eq_ignore_ascii_case(word.trim()))
            .map(|(_, scene)| *scene)
            .ok_or_else(|| {
                let why = match super::removed_scene(word.trim()) {
                    true => format!("`{word}` was removed from Niobe with the `hal` theme"),
                    false => format!("`{word}` is not a scene"),
                };
                said(
                    at,
                    &format!(
                        "scene: {why}; expected {} or a [scene] table of frames",
                        words()
                    ),
                )
            }),
        DeValue::Table(entries) => flipbook(entries, text, at),
        _ => Err(said(
            at,
            &format!(
                "scene: expected one of {} or a [scene] table of frames",
                words()
            ),
        )),
    }
}

/// The flipbook a `[scene]` table spells, starting at line `at`.
fn flipbook(entries: &DeTable<'_>, text: &str, at: usize) -> Result<Scene, Refusal> {
    let mut frames: Option<(Vec<&str>, usize)> = None;
    let mut interval = DEFAULT_INTERVAL_MS;
    let mut colour = DEFAULT_SCENE_COLOUR;
    for (key, value) in entries {
        let key_at = line_of(text, key.span().start);
        match key.get_ref().as_ref() {
            "frames" => {
                let DeValue::Array(items) = value.get_ref() else {
                    return Err(said(key_at, "scene.frames: expected a list of strings"));
                };
                let mut texts = Vec::with_capacity(items.len());
                for item in items {
                    match item.get_ref() {
                        DeValue::String(frame) => texts.push(frame.as_ref()),
                        _ => {
                            return Err(said(
                                line_of(text, item.span().start),
                                "scene.frames: every frame is a string",
                            ));
                        }
                    }
                }
                frames = Some((texts, key_at));
            }
            "interval_ms" => {
                let DeValue::Integer(number) = value.get_ref() else {
                    return Err(said(key_at, "scene.interval_ms: expected a whole number"));
                };
                interval = u64::from_str_radix(number.as_str(), number.radix()).map_err(|_| {
                    said(
                        key_at,
                        "scene.interval_ms: expected a whole number of milliseconds",
                    )
                })?;
            }
            "color" | "colour" => {
                let wanted = string(value, key_at, "scene.color")?;
                colour = Theme::COLOUR_KEYS
                    .into_iter()
                    .find(|known| *known == wanted && *known != "scroll_track")
                    .ok_or_else(|| {
                        said(
                            key_at,
                            &format!(
                                "scene.color: `{wanted}` is not a colour of the theme; expected \
                                 a key of [colors] such as hot, fg, dim or title"
                            ),
                        )
                    })?;
            }
            other => {
                return Err(said(
                    key_at,
                    &format!(
                        "scene.{other}: unknown key; expected `frames`, `interval_ms` or `color`"
                    ),
                ));
            }
        }
    }
    let Some((frames, frames_at)) = frames else {
        return Err(said(at, "scene: a [scene] table needs `frames`"));
    };
    let book = Flipbook::new(&frames, interval, colour)
        .map_err(|problem| said(frames_at, &format!("scene: {problem}")))?;
    // A scene lives as long as the process does, as a theme's name does: a
    // file is read once, and what it holds is held to a few screens.
    Ok(Scene::Flipbook(Box::leak(Box::new(book))))
}

/// `spelled` laid over `base`, named `called`, and checked for what cannot
/// be read.
fn finish(base: Palettes, spelled: &Spelled, called: String) -> Result<Palettes, Refusal> {
    // A theme's name lives as long as the process does: it is read once, and
    // a handful of files is a handful of names.
    let name: &'static str = Box::leak(called.into_boxed_str());
    let mut sixteen = base.sixteen.named(name);
    let mut deep = base.deep.named(name);
    for set in &spelled.colours {
        deep = with(deep, set)?;
        if !set.value.is_hex() {
            sixteen = with(sixteen, set)?;
        }
    }
    for set in &spelled.sixteen {
        sixteen = with(sixteen, set)?;
    }
    for (key, line) in &spelled.borders {
        sixteen = sixteen
            .with_border(key, *line)
            .ok_or_else(|| whole(&format!("borders.{key}: unknown line")))?;
        deep = deep
            .with_border(key, *line)
            .ok_or_else(|| whole(&format!("borders.{key}: unknown line")))?;
    }
    if let Some(scene) = spelled.scene {
        sixteen = sixteen.with_scene(scene);
        deep = deep.with_scene(scene);
    }
    for (palette, depth) in [(&sixteen, "sixteen-colour"), (&deep, "24-bit")] {
        if let Some(what) = palette.invisible().first() {
            return Err(whole(&format!(
                "the {depth} table draws {what} on top of its own colour"
            )));
        }
    }
    if let Some((what, ratio)) = deep.illegible().first() {
        return Err(whole(&format!(
            "the 24-bit table draws {what} at {ratio:.1} to 1 against its background; 3 to 1 is \
             the least that can be read"
        )));
    }
    Ok(Palettes { sixteen, deep })
}

/// `theme` with the colour `set` names set.
fn with(theme: Theme, set: &Set) -> Result<Theme, Refusal> {
    match set.value {
        Value::Border => Ok(theme.with_scroll_track(Track::Border)),
        Value::Colour(colour, _) => theme
            .with_colour(set.key, colour)
            .ok_or_else(|| said(set.line, &format!("{}: unknown colour", set.key))),
    }
}

/// What `value` is as text, or the refusal that says it is not.
fn string<'a>(
    value: &'a toml::Spanned<DeValue<'_>>,
    line: usize,
    key: &str,
) -> Result<&'a str, Refusal> {
    match value.get_ref() {
        DeValue::String(text) => Ok(text),
        _ => Err(said(line, &format!("{key}: expected a string"))),
    }
}

/// Whether `text` can name a theme: some text, on one line, that reads as
/// written — no direction mark reordering what follows it and no mark that
/// draws nothing, either of which would let a name read as another's.
fn is_a_name(text: &str) -> bool {
    !text.trim().is_empty() && !text.chars().any(hides_how_a_name_reads)
}

/// Whether `c` acts on the terminal, reorders the text after it or draws
/// nothing, rather than being read where it stands.
fn hides_how_a_name_reads(c: char) -> bool {
    crate::text::is_control(c) || crate::ui::is_direction_mark(c) || crate::text::draws_nothing(c)
}

/// The line of `text` the byte `at` is on, counted from one.
fn line_of(text: &str, at: usize) -> usize {
    text.get(..at)
        .map_or(1, |head| head.matches('\n').count() + 1)
}

fn said(line: usize, message: &str) -> Refusal {
    Refusal {
        line: Some(line),
        message: message.to_owned(),
    }
}

fn whole(message: &str) -> Refusal {
    Refusal {
        line: None,
        message: message.to_owned(),
    }
}

/// The built-in themes' names, each in backticks, for a refusal to list.
fn builtin_names() -> String {
    super::builtin_palettes()
        .iter()
        .map(|palettes| format!("`{}`", palettes.sixteen.name.to_lowercase()))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::theme::{cyber, neo};

    fn refused(text: &str) -> Refusal {
        read(text, "dusk").expect_err("not a theme that can be taken")
    }

    #[test]
    fn the_sixteen_table_sets_what_a_terminal_of_sixteen_draws_and_nothing_else() {
        let read = read(
            "[colors]\nhot = \"#ff8800\"\n[sixteen]\nhot = \"light-yellow\"\n",
            "dusk",
        )
        .expect("a theme");

        assert_eq!(read.sixteen.hot, Color::LightYellow);
        assert_eq!(read.deep.hot, Color::Rgb(0xff, 0x88, 0x00));
    }

    #[test]
    fn a_hex_colour_in_colors_is_the_24_bit_tables_alone_and_a_name_is_both_tables() {
        let read =
            read("[colors]\nhot = \"#ff8800\"\nfg = \"light-cyan\"\n", "dusk").expect("a theme");

        assert_eq!(read.sixteen.hot, cyber().hot, "the sixteen keep the base's");
        assert_eq!(read.deep.hot, Color::Rgb(0xff, 0x88, 0x00));
        assert_eq!(read.sixteen.fg, Color::LightCyan);
        assert_eq!(read.deep.fg, Color::LightCyan);
    }

    #[test]
    fn the_sixteen_table_is_laid_over_colors_wherever_it_is_written() {
        let read = read(
            "[sixteen]\nhot = \"light-yellow\"\n[colors]\nhot = \"light-red\"\n",
            "dusk",
        )
        .expect("a theme");

        assert_eq!(read.sixteen.hot, Color::LightYellow);
        assert_eq!(read.deep.hot, Color::LightRed);
    }

    #[test]
    fn the_sixteen_table_takes_the_sixteen_names_only() {
        let said = refused("[sixteen]\nfg = \"white\"\nhot = \"#ffffff\"\n");

        assert_eq!(said.line(), Some(3));
        assert!(said.message().starts_with("sixteen.hot: "), "{said}");
        assert!(said.message().contains("24-bit"), "{said}");
    }

    #[test]
    fn a_scroll_track_is_a_shaded_colour_or_the_borders_own_line() {
        let shaded = read("base = \"classic\"\n", "dusk").expect("classic shades its track");
        assert!(matches!(shaded.sixteen.scroll_track, Track::Shaded(_)));

        let plain = read(
            "base = \"classic\"\n[colors]\nscroll_track = \"border\"\n",
            "dusk",
        )
        .expect("a track back on the border");
        assert_eq!(plain.sixteen.scroll_track, Track::Border);
        assert_eq!(plain.deep.scroll_track, Track::Border);

        let said = refused("[colors]\nscroll_thumb = \"border\"\n");
        assert!(said.message().contains("scroll_thumb"), "{said}");
    }

    #[test]
    fn a_scene_is_named_by_a_word_or_left_as_the_bases() {
        for (word, scene) in Scene::NAMED {
            let read = read(&format!("scene = \"{word}\"\n"), "dusk").expect("a scene");
            assert_eq!(read.sixteen.scene, scene, "{word}");
            assert_eq!(read.deep.scene, scene, "{word}");
        }
        let kept = read("base = \"neo\"\n", "dusk").expect("a theme");
        assert_eq!(kept.sixteen.scene, neo().scene);

        let said = refused("\nscene = \"aquarium\"\n");
        assert_eq!(said.line(), Some(2));
        assert!(
            said.message().contains("`aquarium` is not a scene"),
            "{said}"
        );
        assert!(said.message().contains("`sprawl`"), "{said}");

        let gone = refused("\n\nscene = \"earthrise\"\n");
        assert_eq!(gone.line(), Some(3));
        assert!(
            gone.message()
                .contains("`earthrise` was removed from Niobe with the `hal` theme"),
            "{gone}"
        );
    }

    #[test]
    fn a_base_naming_the_removed_theme_is_refused_at_its_line_saying_it_was_removed() {
        let said = refused("name = \"dusk\"\nbase = \"hal\"\n");
        assert_eq!(said.line(), Some(2));
        assert!(
            said.message()
                .starts_with("base: the `hal` theme was removed from Niobe; expected `cyber`"),
            "{said}"
        );
        let other = refused("base = \"matrix\"\n");
        assert!(
            other.message().contains("`matrix` is not a built-in theme"),
            "{other}"
        );
    }

    #[test]
    fn a_scene_table_is_a_flipbook_of_its_frames() {
        let read = read(
            "[scene]\nframes = [\"\"\"\n(o_o)\n\"\"\", \"\"\"\n(-_-)\n\"\"\"]\ninterval_ms = 800\n\
             color = \"title\"\n",
            "dusk",
        )
        .expect("a flipbook");

        let Scene::Flipbook(book) = read.sixteen.scene else {
            panic!("a flipbook, not {:?}", read.sixteen.scene);
        };
        assert_eq!(book.interval(), std::time::Duration::from_millis(800));
        assert_eq!(
            read.deep.scene, read.sixteen.scene,
            "one scene at both depths"
        );
    }

    #[test]
    fn a_flipbook_past_its_bounds_or_misspelled_is_refused_at_its_line() {
        let past = refused("[scene]\ninterval_ms = 10\nframes = [\"x\"]\n");
        assert_eq!(
            past.line(),
            Some(3),
            "said at the frames, where the book is made"
        );
        assert!(past.message().contains("interval"), "{past}");

        let escape = refused("[scene]\nframes = [\"a\\u001b[2Jb\"]\n");
        assert_eq!(escape.line(), Some(2));
        assert!(
            escape.message().contains("is not drawn in a cell"),
            "{escape}"
        );

        let missing = refused("[scene]\ninterval_ms = 100\n");
        assert!(missing.message().contains("needs `frames`"), "{missing}");

        let colour = refused("[scene]\nframes = [\"x\"]\ncolor = \"#ff0000\"\n");
        assert_eq!(colour.line(), Some(3));
        assert!(
            colour.message().contains("not a colour of the theme"),
            "{colour}"
        );

        let key = refused("[scene]\nframes = [\"x\"]\nspeed = 2\n");
        assert!(key.message().contains("scene.speed: unknown key"), "{key}");

        let frame = refused("[scene]\nframes = [\"x\", 3]\n");
        assert!(
            frame.message().contains("every frame is a string"),
            "{frame}"
        );
    }

    #[test]
    fn a_file_that_is_not_toml_is_refused_at_the_line_it_stops_reading() {
        let said = refused("name = \"dusk\"\n[colors\n");

        assert_eq!(said.line(), Some(2));
    }

    #[test]
    fn a_theme_with_no_name_and_no_file_name_is_refused() {
        let said = read("", "").expect_err("nothing to call it");

        assert_eq!(said.line(), None);
        assert!(said.message().contains("has no name"), "{said}");
        assert_eq!(said.at("/t/.toml"), format!("/t/.toml: {}", said.message()));
    }

    #[test]
    fn a_name_is_one_line_of_text() {
        let said = refused("name = \"two\\nlines\"\n");

        assert!(said.message().contains("one line of text"), "{said}");
    }

    /// A mark that reorders the text after it or draws nothing would make a
    /// name read as another — a built-in's among them — wherever it is drawn
    /// or printed; a name in any script, its combining marks with it, reads
    /// as written.
    #[test]
    fn a_name_holding_a_direction_mark_or_a_mark_that_draws_nothing_is_refused() {
        for mark in [
            '\u{202e}', '\u{200e}', '\u{200f}', '\u{2066}', '\u{61c}', '\u{200b}', '\u{feff}',
            '\u{ad}', '\u{2028}', '\u{2029}',
        ] {
            let said = refused(&format!("name = \"cy{mark}ber\"\n"));
            assert!(said.message().contains("name"), "{mark:?}: {said}");
            assert!(
                read("", &format!("du{mark}sk")).is_err(),
                "a file named with {mark:?} names no theme"
            );
        }
        for name in ["ночь", "cafe\u{301}", "夜 mode"] {
            assert!(
                read(&format!("name = \"{name}\"\n"), "").is_ok(),
                "{name:?} reads as written"
            );
        }
    }

    #[test]
    fn reading_one_file_twice_gives_one_theme() {
        let text = "base = \"neo\"\n[colors]\nhot = \"#ff8800\"\n";

        assert_eq!(read(text, "dusk"), read(text, "dusk"));
    }

    #[test]
    fn a_bundled_theme_has_to_set_everything_itself() {
        let cyber_text = BUNDLED[0];
        assert!(read_bundled(cyber_text).is_ok());

        let no_scene = cyber_text.replacen("scene = \"skyline\"\n", "", 1);
        assert!(read_bundled(&no_scene).is_err_and(|said| said.message().contains("scene")));

        let no_hot = cyber_text.replacen("hot = \"light-green\"\n", "", 1);
        let said = read_bundled(&no_hot).expect_err("hot left out of the sixteen");
        assert_eq!(said.message(), "sixteen.hot is not set");

        let based = format!("base = \"neo\"\n{cyber_text}");
        let said = read_bundled(&based).expect_err("a bundled theme stands alone");
        assert!(said.message().contains("written whole"), "{said}");
    }

    #[test]
    fn a_built_in_themes_file_is_found_by_its_name_or_a_former_one() {
        assert_eq!(bundled("cyber"), Some(BUNDLED[0]));
        assert_eq!(bundled("NEO"), Some(BUNDLED[2]));
        assert_eq!(bundled("modern"), bundled("stellar"));
        assert_eq!(bundled("midnight"), None);
    }

    #[test]
    fn a_users_file_left_bare_is_cyber_under_its_own_name() {
        let read = read("", "dusk").expect("an empty file is a theme");

        assert_eq!(read.sixteen, cyber().named("dusk"));
        assert_eq!(read.deep, cyber().deep().named("dusk"));
    }
}
