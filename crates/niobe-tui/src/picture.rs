// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A picture drawn in the screen's own cells: a thumbnail of an image the
//! agent read or the operator attached, in the transcript, or an image open in
//! the Editor, so that it scrolls, wraps, redraws and
//! is cut by the pane as text is, and a frame that changed nothing sends
//! nothing.
//!
//! What the cells hold depends on the terminal ([`Drawing`]). On any that
//! draws 24-bit colour, inside tmux too, a cell is two pixels in `▀`, the
//! upper its foreground and the lower its background: eight hundred pixels to
//! the largest picture in the transcript, which shows its colours and none of its detail. On one
//! that knows the kitty graphics protocol's placeholders a cell is
//! [`PLACEHOLDER`], a character of text whose marks say which row and column
//! of which picture it stands for, and the terminal draws that part of the
//! picture's own pixels there. The picture is sent to it once, beside the
//! frames, by what [`Loaded::owed`] says of each frame drawn.
//!
//! Where the theme is drawn in the sixteen names there is no colour to draw a
//! picture in, and none is drawn.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::ops::Range;

use niobe_core::thumbnail::{Large, Pixels, Sharp, Thumbnail};
use ratatui::buffer::{Buffer, Cell};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::theme::Theme;

/// The most columns a picture in the transcript is drawn across.
pub const MOST_COLUMNS: usize = 40;

/// The most rows a picture in the transcript is drawn down, each two of its pixels tall.
pub const MOST_ROWS: usize = 10;

/// The most a picture smaller than that is enlarged, so an icon is not
/// drawn as a wall of blocks.
const MOST_ENLARGED: usize = 4;

/// The pixels of its own a picture drawn in them has for each cell across, and
/// for each half of one down, before it is drawn over fewer cells: a cell is
/// some 18 device pixels across on a display of two to a point, where every
/// program draws a picture two of them to its pixel. Over more cells the
/// terminal would stretch it into a blur.
const PIXELS_A_CELL: usize = 9;

/// The upper half of a cell, coloured by its foreground.
pub(crate) const UPPER_HALF: &str = "▀";

/// The character a terminal that draws pixels fills with a part of a picture:
/// which picture its foreground says, at which size its underline colour, and
/// which part the [`MARKS`] after it.
const PLACEHOLDER: char = '\u{10eeee}';

/// The most columns or rows of placeholders a picture is drawn over: what
/// [`niobe_core::thumbnail::Large`] fills at [`PIXELS_A_CELL`] across.
const MOST_MARKED: usize = 160;

/// The combining marks that number a [`PLACEHOLDER`]'s row and column, and
/// the top byte of the picture's id, from 0: the first of the protocol's
/// table, as many as the most columns a picture has.
const MARKS: [char; MOST_MARKED] = [
    '\u{0305}', '\u{030d}', '\u{030e}', '\u{0310}', '\u{0312}', '\u{033d}', '\u{033e}', '\u{033f}',
    '\u{0346}', '\u{034a}', '\u{034b}', '\u{034c}', '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}',
    '\u{035b}', '\u{0363}', '\u{0364}', '\u{0365}', '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}',
    '\u{036a}', '\u{036b}', '\u{036c}', '\u{036d}', '\u{036e}', '\u{036f}', '\u{0483}', '\u{0484}',
    '\u{0485}', '\u{0486}', '\u{0487}', '\u{0592}', '\u{0593}', '\u{0594}', '\u{0595}', '\u{0597}',
    '\u{0598}', '\u{0599}', '\u{059c}', '\u{059d}', '\u{059e}', '\u{059f}', '\u{05a0}', '\u{05a1}',
    '\u{05a8}', '\u{05a9}', '\u{05ab}', '\u{05ac}', '\u{05af}', '\u{05c4}', '\u{0610}', '\u{0611}',
    '\u{0612}', '\u{0613}', '\u{0614}', '\u{0615}', '\u{0616}', '\u{0617}', '\u{0657}', '\u{0658}',
    '\u{0659}', '\u{065a}', '\u{065b}', '\u{065d}', '\u{065e}', '\u{06d6}', '\u{06d7}', '\u{06d8}',
    '\u{06d9}', '\u{06da}', '\u{06db}', '\u{06dc}', '\u{06df}', '\u{06e0}', '\u{06e1}', '\u{06e2}',
    '\u{06e4}', '\u{06e7}', '\u{06e8}', '\u{06eb}', '\u{06ec}', '\u{0730}', '\u{0732}', '\u{0733}',
    '\u{0735}', '\u{0736}', '\u{073a}', '\u{073d}', '\u{073f}', '\u{0740}', '\u{0741}', '\u{0743}',
    '\u{0745}', '\u{0747}', '\u{0749}', '\u{074a}', '\u{07eb}', '\u{07ec}', '\u{07ed}', '\u{07ee}',
    '\u{07ef}', '\u{07f0}', '\u{07f1}', '\u{07f3}', '\u{0816}', '\u{0817}', '\u{0818}', '\u{0819}',
    '\u{081b}', '\u{081c}', '\u{081d}', '\u{081e}', '\u{081f}', '\u{0820}', '\u{0821}', '\u{0822}',
    '\u{0823}', '\u{0825}', '\u{0826}', '\u{0827}', '\u{0829}', '\u{082a}', '\u{082b}', '\u{082c}',
    '\u{082d}', '\u{0951}', '\u{0953}', '\u{0954}', '\u{0f82}', '\u{0f83}', '\u{0f86}', '\u{0f87}',
    '\u{135d}', '\u{135e}', '\u{135f}', '\u{17dd}', '\u{193a}', '\u{1a17}', '\u{1a75}', '\u{1a76}',
    '\u{1a77}', '\u{1a78}', '\u{1a79}', '\u{1a7a}', '\u{1a7b}', '\u{1a7c}', '\u{1b6b}', '\u{1b6d}',
    '\u{1b6e}', '\u{1b6f}', '\u{1b70}', '\u{1b71}', '\u{1b72}', '\u{1b73}', '\u{1cd0}', '\u{1cd1}',
];

/// The most pictures out of sight a terminal is left holding: enough to
/// scroll back over without sending them again, and at a megabyte or so each
/// once decoded, few enough that no terminal throws one out by itself, which
/// it would not say.
const MOST_HELD: usize = 32;

/// The most bytes of sharp pictures a session holds while it runs, which no
/// record of it does: some four hundred screenshots, past which the one that
/// came longest ago is drawn from its thumbnail again.
const MOST_KEPT: usize = 64 * 1024 * 1024;

/// The most base64 one command to the terminal carries, by the protocol.
const CHUNK: usize = 4096;

/// How the terminal the shell runs on draws a picture.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Drawing {
    /// Two coloured halves to a cell, which every terminal draws.
    #[default]
    Halves,
    /// The picture's own pixels, in cells of [`PLACEHOLDER`]s: only a
    /// terminal known to fill them, since any other draws the character.
    Pixels,
}

/// What a picture is drawn from: its pixels for coloured halves, and the
/// sharp one for a terminal that draws an image's own.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Source<'a> {
    pixels: &'a Pixels,
    sharp: Option<&'a Sharp>,
}

impl<'a> From<&'a Thumbnail> for Source<'a> {
    fn from(picture: &'a Thumbnail) -> Self {
        Self {
            pixels: picture.pixels(),
            sharp: picture.sharp(),
        }
    }
}

impl<'a> From<&'a Large> for Source<'a> {
    fn from(picture: &'a Large) -> Self {
        Self {
            pixels: picture.pixels(),
            sharp: picture.sharp(),
        }
    }
}

/// The rows `picture` is drawn as in `room` columns: as large as fits
/// [`MOST_COLUMNS`] and [`MOST_ROWS`], its shape kept, a transparent pixel
/// showing the pane under it. In its own pixels where `drawing` says so and
/// it has more than the halves hold, over no more cells than those fill.
/// None where the theme draws no 24-bit
/// colour or there is no room.
pub fn lines(
    picture: &Thumbnail,
    room: usize,
    drawing: Drawing,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let most = (room.min(MOST_COLUMNS), MOST_ROWS);
    lines_within(picture.into(), most, drawing, theme)
}

/// What a picture is laid over in `theme`: the pane's own colour, or black
/// where the pane is the terminal's and the rest is drawn in 24-bit colour.
/// `None` where the theme is drawn in the sixteen names, and draws none.
pub(crate) fn ground(theme: &Theme) -> Option<(u8, u8, u8)> {
    rgb_of(theme.pane_bg).or(match theme.fg {
        Color::Rgb(..) => Some((0, 0, 0)),
        _ => None,
    })
}

/// Whether a picture is drawn at all in `theme`.
pub(crate) fn draws(theme: &Theme) -> bool {
    ground(theme).is_some()
}

/// The rows [`lines`] draws `picture` as, in no more than `room` columns and
/// `rows` rows.
pub(crate) fn lines_within(
    Source { pixels, sharp }: Source<'_>,
    (room, rows): (usize, usize),
    drawing: Drawing,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let Some(under) = ground(theme) else {
        return Vec::new();
    };
    let down = rows * 2;
    if let (Drawing::Pixels, Some(sharp)) = (drawing, sharp) {
        let sides = (usize::from(sharp.width()), usize::from(sharp.height()));
        let most = (
            room.min(sides.0.div_ceil(PIXELS_A_CELL)).min(MOST_MARKED),
            down.min(sides.1.div_ceil(PIXELS_A_CELL))
                .min(MOST_MARKED * 2),
        );
        return match fitted(sides, most) {
            Some((columns, down)) => placeholders(id_of(sharp), columns, down.div_ceil(2)),
            None => Vec::new(),
        };
    }
    let (width, height) = (usize::from(pixels.width()), usize::from(pixels.height()));
    let most = (
        room.min(width * MOST_ENLARGED),
        down.min(height * MOST_ENLARGED),
    );
    let Some((columns, pixels_down)) = fitted((width, height), most) else {
        return Vec::new();
    };
    let colour = |x: usize, y: usize| -> Color {
        if y >= pixels_down {
            let (r, g, b) = under;
            return Color::Rgb(r, g, b);
        }
        let [r, g, b, a] =
            pixels.average(covered(x, width, columns), covered(y, height, pixels_down));
        let (r, g, b) = over((r, g, b), a, under);
        Color::Rgb(r, g, b)
    };
    (0..pixels_down.div_ceil(2))
        .map(|row| {
            Line::from(
                (0..columns)
                    .map(|x| {
                        Span::styled(
                            UPPER_HALF,
                            Style::new()
                                .fg(colour(x, row * 2))
                                .bg(colour(x, row * 2 + 1)),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

/// The pixels, of `held`, that the one at `at` of the `drawn` in their place
/// stands for: those it covers, and the one it falls in where the picture is
/// enlarged.
fn covered(at: usize, held: usize, drawn: usize) -> Range<usize> {
    let from = at * held / drawn;
    from..((at + 1) * held / drawn).max(from + 1)
}

/// The rows of placeholders that stand for the picture `id` over `columns`
/// and `rows`, no more than [`MOST_MARKED`] of either.
fn placeholders(id: u32, columns: usize, rows: usize) -> Vec<Line<'static>> {
    let [top, r, g, b] = id.to_be_bytes();
    let size = |cells: usize| u8::try_from(cells).unwrap_or(u8::MAX);
    let style = Style::new()
        .fg(Color::Rgb(r, g, b))
        .underline_color(Color::Rgb(0, size(columns), size(rows)));
    let top = MARKS.get(usize::from(top)).copied();
    MARKS
        .iter()
        .take(rows)
        .map(|row| {
            let cells: String = MARKS
                .iter()
                .take(columns)
                .flat_map(|column| [Some(PLACEHOLDER), Some(*row), Some(*column), top])
                .flatten()
                .collect();
            Line::from(Span::styled(cells, style))
        })
        .collect()
}

/// The number the terminal knows a picture by: its mark, the top byte brought
/// within what [`MARKS`] can say, and never nothing, which the protocol reads
/// as no number at all.
fn id_of(sharp: &Sharp) -> u32 {
    let [top, r, g, b] = sharp.mark().to_be_bytes();
    let most = u8::try_from(MARKS.len()).unwrap_or(u8::MAX);
    u32::from_be_bytes([top % most, r, g, b]).max(1)
}

/// Whether `cell` stands for a part of a picture, whose foreground says which
/// picture rather than what colour it is drawn in.
pub(crate) fn is_placeholder(cell: &Cell) -> bool {
    cell.symbol().starts_with(PLACEHOLDER)
}

/// Whether `text` opens with cells of a picture, drawn either way.
pub(crate) fn opens_row(text: &str) -> bool {
    text.starts_with(UPPER_HALF) || text.starts_with(PLACEHOLDER)
}

/// The sharp pictures a session holds, each by its mark and its bytes, the
/// one that came longest ago first. One the transcript no longer holds, as
/// after a clear, is still counted, and is the first to be let go of.
#[derive(Debug, Default)]
pub(crate) struct Kept {
    held: std::collections::VecDeque<(u32, usize)>,
    bytes: usize,
}

impl Kept {
    /// Counts the sharp pictures among `pictures`, which just came, and says
    /// the marks of those to let go of for the rest to be no more than
    /// [`MOST_KEPT`]: none of them kept where `drawing` draws no pixels.
    #[must_use]
    pub(crate) fn keep(&mut self, pictures: &[Thumbnail], drawing: Drawing) -> BTreeSet<u32> {
        let most = match drawing {
            Drawing::Halves => 0,
            Drawing::Pixels => MOST_KEPT,
        };
        self.keep_at_most(pictures, most)
    }

    fn keep_at_most(&mut self, pictures: &[Thumbnail], most: usize) -> BTreeSet<u32> {
        for sharp in pictures.iter().filter_map(Thumbnail::sharp) {
            self.held.push_back((sharp.mark(), sharp.png().len()));
            self.bytes = self.bytes.saturating_add(sharp.png().len());
        }
        let mut gone = BTreeSet::new();
        while self.bytes > most
            && let Some(&(mark, _)) = self.held.front()
        {
            // Every copy of it, since a copy is told from it by nothing.
            self.held.retain(|(held, bytes)| {
                let stays = *held != mark;
                if !stays {
                    self.bytes = self.bytes.saturating_sub(*bytes);
                }
                stays
            });
            gone.insert(mark);
        }
        gone
    }
}

/// Lets go of the sharp picture of each of `pictures` whose mark is in `gone`.
pub(crate) fn let_go_of<'a>(
    pictures: impl Iterator<Item = &'a mut Thumbnail>,
    gone: &BTreeSet<u32>,
) {
    for picture in pictures {
        if picture
            .sharp()
            .is_some_and(|sharp| gone.contains(&sharp.mark()))
        {
            picture.drop_sharp();
        }
    }
}

/// A picture a frame drew placeholders for, at one size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Named {
    id: u32,
    columns: u8,
    rows: u8,
}

impl Named {
    /// What `cell` stands for a part of, where it is one of a picture
    /// [`lines`] drew: a placeholder in someone's words has no size.
    fn by(cell: &Cell) -> Option<Self> {
        let top = cell.symbol().strip_prefix(PLACEHOLDER)?.chars().nth(2)?;
        let top = MARKS.iter().position(|mark| *mark == top)?;
        let (Color::Rgb(r, g, b), Color::Rgb(0, columns, rows)) = (cell.fg, cell.underline_color)
        else {
            return None;
        };
        Some(Self {
            id: u32::from_be_bytes([u8::try_from(top).ok()?, r, g, b]),
            columns,
            rows,
        })
    }

    /// The number the terminal knows the picture at this size by, which is
    /// what the underline colour spells.
    fn placement(self) -> u32 {
        u32::from_be_bytes([0, 0, self.columns, self.rows])
    }
}

/// Every picture the frame in `buffer` drew placeholders for.
pub(crate) fn named_in(buffer: &Buffer) -> BTreeSet<Named> {
    buffer.content.iter().filter_map(Named::by).collect()
}

/// The pictures the terminal was sent and still holds, the one drawn longest
/// ago first.
#[derive(Debug, Default)]
pub(crate) struct Loaded {
    held: Vec<Held>,
}

/// A picture the terminal holds, and the sizes it was told to draw it at.
#[derive(Debug)]
struct Held {
    id: u32,
    sizes: BTreeSet<Named>,
}

impl Loaded {
    /// What to send the terminal for it to fill the placeholders `named` by
    /// the frame it was just drawn: the pictures it does not hold, found by
    /// `find`, the sizes it was not told, and which to let go of, now that
    /// more than [`MOST_HELD`] of them are out of sight. Empty where it holds
    /// them all, as after most frames.
    pub(crate) fn owed<'a>(
        &mut self,
        named: &BTreeSet<Named>,
        find: impl Fn(u32) -> Option<&'a Sharp>,
    ) -> String {
        let mut owed = String::new();
        for &drawn in named {
            let mut held = match self.held.iter().position(|held| held.id == drawn.id) {
                Some(at) => self.held.remove(at),
                None => {
                    let Some(sharp) = find(drawn.id) else {
                        continue;
                    };
                    send(&mut owed, drawn.id, sharp);
                    Held {
                        id: drawn.id,
                        sizes: BTreeSet::new(),
                    }
                }
            };
            if held.sizes.insert(drawn) {
                let Named { id, columns, rows } = drawn;
                let placement = drawn.placement();
                let _ = write!(
                    owed,
                    "\x1b_Ga=p,U=1,q=2,i={id},p={placement},c={columns},r={rows}\x1b\\"
                );
            }
            self.held.push(held);
        }
        // Those just drawn were moved to the end, so none of them is let go.
        let drawn: BTreeSet<u32> = named.iter().map(|named| named.id).collect();
        let over = self
            .held
            .len()
            .saturating_sub(drawn.len().saturating_add(MOST_HELD));
        for held in self.held.drain(..over) {
            let_go(&mut owed, held.id);
        }
        owed
    }

    /// What has the terminal let go of every picture it holds, after which it
    /// is sent each again as it is drawn: before it is handed back, where
    /// nothing would ever draw them again, and once it is taken again from
    /// whatever may have cleared some of them meanwhile.
    pub(crate) fn taken_back(&mut self) -> String {
        let mut back = String::new();
        for held in self.held.drain(..) {
            let_go(&mut back, held.id);
        }
        back
    }
}

/// Sends the terminal the picture `sharp` to know by `id`, in as many
/// commands as its base64 takes, asking for no answer (`q=2`): one would be
/// read as keys typed.
fn send(owed: &mut String, id: u32, sharp: &Sharp) {
    let encoded = niobe_core::base64::encode(sharp.png());
    let mut rest = encoded.as_str();
    let mut keys = format!("a=t,f=100,q=2,i={id},");
    while !rest.is_empty() {
        // Base64 is ASCII, so any length of it is whole characters.
        let (chunk, after) = rest.split_at(rest.len().min(CHUNK));
        let more = u8::from(!after.is_empty());
        let _ = write!(owed, "\x1b_G{keys}m={more};{chunk}\x1b\\");
        keys = "q=2,".to_owned();
        rest = after;
    }
}

/// Has the terminal delete the picture it knows by `id`, its pixels included.
fn let_go(owed: &mut String, id: u32) {
    let _ = write!(owed, "\x1b_Ga=d,d=I,q=2,i={id}\x1b\\");
}

/// The one of `pictures` the terminal knows by `id`.
pub(crate) fn find<'a>(
    mut pictures: impl Iterator<Item = &'a Sharp>,
    id: u32,
) -> Option<&'a Sharp> {
    pictures.find(|sharp| id_of(sharp) == id)
}

/// Whether `line` is a row of a picture [`lines`] drew, behind whatever
/// blank lead set it in place: drawing, which a copy of the transcript
/// leaves out as it leaves out a bubble's edges.
pub fn is_row(line: &Line<'_>) -> bool {
    let mut cells = line
        .spans
        .iter()
        .skip_while(|span| span.content.trim().is_empty())
        .peekable();
    cells.peek().is_some()
        && cells.all(|span| match span.content.starts_with(PLACEHOLDER) {
            true => span.style.underline_color.is_some(),
            false => span.content == UPPER_HALF && span.style.bg.is_some(),
        })
}

/// The columns a picture of `width` × `height` pixels is drawn across and
/// the halves of rows it is drawn down, at most as many as `most_across` and
/// `most_down` say, its shape kept;
/// `None` where there is no room.
fn fitted(
    (width, height): (usize, usize),
    (most_across, most_down): (usize, usize),
) -> Option<(usize, usize)> {
    if most_across == 0 || most_down == 0 || width == 0 || height == 0 {
        return None;
    }
    // Whichever side meets its limit first sets the scale.
    let (across, down) = if most_across * height <= most_down * width {
        (most_across, most_across * height / width)
    } else {
        (most_down * width / height, most_down)
    };
    Some((across.max(1), down.max(1)))
}

/// `colour` at `opacity` over `under`.
pub(crate) fn over(colour: (u8, u8, u8), opacity: u8, under: (u8, u8, u8)) -> (u8, u8, u8) {
    let mix = |top: u8, bottom: u8| {
        let (top, bottom, a) = (u32::from(top), u32::from(bottom), u32::from(opacity));
        u8::try_from((top * a + bottom * (255 - a) + 127) / 255).unwrap_or(u8::MAX)
    };
    (
        mix(colour.0, under.0),
        mix(colour.1, under.1),
        mix(colour.2, under.2),
    )
}

/// The red, green and blue of a colour given as such; `None` for one of the
/// sixteen names.
pub(crate) fn rgb_of(colour: Color) -> Option<(u8, u8, u8)> {
    match colour {
        Color::Rgb(r, g, b) => Some((r, g, b)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Depth;

    fn thumbnail(record: &str) -> Thumbnail {
        serde_json::from_str(record).expect("a thumbnail's record reads")
    }

    fn deep() -> Theme {
        Theme::default().at(Depth::TrueColour)
    }

    /// Two pixels side by side, red and blue, one pixel tall.
    const PAIR: &str = r#"{"width":2,"height":1,"rgba":"ff0000ff0000ffff"}"#;

    #[test]
    fn a_picture_is_two_pixels_to_a_cell_its_upper_pixel_the_foreground() {
        let column: Thumbnail = thumbnail(r#"{"width":1,"height":2,"rgba":"ff0000ff0000ffff"}"#);

        let lines = lines(&column, 80, Drawing::Halves, &deep());

        // Enlarged four times: four columns, eight pixels, four rows.
        assert_eq!(lines.len(), 4);
        let cells = &lines[0].spans;
        assert_eq!(cells.len(), 4);
        assert!(cells.iter().all(|cell| cell.content == UPPER_HALF));
        assert_eq!(cells[0].style.fg, Some(Color::Rgb(255, 0, 0)));
        assert_eq!(cells[0].style.bg, Some(Color::Rgb(255, 0, 0)));
        let last = &lines[3].spans[0];
        assert_eq!(last.style.fg, Some(Color::Rgb(0, 0, 255)));
        assert_eq!(last.style.bg, Some(Color::Rgb(0, 0, 255)));
    }

    #[test]
    fn a_picture_keeps_its_shape_inside_the_room_it_is_given() {
        assert_eq!(fitted((48, 24), (40, 96)), Some((40, 20)));
        assert_eq!(fitted((48, 24), (20, 96)), Some((20, 10)));
        assert_eq!(fitted((24, 48), (40, 20)), Some((10, 20)));
        assert_eq!(fitted((8, 6), (32, 20)), Some((26, 20)));
        assert_eq!(fitted((2, 1), (8, 4)), Some((8, 4)));
        assert_eq!(fitted((48, 1), (3, 4)), Some((3, 1)));
        assert_eq!(fitted((8, 6), (0, 24)), None);
    }

    #[test]
    fn a_transparent_pixel_shows_the_pane_under_it() {
        let theme = deep();
        let Color::Rgb(r, g, b) = theme.pane_bg else {
            panic!(
                "a theme drawn in 24-bit colour has a 24-bit pane: {:?}",
                theme.pane_bg
            );
        };
        let clear = thumbnail(r#"{"width":1,"height":2,"rgba":"ff00000000ff0080"}"#);

        let lines = lines(&clear, 80, Drawing::Halves, &theme);

        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Rgb(r, g, b)));
        let (hr, hg, hb) = over((0, 255, 0), 0x80, (r, g, b));
        assert_eq!(lines[3].spans[0].style.bg, Some(Color::Rgb(hr, hg, hb)));
        assert_ne!(
            (hr, hg, hb),
            (0, 255, 0),
            "half opaque is not the colour alone"
        );
    }

    #[test]
    fn a_theme_in_the_sixteen_names_draws_no_picture() {
        for drawing in [Drawing::Halves, Drawing::Pixels] {
            for picture in [thumbnail(PAIR), sharp(0)] {
                let drawn = lines(&picture, 80, drawing, &Theme::default().at(Depth::Sixteen));
                assert!(drawn.is_empty(), "{drawing:?}");
            }
        }
    }

    /// Ten pixels across and three down, in ten columns: three pixels
    /// down is a row and a half, and the half left over is the pane.
    #[test]
    fn a_picture_with_an_odd_number_of_pixels_down_ends_on_the_pane() {
        let theme = deep();
        let white = thumbnail(&format!(
            r#"{{"width":10,"height":3,"rgba":"{}"}}"#,
            "ffffffff".repeat(30)
        ));

        let lines = lines(&white, 10, Drawing::Halves, &theme);

        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].spans.len(), 10);
        assert_eq!(lines[1].spans[0].style.fg, Some(Color::Rgb(255, 255, 255)));
        assert_eq!(lines[1].spans[0].style.bg, Some(theme.pane_bg));
    }

    #[test]
    fn a_picture_row_is_told_from_words_that_hold_the_same_glyph() {
        let picture: Thumbnail =
            serde_json::from_str(r#"{"width":1,"height":1,"rgba":"c81e1eff"}"#)
                .expect("a 1x1 record reads back");
        let drawn = lines(
            &picture,
            40,
            Drawing::Halves,
            &crate::theme::cyber().at(crate::theme::Depth::TrueColour),
        );
        let mut led = vec![Span::raw("   ")];
        led.extend(drawn[0].spans.clone());

        assert!(is_row(&drawn[0]));
        assert!(is_row(&Line::from(led)));
        assert!(!is_row(&Line::from("▀▀▀ a rule someone typed")));
        assert!(!is_row(&Line::from("▀")), "a glyph with no colour under it");
        assert!(!is_row(&Line::from("   ")));
        assert!(!is_row(&Line::from("")));
    }

    /// A picture of 360 × 180 pixels, each `shade` in its blue, which is as
    /// small as one drawn as large as any is: made as a bridge makes one, from
    /// a PNG.
    fn sharp(shade: u8) -> Thumbnail {
        sharp_of(360, 180, shade)
    }

    fn sharp_of(width: u32, height: u32, shade: u8) -> Thumbnail {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("sides above zero");
        writer
            .write_image_data(&[200, 30, shade].repeat((width * height) as usize))
            .expect("as many pixels as the sides say");
        writer.finish().expect("an image written whole");
        Thumbnail::of(&bytes).expect("a PNG decodes")
    }

    /// The frame `picture` is drawn on, in its own pixels, `room` wide.
    fn frame(pictures: &[&Thumbnail], room: usize) -> Buffer {
        use ratatui::widgets::Widget;
        let rows: Vec<Line<'static>> = pictures
            .iter()
            .flat_map(|picture| lines(picture, room, Drawing::Pixels, &deep()))
            .collect();
        let height = u16::try_from(rows.len()).expect("a few rows");
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 60, height));
        ratatui::widgets::Paragraph::new(rows).render(buffer.area, &mut buffer);
        buffer
    }

    fn owed(sent: &mut Loaded, frame: &Buffer, pictures: &[&Thumbnail]) -> String {
        sent.owed(&named_in(frame), |id| {
            find(pictures.iter().filter_map(|picture| picture.sharp()), id)
        })
    }

    #[test]
    fn a_sharp_picture_is_drawn_as_one_placeholder_to_a_cell_naming_its_row_and_column() {
        let picture = sharp(0);
        let id = id_of(picture.sharp().expect("larger than a thumbnail"));
        let [top, r, g, b] = id.to_be_bytes();

        let drawn = frame(&[&picture], 80);

        assert_eq!(drawn.area.height, 10);
        for (x, y) in [(0, 0), (39, 0), (0, 9), (17, 4)] {
            let cell = &drawn[(x, y)];
            let said: Vec<char> = cell.symbol().chars().collect();
            let expected = [
                PLACEHOLDER,
                MARKS[usize::from(y)],
                MARKS[usize::from(x)],
                MARKS[usize::from(top)],
            ];
            assert_eq!(said, expected, "{x},{y}");
            assert_eq!(cell.fg, Color::Rgb(r, g, b));
            assert_eq!(cell.underline_color, Color::Rgb(0, 40, 10));
        }
        assert_eq!(drawn[(40, 0)].symbol(), " ", "a cell each, and no wider");
    }

    /// A cell is 18 device pixels across on a display of two to a point: a
    /// picture stretched over more of them than it has pixels for is a blur,
    /// however sharp it was sent.
    #[test]
    fn a_small_picture_takes_the_cells_its_own_pixels_fill_and_no_more() {
        for ((width, height), (columns, rows)) in [
            ((90, 90), (10, 5)),
            ((180, 90), (20, 5)),
            ((100, 60), (11, 4)),
            ((720, 45), (40, 1)),
            ((360, 180), (40, 10)),
        ] {
            let drawn = lines(&sharp_of(width, height, 0), 80, Drawing::Pixels, &deep());

            assert_eq!(drawn.len(), rows, "{width}×{height}");
            assert_eq!(drawn[0].width(), columns, "{width}×{height}");
        }
    }

    /// The marks are the protocol's own table, whose order is the numbers:
    /// spot-checked against its published entries.
    #[test]
    fn the_marks_number_rows_and_columns_as_the_protocol_does() {
        assert_eq!(MARKS[0], '\u{305}');
        assert_eq!(MARKS[1], '\u{30d}');
        assert_eq!(MARKS[2], '\u{30e}');
        assert_eq!(MARKS[39], '\u{0597}');
        assert_eq!(MARKS[40], '\u{0598}');
        assert_eq!(MARKS[159], '\u{1cd1}');
        assert!(MARKS.is_sorted());
    }

    /// A mark that took a cell of its own, or parted from its placeholder,
    /// would move every column after it.
    #[test]
    fn a_placeholder_takes_one_cell_whichever_row_and_column_it_names() {
        for line in placeholders(1, MOST_MARKED, MOST_MARKED) {
            let drawn: Vec<usize> = line
                .styled_graphemes(Style::new())
                .map(|cell| crate::text::width(cell.symbol))
                .collect();
            assert_eq!(drawn, [1; MOST_MARKED]);
        }
    }

    #[test]
    fn a_picture_shrunk_is_the_average_of_what_each_cell_covers() {
        let striped = thumbnail(&format!(
            r#"{{"width":4,"height":2,"rgba":"{}"}}"#,
            "ff0000ff0000ffff".repeat(4)
        ));

        let drawn = lines(&striped, 2, Drawing::Halves, &deep());

        assert_eq!(drawn[0].spans[0].style.fg, Some(Color::Rgb(127, 0, 127)));
        assert_eq!(drawn[0].spans[1].style.fg, Some(Color::Rgb(127, 0, 127)));
    }

    #[test]
    fn a_picture_with_no_sharp_one_is_drawn_in_halves_wherever_it_is() {
        let drawn = lines(&thumbnail(PAIR), 80, Drawing::Pixels, &deep());

        assert_eq!(drawn, lines(&thumbnail(PAIR), 80, Drawing::Halves, &deep()));
        assert_eq!(drawn[0].spans[0].content, UPPER_HALF);
    }

    #[test]
    fn a_picture_is_sent_once_and_each_size_it_is_drawn_at_once() {
        let picture = sharp(0);
        let id = id_of(picture.sharp().expect("larger than a thumbnail"));
        let mut sent = Loaded::default();

        let first = owed(&mut sent, &frame(&[&picture], 80), &[&picture]);
        let again = owed(&mut sent, &frame(&[&picture], 80), &[&picture]);
        let narrower = owed(&mut sent, &frame(&[&picture], 20), &[&picture]);

        assert!(
            first.starts_with(&format!("\x1b_Ga=t,f=100,q=2,i={id},m=0;")),
            "{first:?}"
        );
        assert!(
            first.ends_with(&format!("\x1b_Ga=p,U=1,q=2,i={id},p=10250,c=40,r=10\x1b\\")),
            "40 × 256 + 10: {first:?}"
        );
        assert_eq!(again, "");
        assert_eq!(
            narrower,
            format!("\x1b_Ga=p,U=1,q=2,i={id},p=5125,c=20,r=5\x1b\\"),
            "20 × 256 + 5"
        );
    }

    /// The commands' payloads put together are the picture, none longer than
    /// the protocol takes and each but the last saying another follows.
    #[test]
    fn a_picture_longer_than_one_command_is_sent_in_several_that_add_up_to_it() {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 100, 100);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("sides above zero");
        // A linear congruence's bytes, which compress to about their size.
        let noise: Vec<u8> = std::iter::successors(Some(1u32), |n| {
            Some(n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223))
        })
        .map(|n| (n >> 24) as u8)
        .take(30_000)
        .collect();
        writer.write_image_data(&noise).expect("30,000 samples");
        writer.finish().expect("an image written whole");
        let picture = Thumbnail::of(&bytes).expect("a PNG decodes");
        let png = picture.sharp().expect("larger than a thumbnail").png();

        let mut sent = String::new();
        send(&mut sent, 7, picture.sharp().expect("the same"));

        let commands: Vec<(&str, &str)> = sent
            .split_terminator("\x1b\\")
            .map(|command| {
                command
                    .strip_prefix("\x1b_G")
                    .and_then(|command| command.split_once(';'))
                    .expect("keys, then a payload")
            })
            .collect();
        assert!(commands.len() > 5, "{}", commands.len());
        let (last, before) = commands.split_last().expect("more than five");
        assert!(before.iter().all(|(keys, _)| keys.ends_with("m=1")));
        assert!(last.0.ends_with("m=0"));
        assert!(commands.iter().all(|(_, payload)| payload.len() <= CHUNK));
        let whole: String = commands.iter().map(|(_, payload)| *payload).collect();
        assert_eq!(
            niobe_core::base64::decode(&whole, usize::MAX).as_deref(),
            Some(png)
        );
    }

    #[test]
    fn a_terminal_is_left_holding_few_pictures_out_of_sight_and_every_one_in_it() {
        let pictures: Vec<Thumbnail> = (0..40).map(sharp).collect();
        let all: Vec<&Thumbnail> = pictures.iter().collect();
        let id = |at: usize| id_of(pictures[at].sharp().expect("larger than a thumbnail"));
        let mut sent = Loaded::default();

        // One after another, each out of sight once the next is drawn.
        let mut let_go = Vec::new();
        for picture in &all {
            let said = owed(&mut sent, &frame(&[picture], 80), &all);
            let_go.extend(
                (0..40).filter(|at| said.contains(&format!("a=d,d=I,q=2,i={}\x1b", id(*at)))),
            );
        }

        // Forty drawn: the last in sight, thirty-two behind it, seven gone.
        assert_eq!(let_go, [0, 1, 2, 3, 4, 5, 6]);
        let back = owed(&mut sent, &frame(&[all[0]], 80), &all);
        assert!(back.contains(&format!("a=t,f=100,q=2,i={}", id(0))));
        // All of them in one frame, and none of them is let go.
        let crowded = owed(&mut sent, &frame(&all, 80), &all);
        assert!(!crowded.contains("a=d"), "{}", crowded.len());
    }

    #[test]
    fn a_terminal_handed_back_lets_go_of_what_it_holds_and_is_sent_it_again() {
        let picture = sharp(0);
        let id = id_of(picture.sharp().expect("larger than a thumbnail"));
        let drawn = frame(&[&picture], 80);
        let mut sent = Loaded::default();
        let first = owed(&mut sent, &drawn, &[&picture]);

        assert_eq!(sent.taken_back(), format!("\x1b_Ga=d,d=I,q=2,i={id}\x1b\\"));
        assert_eq!(sent.taken_back(), "");
        assert_eq!(owed(&mut sent, &drawn, &[&picture]), first);
    }

    /// The marks let go of as each of `pictures` comes, where the session
    /// holds as many bytes as `most` of the largest.
    fn gone(pictures: &[Thumbnail], most: usize) -> Vec<Vec<u32>> {
        let sizes = pictures
            .iter()
            .map(|picture| picture.sharp().expect("a sharp picture").png().len());
        let bytes = sizes.max().expect("some pictures");
        let mut kept = Kept::default();
        pictures
            .iter()
            .map(|picture| {
                let one = std::slice::from_ref(picture);
                kept.keep_at_most(one, bytes * most).into_iter().collect()
            })
            .collect()
    }

    #[test]
    fn the_sharp_picture_that_came_longest_ago_is_let_go_of_past_what_a_session_holds() {
        // One colour each, so within a few bytes of one size.
        let pictures: Vec<Thumbnail> = (0..4).map(sharp).collect();
        let mark = |at: usize| pictures[at].sharp().expect("a sharp picture").mark();

        assert_eq!(
            gone(&pictures, 2),
            [vec![], vec![], vec![mark(0)], vec![mark(1)]]
        );
        // Read again, it is held twice, and both go together.
        let again = [&pictures[..2], &pictures[..1]].concat();
        assert_eq!(gone(&again, 2), [vec![], vec![], vec![mark(0)]]);
    }

    #[test]
    fn a_shell_that_draws_no_pixels_holds_no_sharp_picture() {
        let mut pictures = [sharp(0)];
        let mark = pictures[0].sharp().expect("a sharp picture").mark();
        let mut kept = Kept::default();

        let gone = kept.keep(&pictures, Drawing::Halves);

        assert_eq!(gone, BTreeSet::from([mark]));
        let_go_of(pictures.iter_mut(), &gone);
        assert_eq!(pictures[0].sharp(), None);
        assert!(kept.keep(&[sharp(1)], Drawing::Pixels).is_empty());
    }

    /// A placeholder typed or printed by someone is in the colour its words
    /// are, and names no picture of the shell's.
    #[test]
    fn a_placeholder_in_someones_words_asks_for_nothing() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 4, 1));
        let typed: String = [PLACEHOLDER, MARKS[0], MARKS[0], MARKS[0]].iter().collect();
        buffer.set_string(0, 0, typed, Style::new().fg(Color::Rgb(1, 2, 3)));

        assert!(is_placeholder(&buffer[(0, 0)]));
        assert!(named_in(&buffer).is_empty());
    }

    #[test]
    fn a_row_of_placeholders_is_told_as_a_pictures() {
        let drawn = lines(&sharp(0), 80, Drawing::Pixels, &deep());
        let mut led = vec![Span::raw("   ")];
        led.extend(drawn[0].spans.clone());

        assert!(is_row(&drawn[0]));
        assert!(is_row(&Line::from(led)));
        assert!(!is_row(&Line::from(PLACEHOLDER.to_string())));
    }
}
