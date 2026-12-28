// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Standard base64 with padding, which is how the CLI's protocol carries the
//! bytes of an image, both ways: an image the operator attached, and one a
//! tool returned.
//!
//! Written here rather than taken from a crate: it is an encoder and a
//! decoder of a dozen lines each, and every crate in the tree is one the release has to carry and the
//! dependency check has to allow.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// `bytes` in standard base64, padded, with no line breaks: the protocol
/// takes the string whole.
pub(crate) fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(niobe_core::image::encoded_len(bytes.len()));
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let sextet = |shift: u32| char::from(ALPHABET[((n >> shift) & 0x3f) as usize]);
        out.push(sextet(18));
        out.push(sextet(12));
        out.push(if chunk.len() > 1 { sextet(6) } else { '=' });
        out.push(if chunk.len() > 2 { sextet(0) } else { '=' });
    }
    out
}

/// The bytes standard base64 `text` holds, or `None` where it is longer than
/// `most` characters or is not base64: a character outside the alphabet, or
/// a length padding cannot end. Line breaks are not base64 here: the
/// protocol carries the string whole.
pub(crate) fn decode(text: &str, most: usize) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    if text.len() > most || !text.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let last = text.len() / 4;
    for (at, quad) in text.as_chunks::<4>().0.iter().enumerate() {
        let padding = quad.iter().rev().take_while(|&&c| c == b'=').count();
        if padding > 2 || (padding > 0 && at + 1 != last) {
            return None;
        }
        let mut n = 0u32;
        for &c in &quad[..4 - padding] {
            n = (n << 6) | u32::from(sextet_of(c)?);
        }
        n <<= 6 * padding as u32;
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&bytes[..3 - padding]);
    }
    Some(out)
}

fn sextet_of(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rfc_4648_test_vectors_decode_as_the_rfc_gives_them() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(
                decode(encoded, 64).as_deref(),
                Some(plain.as_bytes()),
                "{encoded:?}"
            );
        }
    }

    #[test]
    fn every_byte_value_reads_back_as_it_was_encoded() {
        let every: Vec<u8> = (0..=255).collect();
        assert_eq!(decode(&encode(&every), 1024), Some(every));
    }

    #[test]
    fn what_is_not_base64_or_is_longer_than_allowed_decodes_to_nothing() {
        for text in ["Zg=", "Z===", "Zg==Zm8=", "Zm9v\n", "Zm-v", "Zm9v YmFy"] {
            assert_eq!(decode(text, 64), None, "{text:?}");
        }
        assert_eq!(decode("Zm9vYmFy", 7), None);
        assert!(decode("Zm9vYmFy", 8).is_some());
    }

    #[test]
    fn the_rfc_4648_test_vectors_encode_as_the_rfc_gives_them() {
        let vectors = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, encoded) in vectors {
            assert_eq!(encode(plain.as_bytes()), encoded, "{plain:?}");
        }
    }

    #[test]
    fn every_byte_value_uses_the_standard_alphabet() {
        let every: Vec<u8> = (0..=255).collect();
        let encoded = encode(&every);
        assert_eq!(encoded.len(), niobe_core::image::encoded_len(every.len()));
        assert!(encoded.starts_with("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g"));
        assert!(encoded.ends_with("/P3+/w=="), "{encoded}");
    }
}
