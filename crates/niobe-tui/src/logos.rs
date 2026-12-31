// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! Logos, driven by the binary and heard in the shell.
//!
//! Logos keeps what is known about a repository's code — the decisions made
//! on each part of it among it — and runs as a process of its own, which the
//! shell never names. What it is told comes from the events the session
//! keeps, which the binary sees as they are kept. What the shell asks of it
//! is what the Logos view draws: a level of what the repository is made of or
//! of its code graph, laid out by Logos, and the facets of the part chosen in
//! it — and what the Editor draws: the card of the part under the cursor, and the marks of the lines
//! of a file decisions stand on — each answered later on a tick, never
//! waited on. The shell also hears what the operator should know
//! — that Logos is not installed, that it stopped, that it refused what it
//! was told — and says it in the transcript as a notice, kept with the
//! session.
//!
//! Every figure here is Logos' answer as it gave it: the shell sums, shares
//! out and works out nothing, so the view says what an agent asking Logos
//! the same question is told.

/// What the binary says of Logos to the operator, and how the shell asks it
/// for what the Logos view draws.
pub trait Logos: std::fmt::Debug {
    /// One thing Logos has to tell the operator since the last call, once, as
    /// the words of a notice; `None` once there is nothing. Never blocks.
    fn said(&mut self) -> Option<String>;

    /// Why Logos cannot be asked anything here, in the words the view shows
    /// in its place — not installed, and where it is installed from — or
    /// `None` where it can.
    fn absent(&self) -> Option<String>;

    /// Asks Logos for what `asked` names, answered by a later
    /// [`Logos::answered`]. Never blocks.
    fn ask(&mut self, asked: Asked);

    /// One answer to something asked, once; `None` while none has come.
    /// Never blocks.
    fn answered(&mut self) -> Option<Answer>;
}

/// No Logos: a recorded log being looked at, or a run with nobody to tell.
/// It says nothing, and the view says it is not asked here.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoLogos;

impl Logos for NoLogos {
    fn said(&mut self) -> Option<String> {
        None
    }

    fn absent(&self) -> Option<String> {
        Some("Logos is not asked while a recorded session is played back.".to_owned())
    }

    fn ask(&mut self, _asked: Asked) {}

    fn answered(&mut self) -> Option<Answer> {
        None
    }
}

/// What the Logos view asks Logos for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Asked {
    /// The level of the structure inside the component these name, from the
    /// top down, laid out: the top where empty.
    Structure(Vec<String>),
    /// The level under a part, laid out: the repository's root's where
    /// `None`.
    Level(Option<String>),
    /// A part's facets, by the name Logos gave it, or by `<path>:<line>`
    /// for the narrowest part holding that line, as the Editor's card asks.
    Part(String),
    /// The decisions standing on a file and on each part of it, by the
    /// file's path from the repository's root, as the Editor's gutter asks.
    Marks(String),
    /// The decision this record holds taken back, by the operator: the one
    /// thing asked that changes what Logos keeps.
    Withdraw(String),
}

/// What Logos answered to something asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The level of the structure inside the component `at` names, or why
    /// it could not be read.
    Structure {
        at: Vec<String>,
        read: Result<Structure, String>,
    },
    /// The level under `at` (the root's where `None`), or why it could not
    /// be read.
    Level {
        at: Option<String>,
        read: Result<Level, String>,
    },
    /// The facets of `part`, or why they could not be read.
    Part {
        part: String,
        read: Result<Facets, String>,
    },
    /// The marks of the file at `path`, or why they could not be read.
    Marks {
        path: String,
        read: Result<FileMarks, String>,
    },
    /// What withdrawing the decision `record` holds did, or, as a sentence of
    /// its own, why it was not withdrawn or is not known to be.
    Withdrawn {
        record: String,
        done: Result<Withdrawn, String>,
    },
}

/// What withdrawing a decision did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Withdrawn {
    /// What was done to each file it was kept in, in Logos' words.
    pub said: Vec<String>,
    /// Whether the decision it had superseded stands again.
    pub stands_again: bool,
}

/// The decisions standing on one file and on each part of it, as Logos
/// counted them: a decision on a part the code no longer holds is on none.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileMarks {
    /// The decisions on the file itself.
    pub file: Standing,
    /// Each part of the file a decision stands on, in the order of its
    /// first line.
    pub parts: Vec<PartMark>,
    /// How many parts with decisions Logos left out of its answer.
    pub left_out: usize,
}

/// One part of a file and the decisions standing on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartMark {
    /// The part, as Logos names it.
    pub part: String,
    /// The first line it spans, counted from 1: where its mark is drawn.
    pub first: usize,
    /// The last line it spans.
    pub last: usize,
    /// The decisions on it.
    pub standing: Standing,
}

/// How many decisions stand on a part, how many set a rule, and how many
/// may be someone else's: committed under an email that is not the
/// operator's, which speak for nobody here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Standing {
    pub decisions: u64,
    pub rules: u64,
    pub theirs: u64,
}

impl Standing {
    /// Whether every decision counted may be someone else's.
    #[must_use]
    pub const fn all_theirs(&self) -> bool {
        self.decisions > 0 && self.theirs >= self.decisions
    }
}

/// One level of what the repository is made of, above its files and folders:
/// its components, as someone wrote them or as Logos put them together, and
/// the uses between the code they hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Structure {
    /// The component it is inside of, by the names from the top down; empty
    /// at the top.
    pub at: Vec<String>,
    /// Who named the components, in Logos' words.
    pub said: String,
    /// Its components, the most linked first.
    pub components: Vec<Component>,
    /// The uses between them, the most first.
    pub links: Vec<Uses>,
    /// How many files of tests and examples it holds, no part of the uses.
    pub tests: usize,
    /// Where what was written of the structure no longer fits the code, or
    /// why it was not read, in Logos' words.
    pub unfit: Vec<String>,
    /// How many components Logos left out to keep to its budget.
    pub left_out: usize,
    /// Where each component is drawn, by its name, or the matrix of uses.
    pub drawing: Drawing,
}

/// A component of the structure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    /// Its name, no other's on its level.
    pub name: String,
    /// What it is: a component, a group of modules or a module.
    pub kind: String,
    /// What it is for, as whoever named it wrote.
    pub purpose: Option<String>,
    /// The rows of text its box was laid out for: its name, then what it is
    /// for, as much as fits.
    pub label: Vec<String>,
    /// The folders and files it holds, as many as Logos listed.
    pub holds: Vec<String>,
    /// How many more it holds.
    pub more_held: usize,
    /// The part of the code graph it is, where it is one.
    pub part: Option<String>,
    /// How many files of code it holds.
    pub files: usize,
    /// Whether there is a level of the structure inside it.
    pub opens: bool,
    /// Tokens shared out to it, as [`Totals::tokens`].
    pub tokens: u64,
    /// Tokens read from the cache shared out to it, apart.
    pub cache_read: u64,
    /// Lines the commits Logos read added and removed in it; none where
    /// there is no git repository for it to read them from.
    pub lines: Option<u64>,
}

/// The uses from one component's code to another's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uses {
    pub from: String,
    pub to: String,
    pub uses: u64,
}

/// One level of the code graph: the parts directly under a part, each with
/// its totals, and where Logos laid each out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Level {
    /// The part whose level it is, as Logos names it.
    pub at: String,
    /// Its parts, the most linked first.
    pub parts: Vec<LevelPart>,
    /// How many parts Logos left out to keep to its budget.
    pub left_out: usize,
    /// Where each part is drawn, or the matrix of their uses.
    pub drawing: Drawing,
}

/// A part of a level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelPart {
    /// The part, as Logos names it: what the view asks for it by.
    pub part: String,
    /// Its name under the part holding it, as its box shows it.
    pub name: String,
    /// What kind of part it is: folder, file, module, type or function.
    pub kind: String,
    /// How many parts are directly under it; Enter goes into none without.
    pub children: usize,
    /// Its figures with the parts under it.
    pub totals: Totals,
}

/// A part's figures with every part under it, as Logos summed them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Totals {
    /// Tokens shared out to it, read fresh, written and written to the
    /// cache: an estimate, by Logos' rule.
    pub tokens: u64,
    /// Tokens read from the cache shared out to it, apart.
    pub cache_read: u64,
    /// Lines the commits Logos read added and removed in it; none where
    /// there is no git repository for it to read them from.
    pub lines: Option<u64>,
    /// Bug-fix commits that changed it; none where there is no repository.
    pub fixes: Option<u64>,
    /// Decisions recorded on it that stand.
    pub decisions: u64,
}

/// How a level is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drawing {
    /// Each part as a box and each use as a line, in character cells.
    Boxes(Boxes),
    /// A level Logos could not draw, as the matrix of its uses.
    Matrix(Matrix),
}

/// A level laid out in character cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Boxes {
    /// How wide the drawing is.
    pub columns: u32,
    /// How tall it is.
    pub rows: u32,
    /// Each part's box.
    pub boxes: Vec<Placed>,
    /// Each line drawn between them.
    pub lines: Vec<Route>,
}

/// Where one part's box is: its top-left cell and its size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub part: String,
    pub column: u32,
    pub row: u32,
    pub width: u32,
    pub height: u32,
}

/// One line: the cells it starts at, turns at and ends at, and whether it
/// rises against the order that keeps a part above the parts it uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub rises: bool,
    pub cells: Vec<(u32, u32)>,
}

/// A level's uses as a matrix: why it was not drawn, its parts in order,
/// and how much each row's part uses each column's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matrix {
    pub why: String,
    pub parts: Vec<String>,
    pub uses: Vec<Vec<u64>>,
}

/// The four facets of one part the view's panel shows, as Logos answered
/// them for the part with the parts under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facets {
    /// The part, as Logos names it.
    pub part: String,
    /// What kind of part it is.
    pub kind: String,
    /// Its decisions, the newest first, as many as Logos' answer held.
    pub decisions: Vec<Decided>,
    /// How many decisions stand on it, listed or not.
    pub decisions_total: usize,
    /// The commits that changed it, by type of work.
    pub work: Vec<WorkRow>,
    /// How many commits Logos read; of nothing where `work_unread` says why.
    pub commits_read: u64,
    /// How many commits the history holds, on the same terms.
    pub commits_in_all: u64,
    /// Why the history was not read, in Logos' words, where it was not: its
    /// figures are then unknown, not none.
    pub work_unread: Option<String>,
    /// The tokens shared out to it, by model: an estimate.
    pub tokens: Vec<ModelTokens>,
    /// Why the agents' turns were not read, in Logos' words, where they were
    /// not: the tokens and the agents' edits are then unknown, not none.
    pub tokens_unread: Option<String>,
    /// The edits the agents made to its files.
    pub agents: Edits,
}

/// One decision on a part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decided {
    /// The record holding it, by the name Logos withdraws it by.
    pub record: String,
    /// What was decided, as recorded: text a clone may have brought.
    pub what: String,
    /// Why, where the record says.
    pub why: Option<String>,
    /// Who decided, in words: a person, or an agent and its model.
    pub by: String,
    /// When, in UTC as Logos wrote it.
    pub at: String,
    /// Whose it is, by the commit that brought its record in.
    pub whose: Whose,
    /// Whether a commit holds the record, which withdrawing it then leaves as
    /// it is.
    pub committed: bool,
    /// How many records committed by someone else, or by an author not
    /// known to be the operator, say they supersede it: they hide none of
    /// the operator's records, so it still stands.
    pub superseded_by_others: usize,
}

/// Whose a decision is, as Logos tells it by the commit that brought its
/// record in. A record someone else committed came with the repository and
/// speaks for nobody here, whatever author it names inside; anyone can write
/// any email into a commit, so this tells what arrived with a clone from what
/// the operator committed, not who wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whose {
    /// Added by a commit authored under the operator's email.
    Yours,
    /// Added by a commit authored under another email.
    SomeoneElse,
    /// Added by a commit whose author nothing could compare with the
    /// operator, or Logos did not say.
    NotKnown,
    /// In the repository's records, and not committed yet.
    NotCommitted,
    /// Kept on this machine alone, never committed.
    ThisMachine,
}

/// The commits of one type of work that changed a part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkRow {
    pub work: String,
    pub commits: u64,
    pub added: u64,
    pub removed: u64,
}

/// The tokens one model spent shared out to a part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTokens {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
    pub cache_read: u64,
}

/// The agents' edits to a part's files: how many, how many of them said
/// enough to count their lines, and those lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Edits {
    pub edits: u64,
    pub counted: u64,
    pub added: u64,
    pub removed: u64,
}
