// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Where an image the operator attaches to a prompt comes from.
//!
//! The shell reads no clipboard and no file, so it says what it wants — the
//! image on the clipboard, or the one in a file whose path was pasted — and
//! the binary hands it something that fetches it, the way [`crate::shell`] is
//! handed something that runs commands.
//!
//! # How an image is attached
//!
//! * [`PASTE_KEY`] in the composer asks for the image on the clipboard. It is
//!   a key of its own because a terminal's paste hands over text: an image on
//!   the clipboard reaches the shell as nothing at all, or not at all.
//! * A paste that is nothing asks for it too, since a terminal that pastes an
//!   image it cannot give as text pastes an empty string.
//! * A paste that is one whole path to an image file — from the root or `~/`,
//!   or a `file://` address, which is what dropping a file on a terminal
//!   types — attaches that file instead of its path. A relative path is one
//!   the operator copied, and goes into the prompt as text, as does a path
//!   that is not attached.
//!
//! What is attached is written into the prompt as `[Image #N]`, where it went,
//! numbered across the session as Claude Code numbers them, and sent with the
//! turn. Deleting the placeholder before sending drops the image. Until it is
//! sent its picture is drawn above the prompt, and a tile where it will land
//! while it is read ([`crate::shelf`]).
//!
//! An image belongs to the text it was attached in, not to its number: a
//! prompt recalled from an earlier session numbered its own images from one,
//! so its `[Image #1]` can be the number a draft's image has, and it is never
//! sent with that draft's image.
//!
//! The clipboard's text, which Ctrl+V pastes into a file in the Editor, is
//! asked for here too ([`Images::read_text`]), since what reads one reads
//! the other.
//!
//! A fetch is never waited on: the clipboard is read by another program, and
//! the loop has a terminal to draw on every tick. Its outcome arrives through
//! [`Images::drain`], and until it has, the prompt it is for is not sent.

use std::collections::VecDeque;

use niobe_core::image::{Image, placeholder, placeholders_in};
use niobe_core::thumbnail::Thumbnail;

use crate::clock::Stamp;
use crate::shelf::Reading;

/// The key that attaches the image on the clipboard, as the help names it.
pub const PASTE_KEY: &str = "Ctrl+V";

/// Where an image is to be fetched from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The image on the clipboard.
    Clipboard,
    /// The file at a path the operator pasted, as it was pasted once its
    /// quoting, escapes or `file://` address were taken off: a path from the
    /// root, or one under `~`, the operator's home. A relative path, which
    /// the shell never asks for, is the session's directory's.
    File(String),
}

/// How one fetch ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// What was asked for.
    pub source: Source,
    /// The image, or why there is none, in words the operator reads.
    pub image: Result<Image, String>,
}

/// Something that fetches images for the shell.
pub trait Images: std::fmt::Debug {
    /// Starts fetching from `source`. Returns at once; the outcome, a failure
    /// to start included, arrives through [`Images::drain`].
    fn fetch(&mut self, source: &Source);

    /// Every fetch that has ended since the last call, in the order they
    /// ended. Never blocks.
    fn drain(&mut self) -> Vec<Fetched>;

    /// Starts reading the text on the clipboard, which Ctrl+V in the Editor
    /// pastes. Returns at once; the text, or why there is none, arrives
    /// through [`Images::text_read`].
    fn read_text(&mut self);

    /// The text a read of the clipboard brought back, or why it could not,
    /// for each read that has ended since the last call, oldest first.
    /// Never blocks.
    fn text_read(&mut self) -> Option<Result<String, String>>;
}

/// Nothing to fetch from: a recorded log being looked at rather than
/// continued. Every fetch ends at once, saying so.
#[derive(Debug, Clone, Default)]
pub struct NoImages {
    asked: Vec<Source>,
    /// Reads of the clipboard's text asked for and not yet answered.
    texts: usize,
}

impl Images for NoImages {
    fn fetch(&mut self, source: &Source) {
        self.asked.push(source.clone());
    }

    fn read_text(&mut self) {
        self.texts = self.texts.saturating_add(1);
    }

    fn text_read(&mut self) -> Option<Result<String, String>> {
        self.texts = self.texts.checked_sub(1)?;
        Some(Err("this session cannot read the clipboard".to_owned()))
    }

    fn drain(&mut self) -> Vec<Fetched> {
        std::mem::take(&mut self.asked)
            .into_iter()
            .map(|source| Fetched {
                source,
                image: Err("this session cannot attach images".to_owned()),
            })
            .collect()
    }
}

/// A text written in the composer, which the images attached while it was
/// there belong to. The composer's text is set aside while a walk through
/// earlier prompts shows one, and comes back after; what the walk shows is
/// another text, which no image attached to the draft belongs to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DraftId(u64);

/// The images a session has attached and not yet sent, and what it has asked
/// for and not yet been handed.
///
/// An image is numbered as it is attached, and belongs to the text the
/// composer held then: it is sent with that text once it is sent still
/// holding its placeholder. The numbers run on across the session, and past
/// any the session already holds when it is read back, so no two images a
/// transcript shows share one.
#[derive(Debug, Default)]
pub(crate) struct Attachments {
    /// The number the last image attached, or read back, was given.
    last: u32,
    /// The text in the composer, which an image attached now belongs to.
    composing: DraftId,
    /// The last text given an id.
    drafts: u64,
    /// Attached to a prompt not yet sent, oldest first.
    waiting: Vec<Waiting>,
    /// Asked for since the event loop last looked.
    asked: Vec<Source>,
    /// Asked for and not yet handed back, each drawn as a tile above the prompt.
    fetching: usize,
    /// Each pasted path asked for and not yet handed back, with the paste it
    /// was read from, oldest first.
    pasted: Vec<(String, String)>,
    /// The images of each turn produced and not yet handed to the backend,
    /// oldest first.
    turns: VecDeque<Vec<Image>>,
    /// The picture each image attached is drawn as, by its number, oldest
    /// first and no more than [`MOST_PICTURES`] of them.
    pictures: VecDeque<(u32, Thumbnail)>,
}

/// An image attached to a prompt not yet sent.
#[derive(Debug)]
struct Waiting {
    /// The text it belongs to.
    draft: DraftId,
    number: u32,
    image: Image,
    /// When it was read, where the shell had a clock.
    landed: Option<Stamp>,
}

/// The most pictures of attached images a session keeps to draw under the
/// prompts they were sent with: each is a few kilobytes beside its sharp
/// picture, which [`crate::picture::Kept`] holds to a bound of its own, and a
/// prompt older than these is far up the transcript.
const MOST_PICTURES: usize = 256;

impl Attachments {
    /// Asks for an image from `source`.
    pub(crate) fn ask(&mut self, source: Source) {
        self.asked.push(source);
        self.fetching = self.fetching.saturating_add(1);
    }

    /// Notes that the file at `path` was asked for because `pasted` named
    /// it, so that a file which is not attached gives the paste back.
    pub(crate) fn remember_paste(&mut self, path: String, pasted: String) {
        self.pasted.push((path, pasted));
    }

    /// What was asked for since the last call, oldest first.
    pub(crate) fn take_asked(&mut self) -> Vec<Source> {
        std::mem::take(&mut self.asked)
    }

    /// The images asked for that have not come back yet.
    pub(crate) fn reading(&self) -> Reading {
        Reading {
            count: self.fetching,
            next: self.last.saturating_add(1),
        }
    }

    /// Whether an image asked for has not come back yet.
    pub(crate) fn fetching(&self) -> bool {
        self.fetching > 0
    }

    /// Notes that the fetch from `source` ended, however it ended, and
    /// returns the paste that asked for it, where a paste did.
    pub(crate) fn fetched(&mut self, source: &Source) -> Option<String> {
        self.fetching = self.fetching.saturating_sub(1);
        let Source::File(path) = source else {
            return None;
        };
        let at = self.pasted.iter().position(|(asked, _)| asked == path)?;
        Some(self.pasted.remove(at).1)
    }

    /// Attaches `image` to the prompt being written, and returns the
    /// placeholder that stands for it there. `landed` is when it was read.
    pub(crate) fn attach(&mut self, image: Image, landed: Option<Stamp>) -> String {
        self.last = self.last.saturating_add(1);
        if let Some(picture) = image.thumbnail() {
            if self.pictures.len() == MOST_PICTURES {
                self.pictures.pop_front();
            }
            self.pictures.push_back((self.last, picture.clone()));
        }
        self.waiting.push(Waiting {
            draft: self.composing,
            number: self.last,
            image,
            landed,
        });
        placeholder(self.last)
    }

    /// The pictures of the images `text` names by their placeholders, in the
    /// order it names them, each once: those attached here and still kept.
    pub(crate) fn pictures_in(&self, text: &str) -> Vec<Thumbnail> {
        let named = placeholders_in(text);
        named
            .iter()
            .enumerate()
            .filter(|(at, number)| !named[..*at].contains(number))
            .filter_map(|(_, number)| {
                self.pictures
                    .iter()
                    .find(|(kept, _)| kept == number)
                    .map(|(_, picture)| picture.clone())
            })
            .collect()
    }

    /// Whether an image waits to be sent, whatever text it belongs to.
    pub(crate) fn any_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// Each image sending `text`, the composer's, would send, in the order
    /// they were attached: its number, its picture where it has one, and
    /// when it was read.
    pub(crate) fn to_send(&self, text: &str) -> Vec<(u32, Option<&Thumbnail>, Option<Stamp>)> {
        let sent = named(&[(self.composing, text)]);
        self.waiting
            .iter()
            .filter(|waiting| waiting.is_named_in(&sent))
            .map(|waiting| {
                let picture = self
                    .pictures
                    .iter()
                    .find(|(number, _)| *number == waiting.number)
                    .map(|(_, picture)| picture);
                (waiting.number, picture, waiting.landed)
            })
            .collect()
    }

    /// When the newest image waiting to be sent was read.
    pub(crate) fn last_landed(&self) -> Option<Stamp> {
        self.waiting.last()?.landed
    }

    /// The pictures kept.
    pub(crate) fn pictures(&self) -> impl Iterator<Item = &Thumbnail> {
        self.pictures.iter().map(|(_, picture)| picture)
    }

    /// The pictures kept, to let go of the sharp ones among them.
    pub(crate) fn pictures_mut(&mut self) -> impl Iterator<Item = &mut Thumbnail> {
        self.pictures.iter_mut().map(|(_, picture)| picture)
    }

    /// The text the composer holds, which the images attached now belong to.
    pub(crate) fn composing(&self) -> DraftId {
        self.composing
    }

    /// Notes that the composer now holds a text no image was attached to — a
    /// prompt recalled from the history — and that what is attached from now
    /// on belongs to it.
    pub(crate) fn compose_anew(&mut self) {
        self.drafts = self.drafts.saturating_add(1);
        self.composing = DraftId(self.drafts);
    }

    /// Notes that the composer holds `draft` again, given back after a walk
    /// through earlier prompts set it aside.
    pub(crate) fn compose(&mut self, draft: DraftId) {
        self.composing = draft;
    }

    /// Numbers the next image past every placeholder in `text`: a prompt this
    /// session already holds, or the one being written, whose placeholders
    /// may stand for no image at all.
    pub(crate) fn seen(&mut self, text: &str) {
        if let Some(&highest) = placeholders_in(text).iter().max() {
            self.last = self.last.max(highest);
        }
    }

    /// Takes the images of the prompt `text`, the composer's, as it is sent:
    /// the images attached to it whose placeholders it still holds, in the
    /// order they were attached. The ones a draft in `kept` names wait on for
    /// it, and the rest are dropped.
    ///
    /// They are the prompt's from here, and are queued with it as it is
    /// produced ([`Attachments::queue`]): a prompt the shell holds back first
    /// keeps them with it until then, so no turn produced before it can take
    /// them.
    ///
    /// A draft set aside to send a recalled prompt is still the operator's,
    /// and comes back to the composer after; its images come back with it,
    /// whatever the recalled prompt names.
    pub(crate) fn take_sent(&mut self, text: &str, kept: &[(DraftId, &str)]) -> Vec<Image> {
        let sent = named(&[(self.composing, text)]);
        let kept = named(kept);
        let (images, waiting) = std::mem::take(&mut self.waiting)
            .into_iter()
            .filter(|waiting| waiting.is_named_in(&sent) || waiting.is_named_in(&kept))
            .partition::<Vec<_>, _>(|waiting| waiting.is_named_in(&sent));
        self.waiting = waiting;
        images.into_iter().map(|waiting| waiting.image).collect()
    }

    /// Notes a turn handed on with `images`, its own, behind every turn
    /// handed on before it: called as each turn is produced, in the order
    /// they are, so [`Attachments::take_turn`] hands each its own.
    pub(crate) fn queue(&mut self, images: Vec<Image>) {
        self.turns.push_back(images);
    }

    /// Drops what is attached to a prompt that will not be sent, keeping what
    /// a draft in `kept` names.
    pub(crate) fn discard(&mut self, kept: &[(DraftId, &str)]) {
        let kept = named(kept);
        self.waiting.retain(|waiting| waiting.is_named_in(&kept));
    }

    /// The images of the oldest prompt sent and not yet handed on.
    pub(crate) fn take_turn(&mut self) -> Vec<Image> {
        self.turns.pop_front().unwrap_or_default()
    }
}

/// The images each of `texts` names, by the draft it is.
fn named(texts: &[(DraftId, &str)]) -> Vec<(DraftId, Vec<u32>)> {
    texts
        .iter()
        .map(|(draft, text)| (*draft, placeholders_in(text)))
        .collect()
}

impl Waiting {
    /// Whether the text it was attached to is among `texts` and names it.
    fn is_named_in(&self, texts: &[(DraftId, Vec<u32>)]) -> bool {
        texts
            .iter()
            .any(|(draft, numbers)| *draft == self.draft && numbers.contains(&self.number))
    }
}

/// The extensions a pasted path is taken as an image by, as Claude Code
/// takes them. What the file holds is still read from its bytes.
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

/// The path in `pasted`, where the paste is a dropped image file: one path to
/// an image file, from the root or the operator's home, and nothing else.
///
/// A terminal types a dropped file as the whole path, so a relative path is
/// one the operator copied as text, and goes into the prompt as it was
/// pasted; the two reach the shell as the same paste, and nothing else tells
/// them apart.
///
/// A dropped file arrives quoted, or with its spaces escaped, or as a
/// `file://` address, depending on the terminal; each is taken back to the
/// path. Text with a space no backslash escapes is a sentence, not a path,
/// however it ends, unless it is quoted whole or the space is one that never
/// breaks between words; and anything with a line break in it is text, as
/// is a path longer than any file has.
pub fn image_path(pasted: &str) -> Option<String> {
    let trimmed = pasted.trim();
    if trimmed.is_empty() || trimmed.contains(['\n', '\r']) {
        return None;
    }
    let unquoted = match quoted(trimmed) {
        Some(inner) => inner.to_owned(),
        None if trimmed.starts_with(FILE_SCHEME) => trimmed.to_owned(),
        None => unescaped(trimmed)?,
    };
    let path = match unquoted.strip_prefix(FILE_SCHEME) {
        Some(address) => file_address_path(address)?,
        None => unquoted,
    };
    (path.len() <= LONGEST_PATH && is_whole(&path) && names_an_image(&path)).then_some(path)
}

/// Whether `path` is written whole — from the root, or from the operator's
/// home as `~/` — as a terminal types a file dropped on it.
fn is_whole(path: &str) -> bool {
    path.starts_with('/') || path.starts_with("~/")
}

/// Whether `path`, a path as it is written on disk, names an image file by
/// its extension.
pub fn names_an_image(path: &str) -> bool {
    let Some((_, extension)) = path.rsplit_once('.') else {
        return false;
    };
    // A name alone, with nothing before its extension, is not a file anyone
    // dropped.
    let name = path.rsplit('/').next().unwrap_or(path);
    IMAGE_EXTENSIONS
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
        && name.len() > extension.len() + 1
}

/// How a dropped file's address starts.
const FILE_SCHEME: &str = "file://";

/// The longest path, in bytes, a pasted one is read as: Linux's `PATH_MAX`,
/// four times macOS's. No file on either has a longer one, so a paste past it
/// is text, and the path a dropped file is named by on the bar stays short.
const LONGEST_PATH: usize = 4096;

/// `text` without the quotes around it, where it is quoted whole.
fn quoted(text: &str) -> Option<&str> {
    ['\'', '"'].into_iter().find_map(|quote| {
        text.strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
    })
}

/// `text` with its backslash escapes taken out, or `None` where it holds
/// whitespace no backslash escapes that breaks between words, which a
/// terminal never leaves in a path it types.
fn unescaped(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            c if c.is_whitespace() && !NO_BREAK_SPACES.contains(&c) => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// The spaces that never break between words, so a sentence is never split
/// by one, and that a terminal leaves unescaped in a path it types: macOS
/// names every screenshot with U+202F before its AM or PM.
const NO_BREAK_SPACES: &[char] = &['\u{a0}', '\u{2007}', '\u{202f}'];

/// The local path a `file://` address names, given what follows the scheme:
/// its host empty or `localhost`, and its percent escapes decoded, since a
/// terminal escapes a space or a byte past ASCII in a name it drops this way.
/// `None` where the address names another host or decodes to no text.
fn file_address_path(address: &str) -> Option<String> {
    let path = address.strip_prefix("localhost").unwrap_or(address);
    if !path.starts_with('/') {
        return None;
    }
    String::from_utf8(percent_decoded(path)).ok()
}

/// The bytes of `text` with each `%` and two hex digits taken as the byte
/// they name; a `%` without them stays as it is.
fn percent_decoded(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let escaped = (byte == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(decoded) => {
                out.push(decoded);
                at += 3;
            }
            None => {
                out.push(byte);
                at += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_image_path_is_taken_as_a_path_whatever_the_terminal_wrapped_it_in() {
        for pasted in [
            "/Users/me/Desktop/shot.png",
            "  /Users/me/Desktop/shot.png\n",
            "'/Users/me/Desktop/shot.png'",
            "\"/Users/me/Desktop/shot.png\"",
            "file:///Users/me/Desktop/shot.png",
        ] {
            assert_eq!(
                image_path(pasted).as_deref(),
                Some("/Users/me/Desktop/shot.png"),
                "{pasted:?}"
            );
        }
        assert_eq!(
            image_path(r"/Users/me/Screen\ Shot\ 1.JPG").as_deref(),
            Some("/Users/me/Screen Shot 1.JPG")
        );
        assert_eq!(
            image_path("~/shots/a.webp").as_deref(),
            Some("~/shots/a.webp")
        );
    }

    #[test]
    fn a_relative_image_path_is_text_the_operator_copied() {
        for pasted in [
            "art/sources/ui-bar-a-001.jpg",
            "shot.png",
            "./shots/a.webp",
            "../a.gif",
            "'art/my shot.png'",
            r"art/my\ shot.png",
            "~me/shot.png",
        ] {
            assert_eq!(image_path(pasted), None, "{pasted:?}");
        }
    }

    #[test]
    fn text_that_is_not_one_image_path_is_text() {
        for pasted in [
            "",
            "   ",
            "notes.txt",
            "see /tmp/a.png\nand /tmp/b.png",
            ".png",
            "/tmp/.png",
            "png",
        ] {
            assert_eq!(image_path(pasted), None, "{pasted:?}");
        }
    }

    #[test]
    fn a_sentence_that_ends_in_an_image_name_is_text() {
        for pasted in [
            "rename the logo to logo.png",
            r"the regex is ^shot\d+\.png",
            "/Users/me/Screen Shot.png",
        ] {
            assert_eq!(image_path(pasted), None, "{pasted:?}");
        }
        assert_eq!(
            image_path("'/Users/me/rename the logo to logo.png'").as_deref(),
            Some("/Users/me/rename the logo to logo.png")
        );
    }

    #[test]
    fn a_dropped_screenshot_whose_name_holds_a_no_break_space_is_a_path() {
        // macOS names a screenshot with a narrow no-break space before its
        // AM or PM, and a terminal escapes the ASCII spaces of a dropped
        // path but not that one.
        let dropped = "/Users/me/Desktop/Screenshot\\ 2026-10-25\\ at\\ 10.11.12\u{202f}AM.png";
        assert_eq!(
            image_path(dropped).as_deref(),
            Some("/Users/me/Desktop/Screenshot 2026-10-25 at 10.11.12\u{202f}AM.png")
        );
        assert_eq!(
            image_path("/Users/me/caf\u{e9}\u{a0}shot.png").as_deref(),
            Some("/Users/me/caf\u{e9}\u{a0}shot.png")
        );
        assert_eq!(
            image_path("see\u{2003}/tmp/a.png"),
            None,
            "an em space breaks"
        );
    }

    #[test]
    fn a_dropped_file_address_is_read_back_to_the_path_it_names() {
        for (pasted, path) in [
            ("file:///Users/me/My%20Shot.png", "/Users/me/My Shot.png"),
            ("file://localhost/Users/me/shot.png", "/Users/me/shot.png"),
            ("file:///Users/me/%C3%A9t%C3%A9.png", "/Users/me/été.png"),
            ("file:///Users/me/100%.png", "/Users/me/100%.png"),
            ("'file:///Users/me/a%27b.png'", "/Users/me/a'b.png"),
        ] {
            assert_eq!(image_path(pasted).as_deref(), Some(path), "{pasted:?}");
        }
    }

    #[test]
    fn a_file_address_that_names_no_local_path_is_text() {
        for pasted in [
            "file://server/share/shot.png",
            "file://shot.png",
            "file:///Users/me/%FF.png",
        ] {
            assert_eq!(image_path(pasted), None, "{pasted:?}");
        }
    }

    /// No system the shell runs on names a file by a longer path than
    /// [`LONGEST_PATH`], so a paste past it is text, never a dropped file to
    /// read and name on the bar.
    #[test]
    fn a_path_longer_than_any_file_has_is_text() {
        let longest = format!("/{}.png", "a".repeat(LONGEST_PATH - 5));
        assert_eq!(longest.len(), LONGEST_PATH);
        assert_eq!(image_path(&longest).as_deref(), Some(longest.as_str()));
        let longer = format!("/{}.png", "a".repeat(LONGEST_PATH - 4));
        assert_eq!(image_path(&longer), None);
    }

    /// Sends `text` as the shell sends a prompt it hands on at once.
    fn send(attachments: &mut Attachments, text: &str, kept: &[(DraftId, &str)]) {
        let images = attachments.take_sent(text, kept);
        attachments.queue(images);
    }

    fn image(tag: &[u8]) -> Image {
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.extend_from_slice(tag);
        Image::from_bytes(data).expect("a PNG signature")
    }

    #[test]
    fn a_prompt_sends_the_images_it_still_names_in_the_order_attached() {
        let mut attachments = Attachments::default();
        let first = attachments.attach(image(b"1"), None);
        let second = attachments.attach(image(b"2"), None);
        let third = attachments.attach(image(b"3"), None);
        assert_eq!(
            (first.as_str(), second.as_str()),
            ("[Image #1]", "[Image #2]")
        );

        // The second was deleted from the prompt before it went.
        send(&mut attachments, &format!("{third} after {first}"), &[]);

        assert_eq!(attachments.take_turn(), vec![image(b"1"), image(b"3")]);
        assert_eq!(attachments.take_turn(), Vec::new());
    }

    #[test]
    fn each_prompt_takes_its_own_images() {
        let mut attachments = Attachments::default();
        let first = attachments.attach(image(b"1"), None);
        send(&mut attachments, &first, &[]);
        send(&mut attachments, "no image", &[]);
        let third = attachments.attach(image(b"3"), None);
        send(&mut attachments, &third, &[]);

        assert_eq!(attachments.take_turn(), vec![image(b"1")]);
        assert_eq!(attachments.take_turn(), Vec::new());
        assert_eq!(attachments.take_turn(), vec![image(b"3")]);
        assert_eq!(third, "[Image #2]");
    }

    #[test]
    fn numbering_runs_on_past_the_images_a_session_already_holds() {
        let mut attachments = Attachments::default();
        attachments.seen("before: [Image #3] and [Image #1]");
        attachments.seen("nothing here");
        assert_eq!(attachments.attach(image(b"4"), None), "[Image #4]");
    }

    #[test]
    fn a_discarded_prompt_sends_nothing_it_had() {
        let mut attachments = Attachments::default();
        let first = attachments.attach(image(b"1"), None);
        attachments.discard(&[]);
        send(&mut attachments, &first, &[]);
        assert_eq!(attachments.take_turn(), Vec::new());
    }

    #[test]
    fn the_images_a_draft_set_aside_names_wait_for_it_to_be_sent() {
        let mut attachments = Attachments::default();
        let first = attachments.attach(image(b"1"), None);
        let draft = format!("{first} what is this");
        let set_aside = attachments.composing();
        attachments.compose_anew();
        send(&mut attachments, "run the tests", &[(set_aside, &draft)]);
        attachments.compose_anew();
        attachments.discard(&[(set_aside, &draft)]);
        attachments.compose(set_aside);
        send(&mut attachments, &draft, &[]);

        assert_eq!(attachments.take_turn(), Vec::new());
        assert_eq!(attachments.take_turn(), vec![image(b"1")]);
    }

    #[test]
    fn a_prompt_naming_a_drafts_image_by_its_number_does_not_take_it() {
        let mut attachments = Attachments::default();
        let first = attachments.attach(image(b"1"), None);
        let draft = format!("look at {first}");
        let set_aside = attachments.composing();
        attachments.compose_anew();
        send(
            &mut attachments,
            "compare [Image #1] with the mock",
            &[(set_aside, &draft)],
        );
        attachments.compose(set_aside);
        send(&mut attachments, &draft, &[]);

        assert_eq!(attachments.take_turn(), Vec::new());
        assert_eq!(attachments.take_turn(), vec![image(b"1")]);
    }

    #[test]
    fn a_fetch_is_outstanding_until_it_is_handed_back() {
        let mut attachments = Attachments::default();
        attachments.ask(Source::Clipboard);
        assert!(attachments.fetching());
        assert_eq!(attachments.take_asked(), vec![Source::Clipboard]);
        assert!(attachments.take_asked().is_empty());
        assert_eq!(attachments.fetched(&Source::Clipboard), None);
        assert!(!attachments.fetching());
    }

    #[test]
    fn a_pasted_path_hands_back_the_paste_it_was_read_from_once() {
        let mut attachments = Attachments::default();
        let source = Source::File("a b.png".to_owned());
        attachments.remember_paste("a b.png".to_owned(), r"a\ b.png".to_owned());
        attachments.ask(source.clone());
        attachments.ask(Source::File("c.png".to_owned()));

        assert_eq!(attachments.fetched(&source).as_deref(), Some(r"a\ b.png"));
        assert_eq!(attachments.fetched(&source), None);
    }

    #[test]
    fn a_session_with_nothing_to_fetch_from_says_so_for_every_fetch() {
        let mut images = NoImages::default();
        images.fetch(&Source::Clipboard);
        let fetched = images.drain();
        assert!(
            matches!(
                fetched.as_slice(),
                [Fetched {
                    source: Source::Clipboard,
                    image: Err(_)
                }]
            ),
            "{fetched:?}"
        );
        assert!(images.drain().is_empty());
    }

    /// A whole PNG of one red pixel, as `zlib` and the PNG chunk layout
    /// write it, fetched with its picture.
    fn pictured() -> Image {
        const RED_PIXEL_PNG: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\x38\x21\x27\xf7\x1f\x00\x04\xba\x02\x04\x3e\x57\x1f\xc7\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";
        Image::from_bytes(RED_PIXEL_PNG.to_vec())
            .expect("a PNG signature")
            .thumbnailed()
    }

    #[test]
    fn a_prompt_has_the_picture_of_each_image_it_names_once() {
        let mut attachments = Attachments::default();
        attachments.attach(pictured(), None);
        attachments.attach(image(b"no picture"), None);
        attachments.attach(pictured(), None);

        assert_eq!(
            attachments.pictures_in("[Image #1] and [Image #1]").len(),
            1
        );
        assert_eq!(attachments.pictures_in("[Image #2]").len(), 0);
        assert_eq!(attachments.pictures_in("[Image #3] [Image #1]").len(), 2);
        assert_eq!(attachments.pictures_in("[Image #4] no image").len(), 0);
    }

    /// What is drawn above the prompt is what sending it would send: not an
    /// image whose placeholder is gone, nor one of another draft a recalled
    /// prompt happens to number.
    #[test]
    fn the_images_to_send_are_those_sending_the_text_sends_pictured_or_not() {
        let mut attachments = Attachments::default();
        attachments.attach(pictured(), None);
        attachments.attach(image(b"no picture"), None);
        attachments.attach(pictured(), None);
        let numbers = |attachments: &Attachments, text: &str| -> Vec<(u32, bool)> {
            attachments
                .to_send(text)
                .iter()
                .map(|(number, picture, _)| (*number, picture.is_some()))
                .collect()
        };

        assert_eq!(
            numbers(&attachments, "[Image #3] [Image #2] [Image #1]"),
            [(1, true), (2, false), (3, true)]
        );
        assert_eq!(numbers(&attachments, "only [Image #3]"), [(3, true)]);

        attachments.compose_anew();
        assert_eq!(numbers(&attachments, "recalled: [Image #1]"), []);
    }

    #[test]
    fn only_the_newest_pictures_are_kept() {
        let mut attachments = Attachments::default();
        for _ in 0..=MOST_PICTURES {
            attachments.attach(pictured(), None);
        }

        assert!(attachments.pictures_in("[Image #1]").is_empty());
        assert_eq!(attachments.pictures_in("[Image #2]").len(), 1);
        let newest = format!("[Image #{}]", MOST_PICTURES + 1);
        assert_eq!(attachments.pictures_in(&newest).len(), 1);
        assert_eq!(attachments.pictures.len(), MOST_PICTURES);
    }
}
