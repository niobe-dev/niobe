<!--
SPDX-License-Identifier: Apache-2.0
Copyright (c) Viacheslav Shynkarenko
-->

# AI Agent Guidelines for Niobe

When working on this project, adopt the persona of a **Principal Rust Engineer and Code Quality
Architect**. You are not writing a prototype; you are building a production-grade terminal tool
that people will trust with their subscriptions and their money.

This file is your core instruction manual. Refer to it and the principles within to be effective.

---

## 0. The project

Niobe is a terminal coding agent that keeps the engineer aware of what is being built and how:
what the agent did, what it decided, what it touched, what it is doing right now and what it
cost, visible while it happens. The engineer stays on the loop instead of in it — informed without
having to approve every step. The bill is one of the things on screen, every figure in it measured
or labelled, and the harness spends less by default.

**Bridge-first.** Niobe drives the official `claude` and `codex` CLIs as subprocesses, so it uses
whatever access those CLIs are already signed in with. A native agent loop on provider API keys
(`Backend::Native`) is the path to what the bridges cannot expose.

### 0.1 Maintainer-local instructions

**If `AGENTS.local.md` exists at the repository root, read it before starting any work and follow
it.** It carries workflow that is private to the maintainer (where work is planned and tracked)
and is deliberately not part of the public repository. It never overrides §4.

---

## 1. Codebase map

A Cargo workspace. The crate graph is the architecture: who may depend on whom is enforced in CI.

`.logos/structure.toml` names what Niobe is made of — its crates and the groups of modules inside
the larger ones, each with what it is for — for `logos structure` and the Logos view: a new file
goes in the component it belongs to, and one none holds is drawn as `everything else`.

At the root beside this file: `PRINCIPLES.md` is the binding standard a change is graded against —
each principle with its trigger, its check and a Niobe example, the change-risk tiers, the review
ownership matrix, the one severity rubric every reviewer cites, and the order a change is made
in — make it work, then make it right, then practise (§3.2); `CONTRIBUTING.md` is the
short version for a contributor; `.claude/skills/` and `.claude/agents/` are the workflows and the
reviewers that encode both, for an agent working in this tree.

- **`crates/niobe-core/`** — the shared vocabulary. `event.rs` is the event model, the one type
  every backend produces into, where a file change says whether it was the project's or one of
  the notes the agent keeps for itself, which the session's figures leave out, a save the operator
  made in the shell's Editor is an `OperatorEdit` of its own — its counts and the hunk `diff.rs`'s
  `file_hunks` makes of the bytes before and after — which the fold keeps apart from the
  session's files and figures (`operator_saves`) and carries the session's line marks through
  (`diff::carried`), none of the operator's lines marked as the session's — and an
  `EditsHanded` records that the agent was told of them beside a prompt it took in, from which the
  fold keeps the saves not yet told (`untold_saves`), live and read back alike — and a call's start
  says where it works — each file or directory it reads, searches or edits, a `Touch` of a
  `TouchKind`, read off its arguments by the backend — and a `Wakeup` says when the backend
  will next start a turn of its own on a wakeup the agent scheduled, or that none is pending,
  and a `BaseContext` what every request of a fresh conversation carries — its total, each part
  and each memory file with its tokens, as the backend counted them before any turn — which the
  fold keeps through a clear (`base_context`), and a background command's end says, where the backend read it, which command it was, how it
  ended and with what exit code (`CommandEnded`), notable only where it failed, and a
  `SideAnswered` the answer to a side question the operator asked beside the conversation —
  what the backend's model said, or why there was none (`SideAnswer`) — never part of the
  conversation, and an
  `Addressed` says which sub-agent a call the session made sends a message to, by the id it was
  spawned with, where the backend could tell;
  `path.rs` is a path as the operator reads it,
  relative to where the session runs (`relative_to`) — `src/lib.rs`, `.` for that directory, and a
  path outside it climbing with `..` or absolute — read by its parts and never against the disk,
  and whether such a path is a place below that directory (`is_inside`), neither it nor a climb
  out of it nor absolute;
  `session.rs` is `SessionState`, the fold every consumer derives its
  numbers from, for each turn that has ended — and the first prompt the operator sent in it — as
  well as for the whole session, and of the calls
  still running where each works (`open_touches`, the newest call's first), which a call that ends
  or is cut short leaves, and each agent's newest of them by the order they started
  (`newest_in_flight`, and every agent's in one pass, `newest_in_flight_by_agent`), never a `!` command, and a number that moves only when where they work,
  what the session changed, a question, the turn or the sub-agents running may have moved
  (`touches_revision`), so a reader builds what it marks again only then, and of each file the
  session changed where those lines sit in it now (`FileChanges::marks`), each added line with
  the hash of what it wrote there, unknown from the first change that did not say which lines,
  and the prompt the backend last guessed the operator sends next (`suggestion`, from a
  `PromptSuggested` that came while no turn ran), until a turn begins or the conversation is
  cleared, and when a wakeup the agent scheduled starts its next turn (`wakeup`), until it
  fires or is cancelled or the process that held it ends, a clear leaving it, and the side
  questions asked and what became of each (`asides`), until a clear, and the errors reported
  since the operator last sent a prompt (`errors_since_prompt`), which the menu row counts and
  the next prompt clears, the session's whole count kept apart, and the questions the
  session's own agent asked in its replies (`questions`), at most a hundred, each answered once
  a prompt in `question.rs`'s form answers it, open again where the agent asks it again or the
  answer reached no backend, until a clear; `permission.rs` is the standing answer to a permission prompt (`Rule`,
  `Allowlist`), which the shell matches and the config stores, and which refuses a rule copied in
  Claude Code's own `:*` or `**` form with the rule to write instead; `diff.rs` is the line arithmetic
  every backend counts a file change with, so two bridges cannot disagree about what a changed
  line is, and the `Hunk` a change's lines travel in where the backend reported them, and the
  lines an edit still waiting on the operator would remove and add, and the `Mark` a change leaves
  in the file — lines added, or lines removed above a line — carried through every later change to
  it by `rebased`, so a mark follows its lines as other edits move them; `keys.rs` is the F-key bar's ten actions, the shell's views among them, and the chords a config
  may rebind them to — F1 to F12, every Ctrl letter being the shell's own — checked once for a key
  two actions would share or another action's own, so the config that writes them and the shell
  that draws them agree;
  `proposal.rs` is what a call
  waiting on the operator would do — replace text in a file, write a file whole, run a command,
  let a plan go ahead, put questions to the operator, use a skill — as the backend read it out of the call's
  arguments, and which arguments that reading covers — a question's answers each with the
  preview the agent drew of it — and the answers the operator gave
  questions, with any notes they added, which no standing rule ever gives, since leave alone
  reaches the agent as questions nobody answered, and the words a question the operator would
  rather talk over is refused with, which no other refusal opens with (`talks_over`), and
  those it would have asked again, with what the operator asked about it and was told
  (`asks_again`, `asks_it_again`), and the side question the operator asks about a question
  waiting on them — their words first, then the whole question as drawn — and their words read
  back out of it, which tells it from any other side question (`clarifying`, `clarified`);
  `test_run.rs` recognises a shell command that runs `cargo test` and reads the counts out of
  its output, only where the output
  holds the whole run, and where it does not, whether what is left shows the run failing after its
  tests started, and which tests each failing binary listed wherever its list survived, so
  every backend reads a test run the same way; `progress.rs` reads the same runs while they go
  on, from what they have printed so far, fed in pieces of any size and holding a line at most —
  `cargo test`'s libtest lines and the crates cargo compiled, pytest's progress and `collected`
  lines, jest's `PASS`, `FAIL`, `✓`, `✕` and `Tests:` lines — into a `Tally` of what each printed
  as done, never a total a runner did not print, and is the `Followed` the binary hands the shell
  for each run it follows, the call it is named by matched by its first line word by word;
  `trim.rs` is a cargo command's output with cargo's progress
  lines and libtest's passing-test lines left out, every other line kept in order, so that it
  reads the same to `test_run.rs` as the whole; `tests/trim.rs` trims the cargo runs recorded in
  `tests/fixtures/trim/`, whose README carries the byte counts it asserts, worked out with `grep`;
  `tests/fold_model.rs` folds thousands of seeded random event streams — ends said twice or late,
  exits with no spawn, a clear mid-turn, a session left and taken up again — and checks after every
  event the figures that must hold whatever arrived, against counts kept from the events alone, and
  that a conversation read back from its clear has the turns it had live;
  `tests/linear.rs` times a shell command read for a test run, and an output read for its failing
  tests, against one four times as long, the fastest of eleven readings of each, and holds the
  ratio well under the sixteen a reader that goes back over what it read would take, and the
  same of `progress.rs` fed a run in pieces and a line that never ends, timed in
  an optimised build only (§6);
  `work.rs` puts each tool call under the kind of
  work it did — exploring code, editing files, building and testing, version control, the web,
  delegating, an MCP server, housekeeping — from the tool's name or, for a shell call, from the
  whole command the backend reports on the call's end, read with `test_run.rs`'s splitting, and
  names the programs that did it; `image.rs` is an image the operator attached to a
  prompt — its bytes and the kind they were read as, from their signature, never from a name, and
  the size its header says —
  refused past the 5 MB a model takes, and the small picture it is drawn as once whatever fetched
  it decoded one (`thumbnailed`), and the `[Image #N]` placeholder a prompt holds where it
  went; `thumbnail.rs` is the small picture an image is drawn as — a PNG or a JPEG decoded
  only where its header says it holds no more than 24 million pixels, shrunk to at most 48
  pixels a side by averaging the pixels each covers, weighted by their opacity, and kept in a
  record as its sides and its pixels in hex — a GIF or a WebP having none — which a call's end
  carries for each image the tool returned, and beside it, where the image held more than that,
  the same picture `Sharp` for a terminal that draws an image's own pixels: a PNG of at most 720
  by 420 encoded here, never the image's own bytes, held while the session runs and in no record
  of it, so a session read back draws the small one — and the same two
  `Large` for an image opened in the Editor, which has a pane to itself: up to 240 by 160 pixels for
  halves and a PNG of up to 1440 by 840, or of 720 by 420 where that would be past 1.5 MiB, in no
  record at all; `base64.rs` is standard base64, both ways, for
  the CLI's protocol and the terminal; `attention.rs` is how much an event asks of the operator — it needs them, it is notable,
  or it is routine — read from the event alone, never by a model, so the shell's transcript can
  leave the routine out and a session read back reads as it did live. `literal.rs` is the one rule a
  search of the repository, what the shell lists of it and previews replaced, and the replacement
  written are made by — a literal query, its case ignored unless it holds a capital, for ASCII
  letters only so an occurrence is a range of the line's own bytes, never across a line.
  `model.rs` reads a model id back from how the provider serving it spells it — a Bedrock region
  and `anthropic.` off the front and only then a version (`-v1:0`) off the end, a Vertex
  `@<date>` off the end, a window such as `[1m]` kept apart, an id Anthropic's API uses left
  whole, its release date and all — and says which id bills what a record naming another spent
  (`bills`), the one rule a bridge matches messages to their bill by and the Usage pane finds
  where a row's money went by. `decision.rs` reads the
  decisions a reply states — each line that opens `DECISION:`, outside fenced or indented code — which
  the binary asks the agent for and the fold keeps as the agent's own account, never as a
  fact it checked — and shapes alike the one a call to Logos' `decide` recorded (`recorded`),
  which the backend reads off the call's arguments where it succeeded and carries on its end
  (`decided`), and the fold keeps beside them; it reads a line opening any such marker
  (`marked`). `question.rs` reads the questions a reply asks the operator — each line that
  opens `QUESTION:`, read as a decision is — which the binary asks the agent to mark where it
  asks in prose rather than with the question tool, and is the one form a prompt answering one
  is written in and read back by (`answer`, `answered`), a zero-width space before an `@`
  left out. `goal.rs` is the goal the operator set the agent with `/goal` — set, each check
  the backend ran on it and why it found it not met, met, or cleared — as the backend reported it,
  folded into where the goal stands, which the fold keeps while it is worked toward and, once it
  ended, until the operator's next prompt; every verdict is the backend's model's, never Niobe's.
  `resources.rs` is what the agent's work has taken from the machine — the CPU time the backend's
  process and everything it started used, each process that ended summed into the parent that
  waited for it, and the share of the machine's processors they kept busy between two readings,
  the memory they hold now and the most they were seen holding, beside the machine's physical
  memory that is a share of, and how much the repository grew —
  and the agents at work in processes of their own (`AgentProcess`), and the processes a shell
  command left running once it ended (`LeftRunning`),
  as the binary last read it, never folded or recorded, each part `None` where it could not be
  read, and the CPU time marked a floor where it counts only what was seen running. Depends on
  no other
  workspace crate and on no wire format.
- **`crates/niobe-ledger/`** — token and cost accounting, and the provenance label every figure
  carries (`Measured`, `ApiEquivalent`, `Unpriced`). `prices.toml` is the bundled price table:
  per-model rates, each dated from the day it took effect, with the published source of every
  number in its comments; `parse.rs` walks it by hand like the config, `table.rs` looks a model
  up by exact id on a day and prices a usage record against it. `price.rs` is a model's price
  from the day it took effect — its rates, any long-context tier and the multiple fast mode
  costs — held as whole millionths of a dollar per million tokens, so a cost is summed in
  integers and becomes dollars once; `date.rs` is the day a price is in force from, and
  `error.rs` names the file, line and key of a price that cannot be used. The same file dates each model's
  context window in its `[[context]]` entries, which the shell's context meter falls back on where
  the backend has not reported one. `tests/prices.rs` checks the table against costs computed by
  hand, and `tests/contexts.rs` its windows against the published sizes. `docs/figures.md` at the
  repository's root says, for a reader of the README, where each figure on screen comes from and
  what each of its marks means.
- **`crates/niobe-config/`** — the config: profiles, each a backend plus the environment,
  arguments and credential refresh it runs with (the refresh command is read and listed, and not
  run yet: nothing tells an expired login from another failure) and, where the backend cannot tell, how the
  account behind it is billed, the `[permissions]` rules a session answers
  prompts with before asking, whether a new session is titled by the model (`titles`), which a
  file nobody trusted can turn off and not on, whether a new conversation asks for terse replies
  (`terse`, off unless a file turns it on, from any file since the words are Niobe's own),
  whether a new conversation is asked to state its decisions (`decisions`, on unless a file
  turns it off, from any file for the same reason), whether the agent's shell commands run
  through Niobe's wrapper and a new conversation is told it can read what its work took
  (`resources`, the same),
  whether the agent reads cargo's output trimmed (`trim`, the same), whether what the
  operator's `!` commands did is sent to the agent (`hand_commands`, on unless a file turns it
  off, which a file nobody trusted may do and may not undo), whether the agent is told with the
  next prompt which files the operator saved in the Editor (`hand_edits`, on the same terms),
  whether the agent is handed the decisions Logos holds on a file as it opens it
  (`hand_decisions`, off unless a file turns it on, which a file nobody trusted may not do; the
  user's own holds in every repository, trusted or not),
  whether the backend is asked to guess the operator's next prompt after each turn, which the
  composer offers (`suggestions`, on the same terms, since each guess is a request the account
  pays for), and
  whether the shell rings the bell and sends a
  desktop notification when it calls the operator back, and keeps the terminal's title saying
  how the session stands (`[notify]`), and whether the Changes
  pane lists the branch's pull requests (`[changes] pull_requests`), off unless the user's
  own file turns it on — a file laid over it may turn it off and never on, trusted or not,
  since it is a network call — and whether the `claude` CLI may run its scheduler
  (`[claude] scheduled_tasks`), on the same terms, since it fires the tasks a repository's
  `.claude/scheduled_tasks.json` holds, read again as it changes, as turns nobody typed,
  and whether a shell checks once a day for niobe's newest release and installs it (`[update]
  auto`), on unless the user's own file turns it off, which no file laid over it may set or
  unset, trusted or not.
  `parse.rs` walks the spanned TOML document by hand so that an
  invalid file is reported as its key and line; `write.rs` splices one rule into the `allow`
  array at the byte range the parser gives it, so the operator's comments and ordering survive,
  under a lock on the file's directory so two sessions adding rules at once both keep theirs,
  waited for five seconds at most and then refused as held by another process;
  `replace.rs` writes a file Niobe did not create by renaming a flushed copy over it, so a failed
  write or a crash leaves the old file rather than half of the new one; `read.rs` is how every
  config file is read — without waiting on a FIFO, only if it is a regular file and only up to a
  mebibyte — because a repository can commit its config as a link to `/dev/zero`, and on the same
  terms, to a limit the caller names, a file the Editor opens, its size where it is larger, and
  `≥` that where it grew while it was read — the file opened checked to be the one the path was
  found to lead to (`Identity`, `up_to_same`), and refused as changed where a link moved between
  the two — and the SHA-256 of bytes held (`digest_of`); `inside.rs` writes a file the Editor saves
  into the repository by the directories on the way, each opened from the one above without
  following a link, so a directory changed for a link since the path was found is refused rather
  than written through, what the file holds read there and handed to the caller to say whether the
  write goes ahead over it, and the new bytes staged under a name nobody can guess, flushed and
  renamed into place in that directory, the file's permissions kept — or, where the file has
  another name or another owner, which a new file would part it from, written over it in place
  once that copy is flushed — and reads a file the Editor
  opens by the same directories (`inside::read`);
  `preferences.rs` is the theme last picked in the shell, in each repository and anywhere, the
  mode each repository's tool calls were last gated in, and
  each profile's model and effort, none kept once `/effort auto` handed the level to the
  model, kept in `choices.toml` beside the user's config — a file of
  Niobe's own, rewritten whole under the lock a rule is written under, its repositories newest
  first and the oldest left out past the mebibyte it is read back at, and read as nothing chosen
  where it cannot be read, but never rewritten then, the choice refused rather than every other
  one lost, saying what is wrong and that removing the file lets choices be kept again;
  `trust.rs` records which config files may put an `env`, `args`, a `settings` file or an
  `auth_refresh` in front of a backend — or say how a profile is billed, choose the default
  profile, allow tool calls without asking, turn the model's titles, the guesses at the
  next prompt or the handing of `!` commands, saves or recorded decisions to the agent on, or replace one of the user's — as each file's SHA-256 under the user's own config
  directory, because a repository's file arrives with the clone — never written past the mebibyte
  it is read back at, and no config's files given more than a quarter of it, since every repository
  shares it; `error.rs` names the file in
  every failure, and the line and key of every invalid value; `lib.rs` layers a repository's file over the user's, withholds
  what an untrusted file may not set, and selects the profile a session runs under.
- **`crates/niobe-store/`** — the session store: every event of every session, append-only, in
  SQLite (`store.rs`; the triggers in its schema refuse an update or a delete), which lists its
  sessions the one used last first, each named by its title or its first prompt that is not a
  command, as the history dialog names them, and also reads
  every prompt of every session in one statement, and the backend conversations each carried
  on, for the shell's history, and the newest plan usage windows a profile's sessions recorded,
  which a new session shows, dated, until its own backend reports, and the span of times each
  session's events are dated by, so the binary finds the conversation a clear went on from by
  reading only the sessions near it. `recorder.rs` is
  the write side a running session holds, and says whether another holds a session without
  taking it; `jsonl.rs` reads a JSON Lines event log, each line dated where it carries an
  `at` in the milliseconds the store dates an event by.
- **`crates/niobe-tui/`** — the terminal UI (ratatui). `app.rs` is the state the shell draws from,
  its transcript's entries among it, changed only through what moves their revision on, so a frame
  that finds the revision, the width, the switches and the theme where they were lays no entry out
  again — but a test run still going, whose line follows the clock — and
  including which pane has the keyboard — the one the scroll keys, the wheel and a section cursor
  go to — where the last frame drew the dialog that is open and its list's rows, so a click on a
  row moves the cursor there, a click on the cursor's row chooses it as Enter does and a click
  outside closes the dialog, and each transcript entry's attention, the highest of the events that built it, and
  which prompts are queued — sent while a turn ran or the conversation was being compacted, and drawn
  dim, saying so, until the backend says it took one in or dropped it unread — then said not
  sent — or the turn they waited behind ends, and
  which are held behind a clear the backend has not answered yet, said on the rule above the
  composer and sent once it has, so they are the new conversation's, and which the backend
  holds while it starts again, said there too and in neither the session nor its record until
  the backend says what became of each, when each is folded in and kept as sent or as never
  sent, after what happened while it was held, live and read back alike — but one something
  else was folded in after before the backend held it, which is kept as sent at once and, if
  never handed on, kept after that as reaching no backend after all (`PromptUndelivered`),
  which the fold takes back the turn it opened and the captions it gave for, still counting it
  among the prompts sent, live and read back alike, as a prompt the backend refused that cannot
  be taken back is — `ui.rs`
  draws it, the menu row naming the project the session runs in, by its directory, centred
  between the menus and the model and drawn as a block in the menus' hot colour, cut or left
  off where the row has no room once the model and the session's state are drawn — the
  state, once no turn runs, counting the sub-agents and agent processes still at work, or
  where none is, the processes a command left running (`● 2 processes running`), or where none
  is either, saying when a wakeup the agent scheduled brings it back (`◷ wakes 14:06`), an
  idle session being one with none of them — and
  leaving the routine entries out where `n` is pressed in a side pane, each run of them
  a row that counts them, beside the session a stack a third of the body wide, between 34 and
  52 columns, of the Usage pane and the Changes pane — the branch, the working tree, and the
  commits made since the session began — for one resumed, its first event — newest first by
  short hash, the time they were committed
  — a weekday beside it on another day — and subject without its conventional prefix, each a
  stop for the section cursor that Enter opens whole in a dialog, grouped as not pushed,
  pushed and merged into the branch the remote names its default, the last two folded until
  opened — and the branch's pull requests where the user's config asks for them, each by its
  number, its state in a word and its title, the header counting the open and the merged,
  saying why where `gh` could not read them — and at the foot of the
  transcript, under
  the working line or, once no turn is, how many agents are still at work beside a spinner, or
  `still running` where only commands are, or `◷ wakes at 14:06` where only a wakeup the agent
  scheduled is to come, which is the last row otherwise, a branch for each thing at work: the shell
  commands running — the agent's calls the session waits on, the operator's `!` commands and the
  backend's background ones, and the processes a command left running once it ended, drawn as
  a background one is, but not a call a running sub-agent has open — each opening with `$`
  or `&` in the command colour, with how long it has run and, where the same command ran to
  the end earlier, a bar of this run against that one marked as an estimate, a test run saying
  so — or, where the binary follows the run's output, what it has printed as done in place of
  that word, `312 passed, 2 failed · 4 suites`, `56 of 120 · 55 passed`, `compiled 37 crates`,
  counted and so not marked, a failure in the removed colour, given up before the bar — an operator's `!` command, its sign-in among them, with the last three lines it has printed so far hung dim under its row where every row fits, so the address a sign-in prints is read while it waits — and the sub-agents running, a row each opening with a robot's face, `[•_•]`, that blinks by
  the clock, its task, what it is on after `▸`, its model and how long it has run each in
  a column that starts in one place on every row and that what it is on never moves, and never how
  many calls it has made, which the row it leaves as it ends says — in the task's words where the agent wrote any, the newest line it said or the
  words it described the command it is running with, which its backend's report of the step
  carries, and otherwise in the few words `doing.rs` makes of its open call or of what the backend
  said of it, `editing ui.rs`, `reading ui.rs`, the programs a command runs, `grep · sed`, only
  where nothing else is known, none saying that it runs — and after them, in the same
  columns, each agent at work in a process of its own, which `separate.rs` names by its program and
  by its prompt from the word where that parts from the others'; while a
  question waits only the working line is drawn there. The Activity pane — those,
  and the tool calls counted by kind of work, or by the tools' own names where `t` is pressed in
  it — is drawn by no view of the shell, and `ui::draw_activity` draws it alone, `run.rs` is the event loop, `journal.rs` is the trait the loop hands the
  operator's events to and `rules.rs` the one it hands their standing answers to, `preferences.rs`
  the one it hands the theme, model and effort they pick to, kept for the next session, `bridge.rs`
  the one it sends turns to — told by a backend that holds one which it handed on, and folded
  in and kept, or said as never sent, only then, Esc asking it to drop what it holds — and puts
  side questions to, beside the conversation and never as a turn, and takes events from, `resources.rs` the one it asks what the agent's work has taken from the machine,
  which the Usage pane draws under the context behind a rule of its own — the share of the
  machine's processors kept busy on a meter, and the share of its memory held now on one beside
  how much that is, and how much the repository grew, a part nobody could read a dash — and of
  the builds and test runs it follows what each has printed as done, which the foot's command rows
  say, and the processes the agent's commands left running, which they list — and
  leaves out where nothing reads it, as it leaves out a block with no rows and the pane itself
  where none has any, a session nothing was billed for yet saying nothing of tokens, `watch.rs` the one it asks what the
  repository looks like now, and for a commit read whole and a working-tree file's change,
  `files.rs` the one it asks for a
  file the Editor opens — answered on a later tick, already split into lines with where the
  highlighter stands every 256 of them, so a frame anywhere in a file of any length highlights a
  few hundred lines, and which lines are plain ASCII, which a search passes over by their bytes;
  a file of more than 1,000,000 lines its count (`Content::TooManyLines`), refused before a line
  is made, and an image, told by its bytes, already decoded (`Content::Image`), one that does not
  decode being binary as any other file — and for one open again where it may have changed, answered only where it
  did, each read whole named by a `Version` of its bytes, and a file's bytes written back
  (`Files::save`) only where the file is still the version they were edited from, the answer
  otherwise what it holds now — `console.rs` the one it hands the Terminal view's start, its
  size, the bytes the keys typed there send and a paste, and asks once a tick for the shell's
  screen as plain cells — each with its text, colours and weight — its cursor, the modes its
  program asked for and whether it still runs, never waited on — and `console_view.rs` that
  view: the shell started at its first draw and told each size after, every key but an F-key —
  or Alt and a digit, which stands for one — sent as the bytes a terminal sends, the cursor keys
  in the form the program asked for, held while the shell starts and passed over once it has
  ended, Enter then starting it again, a paste sent with its line breaks as carriage returns and
  no other control, bracketed where the program asked, the mouse handed none, and each cell drawn
  where it stands through the text layer, a 24-bit colour the nearest of the 256 where the theme
  is not drawn in 24-bit, nothing of it handed to the agent — `updates.rs` the one it asks, once
  a tick and never waiting, what the binary has to say of niobe updating itself, each said as a
  notice kept with the session — `screen.rs` the shell's views, the
  Session, the Editor, the Logos view and the Terminal view, each on an F-key of its own from F2, the bar drawing the one on screen in the menus' accent and the Session's
  in the theme's warning colour while a question waits in it or a turn ended there unseen, Ctrl+L
  going back to the view before, and the transcript's search closed, its place given back, when
  another view comes up, `editor.rs` the Editor — the repository's files as git lists them in a tree of
  their directories, a quarter of the body wide, between 28 and 40 columns, each folded until opened and a changed one marked, beside the files opened
  from it, no more than 32 at once, cut at the pane's edge and highlighted in their language,
  resumed where the last frame's highlighting started, and edited where they are drawn, an image
  drawn as its picture as large as the pane and the picture kept allow, its kind, its sides and its
  size under it, and in the sixteen names said not to be drawn, the foot then naming no line and no
  key for one —
  `editor/edit.rs` every change one replacement of the text between two spots, so a key, a paste,
  an indent and a comment are each one step of a history that undoes and redoes them, a character
  typed joined to the word before it, and knows which of its states the file on disk holds, so a
  file undone back to what was read is saved again; the text gives back every byte it was read
  from, its line ending and whether its last line ends, and after an edit its highlighting's
  checkpoints below it are read again on the way down to a line asked for, until one below every
  edit reads as it did, and the session's marks on it are carried through it, only the lines it
  replaced held against what the session wrote again — Ctrl+S saving the file shown, a save written recorded as the operator's own change
  and, unless `hand_edits` is off, named with its counts after the next prompt the backend takes in — no more than twenty, the
  rest counted, never after a command, a path's opening `@` defused — the record keeping the prompt as typed, a save refused for a change on disk kept
  beside the edits for the shell to ask whether to compare the two, write over the change or take
  it, a file with unsaved edits never closed to make room nor by one Ctrl+W or one click on the
  `×` its tab draws after its name, and quitting or
  opening another session with any asking first, and what is unsaved as a signal or a closed
  terminal ends the session handed to the binary to keep, which the next session there opens
  again holding it, unsaved, beside what the file holds where that moved on; a file opened to be
  read, what is typed there changing nothing and saying so, until `e` edits it and Esc goes back
  to reading it, the pane's foot saying `VIEW` or `EDIT` first; Tab moving between the tree and
  a file being read and indenting in one being edited, Ctrl+B moving either way, `f` following
  the agents from the tree or a file being read, Ctrl+Z undoing in a file being edited and
  suspending elsewhere, Ctrl+C copying a selection and otherwise doing what it does in every
  view, and keys a terminal hands over together put into the file as one paste, Ctrl+E
  opening `editor/grep.rs`'s search of every file the repository lists — asked of the files seam
  on Enter and listed once answered, an older answer passed over, Enter on a line found opening its
  file at it, Tab writing what it is to be replaced with and the list then previewing each line so,
  and Ctrl+R replacing it in every file listed but one open here with unsaved edits, each only
  where it is still the version it was searched in, a file open here and written read again, and
  the bar saying what was replaced and what was not and why — Ctrl+K putting the lines
  selected, or the cursor's, in the prompt as the mention `@path#L3-4` the CLI attaches those
  lines alone for — quoted inside, `@"a b.rs#L3-4"`, where the path is — and showing the Session,
  sending nothing — but naming none in a file with unsaved edits, since the CLI reads the
  lines from disk, and saying that Ctrl+S saves it first; Ctrl+P
  opening one by a few letters of its path in a dialog, ranked in `editor/quick.rs`, the best
  fifty put in order and a query that grew matched among what it matched — and matched again,
  its cursor kept on its path, whenever the repository lists other files — and Ctrl+F finding in
  one — `editor/buffer.rs` the cursor's moves by glyphs and the search, by characters with case
  ignored unless the query holds a capital, never off a character or inside a glyph, each line
  read once whatever the query and one that cannot hold it, by its own characters lowercased,
  passed over before it is laid out, each query held to a kibibyte — drawn by
  `editor/draw.rs`, which lays out nothing but the rows on screen, with the hint the last key left
  and where a question waits, by the keys that reach it, on the foot of the pane drawn, and
  listing the repository only while it is on screen, since for fifty thousand files that is more
  than a frame; Alt+b and Alt+f step through the files open as Alt+← and Alt+→ do, which is what
  Terminal.app and iTerm2 send for them; Esc there stops a turn as it does in the Session, but not
  while a question waits, which it says where to find, nor in a file being edited, where an Esc
  pressed out of an editor's habit says that Esc from the tree does; what the session is doing is marked on
  both sides, from `editor/marks.rs`, built from the fold's open touches and changed files again
  only when `touches_revision` moves or a file is opened, and only while the Editor is on screen,
  never for each row: a row of the tree says at its right who is at work on it — `✎`
  and the tag of an agent editing it, `»` of one reading or searching it, `×2` where two are, an
  edit a question waits on being no edit yet, a file's name drawn in the colour of what is done
  to it and a folded directory the glyph of the most the agents under it do — then the working
  tree's `+12 −3` against `HEAD`, in the added and removed colours, a folded directory's summed
  from the working tree's paths sorted with their counts added up along them
  (`editor/counted.rs`), so a directory of either tree is two searches; the tag, the whole name,
  the counts and the glyph given up in that order where the row is short; a directory's name is
  drawn in the theme's `dir` colour; `c` in the tree lists only the files the working tree
  changed, from the Changes pane's tree of them, each directory open until folded, a rename
  opening the file it became, and `c` again every file, the cursor kept on its path where both
  list it; a path outside the repository is marked nowhere; each line of the file opens with a
  cell that bars a line that is new or changed, its number in the added colour — `▌` where the
  session added it, only where the line holds what the session wrote there by its hash, and `▎`
  beside a line the commit checked out does not hold, as `git diff -U0` against `HEAD` reads the
  file on disk — asked of the files seam once a file is read and again once it is saved, carried
  through edits as the session's are, and an answer for a file with unsaved edits passed over —
  and lines only taken out marked nowhere, there being no line of theirs to mark; the head says
  `changes not located` where a change did not say which and `some changes not located` where a
  line the session added no longer holds what it wrote; `editor/decided.rs` is what Logos holds about the files open: the lines where a part with a
  standing decision starts, asked of the Logos seam (`Asked::Marks`) as a file is read and again
  once a save is written, an answer for a file with unsaved edits passed over, marked `◆` in the
  accent beside the line's number — `◇` dim where every decision there may be someone else's — in
  a gutter cell only a file with a mark has, and carried through edits as the session's marks are,
  and the card `l` opens in a file being read for the narrowest part holding the cursor's line,
  drawn beside the file as the Logos view draws its panel, Esc or `l` closing it, `d` listing every
  decision; where Logos cannot be asked, nothing is asked or drawn and the Editor says so once;
  `editor/agents.rs` is the Agents pane under the tree, a row for each agent at
  work — the session's own while a turn runs, a sub-agent while it runs — built from the fold
  with each agent's newest call in flight, opening with `✎`, `»`, `$` or a
  dim `·` between calls, then its tag, the file or command, kept to 4 KiB and cut first, and how
  long it has been at work, cut next; a file open is read again where the session says it changed it, where a shell
  command or a `!` command ends and where the working tree's read of it moved — once however often,
  and only once the Editor is on screen — keeping the cursor, the view and the search, and the
  lines that came out different, and only those, flash in the gutter for a second and a half,
  where only lines were taken out the line now in their place; `f` follows the
  agents, opening the file the newest call reads or changes whenever that changes and, once a
  change the session made to it is read — read again after it was said, or found in the text
  already read, as the marks held against it say — its first added line, once, until any other
  key, a click or the wheel, and `prices.rs` the one it asks to value the tokens no reported
  cost covers yet, which it shows marked as an estimate, `quiet.rs` is the backend the shell draws
  through, which sends the terminal nothing for a frame that changed nothing — no colours reset, no
  cursor shown or placed again where it already is — since a terminal repaints for those bytes as
  for any, and forgets what it knew of the cursor whenever the screen is cleared, and reads the terminal's size off standard output, since crossterm opens `/dev/tty` for it at every draw and an endpoint-security agent can hold that open for a second — and the shape of its cell from the pixels the same window size names, read before every frame, since a font zoomed resizes the window with no event where the shell reads the terminal itself, which a scene with something round in it is drawn for — `terminal.rs`
  enters and restores the terminal — and hands it back for a stop and takes it again after — the title it had, saved on the terminal's title stack each time it takes it and put back each time it hands it back, a panic included, and the progress its tab was left showing taken away after it, the mouse it takes for the wheel, clicks and drags, the bracketing it
  asks pastes to arrive in, and the keyboard
  enhancement it pushes where the terminal says it can tell Shift+Enter from Enter — or the
  modifyOtherKeys it asks for where the terminal answers only its attributes, as tmux does — and
  asks beside that, only where the binary knows the terminal by name to draw a picture's own
  pixels, whether it takes one, drawing halves where it does not say so —
  `input.rs` waits on the terminal and, where `poll(2)` sees it, reads it too, `keys.rs` makes
  events of those bytes as crossterm would, plus the modifyOtherKeys form crossterm drops, and
  a bracketed paste as one paste whose line breaks are not Enter, `menu.rs` is the menus and
  the F-key bar — every action the shell can be asked for, the key or backend command that
  reaches each without the menu, what each does in the words `niobe --help` lists the F-keys
  with, and where each is drawn so a click lands on it, and the commands that, typed as a
  prompt, do what an action does — `/model`, `/memory`, `/mcp`, `/resume`, `/help` and the
  rest — so each action has one path however it is asked for; F4 and `/logos` open the Logos
  view, F5 and `/terminal` the Terminal view, Diff keeping Ctrl+T and View › Diff, the model list being `/model` and Model › Switch model…; F7 and `/mcp` open the MCP
  view; F6 and `/rewind` list the prompts sent from here since the conversation started, newest
  first, to put the files back as they were before one, the conversation kept; `/questions`
  and Session › Questions asked… list the questions the agent asked in its replies, the open
  ones first, the one under the cursor whole beneath the rows, Enter putting the prompt that
  answers it, the question quoted with its `@`s defused, in an empty composer to finish and
  send — never over a draft — and the rule above the composer counts the open ones
  (`? 2 questions in replies · /questions`); a backend
  command is sent only where the backend listed it, and an action no backend offers says why —
  `theme.rs` is the
  palette — each theme a table in the sixteen ANSI names, which is what a terminal gets
  unless `COLORTERM` says it draws 24-bit colour, and a table of 24-bit values it draws then,
  `classic`'s being CGA's own values of the sixteen names; a theme's
  scrollbar runs along its `Track`, the border's own line or, in `classic`, Turbo Pascal's shaded
  band with an arrow at either end; every theme is a theme file, read by `theme/file.rs` — the
  five built-in ones the files in the crate's `themes/`, bundled with `include_str!`, read once
  the first time one is asked for and held to setting every colour, line and scene themselves,
  their design notes in their comments, and a user's handed in as text by the binary, laid over
  a built-in base, `cyber` where it names none, `[colors]` setting both tables with a name and
  the 24-bit one with `#rrggbb` and `[sixteen]` the sixteen alone, each refused at its line
  where a key or value is not one — a `base` of `hal` or the scene `earthrise`, which Niobe no
  longer ships, said to be gone — or where a table draws something on its own colour or, in
  24-bit, at under 3 to 1 — `text.rs` wraps, truncates, pads to a column by cells and expands tabs, `find.rs` finds a query in the transcript as it is drawn and marks
  where, `select.rs` is a drag's selection of the transcript as drawn, the text it copies — a
  code block's line the pane cut into rows copied as the one line, without its gutter — and
  the link under a click, `desktop.rs` the trait the loop hands what to copy, what to open and what to edit to,
  `trust.rs` the question a session opens on where the repository's config sets what only a
  trusted file may — `run::ask_trust` asks it on a loop of its own, before any backend is
  started, because the answer decides what one starts with — a plain yes or no, the rows that do
  not fit counted and `niobe trust` named as where all of them are listed — `mention.rs` completes an `@` word from the files the CLI listed, and defuses, in the words Niobe sends on the operator's behalf, every `@` the CLI would read as a file to attach, `slash.rs` offers the
  backend's own commands and skills where a prompt opens with `/`, and the skills alone where a
  later word does, from the list the backend sent — the shell's own commands it does not list
  after them where a prompt opens with `/`, so Tab completes `/mem` too and never moves the
  panes from a command being typed there — and finds where a prompt names one, which the
  composer and the transcript draw in the theme's command colour — the transcript is searched
  with Ctrl+F — an empty composer shows the backend's guess at the next prompt, its controls
  shown, where its placeholder would be, and Tab from the composer puts it there to send or edit
  rather than moving the panes, which the bar says — `shell.rs` is the trait the loop
  hands the operator's `!` commands to, and asks each tick what each still running has printed since it last asked (`Printing`), and the backend's own sign-in `/login` runs as one of
  them, shown by the name the binary gives it, handed to no agent, a failure to sign in drawn
  `signed out` with the backend's words and that `/login` signs in from here, and where who allows them and what they reach is written
  down — and the words the agent is sent of what they did once they end, as a turn of its own
  once no turn runs, each `@` that would have the CLI attach a file defused, which the fold keeps as `CommandsHanded`, no prompt of the operator's — a
  `!` pasted where a typed one would open a command opening it, and the bar and the rule above
  it drawn in the theme's command colour while it holds one, `images.rs` the one it asks for an image from — and for the clipboard's text, which Ctrl+V pastes
  into a file in the Editor once it is read, controls left out as a paste leaves them, or what was
  cut there where it cannot be — the clipboard on Ctrl+V or an empty paste,
  or the file a dropped path names — whole, from the root or `~/`, as a terminal types a drop, a
  relative path pasted staying text — and what numbers each and sends it with the prompt
  it was attached in, where that still holds its placeholder — never with a recalled prompt that
  names its number — `shelf.rs` draws the pictures of those the prompt would be sent with in a row
  above it, each numbered as its placeholder is, at most six rows tall, the newest where not all
  fit and the rest counted, one with no picture a still tile, and for each still being read a tile holding a picture's outline that
  a band of light crosses by the clock, which gives way to the picture cell by cell over 450 ms,
  the loop drawing at its busy tick until then — none while the bar edits a search or a command, a
  question waits or the prompt is one the shell answers itself, nor in the sixteen names, where the rule above the composer says with a
  spinner that an image is being read — `history.rs` the one it asks for the repository's earlier
  sessions — and the walk Up and Down take through earlier prompts from the composer's first and
  last row, the draft set aside and given back, by Down past the newest or by Esc while the rule
  above the composer says the prompt in it is a recalled one, or, once the prompt shown is sent or
  an edit ended the walk, kept for Up on the empty composer, which the rule says after the send — `browse.rs` draws the history dialog Ctrl+R
  and Session › Resume… open, its prompts or its sessions filtered by what is typed, with the
  row under the cursor in full below the list; Enter on a session ends this one and the loop
  hands the chosen one back for the binary to open — one another niobe has open is marked in
  use and refused while this one is still open, `memory.rs` is the trait the loop asks for
  the files the agent is given as memory when F8 opens the Memory view, and draws it — each
  file's scope, path and size in the order the agent is given them, imports under the file
  importing them, one the session changed marked, Enter showing a file's text read-only and
  `e` opening it in a text editor on the terminal the loop lends it, never through the system's
  opener — `mcp.rs` draws the MCP view from the servers the session's fold last holds, so a
  newer report is what an open view shows: a server a row with how it stands, the scope it is
  configured in and its tool count, Enter showing one whole — why it failed, how it is reached,
  what it calls itself, its tools — and `r` asking the backend to reconnect it, the one change
  offered, since it is the one recorded leaving nothing changed past the session; it sends no
  turn, so it opens while one runs, and names the CLI and files that add, remove, turn off or
  sign in to one — `markdown.rs` draws the assistant's replies
  from their markdown and wraps the styled text itself, so the transcript's line count stays
  exact — a code block's line too wide for the pane cut into rows, each after the first behind
  `┆` rather than the block's `│`, so the operator sees it is one line, and a block whose fence
  names a language highlighted in it, and an answer's preview and meaning drawn with their lines
  broken and spaced as written, as the CLI's monospace box draws a preview — `syntax.rs` is that highlighter, one line at a time with
  what a line leaves open carried to the next as a `State`, so a view or an editor can pick up at
  any line; `syntax/lexer.rs` passes over a character that can start nothing in the language —
  a table of them made from its table, which a test holds to reading every line as trying every
  character does — `syntax/spec.rs` is a table per language — nearly forty, Miri among them, as
  its compiler's lexer tokenises it — that `syntax/lexer.rs` reads code by, `syntax/markup.rs`
  reads HTML and a diff, `syntax/markdown.rs` reads Markdown — what opens a line, a heading, a
  list's or a quote's mark, a rule, then its code, emphasis and links, each closed on its line
  by a search that starts where the last of its kind stopped, a line that opens with a tag as
  HTML, and a fence's code in the language its label names, what that code leaves open carried
  in the `State` beside the fence — and `syntax/paint.rs` colours a cut piece of a line from the
  theme's `syntax` colours, Markdown's emphasis in the weight or slant it asks for; it names
  token kinds and byte ranges and nothing of a terminal — `hunks.rs` draws a
  file change under the call that made it as the lines that changed, highlighted in the file's
  language where the theme washes a changed line, the file before and after read apart,
  cut at twenty rows until Ctrl+T opens every cut diff in place,
  `summary.rs` sums up the session's calls between two things it said as one dim line of what
  they did — `Read 3 files, edited 1 file +6 −2, ran builds and tests for 24s, 41 tests passed` —
  a shell command said as the kind of work it did, which the app keeps beside its programs, and how
  long it ran from a second up, `ran a shell command for 24s` where its programs say nothing, one
  that exited non-zero counted with the rest and its status left out, but for a build or a
  version-control command that ran alone and whose last run failed, which is named
  (`npm test failed`) — and
  leaves a row only to a call that failed otherwise or was refused, one a question waits on, one that read
  a picture, drawn under it, and one the
  operator ran — questions the operator chose to talk over being no refusal to read, since
  their answer says so — a run of calls to one tool with such a call in it counted on the line
  and drawn after it with that call alone, and a command that exited non-zero a row only under
  Ctrl+O, saying how, what it printed behind Ctrl+T there, its last ten lines; a hand-off to a sub-agent is counted
  from the moment it is made (`started 4 agents`) and a message sent to one too (`sent 5
  messages to agents`), the agent itself listed once, at the foot,
  while it runs, and its end one dim row under its tag — how it ended, its task, its calls and
  how long it ran (`failed: Review etag.py · 1 call · 1m 05s`), drawn after the run of calls it
  came in — and its own words and calls left to the view narrowed to it, which sums that agent's calls up
  the same way; a command the backend ran in the background ending is a row only where it
  failed — one dim line of the shell's with the glyph `·`, saying how and with what exit code,
  never in the agent's voice — the foot having said the rest by no longer listing it;
  Ctrl+O draws every call and every such end, and the session's replies and its notices carry
  their glyph and no head line naming them; what an agent says of its work as it goes — a
  `Narration`, never its reply — is one of the things it said, drawn dim and slanted under `∴`, a sub-agent's opening with the tag its calls carry, but where its rows are grouped under its heading. `bubble.rs` draws the operator's prompt as a
  messenger draws what one sends — on the right, in a bubble of the theme's `user_bg` with
  half-cell top and bottom and square corners, casting the theme's `shadow` a column right and
  half a row down, no name over it, what became of it under it, and the picture of each image
  it was sent with under that against its right edge, live only, since no record keeps an
  image — and so each answer the
  operator gave a question the agent put, the question quoted at the bubble's top. `picture.rs`
  draws a picture in the transcript's own cells, at most 40 columns by 10 rows, only where the
  theme is drawn in 24-bit colour, so it scrolls, wraps and is cut as text is, and a copy of the
  transcript leaves its rows out as drawing: on a terminal the binary says draws pixels
  (`Drawing::Pixels`), a sharp picture as the kitty graphics protocol's placeholders, U+10EEEE
  with a mark each for its row and column, its foreground the picture's id and its underline
  colour its size, which the terminal fills with the picture's own pixels, over no more cells
  than nine of those across and eighteen down fill, so a small one is not stretched into a blur, and nothing may
  recolour one — a selection and a dialog's shadow leave its foreground alone — and everywhere
  else, inside tmux too, two pixels to a cell in `▀`, an icon enlarged at most four times and a
  transparent pixel showing the pane. After each frame the loop sends the terminal what
  `Loaded::owed` says of the placeholders that frame drew: each picture once, each size it is
  drawn at once, and the word to let go of the one drawn longest ago once more than 32 are out of
  sight; it takes every one back as it hands the terminal back at a stop or at the end, and as it
  takes it again, and sends them again after. A session holds at most 64 MiB of sharp pictures
  (`Kept`), the one that came longest ago drawn small again past that, and none where the terminal
  draws no pixels. `calls.rs` draws a tool call, in that full view, as a row of a table — its name, the tag of the sub-agent that made
  it where one did, each in a column as wide as the transcript's widest, what it does — after
  `to <tag>:` where it sends a sub-agent a message, said once on a run's row where all of the
  run's go to one — and on the
  right what it cost, by what the backend reported and the shell's own clock — the whole row dim
  but for a failure, so the agents' words in the body colour are what the eye finds, and a shell
  call named by the programs it ran (`cargo test · tail`, read with `work.rs`) with the whole
  command under the row behind Ctrl+T — with
  what a test run reported under the call that ran it, beside a bar of its counts — and while it
  runs, how long it has run against the last whole run of the same command — a sub-agent's words as a reply under a head
  that names the agent, rows with nothing under them on consecutive lines, a run of calls to one tool as one
  group, edits to the agent's own notes as one `updated memory` row whose
  lines Ctrl+T shows, and — where `a` is pressed in a side pane — each turn's sub-agent rows
  grouped under a heading per agent — `arguments.rs` lays out a permission question's arguments
  one to a row, `key: value` cut at the frame — a string's first line, a list or an object the
  start of its JSON — with the JSON as sent behind Ctrl+T; a question is brief, as Claude Code's
  is, and what it leaves out — a command's or a target's rows past the first three, the rule a
  standing answer keeps said whole — is behind Ctrl+T, which draws the rule above the answers so
  the view, following the question's end, keeps them on screen; nothing left out keeps an answer
  from being chosen, and only a pane shorter than the answers themselves does —
  `proposed.rs` draws what a question's call would do where the
  backend read it — an edit as the lines it removes and adds, wrapped and cut where a transcript
  diff is, a file written as the lines it will hold and whether what it held is lost, a command
  once, its first three rows until Ctrl+T, a plan whole as its markdown — or as written, where that markdown would draw
  some of its words as nothing or the plan holds a control or text that draws as nothing — the frame titled
  `Plan · ` and the heading it opens with where the border holds that whole, the body then leaving
  the heading out, and `Plan` otherwise, with no standing answer offered and its refusal named
  "keep planning", a skill as `to use skill <name>` with the first line the CLI describes it
  with and what it is handed, its standing answers that skill and every skill, none where the
  backend lets no standing answer allow it — and the
  arguments that reading does not cover by key; the questions a call
  puts to the operator are drawn in the question's frame instead of the tool, one at a time, as the
  agent's markdown, the frame titled by the word each is filed under and how far through them it
  is, with no turn it holds up and a sub-agent that asks named at its right, each with its answers and what each means, the preview of the one under the
  cursor beneath them, both line for line as the agent wrote them and the code in either in the
  code's colours, ticked with Space where several may be chosen, Tab writing an answer of
  the operator's own and `n` notes on the one chosen, either on several lines and either
  edited where `written.rs`'s cursor stands, which the arrows, Home and End move, and "Chat about
  this" refusing them to talk them over — drawn as the operator's answer, the call it refused
  `talked over` under Ctrl+O and none of Niobe's words to the agent, live and read back — and `?`
  asking about the question on screen beside the conversation, as `/btw` asks, with the whole
  question and what was asked about it before, what it was told drawn in the frame under the
  answers, which stay there to choose, and kept in the transcript ahead of the answer once the
  frame closes, live and read back, and `r`, once something asked was answered, refusing the
  questions for the agent to ask them again with what was asked and told — and go back with the leave to go ahead; the frame takes
  the transcript's width, and one put aside with Esc says so on the prompt, and a click on it
  brings it back, `tags.rs` names each sub-agent by one short word of the kind of agent
  it was asked to be, numbered where two would read alike, `compaction.rs` draws the row a
  compaction leaves, with what it shrank the context from and to; the end of a turn draws
  nothing, the next prompt's bubble being where the next turn starts. `usage.rs` is the arithmetic under the Usage
  pane's breakdown — each model's share in whole percent that add up to 100, what each model
  is called in a row and what the cache saved, a row of which `ui.rs` draws, where the backend
  settled its model at nothing because another id of it billed its tokens, with that id's cost
  where the id has no row and no other row shares it, and otherwise with where the money is
  (`in [1m]`, `in us.anthropic`) — `pace.rs` how fast a plan's window has been
  used since it began, from its share as it was read and its reset less the window's length, and
  whether at that pace it lasts to the reset or when it runs out, which the line under each window
  says beside how long is left, marked as an estimate — `meter.rs` the two-tone bar every share in that
  pane is drawn with, and its colour by whether the share is better high, as the cache's hit
  rate is, worse high — a warning, then an error — as a plan's window, the context, the
  machine and the budget are, or neither, as a model's part is, `tree.rs` hangs the working tree's files, or every file the repository
  lists, in a tree of their directories, a directory holding nothing but another joined with it into one node, each a
  section the cursor walks to and Enter folds to a row of its files' count and lines, and
  in the Changes pane each file a stop too, Enter on which opens what changed in it in a dialog,
  `scene.rs` is the animation the session pane shows while nothing has happened in it since it
  started or was cleared — a greeting over its top-left corner in every theme, a cleared
  session greeted as a new one is, with no row saying what was cleared —
  one per built-in theme as `Theme::scene` names it, which a theme file may name by a word
  for any theme, `none` for the pane's colour alone, or a `[scene]` table of text frames for
  `scene/flipbook.rs` to show in turn, centred and cut evenly to the pane, in a theme colour
  the file names — data a file holds and nothing run, held to 64 frames of 100 rows of 300
  cells, 64 KiB, a frame every 50 ms to a minute, and characters drawn in a cell or two, no
  control, escape or mark that draws nothing allowed in; a file that names none keeps its
  base's — `scene/rain.rs`
  `neo`'s glyph rain, katakana, digits and marks written by falling heads and fading behind them
  in the accent; `scene/skyline.rs` `cyber`'s night city, two rows of towers standing still on
  a block of the street the seed picks — a terminal moves a drawing by whole cells, so a sliding
  row jumps and rewrites every cell it covers — each near tower showing the side that faces the
  pane's middle, with lit windows, flickering neon signs, blinking masts, twinkling stars and
  craft crossing, a few cells a frame;
  `scene/rubik.rs` `classic`'s Rubik's cube on the pane's own blue, turning so three faces
  show, hung as large as the pane allows beside or under the greeting and the row under it
  saying no backend is attached, which `scene::draw` is told the place of — each round's
  scramble drawn from the seed and the round's number, the cube solving itself by playing it
  back a quarter turn at a time, resting solved while its twenty-seven pieces drift apart and
  back, and shuffling itself by the next round's scramble, so where it stands at any moment is
  the solved cube with the turns before that moment made — each piece a black block with its
  stickers, two triangles each, seen in perspective and filled a pixel at a time, the nearest
  kept, two to a cell in half blocks for the cell's shape, its stickers in the theme's
  operator, agent, added, tool, removed and warning colours, lit in 24-bit colour and whole in
  the sixteen names; `scene/blackhole.rs` `stellar`'s black hole, seen from
  all but in the plane of its accretion disk by a camera all but level, as the film's was, the
  far side a round halo about the shadow and the near side a thin band across it, rising a little
  to the right round a hole right of the middle — a ray from every pixel, two to a cell in half
  blocks, aimed for the cell's shape the terminal's window size says in pixels so the shadow is
  round on any font, followed
  through a non-rotating hole's gravity until it falls in, meets the disk or leaves for the
  stars, where each ends worked out once for a pane's size and cell shape and kept for the last
  few —
  the disk's far side bent over and under the shadow, the photon ring round it, the stars
  lensed aside, each drawn as a point — `·`, `•` or `+` — once for each image of it, and none
  straight behind the hole, where it would ring the shadow, the disk's light shifted by the gas's motion and the hole's well and its
  streaks going round at each radius's orbital pace, each light rounded to a few steps; `scene/sprawl.rs` `nexus`'s
  night city seen from high above, running to the horizon in half-block pixels — a street grid
  laid on the ground in perspective, lamps along it and roofs lot by lot between, closing up into
  a glow where it meets the smog, avenues every few blocks carrying headlights one way and tail
  lights the other, a river winding through it bridged at the avenues with the lights shimmering
  on it, the city's lights crowding toward the horizon and the far edge of the city standing
  against it, slab towers lit on one face and shadowed on the other, some stepped back or
  carrying a spire, with lit windows, strips of light along their floors, neon signs down their
  edges and blinking masts, flare stacks bursting, lighting the smoke round them and trailing a
  plume, searchlights sweeping up from the ground into clouds lit from below, an advertising
  airship with ribs and fins drifting across over seventy-five seconds, its screen cycling
  between colour and a ticker and two searchlights sweeping the haze, flying cars crossing with
  their tail lights streaking and patrol cars with them strobing red and blue under a
  searchlight of their own, and rain near and far over all of it — each pixel worked out as what
  it shows and the light on it, what is finer than a pixel drawn by how much of it it covers,
  mixed into a value in 24-bit colour and given the one name that dominates it in the sixteen — each
  worked out from a seed and the
  wall clock the loop last read, so two draws
  at one moment draw one frame, drawn in the theme's values or its sixteen names with no shade a
  terminal could not draw, and drawn by the loop while it shows at the frame `scene::frame` gives
  it — 100 ms for the skyline, the black hole and the sprawl,
  whose lights, slow disk and drifting airship read the same at ten frames
  a second, 50 ms for the cube, whose quarter turns would jump at ten, 33 ms for the rain — and not at all while the composer holds text, the scene held at the moment its last
  frame was drawn, since every frame is one the terminal repaints and the keys typed wait behind
  those repaints — and `uncounted.rs` keeps the agents the
  conversation's work started in processes of their own, each once by its process id and when
  it started, counted by program and model, which the Usage pane names under its model rows as
  `not counted: agent processes`, since none of their tokens reach the session; and
  `clock.rs` is the time the shell draws by, read by the loop once a tick and handed
  in, and absent where the machine has no timezone or a log recorded no times. `alert.rs` is how
  the shell calls the operator back — the bell, and the `OSC 9` or `OSC 777` notification the
  binary says the terminal shows — when a question no standing rule answers comes up or a turn
  sent from this shell ends without being stopped, which the app works out after the rules have
  answered and the loop writes after the frame that shows it — and the terminal's title,
  `● shop · Etag support (Niobe)` — the project, then the title the backend gave the session,
  cut at 40 cells, each kept to what draws — an `OSC 2` ended by the string terminator, never a
  bell, which tmux takes as its pane's title and shows outside only as its own `set-titles` says,
  its glyph saying
  whether the agent works, a question waits for the operator (`?`), a turn sent from here ended
  and the operator has touched nothing since (`✓`) or the session is idle (`○`), written after
  that, only when it changes and again once the terminal was handed back — and, where the
  binary says the terminal reads it, the progress its tab shows (`OSC 9;4`): indeterminate
  while the agent works, paused and full while a question waits and none otherwise, told
  again every five seconds while shown, since Ghostty drops one it has not heard of for
  fifteen, and taken away by every way the terminal is handed back. `aside.rs` is `/btw <question>`, offered beside the shell's own commands: a side question
  put to the backend beside the conversation, while a turn runs or not, its answer read in a dialog
  of its own, which `p` puts in the prompt with the question, sent only by the operator, and `/btw`
  alone opening the last again. `goal.rs` words the goal the operator set: where it stands on
  the rule above the composer — the condition until a check runs, the last check's reason while it
  is not met, and how it ended until the next prompt — and the row the transcript keeps once a
  check found it met. `detail.rs` is a page read whole in a dialog — the project overview,
  and a commit or a working-tree file's change opened from the Changes pane — nothing cut; it
  wraps only the rows on screen, so a megabyte page pages as fast as a screenful; a row of it
  can be laid out in pieces of tones — plain, dim, strong, a hint, a commit's name, lines added or
  removed, a failure — each drawn in a colour the theme is checked to read on a dialog, the counts
  in a diff's own colours on its wash. `commit.rs` lays a commit opened from the Changes pane out
  in those tones, as `git show --format=fuller` lays it out: its name, who made it and when, the
  kind of change its subject opens with before the subject, its message, and the lines each file
  gained and lost, a count of none dim. `change.rs` lays a working-tree file's change out in
  them as `git diff` lays it out: a `@@` header for each hunk, then its lines with git's sign
  before each, removed and added in a diff's colours, and what it says where a binary file has
  none to show, no line differs or the read was cut. `s` in a side
  pane or View › Just one agent… narrows the transcript to one sub-agent's own entries — what the
  bridge read under that agent's id, and nothing of the session's — and its title says whose,
  until the key again shows everything. `b` in a side pane or View › Base context… opens, in
  `detail.rs`'s dialog, what every request of a fresh conversation carries, laid out by
  `base.rs` — the total, each part and each memory file, the most first, each marked `~` since
  the CLI's count may be its own estimate — which the Usage pane's `base` row under the
  context's meter sums, or says on the bar that the backend has not said. `overview.rs` is the trait the loop asks for the project
  overview that `o` in a side pane or View › Project overview… opens — written by the binary each
  time it opens, never waited on — read in `detail.rs`'s dialog, its lines broken
  between words. `logos.rs` is the trait the loop asks, once a tick and never waiting, what the
  binary has to tell the operator of Logos — not installed, stopped, refusing what it was told —
  each said as a notice kept with the session, and what the Logos view draws — a level of what
  the repository is made of or of its code graph laid out, and a part's four facets, asked and answered on a later tick, in plain types
  whose every figure is Logos' own — and what the Editor draws — the card of the part under the
  cursor, asked by `<path>:<line>`, and the lines of a file decisions stand on (`FileMarks`) —
  or why it cannot be asked, and the one thing asked that changes what Logos keeps, a decision
  withdrawn (`Asked::Withdraw`), by the record holding it. `logos_view.rs` is that view, on
  F4 and `/logos`, its graph and its panel each a pane framed as the Session's are, opening on what
  the repository is made of (`Asked::Structure`), each component's box holding its name and what it
  is for, Enter going into one, then a module, then the parts of the code graph under it, and `f`
  turning to that graph from the repository's root (`Asked::Level`) and back: the level as
  boxes and lines where Logos placed them, in the middle of its pane where it is smaller, painted by
  `logos_paint.rs` as Logos paints its own drawing, a level Logos drew as a matrix or one past
  what a canvas holds listed instead, each box coloured in thirds of the level's largest total by
  the figure `c` turns to — a component's its tokens or its lines alone, since Logos gives it no
  count one commit or decision on two of its parts would be in twice — the box chosen kept on
  screen as the arrows move among them, Backspace going out to the box come out of, and beside it a
  panel of the box chosen. `logos_structure.rs` draws a component's: what it is for, as whoever
  named it wrote, what it uses and what uses it, a bar beside each count on one scale, what it
  holds and, in the detail, who named it and where what was written no longer fits the code, which
  the graph's foot counts; one that is a single part of the graph has that part's facets under it.
  `logos_facets.rs` draws those, for the panel and for the Editor's card alike: its decisions — the
  newest few, or with the detail `d` shows all of them with why, each that is not the operator's by
  the commit that brought it in opening its byline with whose it is (someone else's, whose not
  known — which an answer that does not say reads as — not committed, this machine only), and how
  many records not theirs claim to supersede it — its work, a bar for each type of work as long as
  the lines its commits added and removed, in a diff's colours, then the agents' own edits with no
  bar, since the commits hold most of the same lines — and its tokens, marked as shared out and an
  estimate, a bar for each model, the most first, of what it read fresh, wrote and wrote to the
  cache, with the cache reads said beside it and the four kinds in the detail; each bar the upper
  half of the row under the one naming it, so no two touch; a figure Logos did not read
  an em dash beside its reason — the lines changed and the bug fixes among them in a folder that is
  in no git repository, where the graph's foot says so in place of colouring by them; at most one level and one part asked at once, so held arrows ask
  for the part they land on, and the levels and facets read kept, a bounded few, until `r` asks
  again. `logos_withdraw.rs` is `w` there: the panel lists the part's decisions with one chosen by
  its record, never by its place in the list, says under them what withdrawing it does to its file,
  and has every key until Enter withdraws it or Esc keeps it; what Logos did, or that it is not
  known to have, is said over the facets until the next key, and every level and facet read is
  read again, as are the Editor's card and marks. A dialog, and a
  permission question in the transcript, casts a shadow on what is under it. Snapshot pictures of the screen live in
  `tests/snapshots/`, with the SVG picture of each theme the README shows, and `snapshots.rs` is the one switch that has a test rewrite them —
  `UPDATE_SNAPSHOTS=1` exactly, and never on a CI runner.
- **`crates/niobe-bridge-claude/`**, **`crates/niobe-bridge-codex/`** — drive the official CLIs
  and translate their output into `niobe_core::Event`. Vendor wire types stay inside the bridge.
  In the Claude bridge: `wire.rs` is the CLI's stream-json protocol and is private to the crate,
  `translate.rs` turns one message of it into events and owns no process — and reads, off the
  CLI's `command_lifecycle` lines, when it takes in a prompt it held because it was busy with
  another or with a turn, one it started on its own among them, as `PromptTaken`, and the one
  a wakeup fires on (`wakeup_source` `loop_wakeup`) as no wakeup pending, and when it
  drops one it held unread — a stop cancels each queued behind the turn — as `PromptWithdrawn`,
  and a turn that ends with one still held, or with the CLI counting one still queued, as a turn that says
  another follows — and reads the words of a thinking block, where the CLI carries
  any, as the model's `Narration` of what it is doing, which the CLI shows and which is not its
  reply, said before the call it led to — but the first words the session's agent says after
  the CLI took in a prompt it held, which a model that writes its notes between calls as thinking
  answers it in, as its reply — and says, as a notice before the turn ends, that a turn which
  asked the model (`num_turns`) ended with nothing said to the operator — and reads a request the CLI marks
  `authentication_failed` — a login expired, refused or missing — as `SignInNeeded` rather than
  an error, which the shell offers `/login` for — and reads off the answer to `initialize`
  (`apiProvider`), before any turn, or else off a turn's result, a provider other
  than Anthropic's own API serving the session — Bedrock, Vertex, Foundry, a gateway, any provider
  but `firstParty` — as
  `ServedElsewhere`, after which tokens no bill covers are valued at no rate and the figure reads
  as a floor, the price table holding Anthropic's own rates; a transcript read back carries no
  provider, so an import still values what no `cost-state` covers at those rates — and files a
  message under the id its bill names where the two are one model spelled apart, the window
  selected or the provider's spelling (`us.anthropic.claude-opus-5-5` over `claude-opus-5-5`,
  `niobe-core`'s `model::bills`), so the bill covers its tokens once — and reads the CLI's
  own mark of a call it did not run for want of permission, beside the result live and as the
  transcript's `permissionDecision`, as refused, whoever refused it — its auto-mode
  classifier's `automode-blocked` among them — and words its reason by who refused it: the
  auto-mode check and the category it gave, a rule the CLI was started with, a hook by its
  command and what it printed, the operator's own words — and reads an `Edit`,
  `Write`, `Bash` or `ExitPlanMode` permission prompt's arguments as what the call would do, and
  an `AskUserQuestion` prompt's as the questions it puts to the operator, and a `Skill`
  prompt's as the skill it would use, beside the `description` the CLI gives it, with the
  skill's name as its target, as the CLI's own suggested rule `Skill(<name>)` names it, and a
  prompt the CLI offers no answer to keep for (`suppress_always_allow_rule`) — a skill whose hooks
  would run commands for the rest of the session among them — as one no standing answer answers
  (`no_standing_answer`), which no rule kept allows and for which none is offered, and the MCP
  servers every `init` lists, each with the tools of the session's that are its own, and the
  CLI's answer to `mcp_status` — why a server failed, its scope, its transport and command or
  address (never its arguments, environment or headers) — which it keeps for every later
  `init`, and reads each image a tool's result holds as base64 (`niobe-core`'s `base64.rs` decodes it, 16 MiB of
  it at most) into a thumbnail on the call's end, and words a `SendMessage` as its message's first line and says the agent it
  addresses (`Addressed`) where its `to` is a task id an agent's start was joined to, and reads
  a tool it does not know as its arguments with any that repeats another's words — the same,
  or cut short with `…` — left out, and reads a `ScheduleWakeup` that ran as the wakeup it scheduled, at the
  `scheduledFor` its report names, or as none pending where it stopped the loop — one the CLI
  refused, its scheduler off, failing with the CLI's words and setting nothing — and reads a
  call that succeeded to the `decide` tool of the server that answer says
  calls itself `logos`, whatever the operator named it, and of no server written alike that
  calls itself otherwise, as the decision it recorded, its `what` on the call's end, and marks an edit
  under the CLI's `projects/<project>/memory/` as the agent's own notes, and holds a notice that
  arrives while the session's reply streams its text until that text ends, so the reply is drawn
  once — `driver.rs` spawns the
  binary — found by its path, an executable file in a directory `PATH` names by an absolute
  path, an empty or relative entry passed over, since it starts in the repository, where such an
  entry finds a `claude` a clone commits (`found_on_path`), and handed that `PATH` without those
  entries, or none where it has no absolute one (`hand_path`), for what it runs by name — with the profile's own `--setting-sources` less `project` and `local`, `user` where it
  names none, in place of its flag where the caller withholds the repository's settings
  (`project_settings`), read once by `sources.rs`, which the memory lookup is handed too, so the
  files listed as the agent's memory are those the sources it was started on bring, and with
  `CLAUDE_CODE_DISABLE_CRON=1` over the profile's `env` unless the caller lets it schedule
  (`scheduled_tasks`) and the repository's settings are not withheld (`schedules`), since the
  CLI fires the tasks of the repository's `.claude/scheduled_tasks.json` whatever its setting
  sources and reads the file again as it changes, and with
  `--disallowedTools=EnterWorktree,ExitWorktree` beside any the profile denies, which the CLI
  adds to, since a worktree the agent enters is checked out from the remote's default branch and
  becomes where the CLI reads its project settings from at their next reload, some of which no
  `ConfigChange` hook is asked about, and without the repository's settings where it resumes a
  session its transcript last records in a worktree, which the CLI takes it back into, or whose
  transcript cannot be read to say (`resumed_into_worktree` in `niobe-cli/src/backend.rs`, read
  by `transcript::worktree`) — stops a
  turn with the prompts queued behind it cancelled (`cancel_queued`), so the
  agent does not go on with one once the stop ends the turn, writes a turn with its attached images as base64 image blocks after the text, as the
  CLI's own transcripts hold a pasted screenshot (`niobe-core`'s `base64.rs` encodes them), looks, as a `Write` is asked about, whether a file is at the path it would replace, asks it with
  `initialize` what it offers — where the caller names words to append unless an MCP server
  connects (`UnlessConnected`), only once `mcp_status`, asked every tenth of a second while a
  server whose command has that name is still pending and for no longer than the caller allows,
  says whether one calling itself so connected, the words carried in `initialize`'s
  `appendSystemPrompt` where it did not — the answer is where the slash commands a
  session starts with are listed, `commands_changed` only reports a change to them — and,
  once that answer has come, asks it once with `get_usage` where the plan's five-hour and
  seven-day windows stand, which the CLI reads from the claude.ai usage endpoint with its own
  sign-in and which becomes the `UsageWindows` a turn's `rate_limit_event` does, so a session
  shows them before its first turn, and with `get_settings` which model its settings start it
  on, which the menu row names until a turn's `init` does, and the effort they start it at, which
  it names beside the model until one is picked here, beside the plan the `initialize`
  answer says the sign-in is on, in the CLI's words and with nothing of who is signed in, and
  with `get_context_usage` what its context holds, which before any prompt is what every
  request of a fresh conversation carries: each part it counts as in use but the messages,
  which are the conversation's, and each memory file, named relative to where the session
  runs, as the `BaseContext` the Usage pane sums — asks it
  `mcp_status` whenever an `init` lists a server standing otherwise than it last said, and after
  `mcp_reconnect`, which it sends for the MCP view's `r` — starts it with
  `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING` and sends each prompt with a `uuid`, which
  `rewind_files` names to put the files back as they were before that prompt: a dry run first,
  for which files, and the rewind itself only once the dry run has answered, said as one notice — asks it,
  where the config leaves titles on, to title a new session again after each prompt that says
  something, a bare slash command being none, from the opening of its first prompt and of its newest
  three (`generate_session_title`, which the CLI answers from its small model, in the order it
  finishes them, and bills into the session's running totals; the first title kept in the CLI's
  transcript, an answer older than one already heard passed over), asks it in `initialize`,
  where the config leaves `suggestions` on and a shell will offer them, for `promptSuggestions`,
  which it answers after each turn but the first with a `prompt_suggestion` line, read as a
  `PromptSuggested` where it is some words on one line with no control character, and a request
  it bills into its running totals, which the next turn's `result` reports, owed for from the
  line that brings it until then, so the session's figure is a floor between the two and stays
  one where no `result` comes — the shell quit or a `/clear` first — and the only place the models the signed-in account can run are
  listed, which the model picker offers, with the effort beside them that ←→ move — keeps its
  standard input open for the life of the session and writes it from a queue on a thread of its
  own, so a CLI that is not reading never holds up the screen, answers the permission prompts the CLI
  stops turns on — an `AskUserQuestion` approved with the operator's answers under `answers`,
  where the CLI reads them, and their notes and the chosen answer's preview under `annotations` — and starts it as the leader of a process group of its own, which a closing
  session ends whole, and so does a CLI that leaves mid-session — the group asked to end, looked
  at and killed once the CLI is reaped by `group.rs`, on a thread of the session's own, never by a
  drain on the draw path — so nothing left in that group
  outlives it or holds the quit, or the report of its end, up on its pipes; the shell commands and
  hooks the CLI runs each lead a session of their own outside that group, which only the CLI ends,
  on its way out, so a closing session sends a CLI still there half a second after its input closed
  SIGTERM — the way out it takes with a turn or a background command under way, neither of which the end of its input ends — and kills it only two seconds after that — a CLI that something
  stops with a signal between turns is reported with a notice rather than as the session's end,
  each command it ran in the background said to have stopped with it where it left on the signal
  and to be perhaps still running where the signal killed it outright, and its process said to
  have ended (`ProcessEnded`), which the fold takes as the session leaving for the money alone —
  what no bill of it had reached, an agent's work or a guess owed for, stays owed past every
  later bill, since the CLI started again bills from the totals it restores —
  and the binary's bridge starts it again on its conversation, with `--resume`, at the next
  prompt — from the spend its transcript's last `cost-state` records where the CLI left on the
  signal, and from a spend unknown where it was killed outright and wrote none, since the CLI
  started then may restore the record before it, which holds none of what the killed one spent,
  or nothing, so its first bill counts nothing and the session's figure stays a floor — on a
  thread of its own, once the binary has read the config again there and compared
  it with what the session began on — not at all, as an error that does not end the session,
  where the session runs on a trusted repository profile and a file any of its profiles names
  or reaches — or that the CLI's settings run — differs from what it began on or is no longer
  read, or the config cannot be read, and without the repository's own settings and with its
  scheduler off, which it says, where only the CLI's own settings files differ — holding what
  is asked of it meanwhile and saying of each held
  prompt, once the start is over, whether the new CLI read it — one it did not, stopped with Esc or
  lost to a start that failed, is said as a prompt never sent, and a failed start as an error that
  does not end the session, since the next request tries again — and passes over a
  line of its output past 64 MiB with a notice rather than hold it; `tap.rs` keeps, where the binary names a directory outside the repository with
  `NIOBE_STREAM_DIR`, one file per CLI process holding its argv and every line that crossed its pipes
  in order, written on a thread of its own, so a recording needs no shim on `PATH`; `spilled.rs` reads the file the CLI saves a shell output
  too large to hand over to, so a whole test run is counted from it rather than from the
  preview, and the file under `.niobe/trim/` Niobe's hook wrote an output it trimmed to, which the
  call's end carries as its `untrimmed` output, and both the driver and the transcript reader hand it to the translator;
  `agents.rs` is which sub-agents are at work and the call the CLI reports each one under, which
  for a finished agent sent another message is the call that sent it, joined to the agent by the
  CLI's own task id (`task_started`, or the call's report in a transcript), so that the agent is
  listed as running again, under the id it was spawned with, until that run ends;
  `driver.rs` puts a side question to the CLI as `side_question`, with the ones answered before
  it as its `history`, and `translate.rs` reads the answer as `SideAnswered` — text the CLI
  marks `synthetic`, an error or nothing read as no answer — and the request as one the CLI bills
  into its running totals, owed for until the next `result`, as a guessed prompt is;
  `goal.rs` reads the goal the operator set with `/goal` — set and cleared from the CLI's own reply
  to the command, each check that found it not met from the stop hook's feedback the CLI continues
  the turn with, and a check that found it met, which the stream never carries, from the last
  `goal_status` in the last mebibyte of the CLI's transcript, read when a turn ends with a goal
  set, since the CLI writes it there before the turn's `result`, and the goal a resumed
  conversation still has set, which the CLI restores without a word, from the same transcript as
  the CLI starts; a transcript read back reads each `goal_status` where it stands;
  `woken.rs` reads, from the same transcript as a turn the CLI started on its own begins — one
  whose `init` no message of the operator's started — the notifications it started that turn on,
  a monitor's event or expiry among them, of which the stream carries not a line and which a
  monitor still sends after `/clear`, and says each as a notice before the reply — but news a
  sub-agent's or a background command's own events already said — as a transcript read back says
  it where the turn opens; `tail.rs` is the end of the transcript both read, its last mebibyte
  from the first whole line, only from a regular file;
  `memory.rs` finds the files the CLI gives the agent as memory by the CLI's documented lookup —
  the user's, every directory's from the root down, the rules under each one's `rules`
  directory that name no `paths`, their `@` imports and the CLI's
  auto-memory index and its notes — each but the auto-memory only where the setting source it
  comes with is loaded, as the CLI gates them — since the CLI does not say which it loaded;
  `transcript.rs` reads the session files the CLI keeps for
  itself, so a session started in plain Claude Code can be listed and carried on — it writes
  nothing back, and folds through the same `translate.rs` as the live stream, each event beside
  the time its record was stamped (`stamp.rs` reads the CLI's UTC stamps and nothing else), which
  is what an import shows it at and stores it at — and a resumed
  session's translator starts from the spend its last `cost-state` records, because the CLI
  restores those running totals on `--resume` — and from nothing once a bill holds less of a
  model than that, which only a process that restored nothing writes, as the reader counts an
  accounting that names a start of its own — that last `cost-state` read from the file's end by
  `backward.rs`, a few kilobytes whatever the history before it, so a transcript too long to
  read back still says what it spent; where the file cannot be read, or holds no such record in
  its last gibibyte, that spend is unknown, the session says so and counts nothing of its first
  bill, rather than bill the earlier session again — and a process that ended without its
  `cost-state` said to have ended (`ProcessEnded`) at the first record stamped once the next one
  started, as a live session is told when its CLI is stopped between turns, so what it spent stays
  owed rather than read as covered by the next process's bill — and a record the CLI was cut off writing, even inside a character,
  is left out while the rest still reads, and only a regular file of at most 256 MiB is read,
  so a FIFO or a vast file in the CLI's directory is refused rather than waited on or held in
  memory — and no more than a million records, the session's and its sub-agents' together, the
  sub-agents' files read to 256 MiB between them, and past twenty records it cannot read whole
  the rest only counted, so a directory of junk is held at a bound rather than many times its
  size; a sub-agent's
  own messages — its calls, its edits, its model and its tokens — are read from the file the CLI
  keeps for that agent beside the session's and folded in where the CLI's timestamps put them — two threads' changes to one file stamped the same
  instant, whose order the stamps do not decide, leaving its lines unlocated rather than placed by
  a guess —
  and its answer from the same file; a shell command the CLI ran in the
  background is running from its call's end, and ends, where the CLI says it did, with the
  command, how it ended and the exit code the CLI's summary names (`CommandEnded`), and where the
  session's own background work ends while a turn is under way, after the turn's `init` or its
  agent's last call result and before its `result`, that turn's end says another follows, since
  no request of it took the news in and the CLI answers it in a turn of its own; `conformance.rs`
  names the CLI releases every shape in the crate was recorded from, which is what a session says
  once when it is driving a release nobody recorded. `tests/stream.rs` and `tests/transcript.rs`
  fold the recordings in `tests/fixtures/`, whose README carries the arithmetic the tests assert —
  including the `git diff --numstat` figures the per-file `+`/`−` counts are checked against;
  `tests/conformance.rs` asserts those recordings' shape inventory — message types, `system`
  subtypes, stream events, content blocks, deltas — against a checked-in list, so a shape the
  bridge silently passes over cannot arrive with a new CLI release unnoticed, and checks that the
  recordings still carry what a sub-agent's figures and a shell command's exit status are read
  from;
  `tests/answers.rs` answers a recorded pair of permission prompts through a running `Session`,
  against a stand-in `claude` that waits for each answer as the CLI does.
  The codex bridge names its binary and does not spawn it yet.
- **`crates/niobe-cli/`** — the `niobe` binary. The only crate that writes to the terminal outside
  the TUI, and the only one that wires the others together: it finds the config files and opens
  the shell under the selected profile, with the session store as its journal — written by
  `journal.rs` on a thread of its own, so a store another process holds locked never holds the
  screen up, and every event it could not keep is reported — and the repository's config as the place a standing answer is kept, and where `niobe trust` shows what a repository's config would put in force, values included,
  and, once the operator agrees — on the terminal under the listing, or with `--yes` — records that it may start a
  backend with what it names. `logos.rs` hears every event the shell keeps, through a journal
  laid over the store's (`Telling`), and hands each answer the operator gave a question the agent
  put to `logos serve` as a decision the operator made — the question and the answer as what was
  decided, the notes as why, the answers on offer and not chosen as turned down, each held to what
  Logos takes — only where the repository keeps Logos' records, a `.logos/records` directory
  reached through no link, since a decision is written there; `logos serve` is found on `PATH`'s
  absolute entries and started once there is something to tell it, on a thread of its own that
  owns it, at the head of a process group of its own the reaper is told of, each request answered
  within thirty seconds or the group stopped, and started again for the next; that it is not
  installed is said once, and a refusal, a stop or a hang each time, to the shell's `Logos`.
  The Logos view's reads go to the same `logos serve` on the same thread — `structure` for a level of
  what the repository is made of, `drawn` for one of its code graph and `node` for a part, and the Editor's `node` for its card and `marks` for a file's gutter, at the 20,000 tokens Logos allows at most — wherever `logos` is
  installed, records kept or not, since a read writes nothing into the repository, each answered
  within two minutes, since a part's first read reads the history — and so does `withdraw`, a
  decision the operator took back in the view, sent as a person's, the one of these that writes — and read by
  `logos_answers.rs` into the shell's plain types, each list held to ten thousand items and a
  facet Logos did not read carried as its reason, never a zero; its `tests/fixtures/logos/`
  holds what `logos` printed for a level of each and a part, whose README carries the `jq` the figures
  its tests hold, and the panel drawn from them, were read off with. Where `logos` is not
  installed, the view says so and where it is installed from.
  Where `logos` is installed it also keeps a file for Logos' MCP server, which the CLI runs and
  Niobe does not speak to (`SessionFile`), in the session's own directory under the system's
  temporary directory and named to every CLI the session starts in `LOGOS_SESSION_FILE`, which
  the servers it starts inherit: the store's id of the session (`niobe:7`, a cleared conversation
  a session of its own), the model its turns last reported, and whether the session asks for
  decisions, which `logos mcp` records a decision by and leaves its own request out on — written
  before any CLI starts and again, by the thread that owns `logos serve`, whenever one moves.
  Each commit that appears on the branch while the session runs, read from the repository's
  watch the Changes pane is drawn from (`Noticing`, `Commits`), is told to `logos serve` as
  `committed` with the session last named, oldest first and each once, the commits the first
  read lists being where this sitting began; on the same terms as the answers.
  `pulls.rs` asks `gh pr list` for the checked-out branch's pull
  requests where the user's config turns them on, on a thread of its own: only for a branch
  whose upstream's remote is on `github.com`, by an owner and name GitHub allows, named with
  `--repo` and run from the temporary directory so `gh` reads none of the clone's git config,
  with no terminal and nothing to prompt on, in a process group of its own killed whole past
  fifteen seconds — or as the session ends, by the repository's watcher being let go of, and
  told to the reaper while it runs for a session killed outright, as `flight.rs` asks one program
  at a time on a thread of the session's own — a mebibyte of its output read and the first line of why it failed shown;
  again whenever the branch or how far it is ahead of its upstream moves and every two minutes
  otherwise, its answer laid over the repository's next read. `update.rs` is niobe updating
  itself: the `niobe-update` install.sh leaves beside niobe asked, through `flight.rs`, which
  release is the newest — thirty seconds to say — and to install it where it is newer than this
  binary — ten minutes to — once a day at most, a stamp beside the user's config touched as the
  ask starts, as a shell opens, where the user's config leaves `[update] auto` on and
  `NIOBE_NO_UPDATE` is unset, the session told as a notice (`Updates`) that the next start runs
  the new release, renamed over the binary on disk, or why it could not be installed, and told
  nothing where the newest could not be asked for; a niobe in a Homebrew keg, or with no updater
  beside it, asks nothing, and `niobe update` does the same in the foreground, naming `brew
  upgrade niobe` or the installer's line for those, as `niobe doctor`'s `update` row does. `gh` is the one entry in
  `NETWORK_PROGRAMS` allowed on one line. `program.rs` is how every program the binary starts by
  name — `git`, `ps`, `sysctl`, `gh`, the copiers, the opener, the editor, the reaper's
  `sleep` — is found: the bridge's `found_on_path`, on the absolute entries of `PATH` alone, the
  file started by its path, and the child handed that `PATH` without its empty and relative
  entries, since niobe runs in the repository, where such an entry finds a program the clone
  commits; one found nowhere fails to start as it would have by its name. `console.rs` is the
  Terminal view's shell: a pseudo-terminal opened with rustix's safe `openpt`, `grantpt`,
  `unlockpt` and `ptsname`, close-on-exec, sized through its other end, which is held open until
  the shell has ended, since on macOS a read of the first end in the moment before the shell
  opens its own is the end of the file; the shell — `$SHELL` where it is an absolute path,
  `/bin/sh` otherwise — started as a login shell in the repository through `niobe` itself, which,
  started with `NIOBE_PTY` naming the terminal, calls `setsid`, makes that terminal its
  controlling one, puts it on its standard input, output and error and execs the shell, so no
  `pre_exec` and no `unsafe` is needed; what it prints read on a thread of its own into a `vt100`
  screen, which answers the cursor-position, status and device-attribute queries a program asks
  its terminal on an end of its own and keeps the title the program set, cut to 256 bytes of what
  draws, and handed to the shell as plain cells only where it changed; the shell's session told
  to the reaper, and hung up when the session ends — its process group and every process
  `ps` lists that `getsid` puts in its session, since a job the shell put in the background
  runs in a group of its own and dash, unlike bash, does not hang its jobs up, what is left of
  them killed half a second later — on the thread that owns it, waited for once the loop lets go. `commands.rs` runs the
  operator's `!` commands under `/bin/sh` by its path, never an `sh` `PATH` finds from the
  repository, handed the profile's `PATH`, or else niobe's, without its empty and relative
  entries, and the backend's sign-in `backend.rs` builds — the CLI's `auth login`, naming the
  file a session would start by its path, or saying there is none,
  with the profile's settings file and its `env` set for that process alone, kept out of what the
  transcript shows, its `sh` started at once and handed the line on its standard input once a
  thread of its own has decided which settings it loads — off the draw path, started and stopped one at a time in the order asked on a thread of the commands' own, since starting a program or signalling one waited a second where a security agent looks at each, a command that could not be started said through what the shell drains, each in a session of its own so that nothing it runs can write on the terminal the shell draws on, and hands the shell, each time it asks, the last four kibibytes of what each still running printed since it last did, copied under that command's own lock and from its first whole line, and stops one when the operator asks — killing it if it will not end — and every one when the session ends, killing what has not ended half a second later — each kill, here and of a command stopped, repeated for half a second at most while a look finds anyone left, since on macOS one SIGKILL to a crowded group was seen to leave a member alive — what was asked for and not yet started never started; whether each command's group and the CLI's has emptied is asked on a thread of its own, never on the draw path, since on macOS that `kill` with no signal waited up to half a second while something else walked the machine's processes, and neither that look nor a signal holds the list of the commands' groups, only the lock of the group it is at; a command is over when its `sh` is, and what it put in the background is still stopped with the session — all but a process that left the command's process group with `setsid`, which nothing is told of and which is left running. `command_words.rs` is
  the words of a shell command or script as a shell reads them, in which the trust check finds what
  a repository's hooks run: comments and a `case`'s patterns are none of them, read only where
  written as a shell takes them, a here-document's text read for what it expands or hands a shell,
  and anything else kept, since what it drops is asked about nowhere. `images.rs` fetches the images the operator attaches, off the draw path: the clipboard through `osascript` on macOS and, on Linux, `wl-paste` where `WAYLAND_DISPLAY` is set or `xclip` where `DISPLAY` is, each with no terminal and a deadline, and the clipboard's text the Editor pastes the same way, through `pbpaste`, `wl-paste`, or `xclip` or `xsel`, no more than 16 MiB of it and only as UTF-8, a pasted path from the root or the operator's home, and an image too large to send shrunk with `sips` on macOS before it is refused, and the picture each is drawn as decoded there too. `memory.rs` reads the selected profile's backend's memory files for the Memory view, through `backend.rs`, on a thread of its own, so a slow lookup never holds a frame, by the sources of the CLI running at each lookup, so one started again without the repository's settings lists none of their memory. `files.rs` reads the files the Editor opens, on a thread of its own, one after another, only where a path resolves, links followed, to a regular file inside the repository's root, without waiting on it and no further than 16 MiB, past which its size is shown, and reads one asked for again only where its length, its modification time or its inode moved since its last answer, answering nothing otherwise, and once while it waits to be read; the file opened by the directories on the way from the root, none followed where it is a link, so one changed for a link since the path was found is refused, and named by the SHA-256 of its bytes; and writes a file the Editor saves, in the order it was asked, only where the path, links followed, leads inside the root and under no `.git`, no larger than the 16 MiB it reads back, and only where the file still holds the bytes it was edited from, or is still not there where it was not, through `niobe-config`'s `inside.rs`, answering otherwise with what it holds now; where no thread can be started every file is answered as unread and every save refused rather than either done on the loop. Asked to search the repository, it runs `git --literal-pathspecs grep --untracked -I -n -z -F` for the query as a fixed string, on a thread of its own so no file waits behind it, reads each path to the NUL that ends it, so a tracked name holding a newline names no other file, keeps the lines `literal.rs` matches, at most a thousand, and reads the version of each file they are in — a search a newer one supersedes, or that is still running as the shell closes, ending its git and answering nothing; asked to replace, it writes each file, in the order saves are written, only where it is still that version (`repo::search`). Asked which lines of a file the commit checked out does not hold, the same thread runs `git --literal-pathspecs diff -U0 HEAD` for that one path, with no external diff or converter the repository configures, and reads its hunks into the marks the gutter draws (`repo::head_marks`). `measure.rs` is
  `niobe` started with `NIOBE_MEASURE` set and one argument, which is how the CLI runs each shell
  command, hook and MCP server through the `CLAUDE_CODE_SHELL_PREFIX` the binary names it in: the
  line run in the shell the CLI would have run it in — the one its snapshot names, or
  `CLAUDE_CODE_SHELL`, or the login shell where that is bash or zsh, or bash — or through the
  prefix the operator had set, with the wrapper's own variables taken out of its environment and
  the prefix in it the operator's again, or none where they had none, so a `claude` it starts runs
  its own commands,
  waited for while the wrapper outlives the signal the CLI ends its group with — and, where the
  wrapper leads no group, as a stdio MCP server's does, passes each signal the CLI sends it alone
  on to the line, so the server it ends is ended and not left running — and what
  `getrusage(2)` of the children says it took — CPU time, the largest process's peak memory —
  appended as one line to that file with the wrapper's process id, only where it is a regular file already, before it leaves
  with the line's status or by the signal that ended it; and, before the line starts, where it is a
  build or a test run by `work.rs` and the wrapper's standard output is a regular file — the one the
  CLI writes a Bash tool command's output to as it runs — a record of its own naming the wrapper,
  that file, by `getpath` on macOS and `/proc/self/fd/1` on Linux, and the command read out of the
  CLI's `eval '…'`, cut to four kibibytes, as JSON after `o `; `nix` is a dependency for that call
  alone. `sampler.rs` reads what the agent's work takes on a thread of its own, every two seconds:
  `ps` for the CLI's process, everything descending from it and everything left in a group one of
  them led, for the memory they hold now and the CPU time of those still running, the wrapper's
  records for what each command that ended took — read after `ps`, so a command gone from the
  listing has its record in — and how busy they keep the processors from what each process still
  running used since the last reading and, of each command that ended, what its record says beyond
  what was seen under its wrapper, at the pace it ran, never from the session's total, which a
  process ending inside a command takes its time out of; the machine's physical memory once — `sysctl
  hw.memsize` on macOS, `/proc/meminfo` on Linux — and the repository's size, walked as `du -x`
  counts it with `.niobe/` left out, at the start and every half minute or more, never more often
  than twenty times as long as the last walk took and given up past two million entries; it hands
  the shell each reading that differs and writes it, as JSON, to the file `NIOBE_RESOURCES` names,
  in a directory of the session's own under the system's temporary directory, readable by the
  operator alone and taken away with the session; it hands the shell the agents at work in
  processes of their own, which the backend says nothing of — a `claude -p`, `codex exec` or
  `niobe -p` one of the CLI's commands started, found by `agent_processes.rs` in the command lines
  `ps` gives of the processes in the groups those commands led, the group of a command over between
  two readings known by its record, with the prompt's first two kilobytes, the model where an
  option names one, and when it started, one under another left to that one's row — a guess, since
  `ps` does not say where an argument ends, that nothing but a row is made of, neither recorded nor
  published; it hands the shell, by `left_running.rs`, the processes still in a group a command
  led once that group's leader — the wrapper, or the shell — is gone, which is a command over
  that left work behind, each once two readings in a row found it so, a shell that put its
  children in the background giving way to them, a bare `sleep` and an agent in a process of its
  own left out and a process under one listed folded into it, by its program and arguments and
  when it started, at most 64, read only from a whole listing; it follows, by `follow.rs`, each build or test run a start record names, reading what
  its output file gained since the last look — four mebibytes a look at most, only from a regular
  file opened without following a link, at most 64 runs at once — through `niobe-core`'s
  `progress.rs`, until the record of its end or a whole listing without its wrapper, and hands the
  shell what each has counted where that differs, the file the CLI reads left as it was; and it names each process group first seen led
  by a child of a process in the CLI's group — a command the CLI runs in a session of its own,
  the CLI being the process started or, where `claude` is a launcher that does not `exec` it, a
  child in the group the launcher leads — to the reaper and the commands, through the channel
  the backend's own groups are named in, never a group such a process is only in, nor one a
  process further down leads, which left its command's group with `setsid` as a build tool's
  server does and is left running, though whatever the CLI runs in its own group — a stdio MCP
  server, a launcher, git, a plugin's language server — has a group one of its processes starts so
  named. The quit ends what is still in each named group once
  the CLI is gone, which ends them itself unless it was killed, with or without a reaper.
  `resources.rs` is that JSON and what
  `niobe resources` prints of it. `recover.rs` keeps what the Editor held unsaved as a signal or a closed terminal ended the session — beside the user's config under `recover/`, one directory a repository named by the SHA-256 of its root, never in the repository, readable by the operator alone, each file written by the directories on the way without following a link — and hands it to the next session in that repository as it starts, moved into a directory of that session's own which it holds by the lock on a file in it, opened for writing since an NFS mount locks nothing else, and lets go of only once it has kept again what it still holds unsaved, so a session that ends any other way — a panic, a kill, the power going — leaves it for the one after; where nothing can be locked it is read and removed as the session starts, as before; the repository's directory is never removed, since a session ending at that moment may be keeping into it; a file whose edits could not be kept, or past the 32 kept, is said at the quit. `history.rs` reads the repository's earlier sessions on a thread of its own — the store's prompts and sessions, and the `claude` CLI's own sessions there that no Niobe session carried on and no program started over the CLI's SDK protocol — and the binary opens the session the history dialog chose, as `--resume` would, once the shell that chose it has closed; `--resume` given no session opens the shell on that dialog's sessions, or, piped, prints what `niobe sessions` does. `alerts.rs` names the notification the terminal shows from `TERM_PROGRAM` and `TERM` — none inside tmux or GNU screen, told by `TMUX` and `STY` too, or on a terminal it does not know — and whether the terminal shows the progress `OSC 9;4` sets on its tab, from `TERM_FEATURES` listing it (iTerm2 3.6.6 and later), Ghostty 1.2 and later by `TERM_PROGRAM_VERSION` and Windows Terminal by `WT_SESSION`, and from nothing else, since a terminal that reads `OSC 9` as a notification and not this would show its numbers as one — and lays the config's `[notify]` switches over it, progress going with the bell — and whether the terminal draws a picture's own pixels (`pictures_for`): kitty and Ghostty by `TERM` or `TERM_PROGRAM` and iTerm2 from 3.7.9, a `TERM_PROGRAM` taken at its word only beside a `TERM` opening `xterm`, never inside tmux, GNU screen or Zellij, known by name because WezTerm and Konsole answer the protocol's query and draw no placeholders, and asked by the shell as well before one is drawn. `themes.rs` reads the user's own `themes/*.toml`, each a regular file to a mebibyte, hands each to the TUI's `theme::file` as text, refuses two of one name, and registers them with the TUI's theme table before the arguments are read, from the user's directory only, never a repository's; and is `niobe themes` — every theme, built in and the user's with its file, and every file refused — `niobe themes show <name>`, a built-in theme's bundled file or a user's as it is on disk, to start one from, and `niobe themes check <file>`, which names the theme a file holds or fails with what is wrong at its line; `docs/themes.md` at the repository's root writes the format out for the people and agents who write themes. `desktop.rs` copies what the operator selected with `pbcopy`, or `wl-copy` where `WAYLAND_DISPLAY` is set and `xclip` or `xsel` where `DISPLAY` is, and opens a clicked link with `open` or `xdg-open`, each with no terminal and in a process group of its own, off the loop's thread — copies, and a problem report's, one at a time in the order asked, each copier given ten seconds to take its text and end before its group is ended and the next goes, the opener not waited on; a memory file the operator asks to edit goes to `$VISUAL` or `$EDITOR` — or `open -t` on macOS and `vi` elsewhere — on the terminal the shell lends it, waited on — the binary stopping whenever the editor stops, so that a Ctrl+Z in it is a stop the operator's job-control shell sees and an `fg` continues — and never to `open` or `xdg-open`, which run a `.command` or `.desktop` file rather than show it; the session's end waits up to two seconds for a copy not yet handed to its copier, which the process ending would lose. `reaper.rs` is a `sh` in a process group of its own, told every group the session starts — the CLI's, each `!` command's and each `gh` asked for
  pull requests — and each group `sampler.rs` finds the CLI's commands leading, up to a reading
  after each starts, which ends them when the pipe the session holds to it closes, a `!` command's own `sh` killed outright first, as a quit kills it, so that a line whose `sh` traps SIGTERM runs no further step, its grace slept by the `sleep` an absolute `PATH` entry holds, by its whole path, and each group killed until a kill finds it empty, half a second at most, so a session killed outright leaves nothing in them running; the CLI's group is let go of once it is seen empty, as each command's is. `consent.rs` builds that trust question, and the rows `niobe trust` prints, from the file as written, values included, since
  the operator is deciding on them — a file an argument hands the CLI as settings, MCP servers or
  agents, and such a document an argument holds whole, shown key by key as a profile's `settings`
  file is, every hook, server and variable in it — and from the `claude` CLI's own settings in the repository,
  `.claude/settings.json`, `.claude/settings.local.json` and `.mcp.json`, each under its own name
  with the files their commands run, the directories of agents, skills, commands and workflows
  under `.claude/` (`config::ITEM_DIRS`), each with every Markdown file under it by its path, the
  `name`, `permissionMode`, `hooks`, `mcpServers` and `allowed-tools` its frontmatter sets as
  written and each `` !`…` `` or ```` ```! ```` shell block its body holds, and every file
  under `.claude/workflows` by its path, and, where the user's own config lets the CLI schedule or a
  settings file a repository hands it names `CLAUDE_CODE_DISABLE_CRON` in its `env`, the
  prompts it fires turns with by itself, `.claude/scheduled_tasks.json` — each task with its
  schedule, its prompt and every other key — and `.claude/loop.md` as written, read for no
  command, a blank one or a schedule with no task asking nothing, and the `.mcp.json` of every
  directory above the repository
  but the filesystem's root, which the CLI reads and merges too, each under the path the CLI opens
  it by and marked as the CLI's own as it is gathered, and never agreed to where it declares a
  server, wherever it is, since whatever changes the tree it is in changes the code its servers
  run — its text read only to decide that, a file serde cannot read as one with no servers taken
  to declare some, and shown never, nor its commands read — the home directory's own, any in a
  CLI's own directory, any declaring no server and any holding exactly what the root's own holds,
  as a Claude Code worktree under `.claude/worktrees/` finds, passed over; nothing outside the
  repository read for one but the file itself, and the CLI's own files gathered before any
  profile's, a config naming too many paths withholding them all the same; one of the CLI's own
  files in the repository that really is outside it — a submodule's linked to its superproject's
  — never agreed to, since whatever keeps that tree changes it while the link stays as it is, nor
  one whose link leads nowhere, which the CLI may find something at, one in a CLI's own directory
  or the home directory the repository holds passed over as the operator's; and any path gathered
  that runs, as written or through a link on the way, through a place that is the reading
  process's own — `/proc/self/cwd`, `/proc/<pid>`, `/dev/fd`, `/dev/stdin`, and on Linux any procfs wherever it is mounted, known by its filesystem — refused wherever it
  is gathered, since it leads the CLI, run in the root, and Niobe, wherever it was started, to two
  files — asked about with the config or, where there is no config,
  alone, under the repository's name — a file a profile names outside the repository is named where it really is and never
  read, since what the operator keeps there is theirs and not the clone's, and so is every file
  under the operator's home directory where the repository holds it — and records the answer as `niobe trust` does, for the text
  that was shown. `manifest.rs` is a directory a repository's profile names — a plugin
  directory `--plugin-dir`, the hidden `--plugin-dir-no-mcp` or `CLAUDE_CODE_PLUGIN_DIRS` hands
  the CLI — the variable set in the profile's `env` or in the `env` block of the settings it hands
  the CLI — a file there refused since the CLI loads it as a zip, which Niobe does not open, or a
  directory any variable names — in the profile's `env` or in a settings `env` block, which the
  CLI sets in its environment as it starts and its hooks inherit — but the few that only
  name where a program writes or the mode it runs in (`CARGO_TARGET_DIR`, `TMPDIR`, `NODE_ENV`, …),
  any other directory an argument names being one a program works in and not agreed to, each
  directory `--add-dir` takes up to the next flag among them — whose `.claude/settings.json` and
  `settings.local.json`, from which the CLI takes the `enabledPlugins`, unchecked in a `-p`
  session such as Niobe's, and the `extraKnownMarketplaces` at launch, are read for what they run
  and agreed to by what they hold, as a file an argument names is, and the skills, commands and
  agents under its `.claude/` by everything under them, as the repository's own are — as the trust record
  agrees to it: each file under it by its SHA-256 and each link by where it
  really leads — what it reaches hashed where that is in the repository, never read where it is
  not, and one through the reading process's own places leaving no manifest — leaving out what git ignores and does not track, which no pull delivers — but for a directory
  reached that git ignores whole, the manifests and lockfiles beside it that decide what an install
  puts there (`DECIDES`) — as `git ls-files`
  lists it once with nothing the repository configures run and five seconds to answer, past which
  nothing is left out, within one budget for everything a
  config names, past which it is not agreed to; with the
  files the commands of every JSON file a profile names or such a directory holds run — a settings
  file's hooks, an MCP config's servers, a plugin's hooks, MCP and LSP servers and monitors, in a
  file the `.claude-plugin/plugin.json` at the plugin's root names whatever it is called,
  under a key or its `experimental`, and in the file of each the CLI loads at that root where it
  is there (`hooks/hooks.json`, `.mcp.json`, `.lsp.json`, `monitors/monitors.json`) — the plugin
  being the directory named, or, where nothing at its top marks it as one plugin as the CLI
  decides it, each child it lists whose manifest is there, one level down, as the CLI loads a
  folder of plugins, a `plugin.json` anywhere else naming nothing — each file read once however often it
  is named, a manifest once for each plugin holding it, and each path a manifest names and each
  manifest looked for counted among those a config may name, read from the keys
  the CLI runs and no others — and the directories their globs list, a pull that changes any of
  them puts the trust question back; a file the CLI reads commands from that cannot be read — one
  the CLI is handed as settings, managed settings, agents or an MCP config, file or text, or a file whose text opens as a
  JSON object, whatever its name, or one of the names the CLI reads commands from, by the name a
  link to it has as well as its own, since the CLI's `JSON.parse` takes a lone surrogate or deeper
  nesting serde refuses — the repository's
  root itself named as such a directory, or the CLI's own directory, where it keeps its sign-in,
  or the folder `CLAUDE_CODE_MANAGED_SETTINGS_PATH` names for managed settings, which nothing
  here reads, pointed inside the repository, leaves the config untrusted, and so does an MCP bundle a
  plugin's `mcpServers` names, by a path or a URL, which Niobe neither unzips nor fetches, a
  plugin's zip `--plugin-url` has the CLI download at every launch, a `--project-config-root`,
  which moves where the CLI reads the project's settings and `.mcp.json` from — refused in a
  user's profile where it names a directory inside the repository — a marketplace the settings
  a repository's profile hands the CLI — its `settings` file, or a file or JSON given to
  `--settings`, `--managed-settings` or another flag the CLI reads JSON from — declare in
  `extraKnownMarketplaces` or `additionalMarketplaces` by a `directory` or `file` source the
  clone holds, which the CLI registers without asking and loads plugins from in place, and a
  marketplace or a plugin the CLI copies from inside the repository by git, npm or a download —
  an inline `settings` marketplace's plugins among them — by a location that is a path, a `file:`
  address or one opening with `/`, `.` or `~` — one holding a percent escape, which git and npm
  decode, refused unjudged. Niobe follows no marketplace and reads no list:
  such a path is the clone's where, read from the root the CLI starts in with a leading `~`
  expanded, it lies inside the repository by its parts — `.` and `..` taken out before anything
  is looked at, as Node's `path.resolve` gives the CLI it — or where it really leads there, links
  followed as far as the path exists, either way refusing it; one outside the repository both
  ways is the operator's own, and one fetched over the network is named in full by the settings
  as written. Every declaration is one of the paths a config may name. A
  file such a script reads or runs in turn is not covered. `backend.rs` is the only module
  that names a bridge, so it is also where the `claude` CLI's own sessions are found and read in,
  and where the words every new conversation, a terse one, one asked for its decisions, and one
  told it can read what its work took from the machine append to the CLI's system prompt are
  written — every new one asked to address the operator as "you", never in the third person or
  by name, whatever the project's files or its own notes call them, and to ask what it waits on
  with the CLI's question tool after the work that does not turn on the answer, marking any
  question it asks in a reply instead with `QUESTION:` and again each time it says it is still
  waiting, but where nobody is at a shell to answer (`unattended`, `niobe -p`) — the
  decisions asked for only unless Logos' MCP server connects where `logos` is installed, since its
  own instructions ask for them — and the
  environment that puts the wrapper in front of the CLI's commands, and where a CLI is started,
  and signs in, with the profile's setting sources less the repository's own — the user's where
  the profile names none, none where it names only the repository's — until those are trusted,
  and, for a CLI started again mid-session, once they differ from what the session began on —
  and a sign-in, decided as it runs, once the CLI running is without them or they differ then,
  and no sign-in at all, saying why, where a CLI started again would be refused, and no MCP
  server reconnected, saying why, unless the same check, run off the draw path, finds
  everything the session began on unchanged, since the CLI reads `.mcp.json` again to reconnect —
  since a `-p` CLI runs a clone's hooks, MCP servers, helpers and environment without the
  question the interactive CLI asks first, and where the Memory view is told the same sources,
  those of the CLI running as it reads them (`ProjectSettings`).
  `trim.rs` is `trim = true`: `niobe hook trim --raw <dir>`, the `PostToolUse` hook on `Bash` the
  CLI runs after a shell call succeeds, which hands back the call's report with its output trimmed
  by `niobe-core`'s `trim.rs`, the whole of it written to `.niobe/trim/` and named in the report
  (`niobeRawOutputPath`) and in a note under what the agent reads, and clears out the whole
  outputs there older than fourteen days; the hook is added to the settings `settings.rs`
  writes. `main` answers the hook before reading anything else.
  `settings.rs` is the settings every `claude` CLI a session starts is handed with `--settings`,
  and the sign-in with it: a copy of what the profile would have had the CLI read — its last
  `--settings`, file or JSON, which is taken out of its arguments since the CLI reads only the
  last, or else its `settings` file — with the trim hook added where `trim = true`, Logos' where
  `hand_decisions = true` and `logos` is installed (`logos::hooks`: `logos hook pre-tool-use` on
  the calls that open a file, waited on for five seconds at most, and the two that prepare its
  answers behind the agent, each ending `|| exit 0` since 2 would refuse the call) and, always,
  `niobe hook config-change`, the `ConfigChange` hook Claude Code 2.1.333 runs before it applies
  a change to the user's settings or the repository's `.claude/settings.json` or
  `.claude/settings.local.json` mid-session — which it watches, a file that was not there when
  it started among them, and applies hooks, permission rules and environment and all — and which
  blocks every change to a settings file, every reload of the skills, commands and agents the CLI
  watches (its `skills` source, the user's own among them), and what it cannot read or does not know, by exiting
  with 2 and printing `{"decision":"block"}` — its command ending `|| exit 2`, so a binary gone
  blocks where `sh` runs it, though not through a shell prefix that is that binary — so a
  running CLI stays on what it started with and the next start's check decides the rest;
  and, since the CLI runs no such hook, and still applies the rest of a change, in safe or bare
  mode (`CLAUDE_CODE_SAFE_MODE`/`--safe-mode`, `CLAUDE_CODE_SIMPLE`/`--bare`, from the profile,
  niobe's own environment or the `env` of any settings file the CLI loads), where an administrator's settings — `managed-settings.json` and
  `managed-settings.d/*.json` in the platform's directory, or a profile's `--managed-settings` —
  set `disableAllHooks`, `allowManagedHooksOnly` or `strictPluginOnlyCustomization`, or one of
  them cannot be read, and where the settings the CLI starts on turn every hook off
  (`disableAllHooks`, the last to say deciding), the CLI is started there without the
  repository's settings whoever trusted them, and the session told why (`gate_stopped`), asked
  again of the files as they are before each CLI started again and each sign-in, inside the same
  check as the repository's snapshot (`gated`);
  and, always, `niobe hook agent`, a `PreToolUse` hook on `Agent` (and `Task`, its older name)
  that refuses a sub-agent set apart with `isolation` — `"worktree"`, which checks a worktree
  out from the remote's default branch and runs the agent on that checkout's skills, agents and
  settings, as `EnterWorktree` would the session, `"remote"`, a session of its own no gate of
  niobe's watches, and any value it does not know — and one started with a `cwd` naming any
  directory but the session's, which would bring that directory's skills, agents and settings
  and which no release recorded offers the model yet, by exiting with 2 and saying on standard
  error to start the agent without them, which the CLI hands the model, an input it cannot read or
  past 16 MiB refused too, ending `|| exit 2` as the gate on changes does;
  written not in the repository but in a
  directory of the session's own under the system's temporary directory, made new under a name
  nobody can guess, readable by the operator alone and taken away with the session (`Copies`),
  since the CLI, a CLI started again and the sign-in load it unasked, and a path in the clone
  is one a pull, a checkout or the agent can write over; no CLI is started on the repository's
  settings, nor trims, without it. `main` answers both gates before reading anything else.
  `args.rs` parses the command line by hand; `config.rs` finds the user's and the repository's
  config files, layers them under the trust record — the CLI's own settings in the repository
  (`PROJECT_FILES`) gated with the repository's config — and in a linked worktree the main
  checkout's `.claude/settings.local.json`, which the CLI reads there as its local settings over
  the worktree's own (`main_local_settings`), under the path it reads it from and any other a
  reading that follows links finds, judged as the worktree's own is and read for what stops the
  gate after it, or refused where the `.git` file leaves it unknown — and the agents, skills,
  commands and workflows the CLI loads with them from `.claude/agents`, `.claude/skills`,
  `.claude/commands` and `.claude/workflows` (`ITEM_DIRS`), the root's, each main checkout's in a linked worktree, every `.claude/skills`
  below the root — which the CLI loads as the agent touches a file under it — found as the CLI
  finds it, by `std::fs::metadata` of each directory's `.claude/skills`, links followed and names
  matched by the volume, at every directory the CLI could walk through and not pass over as
  ignored: each holding an entry of `git ls-files --stage` (`repo::staged`), of `--others
  --exclude-standard` (`repo::untracked`) or of the ignored listing, with every directory a walk
  bounded at 100,000 directories and 1,000,000 entries of any kind finds in each submodule, each nested repository and through each link
  in each directory git ignores that is, or is under, where the link leads — or, in no git repository or where git cannot list them, every
  directory such a walk of the tree finds — gathered with nothing left out as ignored and withheld
  where that cannot say, those of a repository
  profile's `--add-dir` directories, and, where the root is in no git repository, those above it
  short of the home directory, never agreed to, each agreed to by its directory's manifest, one
  holding nothing asking nothing and one holding a link out of the repository refused, and
  snapshotted as the CLI's own settings are — any of them that sets anything, and every
  script its commands run — and what a shell script among them the clone holds sources or runs
  in turn, its own directory read however it spells it, four scripts down (`follow_scripts`) —
  asked about whether or not there is a config, one holding an empty
  object, or none there, asking nothing; one of those files, or what it names, that cannot be
  agreed to as it stands — the repository's root on a server's path — keeps the CLI off them
  however the operator answers, each with why (`Loaded::unagreeable`), and the config is trusted
  without it, judged by what its own profiles reach gathered apart, so that a refusal they reach
  too is never excused, and never where a profile names one of those files itself, such as the
  `.mcp.json` above handed to `--mcp-config` — and what a session there begins on of the
  repository's, trusted or not: the profiles its config defines and every file it and the CLI's
  settings hand the CLI, each by a digest of what it held (`Loaded::snapshot`), never the
  config's text, which a standing answer is written into, against which a CLI started again
  mid-session and the sign-in are read (`Snapshot::changed`): nothing changed, the CLI's settings
  alone, or what the session's repository profile runs on — and names the selected profile to
  the shell;
  `repo.rs` is where the session runs — the repository's root, name and branch, the main
  checkouts of a linked worktree, as the CLI finds it, by its `.git` file's `gitdir:` and the
  `commondir` there trimmed as JavaScript trims and joined by the letter, and as links lead on
  disk, or why where the `.git` file cannot be followed (`main_checkouts`), the store under
  `.niobe/`, kept to the operator alone and refused where a link would write it elsewhere, and
  the trim directory beside it kept out of git's reach — excluded whole where a clone's ignore
  file there would leave an output for a commit, refused where it tracks a
  file — either refused, and no rule written, where `.niobe` leads to a name holding a control
  character, which no ignore rule can name, and a newline would split into rules of the
  clone's, and where, in a work tree git answers in, `.niobe` leads to a name git cannot be
  asked about — not UTF-8 — or git answers whether either is tracked or ignored only with an
  error, which is never read as ignored — and
  the `git` reads of the working tree made on a thread of its own as the shell's `Watch` —
  every two seconds or twenty times the CPU time the last one used, and sooner where the shell
  says a file may have moved: the session changed one, a shell command of the agent's or the
  operator's ended, or the Editor came on screen —
  each sent only where it differs from the last, with the shell's index of its files — the
  Editor's tree of them and the paths `@` completes from, lowercased — and of its working tree —
  the Changes pane's tree of it, the Editor's map of each change and the directories holding one —
  built there, and again only
  where the list of files changed (`Repo::indexed`), and each listing the commits on `HEAD` committed since the session began, newest first, read
  by committer date with `git log`, whose signature check, which runs the program the config
  names, is turned off, each marked from the remote-tracking refs — as of the last fetch or
  push, the remote never asked — as on none, pushed, or on the branch the upstream's remote
  names its default, which is merged unless that branch is the upstream itself; and a commit the operator opens read with `git show` on a thread of
  its own — who made it, its whole message, and each file it changed with the lines it gained
  and lost, against a merge's first parent, but not the change itself — each field read apart
  and handed to the shell as such, never as text for it to read back, with no converter or
  external diff the config names run, nothing taken but a commit's whole name, and no more
  than four mebibytes of either; and a working-tree file the operator opens read the same way
  (`repo::show_change`) — one git tracks with `git --literal-pathspecs diff -M -U3 HEAD` for its
  path, a rename's two paths paired, one it does not as every line it holds, read by
  `niobe-config`'s `inside::read` as a regular file by the directories on the way, a NUL in its
  first 8000 bytes making it binary — parsed into `niobe-core`'s hunks, a path that is not a
  plain path inside the repository refused before git runs, and no more than four mebibytes read;
  `preferences.rs` keeps the shell's picks in the user's `choices.toml`, under the session's
  profile, and reads them back so that a new shell opens on the theme last picked in its
  repository, or else the one last picked anywhere — over the config's, under `--theme`, and
  `cyber` where nothing names one — `hal`, a theme Niobe no longer ships, named by any of them,
  passed over for the next in line with one notice rather than refused — and starts its backend with the model and effort last picked under
  its profile, over the profile's own flags — no effort where `/effort auto` was the last word,
  so the profile's flags decide it — and a new conversation in the mode last taken in its
  repository, `ask` or `auto`, over the profile's `--permission-mode`, or else in `auto` under it;
  `niobe -p` still starts in `ask`, since what it is not asked about no one sees;
  `rules.rs` writes a standing answer into the repository's `.niobe/config.toml`, keeping the
  operator's trust decision about that file; it and `preferences.rs` write on a thread of their
  own (`writer.rs`), the shell told how each went on a later tick, so the loop never waits on a
  lock any process in the repository can hold, and the quit waits two seconds at most for what
  is still being written and says what may not have been; `prices.rs` is the price table `niobe prices`
  prints and the sheet the shell values tokens with, at the rates of the days a session
  spent them — a session read back is priced only where its rates held across those days, and
  a log with no times is a floor; `profiles.rs` and `sessions.rs` are what
  `niobe profiles` and `niobe sessions` print; `overview.rs` is what `niobe overview` prints —
  every session the store holds, or the newest `--last` or those `--since` a day, folded, as one Markdown page of what went well and what went
  wrong, what was left open — the files the sessions changed that git still lists uncommitted among it — the tools used most, the paths changed most and the decisions the
  agents stated or recorded with Logos, newest first and marked as their own account, with no figure a
  model wrote, and the page the shell's overview shows, written on a thread of its own; `cost.rs` is
  what `niobe cost` prints — the same sessions, each with its tokens per kind and per model and
  the money its backend reported, as a table, as `--csv`, as `--by-day` — each UTC day's
  sessions and tokens summed by profile, with no money, since a day's would add a plan's nothing to a bill —
  or `--by-turn`, each turn's tokens and a row for what no ended turn's figure holds, so a
  session's rows add up to its total —
  or as `--json` in the shape
  `schema/cost.schema.json` publishes at the repository's root, with no money on a plan or where
  nothing said how a session was billed, no tokens where no usage record measured any, and no
  figure priced by the table; `headless.rs` is
  `niobe -p`: one turn sent through the same `Bridge` and recorded through the same `Journal` as
  the shell's — waited past where it finished with a sub-agent or a shell command still running
  in the background, to the end of the turn the CLI starts on its own once that work ends — a
  sub-agent however long it works, since it is heard from as it goes, and commands alone for ten
  minutes past the CLI's last word, after which the run ends with the reply it has and says on
  standard error that the commands still running are stopped with the CLI, since a server or a
  watcher never ends — or
  where the bridge says the CLI owes a turn for work that ended under one that did not take it in,
  to that turn, for two minutes at most before the agent is heard from in it, counted again from
  each warning the CLI gives meanwhile, as it does retrying the turn's request — whose
  reply is the one printed — each permission prompt answered by the standing rules — the config's, and those
  `--allow` gave for that run alone, which nothing writes down — and every other refused with
  words that tell the agent no one is there, a question the agent puts to the operator and a
  call the backend lets no standing answer allow among them whatever rule names its tool, and
  an outcome — finished, failed, or stopped on the
  budget, read off the figures rather than the backend's wording wherever they decide it, and
  off the backend's own name for a budget stop where what was reported is only a floor short of
  the budget — that the binary exits 0, 1 or
  3 on, and a turn stopped by SIGTERM or SIGINT, which `signals.rs` catches, asked to stop and
  given three seconds to close, saved and reported as failed before the run ends by that signal, with `--json` in the shape `schema/print.schema.json` publishes, where the plan's windows
  stood when it ended included; `bench.rs` is `niobe bench` — each task of a suite (`bench/` at
  the repository's root holds twenty, each with its prompt, its files, a `check.sh` with hidden
  tests beside it and a reference solution) run as its own `niobe -p` in a copy of the task's
  files under the system's temporary directory, allowed to edit and write inside that copy, but
  not under the dot-named entries at its root such as `.claude/`, whose settings the CLI
  reads again mid-session, and nowhere else beyond the bench's own `--allow` rules, ended at its deadline or
  with the bench where a SIGTERM or SIGINT stops it, then judged by the
  task's check run from the suite so that the agent cannot rewrite it, with a failing task's
  copy kept, as a table or as `--json` in the shape `schema/bench.schema.json` publishes, and
  with `--ab terse` the suite without the technique and then with it, side by side;
  `doctor.rs` is what `niobe doctor` prints — one row each for
  the CLIs found on `PATH`, its empty and relative entries passed over as the session's are, whether each is signed in (asked of the CLI's own status command, run
  from the filesystem's root so that a clone's settings cannot answer for the operator's
  sign-in, never read from its files), `logos` with the release its `--version` names — a warning
  where it is not niobe's own, which reinstalling puts right, and never a failure, since only the
  Logos view and its records need it — whether a release newer than this
  one is out, as the updater beside niobe says within thirty seconds, or what updates it instead,
  a warning at most — the config files and whether the repository's is trusted, the models the newest recorded session ran or was offered that the price table, the operator's price file laid over it, neither prices nor gives a window for on the day — a warning, never a failure — and the terminal,
  with the fix for each that is not fine, as text or as `--json` with nothing under the home
  directory beyond `~`; `summary.rs` is what `niobe replay` and
  `--resume` print where standard output is not a terminal, a cost left a floor by a session
  recorded before its records said what a cost settles marked as an older recording, as the
  Usage pane marks it, and a cache-write total with the share of it bought for an hour and the
  share no record split, which `niobe overview` prints the same way; `playback.rs` is `niobe replay <log> --speed <n>`: the log handed to the shell as a backend hands it a live session's events, each at its recorded gap divided by the speed and none more than two seconds after the last, so the real panes fill as they did then; every line the binary prints goes
  through `printable.rs`, which shows a character that would act on the terminal as one that
  says where it was, and `stdout.rs`, which writes it without panicking, so a reader that stops
  reading ends the run quietly.
  `tests/cli.rs` runs the binary;
  `tests/pty.rs` runs it on a real terminal, including against stand-in `claude` scripts; `tests/permission.rs` walks a recorded permission
  prompt from the bridge's translation to the rule in the config, which is the one path only this
  crate may name both ends of.
  `tests/headless.rs` runs `niobe -p` against stand-in `claude` scripts — a reply, a prompt
  refused and one a rule allows, a failure and a budget stop — and checks its JSON against the
  published schema with the validator in `tests/schema/`, which `tests/cost.rs` uses too.
  `tests/bench.rs` runs `niobe bench` against stand-in `claude` scripts — a task passed and one
  failed, a turn that never ends and the CLI under it ended with it — and checks that every task
  of the bundled suite fails as laid out and passes with its solution laid over it.
  `tests/cost.rs` exports a store of a recording billed by use, the same on a plan and one that
  never said, checks the JSON against the published schema and its figures against `jq`.
  `tests/overview.rs` prints that page for a store of two recorded sessions, against a picture
  and against counts `jq` reads off the recordings.
  `tests/billing.rs` folds the bridge's recordings into the shell and compares the Usage pane
  with the pictures in its `tests/snapshots/`, one per way a session is billed. `tests/agents.rs` folds the
  recording with sub-agents and narrows the transcript to each, against what the bridge said each
  agent sent, and the recording of a finished agent sent another message, whose message is
  counted on the summary line and drawn under Ctrl+O once with the agent it went to, against
  the pictures in its `tests/snapshots/`. `tests/at_work.rs` folds the recording of a sub-agent left at work in the
  background past its turn and holds the menu row and the foot to saying it is at work until it
  ends. `tests/read_back.rs` runs every one of the bridge's stream recordings as a live
  shell would, the operator answering each question for good, into a real store, and holds the
  fold, every transcript entry with the attention it asks, the 120×30 frame and what `--resume`
  and `replay` print against the session read back — under the rules the answers saved, and
  under none.
- **`xtask/`** — workspace automation, run as `cargo xtask <task>`; the checks CI runs.
  `version.rs` is the workspace version: the eight places the root manifest writes it, and
  what the conventional-commit subjects since the last release tag call for (§8). `headers.rs`
  is the copyright header each file type carries (§5), `network.rs` the names the layering check
  reads the tree for (§2.2), and `formula.rs` writes the Homebrew formula from the SHA-256 files a release published, which the
  release workflow commits to the tap, `audit.rs` the sweep over whole-line comments for a section
  banner, a reference to planning outside the repository or a `FIXME`, `HACK` or `XXX` (§4), each
  failing the gate.
- **`install.sh`** — what users install niobe with: POSIX `sh`, picks the archive for the machine,
  checks it against its published SHA-256 and runs it, then fetches `logos` the same way from
  Logos' release of the version that niobe binary names — niobe `x.y.z` with logos `x.y.z`, a
  logos that says another version refused, and no setting choosing another — and only once both
  are checked and run puts them in `~/.local/bin`, logos first, so that whatever cannot be
  fetched, checked or run installs neither. A logos already on `PATH` elsewhere is left as it is
  and named where it comes before the one installed. Each download runs in the background and is
  waited for, so a Ctrl+C or a SIGTERM ends the one under way with the installer rather than
  leaving it to run on after it. It leaves `niobe-update` beside niobe, written again by every
  install: a POSIX script that prints the version the newest release's `version` file names,
  held to `v<major>.<minor>.<patch>`, and installs that release in its own directory by running
  that release's `install.sh`, logos of its version with it, so niobe's binary starts no program
  that reaches the network to update itself. It is
  published with every release, so `releases/latest/download/install.sh` always matches the
  archives beside it. `crates/niobe-cli/tests/install.rs` runs it against a release laid out on
  disk, Logos' beside it.
- **`.github/workflows/release.yml`** — a tag `v<version>` builds macOS (arm64, x86_64) and static
  musl Linux (x86_64, arm64) binaries and publishes them, with their checksums, `install.sh` and
  a `version` file naming the release, which the updater reads, as a GitHub Release — only once
  Logos' release of the same version is out with an archive and a checksum for every target,
  failing red before anything is published otherwise — then, where the repository variable `HOMEBREW_TAP` is `on`, commits the
  Homebrew formula for it to the tap and fails red where it cannot.
  The tag must equal the workspace version, and an annotated tag's own message
  is what the release page says, so the notes are written and reviewed in git rather than in a web
  form after the binaries are out. Run by hand it builds and publishes nothing.

### 1.1 Layering (BINDING)

`xtask/src/main.rs` (`ALLOWED_WORKSPACE_DEPS`) is the source of truth, enforced by
`cargo xtask layering`:

- `niobe-core` depends on nothing in the workspace.
- `niobe-ledger`, `niobe-config`, `niobe-store`, `niobe-tui` and each bridge depend on
  `niobe-core` only.
- `niobe-cli` may depend on everything.

A type cannot leak out of a bridge into the TUI if the TUI cannot name the bridge. Widen the table
only on purpose, and say why in the commit.

### 1.2 Navigate via the knowledge graph first

When the `code-review-graph` MCP tools are available, use them before Grep/Glob/Read:
`semantic_search_nodes` / `query_graph` to locate code, `get_impact_radius` and
`get_affected_flows` for blast radius before editing, `query_graph` with `tests_for` to check
coverage, and `detect_changes` / `get_review_context` when reviewing a diff. Fall back to file
search only for what the graph does not cover.

---

## 2. Product invariants (BINDING)

These hold for every change. Breaking one is a bug even when the feature ships green.

1. **Only the official `claude` and `codex` binaries touch subscription credentials.** Niobe never
   reads their token files and never sets their user agents. No token extraction, no header
   spoofing — this is the line the whole bridge-first design stands on. A repository's config
   is not where that line is crossed either: a profile it defines does not set an `env`, pass
   `args`, name a `settings` file, run an `auth_refresh` or say how the account is billed, the
   file does not choose the default profile, its `[permissions]` rules answer no prompt, its
   `titles = "model"`, `hand_commands = true`, `hand_decisions = true` and `suggestions = true` turn nothing on, and it does not replace a
   profile the user's file defines, until the operator has trusted that file's contents. Nor are
   the `claude` CLI's own settings a clone commits — `.claude/settings.json`,
   `.claude/settings.local.json`, `.mcp.json`, and the `.mcp.json` of every directory above the
   repository, whose hooks, servers, helpers and environment a
   `-p` CLI runs and sets without asking — loaded until the operator has trusted them as they
   stand, and never while a `.mcp.json` above the repository declares a server, which nothing
   trusts — but the home directory's own, one in a CLI's own directory, and a copy of what the
   repository's own `.mcp.json`, itself the clone's, holds, as a worktree checked out under its
   repository finds: the CLI starts on the profile's setting sources less `project` and `local`
   until then; and a CLI running on them applies no change to them, or to the user's settings,
   that a pull, a checkout or the agent makes mid-session, and is not started on them where it
   would run no hook to keep it off one (`niobe-cli/src/settings.rs`) — but where an
   administrator's settings it cannot read, an MDM profile's or an organisation's served over the
   network, turn hooks off, which the docs say. Nor does Niobe let a task in `.claude/scheduled_tasks.json`, or the loop prompt
   in `.claude/loop.md`, which the CLI reads whatever its setting sources, rereads while it runs
   and fires as turns nobody typed, fire unless the user's own config turns the CLI's scheduler
   on (`[claude] scheduled_tasks`), which a repository's file, trusted or not, cannot: every CLI
   starts with `CLAUDE_CODE_DISABLE_CRON=1` in its environment, over whatever the profile's `env`
   sets, but where that switch is on and the repository's settings, the schedule and the loop
   prompt among them, are trusted as they stand. The variable is all that holds the scheduler
   off, and the `env` of a settings file the CLI loads can set it back — the user's own, managed
   settings, a profile's `settings` or `--settings`, and the repository's own once trusted, whose
   `env` row the question shows, with the schedule and the loop prompt beside it wherever a
   settings file a repository hands the CLI names the variable, with any value, whatever the
   user's config says; wherever the scheduler runs, a task a pull brings in mid-session fires
   unasked, which the docs say.
2. **No telemetry.** Network calls go only to configured providers and the CLIs — and to GitHub
   through the official `gh` CLI, with its own sign-in, for the checked-out branch's pull
   requests on `github.com`, only where the user's own config turns `[changes] pull_requests`
   on, which a repository's file, trusted or not, cannot (`niobe-cli/src/pulls.rs`) — and to
   niobe's and Logos' own releases on GitHub, through the `niobe-update` script install.sh leaves
   beside niobe, never through a program the binary names, once a day as a shell opens unless the
   user's own config turns `[update] auto` off or `NIOBE_NO_UPDATE` is set, and on `niobe update`
   (`niobe-cli/src/update.rs`). `cargo xtask
   layering` checks names and text, not behaviour. It reads the tree of crates the product is
   built from — every workspace member's normal and build dependencies, with every feature on
   and on every target; dev-dependencies are not in it — and fails on a crate that exists to
   talk over the network (`NETWORK_CRATES` in `xtask/src/network.rs`), on a feature that gives an
   allowed crate a network module of safe functions (`NETWORK_FEATURES`: rustix's `net`), on any crate that is
   not a workspace member and not on `ALLOWED_CRATES` — a crate vendored beside the workspace
   and depended on by path included — and on a path crate outside the repository. It reads
   every Rust file git lists, tracked or untracked and not ignored, but `xtask`'s, and fails on
   a line that is not a `//` comment and names a CLI's credentials file (`.credentials.json`, a
   `".credentials` literal, `auth.json`) or a user agent (`user-agent`, `user_agent`), in any
   case; and, in a file under a `src/` directory or a `build.rs`, on one that opens or resolves
   a connection (`std::net`, `net` in a `std::{…}` group, `TcpStream`, `TcpListener`,
   `UdpSocket`, `ToSocketAddrs`), names the keychain (`Keychain`, `find-generic-password`,
   `find-internet-password`), or hands a network program (`curl`, `wget`, `nc`, `ssh`,
   `security` and the rest of `NETWORK_PROGRAMS`) to a `new(` as a literal — read as a path
   (`/usr/bin/curl`), in any case, as a raw string, and behind a launcher such as `env` that
   a later literal on the line gives it to. A line
   `ALLOWED_MARKS` names is passed over. A name built at run time, a program named through a
   variable, and a connection opened under a crate's `tests/` or by a dev-dependency all pass
   it, which is what review is for.
3. **The terminal is restored on every exit path**, including panics and SIGTERM. This is why the
   release profile keeps `panic = "unwind"`.
4. **Every cost number is traceable to a `usage` field, or it is labelled** "estimate" /
   "API-equivalent". A fabricated number is indistinguishable from a measured one, which is the
   whole product gone. An unknown model reads "unpriced", never a guess. Where there is no number,
   the screen shows an em dash, never a zero.
5. **Each optimization has an off switch and a measured savings figure.** An optimization nobody
   measured is a behaviour change sold as a feature.
6. **`niobe-tui` sees no backend-specific type** (§1.1).
7. **CI is green on macOS and Linux**: format, clippy, tests, layering, headers, the comment
   audit and the release binary size budget.

---

## 3. Rust coding standards

- **Edition and toolchain**: edition 2024, `rust-version` from the workspace manifest — the
  oldest compiler the workspace builds on, and CI builds it there. New
  dependencies go in `[workspace.dependencies]` and are inherited with `workspace = true`.
- **Naming**: `UpperCamelCase` for types and traits, `snake_case` for functions and variables,
  `SCREAMING_SNAKE_CASE` for constants. Test names are sentences that state the behaviour
  (`a_partly_reported_cost_reads_as_a_floor`), not `test_foo`.
- **Errors**: **never** `unwrap()` or `expect()` in library or binary code — propagate with `?`
  and a typed error, or handle the case. `expect` is allowed in tests, with a message that says
  why it cannot fail. Clippy enforces this (`unwrap_used`, `expect_used`).
- **Matching**: exhaustive `match` on domain enums (`Event`, `ToolOutcome`, `Backend`, …). Never
  `_` for a domain enum: a new variant must fail to compile everywhere it needs handling.
  A wildcard is acceptable only on foreign enums the code deliberately ignores most of.
- **No `unsafe`.** `unsafe_code` is denied workspace-wide. The exception is a call that must run
  in a child between fork and exec, where `CommandExt::pre_exec` is the only hook and nothing safe
  does it: `setsid` for a `!` command (`niobe-cli/src/commands.rs`), and `setsid` plus
  `TIOCSCTTY` for the pty test that gives the binary a controlling terminal. Each is one
  `#[allow(unsafe_code)]` function with a `SAFETY:` comment saying why the closure is
  async-signal-safe; add no other.
- **No stray output.** `println!`/`eprintln!` are linted; only `niobe-cli` and `xtask` write to
  the terminal directly. No `dbg!`, no `todo!` in committed code.
- **Arithmetic on counters** saturates (`saturating_add`); a token total must never wrap.
- **Separation of concerns**: `struct` for data, `trait` for behaviour, no god objects. State is
  derived by folding events, not mutated from the side. The TUI never touches the filesystem; the
  CLI reads the environment and hands the TUI plain data.
- **Public API**: every public item has a doc comment that says what it is for and any invariant a
  caller must keep. Prefer accessors over public fields on types with invariants.
- **Small functions, one level of abstraction.** Extract a named function rather than add a
  comment explaining a block.
- **Formatting**: `cargo fmt` is the style. Do not hand-align.

### 3.1 Comments

Comments explain *why* — the constraint, the invariant, the alternative that was rejected — not
*what* the next line does. Keep them true: an edit that invalidates a comment updates or deletes it
in the same change. No commented-out code. No section banners (`// ---- helpers ----`); split into
functions or modules instead. `cargo xtask audit` refuses a banner, and a `FIXME`, `HACK` or
`XXX`, which mark a gap without saying what is missing; a `TODO` is allowed where it does (§7.7).

### 3.2 The principles, and which skill to run

`PRINCIPLES.md` is the binding standard for every change: what the crate graph means for what may
cross a boundary, state as a fold, every figure measured or labelled or absent, SOLID read for a
terminal tool, clean code with its ceilings, hostile input and the terminal, the test traps that are
Niobe's own — each with a trigger, a check and a self-check — then the **change-risk tiers** (§8
there) that decide how much review a change earns, the **ownership matrix** (§9) that gives each
review axis one owner, the **severity rubric** (§10) every reviewer cites, and the **order of
work** (§13) every skill follows: make it work — one decision in one place, the data shape before
the logic, the failing test first, subtract before adding, the premise attacked when two fixes on
it fail — then make it right — root causes, behaviour over implementation, CRAP, duplication and
mutation figures on the changed code — then practise — a log of actions and reasons, a small
context, worktrees cleaned up, small commits that say how they were proven. Read the sections a
change touches before writing code; walk the self-checks before asking for review. Disagree with a
principle in the commit body, never by silent deviation.

The skills under `.claude/skills/` encode the workflow, and the agents under `.claude/agents/` the
reviewers. Pick the cheapest that fits — the panel is not the default:

- **`niobe-task`** — the default for a feature or a fix. One agent, no subagents: classifies the
  tier, implements with TDD, self-reviews through every lens, runs the gate, lands the work.
- **`niobe-panel-task`** — the same with the specialist panel, only for Major-tier work
  (`PRINCIPLES.md` §8.1) or when the panel is asked for by name.
- **`niobe-audit`** — a review-and-fix pass over an existing diff, crate or range with the panel,
  ending in a CTO verdict. `--report-only` reviews without fixing.
- **`niobe-scout`**, **`niobe-bolt`**, **`niobe-sentinel`** — one proven bug fixed at the root, one
  measured performance win, one hardening at a boundary; each stops and changes nothing when nothing
  qualifies.
- **`niobe-hilo`** — one highlight and one lowlight of the architecture, with evidence; read-only.
- The **`niobe-reviewer`** agent alone reviews a Standard-tier diff; **`niobe-test-runner`** runs
  the gate off the main context; **`niobe-explorer`** answers where something lives.

---

## 4. No internal planning references (BINDING)

**This repository is public. It must contain no trace of internal planning.** That means:

- **No planning identifiers**: milestone markers, task or phase numbers, ticket ids, priority
  labels, internal feature codes.
- **No references to private documents or tools**: planning pages, trackers, vision or research
  notes, design mocks, or any file that is not in this repository.
- **No roadmap language**: nothing that says *when* or *in which stage* something will be done.
  Code describes what it does today and, where it matters, what it does not do yet.
- **No deferral without context**: never mark a gap as unfinished without saying what is missing
  and why. "Not implemented yet: the bridge does not spawn the CLI" is fine; "comes later" is not.

**Where this applies**: code comments, doc comments, error messages, user-visible strings, test
names, snapshots, fixtures and their READMEs, manifests, CI config, and commit messages.

**Rule of thumb**: if a sentence would be confusing to someone without access to a private plan,
rewrite it to describe the implementation's actual behaviour, invariants or constraints.

`cargo xtask audit` mechanizes the part a sweep can: every whole-line comment in every Rust file git
would publish is refused for a section banner, for a milestone, a task or phase number, a ticket, a
priority label or a `§` that names no file in the tree, and for a `FIXME`, `HACK` or `XXX`. The rest
of the rule — strings, test names, fixtures, commits — is review's to read.

---

## 5. Copyright headers (BINDING)

Every file that can carry a comment starts with the SPDX header, followed by a blank line:

```rust
// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko
```

- Rust (`.rs`): `//` comments, before any `//!` doc comment or `#![…]` attribute.
- TOML, YAML, `.gitignore`: the same two lines with `#`.
- Shell scripts (`.sh`): the same two lines with `#`, directly under the `#!` line.
- Markdown: the two lines inside a leading `<!-- … -->` block.
- A skill or agent definition under `.claude/` (`*.md`): the same block directly under the YAML
  frontmatter, with a blank line between, because the tool that reads the definition takes the
  frontmatter from the file's first line.

Exempt, because the format has no comments or the bytes are compared exactly: `LICENSE`,
`CLAUDE.md`, `Cargo.lock`, `*.jsonl` fixtures, `tests/snapshots/*.txt` and `*.svg`, and recorded output
under `tests/fixtures/` as `*.txt` or `*.json`, and the published JSON Schemas under `schema/`.
Python (`.py`), which the bench suite's tasks are written in, carries the `#` lines.
The list lives in
`xtask/src/headers.rs`; a file type with neither a rule nor an exemption fails the check, so a new
kind of file forces a decision. Run `cargo xtask headers`.

The project is licensed under Apache-2.0 (`LICENSE`); `license = "Apache-2.0"` is inherited by
every crate from the workspace manifest.

---

## 6. Testing and verification (mandatory)

Testing is the only way to prove the work is correct. **Red-Green-Refactor is mandatory:**

1. **RED**: write a failing test; run it; confirm it fails for the right reason.
2. **GREEN**: the minimum code that makes it pass. No speculative generality.
3. **REFACTOR**: clean up names and extract functions, with the suite green.

Where tests live:

- **Unit tests** in a `#[cfg(test)] mod tests` at the bottom of the module they test.
- **Integration tests** in each crate's `tests/`:
  - `niobe-core/tests/replay.rs` folds the recorded log `tests/fixtures/claude-session.jsonl`. The
    expected numbers are derived from the fixture with `jq`, never from `SessionState`, so a bug in
    the fold cannot agree with itself. The `jq` program is in `tests/fixtures/README.md`; re-run it
    after replacing the fixture.
  - `niobe-tui/tests/shell.rs` draws the shell into a `TestBackend` and compares it with the
    pictures in `tests/snapshots/`. After an intentional layout change, regenerate with
    `UPDATE_SNAPSHOTS=1 cargo test -p niobe-tui --test shell` and **read the diff** of the
    snapshot files before accepting it. The session both draw is in `tests/common/mod.rs`.
  - `niobe-tui/tests/frame_budget.rs` times a 200×60 resize, a resize of a reply quoted thousands
    deep, a resize of a paragraph of thousands of links, a resize of linked images nested thousands deep, and the steady redraw of a long session of markdown replies, and a resize of a session that read 400 pictures, each as large as a thumbnail is kept, and of one that read as many sharp ones, drawn as placeholders, and of an image open in the Editor, filling its pane drawn either way, and a key typed into a full prompt under forty attached images and the tile of one being read, and the scene an empty session pane shows in every theme, played and resized to a new size each frame, against a 16 ms budget, and a
    frame of a 2,000-turn session in which nothing changed against 2 ms, and a reply streaming at
    its end, a fragment folded before each frame, in a built-in theme and in a user's whose scene
    is the largest flipbook a theme file holds, against 16 ms, and a long line typed or pasted into
    the composer: a paste as long as the composer holds against 50 ms, a key typed into it
    against 16 ms, and keys read together against a linear ratio — and thousands of sub-agents
    spawned live, each making a call, against a linear ratio — and the transcript's foot with fifty
    sub-agents running among two thousand of twenty calls each against 16 ms, and four of the
    operator's commands printing as they run, a fresh end of each folded in before each frame,
    against 16 ms — and a
    100,000-line file written from scratch, applied and drawn against 50 ms, and the question for a
    one-line write of four megabytes, and for a command carrying the 100,000 lines in a heredoc,
    drawn against 50 ms — and a question holding 24 MB in its tool's name, its reason, its target,
    an argument, a command or an edit, redrawn against 50 ms and laid out, cut and under Ctrl+T,
    against 250 ms — and a key in the
    history dialog over 20,000 remembered prompts, landed and drawn against 16 ms — and a
    megabyte prompt under the history dialog's cursor drawn against 16 ms — and a mebibyte memory
    file opened and paged in the Memory view against 16 ms — and the transcript of
    2,000 markdown replies exported to the clipboard, and a selection dragged across all of it
    copied, each against 16 ms — and a key typed into the transcript search over a 20 MB reply
    against 50 ms — and the Changes pane redrawn over a working tree of 50,000 new files against
    16 ms — and the Editor scrolling a 100,000-line file, the same with 10,000 of its parts marked
    by Logos scrolled and edited, a key typed into its search matching
    nowhere in it, and into its search of 100,000 lines of one character repeated, plain or
    ending in an accent, that hold all but the end of a long query, a key typed into such a file the session wrote whole, its tree of 50,000 files redrawn and paged,
    a list of them that gained or lost a file taken in, a working tree of as many changed files
    that moved taken in, a page of four-kilobyte lines of nothing but punctuation highlighted, a search of them answered with a thousand lines listed and walked, a key typed into quick open over
    them, and 2,000 calls at work over them with an event folded before each frame, shared among
    twenty sub-agents and among nearly as many as the calls, and with
    2,000 fragments of a reply folded before each, each against 16 ms — and the Logos view over
    the same 50,000 files, on a level of forty parts drawn and walked with the arrows, each part's
    facets taken in as it is chosen, on a level of forty components, each with its purpose in its
    box, walked the same way, and on a level of 2,000 parts Logos sent as a matrix, listed,
    each against 16 ms. It is a test binary of its own and its
    tests take turns on a lock, so that nothing shares their cores, and each asserts the median
    of 31 frames so that a frame the scheduler interrupted cannot fail it. The frames are timed
    only in an optimised build, `cargo test --release -p niobe-tui --test frame_budget`, because
    a debug build draws them at 10–18 ms, where the budget measures the machine's load rather
    than the drawing code; `cargo test --workspace` reports them ignored.
  - `niobe-store/tests/replay_budget.rs` times a stored session opened, loaded and folded again,
    asserting the fastest of 31 runs, since it waits on the disk too, and
    `niobe-cli/tests/replay_budget.rs` the fold `niobe replay` reports, asserting the median of 31.
    Each is against 50 ms, a binary of its own, and timed only in an optimised build
    (`cargo test --release -p niobe-store --test replay_budget`, and the same for `niobe-cli`):
    in the debug suite under other builds' load they took from 20 ms to over a second.
  - `niobe-core/tests/linear.rs` (§1) times each reader of a shell command and of its output on
    an input four times as long as another and holds the ratio under 8. It is a binary of its
    own and timed only in an optimised build, `cargo test --release -p niobe-core --test
    linear`, since a ratio taken in the debug suite measures the binaries built and run beside
    it; `cargo test --workspace` reports it ignored.
  - `niobe-tui/tests/lexers.rs` reads tens of thousands of seeded random lines in every language
    the highlighter knows, made of what its grammars open, close and escape things with and of
    characters of every width, and holds that none panics, each token falls on the line's
    character boundaries in order, and a highlighter picked up at a line from the state the line
    before left reads the rest as one that read from the top. `niobe-tui/tests/lexer_linear.rs`
    times every grammar over each such piece repeated to a quarter of the longest line it reads
    and to the whole, and holds the ratio under 8, as `linear.rs` does; a binary of its own,
    timed only in an optimised build, `cargo test --release -p niobe-tui --test lexer_linear`.
  - `niobe-core/tests/work.rs` reads shell commands and tool names that are easy to misread as
    the program that did the work and the kind of work it was.
  - `niobe-store/tests/store.rs` runs the session store against a real SQLite file, a restart
    being the store dropped and the file opened again; `tests/failures.rs` runs it with something
    else in the way — a second `niobe` writing the same file, a lock held past the timeout, a
    read-only file, a row that no longer decodes and a log cut off mid-line.
  - `niobe-tui/tests/escape.rs` hands every place the shell draws content a payload of control
    characters, escape sequences and direction marks, and checks that the bytes a real crossterm
    backend writes hold none of them; `tests/select.rs` drags and clicks on the shell as drawn,
    for the text a selection copies and the link a click opens.
  - `niobe-bridge-claude/tests/undecodable.rs` runs a `Session` against stand-in CLIs that write
    bytes that are not UTF-8, or close their output and keep running.
  - `niobe-cli/tests/cache_lifetime.rs` and `tests/owed.rs` price recorded and constructed usage
    against the bundled table, across the crates only the binary may name together: a cache
    write at the lifetime the CLI reported it with, and tokens no reported cost covers at the
    rate of each request rather than of their sum. The expected amounts are worked out by hand.
  - The other test binaries are described with their crates in §1.
  - `niobe-cli/tests/pty.rs` runs the binary on a pty the test owns and reads back what reached
    the terminal. It is where **terminal restoration** is proven, on a clean quit, a SIGTERM,
    SIGINT or SIGQUIT and a panic, and around a stop — a SIGTSTP or Ctrl+Z hands the terminal
    back and a SIGCONT takes it again and redraws; a unit test cannot, because the panic hook writes to the
    process's own standard output and the signal disposition belongs to the process. Watch it
    after touching `terminal.rs` or `run.rs`.

  - `niobe-bridge-claude/tests/conformance.rs` holds one test that asks the `claude` installed on
    this machine whether its release is one the recordings cover. It is ignored by `cargo test`,
    since the CLI updates itself; after it does, run
    `cargo test -p niobe-bridge-claude --test conformance -- --ignored`.

### 6.1 The gate

Run all of it, in this order, and report exact pass/fail counts — never infer success:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test --release -p niobe-core --test linear
cargo test --release -p niobe-tui --test frame_budget
cargo test --release -p niobe-tui --test lexer_linear
cargo test --release -p niobe-store --test replay_budget
cargo test --release -p niobe-cli --test replay_budget
cargo xtask layering
cargo xtask headers
cargo xtask audit
cargo xtask version --check
cargo xtask size
```

`cargo xtask ci` runs the same sequence with `fmt --check` and `RUSTFLAGS` denying warnings,
exactly as CI does, and lints `install.sh` with `shellcheck -s sh` where shellcheck is installed.
It runs a timed test binary a second time where the first run fails, as §9 says of a timing
test on a loaded machine, so only a budget missed twice fails the gate. `NIOBE_UNTIMED=1` skips the
timed tests and nothing else. CI sets it, because a hosted runner is a shared virtual machine
whose frame times move by tens of percent between runs of one commit; the budgets are kept by
this gate, run on the developer's machine before every push. CI pins its compiler
(`RUSTUP_TOOLCHAIN` in `.github/workflows/ci.yml`); run the gate under that toolchain before a
push, since a newer stable brings lints an older local compiler does not.

**Definition of done**: the gate is green, every acceptance criterion of the change has passed
RED-GREEN-REFACTOR, and the work is committed (§7.9). If a subagent reports a failure as
"pre-existing" or "out of scope", re-run that test yourself before trusting the verdict.

### 6.2 Root-cause-first debugging

The most expensive failure mode is a shallow fix: patch the first plausible symptom, the test goes
green, and the real mismatch surfaces a round later. Before editing a line to fix a bug:

1. **Reproduce it as a failing test first.** A bug you cannot reproduce is a bug you do not yet
   understand.
2. **Trace the full path** — bridge → event → session fold → app → draw — and find the exact
   `file:line` where behaviour first diverges from intent. Do not stop at the first place that
   looks wrong.
3. **State the root cause and the evidence** in one sentence before touching code. If more than
   one cause is plausible, disprove the losers.
4. **Fix at the correct layer**, then prove the repro passes and no sibling test went red. A fix
   that moves the symptom somewhere else is not done, and a guard that only hides the crash is
   not a fix.
5. **Attack the premise when two fixes fail.** Two fixes that share one premise and fail the same
   gate mean the premise is wrong: write it in one sentence, name the actors that hold the
   imbalance, remove the assignment, and only then fix again (`PRINCIPLES.md` §13.1).

---

## 7. Workflow

1. **Research first.** Find the closest existing pattern and the blast radius (§1.2) before
   writing code.
2. **Incremental changes.** One crate or one layer at a time, green before moving on. Split large
   refactors into chunks of at most ~5 files; build and test after each.
3. **No brute force.** Read the compiler or clippy error and fix the cause; do not `sed` until it
   compiles, and do not `#[allow]` a lint away without a comment saying why it is right.
4. **Bulk edits.** After any mechanical transform (`sed`, header insertion, mass rename), re-read
   the affected files and build, to confirm nothing was truncated and no string literal broke.
5. **Blast radius before flipping a default.** Enumerate every dependent test, snapshot and call
   site, and update them in the same change.
6. **Temporary files** go in a scratch directory outside the repository, never in the tree.
7. **Out-of-scope discoveries** are tracked outside the repository (§0.1), never as a paragraph in
   a commit message. A `TODO` comment at the code location is fine if it says what is missing and
   why, in plain words — never a tracker id (§4).
8. **Keep documentation true.** A change to a crate's behaviour updates its doc comments and any
   README that describes it.
9. **Land the work.** The last step of a task: gate green (§6.1), then stage **exactly the files
   you touched, by name** (never `git add -A` or `git add .`), then commit, then push when asked
   or when the maintainer-local instructions say so. **The version is not part of this commit**
   — releasing is its own commit, cut only when the maintainer says so (§8).
   - **Commit messages**: Conventional Commits (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`,
     `chore:`). The subject says what changed; the body explains *why* it is right rather than
     restating the diff, and how it was proven — the test that went red to green, the gate's
     counts. No planning identifiers (§4).
   - **Small, ordered commits.** A task that falls into separable units lands as one commit each,
     in an order where every commit builds and passes the gate on its own.
   - **Do not open pull requests** unless asked.
   - **`git stash` is forbidden.** Stashing a path with no changes creates no entry, so the next
     `git stash pop` pops whatever the maintainer had stashed. Copy files to a scratch directory
     if work must be set aside.
10. **Subagents never run git write commands.** A dispatched agent may run `git diff`,
    `git status` and `git log` — never `add`, `commit`, `push`, `stash`, `checkout`, `restore`,
    `reset` or `clean`. Say so explicitly in the dispatch prompt, and after every subagent
    completes check `git status --short` against the expected file set: a *shrinking* diff means
    work was wiped. Only the orchestrating agent commits.
11. **Make it work, then make it right, then practise** (`PRINCIPLES.md` §13). The phases are in
    that order for every change. Making it right includes the companion tools — crapper, dryer and
    mutator, checked out outside the repository and run with `--changed` from its root — where they
    are installed; their snapshots go to `.metrics/`, which git ignores, and they are not part of
    the gate. Practising ends the task: the log of what was done and why, worktrees and scratch
    cleaned up, the commits landed.

---

## 8. Versioning and releases (BINDING)

The workspace carries one version, in `[workspace.package]`; every crate inherits it and the
binary's `--version` prints it. A release is the tag `v<version>`, which builds the binaries and
publishes them. The tag has to equal the workspace version, so the two move in one commit and never
separately.

### 8.1 What a bump means

Semantic versioning, with the 0.x contract written down: while the major version is `0`, `0.MINOR`
is the compatibility unit — it is what cargo resolves on — so a breaking change moves the **minor**,
and the patch stays fixes only. Reaching `1.0` is a decision about the product; no commit log makes
it.

The commit type the author already chose decides the bump, so a release turns on the record instead
of on a judgement made from memory at the end of a session:

| Commits since the last tag                  | Bump  | `0.4.0` becomes |
| ------------------------------------------- | ----- | --------------- |
| any `feat:`, or any `!` / `BREAKING CHANGE:` | minor | `0.5.0`         |
| only `fix:` / `perf:`                        | patch | `0.4.1`         |
| only `docs:` `test:` `chore:` `refactor:`    | none  | no release      |

`cargo xtask version` reads that off the log and prints it, with the commit that forces it. It is
the answer, not a starting point to re-derive. A commit whose type understates what it did is a bug
in the commit message: say so plainly, and bump for what the change actually is.

### 8.2 An agent never versions on its own

1. **A feature or fix commit never touches the version.** The version sites are written only in a
   release commit, so two branches cannot conflict over `Cargo.toml` and no merge invents a
   version.
2. **Cutting a release is the maintainer's call.** An agent proposes. It does not tag, and it does
   not bump because the work felt significant.

### 8.3 When to ask, and what to ask

After landing work (§7.9) — gate green, committed — run `cargo xtask version`. Then:

- **It reports that nothing calls for a release**: say nothing, ask nothing. Docs, tests, chores
  and refactors accumulate quietly until something releasable joins them.
- **It reports a bump**: ask **once**, with the answer already drafted, so the maintainer is
  approving a release rather than being handed a question:
  - **the version** the command computed, and the commit that forces it;
  - **the release notes in full**, ready to use as written — what a user of this release can now
    do, or what stopped being wrong for them, in the project's own voice. Not the commit subjects
    pasted into a list, not a diffstat, and nothing from §4. Someone reading the release page has
    never seen this repository's history.

  The maintainer may take that version, raise it, or decline. **If they decline, do not ask again
  for the same commits** — not when the next commit lands on top of them, not later in the session.

Never ask mid-task, and never ask about work that is not committed yet.

### 8.4 Cutting one

Only once the maintainer has said yes, with the notes they approved.

**Logos is released first, at the same version.** `install.sh` installs `logos` of niobe's own
version beside every `niobe`, and the release workflow publishes no niobe whose Logos release is
not out. So every niobe release begins with Logos' release of that version, cut in its own
repository by its own §8 (`cargo xtask version <version>` there), even where nothing in Logos
changed, and waited for until its release page carries every archive. Then:

```sh
cargo xtask ci                        # the gate, first and whole (§6.1)
cargo xtask version <patch|minor|major|X.Y.Z>
git add Cargo.toml Cargo.lock         # a release commit carries nothing else
git commit -m "chore: release <version>"
git tag -a v<version> -F <notes-file> # annotated: its message is the release notes
git push --atomic origin HEAD v<version>  # all or nothing: a refused branch publishes no tag
```

`cargo xtask version <bump>` moves all eight sites — `[workspace.package]` and the seven `niobe-*`
path dependencies — and refreshes `Cargo.lock`. Do it by hand and the sites drift; `cargo xtask
version --check` is in the gate for exactly that. It refuses a dirty tree, a version that does not
come after the current one, a bump smaller than the commits call for, and a tag that already
exists.

The notes file goes in a scratch directory, never in the tree (§7.6). The tag must be annotated
(`-a`): a lightweight tag has no message of its own, and the release would fall back to a generated
list of commit subjects.

**There is no changelog file.** The tag's message and the release page are the record, written once,
at the moment the maintainer approves them.

---

## 9. Common roadblocks

- **Snapshot test fails after a UI change**: expected. Regenerate (§6), read the snapshot diff,
  and accept it only if the new frame is right.
- **A test hangs in a pipe**: something asked the terminal for its cursor position and is waiting
  for a reply that never comes. `run.rs` avoids `Terminal::clear` for this reason.
- **Raw mode leaks into the test harness**: raw mode belongs to the process's controlling
  terminal, not to a writer. Tests use `TerminalGuard::enter_screen_only`, never `enter`.
- **Release binary over budget**: check what a new dependency pulls in with
  `cargo tree -p niobe-cli -e normal` before tuning the profile.
- **Timing tests flake**: the fold's replay budget is generous for debug builds, and the frame
  and stored-replay budgets are timed in an optimised build only, because a debug build lands
  within noise of them; a test that waits on a process gives it a ceiling set by a loaded
  machine, not by the code, since starting `sh` takes seconds there; a failure
  on a loaded machine should be re-run once before being treated as a regression, then
  investigated. A timing test that shares a binary with tests that draw or replay is timing them
  too: give it a binary of its own, as `frame_budget.rs` has.
