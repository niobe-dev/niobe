// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The two-tone bar the Usage pane reads a share with.
//!
//! One function, because every share the pane draws is read the same way: the
//! plan's windows, and the rows that will sit under them. Two bars drawn by
//! two rules would say that two shares are not the same kind of figure.
//! And one rule for its colour, [`colour`], from what each meter says it
//! reads as ([`Reads`]), so that no meter is drawn green when it is high and
//! high is bad.

use ratatui::style::Color;

use crate::theme::Theme;

/// The cell a used share is drawn with.
const FILLED: char = '\u{2593}';

/// The cell the rest of the window is drawn with.
const TRACK: char = '\u{2591}';

/// A share of something, as the solid part of a bar and the dotted rest.
///
/// The two halves come back separately because they are drawn in different
/// colours: the share in what the figure beside it is coloured by, the rest in
/// the pane's dim.
///
/// The bar saturates at `cells` — a track has the length it has, and a share
/// past the end of it cannot be drawn as more. **The figure beside a meter is
/// what carries the overflow**, and it is never clamped: a backend reporting
/// more of a window than there is has reported something the operator has to
/// see. A share that is anything above nothing keeps a cell, so a window that
/// has been touched does not read as untouched, and one that is short of the
/// whole keeps a cell of track, so that a window with a tenth left does not
/// read as one that is gone; a share that is not a number at all fills
/// nothing. Where there is a single cell, it can keep only one of the two, and
/// keeps the filled one.
pub fn meter(share: f64, cells: usize) -> (String, String) {
    let ceiling = match share < 1.0 && cells > 1 {
        true => cells - 1,
        false => cells,
    };
    let filled = match share.is_finite() && share > 0.0 {
        true => ((share * cells as f64).round().max(1.0) as usize).min(ceiling),
        false => 0,
    };
    (
        FILLED.to_string().repeat(filled),
        TRACK.to_string().repeat(cells - filled),
    )
}

/// What a meter's share says as it grows, which decides the colour it is
/// drawn in: a theme's accent means nothing about a share, and drawn on a
/// meter that runs out it read as fine — green, in a theme whose accent is
/// green — at the moment it was not.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reads {
    /// The more the better: the share of what the cache could have served
    /// that it did, drawn in the theme's colour for something gained.
    HighIsGood,
    /// Neither: one model's part of the session's tokens, a proportion
    /// rather than a level, drawn in the body colour.
    Neither,
    /// The more the worse: drawn in the body colour, in the theme's warning
    /// colour from `warn`, and in its colour for an error from `danger`.
    HighIsBad {
        /// The share from which it is drawn as a warning.
        warn: f64,
        /// The share from which it is drawn as an error.
        danger: f64,
    },
}

/// The colour a share that `reads` so is drawn in. A share that is not a
/// number is not a level of anything and is drawn in the body colour.
pub fn colour(share: f64, reads: Reads, theme: &Theme) -> Color {
    match reads {
        Reads::HighIsGood => theme.add,
        Reads::Neither => theme.fg,
        Reads::HighIsBad { danger, .. } if share >= danger => theme.del,
        Reads::HighIsBad { warn, .. } if share >= warn => theme.warn,
        Reads::HighIsBad { .. } => theme.fg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Depth;

    const BAD: Reads = Reads::HighIsBad {
        warn: 0.7,
        danger: 0.9,
    };

    /// Each built-in theme at both depths: a share that is bad when high is
    /// plain, then a warning, then an error — never the colour for something
    /// gained, which is what the accent is in a green theme.
    #[test]
    fn a_share_bad_when_high_reads_plain_then_warning_then_error_in_every_theme() {
        for theme in crate::theme::builtins() {
            for theme in [theme, theme.at(Depth::TrueColour)] {
                assert_eq!(colour(0.0, BAD, &theme), theme.fg, "{}", theme.name);
                assert_eq!(colour(0.69, BAD, &theme), theme.fg, "{}", theme.name);
                assert_eq!(colour(0.7, BAD, &theme), theme.warn, "{}", theme.name);
                assert_eq!(colour(0.89, BAD, &theme), theme.warn, "{}", theme.name);
                assert_eq!(colour(0.9, BAD, &theme), theme.del, "{}", theme.name);
                assert_eq!(colour(1.4, BAD, &theme), theme.del, "{}", theme.name);
                for high in [0.75, 0.95] {
                    let drawn = colour(high, BAD, &theme);
                    assert_ne!(drawn, theme.add, "{} at {high}", theme.name);
                    assert_ne!(drawn, theme.fg, "{} at {high}", theme.name);
                }
                assert_ne!(theme.warn, theme.del, "{}", theme.name);
            }
        }
    }

    #[test]
    fn a_share_good_when_high_reads_as_a_gain_and_a_proportion_reads_plain() {
        let theme = Theme::default();
        assert_eq!(colour(0.98, Reads::HighIsGood, &theme), theme.add);
        assert_eq!(colour(0.98, Reads::Neither, &theme), theme.fg);
    }

    #[test]
    fn a_share_that_is_not_a_number_reads_plain() {
        let theme = Theme::default();
        assert_eq!(colour(f64::NAN, BAD, &theme), theme.fg);
    }

    #[test]
    fn an_untouched_window_is_all_track_and_no_bar() {
        assert_eq!(meter(0.0, 12), (String::new(), "░".repeat(12)));
    }

    #[test]
    fn a_part_used_window_fills_its_share_of_the_cells() {
        assert_eq!(meter(0.51, 12), ("▓".repeat(6), "░".repeat(6)));
        assert_eq!(meter(0.71, 12), ("▓".repeat(9), "░".repeat(3)));
    }

    #[test]
    fn a_window_that_is_gone_leaves_no_track() {
        assert_eq!(meter(1.0, 12), ("▓".repeat(12), String::new()));
    }

    /// Rounding must not draw a window with a tenth left as one with none: in
    /// five cells, 0.9 is 4.5 of them, which rounds up to all five.
    #[test]
    fn a_window_short_of_the_whole_keeps_a_cell_of_track() {
        assert_eq!(meter(0.9, 5), ("▓".repeat(4), "░".to_owned()));
        assert_eq!(meter(0.99, 12), ("▓".repeat(11), "░".to_owned()));
        assert_eq!(meter(1.0, 5), ("▓".repeat(5), String::new()));
        assert_eq!(
            meter(0.9, 1),
            ("▓".to_owned(), String::new()),
            "one cell is filled"
        );
    }

    #[test]
    fn a_window_reported_past_its_end_fills_the_track_it_has() {
        assert_eq!(meter(1.3, 12), ("▓".repeat(12), String::new()));
    }

    #[test]
    fn a_window_barely_touched_still_shows_a_cell() {
        assert_eq!(meter(0.01, 12), ("▓".to_owned(), "░".repeat(11)));
    }

    #[test]
    fn a_share_that_is_not_a_share_draws_nothing_filled() {
        assert_eq!(meter(-0.5, 4), (String::new(), "░".repeat(4)));
        assert_eq!(meter(f64::NAN, 4), (String::new(), "░".repeat(4)));
    }

    #[test]
    fn a_meter_with_no_room_is_no_meter() {
        assert_eq!(meter(0.5, 0), (String::new(), String::new()));
    }
}
