// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! A model's id read back from how the provider serving it spells it.
//!
//! Bedrock and Vertex name a model by ids of their own around the one
//! Anthropic's API uses: Bedrock with a region in front (`global.`, `us.`,
//! `eu.`, `jp.`, `au.`), `anthropic.` and sometimes a version after it —
//! `us.anthropic.claude-haiku-4-5-20251001-v1:0` — and Vertex with a date —
//! `claude-opus-4-1@20250805`. The CLI's messages and its bills need not use
//! the same one, so a message is matched to the bill that covers it by the
//! [`Spelling`] both come to, never by the ids as written.
//!
//! An id Anthropic's own API uses has nothing taken off it, a release date
//! included: `claude-haiku-4-5-20251001` is its own spelling.

/// What a model id says once the provider's spelling is taken off: the
/// model as Anthropic's API names it, and the context window it is billed
/// at, if the id selects one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Spelling<'a> {
    model: &'a str,
    window: &'a str,
}

impl<'a> Spelling<'a> {
    /// Reads `id`: a trailing window such as `[1m]` kept apart, then a
    /// Bedrock region and `anthropic.` taken off the front and, only behind
    /// them, a Bedrock version (`-v1`, `-v1:0`) off the end, and a Vertex
    /// `@` and the digits of a date off the end.
    pub fn of(id: &'a str) -> Self {
        let (base, window) = split_window(id);
        let model = match strip_bedrock_prefix(base) {
            Some(rest) => strip_bedrock_version(rest),
            None => strip_vertex_date(base),
        };
        Spelling { model, window }
    }

    /// The model as Anthropic's API names it: `claude-opus-5-5`.
    pub fn model(&self) -> &'a str {
        self.model
    }

    /// The window the id selects, `[1m]`, or nothing where it selects none.
    pub fn window(&self) -> &'a str {
        self.window
    }
}

/// Whether what a record naming `named` spent may be billed under `billed`,
/// another id of the same model: one spelled by the provider serving it, as
/// `us.anthropic.claude-opus-5-5` bills `claude-opus-5-5`, or one with a
/// window selected, as `claude-opus-5[1m]` bills `claude-opus-5` — never an
/// id without the window `named` selects. An id does not bill itself.
pub fn bills(billed: &str, named: &str) -> bool {
    let (billed_as, named_as) = (Spelling::of(billed), Spelling::of(named));
    billed != named
        && billed_as.model == named_as.model
        && (named_as.window.is_empty() || named_as.window == billed_as.window)
}

/// `id` without a trailing `[…]` window, and the window.
fn split_window(id: &str) -> (&str, &str) {
    match id.rfind('[') {
        Some(at) if id.ends_with(']') => id.split_at(at),
        _ => (id, ""),
    }
}

/// `id` after `anthropic.` and any region before it, where it has them.
fn strip_bedrock_prefix(id: &str) -> Option<&str> {
    const VENDOR: &str = "anthropic.";
    if let Some(rest) = id.strip_prefix(VENDOR) {
        return Some(rest);
    }
    let (region, rest) = id.split_once('.')?;
    let region = !region.is_empty()
        && region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    region.then(|| rest.strip_prefix(VENDOR)).flatten()
}

/// `id` without a trailing `-v<digits>` or `-v<digits>:<digits>`.
fn strip_bedrock_version(id: &str) -> &str {
    let Some((head, version)) = id.rsplit_once("-v") else {
        return id;
    };
    let numbered = match version.split_once(':') {
        Some((major, minor)) => all_digits(major) && all_digits(minor),
        None => all_digits(version),
    };
    match numbered {
        true => head,
        false => id,
    }
}

/// `id` without a trailing `@<digits>`.
fn strip_vertex_date(id: &str) -> &str {
    match id.rsplit_once('@') {
        Some((head, date)) if all_digits(date) => head,
        _ => id,
    }
}

fn all_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str) -> &str {
        Spelling::of(id).model()
    }

    #[test]
    fn an_id_anthropics_api_uses_is_its_own_spelling_date_and_all() {
        assert_eq!(model("claude-opus-5-5"), "claude-opus-5-5");
        assert_eq!(
            model("claude-haiku-4-5-20251001"),
            "claude-haiku-4-5-20251001"
        );
        assert_eq!(model("opus-5"), "opus-5");
        assert_eq!(model("gpt-5-codex"), "gpt-5-codex");
    }

    #[test]
    fn a_bedrock_region_vendor_and_version_are_taken_off() {
        assert_eq!(model("us.anthropic.claude-opus-5-5"), "claude-opus-5-5");
        assert_eq!(
            model("us.anthropic.claude-haiku-4-5-20251001-v1:0"),
            "claude-haiku-4-5-20251001"
        );
        assert_eq!(
            model("anthropic.claude-haiku-4-5-20251001-v1:0"),
            "claude-haiku-4-5-20251001"
        );
        assert_eq!(
            model("global.anthropic.claude-opus-4-6-v1"),
            "claude-opus-4-6"
        );
        assert_eq!(model("jp.anthropic.claude-opus-5-5"), "claude-opus-5-5");
    }

    #[test]
    fn a_vertex_date_is_taken_off() {
        assert_eq!(model("claude-opus-4-1@20250805"), "claude-opus-4-1");
    }

    #[test]
    fn a_window_is_kept_apart_whoever_spells_the_model() {
        let spelled = Spelling::of("global.anthropic.claude-opus-4-6-v1[1m]");
        assert_eq!(
            (spelled.model(), spelled.window()),
            ("claude-opus-4-6", "[1m]")
        );
        let plain = Spelling::of("claude-opus-5[1m]");
        assert_eq!((plain.model(), plain.window()), ("claude-opus-5", "[1m]"));
        assert_eq!(Spelling::of("claude-opus-5[1m").window(), "");
    }

    /// Only what a provider's spelling is made of is taken off: a version or
    /// a date behind no Bedrock vendor, and a vendor that is not Anthropic,
    /// stay.
    #[test]
    fn what_only_looks_like_a_providers_spelling_is_left_alone() {
        assert_eq!(model("claude-opus-5-v1:0"), "claude-opus-5-v1:0");
        assert_eq!(model("us.meta.llama-4-v1:0"), "us.meta.llama-4-v1:0");
        assert_eq!(
            model("US.anthropic.claude-opus-5"),
            "US.anthropic.claude-opus-5"
        );
        assert_eq!(model("us.anthropic.claude-opus-5-vx"), "claude-opus-5-vx");
        assert_eq!(model("claude-opus-5@latest"), "claude-opus-5@latest");
    }

    #[test]
    fn an_id_bills_another_spelling_of_its_model_and_never_itself() {
        assert!(bills("us.anthropic.claude-opus-5-5", "claude-opus-5-5"));
        assert!(bills("claude-opus-5[1m]", "claude-opus-5"));
        assert!(bills("us.anthropic.claude-opus-5[1m]", "claude-opus-5[1m]"));
        assert!(bills(
            "us.anthropic.claude-haiku-4-5-20251001-v1:0",
            "anthropic.claude-haiku-4-5-20251001-v1:0"
        ));
        assert!(!bills("claude-opus-5-5", "claude-opus-5-5"));
        assert!(!bills("claude-opus-5-1", "claude-opus-5"));
        assert!(!bills("claude-opus-5[1m]", "claude-opus"));
        assert!(!bills("claude-opus-5[1m", "claude-opus-5"));
        assert!(!bills("us.anthropic.claude-opus-5-5", "claude-sonnet-5-5"));
        assert!(!bills("claude-opus-5", "claude-opus-5[1m]"));
        assert!(!bills("claude-haiku-4-5", "claude-haiku-4-5-20251001"));
    }
}
