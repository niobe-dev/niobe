// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What the shell is attached to.
//!
//! The shell cannot name a bridge: it depends on `niobe-core` alone, and a
//! backend's types reaching this crate is the one thing the layering exists to
//! prevent. So it says what it needs — somewhere to send a turn, somewhere to
//! take events from — and the binary hands it something that does it, the same
//! way [`crate::journal`] is handed a session store.
//!
//! Both halves are deliberately non-blocking. The event loop has a terminal to
//! draw and a signal flag to read on every tick, so it can never be inside a
//! backend waiting for a reply.

use niobe_core::Answered;
use niobe_core::event::{Event, Mode, PermissionDecision, ToolCallId};
use niobe_core::image::Image;

/// Why a turn could not be sent. Shown to the operator as it reads.
pub type BridgeError = Box<dyn std::error::Error + Send + Sync>;

/// What goes in front of the words the operator wrote at a question instead
/// of choosing an answer, as a backend hands the refusal to the agent: the
/// words follow whole, so the model reads what was written and who wrote it,
/// and nothing Niobe made up between them.
const OPERATOR_REFUSED: &str = "I denied this call in Niobe and answered instead: ";

/// The refusal the agent is handed for a call the operator refused by
/// writing `said` at its question rather than choosing an answer.
pub fn operator_refused(said: &str) -> String {
    format!("{OPERATOR_REFUSED}{said}")
}

/// What a backend did with a turn [`Bridge::send`] handed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    /// The backend has it.
    Taken,
    /// The backend holds it until it can hand it on — a CLI it is starting
    /// again, say — and [`Bridge::settled`] says later whether it did.
    ///
    /// The turn is not yet one the backend has: the shell keeps it out of
    /// the session, the record and the prompts a rewind is numbered by until
    /// it is settled, and then folds it in where it is settled, as sent or as
    /// one never sent — but where something else was folded in after it
    /// first, when it is kept in the session and the record as sent at once,
    /// as a refused prompt that cannot be taken back is, and still counted
    /// for a rewind only as it is settled. Turns held are settled in the
    /// order they were sent, which is the order a rewind numbers them in.
    /// [`Bridge::interrupt`] while turns are held is asked to drop them,
    /// settled as never sent, whether or not a turn runs.
    Held,
}

/// A backend a session is attached to.
///
/// `Debug` is required so that whatever holds one can derive it: the workspace
/// asks every public type to be printable, and a backend handle is one of the
/// few things a bug report wants named.
pub trait Bridge: std::fmt::Debug {
    /// Sends one turn, with the images the operator attached to it in the
    /// order they were attached. Returns once the backend has it, not once it
    /// has answered: the answer arrives through [`Bridge::drain`].
    ///
    /// A backend that cannot take it yet, and does not want the shell to
    /// wait, holds it and says [`Sent::Held`]; it never says it has a turn it
    /// may yet fail to hand on.
    fn send(&mut self, prompt: &str, images: &[Image]) -> Result<Sent, BridgeError>;

    /// What became of each turn [`Bridge::send`] held since the last call,
    /// in the order they were sent, as far as the backend knows: handed on,
    /// or why not. Every held turn is answered once, by this call or a later
    /// one, unless the session ends first.
    ///
    /// Called after each [`Bridge::drain`], and answered before what that
    /// drain handed back is folded in. A backend that holds nothing answers
    /// nothing, which is the default.
    fn settled(&mut self) -> Vec<Result<(), BridgeError>> {
        Vec::new()
    }

    /// Answers a permission prompt the backend raised, by the id of the call
    /// it gated. Returns once the backend has the answer.
    ///
    /// `message` is the words a refusal reaches the agent in, whole: a
    /// backend hands them over as they are and puts nothing in front of
    /// them, so whoever refused says in them who did — the shell for words
    /// the operator wrote at the question ([`operator_refused`]) — and its
    /// own words, which say whose wish they carry, for questions the
    /// operator would rather talk over — `niobe -p` for a call nobody at a
    /// terminal could be asked about. `None` leaves
    /// the backend's own words for a refusal.
    ///
    /// `answers` is what the operator answered the questions a call put to
    /// them, which goes to the agent with the leave to go ahead; empty for
    /// every call that asked leave alone.
    ///
    /// A backend that gates nothing is never asked, so the default refuses:
    /// an answer that went nowhere must be reported rather than dropped, or a
    /// refused call would look allowed.
    fn answer(
        &mut self,
        id: &ToolCallId,
        decision: PermissionDecision,
        message: Option<&str>,
        answers: &[Answered],
    ) -> Result<(), BridgeError> {
        let _ = (decision, message, answers);
        Err(format!("nothing is waiting on a decision about tool call `{id}`").into())
    }

    /// Asks the backend to gate tool calls a different way, from here on.
    ///
    /// Returns once the backend has the request, not once it has applied it: a
    /// backend that refuses says so on its own stream. The default refuses,
    /// for the reason [`Bridge::answer`] does — a change nobody took must be
    /// reported, or the menu row names a session that is not the one
    /// running.
    fn set_mode(&mut self, mode: Mode) -> Result<(), BridgeError> {
        let _ = mode;
        Err("this backend cannot be asked to gate tool calls differently".into())
    }

    /// Asks the backend to answer with a different model from its next turn,
    /// keeping everything said so far.
    fn set_model(&mut self, model: &str) -> Result<(), BridgeError> {
        let _ = model;
        Err("this backend cannot be asked to change model".into())
    }

    /// Asks the backend to stop the turn it is running, keeping the session
    /// and everything said so far, or, where it holds turns
    /// ([`Sent::Held`]), to drop them.
    ///
    /// A stop is a stop: the prompts the operator sent while the turn ran
    /// that the backend has not taken in yet are dropped with it, each said
    /// as [`Event::PromptWithdrawn`], rather than started once it ends.
    ///
    /// Returns once the backend has the request; the turn's end arrives
    /// through [`Bridge::drain`] like any other. The default refuses, for the
    /// reason [`Bridge::answer`] does: a stop nobody took must be reported, or
    /// the operator would wait on a turn that is not stopping.
    fn interrupt(&mut self) -> Result<(), BridgeError> {
        Err("this backend cannot be asked to stop a turn".into())
    }

    /// Asks the backend to connect to the MCP server `server` again, changing
    /// nothing it keeps past the session.
    ///
    /// Returns once the backend has the request; how the server then stands
    /// arrives through [`Bridge::drain`] as a newer list of the servers. The
    /// default refuses, for the reason [`Bridge::answer`] does: a reconnect
    /// nobody took must be said, or the operator would wait on a server that
    /// is not being connected to.
    fn reconnect_mcp(&mut self, server: &str) -> Result<(), BridgeError> {
        let _ = server;
        Err("this backend cannot be asked to reconnect an MCP server".into())
    }

    /// Asks the backend to put the files its agent changed back as they were
    /// before the `prompt`th prompt sent through this bridge, counted from
    /// the first at zero, keeping everything said since.
    ///
    /// Returns once the backend has the request; what went back arrives
    /// through [`Bridge::drain`]. The default refuses, for the reason
    /// [`Bridge::answer`] does: a rewind nobody took must be said, or the
    /// operator would take files for put back that are not.
    fn rewind(&mut self, prompt: usize) -> Result<(), BridgeError> {
        let _ = prompt;
        Err("this backend keeps no files to put back as they were before a prompt".into())
    }

    /// Puts `question` to the backend as a side question: answered from the
    /// conversation as it stands, while a turn runs or not, without stopping
    /// or changing it, and never made part of it. `history` is the side
    /// questions asked of the conversation before it and their answers,
    /// oldest first.
    ///
    /// Returns once the backend has the question; the answer arrives through
    /// [`Bridge::drain`] as [`Event::SideAnswered`]. The default refuses, for
    /// the reason [`Bridge::answer`] does: a question nobody took must be
    /// said, or the operator would wait on an answer that never comes.
    fn ask_aside(
        &mut self,
        question: &str,
        history: &[(String, String)],
    ) -> Result<(), BridgeError> {
        let _ = (question, history);
        Err("this backend cannot answer a side question".into())
    }

    /// Everything the backend has produced since the last call, oldest first.
    /// Never blocks; an empty answer means nothing has arrived yet, never that
    /// the session is over.
    ///
    /// A call the backend refused by itself, without asking, arrives as its
    /// prompt with the refusal behind it, and the two come in the same drain:
    /// a caller answering prompts reads a prompt answered later in the batch
    /// as one nobody is waiting on.
    fn drain(&mut self) -> Vec<Event>;
}

/// No backend: a recorded log being looked at rather than continued, and a
/// session started under no profile at all.
#[derive(Debug, Clone, Copy, Default)]
pub struct Detached;

impl Bridge for Detached {
    fn send(&mut self, _prompt: &str, _images: &[Image]) -> Result<Sent, BridgeError> {
        Err("this session is not attached to a backend".into())
    }

    fn drain(&mut self) -> Vec<Event> {
        Vec::new()
    }
}
