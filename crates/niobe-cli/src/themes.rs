// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The themes the user wrote, in `themes/*.toml` beside their config, and
//! `niobe themes`, which lists every theme, prints one's file to start from
//! and checks a file before the shell is opened on it.
//!
//! A file is read here, bounded and only where it is a regular file, and
//! handed to the TUI's [`theme::file`] as text, which owns what a theme file
//! means: the shell's own themes are files of the same kind, bundled into
//! the binary. What was wrong with a file is kept, and the shell does not
//! open while a file is refused.
//!
//! A theme file is the user's own, not something a repository carries: only
//! the user's config directory is looked in, so a clone cannot change how the
//! shell is drawn.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use niobe_tui::Theme;
use niobe_tui::theme::{self, Palettes, Scene};

/// What was read from the user's theme directory.
struct Read {
    /// The directory looked in, where there is one to name.
    directory: Option<PathBuf>,
    /// Each theme taken, by its name, and the file it was read from.
    files: Vec<(&'static str, PathBuf)>,
    /// What was wrong with each file that was not taken.
    problems: Vec<String>,
}

static READ: OnceLock<Read> = OnceLock::new();

/// Reads the user's themes and makes them offered. Done before the arguments
/// are read, so that `--theme` can name one. What was wrong with a file is
/// kept for [`problem`] to say where a session is about to open.
pub fn register(directory: Option<PathBuf>) {
    let (themes, files, problems) = match &directory {
        Some(directory) => read(directory),
        None => (Vec::new(), Vec::new(), Vec::new()),
    };
    let _ = theme::register_user(themes);
    let _ = READ.set(Read {
        directory,
        files,
        problems,
    });
}

/// The first thing wrong with a theme file, where something is.
pub fn problem() -> Option<&'static str> {
    READ.get()
        .and_then(|read| read.problems.first())
        .map(String::as_str)
}

/// Every theme in `directory`, in name order, each with the file it came
/// from, and what was wrong with the files that are not themes.
fn read(directory: &Path) -> (Vec<Palettes>, Vec<(&'static str, PathBuf)>, Vec<String>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return (Vec::new(), Vec::new(), Vec::new());
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
        .collect();
    paths.sort();
    let mut themes: Vec<Palettes> = Vec::new();
    let mut files = Vec::new();
    let mut problems = Vec::new();
    for path in paths {
        match theme_at(&path) {
            Ok(user) => {
                let name = user.sixteen.name;
                if themes
                    .iter()
                    .any(|had| had.sixteen.name.eq_ignore_ascii_case(name))
                {
                    problems.push(format!(
                        "{}: another theme file is already called `{name}`",
                        path.display()
                    ));
                } else {
                    themes.push(user);
                    files.push((name, path));
                }
            }
            Err(problem) => problems.push(problem),
        }
    }
    (themes, files, problems)
}

/// The theme in the file at `path`, or what is wrong with it, said with the
/// file's path and the line.
fn theme_at(path: &Path) -> Result<Palettes, String> {
    let shown = path.display().to_string();
    let text = niobe_config::read::text(path).map_err(|error| format!("{shown}: {error}"))?;
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    theme::file::read(&text, &stem).map_err(|refusal| refusal.at(&shown))
}

/// The lines `niobe themes` prints: every theme the shell offers, where the
/// user's own are kept, and every file that was refused.
pub fn listing() -> Vec<String> {
    let read = READ.get();
    let mut lines = vec!["Built in:".to_owned()];
    for (at, theme) in theme::builtins().iter().enumerate() {
        let default = if at == 0 { "  (the default)" } else { "" };
        lines.push(format!(
            "  {:<12}{}{default}",
            theme.name.to_lowercase(),
            scene_word(theme.scene)
        ));
    }
    let directory = read
        .and_then(|read| read.directory.as_ref())
        .map(|directory| directory.display().to_string());
    lines.push(String::new());
    lines.push(match &directory {
        Some(directory) => format!("Yours, in {directory}:"),
        None => "Yours: no config directory (HOME and XDG_CONFIG_HOME are unset)".to_owned(),
    });
    let files = read.map_or(&[][..], |read| read.files.as_slice());
    for (name, path) in files {
        let scene = Theme::by_name(name).map_or("", |theme| scene_word(theme.scene));
        lines.push(format!("  {name:<12}{scene:<12}{}", path.display()));
    }
    if files.is_empty() {
        let into = directory.unwrap_or_else(|| "~/.config/niobe/themes".to_owned());
        lines.push(format!(
            "  none yet; start from a built-in one with `niobe themes show cyber > {into}/mine.toml`"
        ));
    }
    let problems = read.map_or(&[][..], |read| read.problems.as_slice());
    if !problems.is_empty() {
        lines.push(String::new());
        lines.push("Refused, and the shell does not open until they are fixed:".to_owned());
        lines.extend(problems.iter().map(|problem| format!("  {problem}")));
    }
    lines
}

/// How a scene is named in the listing.
fn scene_word(scene: Scene) -> &'static str {
    scene.word().unwrap_or("frames")
}

/// The whole file of the theme called `name`: a built-in one as it is
/// bundled, a user's as it is on disk now.
pub fn shown(name: &str) -> Result<String, String> {
    if let Some(text) = theme::file::bundled(name) {
        return Ok(text.to_owned());
    }
    let files = READ.get().map_or(&[][..], |read| read.files.as_slice());
    match files
        .iter()
        .find(|(called, _)| called.eq_ignore_ascii_case(name))
    {
        Some((_, path)) => {
            niobe_config::read::text(path).map_err(|error| format!("{}: {error}", path.display()))
        }
        None => Err(format!(
            "`{name}` is not a theme; expected {}",
            theme::listed()
        )),
    }
}

/// What `niobe themes check` says of the file at `path`: the theme it holds,
/// or why it would be refused, at its line.
pub fn check(path: &Path) -> Result<String, String> {
    let palettes = theme_at(path)?;
    let name = palettes.sixteen.name;
    let taken = READ
        .get()
        .map_or(&[][..], |read| read.files.as_slice())
        .iter()
        .any(|(called, other)| called.eq_ignore_ascii_case(name) && !same_file(other, path));
    if taken {
        return Err(format!(
            "{}: another theme file is already called `{name}`",
            path.display()
        ));
    }
    Ok(format!(
        "{}: the theme `{name}`, scene {}, reads at both depths",
        path.display(),
        scene_word(palettes.sixteen.scene)
    ))
}

/// Whether `a` and `b` name one file, however each is spelled.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn themed(text: &str) -> Result<Palettes, String> {
        theme::file::read(text, "midnight")
            .map_err(|refusal| refusal.at("/u/niobe/themes/midnight.toml"))
    }

    #[test]
    fn a_theme_is_its_base_with_the_colours_it_sets_laid_over_it() {
        let user = themed(
            "base = \"cyber\"\n[colors]\nhot = \"#ff8800\"\nfg = \"light-cyan\"\n\
             [borders]\nborder = \"rounded\"\n",
        )
        .expect("a valid theme");

        let cyber = theme::cyber();
        assert_eq!(user.sixteen.name, "midnight", "named by its file");
        // A name spells the same colour at either depth.
        assert_eq!(
            user.sixteen.fg,
            niobe_tui::theme::parse_colour("light-cyan")
                .expect("a name")
                .0
        );
        assert_eq!(user.deep.fg, user.sixteen.fg);
        // A hex colour is the 24-bit table's alone: the sixteen keep the base's.
        assert_eq!(user.sixteen.hot, cyber.hot);
        assert_eq!(
            user.deep.hot,
            theme::parse_colour("#ff8800").expect("hex").0
        );
        // What the file left out is the base's.
        assert_eq!(user.sixteen.dim, cyber.dim);
        assert_eq!(user.deep.dim, cyber.deep().dim);
        assert_eq!(
            user.sixteen.border,
            theme::parse_border("rounded").expect("a line")
        );
        assert_eq!(user.sixteen.scene, cyber.scene, "the base's scene");
    }

    /// `classic`'s 24-bit table is CGA's values, some of whose pairings are
    /// under the bar a design is held to, as CGA drew them; a theme laid over
    /// it is measured on what the file changed, and loads where that reads.
    #[test]
    fn a_theme_over_classic_loads_in_cgas_values_and_is_measured_on_its_own_colours() {
        let user = themed("base = \"classic\"\n[colors]\ntitle = \"#ffff55\"\n")
            .expect("CGA's own pairings are not held against a theme over classic");
        assert_eq!(user.deep.pane_bg, ratatui::style::Color::Rgb(0, 0, 0xaa));
        assert_eq!(user.sixteen.pane_bg, ratatui::style::Color::Blue);

        let said = themed("base = \"classic\"\n[colors]\nhot = \"#b0b0b0\"\n")
            .expect_err("a grey a shade off the dialog's is a hint nobody can read");
        assert!(said.contains("a hint in a dialog"), "{said}");
    }

    #[test]
    fn a_colour_that_is_not_one_is_reported_at_its_key_and_its_line() {
        let said = themed("[colors]\nfg = \"white\"\nhot = \"orange\"\n")
            .expect_err("orange is not one of the sixteen");

        assert!(
            said.starts_with("/u/niobe/themes/midnight.toml:3: colors.hot: "),
            "{said}"
        );
        assert!(said.contains("#rrggbb"), "{said}");
    }

    #[test]
    fn a_key_that_is_not_a_colour_or_a_theme_key_is_reported_at_its_line() {
        let colour = themed("[colors]\nforeground = \"white\"\n").expect_err("no such colour");
        assert!(
            colour.contains(":2: colors.foreground: unknown colour"),
            "{colour}"
        );

        let key = themed("\nbasse = \"cyber\"\n").expect_err("no such key");
        assert!(key.contains(":2: basse: unknown key"), "{key}");

        let base = themed("base = \"matrix\"\n").expect_err("no such base");
        assert!(
            base.contains(":1: base: `matrix` is not a built-in theme"),
            "{base}"
        );
    }

    #[test]
    fn a_theme_that_draws_something_on_top_of_its_own_colour_is_refused() {
        let said = themed("[colors]\nfg = \"black\"\npane_bg = \"black\"\n")
            .expect_err("body text on its own colour");

        assert!(said.contains("body text"), "{said}");
        assert!(said.contains("on top of its own colour"), "{said}");
    }

    #[test]
    fn a_dialog_whose_secondary_text_is_its_own_face_is_refused() {
        let said = themed("[colors]\ndialog_bg = \"green\"\ndialog_dim = \"green\"\n")
            .expect_err("a dialog's notes on its own colour");

        assert!(said.contains("secondary text in a dialog"), "{said}");
    }

    #[test]
    fn a_24_bit_palette_that_cannot_be_read_is_refused_with_its_ratio() {
        let said = themed("[colors]\nfg = \"#202020\"\npane_bg = \"#222222\"\n")
            .expect_err("near-black on near-black");

        assert!(said.contains("to 1 against its background"), "{said}");
    }

    /// A dialog draws the accent's hints and the warning colour's failures
    /// on its own face, as text, so a light dialog under the base's bright
    /// accent cannot be read however legible its body text is.
    #[test]
    fn a_dialog_face_the_accent_cannot_be_read_on_is_refused() {
        let said = themed(
            "[colors]\ndialog_bg = \"#e6e6e6\"\ndialog_fg = \"#000000\"\n\
             dialog_dim = \"#444444\"\n",
        )
        .expect_err("the cyber green on light grey");

        assert!(said.contains("in a dialog"), "{said}");
        assert!(said.contains("to 1 against its background"), "{said}");
    }

    /// The menu row names the errors in the removed line's colour, and a
    /// diff numbers its lines in the secondary colour: text either way.
    #[test]
    fn text_the_menu_row_and_a_diff_draw_is_measured_against_their_backgrounds() {
        let menu = themed("[colors]\nmenu_bg = \"#5a5a5a\"\n")
            .expect_err("the error count on its own hue");
        assert!(said_of(&menu, "an error count in the menu row"), "{menu}");

        let diff =
            themed("[colors]\ndiff_bg = \"#5a5a5a\"\n").expect_err("line numbers on their own hue");
        assert!(said_of(&diff, "a diff's line numbers"), "{diff}");
    }

    fn said_of(said: &str, what: &str) -> bool {
        said.contains(what) && said.contains("to 1 against its background")
    }

    #[test]
    fn a_theme_may_not_take_a_built_in_ones_name() {
        let said = themed("name = \"Neo\"\n").expect_err("neo is built in");

        assert!(said.contains("built-in theme"), "{said}");
    }

    #[test]
    fn a_directory_of_files_is_read_in_name_order_and_a_bad_one_is_reported_not_skipped() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        std::fs::write(dir.path().join("b.toml"), "[colors]\nhot = \"red\"\n").expect("written");
        std::fs::write(dir.path().join("a.toml"), "[colors]\nhot = \"green\"\n").expect("written");
        std::fs::write(dir.path().join("c.toml"), "[colors]\nhot = \"nope\"\n").expect("written");
        std::fs::write(dir.path().join("notes.txt"), "not a theme").expect("written");

        let (themes, files, problems) = read(dir.path());

        let names: Vec<&str> = themes.iter().map(|t| t.sixteen.name).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].1, dir.path().join("a.toml"));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("c.toml:2: colors.hot"), "{problems:?}");
    }

    #[test]
    fn a_directory_that_is_not_there_has_no_themes_and_no_problem() {
        let (themes, files, problems) = read(Path::new("/nonexistent/niobe/themes"));

        assert!(themes.is_empty());
        assert!(files.is_empty());
        assert!(problems.is_empty());
    }

    /// A theme cloned from a built-in one with `niobe themes show` and only
    /// its name changed is that theme under another name, at both depths.
    #[test]
    fn a_built_in_theme_shown_and_renamed_reads_as_that_theme() {
        for builtin in theme::builtins() {
            let text = shown(&builtin.name.to_lowercase()).expect("a built-in theme is shown");
            let renamed = text.replacen(
                &format!("name = \"{}\"", builtin.name),
                "name = \"mine\"",
                1,
            );
            assert_ne!(
                renamed, text,
                "{}: the name line is there to change",
                builtin.name
            );

            let read = theme::file::read(&renamed, "ignored").expect("a shown theme reads");

            assert_eq!(read.sixteen, builtin.named("mine"), "{}", builtin.name);
            assert_eq!(read.deep, builtin.deep().named("mine"), "{}", builtin.name);
        }
    }

    #[test]
    fn a_name_no_theme_answers_to_is_refused_with_the_names_there_are() {
        let said = shown("matrix").expect_err("no such theme");

        assert!(said.contains("`matrix` is not a theme"), "{said}");
        assert!(said.contains("`cyber`"), "{said}");
    }

    #[test]
    fn a_file_checked_is_named_with_its_theme_or_refused_at_its_line() {
        let dir = tempfile::tempdir().expect("a temporary directory can be created");
        let good = dir.path().join("dusk.toml");
        std::fs::write(&good, "base = \"neo\"\nscene = \"none\"\n").expect("written");
        let bad = dir.path().join("bad.toml");
        std::fs::write(&bad, "[sixteen]\nhot = \"#ffffff\"\n").expect("written");

        let said = check(&good).expect("a good file");
        assert!(said.contains("the theme `dusk`, scene none"), "{said}");

        let refused = check(&bad).expect_err("a 24-bit colour in the sixteen table");
        assert!(refused.contains("bad.toml:2: sixteen.hot"), "{refused}");
    }
}
