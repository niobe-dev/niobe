// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The short tag a sub-agent is named by on every row it shares with what it
//! did — `data`, `web`, `explore2` — and the task its label says it was
//! spawned for.
//!
//! A session running nine agents interleaves their calls row by row, and the
//! eye tells two rows apart by a word it can find in a column of its own, not
//! by reading a sentence cut off at the pane's middle. So each agent gets one
//! word, no wider than [`TAG_MAX`], taken from the kind of agent it was asked
//! to be: the first word of it that no other kind shares. `up-data-engineer`
//! beside `up-web-engineer` is `data`, and `web`; the words the two share say
//! nothing about which is which. The Activity pane lists every tag beside the
//! agent's task, which is where a tag is read back to what it names.

use crate::text;
use std::collections::{HashMap, HashSet};

/// The widest a tag is drawn.
pub(crate) const TAG_MAX: usize = 8;

/// What an agent is called when its kind and label have no word in them.
const NO_WORD: &str = "agent";

/// A sub-agent as a tag is worked out from: the kind of agent it was asked to
/// be, where the backend said, and what it was spawned to do.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Named<'a> {
    pub(crate) kind: Option<&'a str>,
    pub(crate) label: &'a str,
}

/// Every agent's tag, in the order given: [`Tags::of`] worked out once.
#[cfg(test)]
pub(crate) fn tags(agents: &[Named<'_>]) -> Vec<String> {
    Tags::of(agents.iter().copied()).tags
}

/// Every agent's tag, in the order the agents were spawned. No two are alike.
///
/// Two agents whose tags would read alike — two of one kind, or two kinds cut
/// to the same letters — are numbered in the order they were spawned,
/// `explore1` and `explore2`, because a tag that names two agents names
/// neither. A number that would make a tag another agent already has is
/// passed over: beside an agent of kind `explore1`, two `explore` agents are
/// `explore2` and `explore3`. The tags are those worked out afresh from the
/// whole list, so a second agent of a kind renumbers the first.
///
/// Kept as each agent is spawned ([`Tags::push`]) rather than worked out
/// again from every agent: a stream spawns its agents one event at a time
/// on the loop's thread, and 8,000 spawns took 45 s when each worked out
/// every tag again. A spawn works the list out whole only where it changes
/// a tag another agent's was chosen beside — it takes a word another kind
/// was tagged by, or a tag one was numbered past.
#[derive(Debug, Clone, Default)]
pub(crate) struct Tags {
    /// Each agent's tag, in spawn order.
    tags: Vec<String>,
    /// Each agent's kind, by its place in `kinds`, in spawn order.
    kind_of: Vec<usize>,
    /// Each kind, in the order its first agent was spawned. A kind is what
    /// a tag is taken from: [`base`].
    kinds: Vec<Kind>,
    /// Each kind's place in `kinds`, by its base.
    places: HashMap<String, usize>,
    /// For every word, the kinds whose words it is among — by number, so a
    /// word's kinds are counted without hashing a kind once for every word.
    kinds_of: HashMap<String, HashSet<usize>>,
    /// The agents whose stems cut to each string, by that string.
    cuts: HashMap<String, Cut>,
    /// Which agent holds each tag.
    holders: HashMap<String, usize>,
    /// Every numbered tag an agent was not given because another held it.
    passed: HashSet<String>,
}

/// One kind of agent, as its tags are taken from it.
#[derive(Debug, Clone)]
struct Kind {
    /// What its tag is taken from.
    base: String,
    /// Its words: see [`words`].
    words: Vec<String>,
    /// The word it is tagged by: see [`stem`].
    stem: String,
    /// `stem` cut to [`TAG_MAX`].
    cut: String,
}

/// The agents whose stems cut to one string.
#[derive(Debug, Clone, Copy)]
struct Cut {
    /// How many there are: one is tagged by the cut alone, more are numbered.
    agents: usize,
    /// The number the next of them to be numbered is offered first.
    next: usize,
}

impl Tags {
    /// The tags of `agents`, in the order given, worked out from the whole
    /// list.
    pub(crate) fn of<'a>(agents: impl IntoIterator<Item = Named<'a>>) -> Self {
        let mut tags = Self::default();
        for agent in agents {
            let kind = tags.kind(base(&agent));
            tags.kind_of.push(kind);
        }
        tags.work_out();
        tags
    }

    /// Every agent's tag, in spawn order.
    pub(crate) fn as_slice(&self) -> &[String] {
        &self.tags
    }

    /// Adds an agent spawned after every other, and hands back the place of
    /// every agent whose tag that changed — its own among them, since what
    /// was drawn before its spawn named it by its id.
    pub(crate) fn push(&mut self, agent: Named<'_>) -> Vec<usize> {
        let at = self.tags.len();
        let known = self.places.contains_key(base(&agent));
        let kind = self.kind(base(&agent));
        self.kind_of.push(kind);
        if !known {
            if self.takes_a_stem(kind) {
                return self.again();
            }
            self.stem(kind);
        }
        self.tag(at, kind)
    }

    /// The place of the kind whose base is `base`, entered where it is new.
    fn kind(&mut self, base: &str) -> usize {
        if let Some(&kind) = self.places.get(base) {
            return kind;
        }
        let kind = self.kinds.len();
        let words = words(base);
        for word in &words {
            self.kinds_of.entry(word.clone()).or_default().insert(kind);
        }
        self.places.insert(base.to_owned(), kind);
        self.kinds.push(Kind {
            base: base.to_owned(),
            words,
            stem: String::new(),
            cut: String::new(),
        });
        kind
    }

    /// Works out kind `kind`'s stem among the kinds as they stand.
    fn stem(&mut self, kind: usize) {
        if let Some(entered) = self.kinds.get(kind) {
            let stem = stem(&entered.words, &self.kinds_of);
            let cut = text::truncate(&stem, TAG_MAX);
            if let Some(entered) = self.kinds.get_mut(kind) {
                entered.stem = stem;
                entered.cut = cut;
            }
        }
    }

    /// Whether kind `kind`, just entered, shares a word another kind was
    /// tagged by while no other kind had it, which tags that kind anew.
    fn takes_a_stem(&self, kind: usize) -> bool {
        let Some(entered) = self.kinds.get(kind) else {
            return false;
        };
        entered.words.iter().any(|word| {
            self.kinds_of.get(word).is_some_and(|kinds| {
                kinds.len() == 2
                    && kinds
                        .iter()
                        .filter(|&&other| other != kind)
                        .any(|&other| self.kinds.get(other).is_some_and(|it| &it.stem == word))
            })
        })
    }

    /// Tags the agent at `at`, of kind `kind`, the last spawned, and hands
    /// back whose tags that changed.
    fn tag(&mut self, at: usize, kind: usize) -> Vec<usize> {
        let Some(Kind { stem, cut, .. }) = self.kinds.get(kind).cloned() else {
            return self.again();
        };
        match self.cuts.get(&cut).map(|cut| cut.agents) {
            // Its cut is taken before any agent is numbered: an agent that
            // holds it as a number is numbered anew.
            None if self.holders.contains_key(&cut) => self.again(),
            None => {
                self.cuts.insert(cut.clone(), Cut { agents: 1, next: 1 });
                self.hold(at, cut);
                vec![at]
            }
            Some(1) => self.renumber(at, &stem, cut),
            Some(_) => {
                if let Some(counted) = self.cuts.get_mut(&cut) {
                    counted.agents = counted.agents.saturating_add(1);
                }
                self.number(at, &stem, &cut);
                vec![at]
            }
        }
    }

    /// Tags the agent at `at`, the second whose stem cuts to `cut`: the
    /// first, tagged by `cut` alone, is numbered now, and an agent numbered
    /// past `cut`, or holding the first's number, is numbered anew.
    fn renumber(&mut self, at: usize, stem: &str, cut: String) -> Vec<usize> {
        let first = self.holders.get(&cut).copied();
        let first_stem = first
            .and_then(|first| self.kind_of.get(first))
            .and_then(|&kind| self.kinds.get(kind))
            .map(|kind| kind.stem.clone());
        let (Some(first), Some(first_stem)) = (first, first_stem) else {
            return self.again();
        };
        let one = numbered(&first_stem, 1);
        if self.passed.contains(&cut) || self.holders.contains_key(&one) {
            return self.again();
        }
        self.holders.remove(&cut);
        self.holders.insert(one.clone(), first);
        if let Some(tag) = self.tags.get_mut(first) {
            *tag = one;
        }
        self.cuts.insert(cut.clone(), Cut { agents: 2, next: 2 });
        self.number(at, stem, &cut);
        vec![first, at]
    }

    /// Numbers the agent at `at`, the last spawned, among those whose stems
    /// cut to `cut`, past every tag another agent holds.
    fn number(&mut self, at: usize, stem: &str, cut: &str) {
        let Some(counted) = self.cuts.get_mut(cut) else {
            return;
        };
        let tag = first_free(stem, counted, &self.holders, &mut self.passed);
        self.hold(at, tag);
    }

    /// Gives the agent at `at`, the last spawned, `tag`.
    fn hold(&mut self, at: usize, tag: String) {
        self.holders.insert(tag.clone(), at);
        self.tags.push(tag);
    }

    /// Works every tag out again from the whole list, and hands back whose
    /// changed.
    fn again(&mut self) -> Vec<usize> {
        let before = std::mem::take(&mut self.tags);
        let bases: Vec<String> = self
            .kind_of
            .iter()
            .filter_map(|&kind| self.kinds.get(kind))
            .map(|kind| kind.base.clone())
            .collect();
        *self = Self::of(bases.iter().map(|base| Named {
            kind: Some(base),
            label: base,
        }));
        (0..self.tags.len())
            .filter(|&at| before.get(at) != self.tags.get(at))
            .collect()
    }

    /// Works out every tag from the kinds as entered, in one pass over the
    /// agents rather than one for each of them: a session read back with
    /// sixteen hundred agents took half a minute when each tag looked at
    /// every other agent.
    fn work_out(&mut self) {
        for kind in 0..self.kinds.len() {
            self.stem(kind);
        }
        let cut_of = |kind: usize| self.kinds.get(kind).map_or("", |kind| kind.cut.as_str());
        let mut cuts: HashMap<String, Cut> = HashMap::new();
        for &kind in &self.kind_of {
            cuts.entry(cut_of(kind).to_owned())
                .or_insert(Cut { agents: 0, next: 1 })
                .agents += 1;
        }
        let alone: Vec<bool> = self
            .kind_of
            .iter()
            .map(|&kind| cuts.get(cut_of(kind)).is_some_and(|cut| cut.agents == 1))
            .collect();
        let mut holders: HashMap<String, usize> = self
            .kind_of
            .iter()
            .zip(&alone)
            .enumerate()
            .filter(|(_, (_, alone))| **alone)
            .map(|(at, (&kind, _))| (cut_of(kind).to_owned(), at))
            .collect();
        let mut passed = HashSet::new();
        let mut tags = Vec::with_capacity(self.kind_of.len());
        for ((at, &kind), &alone) in self.kind_of.iter().enumerate().zip(&alone) {
            let cut = cut_of(kind);
            if alone {
                tags.push(cut.to_owned());
                continue;
            }
            let stem = self.kinds.get(kind).map_or("", |kind| kind.stem.as_str());
            let Some(counted) = cuts.get_mut(cut) else {
                continue;
            };
            let tag = first_free(stem, counted, &holders, &mut passed);
            holders.insert(tag.clone(), at);
            tags.push(tag);
        }
        self.tags = tags;
        self.cuts = cuts;
        self.holders = holders;
        self.passed = passed;
    }
}

/// The first of `stem`'s numbers from `counted`'s next that no agent in
/// `holders` holds, each passed over kept in `passed`.
fn first_free(
    stem: &str,
    counted: &mut Cut,
    holders: &HashMap<String, usize>,
    passed: &mut HashSet<String>,
) -> String {
    loop {
        let tag = numbered(stem, counted.next);
        counted.next = counted.next.saturating_add(1);
        if !holders.contains_key(&tag) {
            return tag;
        }
        passed.insert(tag);
    }
}

/// What an agent was spawned to do, without the kind a label written before
/// the kind was kept apart opens with.
pub(crate) fn task<'a>(agent: Named<'a>) -> &'a str {
    agent
        .kind
        .and_then(|kind| agent.label.strip_prefix(kind))
        .and_then(|rest| rest.strip_prefix(": "))
        .filter(|rest| !rest.trim().is_empty())
        .unwrap_or(agent.label)
}

/// What an agent's tag is taken from: its kind, or its label where the
/// backend named no kind.
fn base<'a>(agent: &Named<'a>) -> &'a str {
    agent.kind.unwrap_or(agent.label)
}

/// The words of `text`, lower-cased: runs of letters and digits, the first
/// [`WORDS`] of them, since a tag is a word a dozen cells long and a kind is
/// whatever the agent was told it was.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(WORDS)
        .map(str::to_lowercase)
        .collect()
}

/// How many of a kind's words a tag may be taken from.
const WORDS: usize = 32;

/// The word an agent whose kind's words are `words` is tagged with: the
/// first of them no agent of another kind shares, or the first where every
/// one is shared. `kinds_of` holds, for every word, the kinds of the agents
/// whose words it is among — the agent's own kind always one of them — so a
/// word is shared where it holds another.
///
/// Agents of the same kind do not count against one another's words — that
/// would leave two `Explore` agents with no word at all — and are told apart
/// by number instead.
fn stem(words: &[String], kinds_of: &HashMap<String, HashSet<usize>>) -> String {
    let shared = |word: &String| {
        kinds_of
            .get(word.as_str())
            .is_some_and(|kinds| kinds.len() > 1)
    };
    words
        .iter()
        .find(|word| !shared(word))
        .or_else(|| words.first())
        .cloned()
        .unwrap_or_else(|| NO_WORD.to_owned())
}

/// `stem` with `number` after it, cut so the two fit in [`TAG_MAX`].
fn numbered(stem: &str, number: usize) -> String {
    let number = number.to_string();
    let room = TAG_MAX.saturating_sub(number.len());
    format!("{}{number}", text::truncate(stem, room))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A kind of tens of thousands of words is tagged by its first ones, not
    /// by hashing the whole of it once for every word.
    #[test]
    fn an_agent_of_a_kind_of_many_words_is_tagged_at_once() {
        let kind = "a ".repeat(40_000);
        let named = [Named {
            kind: Some(&kind),
            label: "a task",
        }];
        let started = std::time::Instant::now();

        let tags = tags(&named);

        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(tags, ["a"]);
    }

    /// Tags are asked for as every agent is spawned, so they are worked out
    /// without each agent looking at every other.
    #[test]
    fn thousands_of_agents_are_tagged_at_once() {
        let kinds: Vec<String> = (0..4000)
            .map(|n| format!("kind{} shared", n % 50))
            .collect();
        let named: Vec<Named<'_>> = kinds
            .iter()
            .map(|kind| Named {
                kind: Some(kind),
                label: "a task",
            })
            .collect();
        let started = std::time::Instant::now();

        let tags = tags(&named);

        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            tags.iter().collect::<HashSet<_>>().len(),
            4000,
            "no two alike"
        );
    }

    fn kinds(kinds: &[&str]) -> Vec<String> {
        let named: Vec<Named<'_>> = kinds
            .iter()
            .map(|kind| Named {
                kind: Some(kind),
                label: "a task",
            })
            .collect();
        tags(&named)
    }

    #[test]
    fn each_agent_is_tagged_by_the_first_word_of_its_kind_no_other_kind_shares() {
        assert_eq!(
            kinds(&[
                "general-purpose",
                "up-data-engineer",
                "up-web-engineer",
                "up-security-engineer",
                "up-qa-engineer",
            ]),
            ["general", "data", "web", "security", "qa"]
        );
    }

    #[test]
    fn a_tag_is_never_wider_than_its_column() {
        let tagged = kinds(&[
            "up-methodologist",
            "up-typescript-engineer",
            "up-web-engineer",
        ]);
        assert_eq!(tagged, ["methodo…", "typescr…", "web"]);
        assert!(tagged.iter().all(|tag| text::width(tag) <= TAG_MAX));
    }

    #[test]
    fn two_agents_of_one_kind_are_numbered_in_spawn_order() {
        assert_eq!(
            kinds(&["Explore", "Explore", "general-purpose", "Explore"]),
            ["explore1", "explore2", "general", "explore3"]
        );
        assert_eq!(
            kinds(&["methodologist", "methodologist"]),
            ["method…1", "method…2"],
            "the number is kept and the word gives way"
        );
    }

    #[test]
    fn a_number_another_agent_is_already_tagged_with_is_passed_over() {
        assert_eq!(
            kinds(&["explore", "explore", "explore1"]),
            ["explore2", "explore3", "explore1"]
        );
        assert_eq!(
            kinds(&["methodologist", "methodologist", "methodical", "methodical"]),
            ["method…1", "method…2", "method…3", "method…4"],
            "two kinds cut to different letters can still number alike"
        );
    }

    #[test]
    fn two_kinds_cut_to_the_same_letters_are_numbered_too() {
        assert_eq!(
            kinds(&["typescripter", "typescripting"]),
            ["typesc…1", "typesc…2"]
        );
    }

    /// A record written before the kind was kept apart has it at the front of
    /// its label, and the words the labels share still give way.
    #[test]
    fn an_agent_with_no_kind_is_tagged_from_its_label() {
        let named = [
            Named {
                kind: None,
                label: "deep-reasoner: Review catalog/fetch.py",
            },
            Named {
                kind: None,
                label: "deep-reasoner: Review catalog/cache.py",
            },
            Named {
                kind: None,
                label: "",
            },
        ];
        assert_eq!(tags(&named), ["fetch", "cache", "agent"]);
    }

    /// Kinds chosen to cross every path a spawn can take: a kind of its own,
    /// a second of a kind numbering the first, kinds whose words steal one
    /// another's, kinds cut to the same letters, and kinds named like the
    /// numbered tags of others, which push those numbers along.
    const CROSSING: &[&str] = &[
        "explore",
        "explore1",
        "explore2",
        "explore 3",
        "up-data-engineer",
        "up-web-engineer",
        "data",
        "web web",
        "methodologist",
        "methodical",
        "method…1",
        "typescripter",
        "typescripting",
        "ab",
        "ab1",
        "ab12",
        "",
        "agent",
        "Agent",
        "x0",
        "x0 x1",
        "x1 x2",
    ];

    /// The tags kept as agents are added one at a time are the tags worked
    /// out afresh from every agent, after every agent, and a spawn reports
    /// every agent whose tag it changed.
    #[test]
    fn tags_kept_as_agents_arrive_are_the_tags_worked_out_from_them_all() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed % 1_000_003).expect("a small number fits a usize")
        };
        for _ in 0..300 {
            let length = 1 + next() % 40;
            let kinds: Vec<&str> = (0..length)
                .map(|_| CROSSING[next() % CROSSING.len()])
                .collect();
            let mut kept = Tags::default();
            let mut before: Vec<String> = Vec::new();
            for (at, kind) in kinds.iter().enumerate() {
                let changed = kept.push(Named {
                    kind: Some(kind),
                    label: "a task",
                });
                let named: Vec<Named<'_>> = kinds[..=at]
                    .iter()
                    .map(|kind| Named {
                        kind: Some(kind),
                        label: "a task",
                    })
                    .collect();
                let afresh = tags(&named);
                assert_eq!(kept.as_slice(), afresh.as_slice(), "{:?}", &kinds[..=at]);
                let moved: Vec<usize> = (0..=at)
                    .filter(|&n| n == at || before.get(n) != afresh.get(n))
                    .collect();
                let mut reported = changed.clone();
                reported.sort_unstable();
                reported.dedup();
                assert!(
                    moved.iter().all(|n| reported.contains(n)),
                    "{:?}: moved {moved:?}, reported {changed:?}",
                    &kinds[..=at]
                );
                before = afresh;
            }
        }
    }

    /// An agent of a kind already numbered is tagged without working out
    /// any other agent's tag again, and changes none.
    #[test]
    fn a_third_agent_of_a_kind_changes_no_other_tag() {
        let mut kept = Tags::default();
        let explore = Named {
            kind: Some("explore"),
            label: "a task",
        };
        assert_eq!(kept.push(explore), [0]);
        assert_eq!(kept.push(explore), [0, 1], "the second numbers the first");
        assert_eq!(kept.push(explore), [2]);
        assert_eq!(kept.as_slice(), ["explore1", "explore2", "explore3"]);
    }

    #[test]
    fn the_task_is_the_label_without_the_kind_it_opens_with() {
        let task_of = |kind, label| task(Named { kind, label });
        assert_eq!(
            task_of(Some("general-purpose"), "general-purpose: QA: audit"),
            "QA: audit"
        );
        assert_eq!(task_of(Some("Explore"), "Find the loop"), "Find the loop");
        assert_eq!(
            task_of(None, "deep-reasoner: Review"),
            "deep-reasoner: Review"
        );
        assert_eq!(task_of(Some("Explore"), "Explore"), "Explore");
    }
}
