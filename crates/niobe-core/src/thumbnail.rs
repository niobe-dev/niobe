// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A small picture of an image, for a terminal to draw.
//!
//! An image reaches the session whole — attached to a prompt, or read by the
//! agent's tool — and is megabytes a screenshot. What the shell draws of it is
//! a few dozen cells, so it is shrunk once, where it arrives, and only that is
//! carried in an event and kept in the store. It is made here, beside
//! [`crate::image`], because a bridge makes one of what its agent read and the
//! shell of what the operator attached, and neither may depend on the other.
//!
//! It is shrunk twice, because terminals draw two ways. One that draws only
//! coloured cells gets two pixels to a cell, and [`MAX_SIDE`] pixels a side is
//! more than those hold. One that draws an image's own pixels in those cells
//! fits hundreds, and a picture of 48 enlarged to fill them is a blur, so an
//! image larger than that is made [`Sharp`] too. That one is the session's
//! while it runs and is in no record of it: a session read back draws the
//! thumbnail, and the store holds a few kilobytes an image whatever the
//! terminal.
//!
//! An image opened to be looked at on its own has a pane to itself rather than
//! a few rows of a transcript, so it is kept [`Large`]: the same two
//! pictures, each of more pixels, and in no record at all.
//!
//! Only PNG and JPEG are decoded: screenshots and photographs, which is what
//! an operator attaches and an agent reads. A GIF or a WebP has no picture and
//! is shown as its placeholder.

use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::image::{MediaType, dimensions};

/// The most pixels a thumbnail is on either side.
pub const MAX_SIDE: u16 = 48;

/// The most pixels a [`Sharp`] picture is across, and [`SHARP_HEIGHT`] down:
/// what forty columns and ten rows hold on a display of two device pixels to
/// a point, in cells of 18 by 42, which is as large as the shell draws one.
/// More would be thrown away by the terminal.
pub const SHARP_WIDTH: u16 = 720;

/// The most pixels a [`Sharp`] picture is down: see [`SHARP_WIDTH`].
pub const SHARP_HEIGHT: u16 = 420;

/// The most pixels a [`Large`] picture's halves are across, one to a column:
/// a wider pane draws them enlarged.
pub const LARGE_WIDTH: u16 = 240;

/// The most pixels a [`Large`] picture's halves are down: eighty rows of two.
pub const LARGE_HEIGHT: u16 = 160;

/// The most pixels a [`Large`] picture's [`Sharp`] one is across: twice
/// [`SHARP_WIDTH`], about as many as a laptop's display is points across, so
/// that a screenshot of all of it is drawn near the size it was taken at.
pub const LARGE_SHARP_WIDTH: u16 = 2 * SHARP_WIDTH;

/// The most pixels a [`Large`] picture's [`Sharp`] one is down.
pub const LARGE_SHARP_HEIGHT: u16 = 2 * SHARP_HEIGHT;

/// The most bytes a [`Large`] picture's [`Sharp`] one is, since the terminal
/// is sent it whole between two frames: a screenshot of text came to some 330
/// KiB and a photograph to 615. One that compresses so badly as to pass it is
/// kept at [`SHARP_WIDTH`] by [`SHARP_HEIGHT`] instead, which is under it
/// whatever it shows.
const MOST_LARGE_BYTES: usize = 1536 * 1024;

/// The most pixels an image may hold to be decoded at all: its decoded
/// pixels are held whole while it is shrunk, four bytes each, and an image
/// that says it is larger is either a decompression bomb or more than any
/// model was sent.
pub const MAX_DECODED_PIXELS: u64 = 24_000_000;

/// A picture of an image at most [`MAX_SIDE`] pixels a side, each pixel its
/// red, green, blue and opacity, and the same picture [`Sharp`] where the
/// image held more than that.
///
/// Only [`Thumbnail::of`] and a record that holds as many pixels as its sides
/// say make one, so every pixel the sides name is there.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "Recorded", into = "Recorded")]
pub struct Thumbnail {
    pixels: Pixels,
    sharp: Option<Sharp>,
}

/// A picture's pixels, each its red, green, blue and opacity: as many as its
/// sides say, which are at least one each.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Pixels {
    width: u16,
    height: u16,
    rgba: Vec<u8>,
}

impl Pixels {
    /// How many there are across, at least one.
    pub fn width(&self) -> u16 {
        self.width
    }

    /// How many there are down, at least one.
    pub fn height(&self) -> u16 {
        self.height
    }

    /// The pixel at column `x` and row `y`, as red, green, blue and opacity;
    /// transparent black outside the picture.
    pub fn pixel(&self, x: u16, y: u16) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0; 4];
        }
        let at = (usize::from(y) * usize::from(self.width) + usize::from(x)) * 4;
        self.rgba
            .get(at..at + 4)
            .and_then(|pixel| pixel.try_into().ok())
            .unwrap_or([0; 4])
    }

    /// The average of the pixels in `columns` and `rows`, weighted by their
    /// opacity so a transparent one's colour does not tint the rest;
    /// transparent black where those are all outside the picture.
    pub fn average(&self, columns: Range<usize>, rows: Range<usize>) -> [u8; 4] {
        let (width, height) = (usize::from(self.width), usize::from(self.height));
        let within = |range: Range<usize>, most: usize| range.start.min(most)..range.end.min(most);
        average(
            &self.rgba,
            width,
            within(columns, width),
            within(rows, height),
        )
    }
}

// By hand, because the pixels would fill a screen.
impl std::fmt::Debug for Pixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pixels")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// A picture of an image opened on its own, as large as a pane draws one: at
/// most [`LARGE_WIDTH`] by [`LARGE_HEIGHT`] pixels for a terminal that draws
/// coloured cells, and [`Sharp`] at up to [`LARGE_SHARP_WIDTH`] by
/// [`LARGE_SHARP_HEIGHT`] for one that draws an image's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Large {
    pixels: Pixels,
    sharp: Option<Sharp>,
}

impl Large {
    /// The picture of the image `bytes` hold, or `None` where
    /// [`Thumbnail::of`] makes none of them.
    ///
    /// Decoding a large image takes long enough to be seen, so it is never
    /// called where the screen is drawn.
    pub fn of(bytes: &[u8]) -> Option<Self> {
        Some(decoded(bytes, MAX_DECODED_PIXELS)?.large())
    }

    /// Its pixels for coloured cells.
    pub fn pixels(&self) -> &Pixels {
        &self.pixels
    }

    /// The picture for a terminal that draws an image's own pixels; `None`
    /// where the image is no larger than a thumbnail, which enlarged by the
    /// terminal would be a blur, and where it could not be encoded.
    pub fn sharp(&self) -> Option<&Sharp> {
        self.sharp.as_ref()
    }
}

/// The same picture for a terminal that draws an image's own pixels: a PNG
/// at most [`SHARP_WIDTH`] by [`SHARP_HEIGHT`] pixels.
///
/// Always one encoded here: the image's own bytes, which came from a file a
/// tool read, are never what a terminal is handed to decode. Shared rather
/// than copied, since an entry of the transcript is cloned with its pictures.
#[derive(Clone, PartialEq, Eq)]
pub struct Sharp {
    width: u16,
    height: u16,
    png: Arc<[u8]>,
    mark: u32,
}

impl Sharp {
    /// `decoded`, already no larger than one is kept, as a PNG; `None` where
    /// it could not be encoded.
    fn of(decoded: &Decoded) -> Option<Self> {
        let png = decoded.png()?;
        let mut hasher = std::hash::DefaultHasher::new();
        png.hash(&mut hasher);
        Some(Self {
            width: u16::try_from(decoded.width).ok()?,
            height: u16::try_from(decoded.height).ok()?,
            png: png.into(),
            // The low half of the hash; the mark only tells pictures apart.
            mark: hasher.finish() as u32,
        })
    }

    /// Its width in pixels.
    pub fn width(&self) -> u16 {
        self.width
    }

    /// Its height in pixels.
    pub fn height(&self) -> u16 {
        self.height
    }

    /// The picture, as a PNG.
    pub fn png(&self) -> &[u8] {
        &self.png
    }

    /// A number worked out from the picture's bytes, the same for the same
    /// picture and all but certainly another for another.
    pub fn mark(&self) -> u32 {
        self.mark
    }
}

// By the mark alone, which stands for the bytes: what an entry of the
// transcript is drawn from is hashed again on every change to a session, and
// a session of pictures would hash megabytes each time.
impl Hash for Sharp {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.mark.hash(state);
    }
}

// By hand, because the bytes would fill a screen.
impl std::fmt::Debug for Sharp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sharp")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.png.len())
            .field("mark", &self.mark)
            .finish()
    }
}

impl Thumbnail {
    /// A thumbnail of the image `bytes` hold, or `None` where they are not a
    /// PNG or a JPEG, do not decode, or say they are larger than
    /// [`MAX_DECODED_PIXELS`].
    pub fn of(bytes: &[u8]) -> Option<Self> {
        Self::of_at_most(bytes, MAX_DECODED_PIXELS)
    }

    fn of_at_most(bytes: &[u8], most: u64) -> Option<Self> {
        Some(decoded(bytes, most)?.thumbnail())
    }

    /// Its pixels, for a terminal that draws coloured cells.
    pub fn pixels(&self) -> &Pixels {
        &self.pixels
    }

    /// Its width in pixels, at least one.
    pub fn width(&self) -> u16 {
        self.pixels.width()
    }

    /// Its height in pixels, at least one.
    pub fn height(&self) -> u16 {
        self.pixels.height()
    }

    /// The pixel at column `x` and row `y`, as red, green, blue and opacity;
    /// transparent black outside the picture.
    pub fn pixel(&self, x: u16, y: u16) -> [u8; 4] {
        self.pixels.pixel(x, y)
    }

    /// The picture at the size a terminal that draws an image's own pixels
    /// shows it. `None` where the image held no more than the thumbnail does,
    /// in one read back from a record, where it could not be encoded, and once
    /// it was let go of: the thumbnail is then all there is to draw.
    pub fn sharp(&self) -> Option<&Sharp> {
        self.sharp.as_ref()
    }

    /// Lets go of the sharp picture, leaving the thumbnail to draw.
    pub fn drop_sharp(&mut self) {
        self.sharp = None;
    }
}

// By hand, because the pixels would fill a screen.
impl std::fmt::Debug for Thumbnail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Thumbnail")
            .field("width", &self.width())
            .field("height", &self.height())
            .field("sharp", &self.sharp)
            .finish_non_exhaustive()
    }
}

/// The image `bytes` hold, decoded whole: `None` where they are not a PNG or
/// a JPEG, do not decode, or their header says more than `most` pixels, which
/// is read before anything is decoded.
fn decoded(bytes: &[u8], most: u64) -> Option<Decoded> {
    let (width, height) = dimensions(bytes)?;
    if u64::from(width).saturating_mul(u64::from(height)) > most {
        return None;
    }
    match MediaType::sniff(bytes)? {
        MediaType::Png => decode_png(bytes),
        MediaType::Jpeg => decode_jpeg(bytes),
        MediaType::Gif | MediaType::Webp => None,
    }
}

/// An image decoded whole, four bytes a pixel.
struct Decoded {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

impl Decoded {
    /// The picture as a terminal draws it, both ways: see [`Sharp`]. The
    /// small one is shrunk from the sharp one rather than from the image, so
    /// that the image's millions of pixels are gone over once.
    fn thumbnail(self) -> Thumbnail {
        if self.fits(MAX_SIDE, MAX_SIDE) {
            return Thumbnail {
                pixels: self.pixels(),
                sharp: None,
            };
        }
        let sharp = self.within(SHARP_WIDTH, SHARP_HEIGHT);
        Thumbnail {
            sharp: Sharp::of(&sharp),
            pixels: sharp.within(MAX_SIDE, MAX_SIDE).pixels(),
        }
    }

    /// The picture as a pane of its own draws it, both ways: see [`Large`].
    fn large(self) -> Large {
        if self.fits(MAX_SIDE, MAX_SIDE) {
            return Large {
                pixels: self.pixels(),
                sharp: None,
            };
        }
        let whole = self.within(LARGE_SHARP_WIDTH, LARGE_SHARP_HEIGHT);
        let (sharp, kept) = match Sharp::of(&whole) {
            Some(sharp) if sharp.png.len() > MOST_LARGE_BYTES => {
                let smaller = whole.within(SHARP_WIDTH, SHARP_HEIGHT);
                (Sharp::of(&smaller), smaller)
            }
            sharp => (sharp, whole),
        };
        Large {
            pixels: kept.within(LARGE_WIDTH, LARGE_HEIGHT).pixels(),
            sharp,
        }
    }

    /// Whether it is no more than `across` by `down` pixels.
    fn fits(&self, across: u16, down: u16) -> bool {
        self.width <= usize::from(across) && self.height <= usize::from(down)
    }

    /// The picture at most `across` by `down` pixels: itself where it fits,
    /// and shrunk to fit otherwise.
    fn within(self, across: u16, down: u16) -> Self {
        match self.fits(across, down) {
            true => self,
            false => self.shrunk(usize::from(across), usize::from(down)),
        }
    }

    /// These pixels as they are, no more than a `u16` a side.
    fn pixels(self) -> Pixels {
        Pixels {
            width: u16::try_from(self.width).unwrap_or(u16::MAX),
            height: u16::try_from(self.height).unwrap_or(u16::MAX),
            rgba: self.rgba,
        }
    }

    /// These pixels as a PNG, without their opacity where every one is
    /// opaque, as a screenshot's and a photograph's are: a quarter less to
    /// compress, and to send.
    fn png(&self) -> Option<Vec<u8>> {
        let pixels = self.rgba.as_chunks::<4>().0;
        let opaque = pixels.iter().all(|&[.., a]| a == u8::MAX);
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(
            &mut bytes,
            u32::try_from(self.width).ok()?,
            u32::try_from(self.height).ok()?,
        );
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_color(match opaque {
            true => png::ColorType::Rgb,
            false => png::ColorType::Rgba,
        });
        let mut writer = encoder.write_header().ok()?;
        match opaque {
            true => {
                let rgb: Vec<u8> = pixels.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect();
                writer.write_image_data(&rgb).ok()?;
            }
            false => writer.write_image_data(&self.rgba).ok()?,
        }
        writer.finish().ok()?;
        Some(bytes)
    }

    /// The picture shrunk to fit `across` by `down` pixels, its shape kept,
    /// each pixel the average of the pixels it covers, weighted by their
    /// opacity so a transparent pixel's colour does not tint its neighbours.
    /// Asked only of a picture larger than that on some side.
    fn shrunk(&self, across: usize, down: usize) -> Decoded {
        // Whichever side is furthest over its limit sets the scale.
        let (width, height) = match self.width * down >= self.height * across {
            true => (across, self.height * across / self.width),
            false => (self.width * down / self.height, down),
        };
        let (width, height) = (width.max(1), height.max(1));
        let mut rgba = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            let rows = y * self.height / height
                ..((y + 1) * self.height / height).max(y * self.height / height + 1);
            for x in 0..width {
                let columns = x * self.width / width
                    ..((x + 1) * self.width / width).max(x * self.width / width + 1);
                rgba.extend(average(&self.rgba, self.width, columns, rows.clone()));
            }
        }
        Decoded {
            width,
            height,
            rgba,
        }
    }
}

/// The average of the pixels of `rgba`, `width` of them to a row, that
/// `columns` and `rows` cover, weighted by their opacity.
fn average(rgba: &[u8], width: usize, columns: Range<usize>, rows: Range<usize>) -> [u8; 4] {
    let (mut red, mut green, mut blue, mut opacity, mut count) = (0u64, 0u64, 0u64, 0u64, 0u64);
    for y in rows {
        for x in columns.clone() {
            let at = (y * width + x) * 4;
            let Some(&[r, g, b, a]) = rgba
                .get(at..at + 4)
                .and_then(|p| <&[u8; 4]>::try_from(p).ok())
            else {
                continue;
            };
            let a = u64::from(a);
            red += u64::from(r) * a;
            green += u64::from(g) * a;
            blue += u64::from(b) * a;
            opacity += a;
            count += 1;
        }
    }
    if opacity == 0 || count == 0 {
        return [0; 4];
    }
    let channel = |sum: u64| u8::try_from(sum / opacity).unwrap_or(u8::MAX);
    [
        channel(red),
        channel(green),
        channel(blue),
        u8::try_from(opacity / count).unwrap_or(u8::MAX),
    ]
}

fn decode_png(bytes: &[u8]) -> Option<Decoded> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buffer).ok()?;
    let (width, height) = (
        usize::try_from(frame.width).ok()?,
        usize::try_from(frame.height).ok()?,
    );
    let pixels = width.checked_mul(height)?;
    let samples = buffer.get(..frame.buffer_size())?;
    let rgba: Vec<u8> = match frame.color_type {
        png::ColorType::Rgba => samples.to_vec(),
        png::ColorType::Rgb => samples
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|&[r, g, b]| [r, g, b, u8::MAX])
            .collect(),
        png::ColorType::GrayscaleAlpha => samples
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|&[v, a]| [v, v, v, a])
            .collect(),
        png::ColorType::Grayscale => samples.iter().flat_map(|&v| [v, v, v, u8::MAX]).collect(),
        png::ColorType::Indexed => return None,
    };
    (rgba.len() == pixels * 4).then_some(Decoded {
        width,
        height,
        rgba,
    })
}

fn decode_jpeg(bytes: &[u8]) -> Option<Decoded> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder =
        zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(bytes), options);
    let rgba = decoder.decode().ok()?;
    let (width, height) = decoder.dimensions()?;
    (rgba.len() == width.checked_mul(height)?.checked_mul(4)?).then_some(Decoded {
        width,
        height,
        rgba,
    })
}

/// A thumbnail as the store keeps it: its sides and its pixels in hex, which
/// is half the size of the same bytes as a JSON array of numbers, and nothing
/// of the sharp picture.
#[derive(Serialize, Deserialize)]
struct Recorded {
    width: u16,
    height: u16,
    rgba: String,
}

impl From<Thumbnail> for Recorded {
    fn from(Thumbnail { pixels, .. }: Thumbnail) -> Self {
        let rgba = pixels.rgba.iter().fold(
            String::with_capacity(pixels.rgba.len() * 2),
            |mut hex, byte| {
                hex.push(char::from(HEX[usize::from(byte >> 4)]));
                hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
                hex
            },
        );
        Self {
            width: pixels.width,
            height: pixels.height,
            rgba,
        }
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

impl TryFrom<Recorded> for Thumbnail {
    type Error = String;

    fn try_from(recorded: Recorded) -> Result<Self, Self::Error> {
        let Recorded {
            width,
            height,
            rgba,
        } = recorded;
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            return Err(format!("a thumbnail of {width}×{height} pixels"));
        }
        let digits = rgba.as_bytes();
        let expected = usize::from(width) * usize::from(height) * 4;
        if digits.len() != expected * 2 {
            return Err(format!(
                "a thumbnail of {width}×{height} pixels holding {} hex digits",
                digits.len()
            ));
        }
        let nibble = |digit: u8| match digit {
            b'0'..=b'9' => Ok(digit - b'0'),
            b'a'..=b'f' => Ok(digit - b'a' + 10),
            _ => Err(format!("a thumbnail holding {:?}", char::from(digit))),
        };
        let rgba = digits
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[high, low]| Ok((nibble(high)? << 4) | nibble(low)?))
            .collect::<Result<Vec<u8>, String>>()?;
        Ok(Self {
            pixels: Pixels {
                width,
                height,
                rgba,
            },
            sharp: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG of `width` × `height` pixels, each `paint` of its column and row.
    fn png_of(width: u32, height: u32, paint: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .expect("a header for sides above zero");
        let pixels: Vec<u8> = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| paint(x, y))
            .collect();
        writer
            .write_image_data(&pixels)
            .expect("as many pixels as the sides say");
        writer.finish().expect("an image written whole");
        bytes
    }

    const RED: [u8; 4] = [200, 30, 30, 255];
    const BLUE: [u8; 4] = [30, 30, 200, 255];

    #[test]
    fn an_image_no_larger_than_a_thumbnail_is_kept_pixel_for_pixel() {
        let checker = png_of(8, 6, |x, y| if (x + y) % 2 == 0 { RED } else { BLUE });

        let thumbnail = Thumbnail::of(&checker).expect("a PNG decodes");

        assert_eq!((thumbnail.width(), thumbnail.height()), (8, 6));
        assert_eq!(thumbnail.pixel(0, 0), RED);
        assert_eq!(thumbnail.pixel(1, 0), BLUE);
        assert_eq!(thumbnail.pixel(7, 5), RED);
    }

    #[test]
    fn a_larger_image_shrinks_to_fit_its_longer_side_and_keeps_its_shape() {
        let halves = png_of(960, 480, |x, _| if x < 480 { RED } else { BLUE });

        let thumbnail = Thumbnail::of(&halves).expect("a PNG decodes");

        assert_eq!(
            (thumbnail.width(), thumbnail.height()),
            (MAX_SIDE, MAX_SIDE / 2)
        );
        assert_eq!(thumbnail.pixel(0, 0), RED);
        assert_eq!(thumbnail.pixel(MAX_SIDE / 2 - 1, 10), RED);
        assert_eq!(thumbnail.pixel(MAX_SIDE / 2, 10), BLUE);
        assert_eq!(thumbnail.pixel(MAX_SIDE - 1, MAX_SIDE / 2 - 1), BLUE);
    }

    /// Two source pixels to each of the thumbnail's: an opaque red one and a
    /// transparent green one, whose colour must not turn the red brown.
    #[test]
    fn a_transparent_pixel_thins_what_it_is_shrunk_into_without_tinting_it() {
        let striped = png_of(96, 2, |x, _| if x % 2 == 0 { RED } else { [0, 255, 0, 0] });

        let thumbnail = Thumbnail::of(&striped).expect("a PNG decodes");

        assert_eq!((thumbnail.width(), thumbnail.height()), (48, 1));
        assert_eq!(thumbnail.pixel(3, 0), [200, 30, 30, 127]);
    }

    #[test]
    fn a_jpeg_decodes_into_its_picture() {
        let thumbnail = Thumbnail::of(HALVES_JPEG).expect("a JPEG decodes");

        assert_eq!((thumbnail.width(), thumbnail.height()), (16, 8));
        let [red, _, blue, opacity] = thumbnail.pixel(0, 4);
        assert!(
            red > blue + 100,
            "the left half is red: {red} against {blue}"
        );
        assert_eq!(opacity, 255);
        let [red, _, blue, _] = thumbnail.pixel(15, 4);
        assert!(
            blue > red + 100,
            "the right half is blue: {blue} against {red}"
        );
    }

    #[test]
    fn what_is_not_a_png_or_a_jpeg_or_does_not_decode_has_no_thumbnail() {
        let checker = png_of(8, 6, |_, _| RED);
        let cut = &checker[..checker.len() - 20];
        let gif = b"GIF89a\x08\x00\x06\x00\x00\x00\x00;";

        assert_eq!(Thumbnail::of(cut), None);
        assert_eq!(Thumbnail::of(gif), None);
        assert_eq!(Thumbnail::of(b"not an image"), None);
        assert_eq!(Thumbnail::of(&[]), None);
    }

    /// An image is refused by what its header says, before anything is
    /// decoded: 48 pixels against a limit of 47 and of 48.
    #[test]
    fn an_image_whose_header_says_more_pixels_than_are_decoded_has_no_thumbnail() {
        let image = png_of(8, 6, |_, _| RED);

        assert_eq!(Thumbnail::of_at_most(&image, 47), None);
        assert!(Thumbnail::of_at_most(&image, 48).is_some());
    }

    #[test]
    fn a_thumbnail_reads_back_from_its_record_as_it_was() {
        let thumbnail = Thumbnail::of(&png_of(3, 2, |x, y| [x as u8 * 80, y as u8 * 90, 7, 255]))
            .expect("a PNG decodes");

        let recorded = serde_json::to_string(&thumbnail).expect("a thumbnail serialises");
        let read: Thumbnail = serde_json::from_str(&recorded).expect("its own record reads back");

        assert_eq!(read, thumbnail);
        assert!(recorded.contains(r#""rgba":"000007ff5000"#), "{recorded}");
    }

    #[test]
    fn a_record_whose_pixels_do_not_fill_its_sides_does_not_read_back() {
        for record in [
            r#"{"width":1,"height":1,"rgba":"000000"}"#,
            r#"{"width":1,"height":1,"rgba":"0000000g"}"#,
            r#"{"width":0,"height":1,"rgba":""}"#,
            r#"{"width":49,"height":1,"rgba":""}"#,
        ] {
            assert!(
                serde_json::from_str::<Thumbnail>(record).is_err(),
                "{record}"
            );
        }
    }

    /// A screenshot's worth of pixels, each unlike its neighbours, as text on
    /// a page is.
    fn page(width: u32, height: u32) -> Vec<u8> {
        png_of(width, height, |x, y| match (x / 2 + y / 3) % 2 {
            0 => [20, 20, 24, 255],
            _ => [235, 235, (x % 256) as u8, 255],
        })
    }

    fn sharp_of(bytes: &[u8]) -> Decoded {
        let thumbnail = Thumbnail::of(bytes).expect("a PNG decodes");
        let sharp = thumbnail.sharp().expect("a sharp picture is kept");
        decode_png(sharp.png()).expect("the sharp picture is a PNG")
    }

    /// 1440 × 900 fits 720 × 420 by its height: 900 to 420 and 1440 to 672.
    #[test]
    fn an_image_larger_than_a_thumbnail_is_kept_sharp_at_the_size_it_is_drawn() {
        for ((width, height), kept) in [
            ((1440, 900), (672, 420)),
            ((1440, 480), (720, 240)),
            ((400, 1680), (100, 420)),
            ((300, 200), (300, 200)),
            ((49, 10), (49, 10)),
        ] {
            let sharp = sharp_of(&page(width, height));

            assert_eq!((sharp.width, sharp.height), kept, "{width}×{height}");
        }
    }

    #[test]
    fn a_sharp_picture_no_larger_than_it_may_be_keeps_every_pixel() {
        let sharp = sharp_of(&page(300, 200));

        for (x, y) in [(0, 0), (2, 0), (299, 199), (150, 77)] {
            let at = (y * 300 + x) * 4;
            let painted: [u8; 4] = match (x / 2 + y / 3) % 2 {
                0 => [20, 20, 24, 255],
                _ => [235, 235, (x % 256) as u8, 255],
            };
            assert_eq!(sharp.rgba[at..at + 4], painted, "{x},{y}");
        }
    }

    #[test]
    fn a_sharp_picture_keeps_how_opaque_each_pixel_is() {
        let faded = png_of(100, 60, |x, _| [200, 30, 30, if x < 50 { 255 } else { 64 }]);

        let sharp = sharp_of(&faded);

        assert_eq!(sharp.rgba[..4], [200, 30, 30, 255]);
        assert_eq!(sharp.rgba[99 * 4..100 * 4], [200, 30, 30, 64]);
    }

    /// Its own pixels are all there are, and a terminal asked to enlarge them
    /// would smooth an icon into a blur.
    #[test]
    fn an_image_a_thumbnail_holds_whole_has_no_sharp_picture() {
        let icon = Thumbnail::of(&png_of(48, 48, |_, _| RED)).expect("a PNG decodes");

        assert_eq!(icon.sharp(), None);
    }

    /// 1440 × 900 fits 240 × 160 by its width, a sixth of it and so 150 down,
    /// and 1440 × 840 by its height: 900 to 840 and 1440 to 1344.
    #[test]
    fn an_image_opened_on_its_own_is_kept_as_large_as_a_pane_draws_it() {
        for ((width, height), halves, pixels) in [
            ((1440, 900), (240, 150), (1344, 840)),
            ((2880, 600), (240, 50), (1440, 300)),
            ((300, 200), (240, 160), (300, 200)),
            ((200, 100), (200, 100), (200, 100)),
        ] {
            let large = Large::of(&page(width, height)).expect("a PNG decodes");

            let kept = (large.pixels().width(), large.pixels().height());
            assert_eq!(kept, halves, "{width}×{height}");
            let sharp = large.sharp().expect("larger than a thumbnail");
            assert_eq!((sharp.width(), sharp.height()), pixels, "{width}×{height}");
        }
    }

    #[test]
    fn an_icon_opened_on_its_own_is_its_pixels_and_nothing_sharper() {
        let icon = Large::of(&png_of(48, 32, |x, _| if x < 24 { RED } else { BLUE }))
            .expect("a PNG decodes");

        assert_eq!((icon.pixels().width(), icon.pixels().height()), (48, 32));
        assert_eq!(icon.pixels().pixel(23, 0), RED);
        assert_eq!(icon.pixels().pixel(24, 31), BLUE);
        assert_eq!(icon.sharp(), None);
    }

    /// Noise compresses to about its size, 1440 × 840 × 3 bytes being 3.6 MB.
    #[test]
    fn an_image_that_compresses_badly_is_kept_at_the_size_the_transcript_draws() {
        let noise = |x: u32, y: u32| {
            let n = (y * 1440 + x).wrapping_mul(2_654_435_761);
            let n = (n ^ (n >> 15)).wrapping_mul(2_246_822_519);
            [(n >> 8) as u8, (n >> 16) as u8, (n >> 24) as u8, 255]
        };

        let large = Large::of(&png_of(1440, 840, noise)).expect("a PNG decodes");

        let sharp = large.sharp().expect("larger than a thumbnail");
        assert_eq!((sharp.width(), sharp.height()), (SHARP_WIDTH, SHARP_HEIGHT));
        assert!(sharp.png().len() <= MOST_LARGE_BYTES);
    }

    #[test]
    fn what_has_no_thumbnail_is_not_opened_as_a_picture() {
        let image = png_of(8, 6, |_, _| RED);

        assert_eq!(Large::of(&image[..image.len() - 20]), None);
        assert_eq!(Large::of(b"GIF89a\x08\x00\x06\x00\x00\x00\x00;"), None);
        assert_eq!(Large::of(b"not an image"), None);
    }

    #[test]
    fn pixels_averaged_are_the_colour_of_what_they_cover() {
        let large =
            Large::of(&png_of(4, 2, |x, _| if x < 2 { RED } else { BLUE })).expect("a PNG decodes");

        assert_eq!(large.pixels().average(0..2, 0..2), RED);
        assert_eq!(large.pixels().average(0..4, 0..2), [115, 30, 115, 255]);
        assert_eq!(large.pixels().average(4..9, 0..2), [0; 4], "outside it");
    }

    /// The store is not made to hold what only a running session draws.
    #[test]
    fn a_record_holds_the_thumbnail_and_nothing_of_the_sharp_picture() {
        let mut thumbnail = Thumbnail::of(&page(300, 200)).expect("a PNG decodes");
        assert!(thumbnail.sharp().is_some());

        let recorded = serde_json::to_string(&thumbnail).expect("a thumbnail serialises");
        let read: Thumbnail = serde_json::from_str(&recorded).expect("its own record reads back");

        thumbnail.drop_sharp();
        assert_eq!(read, thumbnail);
        let alone = serde_json::to_string(&thumbnail).expect("a thumbnail serialises");
        assert_eq!(recorded, alone);
    }

    #[test]
    fn a_sharp_pictures_mark_is_its_own() {
        let mark = |height| {
            let thumbnail = Thumbnail::of(&page(300, height)).expect("a PNG decodes");
            thumbnail
                .sharp()
                .map(Sharp::mark)
                .expect("larger than a thumbnail")
        };

        assert_eq!(mark(200), mark(200));
        assert_ne!(mark(200), mark(201));
    }

    #[test]
    fn a_pixel_outside_the_picture_is_transparent() {
        let thumbnail = Thumbnail::of(&png_of(2, 2, |_, _| RED)).expect("a PNG decodes");

        assert_eq!(thumbnail.pixel(2, 0), [0; 4]);
        assert_eq!(thumbnail.pixel(0, 2), [0; 4]);
    }

    /// A picture of 16 × 8 pixels, its left half red and its right half
    /// blue, saved as a JPEG by macOS's `sips` at quality 50 with its
    /// metadata segments left out.
    const HALVES_JPEG: &[u8] = &[
        0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x48, 0x00, 0x48, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x00, 0x08, 0x00, 0x10, 0x03,
        0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01, 0xff, 0xc4, 0x00, 0x1f, 0x00, 0x00,
        0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0xff, 0xc4, 0x00,
        0xb5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05, 0x04, 0x04, 0x00,
        0x00, 0x01, 0x7d, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06,
        0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1,
        0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18,
        0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a,
        0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59,
        0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78,
        0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96,
        0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3,
        0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9,
        0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5,
        0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
        0xff, 0xc4, 0x00, 0x1f, 0x01, 0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08,
        0x09, 0x0a, 0x0b, 0xff, 0xc4, 0x00, 0xb5, 0x11, 0x00, 0x02, 0x01, 0x02, 0x04, 0x04, 0x03,
        0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77, 0x00, 0x01, 0x02, 0x03, 0x11, 0x04,
        0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08,
        0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1,
        0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29,
        0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a,
        0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
        0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
        0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4,
        0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba,
        0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7,
        0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4,
        0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x06, 0x06, 0x06, 0x06,
        0x06, 0x06, 0x0a, 0x06, 0x06, 0x0a, 0x0e, 0x0a, 0x0a, 0x0a, 0x0e, 0x12, 0x0e, 0x0e, 0x0e,
        0x0e, 0x12, 0x17, 0x12, 0x12, 0x12, 0x12, 0x12, 0x17, 0x1c, 0x17, 0x17, 0x17, 0x17, 0x17,
        0x17, 0x1c, 0x1c, 0x1c, 0x1c, 0x1c, 0x1c, 0x1c, 0x1c, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22,
        0x27, 0x27, 0x27, 0x27, 0x27, 0x2c, 0x2c, 0x2c, 0x2c, 0x2c, 0x2c, 0x2c, 0x2c, 0x2c, 0x2c,
        0xff, 0xdb, 0x00, 0x43, 0x01, 0x07, 0x07, 0x07, 0x0b, 0x0a, 0x0b, 0x13, 0x0a, 0x0a, 0x13,
        0x2e, 0x1f, 0x1a, 0x1f, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e,
        0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e,
        0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e,
        0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0x2e, 0xff, 0xdd, 0x00, 0x04, 0x00, 0x01,
        0xff, 0xda, 0x00, 0x0c, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3f, 0x00, 0xe0,
        0x2b, 0x95, 0xae, 0xaa, 0xb9, 0x5a, 0xfa, 0x0e, 0x04, 0xff, 0x00, 0x98, 0x8f, 0xfb, 0x77,
        0xff, 0x00, 0x6e, 0x3e, 0xa3, 0x8c, 0xff, 0x00, 0xe5, 0xc7, 0xfd, 0xbd, 0xff, 0x00, 0xb6,
        0x9f, 0xff, 0xd9,
    ];
}
