// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A picture drawn in the transcript's own cells: a thumbnail of an image the
//! agent read or the operator attached, two pixels to a cell in `▀`, the upper
//! pixel its foreground and the lower its background.
//!
//! Drawn in cells rather than through a terminal's image protocol, so it
//! scrolls, wraps, redraws and is cut by the pane as text is, on any terminal
//! that draws 24-bit colour, inside tmux too, and a frame that changed nothing
//! sends nothing. Where the theme is drawn in the sixteen names there is no
//! colour to draw a picture in, and none is drawn.

use niobe_core::thumbnail::Thumbnail;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::theme::Theme;

/// The most columns a picture is drawn across.
pub const MOST_COLUMNS: usize = 40;

/// The most rows a picture is drawn down, each two of its pixels tall.
pub const MOST_ROWS: usize = 10;

/// The most a picture smaller than that is enlarged, so an icon is not
/// drawn as a wall of blocks.
const MOST_ENLARGED: usize = 4;

/// The upper half of a cell, coloured by its foreground.
const UPPER_HALF: &str = "▀";

/// The rows `picture` is drawn as in `room` columns: as large as fits
/// [`MOST_COLUMNS`] and [`MOST_ROWS`], its shape kept, a transparent pixel
/// showing the pane under it. None where the theme draws no 24-bit colour or
/// there is no room.
pub fn lines(picture: &Thumbnail, room: usize, theme: &Theme) -> Vec<Line<'static>> {
    let Some(under) = rgb_of(theme.pane_bg).or(match theme.fg {
        Color::Rgb(..) => Some((0, 0, 0)),
        _ => None,
    }) else {
        return Vec::new();
    };
    let (width, height) = (usize::from(picture.width()), usize::from(picture.height()));
    let Some((columns, pixels_down)) = fitted(width, height, room.min(MOST_COLUMNS)) else {
        return Vec::new();
    };
    let colour = |x: usize, y: usize| -> Color {
        if y >= pixels_down {
            let (r, g, b) = under;
            return Color::Rgb(r, g, b);
        }
        let source_x = u16::try_from(x * width / columns).unwrap_or(u16::MAX);
        let source_y = u16::try_from(y * height / pixels_down).unwrap_or(u16::MAX);
        let [r, g, b, a] = picture.pixel(source_x, source_y);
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
        && cells.all(|span| span.content == UPPER_HALF && span.style.bg.is_some())
}

/// The columns a picture of `width` × `height` pixels is drawn across and
/// the pixels it is drawn down, at most `room` columns and [`MOST_ROWS`]
/// rows, its shape kept and enlarged at most [`MOST_ENLARGED`] times; `None`
/// where there is no room.
fn fitted(width: usize, height: usize, room: usize) -> Option<(usize, usize)> {
    if room == 0 || width == 0 || height == 0 {
        return None;
    }
    let most_across = room.min(width * MOST_ENLARGED);
    let most_down = (MOST_ROWS * 2).min(height * MOST_ENLARGED);
    // Whichever side meets its limit first sets the scale.
    let (across, down) = if most_across * height <= most_down * width {
        (most_across, most_across * height / width)
    } else {
        (most_down * width / height, most_down)
    };
    Some((across.max(1), down.max(1)))
}

/// `colour` at `opacity` over `under`.
fn over(colour: (u8, u8, u8), opacity: u8, under: (u8, u8, u8)) -> (u8, u8, u8) {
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

fn rgb_of(colour: Color) -> Option<(u8, u8, u8)> {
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

        let lines = lines(&column, 80, &deep());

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
        assert_eq!(fitted(48, 24, 80), Some((40, 20)));
        assert_eq!(fitted(48, 24, 20), Some((20, 10)));
        assert_eq!(fitted(24, 48, 80), Some((10, 20)));
        assert_eq!(fitted(8, 6, 80), Some((26, 20)));
        assert_eq!(fitted(2, 1, 80), Some((8, 4)));
        assert_eq!(fitted(48, 1, 3), Some((3, 1)));
        assert_eq!(fitted(8, 6, 0), None);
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

        let lines = lines(&clear, 80, &theme);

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
        assert!(lines(&thumbnail(PAIR), 80, &Theme::default().at(Depth::Sixteen)).is_empty());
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

        let lines = lines(&white, 10, &theme);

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
}
