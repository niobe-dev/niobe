// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! `niobe -p`: one turn run with no terminal, for a script or a CI job.
//!
//! The prompt is recorded and sent as the shell would send it, and the turn's
//! events are recorded as they arrive, so the session is in the store like any
//! other and `niobe --resume` carries it on. Nobody is at the terminal to
//! answer a permission prompt, so the repository's and the user's
//! `[permissions]` rules answer what they allow and every other call is
//! refused, with words that tell the agent why.
//!
//! What a caller needs is whether to trust the run, so the outcome is one of
//! three, each with its own exit status: the turn finished, it stopped on the
//! budget, or it failed. A turn failed where it ended on an error, or where
//! the plan's usage limit refused its request, which the shell shows as a
//! notice rather than an error; a warning the turn went on from, such as a
//! request the backend retried, does not fail it. A budget stop is read off the figures — the turn ended in an
//! error with as much spent as the budget allowed — rather than off the
//! backend's wording of it, wherever they decide it: what was reported is
//! only a floor while a usage record or a sub-agent's work waits on a bill,
//! and a floor short of the budget cannot say the budget was not spent, so
//! there the backend's own name for a budget stop decides.
//!
//! A turn that finished with a sub-agent or a shell command still working in
//! the background is waited past: the end of each starts a turn of the
//! backend's own, and the run ends with the first turn that finishes with
//! nothing left running in the background, its reply the reply. A sub-agent
//! is waited for however long it works, since its calls and its progress
//! arrive as it goes; a shell command says nothing until it ends, and a
//! server, a watcher or `tail -f` never does, so with only commands left
//! running the run waits [`BACKGROUND_GRACE`] past the backend's last word
//! and then ends with the reply it has, the commands stopped with the
//! backend ([`Turn::left_running`]). Work that
//! ends while one of those turns is under way, and that the turn does not
//! take in, is answered by a turn of the backend's own after it, which the
//! backend says is coming ([`Event::TurnFollows`]) and the run waits for too
//! — for [`OWED_TURN_GRACE`] at most past the backend's last word before
//! the agent is heard from again, each warning the backend gives meanwhile,
//! as it does retrying the turn's request, counting as a word. A
//! backend that leaves while the run waits takes that work with it, and the
//! run fails on its end: the binary attaches it as a session of one turn,
//! which no later prompt starts again.
//!
//! A run asked to stop while the turn is under way — a CI job's timeout, or
//! Ctrl+C — asks the backend to stop the turn and gives it [`STOP_GRACE`] to
//! close it, so the turn's last figures are recorded; such a turn failed.

use std::time::{Duration, Instant, SystemTime};

use niobe_core::event::{Event, PermissionDecision};
use niobe_core::permission::Allowlist;
use niobe_core::session::SessionState;
use niobe_tui::Billed;
use niobe_tui::bridge::Bridge;
use niobe_tui::journal::Journal;

/// What `niobe -p` exits with when the turn stopped because it had spent the
/// budget `--budget` gave it. Apart from the failure status, so that a job can
/// tell "this cost too much" from "this did not work".
pub const BUDGET_STOPPED: u8 = 3;

/// The version of the shape `niobe -p --json` prints, which
/// `schema/print.schema.json` names. It moves only when a field changes
/// meaning or goes away; one added does not. It is 2 since a turn no usage
/// record reached has null for its tokens, where version 1 wrote zeros
/// nothing measured.
pub const SCHEMA_VERSION: u64 = 2;

/// How long a backend asked to stop the turn is given to close it before
/// the run ends without its close. Short of the grace a job runner gives
/// between the signal that asks and the kill — seven and a half seconds on
/// GitHub Actions, ten under `docker stop` — and long past the moment the CLI
/// was recorded taking to close a turn it was asked to stop.
pub const STOP_GRACE: Duration = Duration::from_secs(3);

/// How long a run waits for the agent to be heard from in a turn the
/// backend said follows the one that ended, with nothing left running in the
/// background, before it ends with the reply it has — counted again from
/// each warning the backend gives meanwhile, such as a retry of the turn's
/// request. The backend starts that turn as soon as it has ended the one
/// before, so this is not waited out where the turn comes and its request
/// is answered; it bounds the wait where the backend took the news in after
/// all — work that ended in the moment between a call's result going out and
/// the backend asking the model again — and nothing follows. Long past the
/// start of a reply, which is what clears it.
pub const OWED_TURN_GRACE: Duration = Duration::from_secs(120);

/// How long a run waits, past a turn that finished with a shell command
/// still running in the background and no sub-agent, for the backend to be
/// heard from again — counted again from each thing it says — before it
/// ends with the reply it has. A command's end starts a turn of the
/// backend's own, but nothing in the stream tells a build from a server, a
/// watcher or `tail -f`, which never end: while a command runs the backend
/// says nothing of it. Ten minutes is the longest the CLI's Bash tool runs a
/// command in the foreground (a `timeout` of 600000 ms, which the recorded
/// transcripts show the model asking for a workspace's tests), so a command
/// meant to end is waited for as long as the model could have waited for it
/// itself, and a run whose command never ends still ends, inside the
/// fifteen minutes `niobe bench` gives a task where its turn took under
/// five.
pub const BACKGROUND_GRACE: Duration = Duration::from_secs(10 * 60);

/// What a prompt no rule allows is refused with — and one the backend lets
/// no rule allow, whichever names it. The backend hands it to the agent,
/// which can then say what it could not do rather than retry it.
pub const NO_OPERATOR: &str = "Refused: niobe -p runs with no one at the terminal, and nothing \
                               allows this call without asking. Say what you needed it for \
                               instead of trying it again.";

/// What a question the agent puts to the operator is refused with, where
/// nobody is there to answer it.
pub const NO_ONE_TO_ASK: &str = "Refused: niobe -p runs with no one at the terminal to answer \
                                 questions. Go on with your best judgement, and say what you \
                                 assumed.";

/// How a headless turn ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The turn finished without an error.
    Finished,
    /// The turn stopped on the budget, in the backend's words.
    Budget(String),
    /// The turn, or the backend running it, failed, in the backend's words.
    Failed(String),
    /// The run was asked to stop before the turn ended, and why.
    Stopped(String),
}

impl Outcome {
    /// The word `--json` names the outcome with.
    pub fn name(&self) -> &'static str {
        match self {
            Outcome::Finished => "finished",
            Outcome::Budget(_) => "budget_stopped",
            // The published shape has no word of its own for a run stopped
            // from outside, and a turn that did not end did not finish: it
            // failed, and the exit status says it was stopped.
            Outcome::Failed(_) | Outcome::Stopped(_) => "failed",
        }
    }

    /// Why the turn did not finish, where it did not.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Outcome::Finished => None,
            Outcome::Budget(why) | Outcome::Failed(why) | Outcome::Stopped(why) => Some(why),
        }
    }
}

/// One headless turn, run.
#[derive(Debug)]
pub struct Turn {
    /// How it ended.
    pub outcome: Outcome,
    /// The session's last reply of its own, as the agent wrote it; empty where
    /// it wrote none.
    pub reply: String,
    /// When the prompt was sent.
    pub started_at: SystemTime,
    /// Every event of the turn, folded.
    pub state: SessionState,
}

impl Turn {
    /// What the run says where shell commands the agent put in the
    /// background were still running as it ended, which the backend's end
    /// stops, so that a caller does not take their work for done.
    pub fn left_running(&self) -> Option<String> {
        match self.state.background_commands().len() {
            0 => None,
            1 => Some(
                "a shell command the agent put in the background was still running when the \
                 run ended, and is stopped with the backend"
                    .to_owned(),
            ),
            n => Some(format!(
                "{n} shell commands the agent put in the background were still running when \
                 the run ended, and are stopped with the backend"
            )),
        }
    }
}

/// Sends `prompt` to `bridge` and waits for its turn to end, handing every
/// event to `journal` in the order it happened and answering each permission
/// prompt by `allowed`. `pause` is called whenever the backend has nothing
/// new, so that waiting does not spin. `stopping` says why the run has been
/// asked to stop, once it has: the backend is then asked to stop the turn
/// and given [`STOP_GRACE`] to close it.
pub fn run(
    bridge: &mut dyn Bridge,
    journal: &mut dyn Journal,
    allowed: &Allowlist,
    prompt: &str,
    budget: Option<f64>,
    pause: &mut dyn FnMut(),
    stopping: &mut dyn FnMut() -> Option<String>,
) -> Turn {
    let waits = Waits {
        pause,
        stopping,
        owed_turn: OWED_TURN_GRACE,
        background: BACKGROUND_GRACE,
        now: &mut Instant::now,
    };
    run_waiting(bridge, journal, allowed, prompt, budget, waits)
}

/// How a run waits: what it does while the backend has nothing new, what
/// says it has been asked to stop, how long it waits for a turn the
/// backend said follows, and how long past a turn that left only shell
/// commands running in the background.
struct Waits<'a> {
    pause: &'a mut dyn FnMut(),
    stopping: &'a mut dyn FnMut() -> Option<String>,
    owed_turn: Duration,
    background: Duration,
    /// The clock the bounded waits are measured by: the machine's,
    /// or, in a test, one its pauses move on, so that how long the run
    /// waited does not turn on how long a loaded machine took to sleep.
    now: &'a mut dyn FnMut() -> Instant,
}

/// [`run`], waiting as `waits` says.
fn run_waiting(
    bridge: &mut dyn Bridge,
    journal: &mut dyn Journal,
    allowed: &Allowlist,
    prompt: &str,
    budget: Option<f64>,
    waits: Waits<'_>,
) -> Turn {
    let Waits {
        pause,
        stopping,
        owed_turn,
        background,
        now,
    } = waits;
    let started_at = SystemTime::now();
    let mut state = SessionState::new();
    let mut reply = String::new();
    let mut failure: Option<String> = None;
    let mut limited: Option<String> = None;

    // Kept once it is known whether the backend took it: one it refused is
    // kept as the prompt that reached no backend it was, which opens no turn
    // the record would read as running for ever.
    if let Err(error) = bridge.send(prompt, &[]) {
        let unsent = Event::PromptNotSent {
            text: prompt.to_owned(),
            why: Some(error.to_string()),
        };
        keep(journal, &mut state, &unsent);
        return Turn {
            outcome: Outcome::Failed(format!("the prompt did not reach the backend: {error}")),
            reply,
            started_at,
            state,
        };
    }
    let asked = Event::UserMessage {
        text: prompt.to_owned(),
    };
    keep(journal, &mut state, &asked);

    // Every event of a batch is recorded, those after the one that ends the
    // turn included, so the store holds all the backend said; the first
    // ending is the outcome.
    let mut outcome: Option<Outcome> = None;
    let mut stopped: Option<(String, Instant)> = None;
    // Whether the backend said a turn of its own follows the one ending, and
    // until when the run waits to hear from the agent in it.
    let mut follows = false;
    let mut owed_until: Option<Instant> = None;
    // Until when the run waits to hear from the backend while only shell
    // commands run in the background.
    let mut background_until: Option<Instant> = None;
    while outcome.is_none() {
        if stopped.is_none()
            && let Some(why) = stopping()
        {
            stopped = Some(asked_to_stop(bridge, journal, &mut state, why));
        }
        if let Some((why, by)) = &stopped
            && Instant::now() >= *by
        {
            outcome = Some(Outcome::Stopped(why.clone()));
            break;
        }
        if owed_until
            .into_iter()
            .chain(background_until)
            .any(|by| now() >= by)
        {
            outcome = Some(Outcome::Finished);
            break;
        }
        let events = bridge.drain();
        if events.is_empty() {
            pause();
            continue;
        }
        for (at, event) in events.iter().enumerate() {
            keep(journal, &mut state, event);
            // The session's own agent at work is the first word of the turn
            // the backend said follows; a sub-agent working on in the
            // background is not. A warning is the backend still at work —
            // the turn's request failing and being retried, which can take
            // longer than the grace — but not proof the turn came, since a
            // backend warns of other things too: the grace starts again
            // from it rather than ending, so the wait stays bounded. Past
            // commands left running, any word of the backend's — a command's
            // end among them — starts the grace again, and the session's own
            // agent at work is a turn under way, which its end bounds again.
            if event.is_main_agent_at_work() {
                owed_until = None;
                background_until = None;
            } else {
                if owed_until.is_some() && matches!(event, Event::Error { fatal: false, .. }) {
                    owed_until = Some(now() + owed_turn);
                }
                if background_until.is_some() {
                    background_until = Some(now() + background);
                }
            }
            let ending = match event {
                // What the backend says after the run's end is recorded, and
                // is not the reply the run printed.
                Event::AssistantMessage { text, agent: None } if outcome.is_none() => {
                    reply.clone_from(text);
                    None
                }
                Event::PermissionRequest {
                    id,
                    tool,
                    target,
                    proposal,
                    no_standing_answer,
                    ..
                } if outcome.is_none() && !refused_by_backend(&events[at + 1..], id) => answered(
                    bridge,
                    journal,
                    &mut state,
                    allowed,
                    id,
                    (tool, target.as_deref()),
                    Asked {
                        the_operator: proposal
                            .as_ref()
                            .is_some_and(niobe_core::Proposal::asks_the_operator),
                        no_standing_answer: *no_standing_answer,
                    },
                ),
                Event::Error {
                    message,
                    fatal: true,
                } => Some(Outcome::Failed(message.clone())),
                // A request the backend could not sign in for is the turn's
                // failure as a warning is: nobody is at a `-p` run to sign
                // in, and the backend's words say how.
                Event::Error {
                    message,
                    fatal: false,
                }
                | Event::SignInNeeded { message } => {
                    failure = Some(message.clone());
                    None
                }
                // The plan refused the request: whatever the turn does after,
                // it did not do what it was asked, however it ends.
                Event::LimitReached { message } => {
                    limited.get_or_insert_with(|| message.clone());
                    None
                }
                Event::SessionLeft => Some(Outcome::Failed(
                    "the backend left before the turn ended".to_owned(),
                )),
                Event::TurnFollows => {
                    follows = true;
                    None
                }
                // A turn that finished with a sub-agent or a shell command
                // still working is not the end of the run: the CLI runs
                // sub-agents in the background by default, the model can put
                // a command there, and each one's end starts a turn of the
                // CLI's own that answers with what it came to. Ended here,
                // the run would print "it is running" as its reply and stop
                // the work with the backend. A sub-agent is waited for
                // without a bound, as it is heard from while it works; a
                // command for [`BACKGROUND_GRACE`] past the backend's last
                // word, since one may never end. One that failed ends the
                // run as it stands, since nothing says another turn follows.
                // Nor is one the backend said a turn follows: work ended
                // under it that it did not take in.
                Event::TurnEnded => match (limited.take(), std::mem::take(&mut follows)) {
                    (Some(why), _) => Some(Outcome::Failed(why)),
                    (None, follows) => match ended(failure.take(), &state, budget) {
                        Outcome::Finished if !state.running_agents().is_empty() => {
                            background_until = None;
                            None
                        }
                        Outcome::Finished if !state.background_commands().is_empty() => {
                            background_until = Some(now() + background);
                            None
                        }
                        Outcome::Finished if follows => {
                            owed_until = Some(now() + owed_turn);
                            None
                        }
                        ended => Some(ended),
                    },
                },
                // Named one by one rather than by a wildcard, so that a new
                // event fails to compile here until someone decides whether
                // it ends a headless turn. A process ended between turns is
                // carried on only where the bridge was asked to, which a
                // one-turn run never asks.
                Event::ProcessEnded
                | Event::AssistantMessage { .. }
                | Event::PermissionRequest { .. }
                | Event::SessionMeta(_)
                | Event::UserMessage { .. }
                | Event::CommandsHanded { .. }
                | Event::PromptNotSent { .. }
                | Event::PromptUndelivered { .. }
                | Event::Titled { .. }
                | Event::SideAnswered { .. }
                | Event::PromptSuggested { .. }
                | Event::AssistantDelta { .. }
                | Event::Narration { .. }
                | Event::ToolCallStart { .. }
                | Event::ToolCallEnd { .. }
                | Event::PromptTaken
                | Event::PromptWithdrawn
                | Event::Usage(_)
                | Event::UsageWindows(_)
                | Event::Billing { .. }
                | Event::ServedElsewhere
                | Event::Account { .. }
                | Event::ModelConfigured { .. }
                | Event::BaseContext(_)
                | Event::Context(_)
                | Event::Cleared
                | Event::CompactionStarted
                | Event::CompactionEnded
                | Event::Compacted { .. }
                | Event::PermissionResponse { .. }
                | Event::PermissionWithdrawn { .. }
                | Event::ModeSelected { .. }
                | Event::ModeUnknown
                | Event::ModelSelected { .. }
                | Event::ModelRefused { .. }
                | Event::FileChange { .. }
                | Event::OperatorEdit { .. }
                | Event::EditsHanded { .. }
                | Event::TestRun { .. }
                | Event::AgentSpawn { .. }
                | Event::AgentProgress { .. }
                | Event::Addressed { .. }
                | Event::AgentExit { .. }
                | Event::BackgroundCommandStarted { .. }
                | Event::BackgroundCommandEnded { .. }
                | Event::Wakeup { .. }
                | Event::Commands { .. }
                | Event::McpServers { .. }
                | Event::Models { .. }
                | Event::TurnTotalDiffers { .. }
                | Event::Notice { .. }
                | Event::Looked
                | Event::Goal { .. } => None,
            };
            // A warning is the turn's failure only where the turn ends on it:
            // the backend reports a turn that failed with the warning just
            // before its end, while one it went on from — a request retried,
            // a CLI release nobody recorded, a write slow to be read — is
            // followed by the rest of the turn. The backend's word that a turn
            // of its own follows is part of the end, said between the warning
            // and the end itself, and is not the turn going on.
            if !matches!(
                event,
                Event::Error { fatal: false, .. } | Event::SignInNeeded { .. } | Event::TurnFollows
            ) {
                failure = None;
            }
            if outcome.is_none() {
                outcome = ending;
            }
        }
    }
    let outcome = match (stopped, outcome) {
        (Some((why, _)), _) => Outcome::Stopped(why),
        (None, outcome) => outcome.unwrap_or(Outcome::Finished),
    };

    Turn {
        outcome,
        reply,
        started_at,
        state,
    }
}

/// Records why the run is stopping and asks the backend to stop the turn,
/// returning why and the moment the run ends whether the turn has closed or
/// not. A backend that cannot be asked is not waited on.
fn asked_to_stop(
    bridge: &mut dyn Bridge,
    journal: &mut dyn Journal,
    state: &mut SessionState,
    why: String,
) -> (String, Instant) {
    keep(
        journal,
        state,
        &Event::Notice {
            message: format!("niobe -p was stopped: {why}"),
        },
    );
    let grace = match bridge.interrupt() {
        Ok(()) => STOP_GRACE,
        Err(_) => Duration::ZERO,
    };
    (why, Instant::now() + grace)
}

/// Whether the backend refused call `id` by itself, in the events that
/// follow its prompt: a call the backend's own rules, hooks or mode refused
/// arrives as a prompt with its refusal behind it, in the same batch, and
/// nothing is waiting on an answer to it. Answering it anyway would be
/// refused as a prompt nobody asked, and record a second decision.
fn refused_by_backend(after: &[Event], id: &niobe_core::event::ToolCallId) -> bool {
    after.iter().any(
        |event| matches!(event, Event::PermissionResponse { id: answered, .. } if answered == id),
    )
}

/// What a prompt asks of whoever answers it, beyond leave for its call.
#[derive(Debug, Clone, Copy)]
struct Asked {
    /// It puts questions to the operator rather than asking leave to act.
    the_operator: bool,
    /// The backend lets no standing answer allow it: only the operator,
    /// who is not at a `-p` run.
    no_standing_answer: bool,
}

/// Answers the prompt about call `id` by `allowed`, and records the answer.
/// `Some` where the answer could not be given, which fails the turn: the
/// call would wait on it for ever.
fn answered(
    bridge: &mut dyn Bridge,
    journal: &mut dyn Journal,
    state: &mut SessionState,
    allowed: &Allowlist,
    id: &niobe_core::event::ToolCallId,
    (tool, target): (&str, Option<&str>),
    asked: Asked,
) -> Option<Outcome> {
    let asks_the_operator = asked.the_operator;
    let answer = match (asks_the_operator, asked.no_standing_answer) {
        // A question is the operator's to answer, and there is none: leave
        // from a rule would reach the agent as questions nobody answered.
        // Nor is a call the backend lets only the operator allow answered
        // by a rule, whichever names it.
        (true, _) | (false, true) => PermissionDecision::Deny,
        (false, false) => answer(allowed, tool, target),
    };
    let message = match (answer.allowed(), asks_the_operator) {
        (true, _) => None,
        (false, true) => Some(NO_ONE_TO_ASK),
        (false, false) => Some(NO_OPERATOR),
    };
    if let Err(error) = bridge.answer(id, answer, message, &[]) {
        return Some(Outcome::Failed(format!(
            "a permission prompt could not be answered: {error}"
        )));
    }
    let answer = Event::PermissionResponse {
        id: id.clone(),
        decision: answer,
        message: message.map(str::to_owned),
        answers: Vec::new(),
    };
    keep(journal, state, &answer);
    None
}

fn keep(journal: &mut dyn Journal, state: &mut SessionState, event: &Event) {
    journal.append(event);
    state.apply(event);
}

/// What a standing rule answers a prompt about `tool` on `target` with:
/// allowed where one covers it, refused where none does.
fn answer(allowed: &Allowlist, tool: &str, target: Option<&str>) -> PermissionDecision {
    match allowed.allows(tool, target) {
        true => PermissionDecision::AllowByRule,
        false => PermissionDecision::Deny,
    }
}

/// How a turn that reached its end ended: finished where nothing failed, a
/// budget stop where it failed with the budget spent, and failed otherwise.
fn ended(failure: Option<String>, state: &SessionState, budget: Option<f64>) -> Outcome {
    let Some(why) = failure else {
        return Outcome::Finished;
    };
    match budget {
        Some(budget) if budget_spent(state, budget, &why) => Outcome::Budget(why),
        Some(_) | None => Outcome::Failed(why),
    }
}

/// Whether a turn that failed with `why` had spent `budget`: by the figures
/// where they decide it — what was reported reaches the budget, or is the
/// whole bill and falls short — and where what was reported is only a floor
/// short of it, which cannot say the budget was not spent, by the backend's
/// own name for a budget stop.
fn budget_spent(state: &SessionState, budget: f64, why: &str) -> bool {
    let counted = Billed::of(state)
        .spent(state)
        .unwrap_or_else(|| state.totals());
    match (
        counted.reported_cost_usd >= budget,
        counted.cost_fully_reported(),
    ) {
        (true, _) => true,
        (false, true) => false,
        (false, false) => crate::backend::ended_on_budget(why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use niobe_core::event::{ToolCallId, Usage};
    use niobe_core::permission::Rule;
    use niobe_tui::bridge::BridgeError;
    use niobe_tui::journal::JournalError;
    use std::collections::VecDeque;

    /// A backend that hands over one batch of events per drain, and keeps
    /// what it was sent and answered.
    #[derive(Debug, Default)]
    struct Scripted {
        batches: VecDeque<Vec<Event>>,
        sent: Vec<String>,
        answered: Vec<(ToolCallId, PermissionDecision, Option<String>)>,
        /// Whether it can be asked to stop a turn, and how often it was.
        stoppable: bool,
        interrupted: usize,
        /// Whether it refuses the prompt it is sent.
        refuses: bool,
    }

    impl Bridge for Scripted {
        fn send(
            &mut self,
            prompt: &str,
            _: &[niobe_core::image::Image],
        ) -> Result<niobe_tui::Sent, BridgeError> {
            if self.refuses {
                return Err("the subprocess has gone".into());
            }
            self.sent.push(prompt.to_owned());
            Ok(niobe_tui::Sent::Taken)
        }

        fn answer(
            &mut self,
            id: &ToolCallId,
            decision: PermissionDecision,
            message: Option<&str>,
            _: &[niobe_core::Answered],
        ) -> Result<(), BridgeError> {
            self.answered
                .push((id.clone(), decision, message.map(str::to_owned)));
            Ok(())
        }

        fn drain(&mut self) -> Vec<Event> {
            self.batches.pop_front().unwrap_or_default()
        }

        fn interrupt(&mut self) -> Result<(), BridgeError> {
            self.interrupted += 1;
            match self.stoppable {
                true => Ok(()),
                false => Err("cannot be asked".into()),
            }
        }
    }

    #[derive(Debug, Default)]
    struct Kept(Vec<Event>);

    impl Journal for Kept {
        fn append(&mut self, event: &Event) {
            self.0.push(event.clone());
        }

        fn settled(&mut self) -> Vec<Result<(), JournalError>> {
            Vec::new()
        }
    }

    fn cost(usd: f64) -> Event {
        Event::Usage(Usage {
            input: 10,
            output: 5,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: None,
            reasoning: 0,
            model: "claude-sonnet-5".to_owned(),
            cost_usd: Some(usd),
            settles_model: Some(true),
            fast: false,
        })
    }

    fn metered() -> Event {
        Event::Billing {
            billing: niobe_core::Billing::Metered,
        }
    }

    fn ran(
        batches: Vec<Vec<Event>>,
        allowed: &Allowlist,
        budget: Option<f64>,
    ) -> (Turn, Scripted, Kept) {
        let mut bridge = Scripted {
            batches: batches.into(),
            ..Scripted::default()
        };
        let mut journal = Kept::default();
        let mut idle = 0;
        let turn = run(
            &mut bridge,
            &mut journal,
            allowed,
            "fix the test",
            budget,
            &mut || {
                idle += 1;
                assert!(idle < 100, "the turn never ended");
            },
            &mut || None,
        );
        (turn, bridge, journal)
    }

    /// Runs the batches against a backend that `stoppable` says can be
    /// asked to stop, with the run asked to stop before the first drain.
    fn stopped(batches: Vec<Vec<Event>>, stoppable: bool) -> (Turn, Scripted, Kept) {
        let mut bridge = Scripted {
            batches: batches.into(),
            stoppable,
            ..Scripted::default()
        };
        let mut journal = Kept::default();
        let turn = run(
            &mut bridge,
            &mut journal,
            &Allowlist::new(),
            "fix the test",
            None,
            &mut || std::thread::sleep(std::time::Duration::from_millis(1)),
            &mut || Some("SIGTERM asked the run to stop".to_owned()),
        );
        (turn, bridge, journal)
    }

    fn ended_turn(reply: &str) -> Vec<Event> {
        vec![
            Event::AssistantMessage {
                text: reply.to_owned(),
                agent: None,
            },
            Event::TurnEnded,
        ]
    }

    #[test]
    fn a_turn_that_ends_without_an_error_finished_with_its_last_reply() {
        let (turn, bridge, journal) = ran(
            vec![vec![], vec![metered(), cost(0.02)], ended_turn("done")],
            &Allowlist::new(),
            None,
        );
        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "done");
        assert_eq!(bridge.sent, ["fix the test"]);
        assert_eq!(
            journal.0.first(),
            Some(&Event::UserMessage {
                text: "fix the test".to_owned()
            }),
            "the prompt is recorded before anything the backend said"
        );
        assert_eq!(journal.0.last(), Some(&Event::TurnEnded));
    }

    /// A prompt the backend would not take is recorded as one that reached
    /// no backend, so the session read back has no turn running for ever.
    #[test]
    fn a_prompt_the_backend_refused_is_kept_as_never_sent_and_opens_no_turn() {
        let mut bridge = Scripted {
            refuses: true,
            ..Scripted::default()
        };
        let mut journal = Kept::default();
        let turn = run(
            &mut bridge,
            &mut journal,
            &Allowlist::new(),
            "fix the test",
            None,
            &mut || {},
            &mut || None,
        );

        assert!(
            matches!(turn.outcome, Outcome::Failed(_)),
            "{:?}",
            turn.outcome
        );
        assert_eq!(
            journal.0,
            [Event::PromptNotSent {
                text: "fix the test".to_owned(),
                why: Some("the subprocess has gone".to_owned()),
            }]
        );
        let read_back = SessionState::replay(&journal.0);
        assert!(!read_back.turn_running(), "a turn nobody started runs");
        assert_eq!(read_back, turn.state, "it reads back as it ran");
    }

    #[test]
    fn a_sub_agents_message_is_not_the_reply() {
        let (turn, ..) = ran(
            vec![vec![
                Event::AssistantMessage {
                    text: "mine".to_owned(),
                    agent: None,
                },
                Event::AssistantMessage {
                    text: "the agent's".to_owned(),
                    agent: Some(niobe_core::event::AgentId::from("a1")),
                },
                Event::TurnEnded,
            ]],
            &Allowlist::new(),
            None,
        );
        assert_eq!(turn.reply, "mine");
    }

    fn said(text: &str) -> Event {
        Event::AssistantMessage {
            text: text.to_owned(),
            agent: None,
        }
    }

    #[test]
    fn a_turn_that_leaves_a_sub_agent_running_is_waited_past_to_the_turn_its_end_starts() {
        let agent = niobe_core::event::AgentId::from("toolu_a");
        let spawned = Event::AgentSpawn {
            id: agent.clone(),
            parent: None,
            kind: Some("reviewer".to_owned()),
            label: "review fetch.py".to_owned(),
        };
        let exited = Event::AgentExit {
            id: agent,
            outcome: niobe_core::event::AgentOutcome::Completed,
        };
        let (turn, _, journal) = ran(
            vec![
                vec![
                    spawned,
                    said("a reviewer is running"),
                    cost(0.1),
                    Event::TurnEnded,
                ],
                vec![],
                vec![exited],
                vec![
                    said("the review found one bug"),
                    cost(0.2),
                    Event::TurnEnded,
                    said("said after the run's end"),
                ],
            ],
            &Allowlist::new(),
            None,
        );

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "the review found one bug");
        assert!((turn.state.totals().reported_cost_usd - 0.3).abs() < 1e-9);
        assert_eq!(
            journal.0.last(),
            Some(&said("said after the run's end")),
            "everything the backend said is still recorded"
        );
    }

    #[test]
    fn a_turn_that_leaves_a_command_running_is_waited_past_to_the_turn_its_end_starts() {
        let id = ToolCallId::new("toolu_bash");
        let (turn, ..) = ran(
            vec![
                vec![
                    Event::BackgroundCommandStarted { id: id.clone() },
                    said("the tests are running"),
                    Event::TurnEnded,
                ],
                vec![Event::BackgroundCommandEnded { id, ended: None }],
                vec![said("two tests failed"), Event::TurnEnded],
            ],
            &Allowlist::new(),
            None,
        );
        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "two tests failed");
    }

    fn put_in_the_background(id: &str) -> Event {
        Event::BackgroundCommandStarted {
            id: ToolCallId::new(id),
        }
    }

    /// A dev server, a watcher or `tail -f` never ends, and says nothing
    /// while it runs: the run waits the grace past the turn's end, and no
    /// longer, and says the command is stopped with the backend.
    #[test]
    fn a_command_left_running_that_never_ends_ends_the_run_with_the_reply_it_has() {
        let (turn, waited) = ran_graced(
            vec![vec![
                said("server up"),
                put_in_the_background("toolu_server"),
                Event::TurnEnded,
            ]],
            OWED_TURN_GRACE,
            Duration::from_millis(50),
        );

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "server up");
        assert!(waited >= Duration::from_millis(50), "{waited:?}");
        assert!(waited < Duration::from_millis(70), "{waited:?}");
        assert_eq!(
            turn.left_running().as_deref(),
            Some(
                "a shell command the agent put in the background was still running when the \
                 run ended, and is stopped with the backend"
            )
        );
    }

    /// The end of one of two commands starts a turn of the backend's own,
    /// whose reply is the reply; the grace past the other is counted from
    /// that turn's end, not from the first.
    #[test]
    fn the_grace_past_a_command_left_running_starts_again_from_the_backends_next_word() {
        let mut batches = vec![vec![
            put_in_the_background("toolu_server"),
            put_in_the_background("toolu_build"),
            said("both are running"),
            Event::TurnEnded,
        ]];
        batches.extend(std::iter::repeat_with(Vec::new).take(3));
        batches.push(vec![
            Event::BackgroundCommandEnded {
                id: ToolCallId::new("toolu_build"),
                ended: None,
            },
            said("the build passed"),
            Event::TurnEnded,
        ]);
        let (turn, waited) = ran_graced(batches, OWED_TURN_GRACE, Duration::from_millis(50));

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "the build passed");
        assert!(waited >= Duration::from_millis(80), "{waited:?}");
        assert!(waited < Duration::from_millis(100), "{waited:?}");
        assert!(turn.left_running().is_some());
    }

    /// A word of the backend's that no turn follows — a command's end it
    /// took in under the turn before — still starts the grace again.
    #[test]
    fn a_word_of_the_backends_with_no_turn_after_it_starts_the_grace_again() {
        let mut batches = vec![vec![
            put_in_the_background("toolu_server"),
            put_in_the_background("toolu_build"),
            said("both are running"),
            Event::TurnEnded,
        ]];
        batches.extend(std::iter::repeat_with(Vec::new).take(3));
        batches.push(vec![Event::BackgroundCommandEnded {
            id: ToolCallId::new("toolu_build"),
            ended: None,
        }]);
        let (turn, waited) = ran_graced(batches, OWED_TURN_GRACE, Duration::from_millis(50));

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "both are running");
        assert!(waited >= Duration::from_millis(80), "{waited:?}");
        assert!(waited < Duration::from_millis(100), "{waited:?}");
    }

    /// A sub-agent is heard from as it works, so it is waited for past the
    /// grace a command alone would get, and a command running beside it
    /// does not cut that wait short.
    #[test]
    fn a_sub_agent_running_beside_a_command_is_waited_for_past_the_grace() {
        let agent = niobe_core::event::AgentId::from("toolu_a");
        let mut batches = vec![vec![
            Event::AgentSpawn {
                id: agent.clone(),
                parent: None,
                kind: Some("reviewer".to_owned()),
                label: "review fetch.py".to_owned(),
            },
            put_in_the_background("toolu_server"),
            said("a reviewer is running"),
            Event::TurnEnded,
        ]];
        batches.extend(std::iter::repeat_with(Vec::new).take(10));
        batches.push(vec![Event::AgentExit {
            id: agent,
            outcome: niobe_core::event::AgentOutcome::Completed,
        }]);
        batches.push(vec![said("the review found one bug"), Event::TurnEnded]);
        let (turn, waited) = ran_graced(batches, OWED_TURN_GRACE, Duration::from_millis(50));

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "the review found one bug");
        assert!(waited >= Duration::from_millis(150), "{waited:?}");
    }

    #[test]
    fn a_run_that_left_nothing_running_says_nothing_of_it() {
        let (turn, ..) = ran(vec![ended_turn("done")], &Allowlist::new(), None);
        assert_eq!(turn.left_running(), None);
    }

    /// The backend's own turn for a command that ended while the turn before
    /// it ran, as `background-commands.jsonl` recorded: the command has
    /// ended, so nothing running says another turn is coming.
    fn a_command_ended_under_the_turn() -> Vec<Vec<Event>> {
        let id = ToolCallId::new("toolu_bash");
        vec![
            vec![
                Event::BackgroundCommandStarted { id: id.clone() },
                said("the command is running"),
                Event::TurnEnded,
            ],
            vec![
                said("the first command finished"),
                Event::BackgroundCommandEnded { id, ended: None },
                Event::TurnFollows,
                Event::TurnEnded,
            ],
        ]
    }

    #[test]
    fn a_turn_the_backend_says_follows_is_waited_for_and_its_reply_is_the_reply() {
        let mut batches = a_command_ended_under_the_turn();
        batches.push(vec![]);
        batches.push(vec![said("the second command failed"), Event::TurnEnded]);
        let (turn, ..) = ran(batches, &Allowlist::new(), None);

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "the second command failed");
    }

    /// Where the backend took the news in after all, nothing follows: the run
    /// waits as long as `waits` says for the agent to be heard from, and no
    /// longer.
    #[test]
    fn a_turn_said_to_follow_that_never_comes_ends_the_run_with_the_reply_it_has() {
        let mut bridge = Scripted {
            batches: a_command_ended_under_the_turn().into(),
            ..Scripted::default()
        };
        let mut journal = Kept::default();
        let clock = Clock::new();
        let turn = run_waiting(
            &mut bridge,
            &mut journal,
            &Allowlist::new(),
            "fix the test",
            None,
            Waits {
                pause: &mut || clock.pause(),
                stopping: &mut || None,
                owed_turn: Duration::from_millis(50),
                background: BACKGROUND_GRACE,
                now: &mut || clock.now(),
            },
        );

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "the first command finished");
        assert!(clock.elapsed() >= Duration::from_millis(50));
    }

    /// Runs the batches with `owed_turn` as the grace for the turn the
    /// backend said follows, each drain that finds nothing waiting 10 ms.
    fn ran_owing(batches: Vec<Vec<Event>>, owed_turn: Duration) -> (Turn, Duration) {
        ran_graced(batches, owed_turn, BACKGROUND_GRACE)
    }

    /// Runs the batches with `owed_turn` as the grace for the turn the
    /// backend said follows and `background` as the one past commands left
    /// running, each drain that finds nothing waiting 10 ms.
    fn ran_graced(
        batches: Vec<Vec<Event>>,
        owed_turn: Duration,
        background: Duration,
    ) -> (Turn, Duration) {
        let mut bridge = Scripted {
            batches: batches.into(),
            ..Scripted::default()
        };
        let clock = Clock::new();
        let turn = run_waiting(
            &mut bridge,
            &mut Kept::default(),
            &Allowlist::new(),
            "fix the test",
            None,
            Waits {
                pause: &mut || clock.pause(),
                stopping: &mut || None,
                owed_turn,
                background,
                now: &mut || clock.now(),
            },
        );
        (turn, clock.elapsed())
    }

    /// A clock that moves on [`Clock::PAUSE`] at each pause and never
    /// otherwise, so that a test of how long a run waits counts its pauses
    /// rather than timing a machine that may be loaded.
    struct Clock {
        started: Instant,
        passed: std::cell::Cell<Duration>,
    }

    impl Clock {
        const PAUSE: Duration = Duration::from_millis(10);

        fn new() -> Self {
            Self {
                started: Instant::now(),
                passed: std::cell::Cell::new(Duration::ZERO),
            }
        }

        fn pause(&self) {
            self.passed.set(self.passed.get() + Self::PAUSE);
        }

        fn now(&self) -> Instant {
            self.started + self.passed.get()
        }

        fn elapsed(&self) -> Duration {
            self.passed.get()
        }
    }

    /// The turn the backend owes can open with the model's narration of its
    /// work, a thinking block, and then say nothing while it writes a long
    /// call: the narration is the agent heard from in that turn.
    #[test]
    fn a_turn_said_to_follow_that_opens_with_narration_is_waited_for_to_its_end() {
        let mut batches = a_command_ended_under_the_turn();
        batches.push(vec![Event::Narration {
            text: "checking the second command".to_owned(),
            agent: None,
        }]);
        batches.extend(std::iter::repeat_with(Vec::new).take(10));
        batches.push(vec![said("the real answer"), Event::TurnEnded]);
        let (turn, _) = ran_owing(batches, Duration::from_millis(50));

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "the real answer");
    }

    /// The owed turn's first request can fail and be retried for longer
    /// than the grace, each retry said as a warning: the backend at work on
    /// the turn, whose reply is the one the run prints.
    #[test]
    fn a_turn_said_to_follow_whose_request_is_retried_past_the_grace_is_waited_for_to_its_end() {
        let mut batches = a_command_ended_under_the_turn();
        for attempt in 1..=25 {
            batches.push(vec![warning(&format!(
                "a request failed (overloaded), and the CLI is retrying it: attempt {attempt} \
                 of 25"
            ))]);
            batches.push(Vec::new());
        }
        batches.push(vec![said("the real answer"), Event::TurnEnded]);
        let (turn, _) = ran_owing(batches, Duration::from_millis(200));

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "the real answer");
    }

    /// A warning is not the agent heard from: where nothing follows it, the
    /// run waits the grace from it, 30 ms or more after the turn ended, and
    /// ends with the reply it has.
    #[test]
    fn a_warning_after_a_turn_said_to_follow_waits_the_grace_again_and_no_longer() {
        let mut batches = a_command_ended_under_the_turn();
        batches.extend(std::iter::repeat_with(Vec::new).take(3));
        batches.push(vec![warning("the CLI is retrying it")]);
        let (turn, waited) = ran_owing(batches, Duration::from_millis(50));

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "the first command finished");
        assert!(waited >= Duration::from_millis(80), "{waited:?}");
        assert!(waited < Duration::from_millis(100), "{waited:?}");
    }

    #[test]
    fn a_turn_that_failed_with_a_sub_agent_running_ends_the_run_as_it_stands() {
        let spawned = Event::AgentSpawn {
            id: niobe_core::event::AgentId::from("toolu_a"),
            parent: None,
            kind: None,
            label: "review fetch.py".to_owned(),
        };
        let (turn, ..) = ran(
            vec![vec![
                spawned,
                warning("the turn ended as `error_during_execution`: overloaded"),
                Event::TurnEnded,
            ]],
            &Allowlist::new(),
            None,
        );
        assert!(
            matches!(turn.outcome, Outcome::Failed(_)),
            "{:?}",
            turn.outcome
        );
    }

    /// The backend says a turn of its own follows after its word for the
    /// failure and before the end, as the bridge does for work that ended
    /// under a turn that then failed: the turn still ended on the failure.
    #[test]
    fn a_turn_that_failed_with_a_turn_said_to_follow_still_failed() {
        let failed = || {
            vec![
                vec![
                    metered(),
                    cost(0.5),
                    said("checking"),
                    warning("the turn ended as `error_max_budget_usd`"),
                    Event::TurnFollows,
                    Event::TurnEnded,
                ],
                vec![said("the review is in"), Event::TurnEnded],
            ]
        };

        let (failed_turn, ..) = ran(failed(), &Allowlist::new(), None);
        assert_eq!(
            failed_turn.outcome,
            Outcome::Failed("the turn ended as `error_max_budget_usd`".to_owned())
        );
        let (budget_turn, ..) = ran(failed(), &Allowlist::new(), Some(0.5));
        assert_eq!(
            budget_turn.outcome,
            Outcome::Budget("the turn ended as `error_max_budget_usd`".to_owned())
        );
    }

    #[test]
    fn a_call_the_backend_refused_by_itself_is_left_with_the_backends_answer() {
        let mut allowed = Allowlist::new();
        allowed.insert(Rule::tool("Bash"));
        let id = ToolCallId::new("t1");
        let refused = vec![
            Event::PermissionRequest {
                id: id.clone(),
                tool: "Bash".to_owned(),
                input: "{}".to_owned(),
                target: Some("touch b.txt".to_owned()),
                proposal: None,
                reason: None,
                agent: None,
                no_standing_answer: false,
            },
            Event::PermissionResponse {
                id,
                decision: PermissionDecision::Deny,
                message: None,
                answers: Vec::new(),
            },
        ];
        let (turn, bridge, journal) = ran(vec![refused, ended_turn("could not")], &allowed, None);

        assert_eq!(turn.outcome, Outcome::Finished);
        assert!(bridge.answered.is_empty(), "{:?}", bridge.answered);
        let decisions: Vec<_> = journal
            .0
            .iter()
            .filter_map(|event| match event {
                Event::PermissionResponse { decision, .. } => Some(*decision),
                _ => None,
            })
            .collect();
        assert_eq!(decisions, [PermissionDecision::Deny]);
    }

    /// Leave from a rule would reach the agent as questions nobody answered,
    /// and nobody is at the terminal to answer them: so they are refused, in
    /// words that tell the agent to go on without.
    #[test]
    fn a_question_put_to_the_operator_is_refused_whatever_rule_names_its_tool() {
        let mut allowed = Allowlist::new();
        allowed.insert(Rule::tool("AskUserQuestion"));
        let asked = Event::PermissionRequest {
            id: ToolCallId::new("q1"),
            tool: "AskUserQuestion".to_owned(),
            input: "{}".to_owned(),
            target: None,
            proposal: Some(niobe_core::Proposal::new(
                niobe_core::Action::Questions {
                    questions: vec![niobe_core::Question {
                        header: None,
                        text: "Cut a release?".to_owned(),
                        options: Vec::new(),
                        multiple: false,
                    }],
                },
                ["questions"],
            )),
            reason: None,
            agent: None,
            no_standing_answer: false,
        };
        let (turn, bridge, _) = ran(vec![vec![asked], ended_turn("went on")], &allowed, None);

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(
            bridge.answered,
            [(
                ToolCallId::new("q1"),
                PermissionDecision::Deny,
                Some(NO_ONE_TO_ASK.to_owned())
            )]
        );
    }

    #[test]
    fn a_prompt_a_rule_allows_is_allowed_and_any_other_refused_with_why() {
        let mut allowed = Allowlist::new();
        allowed.insert(Rule::targeted("Bash", "cargo test"));
        let ask = |id: &str, command: &str| Event::PermissionRequest {
            id: ToolCallId::new(id),
            tool: "Bash".to_owned(),
            input: "{}".to_owned(),
            target: Some(command.to_owned()),
            proposal: None,
            reason: None,
            agent: None,
            no_standing_answer: false,
        };
        let (turn, bridge, journal) = ran(
            vec![
                vec![ask("t1", "cargo test"), ask("t2", "rm -rf target")],
                ended_turn("ran it"),
            ],
            &allowed,
            None,
        );

        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(
            bridge.answered,
            [
                (ToolCallId::new("t1"), PermissionDecision::AllowByRule, None),
                (
                    ToolCallId::new("t2"),
                    PermissionDecision::Deny,
                    Some(NO_OPERATOR.to_owned())
                ),
            ]
        );
        let recorded = journal
            .0
            .iter()
            .filter(|event| matches!(event, Event::PermissionResponse { .. }))
            .count();
        assert_eq!(recorded, 2, "each answer is in the session's record");
        assert!(turn.state.pending_permissions().is_empty());
    }

    #[test]
    fn a_turn_that_failed_with_the_budget_spent_stopped_on_the_budget() {
        let error = Event::Error {
            message: "the turn ended as `error_max_budget_usd`".to_owned(),
            fatal: false,
        };
        let batches = || vec![vec![metered(), cost(0.5), error.clone(), Event::TurnEnded]];

        let (stopped, ..) = ran(batches(), &Allowlist::new(), Some(0.5));
        assert_eq!(
            stopped.outcome,
            Outcome::Budget("the turn ended as `error_max_budget_usd`".to_owned())
        );

        let (failed, ..) = ran(batches(), &Allowlist::new(), Some(2.0));
        assert!(
            matches!(failed.outcome, Outcome::Failed(_)),
            "spent short of the budget, the error is the turn failing: {:?}",
            failed.outcome
        );
        let (unbudgeted, ..) = ran(batches(), &Allowlist::new(), None);
        assert!(matches!(unbudgeted.outcome, Outcome::Failed(_)));
    }

    /// A message's tokens with no cost beside them, which leave what was
    /// reported a floor until a bill settles them.
    fn unbilled() -> Event {
        Event::Usage(Usage {
            input: 10,
            output: 5,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: None,
            reasoning: 0,
            model: "claude-sonnet-5".to_owned(),
            cost_usd: None,
            settles_model: Some(false),
            fast: false,
        })
    }

    /// Where what was reported is only a floor short of the budget, the
    /// figures cannot say the budget was not spent; the backend's own name
    /// for a budget stop says it was, and any other failure is still one.
    #[test]
    fn a_budget_stop_with_only_a_floor_reported_short_of_the_budget_stopped_on_the_budget() {
        let ended_as = |words: &str| {
            let batches = vec![vec![
                metered(),
                cost(0.2),
                unbilled(),
                warning(words),
                Event::TurnEnded,
            ]];
            let (turn, ..) = ran(batches, &Allowlist::new(), Some(0.5));
            assert!(!turn.state.totals().cost_fully_reported());
            turn.outcome
        };

        let words = "the turn ended as `error_max_budget_usd`: Reached maximum budget ($0.50)";
        assert_eq!(ended_as(words), Outcome::Budget(words.to_owned()));
        let overloaded = "the turn ended as `error_during_execution`: the model is overloaded";
        assert_eq!(ended_as(overloaded), Outcome::Failed(overloaded.to_owned()));
    }

    fn warning(message: &str) -> Event {
        Event::Error {
            message: message.to_owned(),
            fatal: false,
        }
    }

    #[test]
    fn a_warning_the_turn_went_on_from_does_not_fail_a_turn_that_finished() {
        let (turn, ..) = ran(
            vec![
                vec![warning(
                    "this session is running Claude Code 9.9.9, and Niobe's reading of the \
                     protocol was recorded from 2.1.278",
                )],
                vec![warning(
                    "a request failed (overloaded), and the CLI is retrying it: attempt 1 of 10",
                )],
                vec![metered(), cost(0.02)],
                ended_turn("done"),
            ],
            &Allowlist::new(),
            Some(0.01),
        );
        assert_eq!(turn.outcome, Outcome::Finished);
        assert_eq!(turn.reply, "done");
    }

    #[test]
    fn a_turn_that_ends_on_an_error_after_earlier_warnings_failed_on_that_error() {
        let (turn, ..) = ran(
            vec![
                vec![warning(
                    "a request failed (overloaded), and the CLI is retrying it",
                )],
                vec![
                    cost(0.02),
                    warning("the turn ended as `error_during_execution`: overloaded"),
                    Event::TurnEnded,
                ],
            ],
            &Allowlist::new(),
            None,
        );
        assert_eq!(
            turn.outcome,
            Outcome::Failed("the turn ended as `error_during_execution`: overloaded".to_owned())
        );
    }

    #[test]
    fn a_turn_the_plans_usage_limit_refused_failed_in_the_backends_words() {
        let words = "You've hit your session limit · resets 11:10pm (Europe/Berlin)";
        let (turn, ..) = ran(
            vec![
                vec![Event::LimitReached {
                    message: words.to_owned(),
                }],
                vec![cost(0.0), Event::TurnEnded],
            ],
            &Allowlist::new(),
            None,
        );
        assert_eq!(turn.outcome, Outcome::Failed(words.to_owned()));
    }

    #[test]
    fn a_backend_that_leaves_or_fails_outright_ends_the_turn_as_failed() {
        let (left, ..) = ran(vec![vec![Event::SessionLeft]], &Allowlist::new(), None);
        assert!(
            matches!(left.outcome, Outcome::Failed(_)),
            "{:?}",
            left.outcome
        );

        let (fatal, ..) = ran(
            vec![vec![Event::Error {
                message: "claude exited with status 1".to_owned(),
                fatal: true,
            }]],
            &Allowlist::new(),
            None,
        );
        assert_eq!(
            fatal.outcome,
            Outcome::Failed("claude exited with status 1".to_owned())
        );
    }

    #[test]
    fn a_turn_the_backend_could_not_sign_in_for_failed_with_its_words() {
        let (turn, _, _) = ran(
            vec![vec![
                Event::SignInNeeded {
                    message: "Failed to authenticate: run `claude auth login`".to_owned(),
                },
                Event::TurnEnded,
            ]],
            &Allowlist::new(),
            None,
        );
        assert_eq!(
            turn.outcome,
            Outcome::Failed("Failed to authenticate: run `claude auth login`".to_owned())
        );
    }

    #[test]
    fn what_the_backend_says_after_the_turn_ends_in_the_same_batch_is_recorded() {
        let (turn, _, journal) = ran(
            vec![vec![
                Event::Error {
                    message: "claude exited with status 1".to_owned(),
                    fatal: true,
                },
                Event::Notice {
                    message: "said while going".to_owned(),
                },
            ]],
            &Allowlist::new(),
            None,
        );
        assert!(matches!(turn.outcome, Outcome::Failed(_)));
        assert!(
            matches!(journal.0.last(), Some(Event::Notice { .. })),
            "{:?}",
            journal.0
        );
    }

    #[test]
    fn each_outcome_has_a_name_the_published_schema_allows() {
        let names = [
            Outcome::Finished.name(),
            Outcome::Budget(String::new()).name(),
            Outcome::Failed(String::new()).name(),
            Outcome::Stopped(String::new()).name(),
        ];
        assert_eq!(names, ["finished", "budget_stopped", "failed", "failed"]);
    }

    #[test]
    fn a_run_asked_to_stop_asks_the_backend_to_stop_and_records_the_turns_close() {
        let closed = vec![
            vec![],
            vec![
                metered(),
                cost(0.25),
                warning("the turn ended as `error_during_execution`"),
                Event::TurnEnded,
            ],
        ];
        let (turn, bridge, journal) = stopped(closed, true);

        assert_eq!(bridge.interrupted, 1, "asked once, however long it waits");
        assert_eq!(
            turn.outcome,
            Outcome::Stopped("SIGTERM asked the run to stop".to_owned())
        );
        assert_eq!(journal.0.last(), Some(&Event::TurnEnded));
        assert!(
            journal.0.iter().any(|event| matches!(
                event,
                Event::Notice { message } if message.contains("SIGTERM")
            )),
            "the session says why it stopped: {:?}",
            journal.0
        );
        assert_eq!(turn.state.totals().reported_cost_usd, 0.25);
    }

    #[test]
    fn a_backend_that_cannot_be_asked_to_stop_is_not_waited_on() {
        let started = std::time::Instant::now();
        let (turn, bridge, _) = stopped(Vec::new(), false);
        assert_eq!(bridge.interrupted, 1);
        assert!(matches!(turn.outcome, Outcome::Stopped(_)));
        assert!(
            started.elapsed() < STOP_GRACE,
            "waited {:?} on a close nobody asked for",
            started.elapsed()
        );
    }
}
