// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What the terminal the shell runs in can do beyond drawing cells: which
//! desktop notification it shows, whether it shows progress and whether it
//! draws a picture's own pixels, read from the environment here because the
//! shell does not read the environment, and what the config leaves on.

use niobe_config::Notify;
use niobe_tui::{Alerts, Drawing, Notification};

/// The notification the terminal named by `term_program` and `term` shows,
/// where it is one known to show one; inside tmux or GNU screen, none, where
/// `tmux` is tmux's `TMUX` and `sty` screen's `STY`.
///
/// A terminal nobody recognises is sent no notification at all rather than
/// both forms: Ghostty and WezTerm answer both and would show it twice, and
/// ConEmu and Windows Terminal read an `OSC 9` as commands of their own.
/// A multiplexer takes either sequence for its own pane rather than pass it
/// on, and the terminal it runs in is never asked. It is told apart by any
/// of what it leaves: tmux 3.2 and later set `TERM_PROGRAM` to itself, tmux
/// sets `TMUX` (`tmux`, the variable's value), GNU screen sets `STY` (`sty`),
/// and both set a `TERM` opening `screen` or `tmux` unless configured
/// otherwise — and one that sets no `TERM_PROGRAM` leaves the outer
/// terminal's in place.
pub fn notification_for(
    term_program: Option<&str>,
    term: Option<&str>,
    tmux: Option<&str>,
    sty: Option<&str>,
) -> Option<Notification> {
    if multiplexed(term_program, term, tmux, sty) {
        return None;
    }
    match (term_program, term) {
        (Some("iTerm.app" | "WezTerm" | "ghostty"), _) => Some(Notification::Osc9),
        (_, Some("xterm-kitty" | "xterm-ghostty")) => Some(Notification::Osc9),
        (_, Some(term)) if term == "foot" || term.starts_with("foot-") => {
            Some(Notification::Osc777)
        }
        (_, Some(term)) if term.starts_with("rxvt-unicode") => Some(Notification::Osc777),
        _ => None,
    }
}

/// Whether the shell runs inside tmux or GNU screen, told apart as
/// [`notification_for`] says.
fn multiplexed(
    term_program: Option<&str>,
    term: Option<&str>,
    tmux: Option<&str>,
    sty: Option<&str>,
) -> bool {
    tmux.is_some()
        || sty.is_some()
        || term_program == Some("tmux")
        || term.is_some_and(|term| term.starts_with("screen") || term.starts_with("tmux"))
}

/// What a terminal says of itself in the environment, as far as whether it
/// shows the progress `OSC 9;4` sets, and draws a picture's pixels, goes.
#[derive(Debug, Clone, Copy, Default)]
pub struct Said<'a> {
    /// `TERM_PROGRAM`.
    pub program: Option<&'a str>,
    /// `TERM_PROGRAM_VERSION`.
    pub version: Option<&'a str>,
    /// `TERM_FEATURES`, which iTerm2 sets.
    pub features: Option<&'a str>,
    /// `WT_SESSION`, which Windows Terminal sets and WSL passes on.
    pub windows_terminal: Option<&'a str>,
    /// `TERM`.
    pub term: Option<&'a str>,
    /// tmux's `TMUX`.
    pub tmux: Option<&'a str>,
    /// GNU screen's `STY`.
    pub sty: Option<&'a str>,
    /// Zellij's `ZELLIJ`.
    pub zellij: Option<&'a str>,
}

/// Whether the terminal that `said` describes is one known to show the
/// progress `OSC 9;4` sets: iTerm2 where its `TERM_FEATURES` lists progress
/// (`P`, from 3.6.6), Ghostty from 1.2, and Windows Terminal — never inside
/// tmux or GNU screen, which take the sequence for their own pane.
///
/// Every other terminal is told nothing, WezTerm among them, whose support
/// nobody here confirmed: a terminal that reads `OSC 9` as a notification
/// and not `9;4` as progress shows the numbers as a notification, as iTerm2
/// before 3.6.6 and Ghostty before 1.2 would.
pub fn progress_for(said: Said) -> bool {
    if multiplexed(said.program, said.term, said.tmux, said.sty) {
        return false;
    }
    let features = said.features.is_some_and(lists_progress);
    let ghostty = said.program == Some("ghostty")
        && said.version.is_some_and(|version| from(version, [1, 2, 0]));
    let windows = said
        .windows_terminal
        .is_some_and(|session| !session.is_empty());
    features || ghostty || windows
}

/// How the terminal that `said` describes draws a picture: in its own pixels
/// where it is known to fill the kitty graphics protocol's placeholders —
/// kitty, whose they are, Ghostty, and iTerm2 from 3.7.9, before which one cut
/// at the pane's edge was drawn wrongly — and in coloured halves of cells
/// everywhere else, inside tmux, GNU screen and Zellij too, which pass no
/// picture on.
///
/// Known by name rather than asked: WezTerm and Konsole answer the protocol's
/// query and draw no placeholders, and would show the character itself. The
/// shell asks a terminal named here as well before it draws one. A
/// `TERM_PROGRAM` is taken at its word only beside a `TERM` of xterm's kind,
/// which both that are known by it set: a terminal that sets none of its own,
/// as Alacritty and foot do not, leaves that of the one it was started from.
pub fn pictures_for(said: Said) -> Drawing {
    if multiplexed(said.program, said.term, said.tmux, said.sty) || said.zellij.is_some() {
        return Drawing::Halves;
    }
    if matches!(said.term, Some("xterm-kitty" | "xterm-ghostty")) {
        return Drawing::Pixels;
    }
    let of_its_own = said.term.is_none_or(|term| term.starts_with("xterm"));
    let known = match said.program {
        Some("ghostty") => true,
        Some("iTerm.app") => said.version.is_some_and(|version| from(version, [3, 7, 9])),
        _ => false,
    };
    match known && of_its_own {
        true => Drawing::Pixels,
        false => Drawing::Halves,
    }
}

/// Whether iTerm2's `TERM_FEATURES` lists the progress feature: a run of
/// features each a capital and the small letters and digits after it, as
/// `MBT2ScP`, read only as far as the first character that is neither.
fn lists_progress(features: &str) -> bool {
    let mut current = String::new();
    for c in features.chars() {
        if !c.is_ascii_alphanumeric() {
            break;
        }
        if c.is_ascii_uppercase() {
            if current == "P" {
                return true;
            }
            current.clear();
        }
        current.push(c);
    }
    current == "P"
}

/// Whether a version such as `1.2.3`, `1.3.0-main+abc`, `3.7.10beta1` or
/// `2` is `least` or later, a part it leaves out read as zero; never where it
/// opens with no number.
fn from(version: &str, least: [u32; 3]) -> bool {
    let mut parts = version.split(['.', '-', '+']).map(|part| {
        let digits = part.len() - part.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        part[..digits].parse::<u32>().ok()
    });
    let Some(Some(major)) = parts.next() else {
        return false;
    };
    let mut next = || parts.next().flatten().unwrap_or(0);
    [major, next(), next()] >= least
}

/// What the shell sends to call the operator back, and whether it keeps the
/// terminal's title: what `notify` leaves on, of what the terminal shows.
/// The title is an `OSC 2` every terminal and tmux takes, so it is asked of
/// every one.
///
/// Progress goes with the bell, since both say from a glance away that the
/// session wants the operator.
pub fn alerts(notify: Notify, shown: Option<Notification>, progress: bool) -> Alerts {
    Alerts {
        bell: notify.bell(),
        notification: shown.filter(|_| notify.notification()),
        title: notify.title(),
        progress: progress && notify.bell(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_terminal_known_to_show_progress_is_told_it() {
        for said in [
            Said {
                features: Some("MBT2ScP"),
                program: Some("iTerm.app"),
                ..Said::default()
            },
            Said {
                features: Some("PSc"),
                ..Said::default()
            },
            Said {
                program: Some("ghostty"),
                version: Some("1.2.0"),
                ..Said::default()
            },
            Said {
                program: Some("ghostty"),
                version: Some("1.3.0-main+3c4f"),
                ..Said::default()
            },
            Said {
                program: Some("ghostty"),
                version: Some("2"),
                ..Said::default()
            },
            Said {
                windows_terminal: Some("5d1f4c0e-0000-4000-8000-000000000000"),
                ..Said::default()
            },
        ] {
            assert!(progress_for(said), "{said:?}");
        }
    }

    #[test]
    fn a_terminal_known_to_fill_placeholders_is_drawn_a_pictures_pixels() {
        let iterm = |version| Said {
            program: Some("iTerm.app"),
            version: Some(version),
            term: Some("xterm-256color"),
            ..Said::default()
        };
        for said in [
            iterm("3.7.9"),
            iterm("3.7.10beta1"),
            iterm("3.7.20261230-nightly"),
            iterm("3.8"),
            Said {
                program: Some("ghostty"),
                ..Said::default()
            },
            // As one configured to be taken for xterm anywhere.
            Said {
                program: Some("ghostty"),
                term: Some("xterm-256color"),
                ..Said::default()
            },
            // Over ssh, where only TERM is passed on.
            Said {
                term: Some("xterm-ghostty"),
                ..Said::default()
            },
            Said {
                term: Some("xterm-kitty"),
                ..Said::default()
            },
        ] {
            assert_eq!(pictures_for(said), Drawing::Pixels, "{said:?}");
        }
    }

    /// A terminal that does not fill them draws a wall of the character.
    #[test]
    fn a_terminal_not_known_to_fill_placeholders_is_drawn_halves() {
        for said in [
            Said::default(),
            Said {
                program: Some("iTerm.app"),
                version: Some("3.7.5"),
                ..Said::default()
            },
            Said {
                program: Some("iTerm.app"),
                ..Said::default()
            },
            Said {
                program: Some("iTerm.app"),
                version: Some("nightly"),
                ..Said::default()
            },
            Said {
                program: Some("WezTerm"),
                version: Some("20240203-110809-5046fc22"),
                ..Said::default()
            },
            Said {
                program: Some("Apple_Terminal"),
                version: Some("455"),
                ..Said::default()
            },
            Said {
                program: Some("vscode"),
                version: Some("9.0.0"),
                ..Said::default()
            },
            Said {
                program: Some("ghostty"),
                tmux: Some("/tmp/tmux-501/default,1,0"),
                ..Said::default()
            },
            Said {
                program: Some("ghostty"),
                sty: Some("1.pts-0"),
                ..Said::default()
            },
            // Zellij leaves the outer terminal's names in place.
            Said {
                program: Some("ghostty"),
                term: Some("xterm-ghostty"),
                zellij: Some("0"),
                ..Said::default()
            },
            // Terminals that name themselves in TERM alone, started from a
            // shell in one that names itself in TERM_PROGRAM.
            Said {
                program: Some("ghostty"),
                term: Some("alacritty"),
                ..Said::default()
            },
            Said {
                program: Some("iTerm.app"),
                version: Some("3.7.9"),
                term: Some("foot"),
                ..Said::default()
            },
        ] {
            assert_eq!(pictures_for(said), Drawing::Halves, "{said:?}");
        }
    }

    /// A terminal that reads `OSC 9` as a notification and not `9;4` as
    /// progress would show the progress as a notification.
    #[test]
    fn a_terminal_not_known_to_show_progress_is_told_nothing() {
        for said in [
            Said::default(),
            Said {
                program: Some("iTerm.app"),
                version: Some("3.5.0"),
                features: Some("MBT2Sc"),
                ..Said::default()
            },
            Said {
                features: Some("Px"),
                ..Said::default()
            },
            Said {
                program: Some("ghostty"),
                version: Some("1.1.3"),
                ..Said::default()
            },
            Said {
                program: Some("ghostty"),
                ..Said::default()
            },
            Said {
                program: Some("WezTerm"),
                version: Some("20240203-110809-5046fc22"),
                ..Said::default()
            },
            Said {
                term: Some("xterm-kitty"),
                ..Said::default()
            },
            Said {
                windows_terminal: Some(""),
                ..Said::default()
            },
        ] {
            assert!(!progress_for(said), "{said:?}");
        }
    }

    #[test]
    fn inside_tmux_or_screen_no_terminal_is_told_progress() {
        let ghostty = Said {
            program: Some("ghostty"),
            version: Some("1.2.0"),
            features: Some("P"),
            windows_terminal: Some("x"),
            ..Said::default()
        };
        for said in [
            Said {
                tmux: Some("/tmp/tmux-501/default,1,0"),
                ..ghostty
            },
            Said {
                sty: Some("1.pts-0"),
                ..ghostty
            },
            Said {
                term: Some("screen-256color"),
                ..ghostty
            },
            Said {
                program: Some("tmux"),
                ..ghostty
            },
        ] {
            assert!(!progress_for(said), "{said:?}");
        }
    }

    #[test]
    fn a_terminal_that_shows_notifications_is_sent_the_form_it_reads() {
        assert_eq!(
            notification_for(Some("iTerm.app"), Some("xterm-256color"), None, None),
            Some(Notification::Osc9)
        );
        assert_eq!(
            notification_for(Some("WezTerm"), None, None, None),
            Some(Notification::Osc9)
        );
        assert_eq!(
            notification_for(None, Some("xterm-kitty"), None, None),
            Some(Notification::Osc9)
        );
        assert_eq!(
            notification_for(None, Some("foot-extra"), None, None),
            Some(Notification::Osc777)
        );
        assert_eq!(
            notification_for(None, Some("rxvt-unicode-256color"), None, None),
            Some(Notification::Osc777)
        );
    }

    #[test]
    fn tmux_and_a_terminal_nobody_named_are_sent_the_bell_alone() {
        assert_eq!(
            notification_for(Some("tmux"), Some("xterm-kitty"), None, None),
            None
        );
        assert_eq!(
            notification_for(Some("tmux"), Some("tmux-256color"), None, None),
            None
        );
        assert_eq!(
            notification_for(Some("Apple_Terminal"), Some("xterm-256color"), None, None),
            None
        );
        assert_eq!(
            notification_for(None, Some("xterm-256color"), None, None),
            None
        );
        assert_eq!(notification_for(None, None, None, None), None);
    }

    #[test]
    fn a_multiplexer_inside_a_terminal_that_shows_notifications_is_sent_the_bell_alone() {
        for term in ["screen", "screen-256color", "tmux-256color"] {
            assert_eq!(
                notification_for(Some("iTerm.app"), Some(term), None, None),
                None,
                "{term}"
            );
        }
    }

    #[test]
    fn inside_tmux_by_its_variable_a_terminal_that_shows_notifications_is_sent_the_bell_alone() {
        // tmux before 3.2 sets no `TERM_PROGRAM`, and a `default-terminal`
        // can name an xterm: its `TMUX` variable is what is left to say so.
        assert_eq!(
            notification_for(
                Some("iTerm.app"),
                Some("xterm-256color"),
                Some("/tmp/tmux-501/default,123,0"),
                None
            ),
            None
        );
    }

    #[test]
    fn inside_gnu_screen_by_its_variable_a_terminal_that_shows_notifications_is_sent_the_bell_alone()
     {
        // A `term` set in a `.screenrc` can name an xterm, and screen sets no
        // `TERM_PROGRAM`: `STY`, which names the screen session, is what is
        // left to say so.
        assert_eq!(
            notification_for(
                Some("iTerm.app"),
                Some("xterm-256color"),
                None,
                Some("12345.pts-0.host")
            ),
            None
        );
    }

    #[test]
    fn what_the_config_turns_off_is_not_sent_and_progress_goes_with_the_bell() {
        let on = Notify::default();
        assert_eq!(
            alerts(on, Some(Notification::Osc9), true),
            Alerts {
                bell: true,
                notification: Some(Notification::Osc9),
                title: true,
                progress: true,
            }
        );
        assert_eq!(
            alerts(on, None, false),
            Alerts {
                bell: true,
                notification: None,
                title: true,
                progress: false,
            }
        );
        let off = niobe_config::Config::parse(
            "[notify]\nbell = false\nnotification = false\ntitle = false\n",
            std::path::Path::new("/config.toml"),
        )
        .expect("the config is valid")
        .notify();
        assert_eq!(alerts(off, Some(Notification::Osc9), true), Alerts::none());
    }
}
