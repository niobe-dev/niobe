// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! How the shell calls the operator back: which desktop notification the
//! terminal it runs in shows, read from the environment here because the
//! shell does not read the environment, and what the config leaves on.

use niobe_config::Notify;
use niobe_tui::{Alerts, Notification};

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
    if tmux.is_some() || sty.is_some() {
        return None;
    }
    match (term_program, term) {
        (Some("tmux"), _) => None,
        (_, Some(term)) if term.starts_with("screen") || term.starts_with("tmux") => None,
        (Some("iTerm.app" | "WezTerm" | "ghostty"), _) => Some(Notification::Osc9),
        (_, Some("xterm-kitty" | "xterm-ghostty")) => Some(Notification::Osc9),
        (_, Some(term)) if term == "foot" || term.starts_with("foot-") => {
            Some(Notification::Osc777)
        }
        (_, Some(term)) if term.starts_with("rxvt-unicode") => Some(Notification::Osc777),
        _ => None,
    }
}

/// What the shell sends to call the operator back, and whether it keeps the
/// terminal's title: what `notify` leaves on, of what the terminal shows.
/// The title is an `OSC 2` every terminal and tmux takes, so it is asked of
/// every one.
pub fn alerts(notify: Notify, shown: Option<Notification>) -> Alerts {
    Alerts {
        bell: notify.bell(),
        notification: shown.filter(|_| notify.notification()),
        title: notify.title(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn what_the_config_turns_off_is_not_sent() {
        let on = Notify::default();
        assert_eq!(
            alerts(on, Some(Notification::Osc9)),
            Alerts {
                bell: true,
                notification: Some(Notification::Osc9),
                title: true,
            }
        );
        assert_eq!(
            alerts(on, None),
            Alerts {
                bell: true,
                notification: None,
                title: true,
            }
        );
        let off = niobe_config::Config::parse(
            "[notify]\nbell = false\nnotification = false\ntitle = false\n",
            std::path::Path::new("/config.toml"),
        )
        .expect("the config is valid")
        .notify();
        assert_eq!(alerts(off, Some(Notification::Osc9)), Alerts::none());
    }
}
