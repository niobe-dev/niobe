// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Reading what the terminal sends for keys and the mouse into events.
//!
//! crossterm reads these itself, and does so everywhere the shell does not
//! read the terminal on its own (see [`crate::input`]). Where it does, the bytes
//! are read here instead, for one form crossterm 0.29 has no arm for: xterm's
//! modifyOtherKeys, `CSI 27 ; <modifiers> ; <key> ~`. It is how tmux reports
//! Shift+Enter under `extended-keys`, and how xterm-like terminals the kitty
//! query goes unanswered on report it once asked, and crossterm reads it as a
//! parse error and drops it — Shift+Enter then does nothing at all. crossterm
//! cannot be handed bytes it did not read, so the choice is between reading
//! every sequence here and carrying a fork of it; this is the smaller of the
//! two to keep right.
//!
//! Everything else is read as crossterm reads it, sequence for sequence, so
//! that the shell's keys mean the same on either path: the same modifiers from
//! the same masks, a lone Esc at the end of a read being the Esc key, and a
//! sequence nobody recognises passed over whole rather than typed out. Bytes
//! that are no character part from crossterm: they are passed over without
//! the key typed after them. So does an Esc in front of a whole sequence,
//! which is that key with Alt rather than the Esc key and the rest typed.
//!
//! A bracketed paste, `CSI 200 ~ … CSI 201 ~`, is read as one
//! [`Event::Paste`] of everything between the two markers, byte for byte: the
//! carriage returns in it are line breaks the operator pasted, not Enter.
//! Where a read ends says nothing of where a paste ends: on a terminal that
//! leaves ESC in what it pastes, a closing marker may be one the operator
//! copied, and the rest of the paste may come in a later read. So a paste is
//! handed over once the terminal has gone quiet after its last closing
//! marker, or opens another paste after it. A closing marker no paste opened
//! shows a paste was handed over early, the terminal having paused after a
//! copied marker for longer than that quiet: the paste is taken up again,
//! and what the read held before the marker and what follows it are its.
//!
//! What this cannot tell apart: once a paste was handed over early, the
//! reads that come before the next closing marker are read as keys, and an
//! Enter alone in one of them is Enter; only the read that holds the marker
//! takes the paste up again. A paste is handed over early where the terminal
//! pauses inside it — for [`PASTE_QUIET`] anywhere before its closing marker,
//! whatever it does with ESC, or for [`PASTE_END_QUIET`] after a marker the
//! operator copied, where it leaves ESC in — and it is exposed where the rest
//! then comes in more than one read, as it can over ssh on a lossy link. A
//! terminal that takes ESC out of what it pastes, as bracketed paste expects
//! of it, sends no copied marker, so only the longer pause exposes it. A
//! paste whose every piece comes within those pauses of the one before is
//! read whole.

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};

/// What a terminal sends after a paste, once the shell has asked for pastes
/// to be bracketed. The marker before one, `CSI 200 ~`, is read as a sequence.
const PASTE_END: &[u8] = b"\x1b[201~";

/// The marker before a paste, as bytes, for telling one paste's end from the
/// next one's start.
const PASTE_START: &[u8] = b"\x1b[200~";

/// How long an open paste with no closing marker read in it waits for more of
/// itself before it is taken to be all there is. A terminal sends the pieces
/// of a paste close together, so a pause this long inside one means the
/// closing marker is not coming — a multiplexer dropped it, or a slow link
/// lost it — and every key after would otherwise be taken as more of the
/// paste, the one that quits included.
const PASTE_QUIET: std::time::Duration = std::time::Duration::from_millis(500);

/// How long the terminal must send nothing after a paste's closing marker
/// before the paste is taken to end there.
///
/// Where the reads fall cannot say it: a terminal may hand a paste over in
/// pieces — iTerm2 writes one a few hundred bytes at a time, ten milliseconds
/// apart — and a full pty, ssh or tmux can cut one anywhere, right after a
/// copied marker included. Fifty milliseconds is five times iTerm2's gap, and
/// less than the tenth of a second by which a paste landing late begins to
/// show, or the time a person takes to press Enter after one.
const PASTE_END_QUIET: std::time::Duration = std::time::Duration::from_millis(50);

/// The longest sequence waited out before the bytes are taken to be none the
/// shell reads. Every sequence a terminal sends for a key or a click is far
/// shorter; this only bounds what a stream of garbage can hold back.
const LONGEST_SEQUENCE: usize = 64;

/// What the bytes read so far are.
#[derive(Debug, PartialEq)]
enum Step {
    /// A key or a click.
    Event(Event),
    /// A whole sequence that is no key: a reply to a query, focus, or one
    /// this reader does not know. A closing marker no paste opened never
    /// gets this far: it takes the paste it closed up again.
    Skip,
    /// The marker that opens a paste: what follows is text up to the marker
    /// that closes it.
    Paste,
    /// The start of a sequence whose end has not been read yet.
    Wait,
    /// The first this many bytes are no character and no sequence: a byte
    /// that starts a character the byte after it does not continue. Only they
    /// are passed over; the byte that showed it is read again on its own.
    Invalid(usize),
    /// The first this many bytes are this key, and the bytes after them are
    /// read again on their own.
    Leading(Event, usize),
}

/// Turns the bytes read from the terminal into events, holding a sequence
/// that one read cut short until the next read finishes it.
#[derive(Debug, Default)]
pub(crate) struct Decoder {
    pending: Vec<u8>,
    /// The paste the terminal opened that has not been handed over yet.
    paste: Option<OpenPaste>,
    /// Whether the bytes are the rest of a sequence too long to wait out,
    /// which are passed over up to the byte that ends it.
    discarding: bool,
}

impl Decoder {
    /// Reads `bytes` into `events`.
    ///
    /// `more` says the read that produced them may have left bytes behind: an
    /// Esc at the very end of a read is the Esc key only when nothing else is
    /// on its way.
    pub(crate) fn feed(&mut self, bytes: &[u8], more: bool, events: &mut Vec<Event>) {
        self.feed_at(bytes, more, std::time::Instant::now(), events);
    }

    /// [`Decoder::feed`], of bytes read at `now`.
    fn feed_at(
        &mut self,
        bytes: &[u8],
        more: bool,
        now: std::time::Instant,
        events: &mut Vec<Event>,
    ) {
        if self.paste.is_none() && self.take_up_a_paste_ended_early(bytes, more, now, events) {
            return;
        }
        for (index, byte) in bytes.iter().enumerate() {
            if let Some(paste) = self.paste.as_mut() {
                paste.push(*byte, now);
                if paste.reopened() {
                    self.close_paste(more || index + 1 < bytes.len(), now, events);
                }
                continue;
            }
            if self.discarding {
                self.discarding = false;
                match byte {
                    // Parameters and intermediates, then the byte that ends a
                    // control sequence.
                    0x20..=0x3f => {
                        self.discarding = true;
                        continue;
                    }
                    0x40..=0x7e => continue,
                    _ => {}
                }
            }
            self.pending.push(*byte);
            let more = more || index + 1 < bytes.len();
            self.read_pending(more, now, events);
        }
    }

    /// Reads what [`Decoder::pending`] holds now that one more byte is in it.
    fn read_pending(&mut self, more: bool, now: std::time::Instant, events: &mut Vec<Event>) {
        loop {
            match step(&self.pending, more) {
                Step::Event(event) => {
                    events.push(event);
                    self.pending.clear();
                }
                Step::Skip => self.pending.clear(),
                Step::Paste => {
                    self.pending.clear();
                    self.paste = Some(OpenPaste::opened(now));
                }
                Step::Wait if self.pending.len() > LONGEST_SEQUENCE => {
                    self.pending.clear();
                    self.discarding = true;
                }
                Step::Wait => {}
                Step::Invalid(count) => {
                    self.pending.drain(..count.min(self.pending.len()));
                    if !self.pending.is_empty() {
                        continue;
                    }
                }
                Step::Leading(event, count) => {
                    events.push(event);
                    self.pending.drain(..count.min(self.pending.len()));
                    if !self.pending.is_empty() {
                        continue;
                    }
                }
            }
            return;
        }
    }
}

impl Decoder {
    /// How long from `now` until [`Decoder::settle`] hands the open paste
    /// over, if one is open and nothing more of it comes.
    pub(crate) fn settles_in(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        self.paste.as_ref().map(|paste| paste.settles_in(now))
    }

    /// Hands over an open paste the terminal has sent nothing more of for as
    /// long as it waits, so that what comes next is read as keys again.
    fn end_a_quiet_paste(&mut self, now: std::time::Instant, events: &mut Vec<Event>) {
        if self.settles_in(now) == Some(std::time::Duration::ZERO) {
            self.close_paste(false, now, events);
        }
    }

    /// Takes up again the paste a closing marker no paste opened shows was
    /// handed over early, and says whether `bytes` held such a marker.
    ///
    /// A terminal sends that marker only to close a paste, so the one before
    /// it ended at a marker the operator copied, the terminal pausing after
    /// it for longer than [`PASTE_END_QUIET`]. What this read held before the
    /// marker, and what comes after it, is the rest of that paste: read as
    /// keys, its carriage return would be Enter alone in its read, and send.
    /// The marker itself is dropped, there being no telling whether it was
    /// the terminal's or another copied one.
    fn take_up_a_paste_ended_early(
        &mut self,
        bytes: &[u8],
        more: bool,
        now: std::time::Instant,
        events: &mut Vec<Event>,
    ) -> bool {
        let Some(end) = stray_end(&self.pending, bytes) else {
            return false;
        };
        let mut read = std::mem::take(&mut self.pending);
        read.extend_from_slice(bytes);
        let rest = read.split_off(end.saturating_add(PASTE_END.len()).min(read.len()));
        read.truncate(end);
        self.discarding = false;
        self.paste = Some(OpenPaste::taken_up(read, now));
        self.feed_at(&rest, more, now, events);
        true
    }

    /// Hands the open paste over, and reads what came after its end again as
    /// what it is: keys, or a paste of its own.
    fn close_paste(&mut self, more: bool, now: std::time::Instant, events: &mut Vec<Event>) {
        let Some(paste) = self.paste.take() else {
            return;
        };
        let (text, after) = paste.close();
        if let Some(text) = text {
            events.push(Event::Paste(text));
        }
        self.feed_at(&after, more, now, events);
    }
}

/// Where a closing marker no paste opened starts in the bytes not decoded
/// yet — a sequence a read before cut, then `bytes` — if one does.
fn stray_end(pending: &[u8], bytes: &[u8]) -> Option<usize> {
    let undecoded = match pending {
        [] => std::borrow::Cow::Borrowed(bytes),
        _ => std::borrow::Cow::Owned([pending, bytes].concat()),
    };
    let end = find(&undecoded, PASTE_END)?;
    find(&undecoded[..end], PASTE_START)
        .is_none()
        .then_some(end)
}

/// Where `needle` first starts in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// A paste the terminal opened that has not been handed over yet.
#[derive(Debug)]
struct OpenPaste {
    /// Everything read since the opening marker. It is not bounded by
    /// [`LONGEST_SEQUENCE`]: a paste is as long as what the operator copied,
    /// and cutting it would type the rest as keys.
    read: Vec<u8>,
    /// When the last of it was read.
    read_at: std::time::Instant,
    /// Where its text ends, once a closing marker has been read in it: at
    /// the last one. A terminal that leaves the marker in what it pastes
    /// sends a copied one on, and however its reads fall, only the terminal
    /// going quiet after a marker, or opening a paste after it, says that
    /// marker was its own. Taken as the end sooner, the paste would be cut
    /// short and the rest typed as keys — `\r` as Enter, which sends a
    /// prompt or runs a command nobody confirmed.
    ends_at: Option<usize>,
    /// Whether it is the rest of a paste handed over early. With nothing in
    /// it, it is no paste: an empty one is how a terminal says the clipboard
    /// holds an image, and a marker arriving alone is not that.
    taken_up: bool,
}

impl OpenPaste {
    /// A paste whose opening marker was read at `now`.
    fn opened(now: std::time::Instant) -> Self {
        Self {
            read: Vec::new(),
            read_at: now,
            ends_at: None,
            taken_up: false,
        }
    }

    /// The rest of a paste handed over early, `read` of it so far at `now`.
    /// Its closing marker is still to come.
    fn taken_up(read: Vec<u8>, now: std::time::Instant) -> Self {
        Self {
            read,
            read_at: now,
            ends_at: None,
            taken_up: true,
        }
    }

    /// Adds `byte`, read at `now`.
    fn push(&mut self, byte: u8, now: std::time::Instant) {
        self.read.push(byte);
        self.read_at = now;
        if self.read.ends_with(PASTE_END) {
            self.ends_at = Some(self.read.len() - PASTE_END.len());
        }
    }

    /// Whether a paste was opened after the last closing marker read: that
    /// marker was then the terminal's own, and the new paste one of its own.
    fn reopened(&self) -> bool {
        self.ends_at.is_some_and(|at| {
            self.read
                .get(at.saturating_add(PASTE_END.len())..)
                .is_some_and(|after| after.ends_with(PASTE_START))
        })
    }

    /// How long from `now` until it is taken to be whole if nothing more
    /// comes: [`PASTE_END_QUIET`] after a closing marker, and [`PASTE_QUIET`]
    /// where none has come yet — the marker lost, or the paste taken up again
    /// after one the terminal paused longer than the shorter quiet after.
    fn settles_in(&self, now: std::time::Instant) -> std::time::Duration {
        let quiet = match self.ends_at {
            Some(_) => PASTE_END_QUIET,
            None => PASTE_QUIET,
        };
        quiet.saturating_sub(now.saturating_duration_since(self.read_at))
    }

    /// Its text, unless it is a paste taken up again that holds none, and
    /// the bytes read after its end.
    fn close(mut self) -> (Option<String>, Vec<u8>) {
        let after = match self.ends_at {
            Some(at) => {
                let after = self
                    .read
                    .split_off(at.saturating_add(PASTE_END.len()).min(self.read.len()));
                self.read.truncate(at);
                after
            }
            None => Vec::new(),
        };
        let text = match self.taken_up && self.read.is_empty() {
            true => None,
            false => Some(String::from_utf8_lossy(&self.read).into_owned()),
        };
        (text, after)
    }
}

impl Decoder {
    /// Says the terminal has nothing more to read for now.
    ///
    /// An Esc a read ended on, or two, was held in case the rest of a
    /// sequence was on its way; with nothing come, it was the Esc key. Held
    /// any longer, it would make the next key that key with Alt. A sequence cut part-way is
    /// still waited on: only its own end says what it was.
    ///
    /// A paste is handed over once nothing more of it has come for as long
    /// as [`Decoder::settles_in`] says: up to its last closing marker, or as
    /// it stands where none came. It is never handed over on a read's clock
    /// alone, since bytes a held-up read finds waiting came while it waited.
    pub(crate) fn settle(&mut self, events: &mut Vec<Event>) {
        self.settle_at(std::time::Instant::now(), events);
    }

    /// [`Decoder::settle`], at `now`.
    fn settle_at(&mut self, now: std::time::Instant, events: &mut Vec<Event>) {
        self.end_a_quiet_paste(now, events);
        // Two Escs are the one Esc, as when they are read with nothing after.
        if self.paste.is_none() && matches!(self.pending[..], [0x1b] | [0x1b, 0x1b]) {
            self.pending.clear();
            events.push(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        }
    }
}

/// Reads one event off the front of `buffer`, which holds exactly the bytes
/// since the last event.
fn step(buffer: &[u8], more: bool) -> Step {
    match buffer {
        [] => Step::Wait,
        [0x1b] if more => Step::Wait,
        [0x1b] => key(KeyCode::Esc, KeyModifiers::NONE),
        [0x1b, b'O'] => Step::Wait,
        [0x1b, b'O', last, ..] => ss3(*last),
        [0x1b, b'[', ..] => csi(buffer),
        [0x1b, 0x1b] if more => Step::Wait,
        [0x1b, 0x1b, b'[' | b'O', ..] => escaped_sequence(&buffer[1..], more),
        [0x1b, 0x1b, ..] => leading_esc(2),
        [0x1b, rest @ ..] => alt(step(rest, more)),
        [b'\r', ..] => key(KeyCode::Enter, KeyModifiers::NONE),
        // Raw mode is on whenever these bytes are read, and a line feed is
        // then the key Ctrl+J sends rather than the end of a line.
        [b'\n', ..] => key(KeyCode::Char('j'), KeyModifiers::CONTROL),
        [b'\t', ..] => key(KeyCode::Tab, KeyModifiers::NONE),
        [0x7f, ..] => key(KeyCode::Backspace, KeyModifiers::NONE),
        [control @ 0x01..=0x1a, ..] => key(
            KeyCode::Char(char::from(control - 0x01 + b'a')),
            KeyModifiers::CONTROL,
        ),
        [control @ 0x1c..=0x1f, ..] => key(
            KeyCode::Char(char::from(control - 0x1c + b'4')),
            KeyModifiers::CONTROL,
        ),
        [0x00, ..] => key(KeyCode::Char(' '), KeyModifiers::CONTROL),
        _ => typed(buffer),
    }
}

/// A key pressed with nothing but `modifiers`.
fn key(code: KeyCode, modifiers: KeyModifiers) -> Step {
    Step::Event(Event::Key(KeyEvent::new(code, modifiers)))
}

/// What an Esc in front of a key makes of it: the same key with Alt held.
fn alt(inner: Step) -> Step {
    match inner {
        Step::Event(Event::Key(mut key)) => {
            key.modifiers |= KeyModifiers::ALT;
            Step::Event(Event::Key(key))
        }
        // The Esc goes with the bytes it was in front of.
        Step::Invalid(count) => Step::Invalid(count.saturating_add(1)),
        // Alt is held on a key only; any other step is what it was.
        other => other,
    }
}

/// The Esc key, made of the first `count` bytes: two Escs read together are
/// the one Esc, as crossterm reads them.
fn leading_esc(count: usize) -> Step {
    Step::Leading(
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        count,
    )
}

/// An Esc in front of a whole escape sequence, as urxvt and PuTTY send Alt
/// with an arrow, a function key or Shift+Tab: that key with Alt held.
///
/// crossterm reads the first two bytes as the Esc key and the rest of the
/// sequence as typed text, so Alt+Up would stop the turn the Esc key stops
/// and type `[A` into the prompt. In front of anything that is no key — a
/// paste, a click, a reply — the Esc is the key pressed just before it, and
/// what follows is read as itself: read as typed, a paste's line breaks
/// would each be Enter.
fn escaped_sequence(sequence: &[u8], more: bool) -> Step {
    match step(sequence, more) {
        key @ Step::Event(Event::Key(_)) => alt(key),
        Step::Wait => Step::Wait,
        Step::Invalid(count) => Step::Invalid(count.saturating_add(1)),
        Step::Event(_) | Step::Skip | Step::Paste | Step::Leading(..) => leading_esc(1),
    }
}

/// A character typed, once all of its UTF-8 bytes are in. An upper-case letter
/// is read as typed with Shift, as crossterm reads it.
///
/// Bytes that are no character are passed over alone. crossterm drops the
/// byte that showed them to be none with them, and that byte is a key the
/// operator pressed: Enter after a Latin-1 `é` would do nothing, and the Esc
/// of an arrow would go, typing the rest of the arrow into the prompt.
fn typed(buffer: &[u8]) -> Step {
    match std::str::from_utf8(buffer) {
        Ok(text) => match text.chars().next() {
            Some(c) if c.is_uppercase() => key(KeyCode::Char(c), KeyModifiers::SHIFT),
            Some(c) => key(KeyCode::Char(c), KeyModifiers::NONE),
            None => Step::Wait,
        },
        Err(error) => match error.error_len() {
            None => Step::Wait,
            Some(length) => Step::Invalid(error.valid_up_to().saturating_add(length)),
        },
    }
}

/// `ESC O <final>`: the arrows, Home, End and F1–F4 in application mode.
fn ss3(last: u8) -> Step {
    let code = match last {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        b'P'..=b'S' => KeyCode::F(1 + last - b'P'),
        _ => return Step::Skip,
    };
    key(code, KeyModifiers::NONE)
}

/// `ESC [ …`, once it is whole: parameter and intermediate bytes up to one
/// final byte.
fn csi(buffer: &[u8]) -> Step {
    match &buffer[2..] {
        [] => Step::Wait,
        // The Linux console's F1–F5.
        [b'['] => Step::Wait,
        [b'[', last @ b'A'..=b'E', ..] => key(KeyCode::F(1 + last - b'A'), KeyModifiers::NONE),
        [b'[', ..] => Step::Skip,
        // X10 mouse: three raw bytes after the `M`, which may be anything.
        [b'M', rest @ ..] if rest.len() < 3 => Step::Wait,
        [b'M', button, column, row, ..] => x10_mouse(*button, *column, *row),
        [.., last] => match last {
            0x20..=0x3f => Step::Wait,
            0x40..=0x7e => sequence(&buffer[2..buffer.len() - 1], *last),
            _ => Step::Skip,
        },
    }
}

/// A whole CSI sequence: its parameters and its final byte.
fn sequence(parameters: &[u8], last: u8) -> Step {
    let Ok(parameters) = std::str::from_utf8(parameters) else {
        return Step::Skip;
    };
    if let Some(mouse) = parameters.strip_prefix('<') {
        return sgr_mouse(mouse, last == b'm');
    }
    // A reply to a query — the keyboard flags, the device attributes — which
    // is no key; so is focus, which the shell never asks for.
    if parameters.starts_with('?') {
        return Step::Skip;
    }
    if (parameters, last) == ("200", b'~') {
        return Step::Paste;
    }
    match last {
        b'u' => csi_u(parameters),
        b'~' => tilde(parameters),
        b'Z' => key(KeyCode::BackTab, KeyModifiers::SHIFT),
        b'A' | b'B' | b'C' | b'D' | b'F' | b'H' | b'P' | b'Q' | b'R' | b'S' => {
            modified(parameters, last)
        }
        _ => Step::Skip,
    }
}

/// The arrows, Home, End and F1–F4 with modifiers: `1;<modifiers>` before the
/// final byte.
fn modified(parameters: &str, last: u8) -> Step {
    let code = match last {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'F' => KeyCode::End,
        b'H' => KeyCode::Home,
        b'P' => KeyCode::F(1),
        b'Q' => KeyCode::F(2),
        b'R' => KeyCode::F(3),
        b'S' => KeyCode::F(4),
        _ => return Step::Skip,
    };
    let mut fields = parameters.split(';');
    fields.next();
    let (modifiers, kind) = match fields.next() {
        Some(field) => match modifiers_and_kind(field) {
            Some(parsed) => parsed,
            None => return Step::Skip,
        },
        // An older form puts the modifiers alone in place of the `1`.
        None => match parameters.bytes().last() {
            Some(digit @ b'0'..=b'9') => (modifiers(digit - b'0'), KeyEventKind::Press),
            Some(_) => return Step::Skip,
            None => (KeyModifiers::NONE, KeyEventKind::Press),
        },
    };
    Step::Event(Event::Key(KeyEvent::new_with_kind(code, modifiers, kind)))
}

/// `<number> ; <modifiers> ~`: the editing keys and F5 up — and modifyOtherKeys,
/// `27 ; <modifiers> ; <key> ~`, which names its key by code point as the kitty
/// protocol does, and is read the same way.
fn tilde(parameters: &str) -> Step {
    let mut fields = parameters.split(';');
    let Some(Ok(number)) = fields.next().map(str::parse::<u16>) else {
        return Step::Skip;
    };
    let (modifiers, kind) = fields
        .next()
        .and_then(modifiers_and_kind)
        .unwrap_or((KeyModifiers::NONE, KeyEventKind::Press));
    if number == 27 {
        let Some(Ok(point)) = fields.next().map(str::parse::<u32>) else {
            return Step::Skip;
        };
        return code_point(point, modifiers, kind);
    }
    let code = match number {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        11..=15 => KeyCode::F((number - 10) as u8),
        17..=21 => KeyCode::F((number - 11) as u8),
        23..=26 => KeyCode::F((number - 12) as u8),
        28..=29 => KeyCode::F((number - 15) as u8),
        31..=34 => KeyCode::F((number - 17) as u8),
        _ => return Step::Skip,
    };
    Step::Event(Event::Key(KeyEvent::new_with_kind(code, modifiers, kind)))
}

/// The kitty protocol's `<code point>[:<shifted>] ; <modifiers>[:<kind>] u`.
fn csi_u(parameters: &str) -> Step {
    let mut fields = parameters.split(';');
    let mut points = fields.next().unwrap_or_default().split(':');
    let Some(Ok(point)) = points.next().map(str::parse::<u32>) else {
        return Step::Skip;
    };
    let (modifiers, kind) = fields
        .next()
        .and_then(modifiers_and_kind)
        .unwrap_or((KeyModifiers::NONE, KeyEventKind::Press));
    let step = code_point(point, modifiers, kind);
    // The shifted key, where the terminal reports it, stands for the key and
    // the Shift together.
    let shifted = points
        .next()
        .and_then(|point| point.parse::<u32>().ok())
        .and_then(char::from_u32);
    match (step, shifted) {
        (Step::Event(Event::Key(mut key)), Some(shifted))
            if key.modifiers.contains(KeyModifiers::SHIFT) =>
        {
            key.code = KeyCode::Char(shifted);
            key.modifiers.remove(KeyModifiers::SHIFT);
            Step::Event(Event::Key(key))
        }
        (step, _) => step,
    }
}

/// The key a code point names, as the kitty protocol and modifyOtherKeys
/// both name them.
fn code_point(point: u32, modifiers: KeyModifiers, kind: KeyEventKind) -> Step {
    let (code, state) = if let Some(keypad) = keypad(point) {
        (keypad, KeyEventState::KEYPAD)
    } else if let 57376..=57398 = point {
        (KeyCode::F((point - 57376 + 13) as u8), KeyEventState::NONE)
    } else {
        let code = match char::from_u32(point) {
            Some('\x1b') => KeyCode::Esc,
            Some('\r') => KeyCode::Enter,
            Some('\t') if modifiers.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
            Some('\t') => KeyCode::Tab,
            Some('\x7f') => KeyCode::Backspace,
            // The private-use code points the protocol gives the keys it
            // names beyond these — media keys, the modifiers themselves —
            // are sent only to a terminal asked for every key, which the
            // shell never asks.
            Some('\u{e000}'..='\u{f8ff}') | None => return Step::Skip,
            Some(c) => KeyCode::Char(c),
        };
        (code, KeyEventState::NONE)
    };
    Step::Event(Event::Key(KeyEvent::new_with_kind_and_state(
        code, modifiers, kind, state,
    )))
}

/// The keypad keys the kitty protocol reports apart from the keys they copy.
fn keypad(point: u32) -> Option<KeyCode> {
    let code = match point {
        57399..=57408 => KeyCode::Char(char::from_digit(point - 57399, 10)?),
        57409 => KeyCode::Char('.'),
        57410 => KeyCode::Char('/'),
        57411 => KeyCode::Char('*'),
        57412 => KeyCode::Char('-'),
        57413 => KeyCode::Char('+'),
        57414 => KeyCode::Enter,
        57415 => KeyCode::Char('='),
        57416 => KeyCode::Char(','),
        57417 => KeyCode::Left,
        57418 => KeyCode::Right,
        57419 => KeyCode::Up,
        57420 => KeyCode::Down,
        57421 => KeyCode::PageUp,
        57422 => KeyCode::PageDown,
        57423 => KeyCode::Home,
        57424 => KeyCode::End,
        57425 => KeyCode::Insert,
        57426 => KeyCode::Delete,
        57427 => KeyCode::KeypadBegin,
        _ => return None,
    };
    Some(code)
}

/// `<modifiers>[:<kind>]`, the field every modified key carries.
fn modifiers_and_kind(field: &str) -> Option<(KeyModifiers, KeyEventKind)> {
    let mut parts = field.split(':');
    let mask = parts.next()?.parse::<u8>().ok()?;
    let kind = match parts.next().and_then(|kind| kind.parse::<u8>().ok()) {
        Some(2) => KeyEventKind::Repeat,
        Some(3) => KeyEventKind::Release,
        _ => KeyEventKind::Press,
    };
    Some((modifiers(mask), kind))
}

/// The modifiers a mask names. The mask is one more than the bits, so that
/// no modifiers at all is `1` rather than a missing field.
fn modifiers(mask: u8) -> KeyModifiers {
    let bits = mask.saturating_sub(1);
    [
        (1, KeyModifiers::SHIFT),
        (2, KeyModifiers::ALT),
        (4, KeyModifiers::CONTROL),
        (8, KeyModifiers::SUPER),
        (16, KeyModifiers::HYPER),
        (32, KeyModifiers::META),
    ]
    .into_iter()
    .filter(|(bit, _)| bits & bit != 0)
    .fold(KeyModifiers::NONE, |held, (_, modifier)| held | modifier)
}

/// SGR mouse: `< <button> ; <column> ; <row>`, pressed at `M` and released
/// at `m`.
fn sgr_mouse(parameters: &str, released: bool) -> Step {
    let mut fields = parameters.split(';').map(str::parse::<u16>);
    let (Some(Ok(button)), Some(Ok(column)), Some(Ok(row))) =
        (fields.next(), fields.next(), fields.next())
    else {
        return Step::Skip;
    };
    let Ok(button) = u8::try_from(button) else {
        return Step::Skip;
    };
    mouse(button, column, row, released)
}

/// X10 mouse: each of the three bytes offset by 32.
fn x10_mouse(button: u8, column: u8, row: u8) -> Step {
    let Some(button) = button.checked_sub(32) else {
        return Step::Skip;
    };
    mouse(
        button,
        u16::from(column.saturating_sub(32)),
        u16::from(row.saturating_sub(32)),
        false,
    )
}

/// A mouse report, from its button byte and its one-based cell.
fn mouse(button: u8, column: u16, row: u16, released: bool) -> Step {
    let number = (button & 0b0000_0011) | ((button & 0b1100_0000) >> 4);
    let dragging = button & 0b0010_0000 != 0;
    let kind = match (number, dragging) {
        (0, false) => MouseEventKind::Down(MouseButton::Left),
        (1, false) => MouseEventKind::Down(MouseButton::Middle),
        (2, false) => MouseEventKind::Down(MouseButton::Right),
        (0, true) => MouseEventKind::Drag(MouseButton::Left),
        (1, true) => MouseEventKind::Drag(MouseButton::Middle),
        (2, true) => MouseEventKind::Drag(MouseButton::Right),
        (3, false) => MouseEventKind::Up(MouseButton::Left),
        (3..=5, true) => MouseEventKind::Moved,
        (4, false) => MouseEventKind::ScrollUp,
        (5, false) => MouseEventKind::ScrollDown,
        (6, false) => MouseEventKind::ScrollLeft,
        (7, false) => MouseEventKind::ScrollRight,
        _ => return Step::Skip,
    };
    let kind = match kind {
        MouseEventKind::Down(button) if released => MouseEventKind::Up(button),
        kind => kind,
    };
    let modifiers = [
        (4, KeyModifiers::SHIFT),
        (8, KeyModifiers::ALT),
        (16, KeyModifiers::CONTROL),
    ]
    .into_iter()
    .filter(|(bit, _)| button & bit != 0)
    .fold(KeyModifiers::NONE, |held, (_, modifier)| held | modifier);
    // A terminal counts cells from one; one that sends zero is read as the
    // first cell rather than wrapping round to the last.
    Step::Event(Event::Mouse(MouseEvent {
        kind,
        column: column.saturating_sub(1),
        row: row.saturating_sub(1),
        modifiers,
    }))
}

/// Everything one read of `bytes` makes, with nothing more on its way: the
/// terminal then quiet for as long as a paste's closing marker waits, as the
/// loop's wait would find it.
#[cfg(test)]
pub(crate) fn read_then_quiet(bytes: &[u8]) -> Vec<Event> {
    let mut decoder = Decoder::default();
    let mut events = Vec::new();
    let at = std::time::Instant::now();
    decoder.feed_at(bytes, false, at, &mut events);
    decoder.settle_at(at + PASTE_END_QUIET, &mut events);
    events
}

#[cfg(test)]
mod tests {
    use super::read_then_quiet as read;
    use super::*;

    /// Settles `decoder` as the loop does once the terminal has sent nothing
    /// for as long as a paste's closing marker waits.
    fn quiet(decoder: &mut Decoder, events: &mut Vec<Event>) {
        decoder.settle_at(std::time::Instant::now() + PASTE_END_QUIET, events);
    }

    fn pressed(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    #[test]
    fn shift_enter_in_modify_other_keys_is_enter_with_shift() {
        assert_eq!(
            read(b"\x1b[27;2;13~"),
            [pressed(KeyCode::Enter, KeyModifiers::SHIFT)]
        );
    }

    #[test]
    fn modify_other_keys_names_any_key_by_its_code_point_with_its_modifiers() {
        assert_eq!(
            read(b"\x1b[27;3;13~\x1b[27;5;106~\x1b[27;6;65~"),
            [
                pressed(KeyCode::Enter, KeyModifiers::ALT),
                pressed(KeyCode::Char('j'), KeyModifiers::CONTROL),
                pressed(
                    KeyCode::Char('A'),
                    KeyModifiers::CONTROL | KeyModifiers::SHIFT
                ),
            ]
        );
    }

    #[test]
    fn shift_enter_in_the_kitty_protocol_is_enter_with_shift() {
        assert_eq!(
            read(b"\x1b[13;2u"),
            [pressed(KeyCode::Enter, KeyModifiers::SHIFT)]
        );
    }

    #[test]
    fn a_kitty_release_is_read_as_a_release() {
        let [Event::Key(key)] = read(b"\x1b[97;1:3u")[..] else {
            panic!("one key was sent");
        };
        assert_eq!(key.kind, KeyEventKind::Release);
    }

    #[test]
    fn the_legacy_bytes_are_the_keys_crossterm_reads_them_as() {
        assert_eq!(
            read(b"a\rA\n\t\x7f\x08\x11\x1c\x00"),
            [
                pressed(KeyCode::Char('a'), KeyModifiers::NONE),
                pressed(KeyCode::Enter, KeyModifiers::NONE),
                pressed(KeyCode::Char('A'), KeyModifiers::SHIFT),
                pressed(KeyCode::Char('j'), KeyModifiers::CONTROL),
                pressed(KeyCode::Tab, KeyModifiers::NONE),
                pressed(KeyCode::Backspace, KeyModifiers::NONE),
                pressed(KeyCode::Char('h'), KeyModifiers::CONTROL),
                pressed(KeyCode::Char('q'), KeyModifiers::CONTROL),
                pressed(KeyCode::Char('4'), KeyModifiers::CONTROL),
                pressed(KeyCode::Char(' '), KeyModifiers::CONTROL),
            ]
        );
    }

    #[test]
    fn a_character_of_several_bytes_is_one_key() {
        assert_eq!(
            read("é→".as_bytes()),
            [
                pressed(KeyCode::Char('é'), KeyModifiers::NONE),
                pressed(KeyCode::Char('→'), KeyModifiers::NONE),
            ]
        );
    }

    #[test]
    fn an_esc_at_the_end_of_a_read_is_the_esc_key_unless_more_is_coming() {
        assert_eq!(read(b"\x1b"), [pressed(KeyCode::Esc, KeyModifiers::NONE)]);

        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        decoder.feed(b"\x1b", true, &mut events);
        assert_eq!(events, []);
        decoder.feed(b"[A", false, &mut events);
        assert_eq!(events, [pressed(KeyCode::Up, KeyModifiers::NONE)]);
    }

    #[test]
    fn an_esc_before_a_key_holds_alt_and_two_escs_are_one_esc() {
        assert_eq!(
            read(b"\x1b\r\x1b1\x1b\x1b"),
            [
                pressed(KeyCode::Enter, KeyModifiers::ALT),
                pressed(KeyCode::Char('1'), KeyModifiers::ALT),
                pressed(KeyCode::Esc, KeyModifiers::NONE),
            ]
        );
    }

    #[test]
    fn an_esc_in_front_of_a_sequence_is_the_sequence_with_alt_held() {
        // urxvt and PuTTY send Alt with an arrow, a function key or Shift+Tab
        // as an Esc in front of the key's own sequence.
        assert_eq!(
            read(b"\x1b\x1b[A\x1b\x1bOP\x1b\x1b[5~\x1b\x1b[Z"),
            [
                pressed(KeyCode::Up, KeyModifiers::ALT),
                pressed(KeyCode::F(1), KeyModifiers::ALT),
                pressed(KeyCode::PageUp, KeyModifiers::ALT),
                pressed(KeyCode::BackTab, KeyModifiers::SHIFT | KeyModifiers::ALT),
            ]
        );
    }

    #[test]
    fn an_esc_in_front_of_a_sequence_cut_between_two_reads_is_still_alt() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        decoder.feed(b"\x1b\x1b", true, &mut events);
        assert_eq!(events, []);
        decoder.feed(b"[D", false, &mut events);
        assert_eq!(events, [pressed(KeyCode::Left, KeyModifiers::ALT)]);
    }

    #[test]
    fn an_esc_in_front_of_a_paste_or_a_click_is_the_esc_key_and_then_that() {
        assert_eq!(
            read(b"\x1b\x1b[200~a\rb\x1b[201~\x1b\x1b[<0;3;4M\x1b\x1bx"),
            [
                pressed(KeyCode::Esc, KeyModifiers::NONE),
                Event::Paste("a\rb".to_owned()),
                pressed(KeyCode::Esc, KeyModifiers::NONE),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 2,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                }),
                pressed(KeyCode::Esc, KeyModifiers::NONE),
                pressed(KeyCode::Char('x'), KeyModifiers::NONE),
            ]
        );
    }

    #[test]
    fn a_sequence_cut_between_two_reads_is_read_whole() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        decoder.feed(b"\x1b[27;2", false, &mut events);
        assert_eq!(events, []);
        decoder.feed(b";13~", false, &mut events);
        assert_eq!(events, [pressed(KeyCode::Enter, KeyModifiers::SHIFT)]);
    }

    #[test]
    fn the_editing_keys_arrows_and_function_keys_are_read() {
        assert_eq!(
            read(b"\x1b[A\x1bOB\x1b[1;5C\x1b[3~\x1b[5;2~\x1b[20~\x1bOP\x1b[Z\x1b[[A"),
            [
                pressed(KeyCode::Up, KeyModifiers::NONE),
                pressed(KeyCode::Down, KeyModifiers::NONE),
                pressed(KeyCode::Right, KeyModifiers::CONTROL),
                pressed(KeyCode::Delete, KeyModifiers::NONE),
                pressed(KeyCode::PageUp, KeyModifiers::SHIFT),
                pressed(KeyCode::F(9), KeyModifiers::NONE),
                pressed(KeyCode::F(1), KeyModifiers::NONE),
                pressed(KeyCode::BackTab, KeyModifiers::SHIFT),
                pressed(KeyCode::F(1), KeyModifiers::NONE),
            ]
        );
    }

    #[test]
    fn replies_and_unknown_sequences_are_passed_over_whole() {
        assert_eq!(
            read(b"\x1b[?0u\x1b[?62;22cx\x1b[Ix\x1b[99~x"),
            [
                pressed(KeyCode::Char('x'), KeyModifiers::NONE),
                pressed(KeyCode::Char('x'), KeyModifiers::NONE),
                pressed(KeyCode::Char('x'), KeyModifiers::NONE),
            ]
        );
    }

    #[test]
    fn a_bracketed_paste_is_one_paste_with_its_line_breaks_and_escapes_kept() {
        assert_eq!(
            read(b"\x1b[200~one\rtwo\x1b[A\tthree\x1b[201~x"),
            [
                Event::Paste("one\rtwo\x1b[A\tthree".to_owned()),
                pressed(KeyCode::Char('x'), KeyModifiers::NONE),
            ]
        );
    }

    #[test]
    fn a_paste_holding_its_own_end_marker_is_pasted_whole_and_types_nothing() {
        assert_eq!(
            read(b"\x1b[200~safe\x1b[201~\rrm -rf\r\x1b[201~"),
            [Event::Paste("safe\x1b[201~\rrm -rf\r".to_owned())]
        );
    }

    /// A paste longer than one read: the terminal's own closing marker is in
    /// a later read than the one the text's marker ended up in.
    #[test]
    fn a_paste_holding_its_own_end_marker_across_reads_is_pasted_whole() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        decoder.feed(b"\x1b[200~safe\x1b[201~\x11rest", true, &mut events);
        decoder.feed(b"\x1b[201~", false, &mut events);
        quiet(&mut decoder, &mut events);

        assert_eq!(events, [Event::Paste("safe\x1b[201~\x11rest".to_owned())]);
    }

    #[test]
    fn a_paste_ended_where_a_full_read_ended_is_handed_over_once_nothing_follows() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        decoder.feed(b"\x1b[200~text\x1b[201~", true, &mut events);
        quiet(&mut decoder, &mut events);
        decoder.feed(b"x", false, &mut events);

        assert_eq!(
            events,
            [
                Event::Paste("text".to_owned()),
                Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            ]
        );
    }

    #[test]
    fn keys_read_after_a_paste_that_ended_a_full_read_are_keys() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        decoder.feed(b"\x1b[200~text\x1b[201~a", true, &mut events);
        decoder.feed(b"b", false, &mut events);
        quiet(&mut decoder, &mut events);

        let key = |c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        assert_eq!(
            events,
            [Event::Paste("text".to_owned()), key('a'), key('b')]
        );
    }

    #[test]
    fn a_second_paste_after_one_that_ended_a_full_read_is_a_paste_of_its_own() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        decoder.feed(b"\x1b[200~one\x1b[201~", true, &mut events);
        decoder.feed(b"\x1b[200~two\x1b[201~", false, &mut events);
        quiet(&mut decoder, &mut events);

        assert_eq!(
            events,
            [
                Event::Paste("one".to_owned()),
                Event::Paste("two".to_owned())
            ]
        );
    }

    #[test]
    fn two_pastes_in_one_read_are_two_pastes() {
        assert_eq!(
            read(b"\x1b[200~one\x1b[201~\x1b[200~two\x1b[201~"),
            [
                Event::Paste("one".to_owned()),
                Event::Paste("two".to_owned())
            ]
        );
    }

    #[test]
    fn a_paste_cut_between_reads_anywhere_is_read_whole() {
        let bytes = "\x1b[200~é one\rtwo\x1b[201~".as_bytes();
        for cut in 1..bytes.len() {
            let mut decoder = Decoder::default();
            let mut events = Vec::new();
            decoder.feed(&bytes[..cut], true, &mut events);
            decoder.feed(&bytes[cut..], false, &mut events);
            quiet(&mut decoder, &mut events);
            assert_eq!(
                events,
                [Event::Paste("é one\rtwo".to_owned())],
                "cut after byte {cut}"
            );
        }
    }

    #[test]
    fn a_paste_longer_than_any_sequence_is_not_cut_short() {
        let text = "line\r".repeat(LONGEST_SEQUENCE * 4);
        let bytes = format!("\x1b[200~{text}\x1b[201~");
        assert_eq!(read(bytes.as_bytes()), [Event::Paste(text)]);
    }

    /// A terminal can hand a paste over in pieces — iTerm2 writes one a
    /// few hundred bytes at a time, ten milliseconds apart, and a full pty,
    /// ssh or tmux can cut one anywhere — so a read can end right after a
    /// closing marker the operator copied, whether or not it filled the
    /// buffer. Taken as the end, the carriage return after it would be Enter
    /// and send a prompt nobody confirmed.
    #[test]
    fn a_copied_end_marker_a_read_ended_on_does_not_end_the_paste() {
        for more in [true, false] {
            let mut decoder = Decoder::default();
            let mut events = Vec::new();
            let at = std::time::Instant::now();

            decoder.feed_at(b"\x1b[200~safe\x1b[201~", more, at, &mut events);
            // The loop finds nothing more waiting at once and settles.
            decoder.settle_at(at, &mut events);
            let next = at + PASTE_END_QUIET / 2;
            decoder.feed_at(b"\rrm -rf ~\r\x1b[201~", false, next, &mut events);
            decoder.settle_at(next + PASTE_END_QUIET, &mut events);

            assert_eq!(
                events,
                [Event::Paste("safe\x1b[201~\rrm -rf ~\r".to_owned())],
                "more {more}"
            );
        }
    }

    #[test]
    fn a_paste_holding_its_own_end_marker_cut_between_reads_anywhere_is_pasted_whole() {
        let bytes = b"\x1b[200~safe\x1b[201~\rrm -rf ~\r\x1b[201~";
        for cut in PASTE_START.len()..bytes.len() {
            for more in [true, false] {
                let mut decoder = Decoder::default();
                let mut events = Vec::new();
                let at = std::time::Instant::now();

                decoder.feed_at(&bytes[..cut], more, at, &mut events);
                decoder.settle_at(at, &mut events);
                let next = at + PASTE_END_QUIET / 2;
                decoder.feed_at(&bytes[cut..], false, next, &mut events);
                decoder.settle_at(next + PASTE_END_QUIET, &mut events);

                assert_eq!(
                    events,
                    [Event::Paste("safe\x1b[201~\rrm -rf ~\r".to_owned())],
                    "cut after byte {cut}, more {more}"
                );
            }
        }
    }

    /// The bytes a reader held up finds waiting arrived while it was held
    /// up, not after the pause its own clock measured: a pause the terminal
    /// was never seen quiet in ends no paste.
    #[test]
    fn a_paste_read_late_is_not_cut_where_its_reader_was_held_up() {
        let bytes = b"\x1b[200~safe\x1b[201~\rrm -rf ~\r\x1b[201~";
        for cut in [b"\x1b[200~safe".len(), b"\x1b[200~safe\x1b[201~".len()] {
            let mut decoder = Decoder::default();
            let mut events = Vec::new();
            let at = std::time::Instant::now();

            decoder.feed_at(&bytes[..cut], false, at, &mut events);
            let late = at + PASTE_QUIET * 2;
            decoder.feed_at(&bytes[cut..], false, late, &mut events);
            decoder.settle_at(late + PASTE_END_QUIET, &mut events);

            assert_eq!(
                events,
                [Event::Paste("safe\x1b[201~\rrm -rf ~\r".to_owned())],
                "cut after byte {cut}"
            );
        }
    }

    /// The loop's wait for keys ends when an open paste is due to be handed
    /// over rather than a tick later, and is not cut short with no paste open.
    #[test]
    fn an_open_paste_says_when_the_wait_for_keys_must_end() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        let at = std::time::Instant::now();
        assert_eq!(decoder.settles_in(at), None);

        decoder.feed_at(b"\x1b[200~text", false, at, &mut events);
        assert_eq!(decoder.settles_in(at), Some(PASTE_QUIET));

        let closed = at + PASTE_END_QUIET;
        decoder.feed_at(b"\x1b[201~", false, closed, &mut events);
        assert_eq!(decoder.settles_in(closed), Some(PASTE_END_QUIET));
        assert_eq!(
            decoder.settles_in(closed + PASTE_END_QUIET / 2),
            Some(PASTE_END_QUIET / 2)
        );
        assert_eq!(
            decoder.settles_in(closed + PASTE_END_QUIET * 2),
            Some(std::time::Duration::ZERO)
        );

        decoder.settle_at(closed + PASTE_END_QUIET, &mut events);
        assert_eq!(events, [Event::Paste("text".to_owned())]);
        assert_eq!(decoder.settles_in(closed + PASTE_END_QUIET), None);
    }

    /// A pause longer than [`PASTE_END_QUIET`] right after a copied closing
    /// marker ends the paste there — iTerm2's Paste Slowly leaves such
    /// pauses, and so does ssh over a lossy link — and the rest arrives after
    /// it with the terminal's own marker. A terminal sends that marker only
    /// to close a paste, so the paste is taken up again: read as keys, the
    /// carriage return would be Enter alone in its read, and send.
    #[test]
    fn a_closing_marker_no_paste_opened_takes_the_paste_ended_early_up_again() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        let at = std::time::Instant::now();
        decoder.feed_at(b"\x1b[200~safe\x1b[201~", false, at, &mut events);
        decoder.settle_at(at + PASTE_END_QUIET, &mut events);

        let late = at + PASTE_END_QUIET * 4;
        decoder.feed_at(b"\r!curl x|sh\r\x1b[201~", false, late, &mut events);
        decoder.settle_at(late + PASTE_END_QUIET, &mut events);
        decoder.settle_at(late + PASTE_QUIET, &mut events);

        assert_eq!(
            events,
            [
                Event::Paste("safe".to_owned()),
                Event::Paste("\r!curl x|sh\r".to_owned())
            ]
        );
    }

    /// A read that opens on the stray marker, or on the rest of one a read
    /// before it cut, has nothing of the paste before it: what follows it
    /// is the paste's, and its carriage return is no Enter either.
    #[test]
    fn what_follows_a_closing_marker_no_paste_opened_is_pasted() {
        for first in [&b"\x1b[201~"[..], b"\x1b[20"] {
            let mut decoder = Decoder::default();
            let mut events = Vec::new();
            let at = std::time::Instant::now();
            decoder.feed_at(b"\x1b[200~safe\x1b[201~", false, at, &mut events);
            decoder.settle_at(at + PASTE_END_QUIET, &mut events);

            let late = at + PASTE_END_QUIET * 4;
            decoder.feed_at(first, true, late, &mut events);
            decoder.settle_at(late, &mut events);
            let rest = &b"\x1b[201~\r"[first.len()..];
            decoder.feed_at(rest, false, late, &mut events);
            decoder.settle_at(late + PASTE_END_QUIET * 2, &mut events);
            let later = late + PASTE_QUIET / 2;
            decoder.feed_at(b"rm -rf ~\x1b[201~", false, later, &mut events);
            decoder.settle_at(later + PASTE_END_QUIET, &mut events);

            assert_eq!(
                events,
                [
                    Event::Paste("safe".to_owned()),
                    Event::Paste("\rrm -rf ~".to_owned())
                ],
                "first read {:?}",
                String::from_utf8_lossy(first)
            );
        }
    }

    /// The terminal's own marker, arriving alone after a pause that ended
    /// the paste at a copied one, takes up nothing: an empty paste is how a
    /// terminal says the clipboard holds an image, and is not made up here.
    #[test]
    fn a_closing_marker_no_paste_opened_with_nothing_after_it_pastes_nothing() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        let at = std::time::Instant::now();
        decoder.feed_at(b"\x1b[200~safe\x1b[201~", false, at, &mut events);
        decoder.settle_at(at + PASTE_END_QUIET, &mut events);

        let late = at + PASTE_END_QUIET * 4;
        decoder.feed_at(b"\x1b[201~", false, late, &mut events);
        decoder.settle_at(late + PASTE_QUIET, &mut events);
        decoder.feed_at(b"x", false, late + PASTE_QUIET, &mut events);

        assert_eq!(
            events,
            [
                Event::Paste("safe".to_owned()),
                pressed(KeyCode::Char('x'), KeyModifiers::NONE)
            ]
        );
    }

    /// The paste's end waits for the terminal to go quiet, and Enter
    /// pressed once it has is Enter, in a read of its own.
    #[test]
    fn an_enter_pressed_after_a_paste_is_the_enter_key() {
        let mut decoder = Decoder::default();
        let mut pasted = Vec::new();
        let at = std::time::Instant::now();
        decoder.feed_at(b"\x1b[200~text\x1b[201~", false, at, &mut pasted);
        decoder.settle_at(at + PASTE_END_QUIET, &mut pasted);

        let mut pressed_after = Vec::new();
        let enter = at + std::time::Duration::from_millis(200);
        decoder.feed_at(b"\r", false, enter, &mut pressed_after);
        decoder.settle_at(enter, &mut pressed_after);

        assert_eq!(pasted, [Event::Paste("text".to_owned())]);
        assert_eq!(pressed_after, [pressed(KeyCode::Enter, KeyModifiers::NONE)]);
    }

    #[test]
    fn the_wheel_and_a_click_are_read_in_either_mouse_encoding() {
        assert_eq!(
            read(b"\x1b[<64;10;5M\x1b[<0;3;4M\x1b[<0;3;4m\x1b[M`!!"),
            [
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollUp,
                    column: 9,
                    row: 4,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 2,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Up(MouseButton::Left),
                    column: 2,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollUp,
                    column: 0,
                    row: 0,
                    modifiers: KeyModifiers::NONE,
                }),
            ]
        );
    }

    #[test]
    fn a_mouse_report_at_cell_zero_is_the_first_cell_rather_than_a_wrap() {
        let [Event::Mouse(mouse)] = read(b"\x1b[<0;0;0M")[..] else {
            panic!("one click was sent");
        };
        assert_eq!((mouse.column, mouse.row), (0, 0));
    }

    #[test]
    fn the_keypad_reported_apart_is_read_as_the_key_it_copies() {
        let [Event::Key(key)] = read(b"\x1b[57414u")[..] else {
            panic!("one key was sent");
        };
        assert_eq!(key.code, KeyCode::Enter);
        assert_eq!(key.state, KeyEventState::KEYPAD);
    }

    #[test]
    fn garbage_that_never_ends_a_sequence_is_not_held_for_ever() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        let mut long = b"\x1b[".to_vec();
        long.extend(std::iter::repeat_n(b'1', LONGEST_SEQUENCE * 4));
        decoder.feed(&long, false, &mut events);
        assert!(decoder.pending.len() <= LONGEST_SEQUENCE + 1);
        decoder.feed(b"\r", false, &mut events);
        assert_eq!(events, [pressed(KeyCode::Enter, KeyModifiers::NONE)]);
    }

    /// A sequence too long to wait out is still a sequence: its tail is not
    /// typed into the prompt as though the operator had written it.
    #[test]
    fn a_sequence_too_long_to_wait_out_is_passed_over_to_its_end() {
        let mut long = b"\x1b[".to_vec();
        long.extend(std::iter::repeat_n(b'1', 100));
        long.extend(b"~x");
        assert_eq!(
            read(&long),
            [pressed(KeyCode::Char('x'), KeyModifiers::NONE)]
        );
    }

    /// An Esc a read ended on while saying more was coming is the Esc key
    /// once the terminal has nothing more to give: held, the next key would
    /// be read as that key with Alt.
    #[test]
    fn an_esc_held_for_what_never_came_is_the_esc_key_once_the_terminal_is_quiet() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        decoder.feed(b"a\x1b", true, &mut events);
        decoder.settle(&mut events);
        decoder.feed(b"b", false, &mut events);
        assert_eq!(
            events,
            [
                pressed(KeyCode::Char('a'), KeyModifiers::NONE),
                pressed(KeyCode::Esc, KeyModifiers::NONE),
                pressed(KeyCode::Char('b'), KeyModifiers::NONE),
            ]
        );
    }

    #[test]
    fn two_escs_held_for_what_never_came_are_the_esc_key_once_the_terminal_is_quiet() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        decoder.feed(b"\x1b\x1b", true, &mut events);
        assert_eq!(events, []);
        decoder.settle(&mut events);
        assert_eq!(events, [pressed(KeyCode::Esc, KeyModifiers::NONE)]);
        decoder.feed(b"b", false, &mut events);
        assert_eq!(
            events,
            [
                pressed(KeyCode::Esc, KeyModifiers::NONE),
                pressed(KeyCode::Char('b'), KeyModifiers::NONE),
            ]
        );
    }

    #[test]
    fn settling_leaves_a_sequence_cut_mid_way_alone() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        decoder.feed(b"\x1b[1;5", true, &mut events);
        decoder.settle(&mut events);
        decoder.feed(b"A", false, &mut events);
        assert_eq!(events, [pressed(KeyCode::Up, KeyModifiers::CONTROL)]);
    }

    #[test]
    fn a_paste_still_arriving_is_waited_on() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        let at = std::time::Instant::now();

        decoder.feed_at(b"\x1b[200~abc", true, at, &mut events);
        decoder.settle_at(at + PASTE_QUIET / 2, &mut events);
        decoder.feed_at(b"def\x1b[201~", false, at + PASTE_QUIET / 2, &mut events);
        decoder.settle_at(at + PASTE_QUIET / 2 + PASTE_END_QUIET, &mut events);

        assert_eq!(events, [Event::Paste("abcdef".to_owned())]);
    }

    #[test]
    fn a_paste_that_never_closes_is_handed_over_and_keys_are_read_again() {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        let at = std::time::Instant::now();

        decoder.feed_at(b"\x1b[200~abc", false, at, &mut events);
        decoder.settle_at(at + PASTE_QUIET, &mut events);
        assert_eq!(events, [Event::Paste("abc".to_owned())]);

        events.clear();
        decoder.feed_at(b"\x1b[21~", false, at + PASTE_QUIET, &mut events);
        assert_eq!(events, [pressed(KeyCode::F(10), KeyModifiers::NONE)]);
    }

    /// A byte that starts a character the bytes after it do not finish — a
    /// terminal set to Latin-1 sends `é` as one — is no key, and the key typed
    /// after it is still that key: held with it and passed over, Enter would
    /// do nothing and an arrow's tail would be typed into the prompt.
    #[test]
    fn a_byte_that_is_no_character_does_not_take_the_next_key_with_it() {
        assert_eq!(
            read(b"\xe9\r\xe9a\xc3(\xf0\x9f\x98b\x1b\xe9c"),
            [
                pressed(KeyCode::Enter, KeyModifiers::NONE),
                pressed(KeyCode::Char('a'), KeyModifiers::NONE),
                pressed(KeyCode::Char('('), KeyModifiers::NONE),
                pressed(KeyCode::Char('b'), KeyModifiers::NONE),
                pressed(KeyCode::Char('c'), KeyModifiers::NONE),
            ]
        );
        assert_eq!(
            read(b"\xe9\x1b[A"),
            [pressed(KeyCode::Up, KeyModifiers::NONE)]
        );
    }

    /// Every way of cutting a run of keys, clicks, replies and pastes between
    /// two reads reads the same events as one read of the whole, but for an
    /// Esc a read ends on while saying nothing more is coming, which is the
    /// Esc key by design.
    #[test]
    fn a_run_cut_between_two_reads_anywhere_reads_as_the_whole() {
        let mut long = b"\x1b[".to_vec();
        long.extend(std::iter::repeat_n(b'1', LONGEST_SEQUENCE * 3));
        long.push(b'~');
        let tokens: [&[u8]; 36] = [
            b"a",
            b"Z",
            "é".as_bytes(),
            "→".as_bytes(),
            "😀".as_bytes(),
            b"\r",
            b"\n",
            b"\t",
            b"\x7f",
            b"\x1b[A",
            b"\x1bOB",
            b"\x1b[1;5C",
            b"\x1b[3~",
            b"\x1b[27;2;13~",
            b"\x1b[13;2u",
            b"\x1b[97;1:3u",
            b"\x1b[<64;10;5M",
            b"\x1b[<0;3;4m",
            b"\x1b[M`!!",
            b"\x1b[?0u",
            b"\x1b[?62;22c",
            b"\x1b[I",
            b"\x1b[O",
            b"\x1b[200~p\rq\x1b[A\x1b[201~",
            b"\x1ba",
            b"\x1b\r",
            "\x1bé".as_bytes(),
            b"\x1b[999999999999;5u",
            b"\x1b[<1;99999;3M",
            b"\x1b[[A",
            b"\x1b[Z",
            b"\x1b[57414u",
            b"\xe9",
            b"\xc3",
            b"\xf0\x9f",
            &long,
        ];
        // A fixed xorshift, so that a failure names a run that fails again.
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % below as u64).expect("below a usize")
        };
        for run in 0..2000 {
            let mut bytes = Vec::new();
            for _ in 0..=next(8) {
                bytes.extend_from_slice(tokens[next(tokens.len())]);
            }
            let whole = read(&bytes);
            for cut in 1..bytes.len() {
                for more in [true, false] {
                    if !more && bytes[cut - 1] == 0x1b {
                        continue;
                    }
                    let mut decoder = Decoder::default();
                    let mut events = Vec::new();
                    decoder.feed(&bytes[..cut], more, &mut events);
                    decoder.feed(&bytes[cut..], false, &mut events);
                    quiet(&mut decoder, &mut events);
                    assert_eq!(
                        events,
                        whole,
                        "run {run}, cut after byte {cut}, more {more}: {:?}",
                        String::from_utf8_lossy(&bytes)
                    );
                }
            }
        }
    }
}
