// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! How the shell gets the operator back when they have looked away: the
//! terminal's bell, and a desktop notification where the terminal shows one,
//! when the agent is waiting on them and when a turn they sent has ended; and
//! the terminal's title, which says the whole time how the session stands.
//!
//! Which notification a terminal answers to is the binary's to work out from
//! the environment it was started in; the shell is handed the answer, and a
//! terminal nobody named is sent the bell alone. An escape sequence a terminal
//! does not know is one it should ignore, but not every one does, and a
//! notification shown twice — one terminal answering both forms — is worse
//! than none.
//!
//! tmux takes these sequences for its own pane and does not pass them on to
//! the terminal it runs in; the bell it does pass on, as a bell in the pane.

/// Why the shell is calling the operator back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alert {
    /// A question is on screen that only the operator can answer: a
    /// permission prompt no standing rule covers.
    NeedsYou,
    /// A turn the operator sent from this shell has ended, and did not end
    /// because they stopped it.
    TurnEnded,
}

/// The escape sequence a terminal shows a desktop notification for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notification {
    /// `OSC 9`, which iTerm2 started and WezTerm, Ghostty and kitty answer
    /// too.
    Osc9,
    /// `OSC 777;notify`, which foot and rxvt-unicode answer.
    Osc777,
}

/// How the session stands, as the terminal's title says it, so that the
/// operator sees from a row of tabs which session wants them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Situation {
    /// A turn is under way, or agents are at work.
    Working,
    /// A question waits that only the operator can answer.
    NeedsYou,
    /// A turn sent from here ended, and the operator has not touched the
    /// shell since.
    Done,
    /// Nothing is under way and nothing waits.
    Idle,
}

impl Situation {
    /// The glyph that opens the title: the menu row's filled and hollow
    /// circles for working and idle, a question mark for a question, a tick
    /// for a turn done.
    fn glyph(self) -> &'static str {
        match self {
            Self::Working => "\u{25cf}",
            Self::NeedsYou => "?",
            Self::Done => "\u{2713}",
            Self::Idle => "\u{25cb}",
        }
    }
}

/// What the shell sends when it calls the operator back, and whether it keeps
/// the terminal's title. [`Alerts::none`], where a shell is built, sends
/// nothing; the binary hands in what the config leaves on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Alerts {
    /// Whether the bell rings.
    pub bell: bool,
    /// The notification the terminal shows, where it shows one and the config
    /// has not turned it off.
    pub notification: Option<Notification>,
    /// Whether the terminal's title says how the session stands. The title
    /// the terminal had is put back as the shell hands the terminal back,
    /// whether or not this is on.
    pub title: bool,
    /// Whether the terminal is told how the session stands as the progress
    /// it shows on its tab or taskbar (`OSC 9;4`): only a terminal known to
    /// read it, since one that reads `OSC 9` as a notification and not this
    /// would show its numbers as one.
    pub progress: bool,
}

impl Alerts {
    /// Nothing is sent: a shell nobody asked to call anyone back.
    pub fn none() -> Self {
        Self::default()
    }

    /// The bytes that call the operator back for `alert`, in a session in
    /// the repository called `repo`; empty where nothing is sent.
    ///
    /// The repository's name is the directory the session started in, which
    /// whoever named the clone chose, so it is kept to the characters that
    /// draw and never ends the sequence it sits in.
    pub fn sequence(&self, alert: Alert, repo: &str) -> String {
        let mut bytes = String::new();
        if let Some(notification) = self.notification {
            let what = match alert {
                Alert::NeedsYou => "waiting on you",
                Alert::TurnEnded => "turn ended",
            };
            let repo = printable(repo);
            let title = match repo.is_empty() {
                true => "niobe".to_owned(),
                false => format!("niobe · {repo}"),
            };
            match notification {
                Notification::Osc9 => bytes.push_str(&format!("\x1b]9;{title}: {what}\x07")),
                Notification::Osc777 => {
                    bytes.push_str(&format!("\x1b]777;notify;{title};{what}\x07"));
                }
            }
        }
        if self.bell {
            bytes.push('\x07');
        }
        bytes
    }
}

impl Alerts {
    /// The `OSC 2` sequence that titles the terminal `<glyph> <repo> (Niobe)`
    /// for a session in `situation` in the repository called `repo`, which
    /// the backend titled `session` where it titled it; `None` where the
    /// shell was asked for no title.
    ///
    /// Ended with the string terminator rather than the bell a notification
    /// ends with, so that a title is never read as the bell a config turned
    /// off. The repository's name and the session's title are kept to the
    /// characters that draw, as in a notification, so whoever named the
    /// clone, or the model that titled the session, cannot end the sequence
    /// or turn the title around; the session's title is cut to
    /// [`SESSION_COLUMNS`] cells, so a tab still shows the rest.
    pub fn title(&self, situation: Situation, repo: &str, session: Option<&str>) -> Option<String> {
        if !self.title {
            return None;
        }
        let repo = drawn(repo);
        let session = crate::text::truncate(&drawn(session.unwrap_or_default()), SESSION_COLUMNS);
        let named: Vec<&str> = [repo.as_str(), session.trim()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect();
        let glyph = situation.glyph();
        Some(match named.is_empty() {
            true => format!("\x1b]2;{glyph} Niobe\x1b\\"),
            false => format!("\x1b]2;{glyph} {} (Niobe)\x1b\\", named.join(" \u{b7} ")),
        })
    }
}

impl Alerts {
    /// The progress the terminal shows for a session in `situation`:
    /// indeterminate while it works, paused and full while a question waits
    /// for the operator, and none otherwise — [`PROGRESS_CLEARED`]. `None`
    /// where the terminal is not told.
    pub fn progress(&self, situation: Situation) -> Option<&'static str> {
        if !self.progress {
            return None;
        }
        Some(match situation {
            Situation::Working => "\x1b]9;4;3\x1b\\",
            Situation::NeedsYou => "\x1b]9;4;4;100\x1b\\",
            Situation::Done | Situation::Idle => PROGRESS_CLEARED,
        })
    }
}

/// The `OSC 9;4` that takes the progress a terminal shows away.
pub const PROGRESS_CLEARED: &str = "\x1b]9;4;0\x1b\\";

/// The most cells of the session's title the terminal's title holds.
pub const SESSION_COLUMNS: usize = 40;

/// `text` kept to the characters that draw in a title: no control, and no
/// mark that would turn the text after it around.
fn drawn(text: &str) -> String {
    text.chars()
        .filter(|&c| !c.is_control() && !crate::ui::is_direction_mark(c))
        .collect()
}

/// `text` without the characters that would act on the terminal rather than
/// show, end an `OSC 777` field early, or turn the text after them around.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|&c| !c.is_control() && c != ';' && !crate::ui::is_direction_mark(c))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_sent_by_a_shell_nobody_asked_to_call_anyone_back() {
        assert_eq!(Alerts::none().sequence(Alert::NeedsYou, "niobe"), "");
        assert_eq!(Alerts::none().sequence(Alert::TurnEnded, "niobe"), "");
    }

    #[test]
    fn the_bell_alone_is_one_bel() {
        let bell = Alerts {
            bell: true,
            notification: None,
            title: false,
            progress: false,
        };
        assert_eq!(bell.sequence(Alert::NeedsYou, "niobe"), "\x07");
        assert_eq!(bell.sequence(Alert::TurnEnded, "niobe"), "\x07");
    }

    #[test]
    fn each_notification_says_which_repository_and_why() {
        let osc9 = Alerts {
            bell: false,
            notification: Some(Notification::Osc9),
            title: false,
            progress: false,
        };
        assert_eq!(
            osc9.sequence(Alert::NeedsYou, "niobe"),
            "\x1b]9;niobe · niobe: waiting on you\x07"
        );
        let osc777 = Alerts {
            bell: true,
            notification: Some(Notification::Osc777),
            title: false,
            progress: false,
        };
        assert_eq!(
            osc777.sequence(Alert::TurnEnded, "shop"),
            "\x1b]777;notify;niobe · shop;turn ended\x07\x07"
        );
    }

    #[test]
    fn a_repository_name_cannot_end_the_notification_or_act_on_the_terminal() {
        let osc777 = Alerts {
            bell: false,
            notification: Some(Notification::Osc777),
            title: false,
            progress: false,
        };
        assert_eq!(
            osc777.sequence(Alert::NeedsYou, "a\x07b\x1b]0;x;c\u{9c}"),
            "\x1b]777;notify;niobe · ab]0xc;waiting on you\x07"
        );
        assert_eq!(
            osc777.sequence(Alert::NeedsYou, "\x1b"),
            "\x1b]777;notify;niobe;waiting on you\x07"
        );
    }

    /// A directory named with a right-to-left override would turn the rest
    /// of the notification around, so it reads as something else.
    #[test]
    fn a_repository_name_cannot_turn_the_notification_around() {
        let osc9 = Alerts {
            bell: false,
            notification: Some(Notification::Osc9),
            title: false,
            progress: false,
        };

        assert_eq!(
            osc9.sequence(Alert::NeedsYou, "shop\u{202e}\u{2067}"),
            Alerts {
                bell: false,
                notification: Some(Notification::Osc9),
                title: false,
                progress: false,
            }
            .sequence(Alert::NeedsYou, "shop")
        );
    }

    fn titled() -> Alerts {
        Alerts {
            title: true,
            ..Alerts::none()
        }
    }

    #[test]
    fn the_title_says_how_the_session_stands_then_the_project_then_niobe() {
        assert_eq!(
            titled().title(Situation::Working, "shop", None),
            Some("\x1b]2;\u{25cf} shop (Niobe)\x1b\\".to_owned())
        );
        assert_eq!(
            titled().title(Situation::NeedsYou, "shop", None),
            Some("\x1b]2;? shop (Niobe)\x1b\\".to_owned())
        );
        assert_eq!(
            titled().title(Situation::Done, "shop", None),
            Some("\x1b]2;\u{2713} shop (Niobe)\x1b\\".to_owned())
        );
        assert_eq!(
            titled().title(Situation::Idle, "shop", None),
            Some("\x1b]2;\u{25cb} shop (Niobe)\x1b\\".to_owned())
        );
        assert_eq!(
            titled().title(Situation::Idle, "", None),
            Some("\x1b]2;\u{25cb} Niobe\x1b\\".to_owned())
        );
    }

    /// Two sessions in one repository read alike by the project alone; the
    /// title the backend gave each tells their tabs apart.
    #[test]
    fn the_title_names_the_session_where_the_backend_titled_it() {
        assert_eq!(
            titled().title(Situation::NeedsYou, "shop", Some("Etag support")),
            Some("\x1b]2;? shop \u{b7} Etag support (Niobe)\x1b\\".to_owned())
        );
        assert_eq!(
            titled().title(Situation::Idle, "", Some("Etag support")),
            Some("\x1b]2;\u{25cb} Etag support (Niobe)\x1b\\".to_owned())
        );
        assert_eq!(
            titled().title(Situation::Idle, "shop", Some("\u{202e}\x07")),
            Some("\x1b]2;\u{25cb} shop (Niobe)\x1b\\".to_owned()),
            "a title of nothing that draws names no session"
        );
    }

    /// The backend's model writes the title: it is cut by cells, so a tab
    /// still shows the project and the state, and holds nothing that acts.
    #[test]
    fn a_session_title_is_cut_by_cells_and_cannot_act_on_the_terminal() {
        let long = format!("\x1b]0;x\x07{}", "界".repeat(60));
        let title = titled()
            .title(Situation::Working, "shop", Some(&long))
            .expect("a title is written");
        let inner = &title["\x1b]2;".len()..title.len() - 2];
        assert!(!inner.chars().any(char::is_control), "{inner:?}");
        let session = inner
            .strip_prefix("\u{25cf} shop \u{b7} ")
            .and_then(|rest| rest.strip_suffix(" (Niobe)"))
            .expect("the session's title sits between the project and Niobe");
        let cells = crate::text::width(session);
        assert!(
            (SESSION_COLUMNS - 1..=SESSION_COLUMNS).contains(&cells),
            "a wide character that would not fit is left out whole: {session:?}"
        );
        assert!(session.ends_with('\u{2026}'), "{session:?}");
    }

    #[test]
    fn the_progress_says_working_waiting_on_the_operator_or_nothing() {
        let told = Alerts {
            progress: true,
            ..Alerts::none()
        };
        assert_eq!(told.progress(Situation::Working), Some("\x1b]9;4;3\x1b\\"));
        assert_eq!(
            told.progress(Situation::NeedsYou),
            Some("\x1b]9;4;4;100\x1b\\")
        );
        assert_eq!(told.progress(Situation::Done), Some(PROGRESS_CLEARED));
        assert_eq!(told.progress(Situation::Idle), Some(PROGRESS_CLEARED));
        assert_eq!(Alerts::none().progress(Situation::Working), None);
    }

    #[test]
    fn a_shell_asked_for_no_title_writes_none() {
        assert_eq!(
            Alerts::none().title(Situation::Working, "shop", Some("Etag support")),
            None
        );
    }

    #[test]
    fn a_project_name_cannot_end_the_title_act_on_the_terminal_or_turn_it_around() {
        let title = titled()
            .title(Situation::Working, "a\x07b\x1b]0;x\u{9c}c\u{202e};d", None)
            .expect("a title is written");
        assert_eq!(title, "\x1b]2;\u{25cf} ab]0;xc;d (Niobe)\x1b\\");
        let inner = &title["\x1b]2;".len()..title.len() - 2];
        assert!(
            !inner.chars().any(char::is_control),
            "a control reached the title: {inner:?}"
        );
    }
}
