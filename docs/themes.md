<!--
SPDX-License-Identifier: Apache-2.0
Copyright (c) Viacheslav Shynkarenko
-->

# Themes

Every theme Niobe draws in is a TOML file. The five it ships with — `cyber`, `classic`, `neo`,
`stellar` and `nexus` — are written in the same format as the ones you write. They are
bundled into the binary, and you can print any of them to start from. This page describes the
format completely, so that you, or an agent you ask, can write a theme without reading Niobe's
source.

## In short

```sh
niobe themes                                   # every theme, and where yours are kept
niobe themes show nexus > ~/.config/niobe/themes/dusk.toml
$EDITOR ~/.config/niobe/themes/dusk.toml       # change `name`, then whatever you like
niobe themes check ~/.config/niobe/themes/dusk.toml
niobe --theme dusk                             # or pick it from View › Theme…
```

`niobe themes check` exits 0 and names the theme when the file can be used. Otherwise it exits
1 and says what is wrong, at `file:line`. Run it after every edit.

## Where themes live

Your themes are the `*.toml` files in `~/.config/niobe/themes/`, or in
`$XDG_CONFIG_HOME/niobe/themes/` when `XDG_CONFIG_HOME` is set. Each file is one theme. Every
theme there is offered by `--theme <name>`, by `theme = "<name>"` in the config and by
View › Theme…, after the built-in ones. The theme you pick is remembered, as a built-in one is.

Only your own config directory is read. A repository cannot add a theme or change how the shell
is drawn.

If any file there is refused, the shell does not open, and it says which file is wrong and why.
`niobe themes` lists the refused files too. A file that cannot be read is never skipped in
silence: a theme you wrote and did not get would look as if the file had not been loaded.

## The two tables

A terminal draws colour in one of two ways, so a theme has two tables:

- **`[sixteen]`** holds the sixteen ANSI colour names. Every terminal can draw these, and each
  draws them in its own scheme, so the same theme looks a little different from one terminal to
  the next. This table is what you get over SSH, in `screen` or `tmux`, with `NO_COLOR` set, and
  on any terminal that does not say it draws 24-bit colour.
- **`[colors]`** holds 24-bit `#rrggbb` values, drawn exactly as written. You get this table only
  where the `COLORTERM` environment variable says `truecolor` or `24bit`, and `NO_COLOR` is not
  set.

How a value is applied depends on how it is spelled and where:

| Written in   | Spelled as   | Sets                                     |
| ------------ | ------------ | ---------------------------------------- |
| `[colors]`   | `#rrggbb`    | the 24-bit table only                    |
| `[colors]`   | a name       | both tables                              |
| `[sixteen]`  | a name       | the sixteen-colour table only            |
| `[sixteen]`  | `#rrggbb`    | refused: a terminal of sixteen cannot draw it |

`[sixteen]` is applied after `[colors]`, wherever each is written in the file.

The sixteen names are `black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `white`,
`gray` (or `grey`), `dark-gray` (or `dark-grey`), `light-red`, `light-green`, `light-yellow`,
`light-blue`, `light-magenta` and `light-cyan`. `white` is the brightest; `gray` is the colour most
schemes use for ordinary text.

A theme designed in 24-bit colour still needs a sensible `[sixteen]` table: pick, for each role,
the name that keeps the design's intent. Design notes in the built-in files explain how each one
was reduced.

## The file

```toml
name = "dusk"      # what the menu calls the theme; the file's name where left out
base = "nexus"     # a built-in theme everything left out is taken from; cyber where left out
scene = "sprawl"   # what an empty session pane shows; the base's where left out

[borders]
border = "plain"

[colors]
hot = "#ffb000"

[sixteen]
hot = "yellow"
```

Every key is optional. An empty file is `cyber` under the file's name. A file printed by
`niobe themes show` sets everything, so its `base` does not matter.

- **`name`** — any one line of text, but not the name of a built-in theme, and not the name of
  another of your files. The menu bar shows it as written, so it holds no direction mark
  (U+200E, U+200F, U+061C, U+202A–U+202E, U+2066–U+2069) and no mark that draws nothing, such
  as a zero-width space: either would let it read as another name. Names are matched without
  regard to case.
- **`base`** — one of `cyber`, `classic`, `neo`, `stellar` or `nexus`. Only built-in themes
  can be a base. `hal`, a built-in theme Niobe no longer ships, is refused at its line, saying
  so.
- **`scene`** — see [The scene](#the-scene).
- **`[borders]`** — the lines panes are drawn in: `plain`, `rounded`, `double` or `thick`.
  - `border`: every pane except the one with the keyboard.
  - `border_focus`: the pane with the keyboard. Keep it different from `border`, because on a
    terminal without colour it is the only sign of which pane has focus.
  - `menu_border`: an open menu.
- **`[colors]`** and **`[sixteen]`** — the colour keys below.

An unknown key, a value of the wrong kind or a colour that is not one is refused at its line.

## The colour keys

Every key may appear in either table.

### Panes

| Key           | What it colours |
| ------------- | --------------- |
| `pane_bg`     | Behind every pane. |
| `frame`       | Pane borders. |
| `frame_focus` | The border of the pane with the keyboard. |
| `title`       | Pane titles. The focused pane's title is drawn inverted on its border. |
| `fg`          | Body text: the agent's replies, the brightest text in the transcript. |
| `dim`         | Labels and anything secondary: what a tool call did, what a command printed, a sub-agent's words. |
| `hot`         | The accent: hot keys, the selected item, hints. |
| `warn`        | Something running low, such as a plan's usage window past half gone. |

### Menus and the F-key bar

| Key              | What it colours |
| ---------------- | --------------- |
| `menu_bg`        | The menu bar, and behind an open menu. |
| `menu_fg`        | Text on the menu bar. |
| `menu_hot`       | The hot letter of a menu and of an open menu's items. The project's name in the menu row is drawn as a block of this colour with `menu_bg` text. |
| `pulldown_fg`    | An open menu's items. |
| `pulldown_frame` | An open menu's frame. |
| `pulldown_dim`   | An open menu's item that can do nothing now. |
| `menu_cursor_bg` | Behind the open menu's item under the cursor. |
| `menu_cursor_fg` | That item's text. |
| `keybar_bg`      | Behind the F-key bar. |
| `keybar_fg`      | An F-key's number, and the `Esc` in front of them. |
| `fkey_bg`        | An F-key's label. |
| `fkey_fg`        | Text on an F-key's label. |

### Diffs

| Key       | What it colours |
| --------- | --------------- |
| `add`     | Added lines. |
| `del`     | Removed lines, and errors. |
| `diff_bg` | Behind a diff, so it reads as a file's lines rather than prose. |
| `add_bg`  | Behind an added line. |
| `del_bg`  | Behind a removed line. |

A terminal cell has no transparency, so a "wash" behind a changed line is written as the single
colour it comes to. The built-in 24-bit tables use `add` or `del` mixed at 14% over `diff_bg`. In
the sixteen-colour table, `add_bg` and `del_bg` are best left equal to `diff_bg`: no name is a
faint green or red, and the line's own colour and its `+`/`-` sign already mark it.

### Voices

| Key       | What it colours |
| --------- | --------------- |
| `user`    | The operator's own messages. |
| `user_bg` | The bubble behind them. The built-in 24-bit tables mix `user` at 16% over `pane_bg`, or use a colour of their own. |
| `suggestion` | The prompt the backend guesses the operator sends next, shown in the empty composer. Keep it apart from `dim`, which the key hints beside it are drawn in; most built-in themes use a quieter shade of `user`. |
| `agent`   | The assistant's messages. |
| `tool`    | A tool call's glyph and name. Keep it apart from `fg`, so a call does not read as a reply. |
| `dir`     | A directory in the Editor's tree. |
| `code`    | Code in a reply: a code span, a code block, and whatever in a highlighted block has no colour of its own. |
| `command` | A `/` command or skill named in a prompt. |

### Dialogs

| Key            | What it colours |
| -------------- | --------------- |
| `dialog_bg`    | A dialog's face. |
| `dialog_fg`    | Text in a dialog. |
| `dialog_dim`   | What is secondary in a dialog. |
| `dialog_frame` | A dialog's border, and the words on its bottom edge. |
| `dialog_title` | The title on a dialog's top edge. |
| `cursor_bg`    | The dialog row under the cursor. |
| `cursor_fg`    | That row's text. |
| `shadow`       | Behind what a dialog's shadow falls on. |
| `shadow_fg`    | Text under a dialog's shadow, so it recedes but can still be read. The built-in 24-bit tables use `fg` at 40% over `shadow`. |

### Code

Highlighted code, in a reply's code block and in a diff:

| Key                | What it colours |
| ------------------ | --------------- |
| `syntax_keyword`   | `fn`, `if`, `return`, and a markup tag's name. |
| `syntax_type`      | A type's name. |
| `syntax_function`  | A function's name, where it is declared or called. |
| `syntax_property`  | A key a value is written under, and a variable a sigil marks. |
| `syntax_string`    | A string. |
| `syntax_number`    | A number. |
| `syntax_constant`  | `true`, `None`, `self`. |
| `syntax_comment`   | A comment. Avoid `dark-gray` in `[sixteen]`: some schemes, Solarized among them, draw it as their background. |
| `syntax_attribute` | A decorator, an attribute, a preprocessor directive. |

### Scrollbars

| Key            | What it colours |
| -------------- | --------------- |
| `scroll_track` | `border` runs the scrollbar along the pane's own border line. A colour draws a shaded band of that colour with an arrow at either end, as `classic` does. |
| `scroll_thumb` | The thumb, which shows where the view is. |

## What is refused

A theme has to be readable, so a file is refused when:

- either table draws something in the same colour as the thing it is drawn on. For example,
  `fg` equal to `pane_bg`, `dialog_dim` equal to `dialog_bg`, `menu_hot` equal to `menu_bg`, or
  `fkey_bg` equal to `keybar_bg` when the F-key numbers share the label's text colour;
- the 24-bit table draws text at less than **3 to 1** contrast against its background (WCAG's bar
  for large text). The pairs measured include body, secondary and title text, the accent and the
  warning colour on `pane_bg`; every voice and `suggestion` on `pane_bg`; `user` and `command` on `user_bg`; diff
  text on `diff_bg`, `add_bg` and `del_bg`; the menu bar, F-key bar and open menu text on their
  backgrounds, along with `del` and `menu_bg` on the menu row; `dialog_fg`, `dialog_dim`, `warn`
  and `hot` on `dialog_bg`; `cursor_fg` on `cursor_bg`; and every `syntax_*` colour on `pane_bg`,
  `diff_bg`, `add_bg` and `del_bg`.

The refusal names the pair and its ratio: `the 24-bit table draws a hint in a dialog at 1.9 to 1
against its background`. Change one of the two colours and check again.

The sixteen-colour table is not measured for contrast, because the terminal's scheme decides what
its names look like. A pair of two of CGA's own values in the 24-bit table is not measured either:
`classic` draws the sixteen names as the CGA adapter did, and CGA's blue and grey are close
enough that no single colour reads well on both.

## The scene

The scene is what the session pane shows before anything has happened in it. `scene` takes one of:

- **one of the built-in animations**, drawn in your theme's colours: `rain` (glyphs falling, as
  in `neo`), `skyline` (a night city at street level, `cyber`), `rubik` (a cube that solves itself,
  `classic`), `blackhole` (a black hole and its disk, `stellar`) or `sprawl` (a city from high
  above, `nexus`). Any theme can use any of them. `earthrise`, the scene of the `hal` theme Niobe
  no longer ships, is refused at its line, saying so;
- **`none`**: the pane's own colour, under the greeting;
- **a table of frames**, a flipbook of text you draw yourself.

```toml
[scene]
interval_ms = 600     # how long each frame is shown; 500 where left out
color = "title"       # the theme colour it is drawn in; hot where left out
frames = [
'''
   .--.
  ( o_o)
  /|  |\
''',
'''
   .--.
  ( -_-)
  /|  |\
''',
]
```

Each frame is a picture whose rows are its lines. The frames are shown in turn, each for
`interval_ms`, and then the flipbook starts over. A single frame is a still picture. The picture
is centred in the pane, placed by the largest frame so nothing jumps between frames, and cut
evenly on both sides when the pane is smaller than it. `color` is any key from the colour tables,
such as `hot`, `fg`, `dim`, `title` or `agent`, so the picture follows the theme at either depth.

Write frames as `'''` literal strings, as above. In a `"""` string, a backslash at the end of a
line joins it to the next line, which would eat the `\` in `/|  |\`. In either kind, a line break
straight after the opening quotes is not part of the frame, and the line break that ends the last
row does not add a row.

The flipbook is data and nothing else. Niobe never runs anything a theme file holds, so a theme
cannot animate by computing its frames. To keep it safe to draw, a flipbook is limited to:

| Limit                          | Bound              |
| ------------------------------ | ------------------ |
| frames                         | 1 to 64            |
| rows in a frame                | up to 100          |
| width of a row                 | up to 300 cells    |
| all frames together            | up to 64 KiB       |
| `interval_ms`                  | 50 to 60,000       |

Every character must take one or two cells of its own. A tab, a control character or an escape
sequence is refused at its line, and so is anything that draws nothing yet changes how the text
around it reads: a zero-width character, a joiner, a combining mark, a direction mark or a
filler. Box drawing, block elements (`█▓▒░▀▄`), Braille patterns (`⠿`) and characters two
cells wide are all fine. An emoji that needs a joiner or a variation selector is refused, because
terminals disagree on how wide it is.

## Asking an agent for a theme

Point the agent at this file. A request that works well:

> Make me a Niobe theme called `harbour`: deep navy panes, sea-glass green for the accent, warm
> sand for my own messages, and a lighthouse flipbook as the scene. Start from
> `niobe themes show stellar`, write it to `~/.config/niobe/themes/harbour.toml`, keep the
> `[sixteen]` table sensible for a sixteen-colour terminal, and run
> `niobe themes check` on it until it passes. Read docs/themes.md in Niobe's repository for the
> format.

What the agent should do:

1. Start from the built-in theme closest in mood, printed with `niobe themes show <name>`. Its
   comments explain why each colour was chosen.
2. Change `name` first. A file named like a built-in theme is refused.
3. Change the 24-bit `[colors]` table, then choose the nearest names for `[sixteen]`.
4. Recompute the washes (`add_bg`, `del_bg`, `user_bg`, `shadow_fg`) when their parent colours
   change. The percentages are given above.
5. Run `niobe themes check <file>` and fix each refusal it names, until it passes.
6. Look at the theme with `niobe --theme <name>`, in a terminal that sets `COLORTERM=truecolor`
   and in one that does not.
