// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Fetches the images the operator attaches to a prompt.
//!
//! How an image is attached, and what it becomes in the prompt, is written
//! down in [`niobe_tui::images`]; this is the part that reads the clipboard
//! and the disk, which the shell may not.
//!
//! The clipboard is read by the programs the platform has for it, as Claude
//! Code reads it: `osascript` on macOS, and on Linux `wl-paste` where
//! `WAYLAND_DISPLAY` names a compositor and `xclip` where `DISPLAY` names an
//! X server, so that no other session's clipboard is read. Each runs with no
//! terminal — its input closed, its output read here and its errors dropped —
//! so nothing it says can land on the screen the shell draws on, and each is
//! killed, with everything it started, if it has not finished and closed its
//! output in [`PATIENCE`]; the fetch then fails naming it. A file a reader
//! names is read only if it is a regular file, as a pasted path is, and a
//! file not read in [`PATIENCE`] fails the fetch too, so that every fetch ends.
//!
//! An image larger than a model takes is shrunk on macOS with `sips` — to a
//! JPEG no longer than the first of [`SHRUNK_EDGES`] on its long side that
//! brings it under the limit, and never enlarged past its own — before it is
//! refused, since a full-screen screenshot on a high-density display is
//! routinely over the limit and a screenshot is the image most often pasted.

use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use niobe_core::image::{Image, MAX_ENCODED_BYTES, MediaType, dimensions, encoded_len};
use niobe_tui::images::{Fetched, Images, Source};

use crate::reaping::{end_and_reap, has_ended};

/// How long a program reading the clipboard, or shrinking an image, is given
/// before it is killed and the fetch fails. `osascript` answers in about a
/// tenth of a second; one that has not answered in this long is waiting on
/// something that will not come.
const PATIENCE: Duration = Duration::from_secs(10);

/// The most of a file that is read as an image. Far past anything a model
/// takes even shrunk, and small enough that a path to `/dev/zero`, or to a
/// file that is not an image at all, cannot fill the memory.
const MOST_READ: u64 = 64 * 1024 * 1024;

/// The long edges an image too large to send is shrunk to, tried in turn
/// until one fits. The first is the most a current model reads an image at,
/// so shrinking to it costs nothing the model would have seen. It is not
/// always enough: a 3000×2000 image of noise shrunk to it by `sips` came to
/// 4.87 MB encoded, a hair under the limit, and a busier image lands over it,
/// so smaller ones follow.
const SHRUNK_EDGES: &[u32] = &[2576, 1568, 1024];

/// Where in a shrinking program's arguments the long edge goes.
const EDGE: &str = "{edge}";

/// Where a program that reads the clipboard puts what it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Output {
    /// Its standard output is the image.
    Bytes,
    /// It writes the image to the file named where its arguments say
    /// [`FILE`].
    File,
    /// Its standard output names a file, which is read as an image dropped
    /// there would be.
    Path,
}

/// Where in a program's arguments the file it is to write goes.
const FILE: &str = "{file}";

/// Where in a shrinking program's arguments the image it shrinks goes.
const INPUT: &str = "{input}";

/// A program that reads an image off the clipboard.
#[derive(Debug, Clone)]
struct Reader {
    program: String,
    args: Vec<String>,
    output: Output,
}

impl Reader {
    fn new(program: &str, args: &[&str], output: Output) -> Self {
        Self {
            program: program.to_owned(),
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            output,
        }
    }
}

/// The programs this platform reads a clipboard image with, in the order they
/// are tried.
fn platform_readers() -> Vec<Reader> {
    readers_for(
        cfg!(target_os = "macos"),
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
        std::env::var_os("DISPLAY").as_deref(),
    )
}

/// The readers for a session on macOS where `macos` says so, or else under
/// the Wayland compositor `wayland` names and the X server `display` names.
///
/// A Linux reader is asked only where its display server is named. With
/// `WAYLAND_DISPLAY` unset, `wl-paste` connects to `wayland-0` all the same,
/// which over SSH is the clipboard of a desktop session on that machine, not
/// the operator's: an image copied there would be attached as the one asked
/// for. A variable that is set and empty names no display.
fn readers_for(macos: bool, wayland: Option<&OsStr>, display: Option<&OsStr>) -> Vec<Reader> {
    if macos {
        return vec![
            Reader::new(
                "osascript",
                &[
                    "-e",
                    "set png_data to (the clipboard as «class PNGf»)",
                    "-e",
                    "set fp to open for access POSIX file \"{file}\" with write permission",
                    "-e",
                    "write png_data to fp",
                    "-e",
                    "close access fp",
                ],
                Output::File,
            ),
            // A file copied in the Finder is on the clipboard as its address,
            // not as an image.
            Reader::new(
                "osascript",
                &["-e", "get POSIX path of (the clipboard as «class furl»)"],
                Output::Path,
            ),
        ];
    }
    let named = |var: Option<&OsStr>| var.is_some_and(|value| !value.is_empty());
    let mut readers = Vec::new();
    if named(wayland) {
        readers.push(Reader::new(
            "wl-paste",
            &["--no-newline", "--type", "image/png"],
            Output::Bytes,
        ));
    }
    if named(display) {
        readers.push(Reader::new(
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
            Output::Bytes,
        ));
    }
    readers
}

/// The programs this platform reads the clipboard's text with, in the order
/// they are tried; a Linux one only where its display server is named, as
/// [`readers_for`] says why.
fn text_readers_for(macos: bool, wayland: Option<&OsStr>, display: Option<&OsStr>) -> Vec<Reader> {
    if macos {
        return vec![Reader::new("pbpaste", &[], Output::Bytes)];
    }
    let named = |var: Option<&OsStr>| var.is_some_and(|value| !value.is_empty());
    let mut readers = Vec::new();
    if named(wayland) {
        readers.push(Reader::new(
            "wl-paste",
            &["--no-newline", "--type", "text"],
            Output::Bytes,
        ));
    }
    if named(display) {
        readers.push(Reader::new(
            "xclip",
            &["-selection", "clipboard", "-o"],
            Output::Bytes,
        ));
        readers.push(Reader::new(
            "xsel",
            &["--clipboard", "--output"],
            Output::Bytes,
        ));
    }
    readers
}

/// The most of the clipboard's text that is pasted, in bytes: what the
/// Editor opens of a file.
const MOST_TEXT: usize = 16 * 1024 * 1024;

/// The images the operator attaches, and the clipboard's text Ctrl+V pastes
/// in the Editor, fetched on threads of their own.
#[derive(Debug)]
pub struct Clipboard {
    fetcher: Fetcher,
    ended: Receiver<Fetched>,
    ends: Sender<Fetched>,
    texts_read: Receiver<Result<String, String>>,
    texts: Sender<Result<String, String>>,
}

/// Everything a fetch needs, cloned onto the thread that does it.
#[derive(Debug, Clone)]
struct Fetcher {
    /// What a relative path is relative to: where the session runs.
    root: PathBuf,
    /// What `~` stands for, where it is known.
    home: Option<PathBuf>,
    readers: Vec<Reader>,
    /// What reads the clipboard's text, in the order tried.
    text_readers: Vec<Reader>,
    /// What shrinks an image too large to send, where this platform has
    /// something: it reads [`INPUT`] and writes [`FILE`].
    shrinker: Option<Reader>,
    /// How long each program is given: [`PATIENCE`], other than in tests.
    patience: Duration,
}

/// What shrinks an image on this platform, where there is something.
fn platform_shrinker() -> Option<Reader> {
    cfg!(target_os = "macos").then(|| {
        Reader::new(
            "sips",
            &[
                "-s",
                "format",
                "jpeg",
                "-s",
                "formatOptions",
                "80",
                "-Z",
                EDGE,
                INPUT,
                "--out",
                FILE,
            ],
            Output::File,
        )
    })
}

impl Clipboard {
    /// Fetches for a session run at `root`, by an operator whose home is
    /// `home`.
    pub fn at(root: &Path, home: Option<PathBuf>) -> Self {
        Self::with(Fetcher {
            root: root.to_path_buf(),
            home,
            readers: platform_readers(),
            text_readers: text_readers_for(
                cfg!(target_os = "macos"),
                std::env::var_os("WAYLAND_DISPLAY").as_deref(),
                std::env::var_os("DISPLAY").as_deref(),
            ),
            shrinker: platform_shrinker(),
            patience: PATIENCE,
        })
    }

    fn with(fetcher: Fetcher) -> Self {
        let (ends, ended) = channel();
        let (texts, texts_read) = channel();
        Self {
            fetcher,
            ended,
            ends,
            texts_read,
            texts,
        }
    }
}

impl Images for Clipboard {
    fn fetch(&mut self, source: &Source) {
        let fetcher = self.fetcher.clone();
        let ends = self.ends.clone();
        let source = source.clone();
        std::thread::spawn(move || {
            let image = fetcher.fetch(&source).map(Image::thumbnailed);
            // The receiver goes only with the session, and then nobody is
            // waiting on the image.
            let _ = ends.send(Fetched { source, image });
        });
    }

    fn drain(&mut self) -> Vec<Fetched> {
        self.ended.try_iter().collect()
    }

    fn read_text(&mut self) {
        let fetcher = self.fetcher.clone();
        let texts = self.texts.clone();
        let started = std::thread::Builder::new()
            .name("clipboard".to_owned())
            .spawn(move || {
                // The receiver goes only with the session, and then nobody
                // is waiting on the text.
                let _ = texts.send(fetcher.text());
            });
        if let Err(error) = started {
            let _ = self.texts.send(Err(format!(
                "no thread could be started to read it: {error}"
            )));
        }
    }

    fn text_read(&mut self) -> Option<Result<String, String>> {
        self.texts_read.try_recv().ok()
    }
}

impl Fetcher {
    /// The text on the clipboard, from the first reader that has some.
    fn text(&self) -> Result<String, String> {
        if self.text_readers.is_empty() {
            return Err(
                "neither WAYLAND_DISPLAY nor DISPLAY names a display whose clipboard to read"
                    .to_owned(),
            );
        }
        let mut installed = false;
        for reader in &self.text_readers {
            match read_with(reader, self.patience) {
                Ok(Some(bytes)) => return text_of(bytes),
                Ok(None) | Err(Unread::Failed) => installed = true,
                Err(Unread::NotInstalled) => {}
                Err(Unread::Refused(reason)) => return Err(reason),
            }
        }
        if installed {
            return Err("there is no text on the clipboard".to_owned());
        }
        let names = self
            .text_readers
            .iter()
            .map(|reader| format!("`{}`", reader.program))
            .collect::<Vec<_>>();
        Err(format!(
            "reading the clipboard needs {}, and none is installed",
            names.join(" or ")
        ))
    }

    fn fetch(&self, source: &Source) -> Result<Image, String> {
        let bytes = match source {
            Source::Clipboard => self.clipboard()?,
            Source::File(path) => read_image_file(&self.resolve(path), self.patience)?,
        };
        self.image(bytes)
    }

    /// The image in `bytes`, shrunk first where it is too large to send and
    /// this platform can shrink it.
    fn image(&self, bytes: Vec<u8>) -> Result<Image, String> {
        let too_large = encoded_len(bytes.len()) > MAX_ENCODED_BYTES;
        let bytes = match &self.shrinker {
            Some(shrinker) if too_large && MediaType::sniff(&bytes).is_some() => {
                // Where shrinking fails, the image as it was is refused for
                // its size, which is the reason the operator can act on.
                shrink(shrinker, &bytes, self.patience).unwrap_or(bytes)
            }
            _ => bytes,
        };
        Image::from_bytes(bytes).map_err(|error| error.to_string())
    }

    /// The path `pasted` names, as the session's directory and the
    /// operator's home read it.
    fn resolve(&self, pasted: &str) -> PathBuf {
        match (pasted.strip_prefix("~/"), &self.home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => self.root.join(pasted),
        }
    }

    /// The image on the clipboard, from the first reader that has one.
    ///
    /// A reader that had to be stopped, or that named something no image can
    /// be read from, ends the fetch with its reason: the next reader would be
    /// asked the same clipboard, and "no image" would hide what went wrong.
    fn clipboard(&self) -> Result<Vec<u8>, String> {
        if self.readers.is_empty() {
            return Err(
                "neither WAYLAND_DISPLAY nor DISPLAY names a display whose clipboard to read"
                    .to_owned(),
            );
        }
        let mut installed = false;
        for reader in &self.readers {
            match read_with(reader, self.patience) {
                Ok(Some(bytes)) => return Ok(bytes),
                Ok(None) | Err(Unread::Failed) => installed = true,
                Err(Unread::NotInstalled) => {}
                Err(Unread::Refused(reason)) => return Err(reason),
            }
        }
        if installed {
            Err("there is no image on the clipboard".to_owned())
        } else {
            let names = self
                .readers
                .iter()
                .map(|reader| format!("`{}`", reader.program))
                .collect::<Vec<_>>();
            Err(format!(
                "reading the clipboard needs {}, and none is installed",
                names.join(" or ")
            ))
        }
    }
}

/// The clipboard's text in `bytes`, where they are text and no more than
/// [`MOST_TEXT`] of it.
fn text_of(bytes: Vec<u8>) -> Result<String, String> {
    if bytes.len() > MOST_TEXT {
        return Err(format!(
            "it holds {} bytes, more than the {MOST_TEXT} a paste takes",
            bytes.len()
        ));
    }
    String::from_utf8(bytes).map_err(|_| "what it holds is not text".to_owned())
}

/// Why a reader brought back no image, where it did not simply find none.
#[derive(Debug)]
enum Unread {
    /// The program is not installed here.
    NotInstalled,
    /// It could not be run or read for a reason that says nothing about the
    /// clipboard, so the next reader is tried.
    Failed,
    /// It, or the file it named, could not be read for a reason the operator
    /// is told.
    Refused(String),
}

/// What `reader` read off the clipboard: `None` where it ran and found no
/// image there.
fn read_with(reader: &Reader, patience: Duration) -> Result<Option<Vec<u8>>, Unread> {
    let scratch = Scratch::new("png").map_err(|_| Unread::Failed)?;
    let args = reader
        .args
        .iter()
        .map(|arg| arg.replace(FILE, &scratch.path().display().to_string()));
    let (succeeded, stdout) = run(
        crate::program::command(&reader.program).args(args),
        patience,
    )
    .map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Unread::NotInstalled,
        std::io::ErrorKind::TimedOut => Unread::Refused(format!(
            "`{}` had not read the clipboard after {patience:?}, and was stopped",
            reader.program
        )),
        _ => Unread::Failed,
    })?;
    if !succeeded {
        return Ok(None);
    }
    let bytes = match reader.output {
        Output::Bytes => stdout,
        Output::File => read_capped(scratch.path()).map_err(|_| Unread::Failed)?,
        Output::Path => {
            let named = String::from_utf8_lossy(&stdout);
            let path = named.trim_end_matches(['\n', '\r']);
            if !niobe_tui::images::names_an_image(path) {
                return Ok(None);
            }
            read_image_file(Path::new(path), patience).map_err(Unread::Refused)?
        }
    };
    Ok((!bytes.is_empty()).then_some(bytes))
}

/// `bytes`, an image, as `shrinker` shrinks it to the first of
/// [`shrink_edges`] that brings it within what a model takes; `None` where
/// none does, or it could not be shrunk at all.
fn shrink(shrinker: &Reader, bytes: &[u8], patience: Duration) -> Option<Vec<u8>> {
    let input = Scratch::new("image").ok()?;
    std::fs::write(input.path(), bytes).ok()?;
    let long_edge = dimensions(bytes).map(|(width, height)| width.max(height));
    shrink_edges(long_edge).into_iter().find_map(|edge| {
        let shrunk = shrink_to(shrinker, input.path(), edge, patience)?;
        (encoded_len(shrunk.len()) <= MAX_ENCODED_BYTES).then_some(shrunk)
    })
}

/// The long edges an image whose long side is `long_edge` is shrunk to, in
/// turn: [`SHRUNK_EDGES`], none past the image's own.
///
/// `sips -Z` enlarges an image shorter than the edge it is given, and an
/// enlarged image is more tokens for pixels nobody took. One the size of the
/// image is still tried, since a JPEG of the same pixels is what usually
/// brings a screenshot's PNG under the limit. Where the header does not say
/// the size, the edges are tried as they are.
fn shrink_edges(long_edge: Option<u32>) -> Vec<u32> {
    let mut edges: Vec<u32> = SHRUNK_EDGES
        .iter()
        .map(|&edge| long_edge.map_or(edge, |long| edge.min(long)))
        .collect();
    edges.dedup();
    edges
}

/// The image at `input` as `shrinker` shrinks it to `edge` on its long side.
fn shrink_to(shrinker: &Reader, input: &Path, edge: u32, patience: Duration) -> Option<Vec<u8>> {
    let output = Scratch::new("jpg").ok()?;
    let args = shrinker.args.iter().map(|arg| {
        arg.replace(INPUT, &input.display().to_string())
            .replace(FILE, &output.path().display().to_string())
            .replace(EDGE, &edge.to_string())
    });
    let (succeeded, _) = run(
        crate::program::command(&shrinker.program).args(args),
        patience,
    )
    .ok()?;
    succeeded.then(|| read_capped(output.path()).ok()).flatten()
}

/// Runs `command` with no terminal and in a process group of its own, and
/// says whether it succeeded and what it wrote to its standard output.
///
/// Failed after `patience`, counted until its output has closed as well as
/// until it has ended: something it put in the background can hold the
/// output open after it ends. Then the whole group is killed, before the
/// program is reaped, so nothing it started is left running and nothing but
/// its group is signalled.
fn run(command: &mut Command, patience: Duration) -> std::io::Result<(bool, Vec<u8>)> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    // Read on a thread of its own, so an image larger than the pipe holds
    // does not stop the program before it can end.
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("the program's output was not piped"))?;
    let (read, reading) = channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .by_ref()
            .take(MOST_READ)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        // Nobody is waiting where the program was stopped.
        let _ = read.send(result);
    });
    let deadline = Instant::now() + patience;
    match finish(&mut child, &reading, deadline) {
        Some(Ok(bytes)) => Ok((child.wait()?.success(), bytes)),
        Some(Err(error)) => {
            let _ = end_and_reap(&mut child);
            Err(error)
        }
        None => {
            let _ = end_and_reap(&mut child);
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("it had not finished after {patience:?}"),
            ))
        }
    }
}

/// What `reading` read of `child`'s output once `child` has ended, or `None`
/// where either was still going at `deadline`.
///
/// `child` is seen to end without being reaped ([`has_ended`]), so that the
/// group it leads can still be ended by its number, which until the reap is
/// no other group's.
fn finish(
    child: &mut Child,
    reading: &Receiver<std::io::Result<Vec<u8>>>,
    deadline: Instant,
) -> Option<std::io::Result<Vec<u8>>> {
    loop {
        match has_ended(child) {
            Ok(true) => break,
            Ok(false) => {}
            Err(error) => return Some(Err(error)),
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let left = deadline.saturating_duration_since(Instant::now());
    match reading.recv_timeout(left) {
        Ok(bytes) => Some(bytes),
        Err(RecvTimeoutError::Timeout) => None,
        Err(RecvTimeoutError::Disconnected) => Some(Err(std::io::Error::other(
            "reading the program's output failed",
        ))),
    }
}

/// The bytes of the image file at `path`, in words the operator reads where
/// there are none.
///
/// Only a regular file is read, and only up to [`MOST_READ`]: a path to a
/// pipe would wait for ever, and one to a device would never end. The read is
/// given `patience`, as a program reading the clipboard is: a file on a
/// network mount that has stopped answering never ends either, and a fetch
/// that never ends keeps every prompt waiting on it. Such a read cannot be
/// stopped, so it is left on its thread, which ends if the mount answers.
fn read_image_file(path: &Path, patience: Duration) -> Result<Vec<u8>, String> {
    let owned = path.to_path_buf();
    let read = in_time(patience, move || {
        let shown = owned.display();
        match open_regular(&owned) {
            Ok(Some(file)) => capped(file).map_err(|error| format!("cannot read {shown}: {error}")),
            Ok(None) => Err(format!("{shown} is not a file")),
            Err(error) => Err(format!("cannot read {shown}: {error}")),
        }
    });
    read.unwrap_or_else(|| {
        Err(format!(
            "{} had not been read after {patience:?}, and was given up on",
            path.display()
        ))
    })
}

/// What `work` gave, run on a thread of its own, or `None` where it had not
/// finished in `patience`; it is then left to finish on that thread, with
/// nobody waiting on what it gives.
fn in_time<T: Send + 'static>(
    patience: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (done, finished) = channel();
    std::thread::spawn(move || {
        // Nobody is waiting where the work ran out of patience.
        let _ = done.send(work());
    });
    finished.recv_timeout(patience).ok()
}

/// Up to [`MOST_READ`] bytes of the regular file at `path`.
fn read_capped(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = open_regular(path)?.ok_or_else(|| std::io::Error::other("not a regular file"))?;
    capped(file)
}

/// Up to [`MOST_READ`] bytes of `file`.
fn capped(file: std::fs::File) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(MOST_READ).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The file at `path` opened for reading, where it is a regular file.
///
/// It is opened without waiting for a writer, which opening a FIFO otherwise
/// does, and asked what it is on the handle rather than at the path, so a
/// file swapped for a pipe after it was looked at is refused too. On a
/// regular file the flag changes nothing.
fn open_regular(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    use std::os::unix::fs::OpenOptionsExt;
    // The flag's bits are a small positive number, so they fit an `i32`; were
    // they not to, opening without it would still refuse a FIFO afterwards,
    // only after waiting for a writer.
    let nonblock = i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).unwrap_or(0);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nonblock)
        .open(path)?;
    Ok(file.metadata()?.is_file().then_some(file))
}

/// A file in a directory of its own under the temporary directory, new,
/// readable by the operator alone and under a name nobody can guess, which is
/// removed with what is in it when it goes, whether or not anything was
/// written there.
///
/// Its own directory rather than a name in the temporary directory itself:
/// on a `/tmp` other users share, a name they could guess is one they could
/// plant a link at, which the image written there, by Niobe or by the
/// program handed the path, would go through to whatever it leads to.
struct Scratch {
    dir: PathBuf,
    file: PathBuf,
}

impl Scratch {
    fn new(extension: &str) -> std::io::Result<Self> {
        let dir = crate::settings::new_private_dir(&std::env::temp_dir(), "niobe-image")?;
        let file = dir.join(format!("image.{extension}"));
        Ok(Self { dir, file })
    }

    fn path(&self) -> &Path {
        &self.file
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    /// How long a stand-in program, and a fetch, is waited for. Each is a
    /// `sh`, which takes seconds to start on a loaded Mac, and the ten
    /// [`PATIENCE`] gives `osascript` have run out there. Nothing here hangs,
    /// so a passing test waits no longer for this being long.
    const STAND_IN_PATIENCE: Duration = Duration::from_secs(60);

    fn fetcher(root: &Path, readers: Vec<Reader>) -> Fetcher {
        Fetcher {
            root: root.to_path_buf(),
            home: Some(PathBuf::from("/home/me")),
            readers,
            text_readers: Vec::new(),
            shrinker: None,
            patience: STAND_IN_PATIENCE,
        }
    }

    /// A stand-in clipboard reader: `sh` running `script`, with the file it
    /// is to write, where it writes one, as `$1`.
    fn sh(script: &str, output: Output) -> Reader {
        Reader {
            program: "sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                script.to_owned(),
                "sh".to_owned(),
                FILE.to_owned(),
            ],
            output,
        }
    }

    fn wrote_png(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, PNG).expect("the image is written");
        path
    }

    #[test]
    fn a_pasted_path_is_read_where_the_session_and_the_operator_would_read_it() {
        let fetcher = fetcher(Path::new("/repo"), Vec::new());
        assert_eq!(fetcher.resolve("shot.png"), PathBuf::from("/repo/shot.png"));
        assert_eq!(
            fetcher.resolve("/tmp/shot.png"),
            PathBuf::from("/tmp/shot.png")
        );
        assert_eq!(
            fetcher.resolve("~/shot.png"),
            PathBuf::from("/home/me/shot.png")
        );
    }

    #[test]
    fn an_image_file_is_read_and_anything_else_is_refused_in_words() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let fetcher = fetcher(dir.path(), Vec::new());
        wrote_png(dir.path(), "shot.png");
        std::fs::write(dir.path().join("notes.png"), "text").expect("the file is written");

        let image = fetcher
            .fetch(&Source::File("shot.png".to_owned()))
            .expect("a PNG is an image");
        assert_eq!(image.data(), PNG);

        assert_eq!(
            fetcher.fetch(&Source::File("notes.png".to_owned())),
            Err("it is not a PNG, JPEG, GIF or WebP image".to_owned())
        );
        let missing = fetcher
            .fetch(&Source::File("gone.png".to_owned()))
            .expect_err("there is no such file");
        assert!(missing.starts_with("cannot read "), "{missing}");
        std::fs::create_dir(dir.path().join("folder.png")).expect("the directory is made");
        let folder = fetcher
            .fetch(&Source::File("folder.png".to_owned()))
            .expect_err("a directory is not an image");
        assert!(folder.ends_with("folder.png is not a file"), "{folder}");
    }

    #[test]
    fn the_clipboard_is_read_from_the_first_reader_that_has_an_image() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let image = wrote_png(dir.path(), "copied.png");
        let fetcher = fetcher(
            dir.path(),
            vec![
                sh("exit 1", Output::Bytes),
                sh(&format!("cat '{}'", image.display()), Output::Bytes),
            ],
        );

        let read = fetcher
            .fetch(&Source::Clipboard)
            .expect("the second reader has one");
        assert_eq!(read.data(), PNG);
    }

    /// A fetcher whose clipboard's text is read by `readers` alone.
    fn text_fetcher(readers: Vec<Reader>) -> Fetcher {
        Fetcher {
            text_readers: readers,
            ..fetcher(Path::new("/repo"), Vec::new())
        }
    }

    #[test]
    fn the_clipboards_text_is_read_from_the_first_reader_that_has_some_and_refused_where_not_text()
    {
        let read = text_fetcher(vec![
            sh("exit 1", Output::Bytes),
            sh("printf 'copied\\n'", Output::Bytes),
        ])
        .text();
        assert_eq!(read, Ok("copied\n".to_owned()));

        let empty = text_fetcher(vec![sh("true", Output::Bytes)]).text();
        assert_eq!(empty, Err("there is no text on the clipboard".to_owned()));

        let binary = text_fetcher(vec![sh("printf '\\377\\376'", Output::Bytes)]).text();
        assert_eq!(binary, Err("what it holds is not text".to_owned()));

        let missing = text_fetcher(vec![Reader::new(
            "niobe-no-such-program",
            &[],
            Output::Bytes,
        )])
        .text();
        assert_eq!(
            missing,
            Err(
                "reading the clipboard needs `niobe-no-such-program`, and none is installed"
                    .to_owned()
            )
        );
        let nowhere = text_fetcher(Vec::new()).text();
        assert!(nowhere.is_err_and(|why| why.contains("names a display")));
    }

    #[test]
    fn the_clipboards_text_is_read_by_the_programs_of_the_display_named() {
        let programs = |macos, wayland: Option<&str>, display: Option<&str>| {
            text_readers_for(macos, wayland.map(OsStr::new), display.map(OsStr::new))
                .into_iter()
                .map(|reader| reader.program)
                .collect::<Vec<_>>()
        };
        assert_eq!(programs(true, Some("w"), Some(":0")), ["pbpaste"]);
        assert_eq!(programs(false, Some("wayland-1"), None), ["wl-paste"]);
        assert_eq!(programs(false, None, Some(":0")), ["xclip", "xsel"]);
        assert_eq!(programs(false, Some(""), Some("")), Vec::<String>::new());
    }

    #[test]
    fn a_text_read_is_handed_back_later_never_waited_on() {
        let mut clipboard =
            Clipboard::with(text_fetcher(vec![sh("printf 'later'", Output::Bytes)]));
        clipboard.read_text();
        let started = std::time::Instant::now();
        let read = loop {
            if let Some(read) = clipboard.text_read() {
                break read;
            }
            assert!(started.elapsed() < STAND_IN_PATIENCE, "never handed back");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(read, Ok("later".to_owned()));
        assert_eq!(clipboard.text_read(), None, "once");
    }

    #[test]
    fn a_reader_that_writes_a_file_and_one_that_names_a_file_are_both_read() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let image = wrote_png(dir.path(), "copied.png");

        let writes = fetcher(
            dir.path(),
            vec![sh(
                &format!("cp '{}' \"$1\"", image.display()),
                Output::File,
            )],
        );
        assert_eq!(
            writes.fetch(&Source::Clipboard).map(|i| i.data().to_vec()),
            Ok(PNG.to_vec())
        );

        let names = fetcher(
            dir.path(),
            vec![sh(&format!("echo '{}'", image.display()), Output::Path)],
        );
        assert_eq!(
            names.fetch(&Source::Clipboard).map(|i| i.data().to_vec()),
            Ok(PNG.to_vec())
        );
    }

    #[test]
    fn a_file_named_on_the_clipboard_is_read_by_its_name_as_written() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let image = wrote_png(dir.path(), r"Screen Shot \1.png");
        let fetcher = fetcher(
            dir.path(),
            vec![sh(
                &format!("printf '%s\\n' '{}'", image.display()),
                Output::Path,
            )],
        );
        assert_eq!(
            fetcher.fetch(&Source::Clipboard).map(|i| i.data().to_vec()),
            Ok(PNG.to_vec())
        );
    }

    #[test]
    fn a_file_named_on_the_clipboard_that_is_no_image_is_no_image_on_the_clipboard() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let fetcher = fetcher(dir.path(), vec![sh("echo /etc/hosts", Output::Path)]);
        assert_eq!(
            fetcher.fetch(&Source::Clipboard),
            Err("there is no image on the clipboard".to_owned())
        );
    }

    #[test]
    fn a_pipe_named_on_the_clipboard_is_refused_rather_than_waited_on() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let pipe = dir.path().join("copied.png");
        mkfifo(&pipe);
        let fetcher = fetcher(
            dir.path(),
            vec![sh(&format!("echo '{}'", pipe.display()), Output::Path)],
        );

        assert_eq!(
            fetcher.fetch(&Source::Clipboard),
            Err(format!("{} is not a file", pipe.display()))
        );
    }

    /// Makes a FIFO at `path`.
    fn mkfifo(path: &Path) {
        let made = Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "the pipe is made");
    }

    #[test]
    fn a_file_swapped_for_a_pipe_as_it_is_read_is_refused_rather_than_waited_on() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = tempfile::tempdir().expect("a scratch directory");
        let image = wrote_png(dir.path(), "image");
        let pipe = dir.path().join("pipe");
        mkfifo(&pipe);
        let dropped = dir.path().join("shot.png");
        std::fs::copy(&image, &dropped).expect("the image is dropped");
        // The dropped path is put back as the image and as the pipe in turn,
        // each by a rename, so a read that looked at the path once and opened
        // it again finds the pipe where it looked at the image.
        let stop = Arc::new(AtomicBool::new(false));
        let swapping = {
            let (stop, dir, dropped) =
                (Arc::clone(&stop), dir.path().to_path_buf(), dropped.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    for (source, staged) in [(&image, "staged-image"), (&pipe, "staged-pipe")] {
                        let staged = dir.join(staged);
                        let _ = std::fs::remove_file(&staged);
                        std::fs::hard_link(source, &staged).expect("the link is made");
                        std::fs::rename(&staged, &dropped).expect("the path is swapped");
                    }
                }
            })
        };
        let (done, finished) = channel();
        let fetcher = fetcher(dir.path(), Vec::new());
        std::thread::spawn(move || {
            let started = Instant::now();
            let mut outcomes = Vec::new();
            while started.elapsed() < Duration::from_secs(2) {
                outcomes.push(fetcher.fetch(&Source::File("shot.png".to_owned())));
            }
            let _ = done.send(outcomes);
        });

        // A read that waits on the pipe waits for ever; a reader that reads
        // and refuses ends a moment after the two seconds above, however a
        // loaded machine holds up its opens, so the wait here is long.
        let outcomes = finished.recv_timeout(Duration::from_secs(30));
        stop.store(true, Ordering::Relaxed);
        swapping.join().expect("the swapping thread ends");
        let outcomes = outcomes.expect("no read waited on the pipe");
        for outcome in outcomes {
            match outcome {
                Ok(read) => assert_eq!(read.data(), PNG),
                Err(refused) => assert!(refused.ends_with("shot.png is not a file"), "{refused}"),
            }
        }
    }

    #[test]
    fn a_read_that_does_not_end_is_given_up_on_at_its_patience() {
        let (release, held) = channel::<()>();
        let patience = Duration::from_millis(300);

        let asked = Instant::now();
        let given_up = in_time(patience, move || held.recv().is_ok());

        assert_eq!(given_up, None);
        assert!(
            asked.elapsed() < patience + Duration::from_secs(5),
            "it took {:?}",
            asked.elapsed()
        );
        drop(release);
        assert_eq!(in_time(STAND_IN_PATIENCE, || 7), Some(7));
    }

    /// Whether the process `pid` names is still running, waiting up to a
    /// second for one that was just killed to go.
    fn still_running(pid: &str) -> bool {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(1) {
            let alive = Command::new("kill")
                .args(["-0", pid])
                .stderr(Stdio::null())
                .status()
                .expect("kill runs");
            if !alive.success() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    #[test]
    fn a_reader_that_leaves_its_output_open_is_stopped_in_time_with_all_it_started() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let started = dir.path().join("started");
        let mut fetcher = fetcher(
            dir.path(),
            vec![sh(
                &format!("sleep 300 & echo $! > '{}'; exit 0", started.display()),
                Output::Bytes,
            )],
        );
        fetcher.patience = PATIENCE;

        let asked = Instant::now();
        let fetched = fetcher.fetch(&Source::Clipboard);

        assert!(
            asked.elapsed() < PATIENCE + Duration::from_secs(1),
            "it took {:?}",
            asked.elapsed()
        );
        assert_eq!(
            fetched,
            Err("`sh` had not read the clipboard after 10s, and was stopped".to_owned())
        );
        let sleep = std::fs::read_to_string(&started).expect("the reader said what it started");
        assert!(
            !still_running(sleep.trim()),
            "sleep {sleep} is still running"
        );
    }

    #[test]
    fn a_reader_that_does_not_end_is_stopped_and_named() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let mut fetcher = fetcher(
            dir.path(),
            vec![sh("sleep 300", Output::Bytes), sh("exit 1", Output::Bytes)],
        );
        fetcher.patience = Duration::from_millis(300);

        assert_eq!(
            fetcher.fetch(&Source::Clipboard),
            Err("`sh` had not read the clipboard after 300ms, and was stopped".to_owned())
        );
    }

    #[test]
    fn a_clipboard_with_no_reader_installed_says_which_it_needs() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let fetcher = fetcher(
            dir.path(),
            vec![
                Reader::new("niobe-no-such-reader-a", &[], Output::Bytes),
                Reader::new("niobe-no-such-reader-b", &[], Output::Bytes),
            ],
        );
        assert_eq!(
            fetcher.fetch(&Source::Clipboard),
            Err("reading the clipboard needs `niobe-no-such-reader-a` or \
                 `niobe-no-such-reader-b`, and none is installed"
                .to_owned())
        );
    }

    fn reader_names(macos: bool, wayland: Option<&str>, display: Option<&str>) -> Vec<String> {
        readers_for(macos, wayland.map(OsStr::new), display.map(OsStr::new))
            .iter()
            .map(|reader| reader.program.clone())
            .collect()
    }

    #[test]
    fn a_linux_reader_is_asked_only_where_its_display_server_is_running() {
        assert_eq!(
            reader_names(false, None, Some(":0")),
            ["xclip"],
            "wl-paste with WAYLAND_DISPLAY unset connects to wayland-0, \
             another session's clipboard over SSH"
        );
        assert_eq!(reader_names(false, Some("wayland-0"), None), ["wl-paste"]);
        assert_eq!(
            reader_names(false, Some("wayland-0"), Some(":0")),
            ["wl-paste", "xclip"]
        );
        assert_eq!(
            reader_names(false, Some(""), Some("")),
            Vec::<String>::new(),
            "an empty variable names no display"
        );
        assert_eq!(reader_names(true, None, None), ["osascript", "osascript"]);
    }

    #[test]
    fn a_session_with_no_display_to_read_says_so_rather_than_that_the_clipboard_is_empty() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let fetcher = fetcher(dir.path(), readers_for(false, None, None));
        let refused = fetcher
            .fetch(&Source::Clipboard)
            .expect_err("there is no clipboard to read");
        assert!(refused.contains("WAYLAND_DISPLAY"), "{refused}");
        assert!(refused.contains("DISPLAY"), "{refused}");
    }

    /// A PNG whose encoding is just over what a model takes.
    fn too_large() -> Vec<u8> {
        let mut data = PNG.to_vec();
        data.resize(MAX_ENCODED_BYTES / 4 * 3 + 1, 0);
        data
    }

    #[test]
    fn an_image_too_large_to_send_is_shrunk_where_something_can_shrink_it() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let small = wrote_png(dir.path(), "small.png");
        let big = dir.path().join("big.png");
        std::fs::write(&big, too_large()).expect("the image is written");
        let mut fetcher = fetcher(dir.path(), Vec::new());
        fetcher.shrinker = Some(Reader {
            program: "sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                format!("test -s \"$1\" && cp '{}' \"$2\"", small.display()),
                "sh".to_owned(),
                INPUT.to_owned(),
                FILE.to_owned(),
            ],
            output: Output::File,
        });

        let image = fetcher
            .fetch(&Source::File("big.png".to_owned()))
            .expect("the shrunk image fits");
        assert_eq!(image.data(), PNG);
    }

    #[test]
    fn an_image_still_too_large_at_one_edge_is_shrunk_further() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let small = wrote_png(dir.path(), "small.png");
        let big = dir.path().join("big.png");
        std::fs::write(&big, too_large()).expect("the image is written");
        let tried = dir.path().join("tried");
        let mut fetcher = fetcher(dir.path(), Vec::new());
        // Hands back the image as large as it came until the last edge.
        fetcher.shrinker = Some(Reader {
            program: "sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                format!(
                    "echo \"$3\" >> '{}'; if [ \"$3\" = 1024 ]; then cp '{}' \"$2\"; \
                     else cp \"$1\" \"$2\"; fi",
                    tried.display(),
                    small.display()
                ),
                "sh".to_owned(),
                INPUT.to_owned(),
                FILE.to_owned(),
                EDGE.to_owned(),
            ],
            output: Output::File,
        });

        let image = fetcher
            .fetch(&Source::File("big.png".to_owned()))
            .expect("the last edge fits");

        assert_eq!(image.data(), PNG);
        let tried = std::fs::read_to_string(&tried).expect("the edges were recorded");
        assert_eq!(tried.lines().collect::<Vec<_>>(), ["2576", "1568", "1024"]);
    }

    #[test]
    fn an_image_shorter_than_an_edge_is_never_enlarged_to_it() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let small = wrote_png(dir.path(), "small.png");
        // A PNG 2000 pixels wide and 1000 high, its encoding over the limit.
        let mut data = PNG.to_vec();
        data.extend_from_slice(&2000_u32.to_be_bytes());
        data.extend_from_slice(&1000_u32.to_be_bytes());
        data.resize(MAX_ENCODED_BYTES / 4 * 3 + 1, 0);
        std::fs::write(dir.path().join("big.png"), data).expect("the image is written");
        let tried = dir.path().join("tried");
        let mut fetcher = fetcher(dir.path(), Vec::new());
        fetcher.shrinker = Some(Reader {
            program: "sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                format!(
                    "echo \"$3\" >> '{}'; if [ \"$3\" = 1024 ]; then cp '{}' \"$2\"; \
                     else cp \"$1\" \"$2\"; fi",
                    tried.display(),
                    small.display()
                ),
                "sh".to_owned(),
                INPUT.to_owned(),
                FILE.to_owned(),
                EDGE.to_owned(),
            ],
            output: Output::File,
        });

        fetcher
            .fetch(&Source::File("big.png".to_owned()))
            .expect("the last edge fits");

        // `sips -Z` enlarges an image shorter than the edge it is given, which
        // spends tokens on pixels nobody took.
        let tried = std::fs::read_to_string(&tried).expect("the edges were recorded");
        assert_eq!(tried.lines().collect::<Vec<_>>(), ["2000", "1568", "1024"]);
    }

    #[test]
    fn an_image_too_large_to_send_is_refused_for_its_size_where_nothing_shrinks_it() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        std::fs::write(dir.path().join("big.png"), too_large()).expect("the image is written");
        let mut fetcher = fetcher(dir.path(), Vec::new());
        let refused = fetcher
            .fetch(&Source::File("big.png".to_owned()))
            .expect_err("nothing shrinks it");
        assert!(
            refused.starts_with("the image is 5.0 MB encoded"),
            "{refused}"
        );

        fetcher.shrinker = Some(Reader::new("false", &[], Output::File));
        assert_eq!(
            fetcher.fetch(&Source::File("big.png".to_owned())),
            Err(refused),
            "a shrinker that fails leaves the size as the reason"
        );
    }

    #[test]
    fn a_reader_leaves_no_file_behind() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let record = dir.path().join("wrote-to");
        let fetcher = fetcher(
            dir.path(),
            vec![sh(
                &format!("echo \"$1\" > '{}'; echo x > \"$1\"", record.display()),
                Output::File,
            )],
        );

        let _ = fetcher.fetch(&Source::Clipboard);

        let written = std::fs::read_to_string(&record).expect("the reader said where it wrote");
        assert!(
            !Path::new(written.trim()).exists(),
            "{written} is still there"
        );
    }

    #[test]
    fn a_fetch_arrives_through_drain_without_being_waited_on() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        wrote_png(dir.path(), "shot.png");
        let mut clipboard = Clipboard::with(fetcher(dir.path(), Vec::new()));

        clipboard.fetch(&Source::File("shot.png".to_owned()));

        let started = Instant::now();
        let mut fetched = Vec::new();
        while fetched.is_empty() {
            assert!(started.elapsed() < STAND_IN_PATIENCE, "it never came");
            fetched = clipboard.drain();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            matches!(fetched.as_slice(), [Fetched { source: Source::File(path), image: Ok(_) }] if path == "shot.png"),
            "{fetched:?}"
        );
    }

    /// A whole PNG of one red pixel, as `zlib` and the PNG chunk layout
    /// write it.
    const RED_PIXEL_PNG: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\x38\x21\x27\xf7\x1f\x00\x04\xba\x02\x04\x3e\x57\x1f\xc7\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";

    /// The picture an attached image is drawn as is decoded where it was
    /// fetched, off the loop that draws the screen.
    #[test]
    fn a_fetched_image_arrives_with_the_picture_it_is_drawn_as() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        std::fs::write(dir.path().join("red.png"), RED_PIXEL_PNG).expect("the image is written");
        let mut clipboard = Clipboard::with(fetcher(dir.path(), Vec::new()));

        clipboard.fetch(&Source::File("red.png".to_owned()));

        let started = Instant::now();
        let mut fetched = Vec::new();
        while fetched.is_empty() {
            assert!(started.elapsed() < STAND_IN_PATIENCE, "it never came");
            fetched = clipboard.drain();
            std::thread::sleep(Duration::from_millis(5));
        }
        let [
            Fetched {
                image: Ok(image), ..
            },
        ] = fetched.as_slice()
        else {
            panic!("{fetched:?}");
        };
        let thumbnail = image.thumbnail().expect("a whole PNG decodes");
        assert_eq!(thumbnail.pixel(0, 0), [200, 30, 30, 255]);
    }

    /// Links planted in the temporary directory, removed when dropped.
    struct Planted(Vec<PathBuf>);

    impl Drop for Planted {
        fn drop(&mut self) {
            for link in &self.0 {
                let _ = std::fs::remove_file(link);
            }
        }
    }

    /// The image handed to the shrinker is written where nobody else can have
    /// put anything first: on a `/tmp` other users share, a link planted at a
    /// name they could guess would have the operator's image written through
    /// it, over any file of the operator's it leads to.
    #[test]
    fn an_image_handed_to_the_shrinker_is_not_written_through_a_planted_link() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let target = dir.path().join("target");
        std::fs::write(&target, "").expect("the target is written");
        let planted = Planted(
            (0..4096)
                .map(|n| {
                    std::env::temp_dir()
                        .join(format!("niobe-image-{}-{n}.image", std::process::id()))
                })
                .filter(|link| std::os::unix::fs::symlink(&target, link).is_ok())
                .collect(),
        );
        let refusing = Reader {
            program: "sh".to_owned(),
            args: vec!["-c".to_owned(), "exit 1".to_owned()],
            output: Output::File,
        };

        let shrunk = shrink(&refusing, &too_large(), STAND_IN_PATIENCE);

        assert_eq!(shrunk, None);
        assert!(!planted.0.is_empty(), "no link could be planted");
        assert_eq!(
            std::fs::read(&target).expect("the target is there").len(),
            0,
            "the image was written through a planted link"
        );
    }
}
