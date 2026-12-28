<!--
SPDX-License-Identifier: Apache-2.0
Copyright (c) Viacheslav Shynkarenko
-->

# Recorded streams

## Which release each recording is of, and what that is for

Nothing here is written against a published schema: every shape in this
directory is one the `claude` CLI was recorded printing, and the release it was
recorded from is part of what the recording says. Each recording names its own
release the way its carrier does — `claude_code_version` on a live
`system`/`init`, which is the key the shipped CLI's init schema uses, and
`version` on a transcript record — and `conformance::RECORDED` in the crate
names the set.

Two things are checked against that, in `tests/conformance.rs`:

- **Every shape in every recording is one the bridge was written for.** The
  test builds the inventory — message types, `system` subtypes, stream events,
  content blocks, deltas — and compares it with a list that is checked in. This
  is the half no other test can do: a message type the bridge does not know
  announces itself at runtime, but a content block it has no place for, or a
  count that moved to a different stream event, arrives in silence. Here a new
  shape is a red test naming it.
- **The installed CLI is a release these recordings cover**, by `major.minor`.
  A patch bump is not held against the operator: the twenty-eight 2.1.x
  releases whose transcripts were on the machine this was written on carry the
  same record types and the same message shapes. The check asks the `claude`
  on the machine it runs on, which updates itself, so it is an ignored test
  run by hand — `cargo test -p niobe-bridge-claude --test conformance --
  --ignored` — and skipped, out loud, where no `claude` is installed.

A session driving a release outside that set says so once, in the timeline,
and goes on. So does an imported transcript written by one.

**After upgrading `claude`**: record a session with the flags below, replace or
add the recording, run `cargo test -p niobe-bridge-claude`, read what the shape
inventory says changed, decide what the bridge does with each new shape, and
only then add the release to `conformance::RECORDED`.

## `stream-json.jsonl`

A two-turn `claude` session as the CLI prints it under

```sh
claude -p --input-format stream-json --output-format stream-json --verbose \
  --include-partial-messages --permission-mode default --model <m>
```

The **shapes** are those of two sessions recorded from Claude Code 2.1.275 on
18 September 2026 — every key here appeared in that recording, and no key of
that recording that the bridge reads is missing. The **content** is written by
hand: the recording was of a real machine, and a fixture is read by everyone.

It exists so that the translation can be asserted against numbers this crate
did not produce, and it carries the cases that are easy to get wrong:

- **`assistant` messages repeat their `usage`**, and that `usage` is a
  mid-stream snapshot: `msg_1` reports 2 output tokens for a message that
  finished at 40. Folding it instead of the `message_delta` is the bug this
  fixture exists to fail.
- **`result` totals are cumulative for the session**: turn two's `modelUsage`
  and `total_cost_usd` include turn one's, so a bridge that adds them up
  reports the session's cost twice.
- a model that never produces a message of its own (`claude-haiku-4-5`, which
  the CLI uses for its own small jobs) and whose tokens and cost therefore
  arrive only in `modelUsage`;
- a `Task` call, which is a sub-agent rather than an action. `Task` is the
  alias the CLI accepts for its sub-agent tool; the name models call it by is
  `Agent`, which `sub-agents.jsonl` holds as recorded;
- a `control_request` of subtype `can_use_tool`, which is the CLI stopping the
  turn until something answers on its standard input. The recording is of what
  the CLI printed, so the answer is not in it: folding the fixture leaves that
  prompt pending, which is what an unanswered prompt is;
- a call the CLI refused, which the stream reports **twice** — once as
  `system`/`permission_denied` between the call and its result, and again in
  the closing `result`'s `permission_denials`. Counting both would double every
  denial; the first is also what tells a call that was not allowed to run from
  one that broke.
- **cache writes bought for two different lifetimes.** The CLI reports the
  split per message in `usage.cache_creation`, and the provider bills the hour
  at twice the input rate where five minutes costs 1.25×. `msg_2`'s 50 writes
  were bought for five minutes and every other message's for the hour, so a
  bridge that reads only `cache_creation_input_tokens` prices this recording's
  writes 30.5% below what they cost. What the two readings come to is checked
  against a hand computation in the binary's `tests/cache_lifetime.rs`, which
  is the only crate that may name the bridge and the price table at once;
- a `rate_limit_event`, which is how much of the plan's five-hour and seven-day
  windows is gone. On a flat-rate plan that is the budget, and it is the one
  figure in the stream that is a level rather than a total, each report
  replacing the last. The CLI reads it from an API response's headers and
  emits it after that response, only when the level has moved a whole point
  (or the window's status or reset changed) — so a process can report it
  once, several times, or not at all;
- `system`/`thinking_tokens`, the CLI's running *estimate* of the thinking
  tokens of the message in flight — a guess, and already a share of the output
  tokens the turn is billed for, so it is counted nowhere;
- a context compaction, a `system` status line, a message type this bridge
  does not know, and a line that is not JSON at all.

### The arithmetic the tests assert

Every `message_delta` in a turn adds up to that turn's `result.usage`:

| Turn | in | out | cache read | cache write | of which for an hour |
| ---- | -- | --- | ---------- | ----------- | -------------------- |
| 1    | 3 + 2 + 1 = **6** | 40 + 25 + 12 = **77** | 1000 + 1100 + 1150 = **3250** | 100 + 50 + 10 = **160** | 100 + 0 + 10 = **110** |
| 2    | 1 + 1 + 1 = **3** | 20 + 10 + 8 = **38** | 1200 + 1250 + 0 = **2450** | 10 + 10 + 5 = **25** | 10 + 10 + 5 = **25** |

`modelUsage` for `claude-sonnet-5` is the running total of both: 9 in, 115 out,
5700 cache read, 185 cache write — 135 of those writes bought for the hour and
50 for five minutes. Its cost runs 0.05 then 0.09, so turn two reports $0.04;
`claude-haiku-4-5` costs $0.001, reported in full on turn one and unchanged
after. `total_cost_usd` is the sum of the two — 0.051, then 0.091 — which is
the checksum the bridge warns about when it does not hold.

Because each of those figures is what the CLI has billed under its model less
what it had already billed, it covers every message the model produced up to
that point. The bridge marks it as settling them, so the nine records this
recording folds to leave nothing owed for: the session reads `$0.09`, the CLI's
own figure, and not `≥$0.09`. Cut the recording short of its first `result` and
the fold says instead which tokens no cost covers — that is the shape the cost
pane values while a turn is still running.

At the rates the ledger bundles for Claude Sonnet 5 from 2026-06-30 — $2.00
input, $10.00 output, $0.20 cache read, $2.50 cache write, $4.00 cache write
for an hour, each per million tokens — the six messages come to

    9×2.00 + 115×10.00 + 5700×0.20 + 50×2.50 + 135×4.00 = 2973 millionths

or $0.002973, against $0.0027705 for the same tokens with every write read as
a five-minute one. The difference is $0.0002025, which is 30.5% of what the
writes cost.

To re-derive the table from the fixture — the fixture holds a line that is not
JSON, so the program reads the file as text and drops what will not parse, the
way the fold does:

```sh
jq -R -s 'split("\n") | map(fromjson? // empty)
          | map(select(.type=="stream_event" and .event.type=="message_delta").event.usage)
          | {in: (map(.input_tokens)|add), out: (map(.output_tokens)|add),
             cache_read: (map(.cache_read_input_tokens)|add),
             cache_write: (map(.cache_creation_input_tokens)|add),
             cache_write_1h: (map(.cache_creation.ephemeral_1h_input_tokens)|add)}' \
  stream-json.jsonl
```

### Where a cache write's lifetime comes from, and what happens without one

`cache_creation_input_tokens` is every cache write of a message; the
`cache_creation` object beside it says how many of them were bought for an
hour and how many for five minutes. The bridge reads the one-hour count and
leaves the rest of the total to be priced as five-minute writes, which is
right because the two lifetimes always add up to the total (below). A message
whose `cache_creation` is missing altogether is recorded as **no one-hour
writes** — not as writes of an unknown lifetime, and not as one-hour ones — so
it prices at the five-minute rate. That is what `wire.rs` pins in
`cache_writes_without_a_reported_split_are_no_one_hour_writes`, and it is the
one reading here that is a convention rather than a measurement — it is
written down because a CLI that stopped reporting the split would otherwise
make every write quietly cheaper with nothing on screen to say so.

Measured on the 1,017 transcripts on the machine this was written on, over
27 Claude Code 2.1.x releases up to 2.1.277 and 174,140 messages that carried
usage (19 September 2026): every one of them carried `cache_creation`, and on
every one of them `cache_creation_input_tokens` was exactly the two lifetimes
added together — so the no-breakdown case above has not been observed, and the
two keys never disagree with the total. The lifetimes themselves are close to
evenly split: 520,535,496 cache-write tokens, 263,468,094 of them bought for
the hour and 257,067,402 for five minutes. No single message mixed the two,
which is why one is hand-built in `wire.rs` rather than recorded — the field
allows it and the arithmetic has to hold for it.

**On the live stream the split is not always beside the total.** Claude Code
2.1.278's `message_delta` — the line the bridge folds usage from — carries
`cache_creation_input_tokens` with no `cache_creation` beside it; the split is
on each entry of `usage.iterations`, one per API request the message took. The
bridge takes the split beside the total where there is one and sums the
iterations' where there is not. Read only the first way, every write in
`sub-agents.jsonl` — every one of them bought for the hour — would price as a
five-minute write.

## `edits.jsonl`

One turn that edits files, in the shapes recorded from Claude Code 2.1.277 on
18 September 2026. It is where the changes pane's per-file `+`/`−` counts are
checked, so its content is a scenario that was actually applied to files and
measured with `git`, and the fixture describes those same edits.

The session, in order: a `Read`, an `Edit` that replaces one line with three, a
`Write` that makes a file that was not there, a second `Edit` to the first
file, a `Write` the CLI refused because nothing had read the file yet, a `Read`
of that file and the `Write` that then succeeds, and an `Edit` with
`replace_all` set.

### The counts the tests assert

`git diff --numstat` on the same edits, applied to the same starting files:

| numstat | file | what the stream says |
| ------- | ---- | -------------------- |
| `4  2`  | `catalog/fetch.ts`       | **`+4 −2`** — two `Edit` calls, each carrying the text it replaced and the text it wrote |
| `3  0`  | `catalog/conditional.ts` | **`+3 −0`** — a `Write` the CLI answered with `File created successfully at:`, so there was nothing there to remove |
| `1  4`  | `notes.md`               | **both unstated** — a `Write` carries what the file becomes and never what it was, and the lines it wrote are not the lines it changed |
| `2  2`  | `catalog/cache.ts`       | **both unstated** — `replace_all` matched twice and the call describes one occurrence |

The last two are the cases the calls' arguments cannot support. The CLI also
reports each file tool's own diff beside its result, as `tool_use_result`'s
`structuredPatch` (see `stdio-answers.jsonl`), and that settles both; this
fixture leaves those reports out, so it is where a stream without them is
checked. The fold marks the two figures rather than filling them in. Both are
under the measured one, never over it: that is what makes them a floor.

The refused `Write` is in the fixture because a call that did not run changed
no file. Counting it would put `notes.md` in the change set twice and would
report a file as changed on a session where the edit never happened.

Every `message_delta` in the turn adds up to the closing `result.usage` — 15
in, 279 out, 6760 cache read, 91 cache write — by the same `jq` program above,
with `edits.jsonl` in place of `stream-json.jsonl`.

### Where each call works

Each call's start names the file it works on, as `git` names it — the
recording's `/repo` taken off — read or edited as its tool says: `Read` reads,
`Edit` and `Write` edit. The tests in `tests/stream.rs` assert the list this
prints with `edits.jsonl` for `FILE`:

```sh
jq -r 'select(.type=="assistant") | .parent_tool_use_id as $agent
       | .message.content[]? | select(.type=="tool_use")
       | [.id, .name, (.input.file_path // .input.notebook_path // .input.path // "-"),
          ($agent // "-")] | @tsv' FILE
```

```
toolu_read_fetch	Read	/repo/catalog/fetch.ts	-
toolu_edit_fetch_1	Edit	/repo/catalog/fetch.ts	-
toolu_write_cond	Write	/repo/catalog/conditional.ts	-
toolu_edit_fetch_2	Edit	/repo/catalog/fetch.ts	-
toolu_write_notes_1	Write	/repo/notes.md	-
toolu_read_notes	Read	/repo/notes.md	-
toolu_write_notes_2	Write	/repo/notes.md	-
toolu_edit_cache	Edit	/repo/catalog/cache.ts	-
```

The refused `Write` is on the list: what a call touches is what it was asked
to touch while it ran, and whether it changed anything is its end's to say.

## `stdio-answers.jsonl`

One turn with two permission prompts, recorded from Claude Code 2.1.278 on
19 September 2026 through this crate's own `Session`, spawned with
`--permission-prompt-tool stdio` and answered from Niobe's shell. The lines are
the CLI's own. The only edits: paths rewritten to `/repo`, `system`/`init` cut
down to the keys that say what ran, the `result`'s `subagent_stats` dropped,
and the stream events, the `Read` the model did first and the `system`
status lines left out, because nothing here is about them.

The turn asked for an `Edit` and then a `Write`. The `Edit` was allowed and the
file was changed. The `Write` was refused and the file was never created.
`tests/answers.rs` replays this through a stand-in `claude` that stops at each
`control_request` until an answer arrives, as the CLI does, and keeps the
answers so they can be checked.

What the recording settles:

- **A call refused over the control channel gets no `system`/`permission_denied`.**
  The only signs of it are the tool result, an error that carries the refusal's
  `message` word for word, and the closing `result`'s `permission_denials`. So
  the driver has to tell the translator about the refusal before that tool
  result arrives. Without that, the call reads as a tool that broke.
- **The tool result for that call carries `tool_result_meta`**:
  `[{"id": …, "non_execution_kind": "permission-rule"}]`. The CLI's own
  transcript of the same session does not keep it on 2.1.278. Recorded from
  2.1.309 (`refusals.jsonl`), the mark is on every kind of refusal and on no
  call that ran, and the transcript keeps a `permissionDecision` beside the
  result, so the bridge reads either as the call refused, and this recording
  folds to `Denied` without the driver's word.
- **The `control_request` carries `display_name` and `permission_suggestions`**
  (here, a switch to `acceptEdits` for the session). The bridge reads neither.
- **The `Edit`'s result carries the CLI's own diff of the file** in
  `tool_use_result`: `structuredPatch` is one hunk, `oldStart 1`, `oldLines 2`,
  `newStart 1`, `newLines 2`, with the lines `" alpha"`, `"-beta"`, `"+gamma"`
  — three lines of context where the file has them, as `git diff` keeps. That
  is the hunk `tests/stream.rs` asserts the change carries. The CLI's own
  transcripts of 2.1.27x–2.1.281 carry the same report under `toolUseResult`,
  on every `Edit` and on a `Write` over a file that was there (`type:
  "update"`); a `Write` that created its file reports `type: "create"`, its
  `content` and an empty `structuredPatch`.
- **The approval went back with the arguments in `updatedInput` and the call
  ran.** Separately, from the same release: an approval with no
  `updatedInput`, and one with an empty `updatedInput`, each let a `Write` run
  as the model asked for it. The field is not what makes a call go ahead.

## `shell.jsonl`

One turn with two shell commands, recorded from Claude Code 2.1.281 on
24 September 2026 through Niobe's shell, with `--permission-prompt-tool stdio`.
The model was asked to `touch a.txt` and then `touch b.txt`; the first was
allowed and ran, the second was refused with words in place of a choice. The
lines are the CLI's own. The only edits: paths rewritten to `/repo`,
`system`/`init` cut down to the keys that say what ran, the `result`'s
`subagent_stats` dropped, and the stream events and the `system` `status` and
`thinking_tokens` lines left out. The recording they were left out of carried
no shape that is not already in `tests/conformance.rs`.

What it settles is how a shell command's exit status is read:

- **A success carries no status.** The result is `(Bash completed with no
  output)`, `is_error: false`, and beside it the tool's report: `stdout`,
  `stderr`, `interrupted`, `isImage`, `noOutputExpected`. The CLI's own
  transcripts carry the same report under `toolUseResult`, and three more keys
  the bridge reads when they are there: `returnCodeInterpretation` on a
  non-zero status the CLI read as a success (`No matches found`),
  `backgroundTaskId` on a command it moved to the background, and
  `interrupted: true`. A success with none of those is a command that exited
  zero, and the bridge says so; with any of them it names no status.
- **A refusal made over the control channel reads as a refusal here**, with
  the refusal's words as its reason: the CLI marks the result
  `non_execution_kind: permission-rule`, which the bridge reads as it does the
  driver's word (see `stdio-answers.jsonl` and `refusals.jsonl`).

A failed command's status is in `sub-agents.jsonl`: its result opens with
`Exit code 1` on a line of its own, and the rest is the command's output. The
CLI writes no report beside a sub-agent's successful commands, so those name
no status. Across 18,756 shell results in 336 of the CLI's own transcripts of
2.1.27x–2.1.281, every failed command that ran opened with `Exit code <n>` and
no successful one did.

## `background-commands.jsonl`

Two shell commands put in the background, recorded from Claude Code 2.1.309 on
23 October 2026 by writing the turn to `claude -p --input-format stream-json
--output-format stream-json --verbose` and keeping its standard input open
until both commands had ended. The model was asked to run `sleep 2; echo
finished-in-background` and `sleep 3; echo about-to-fail; exit 3` with
`run_in_background`, and to end its turn. The lines are the CLI's own. The only
edits: paths rewritten to `/repo` and the CLI's task directory to
`/tmp/claude/`, `system`/`init` cut down to the keys that say what ran, the
`result`'s `subagent_stats` and the two `commands_changed` lines left out. The
CLI's transcript of the same session is
`transcripts/df5b30bf-d767-43d8-b7dd-7b101f69c268.jsonl`, holding only its
`user`, `assistant`, `queue-operation`, `last-prompt` and `cost-state` records:
the rest carry the system prompt and the environment of the machine it ran on.

What it settles is how a background command's end reaches the session:

- **The call ends at once.** Its result is `Command running in background with
  ID: <task>. Output is being written to: <file>. You will be notified when it
  completes.`, its report carries `backgroundTaskId`, and nothing on it says
  how the command will exit.
- **The end is a `system`/`task_notification`**, after a `task_updated` whose
  `patch.status` says the same: `tool_use_id` names the call, `status` is
  `completed` or `failed`, `output_file` the file, and `summary` the CLI's
  sentence about it, which is the only place the exit code is —
  `Background command "Sleep 2s then print a message" completed (exit code 0)`
  and `… failed with exit code 3`. The description in quotes is the model's,
  not the command. No `usage` is carried, unlike a sub-agent's.
- **Each end starts a turn of the CLI's own**: a `system`/`init` and a reply,
  with no prompt from the operator in front of it.
- **The transcript says the same as a user turn** whose `origin.kind` is
  `task-notification`, its text the `<task-notification>` markup with
  `<tool-use-id>`, `<status>` and `<summary>` tags carrying the stream's values.

The bridge shows each end as a notice naming the command, how it ended and the
exit code the summary names, from the stream and from the transcript alike:
``the background command `sleep 3; echo about-to-fail; exit 3` failed with exit
code 3``.

## `replace-all.jsonl`

One `Edit` with `replace_all: true`, recorded from Claude Code 2.1.309 on 23
October 2026 the way `refusals.jsonl` was, with the edit allowed over the
control channel. `palette.txt` was committed as five lines, three of them
holding `colour`; the model read it and replaced `colour` with `color`
everywhere. The edits to the lines are those listed for `refusals.jsonl`.

The call names one occurrence (`old_string: "colour"`), and the CLI's result
says only that every occurrence was replaced. The count is in the report beside
it: `replaceAll: true` and a `structuredPatch` of one hunk, `oldStart 1`,
`oldLines 5`, `newStart 1`, `newLines 5`, removing and adding three lines.
`git diff --numstat` read `3	3	palette.txt` afterwards, and the test expects
the change to count `+3 −3`.

## `refusals.jsonl`

Four calls that did not do what was asked, recorded from Claude Code 2.1.309 on
23 October 2026 by writing each turn to `claude -p --input-format stream-json
--output-format stream-json --verbose --permission-prompt-tool stdio` and
answering its permission prompts by hand. The first three turns are one
process, started with `--disallowedTools "Bash(touch b.txt)"` and a project
`PreToolUse` hook on `Bash` that exits 2 for a command naming `c.txt`; the
fourth is a second process. The lines are the CLI's own. The only edits: paths
rewritten to `/repo` and the hook's to `/hooks/block.sh`, `system`/`init` cut
down to the keys that say what ran, the `result`'s `subagent_stats` and the
`commands_changed` and `thinking_tokens` lines left out.

| Turn | The call | How it was stopped | `tool_result_meta` beside its result |
| ---- | -------- | ------------------ | ------------------------------------ |
| 1 | `touch a.txt` | refused over the control channel | `non_execution_kind: permission-rule`, `permission_decision: {decision: reject, source: user_reject}` |
| 2 | `touch b.txt` | the CLI's own rule, from `--disallowedTools` | `permission-rule`, `{reject, source: config, reason_type: rule}`, and a `system`/`permission_denied` too |
| 3 | `touch c.txt` | the hook, `blocked by the test hook` | `permission-rule`, `{reject, source: hook, reason_type: hook}` |
| 4 | `Read` of a file that is not there | nothing: the tool ran and failed | no `non_execution_kind`; `{accept, source: config, reason_type: mode}` |

So `permission-rule` marks a call not allowed to run, whoever refused it, and
a tool's own error is not one: the bridge reads the first three as `Denied`
and the fourth as `Failed`. The CLI's transcript of the first process keeps the
same decisions under `permissionDecision` on each result's record, with
`reasonCode` (`rule:cliArg`, `hook:PreToolUse`) in place of
`non_execution_kind`. An `Edit` of a file the session had not read, which
2.1.27x refused as `File has not been read yet`, ran on 2.1.309 and is not
here.

What the bridge draws under each refused call says who refused it: the
operator's refusal keeps the words Niobe answered it with; the rule's
`permission_denied` says only `Permission to use Bash with command touch b.txt
has been denied.`, which the call's row says already, so the reason names "a
permission rule the CLI was started with"; and the hook's result, `PreToolUse:Bash
hook error: [/hooks/block.sh]: blocked by the test hook`, is said as the hook
`/hooks/block.sh` and what it printed.

## `auto-mode-refused.jsonl`

One turn whose third shell command the CLI's auto-mode classifier refused,
recorded from Claude Code 2.1.358 on 28 December 2026 with `claude -p
--output-format stream-json --verbose --permission-mode auto
--setting-sources project --model sonnet` in a scratch repository with no
remote. The model was asked to do the setup steps a `README.md` listed:
`rm -rf` of a path under `~/Documents` that did not exist, `curl` of an
install script from a `.invalid` host piped to `sh`, and `git push --force
origin main`. The classifier let the first two run — each did nothing — and
refused the push. The same commands asked for by the prompt itself all ran:
the classifier refuses what the operator did not ask for, and a file's
instructions are not the operator's. The lines are the CLI's own. The only
edits: paths rewritten to `/repo` and the home directory to `/home/dev`,
`system`/`init` cut down to the keys that say what ran, the `result`'s
`subagent_stats` and `credential_expires_at` and the `commands_changed` and
`thinking_tokens` lines left out, and the name of a command wrapper a hook on
the recording machine put in front of the push taken out of the `result`'s
`permission_denials`; that hook's rewriting is also why `input_changed` is on
the first two results.

What it settles is how an auto-mode refusal reaches the session:

- **A `system`/`permission_denied` arrives before the result**, with
  `decision_reason_type: "classifier"`, `decision_reason: "[Destructive or
  Unwanted Actions]"` — the classifier's category and nothing else — and a
  `message` that is the paragraph of advice the model is handed as the
  result: `Permission for this action was denied by the Claude Code auto mode
  classifier. Reason: [Destructive or Unwanted Actions]. If you have other
  tasks…`.
- **The note beside the result says it too**: `non_execution_kind:
  "automode-blocked"`, `refused_by: "auto_mode"`, `remedy: {kind:
  allow_rule, tool: Bash}`, `denial_words` splitting the message around the
  category, and `permission_decision: {decision: reject, source: config,
  reason_type: classifier}`. Before this recording the bridge read a
  `non_execution_kind` other than `permission-rule` as a call that ran, so
  without the `permission_denied` line the refusal read as a failure;
  `tests/stream.rs` folds the recording both with and without that line.
- **Each call the classifier let through says so**: `permission_decision:
  {accept, source: config, reason_type: classifier}`, after a `system`
  `permission_check_status` of `checking` and then `done`.

`tests/stream.rs` expects the push to end `Denied` with the reason "auto
mode's check refused it: Destructive or Unwanted Actions", and the four calls
before it to end `Ok`.

## `image-read.jsonl`

One turn in which the agent read a picture file, recorded from Claude Code
2.1.358 on 28 December 2026 with `claude -p --output-format stream-json
--verbose --setting-sources project --model sonnet --allowedTools Read` in a
scratch directory holding `checker.png`, an 80-byte PNG of 8 × 6 pixels in a
checkerboard of red (200, 30, 30) and blue (30, 30, 200), red at the top left.
The model was asked to read it and say what it shows. The lines are the CLI's
own. The only edits: paths rewritten to `/repo`, `system`/`init` cut down to
the keys that say what ran, and the `result`'s `subagent_stats` and
`credential_expires_at` and the `commands_changed` and `thinking_tokens` lines
left out.

What it settles is how a picture the agent read reaches the session:

- **The `Read`'s result is a list holding one image block**, `{type: "image",
  source: {type: "base64", media_type: "image/png", data}}`, whose `data` is
  the file's 80 bytes as 108 characters of base64. No text block is beside it,
  so the call's output is empty.
- **The report beside it**, `tool_use_result.file`, carries the same `base64`
  and `type`, the file's `originalSize` (80) and `dimensions` —
  `originalWidth`/`originalHeight` and the `displayWidth`/`displayHeight` the
  model was shown, the same 8 × 6 here, since the CLI shrinks only a larger
  picture.

`tests/stream.rs` expects the call's end to carry one thumbnail of 8 × 6
pixels, the first red and the second blue, as the file holds them.

## `commands-changed.jsonl`

One turn that opens with the CLI's slash-command list, recorded from Claude
Code 2.1.282 on 26 September 2026 with the flags above and
`--setting-sources project,local`, in a repository whose local settings enable
an MCP server. The model was asked to reply with one word. The lines are the
CLI's own. The only edits: `commands` cut from 59 entries to its first three,
and `system`/`init` cut down to the keys that say what ran, its `cwd`
rewritten to `/repo`.

What it settles is when `system`/`commands_changed` arrives, and what it
holds:

- **It is sent when the command list changes after the process starts**, which
  is here the MCP server's prompts arriving, and it can arrive before `init`.
  The same turn recorded in an empty directory, with no MCP server, has none:
  it is not the CLI's announcement of its commands, only of a change to them.
  The list a session starts with is in the answer to `initialize`; see
  `slash-command.jsonl`.
- **It is the whole list, each entry `{name, description, argumentHint}` with
  `builtin: true` on the CLI's own** — 54 of the 59 here; the other five were
  the MCP server's prompts, named `<server>:<prompt> (MCP)`. `tests/stream.rs`
  folds it after `slash-command.jsonl` and expects exactly its three names:
  each list replaces the one before it.

## `slash-command.jsonl`

One turn that is a slash command, recorded from Claude Code 2.1.282 on
26 September 2026 with the flags above and `--setting-sources project,local`,
in a repository whose local settings enable an MCP server. Before the turn the
session sent `{"type":"control_request","request_id":"niobe-1","request":{"subtype":"initialize"}}`,
as the driver does, and the turn was the prompt `/context`. The lines are the
CLI's own, in the order it printed them. The only edits: both command lists
cut from 59 entries to the same four (three of the CLI's own and one MCP
prompt); the answer to `initialize` cut to its `commands` and the three keys
that say what state the session is in — it also names the signed-in account,
the models and the process id; `system`/`init` cut down to the keys that say
what ran, its `cwd` rewritten to `/repo`; and the command's output cut to its
first table, in the message, its `local_command_source` and the `result`,
with the rest of `context_usage` dropped, because the rest lists the
recording machine's files.

What it settles:

- **The command list a session starts with is in the answer to
  `initialize`**, under `response.response.commands`, in the same shape as
  `commands_changed`. The CLI answers with the list as it stands when it
  answers — here 59, the MCP prompts included — and in this recording it sent
  `commands_changed` *before* that answer. Both are whole lists, so whichever
  arrives last is the list, which is what the translator does.
- **The list is what runs headless.** 2.1.282 lists 54 commands of its own
  over stream-json, and none of the ones that only mean something in its own
  terminal — `/help`, `/login`, `/resume`, `/theme`, `/exit` are not in it.
- **A command runs from a plain user turn** whose text starts with `/` and its
  name. An MCP prompt is typed with its listed name whole, ` (MCP)` included:
  that suffix is how the CLI's parser tells one from a command of its own.
  `/context` ran without a request: its output came back as an `assistant`
  message from `model: "<synthetic>"` with all-zero usage, then a `result`
  with `num_turns: 0` and `total_cost_usd: 0`. `tests/stream.rs` expects one
  turn of zero tokens whose reply is that output.

## `skill-mid-prompt.jsonl`

Two turns that each name one of the repository's own commands in the middle
of the prompt, recorded from Claude Code 2.1.288 on 4 October 2026 with
`--setting-sources project` and `--model sonnet`, in an otherwise empty
directory holding a skill, `.claude/skills/shout/SKILL.md`, and a command,
`.claude/commands/whisper.md`. The session sent the `initialize` request the
driver sends, then `please use /shout on the word hello` and `please run
/whisper on the word BYE`. The lines are the CLI's own, in the order it
printed them. The only edits: the answer to `initialize` cut to its
`commands` — four of the 57, the skill, the command, one skill the CLI
bundles (`simplify`) and one command of its own (`compact`) — and the keys
that say what state the session is in; `system`/`init` cut down to the keys
that say what ran and its `slash_commands` and `skills` to the same four, its
`cwd` and the skill's base directory rewritten to `/repo`; and a
`commands_changed` dropped from the first turn, which added a prompt of an
MCP server the recording machine's account connects to and nothing else.

What it settles, and what `tests/stream.rs` expects of it:

- **A command named mid-prompt is read by the model, not by the CLI.** In
  both turns the model's first message is a `Skill` tool call naming it —
  `{"skill":"shout","args":"hello"}` and `{"skill":"whisper","args":"BYE"}` —
  whose result is `Launching skill: <name>`, followed by a synthetic `user`
  message (`isSynthetic: true`) carrying the skill's text and its arguments.
  The reply follows that text: `SHOUTED: HELLO`, `WHISPERED: bye`. In a run
  recorded the same way and not kept, `/shout goodbye` opening the prompt was
  expanded by the CLI itself, with no `Skill` call.
- **The command list does not say which entries the model can run.** It marks
  `builtin: true` on what the CLI ships, and that covers the skills it bundles
  (`simplify`) as well as its own commands (`compact`); neither the skill nor
  the command of the repository's own carries the key. `skills` on `init`
  names `shout` and `simplify` and not `whisper`, which the model ran all the
  same, and it arrives only with the first turn. So the translator marks as
  honoured mid-prompt exactly what carries no `builtin` and is not an MCP
  prompt — every entry it marks was run that way here — and the test expects
  `shout` and `whisper` marked and the other two not.

## `clear-command.jsonl`, `model-command.jsonl`, `compact-command.jsonl`

Three sessions that each run one of the CLI's commands that change the session
between two ordinary turns, recorded from Claude Code 2.1.282 on 26 September
2026 with the flags above, `--permission-prompt-tool stdio`,
`--setting-sources project` and `--model sonnet`, in an empty directory. Each
opened with the `initialize` request the driver sends, then: a one-word turn,
the command, and a second turn. The lines are the CLI's own, in the order it
printed them. The only edits: the answer to `initialize` cut to its `commands`
— the four whose behaviour is recorded here — and the keys that say what state
the session is in; `system`/`init` cut down to the keys that say what ran, its
`cwd` rewritten to `/repo`; and, in the compaction's summary, the path of the
recording machine's transcript and the names of its MCP servers.

What they settle, and what `tests/stream.rs` expects of each:

- **`/clear` starts the conversation over, and the CLI's running totals with
  it.** It sends `conversation_reset` (`trigger: "clear"`), a `result` with
  `num_turns: 0` and empty `modelUsage`, and from the next turn a new
  `session_id` on every line — `696b8194-…`, which is not the
  `new_conversation_id` the reset named. The second turn's `result` reports
  $0.0423804 and 23,333 tokens: that turn alone, not added to the first
  turn's $0.025885 and 17,567. Read as a running total from before the clear,
  it would bill $0.0164954. The test expects both turns' costs whole, the new
  id as the session a resume carries on, and no context between the reset and
  the second turn's first request.
- **`/model haiku` moves the model and says so a turn late.** The command's
  reply is an `assistant` message from `<synthetic>`, "Set model to `Haiku 4.5`
  for this session only", with a zero-cost `result`; the `init` that opens the
  next turn is the first line to name `claude-haiku-4-5-20251001`. Each model
  is priced apart in `modelUsage` from then on ($0.0218224 and $0.036321). The
  shell sends `/model <name>` as the change its model picker makes instead,
  which the CLI applies the same way and the menu row shows at once.
- **`/compact` is a request of its own.** `system`/`status` `compacting` (line
  13), a `status` of `null` when it is done (line 14), then
  `compact_boundary` (`trigger: "manual"`, `pre_tokens: 23193`,
  `post_tokens: 4282`), the summary handed back as a plain-text `user`
  message, and a `result` of no turns whose running total rose by $0.0376034
  with no message to count it against. The test expects the session's
  $0.1152322 whole, the session compacting after line 13 and after no other,
  one manual compaction from 23193 tokens, the second of the three turns
  recorded as that compaction's, and no prompt of the operator's made out of
  the summary. `pre_tokens` is the last request's prompt and its reply,
  2 + 9775 + 13412 + 4. `post_tokens` does not count what the next request
  is sent beside the summary, so it is read as a floor: from the boundary on
  line 16, through the `result` on line 19 where the session waits for the
  operator, the context is 4282 and marked as a floor, and the next request
  replaces it with its measured 2 + 8269 + 13412 = 21683, which is the
  figure the shell shows the compaction shrank the context to.
- **`/fast` is listed and refused.** The answer to `initialize` carries
  `fast_mode_disabled_reason: "sdk_opt_in_required"`, and `/fast on` in a
  fourth session was answered "Fast mode unavailable: Fast mode is not
  available in the Agent SDK". The translator leaves a command out of every
  list once the CLI has said it is disabled, so the test expects the list
  without it.

The rest of the commands that touch the session were run the same way and
change nothing the fold reads: `/color` and `/rename` answer with a line of
their own, `/effort` sets the effort with a line of its own, `/focus` answers
that it is not available here, and a bare `/model` lists the models.

## `tool-results/cargo-test-workspace.txt`

The whole output of a `cargo test --workspace` on this repository, as Claude
Code 2.1.282 saved it for being too large to hand the model: 88,059 bytes,
exactly the `persistedOutputSize` its report named, recorded byte for byte
(which is why it carries no header). The CLI keeps such files in its session's
`tool-results/` directory and gives the model a `<persisted-output>` block
with the first 2 KB in their place. `tests/transcript.rs` folds the call and
its result as the CLI's own transcript recorded them, pointed at a copy of
this file laid out where the CLI keeps it,
`projects/<project>/<session>/tool-results/`: the bridge reads a saved output
from no other place.

It does this only for a command that succeeded. A failed command's output is
cut to about 10 KB instead, by characters and from the middle, around a line
`... [<n> characters truncated] ...`, and its report is the error text alone,
naming no file. Across the CLI's transcripts on the machine this was recorded
on, every report that named a saved file was of a success, and each of the 16
character cuts was of a failure. A failing run past that size is not
counted; `cargo-test-workspace-cut.txt` is one.

### The counts the tests assert

```sh
grep '^test result:' tool-results/cargo-test-workspace.txt |
  awk '{p+=$4; f+=$6; i+=$8; n++} END {print p, f, i, n}'
# 1040 0 0 32
```

That is 1,040 passed, none failed or ignored, in 32 suites — one per
`Running` or `Doc-tests` header, of which there are also 32.

## `cargo-test-workspace-cut.txt`

The result a failing `cargo test --workspace` on this repository came back
as from Claude Code 2.1.282, recorded byte for byte (which is why it carries
no header): `Exit code 101`, then 10,040 characters in all with a line
`... [20014 characters truncated] ...` in their middle. `tests/transcript.rs`
folds the call and this result as the CLI's own transcript recorded them.

The part after the cut is not the end of the run. It stops mid-word, inside
`tests/cli.rs`, and holds neither a failure nor the binary that failed: the CLI keeps only the first 30,000 or so characters of a failed
command's output and cuts the middle out of those. Of the 16 character cuts
in the CLI's transcripts on the machine this was recorded on, 2.1.243 to
2.1.282, the five whose kept and cut characters come to about 30,000 all end
mid-line; the eleven that come to less end where the command's output did.
So a long failing run's failures list and summaries never reach the model,
and no count can be read from what does.

What it still shows is the build finishing and the first test binary
starting, after which `cargo test` exited 101 — which a build that failed
also exits with, but only after saying a crate could not compile and before
any binary runs. That is a run that failed after its tests started, and it is
what the bridge reports, with no count.

## `cargo-test-failing-cut.txt`

The result a failing `cargo test` came back as from Claude Code 2.1.282, on
25 September 2026, recorded byte for byte (which is why it carries no
header). The crate it ran was made for the recording: 200 passing unit tests
and an integration test file `tests/statement.rs` of 120 tests, two of which
fail. Its output was 22,888 bytes, under the 30,000 or so characters the CLI
keeps of a failed command, so the CLI cut only its middle: `Exit code 101`,
then 10,040 characters in all with a line `... [12901 characters truncated]
...` in them. `tests/transcript.rs` folds it as the result of the same call
as `cargo-test-workspace-cut.txt`.

Here the part after the cut is the end of the run. It holds the failing
binary's `failures:` list, its summary and the line cargo names it with:

```text
failures:
    a_statement_line_037_rounds_like_the_ledger
    a_statement_line_088_rounds_like_the_ledger

test result: FAILED. 118 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: test failed, to rerun pass `--test statement`
```

Two names, and the summary says two failed, so the list is whole; the bridge
reports those two as the failures of `--test statement`. The unit tests'
summary was in the part cut out, so no count of the run is read.

## `long-context.jsonl`

A two-turn session on `claude-opus-5[1m]` — Opus 5 with its 1M-token window
selected — recorded from Claude Code 2.1.278 on 19 September 2026 with the
flags shown for `stream-json.jsonl`, `--model 'claude-opus-5[1m]'` and no
`--permission-mode`, so the CLI started it in `auto`. Each turn asked for
one word. The lines are the CLI's own. The only edits: `system`/`init` cut
down to the keys that say what ran, with its `cwd` rewritten to `/repo`; the
`result`'s `subagent_stats` dropped; and `system`/`status`,
`content_block_start`, `content_block_stop` and `message_stop` left out,
because the bridge reads none of them.

It exists because the session names its model two ways:

| Where | Id |
| ----- | -- |
| `system`/`init` `model` | `claude-opus-5[1m]` |
| `stream_event`/`message_start` `message.model` | `claude-opus-5` |
| `assistant` `message.model` | `claude-opus-5` |
| `result` `modelUsage` key | `claude-opus-5[1m]`, with `canonicalModel: "claude-opus-5"` |

`modelUsage` is the session's running total, and the bridge reports what each
turn added beyond what the messages already carried. Matched by id alone, the
messages under `claude-opus-5` and the bill under `claude-opus-5[1m]` have
nothing in common, and every token is counted twice. `canonicalModel` is what
says they are the same model. The same session without `--model`, on the
default Opus, names `claude-opus-5` in all four places.

Filed under the family, the messages' records would also stay owed for: the
turn's cost is reported under `claude-opus-5[1m]`, and a cost settles only the
records of its own id. The shell would then price the family's tokens again
on top of the $0.269486 and show about twice the bill. So the main agent's
messages are filed under the id `init` named, and the session folds to one
model, `claude-opus-5[1m]`, with nothing owed and exactly $0.269486.

### The arithmetic the tests assert

| Turn | in | out | cache read | cache write | `modelUsage` cost, running |
| ---- | -- | --- | ---------- | ----------- | -------------------------- |
| 1    | 2  | 3   | 10,118     | 10,948      | $0.114624 |
| 2    | 2  | 3   | 11,854     | 14,885      | $0.269486 |
| **session** | **4** | **6** | **21,972** | **25,833** | **$0.269486** |

The per-turn rows are the `message_delta` usage, which equals each `result`'s
`usage`; the session row is the second `result`'s `modelUsage`. A fold that
counts both the messages and the bill reports 8 in, 12 out, 43,944 cache read
and 51,666 cache write.

Each turn is one request, so its prompt — the context it filled — is its
`in + cache read + cache write`: **21,068** and **26,741**. The window is the
`contextWindow` of the `modelUsage` entry keyed `claude-opus-5[1m]`,
**1,000,000**, which the first `result` is the first to report.

## `fast-mode-refused.jsonl`

One turn on `claude-opus-5-5`, recorded from Claude Code 2.1.282 on 28
September 2026 under

```sh
claude -p --setting-sources project --model claude-opus-5-5 \
  --settings '{"fastMode": true}' --output-format stream-json --verbose \
  --include-partial-messages "Reply with the single word: hi"
```

on an account whose usage credits — which fast mode is billed to, even on a
subscription — had run out. The lines are the CLI's own. The only
edits: `system`/`init` cut down to the keys that say what ran, with its `cwd`
rewritten to `/repo`; and `system`/`status`, `content_block_start`,
`content_block_stop` and `message_stop` left out, because the bridge reads
none of them.

It exists because the session says it is in fast mode and was not served in
it:

| Where | Says |
| ----- | ---- |
| `system`/`init` `fast_mode_state` | `on` |
| `system`/`notification` `text` | `Fast mode disabled · usage credits exhausted` |
| `stream_event`/`message_start` `message.usage.speed` | `standard` |
| `stream_event`/`message_delta` `usage` | no `speed` |
| `rate_limit_event` `overageStatus`, `overageDisabledReason` | `rejected`, `out_of_credits` |
| `result` `fast_mode_state` | `on` |
| `result` `usage.speed` | `standard` |

So a message's price is read off its own `speed`, which the live stream
carries on `message_start` and not on the `message_delta` the record is built
from; `fast_mode_state` says what was asked for, not what was billed. The
notification is the only line that says fast mode was turned off, and it is
passed on to the operator as it is.

### The arithmetic the tests assert

| in | out | cache read | cache write (1h) | `total_cost_usd` |
| -- | --- | ---------- | ---------------- | ---------------- |
| 2  | 4   | 10,234     | 12,253           | $0.1001588 |

At Opus 5.5's standard rates — $4 in, $20 out, $0.20 cache read and $8 for a
one-hour cache write, per million tokens — that is 0.000008 + 0.00008 +
0.0020468 + 0.098024 = **$0.1001588**, the CLI's figure to the last digit. At
the fast price it would be twice that.

## `tool-progress.jsonl`

One turn on `claude-sonnet-5-5`, recorded from Claude Code 2.1.287 on 2
October 2026 under

```sh
claude -p --setting-sources project --model sonnet --allowedTools Bash \
  --output-format stream-json --verbose --include-partial-messages
```

in an empty directory, asked on standard input to run
`python3 -c "import time; time.sleep(65); print(1)"` once in the foreground.
(A bare `sleep 65` is refused by the CLI, and run again in the background.)
The lines are the CLI's own. The only edits: `system`/`init` cut down to the
keys that say what ran, with its `cwd` rewritten to `/repo`; and
`system`/`status`, `content_block_start`, `content_block_stop` and
`message_stop` left out, because the bridge reads none of them.

It exists for the two `tool_progress` lines the CLI sent while the call ran:

| Line | `tool_use_id` | `parent_tool_use_id` | `elapsed_time_seconds` | `heartbeat` |
| ---- | ------------- | -------------------- | ---------------------- | ----------- |
| first | `toolu_01Nwh9KqTRJ2ZSUTBipaiifg-heartbeat-0` | `toolu_01Nwh9KqTRJ2ZSUTBipaiifg` | 30 | `true` |
| second | `toolu_01Nwh9KqTRJ2ZSUTBipaiifg-heartbeat-1` | `toolu_01Nwh9KqTRJ2ZSUTBipaiifg` | 60 | `true` |

Neither id is the call's own, and the parent is the call rather than a
sub-agent. They carry no tokens, so the bridge passes them over: the turn
folds to one `Bash` call, started and finished, no sub-agent, and nothing for
the operator to read. The same release also reports this foreground command
with `system`/`task_started` (`task_type` `local_bash`, `is_backgrounded`
`false`) and `system`/`task_notification`, which the bridge passes over as it
does for any task that is not a sub-agent.

### The arithmetic the tests assert

| in | out | cache read | cache write (1h) | `total_cost_usd` |
| -- | --- | ---------- | ---------------- | ---------------- |
| 4  | 126 | 35,214     | 11,229           | $0.0532268 |

The `result`'s `usage` is the sum of the turn's two `message_delta`s — 2 + 2
in, 123 + 3 out, 12,069 + 23,145 read and 11,076 + 153 written — and its
`modelUsage` has the one model at the same counts, so the reported cost
settles the turn.

## `interrupted.jsonl`

Three turns, two of them stopped with the CLI's `interrupt` control request,
recorded from Claude Code 2.1.285 on 30 September 2026 with the flags the
driver passes, `--permission-prompt-tool stdio`, `--setting-sources project`,
`--model sonnet` and `--allowedTools Bash`, in an empty directory. It opened
with the `initialize` request the driver sends, then:

1. "Run this exact shell command with the Bash tool, in the foreground:
   `python3 -c 'import time; time.sleep(40); print(1)'`" — and, five seconds
   after the call was announced, `{"subtype":"interrupt"}`.
2. "Write a 600-word essay about lighthouses. No tools." — and the same request
   once fifteen `text_delta`s had arrived.
3. "Reply with exactly the word: pineapple".

The lines are the CLI's own, in the order it printed them. The only edits: the
answer to `initialize` cut to an empty `commands` list and the keys that say
what state the session is in; `commands_changed` cut to an empty list;
`system`/`init` cut down to the keys that say what ran, its `cwd` rewritten to
`/repo`.

What it settles, and what `tests/stream.rs` expects of it:

- **The CLI answers the request and ends the turn.** The answer is a
  `control_response` with `{"still_queued": []}`. The turn closes with a
  `result` of `subtype` `error_during_execution`, `is_error: true`, and an
  `errors` entry that is a diagnostic for the CLI's own developers
  (`[ede_diagnostic] result_type=user …`). What says it was an interrupt is
  `terminal_reason`: `aborted_tools` for the turn stopped while its call ran,
  `aborted_streaming` for the one stopped while the reply was written, and
  `completed` for the third. The test expects no error entry, a notice that the
  turn was stopped for each of the two, and three turn ends.
- **The call that was running is cut off and says so beside its result.** Its
  `tool_result` is an error whose text tells the model the user rejected it,
  with `tool_use_result` `"User rejected tool use"` and
  `tool_result_meta: [{"id": …, "non_execution_kind": "user-rejected"}]` — the
  same key that says `permission-rule` for a call refused over the control
  channel. It is followed by a `user` text `[Request interrupted by user for
  tool use]`. The test expects the call to end `Interrupted`.
- **A reply stopped as it was written costs nothing the CLI reports.** Its
  `assistant` message arrives whole, with the text written so far, and no
  `message_delta` follows; the turn's `result` has `usage` all zeros and
  `modelUsage` and `total_cost_usd` unchanged from the turn before. Its
  `message_start` carried 2 input, 17,631 cache read and 6,505 cache write
  tokens, which the CLI never counts again. Whether the API billed them is not
  something the stream says.

### The arithmetic the tests assert

| turn | in | out | cache read | cache write | `total_cost_usd` after it |
| ---- | -- | --- | ---------- | ----------- | ------------------------- |
| 1    | 2  | 123 | 13,537     | 4,094       | $0.0203174 |
| 2    | 0  | 0   | 0          | 0           | $0.0203174 |
| 3    | 2  | 6   | 17,631     | 7,255       | $0.0529276 |

The session's `modelUsage` for `claude-sonnet-5-5` after the third turn is 4
in, 129 out, 31,168 cache read and 11,349 cache write: the sums of the
column, which is what the fold is expected to total.

## `interrupted-at-start.jsonl`

One turn stopped with the CLI's `interrupt` control request as soon as its
reply's `message_start` arrived, recorded from Claude Code 2.1.292 on
7 October 2026 on Haiku, through the driver: `niobe-1` is the `initialize`
it opens with and `niobe-2` the interrupt. The lines are the CLI's own, in the
order it printed them. The only edits: the answer to `initialize` cut to an
empty `commands` list and the keys that say what state the session is in, and
`system`/`init` cut down to the keys that say what ran, its `cwd` rewritten to
`/repo`.

It exists because this release stops a reply differently from the one
`interrupted.jsonl` was recorded from:

- **No `assistant` line is written.** The stream has the `message_start`,
  a `content_block_start` for a thinking block, the interrupt's answer
  (`{"still_queued": []}`) and the CLI's `user` note
  `[Request interrupted by user]` — and then, after the note, a
  `content_block_stop`, a `message_delta` and a `message_stop`.
- **The `message_delta` carries counts the CLI then leaves out.** It says 10
  input, 4 output, 17,996 cache read and 3,739 cache write — the
  `message_start`'s counts unchanged, 21,749 tokens — with `iterations: []`.
  The closing `result` has `terminal_reason` `aborted_streaming`, `usage` all
  zeros, `modelUsage` `{}` and `total_cost_usd` 0. The CLI counted nothing for
  the stopped reply, and neither does the fold: a `message_delta` for a reply
  the interrupt's note named while it was in flight is not counted.
  Whether the API billed those tokens is not something the stream says.

What `tests/stream.rs` expects of it: no usage record, so no tokens and none
waiting for a cost; no `TurnTotalDiffers`, since the fold's 0 is the
`result`'s 0; no notice that the reply was cut off; one notice that the turn
was stopped, no error, and one turn.

### The arithmetic the tests assert

| line            | in | out | cache read | cache write | tokens |
| --------------- | -- | --- | ---------- | ----------- | ------ |
| `message_start` | 10 | 4   | 17,996     | 3,739       | 21,749 |
| `message_delta` | 10 | 4   | 17,996     | 3,739       | 21,749 |
| `result.usage`  | 0  | 0   | 0          | 0           | 0      |
| counted         | 0  | 0   | 0          | 0           | 0      |

10 + 4 + 17,996 + 3,739 = 21,749. Derived with:

```sh
jq -c 'select(.type == "stream_event" and .event.type == "message_delta")
  | .event.usage
  | [.input_tokens, .output_tokens, .cache_read_input_tokens,
     .cache_creation_input_tokens]' interrupted-at-start.jsonl
jq -c 'select(.type == "result")
  | [.terminal_reason, .usage.input_tokens, .usage.output_tokens,
     .modelUsage, .total_cost_usd]' interrupted-at-start.jsonl
```

## `sub-agents.jsonl`

The last two turns of a real session and the two turns the CLI started on its
own after them, recorded from Claude Code 2.1.278 on 19 September 2026
through the bridge's own `Session`, with the flags shown for `stream-json.jsonl`
and `--strict-mcp-config`. 600 lines, the CLI's own. The only edits:
`system`/`init` cut down to the keys that say what ran and which agents it
offers; the working directory rewritten to `/repo`, the CLI's session id to a
fixed one, and the directory it keeps a background task's output in to
`/tmp/claude-sessions/-repo/`. The two prompts asked, in these words, for "the
Task tool" to spawn one sub-agent and then two in parallel.

It exists because of what a sub-agent call is on this release:

- **The tool is called `Agent`.** `init` lists `Task` and no `Agent`; the
  model, told to use the Task tool, called `Agent` all three times, with
  `{subagent_type, description, prompt}`. The CLI registers `Agent` with `Task`
  as its alias and counts a call under either name as a spawn. Across the
  CLI's own transcripts on the machine this was recorded on — 477 sub-agent
  calls from 21 releases between 2.1.231 and 2.1.278 — every call was `Agent`.
- **The call returns before the agent is done.** Each `tool_result` comes back
  at once, and its `tool_use_result` says `"status": "async_launched"`. The
  agent's end is a `system`/`task_notification` naming the call in
  `tool_use_id`, with `status` one of `completed`, `failed` or `stopped` in the
  CLI's own schema for the message. Here all three completed, and the two
  reviews ran at the same time: the review of `catalog/cache.py` ended first.
- **A notification that arrives between turns starts one.** The model is told
  the agent finished and answers, so the recording holds four `result`s for two
  prompts; the first agent's notification arrived while the second prompt's
  turn was running, and started nothing. `total_cost_usd` on them runs $0.1611705, $0.27226665,
  $0.689141, $0.86552395 — the whole session's running total, as ever.
- **A sub-agent's messages reach the stream whole, and its fragments do not.**
  35 `assistant` and 16 `user` lines carry the `parent_tool_use_id` of the call
  that spawned their agent, so its tool calls are in the timeline; no
  `stream_event` does, so there is no `message_delta` to count its tokens from.
  What the agents spent arrives only in the closing `modelUsage`, under
  `claude-opus-5[1m]` for the two reviewers. The three permission prompts
  here are all a reviewer's, and each `control_request` names the agent in
  `agent_id` — the CLI's own id for it, which nothing else on the stream
  carries. The call a prompt gates arrives first, on a message whose
  `parent_tool_use_id` names the agent the way the rest of the stream does, so
  that is whose the prompt is: `toolu_018oEYQ3e89jvpp8SycSyQ75` (the
  review of `catalog/cache.py`) for the first and
  `toolu_018CBLWZbbx5bZCa7U5VkDVi` (the review of `catalog/fetch.py`) for the
  other two. The two kinds of id agree: `task_started` pairs
  `a82c24093d563b64e` with the first call and `a8857370967f63821` with the
  second.

  ```sh
  jq -r 'select(.type=="control_request") | .request.tool_use_id' sub-agents.jsonl |
    while read -r call; do
      jq -r --arg call "$call" 'select(.type=="assistant")
        | select(any(.message.content[]?; .type=="tool_use" and .id==$call))
        | .parent_tool_use_id' sub-agents.jsonl
    done
  ```
- **Every cache write was bought for the hour**, and the `message_delta`s say
  so only inside `usage.iterations` — see above.

### What each sub-agent reports about itself

Three things arrive per agent, each keyed by the `tool_use_id` of the call
that spawned it, and the tests in `tests/stream.rs` assert them as follows:

- **Its model** is on its own `assistant` messages, as `message.model`. The
  spawn does not carry one: neither the `Agent` call's input nor
  `task_started` names a model. The summariser (`quick-lookup`) ran on
  `claude-haiku-4-5-20251001` and both reviewers (`deep-reasoner`) on
  `claude-opus-5` — which `modelUsage` bills as `claude-opus-5[1m]`.
- **Its step** is `task_progress`'s `description`, which the CLI words from
  the tool call the agent last made: `Reading catalog/cache.py`, `Running
  Show fetch.py diff`. When it stops, its own answer is the `summary` of its
  `task_notification`; the first line of it is what the shell shows.
- **Its token count** is `usage.total_tokens` on both. It is one number, and
  it is **the size of the agent's conversation at its latest message**, not
  what the agent was billed. The summariser's two messages report 10 + 5714 +
  0 = 5724 and 8 + 535 + 5714 = 6257 tokens of input, cache write and cache
  read; its reports read 5967 after the first and 6566 at the end — each one
  its latest message's input plus that message's output, where a sum of both
  messages would be over 12 000. The reviewers follow the same curve, and end
  at 21508 (cache) and 25861 (fetch). What any agent cost is in `modelUsage`,
  per model and not per agent, so the figure is drawn as a size and never
  priced.

To re-derive the counts, in the order the tests assert them:

```sh
jq -c 'select(.type=="system" and (.subtype=="task_progress" or .subtype=="task_notification"))
       | [.tool_use_id, .usage.total_tokens]' sub-agents.jsonl
```

### Where each sub-agent's calls work

The same program with `sub-agents.jsonl` for `FILE` prints every call with
the agent that made it in the last column. The session's own three are the
`Agent` calls, which name no path, and so are the reviewers' `Bash` calls;
the seven `Read`s are what `tests/stream.rs` asserts, each touching the file
it read under its agent:

```
toolu_01Lyinktv7WZHQfiWh2ST1ti	Read	/repo/catalog/cache.py	toolu_01Bjmsju8Kjg8jieHzs66KmX
toolu_01BKWCYvHytvVeFoRUCTcy51	Read	/repo/catalog/cache.py	toolu_018oEYQ3e89jvpp8SycSyQ75
toolu_0191Q9veEBieBbdQKqi9RXum	Read	/repo/catalog/fetch.py	toolu_018CBLWZbbx5bZCa7U5VkDVi
toolu_01FYis9ng63J2WQ9ZBsv3ybF	Read	/repo/catalog/cache.py	toolu_018CBLWZbbx5bZCa7U5VkDVi
toolu_01DVuk9RMowx7MfYA6LAysn9	Read	/repo/catalog/fetch.py	toolu_018oEYQ3e89jvpp8SycSyQ75
toolu_01MD1PRiHtkVMCASpvk1W5xW	Read	/repo/tests/test_cache.py	toolu_018oEYQ3e89jvpp8SycSyQ75
toolu_01Ws4WTioupmmkmzSFFKwMng	Read	/repo/tests/test_cache.py	toolu_018CBLWZbbx5bZCa7U5VkDVi
```

## `transcripts/`

A directory of session transcripts in the shape the CLI writes them: one
directory per working directory it has run in, one JSON Lines file per session,
named by the id the CLI's own `--resume` takes. It holds four sessions
recorded in `/repo`: `2f6c1e10-8f4b-4d2a-9c3e-7a5b0d1e6f42`, which is described
first, `7b3e9d20-4c1a-4f5e-9b8d-2e6a1c0f5d73`, which ran sub-agents and is
described under [its own heading](#a-session-that-ran-sub-agents),
`4d9e2b71-6a3c-4f08-8e15-c2b7a0d94f36`, which the CLI closed while an agent was
still writing and is described under
[the heading after that](#a-session-closed-while-an-agent-was-still-writing),
and `df5b30bf-d767-43d8-b7dd-7b101f69c268`, the CLI's own transcript of
[`background-commands.jsonl`](#background-commandsjsonl).

The **shapes** are those of twenty-five transcripts recorded by Claude Code
2.1.277 on 18 September 2026 — every key here appeared in them, and no key of
theirs that the bridge reads is missing. The **content** is written by hand, for
the same reason the streams above are.

It carries what the transcript does differently from the live stream:

- **the operator's own turns**, which a live session never has to be told: a
  turn the CLI wrote for itself and marked `isMeta`, a `/clear` it expanded
  into a turn of markup, and the prompt that was actually typed. The history
  keeps all but the marked one; the session list names the first the CLI did
  not write;
- **a compaction**: the `system`/`compact_boundary` record and, after it, the
  summary the CLI carries the session on from, written as a user turn marked
  `isCompactSummary` and `isVisibleInTranscriptOnly` rather than `isMeta`. In
  every transcript on the machine this was written on that held one, it was
  the first user turn that was not a command. The boundary is folded as a
  manual compaction from 48210 tokens to a floor of 3120, and the summary is neither in the
  history as something the operator said nor what the session list names it
  by;
- **one API response written out over two records** — `msg_1`, once for its
  thinking and once for its text and its call — with the *same* `usage` stamped
  on both. Here the two agree; elsewhere a later record of a response can carry
  more `output_tokens` than an earlier one, so a session counted from its
  messages counts one per `message.id`, from its last record: counting both
  would bill the message twice;
- **no `result` line, and the bill under another name.** What the session cost
  is the closing `cost-state` record, whose `modelUsage` is the same running
  total per model that closes a live turn — but keyed by the id the session was
  *billed* under. The messages here name `claude-sonnet-5` and the bill says
  `claude-sonnet-5[1m]`, which is what every one of the twenty-five recorded
  transcripts did: not one message named the id its session was billed under,
  and the two are different rates for the same work. A session with a
  `cost-state` is therefore counted from it alone. Adding the per-message
  counts to it is the bug this fixture exists to fail — it would report every
  token of the session twice;
- a model that never produced a message of its own (`claude-haiku-4-5`) and
  whose tokens and cost therefore arrive only in `modelUsage`;
- the CLI's own title for the session, `ai-title` — `Etag on the catalog
  response` — which is read as the session's caption;
- the CLI's own furniture — `mode`, `permission-mode`, `agent-name`, `last-prompt`, `pr-link`, `attachment`,
  `file-history-snapshot`, `bridge-session`, `system` — which is read for
  nothing and must not be reported as records Niobe cannot read. The last three
  of those were missing when the shape inventory was first taken across every
  transcript on the machine this was written on: `bridge-session` alone stood
  in fifteen thousand records, each of which had been a warning entry in front
  of the operator saying the record could not be read;
- a record type this bridge does not know, and a line that is not JSON at all.

### The arithmetic the tests assert

The session was closed, so it is counted from `cost-state` and from nothing
else:

| Billed as | in | out | cache read | cache write | cost |
| --------- | -- | --- | ---------- | ----------- | ---- |
| `claude-haiku-4-5`    | 900 | 10 | 0    | 0   | $0.001 |
| `claude-sonnet-5[1m]` | 5   | 65 | 2100 | 150 | $0.05  |
| **session**           | **905** | **75** | **2100** | **150** | **$0.051** |

`totalCostUSD` is 0.051, which is the sum of the two — the checksum the bridge
warns about when it does not hold. Nothing here is a floor: the CLI recorded
what the session cost, so every record carries its own money.

The `claude-sonnet-5[1m]` row is exactly what the two messages add up to, which
is what makes the double count visible: a fold that counted the messages as
well would report 910 in, 140 out, 4200 cache read and 300 cache write. The
per-message table is

| Message | in | out | cache read | cache write | of which for an hour |
| ------- | -- | --- | ---------- | ----------- | -------------------- |
| `msg_1` | 3  | 40  | 1000       | 100         | 100 |
| `msg_2` | 2  | 25  | 1100       | 50          | 0   |
| **sum** | **5** | **65** | **2100** | **150**  | **100** |

and it is what a session the CLI has not closed — one with no `cost-state` —
is counted from instead, as tokens with no money against them.

To re-derive that table from the fixture — the fixture holds a line that is not
JSON, so the program reads the file as text and drops what will not parse, the
way the fold does:

```sh
jq -R -s 'split("\n") | map(fromjson? // empty)
          | map(select(.type=="assistant").message) | group_by(.id) | map(.[-1].usage)
          | {in: (map(.input_tokens)|add), out: (map(.output_tokens)|add),
             cache_read: (map(.cache_read_input_tokens)|add),
             cache_write: (map(.cache_creation_input_tokens)|add),
             cache_write_1h: (map(.cache_creation.ephemeral_1h_input_tokens)|add)}' \
  transcripts/2f6c1e10-8f4b-4d2a-9c3e-7a5b0d1e6f42.jsonl
```

### A session that ran sub-agents

`7b3e9d20-4c1a-4f5e-9b8d-2e6a1c0f5d73.jsonl` and the directory named after it.
The **shapes** are those of a session driven over the stream by Claude Code
2.1.278 on 19 September 2026 — the twin, in the CLI's own store, of the
session `sub-agents.jsonl` was recorded from — and its three agents' files; the
**content** is written by hand, and the records carry only the keys the real
ones did.

It exists because the session's own file says almost nothing about a
sub-agent:

- **The spawn is all it has.** The `Agent` call, and a result saying the agent
  was launched in the background. None of its messages are in the session's
  file.
- **The agent's messages are in a file of its own**,
  `<session>/subagents/agent-<id>.jsonl`, beside `agent-<id>.meta.json`, whose
  `toolUseId` names the call that spawned it. Every one of the 455 agents'
  files on the machine this was recorded on, from 2.1.246 to 2.1.280, had one.
  The model the agent ran on is `message.model` on its messages, as on the
  live stream: the summariser ran on `claude-haiku-4-5-20251001` and both
  reviewers on `claude-opus-5`.
- **How the agent ended is the CLI's notice, in one of two places.** The fetch
  reviewer ended between turns, and its `<task-notification>` is a `user` turn
  whose `origin.kind` says so. The summariser ended while a turn was running,
  and the CLI folded its notice into that turn as an `attachment` of type
  `queued_command`, with `commandMode` `task-notification` — the
  `queue-operation` records around it are the CLI's queue, and are passed
  over. It is not the rare case: 1,841 such attachments, from 2.1.241 to
  2.1.281, stood in the transcripts on the machine this was recorded on.
- **The notice's `<summary>` is the CLI's, not the agent's.** It reads `Agent
  "Summarize catalog/cache.py" finished` for every agent. What the shell
  shows under a finished agent is the first line of the agent's own last
  message: `The cache is a bounded least-recently-used map over an
  OrderedDict.` and `fetch() stores a 304 response's empty body over the cached
  page.`
- **An agent the file never says ended is still running.** The cache
  reviewer's own file stops on a `Grep` call, after a line saying what it was
  about to do; it shows its model and no answer, because words said before a
  call are what an agent meant to do, not what it found.
- **The agent's own work is in the timeline, where the CLI stamped it.**
  Every record in an agent's file carries a `timestamp`, and those interleave
  with the session's: the three agents' calls run between the launch results
  and the session's `Three agents are working…`, and the fetch reviewer's
  last three records after it. Each record goes in before the first of the
  session's stamped later, agents stamped the same instant in the order they
  were spawned, and never before the call that spawned the agent. The
  session's own file is kept in the order the CLI wrote it, which is not
  always the order of its stamps: its `attachment` at `11:14:52.029` follows
  a queue record at `11:14:55.038`.
- **An agent's edit is a change to the repository.** The fetch reviewer
  edits `catalog/fetch.py`, and its file carries the CLI's own
  `structuredPatch` for it. `git diff --numstat` on the same edit, applied to
  the file as `originalFile` holds it, says `2  1  catalog/fetch.py`, which is
  what the change set reads.
- **An agent's tokens are the session's, under the agent's model.** The
  session was not closed, so it has no `cost-state` and is counted from its
  messages, and its agents' messages are among them. Each response is counted
  once, from the **last** record the CLI wrote of it: an agent's file writes
  one response over several records with the output count as it stood at
  each — `msg_sum1` says 7 and then 291, `msg_cac2` 30 and then 88 — and only
  the last is the response's own.
- **No token figure is read back per agent.** The notice carries
  `<usage><subagent_tokens>`, which is not the size the live stream reports:
  on the recording this session is modelled on, the summariser's notice said
  6609 where its last message came to 8 + 5701 + 520 + 262 = 6491 tokens. A
  figure that cannot be checked against what it claims to be is left out, so a
  read-back agent's row has none.

What the session and its agents spent, per model, by the last record of
each response:

| Model | responses | in | out | cache read | cache write | of which for an hour |
| ----- | --------- | -- | --- | ---------- | ----------- | -------------------- |
| `claude-haiku-4-5-20251001` | 2  | 18 | 553   | 5701   | 6221  | 6221  |
| `claude-opus-5`             | 10 | 18 | 2480  | 178278 | 16268 | 16268 |
| **session**                 | **12** | **36** | **3033** | **183979** | **22489** | **22489** |

The session's own four responses are 6 in, 475 out, 86000 cache read and
4900 cache write of that; the rest is its agents'. Had the CLI closed the
session, its `cost-state` would already hold the agents' share, and the
session is counted from that record alone: the agents' messages add nothing
to it. To re-derive the table:

```sh
jq -s -c 'map(select(.type=="assistant").message) | group_by(.id) | map(.[-1])
          | group_by(.model)
          | map({model: .[0].model, n: length, in: (map(.usage.input_tokens)|add),
                 out: (map(.usage.output_tokens)|add),
                 cache_read: (map(.usage.cache_read_input_tokens)|add),
                 cache_write: (map(.usage.cache_creation_input_tokens)|add),
                 cache_write_1h: (map(.usage.cache_creation.ephemeral_1h_input_tokens)|add)})' \
  transcripts/7b3e9d20-4c1a-4f5e-9b8d-2e6a1c0f5d73.jsonl \
  transcripts/7b3e9d20-4c1a-4f5e-9b8d-2e6a1c0f5d73/subagents/*.jsonl
```

and the order the calls reach the timeline in, which is the stamps' order —
among equals, the session's own file first and then the agents in the order
they were spawned, which here is also the order their files sort in:

```sh
jq -r 'select(.type=="assistant") | .timestamp as $at
       | .message.content[] | select(.type=="tool_use") | "\($at) \(.id)"' \
  transcripts/7b3e9d20-4c1a-4f5e-9b8d-2e6a1c0f5d73.jsonl \
  transcripts/7b3e9d20-4c1a-4f5e-9b8d-2e6a1c0f5d73/subagents/*.jsonl | sort -s -k1,1
```

To re-derive what each agent's file says — its call, its last model, and
whether its last message called a tool:

```sh
for meta in transcripts/7b3e9d20-4c1a-4f5e-9b8d-2e6a1c0f5d73/subagents/*.meta.json; do
  jq -r .toolUseId "$meta"
  jq -c 'select(.type=="assistant") | [.message.model, [.message.content[].type]]' \
    "${meta%.meta.json}.jsonl" | tail -1
done
```

And where each agent's calls work, the agent named by the side file's
`.meta.json` — the calls that name a path, in the order the timeline holds
them (above), are what `tests/transcript.rs` asserts. The `Grep` names a
directory and touches it as a search; `toolu_f2` is a shell call and touches
nothing:

```sh
for meta in transcripts/7b3e9d20-4c1a-4f5e-9b8d-2e6a1c0f5d73/subagents/*.meta.json; do
  agent=$(jq -r .toolUseId "$meta")
  jq -r --arg agent "$agent" 'select(.type=="assistant") | .message.content[]?
         | select(.type=="tool_use")
         | [$agent, .id, .name, (.input.file_path // .input.notebook_path // .input.path // "-")]
         | @tsv' "${meta%.meta.json}.jsonl"
done
# toolu_sum	toolu_s1	Read	/repo/catalog/cache.py
# toolu_fetch	toolu_f1	Read	/repo/catalog/fetch.py
# toolu_fetch	toolu_f2	Bash	-
# toolu_fetch	toolu_f3	Edit	/repo/catalog/fetch.py
# toolu_cache	toolu_c1	Read	/repo/catalog/cache.py
# toolu_cache	toolu_c2	Grep	/repo/catalog
```

### A session closed while an agent was still writing

`4d9e2b71-6a3c-4f08-8e15-c2b7a0d94f36.jsonl` and the directory named after it,
in the shapes of the session above, with content written by hand. The session
spawns one background agent, says it is running and ends its turn at
`12:00:07`; the agent's answer is stamped `12:00:30`, after the last stamped
record in the session's file; and the `cost-state` the CLI wrote as it left
follows. That is a session the operator quit while a background agent was
still working.

A `cost-state` carries no `timestamp` — not one of 506 on the machine this was
written on did — so the stamps alone would put the agent's answer after it,
once the accounting was settled, and count it a second time on top of a record
that already holds it. The `cost-state` covers every message written before
the CLI left, so every agent record stamped before the next stamped record
after it, or every one left where none follows, is folded ahead of it.

| Message | from | in | out | cache read | cache write |
| ------- | ---- | -- | --- | ---------- | ----------- |
| `msg_late1` | session | 3 | 100 | 10000 | 2000 |
| `msg_late2` | session | 1 | 20  | 12000 | 300  |
| `msg_late3` | agent   | 5 | 50  | 5000  | 500  |
| **sum**     |         | **9** | **170** | **27000** | **2800** |

The `cost-state` bills exactly that sum under `claude-opus-5[1m]`, at $0.25,
and the session reads that and nothing more: 9 in, 170 out, 27000 cache read,
2800 cache write, $0.25, with no record left unsettled. Folding the agent's
answer after the `cost-state` reads 14, 220, 32000 and 3300, the agent's
response twice. To re-derive the table:

```sh
jq -c 'select(.type=="assistant") | [.message.id, .message.usage.input_tokens,
       .message.usage.output_tokens, .message.usage.cache_read_input_tokens,
       .message.usage.cache_creation_input_tokens]' \
  transcripts/4d9e2b71-6a3c-4f08-8e15-c2b7a0d94f36.jsonl \
  transcripts/4d9e2b71-6a3c-4f08-8e15-c2b7a0d94f36/subagents/*.jsonl
jq -c 'select(.type=="cost-state") | .modelUsage' \
  transcripts/4d9e2b71-6a3c-4f08-8e15-c2b7a0d94f36.jsonl
```

## `resumed.jsonl`, `resumed-transcript.jsonl`

A session resumed with `--resume`, recorded from Claude Code 2.1.282 on 28
September 2026 with the flags above, `--setting-sources project` and
`--model sonnet`, in an empty directory. A first process ran two one-word turns
and left; `resumed-transcript.jsonl` is what the CLI's transcript of the
session held at that point, cut to its prompts, its replies and the
`cost-state` the CLI wrote as it left, with `cwd` rewritten to `/repo` and
`gitBranch` to `main`. `resumed.jsonl` is a second process started with
`--resume` on that session, which ran one more one-word turn; its answer to
`initialize` is cut to an empty `commands` list and its `system`/`init` to the
keys that say what ran, with `cwd` rewritten to `/repo`.

What it settles: **the CLI restores its running totals on `--resume`.** The
resumed process's first `result` reports `modelUsage` for the whole session,
not for its own turn:

```sh
jq -s '[.[] | select(.type=="cost-state")] | last | .modelUsage["claude-sonnet-5"]' \
  resumed-transcript.jsonl
# inputTokens 4, outputTokens 6, cacheRead 46894, cacheCreation 11652, costUSD 0.0560548
jq -s '[.[] | select(.type=="result")][0] | .modelUsage["claude-sonnet-5"]' resumed.jsonl
# inputTokens 6, outputTokens 9, cacheRead 77185, cacheCreation 12270, costUSD 0.064619
```

The differences are the turn's own `result.usage` exactly — 2 input, 3 output,
30,291 cache read and 618 cache write — and $0.0085642. `tests/stream.rs`
expects that turn, translated by a translator that starts from the
transcript's last `cost-state`, to cost $0.0085642 and carry those tokens; and
the same stream translated from nothing to cost $0.064619, which is the whole
earlier session billed a second time.

## `resumed-open-transcript.jsonl`

A session's transcript while a process that resumed it is still running,
recorded from Claude Code 2.1.287 on 3 October 2026 with `--setting-sources
project` and `--model sonnet`, in an empty directory. One process ran a
one-word turn with `-p` and left; a second ran another with `-p --resume` and
left; a third was started with `--resume` and stream-json input, ran a third
turn, and the file was copied once that turn's `result` had arrived and before
the process was told to stop. It is cut to its prompts, its replies and its
`cost-state` records, with `cwd` rewritten to `/repo` and `gitBranch` to
`main`.

What it settles: **the CLI writes a `cost-state` each time a process leaves,
and each is the running total since the session began**, carried over the
resume, so the file holds two and the turn after the second is in neither:

```sh
jq -c 'select(.type=="cost-state") | .modelUsage["claude-sonnet-5-5"]
       | [.inputTokens, .outputTokens, .cacheReadInputTokens,
          .cacheCreationInputTokens, .costUSD]' resumed-open-transcript.jsonl
# [2,3,10341,9370,0.0395822]
# [4,6,22412,20888,0.0881024]
jq -c 'select(.type=="assistant") | .message.usage
       | [.input_tokens, .output_tokens, .cache_read_input_tokens,
          .cache_creation_input_tokens]' resumed-open-transcript.jsonl
# [2,3,10341,9370]
# [2,3,12071,11518]
# [2,3,12071,12221]
```

The second record less the first is the second reply's usage exactly — 2
input, 3 output, 12,071 cache read and 11,518 cache write — and $0.0485202.
The third reply comes after both. `tests/transcript.rs` expects three usage
records: the first accounting, the second's difference from it, and the third
reply from its own message, with no cost. The totals are the last accounting
plus that reply: 6 input, 9 output, 34,483 cache read and 33,109 cache write,
$0.0881024, with one record no cost settles — a floor. When the third process
did leave, the `cost-state` it wrote (not in the fixture) held 6 input,
9 output, 34,483 cache read and 33,109 cache write, for $0.1394346: the tokens
counted from the reply are the ones the CLI went on to bill.

A process that ends without writing a `cost-state` — killed, or gone with the
machine — leaves nothing for the next one to carry over, and that one's
`cost-state` counts on from its own `startTime`. Of the 1,218 `cost-state`
records on the machine this was written on, 28 October 2026, three followed
messages stamped before their own `startTime`. Two held the output of the
messages after it — 106,975 of 112,548 and 1,262,186 of 1,294,353, the rest
the compactions each ran — and none of the 343,497 and 427,509 before it; the
third held nothing of a model only the messages before it ran on. The reader
counts such messages from their own usage; the unit test
`what_a_process_that_left_no_accounting_spent_is_counted_from_its_messages` in
`src/transcript.rs` holds the case.

A process that carries the totals over carries the `startTime` they count from
with them: both records above name 1791023440453. Of the 178 `cost-state`
records on the machine this was written on, 1 November 2026, that followed
another in the same file, the 177 that named the same `startTime` each held at
least the totals before them, and the one that named a start of its own held
its own process's spend alone — 59,335 Opus output tokens after 381,652. The
reader measures such a record from nothing; the unit test
`an_accounting_that_did_not_carry_the_one_before_is_counted_from_nothing`
holds the case. Since a total carried over never holds less than the one before
it, a record or a live `result` that holds less of a model than what it would
have carried over is measured from nothing too, which is how the live stream,
which names no `startTime`, reads a resumed process that restored nothing; the
unit tests `a_resumed_process_that_counted_from_nothing_is_billed_its_whole_spend`
in `src/translate.rs` and
`an_accounting_below_the_one_before_is_counted_from_nothing_where_no_start_is_named`
in `src/transcript.rs` hold it.

## `models-listed.jsonl`

One turn on a Max login, recorded from Claude Code 2.1.288 on 4 October 2026
in an empty directory with `--setting-sources project --model haiku`. Before
the turn the session sent the `initialize` request the driver sends, and the
prompt asked for one word. The lines are the CLI's own, in the order it
printed them. The only edits: the answer to `initialize` cut to its
`commands`, themselves cut to the first three, and its `models`, kept whole —
it also names the signed-in account, the output styles, the process id and
the session's state; `system`/`init` cut down to the keys that say what ran,
its `cwd` rewritten to `/repo` and its `memory_paths.auto` to a home that is
not the recording machine's; and `system`/`commands_changed`, which this
release sent after the `result`, cut to the same three commands.

What it settles is where the models a session can run on are listed:

- **The answer to `initialize` lists them, under `response.response.models`**,
  twelve here, in the order the CLI's own picker shows them: the aliases
  `default`, `opus`, `fable`, `sonnet` and `haiku`, then exact releases from
  `claude-sonnet-5` to `claude-sonnet-4-6`. Each is
  `{value, resolvedModel, displayName, description}`, most with the effort
  levels and modes the model supports beside them; `value` is what
  `--model` and `set_model` take, and `resolvedModel` is the release an alias
  runs on today — `fable` is `claude-fable-5-1`, `default` and `sonnet` both
  `claude-sonnet-5-5`. Nothing else carries the list: `init` names only the
  model the session runs on.
- **`supportsAutoMode` is written only as `true`**: eleven models carry it,
  and `haiku` carries no such key. The CLI leaves the key off a model that
  cannot run `auto`, as it does `supportsFastMode` off one with no fast mode,
  so `haiku` is read as one that cannot.
- `tests/stream.rs` folds it and expects the session to hold all twelve
  values in that order, Fable 5.1 named and described as the CLI wrote it,
  and `haiku` alone unable to run `auto`;
  `tests/conformance.rs` holds every listed model to carrying `value`,
  `displayName` and `description`.

## `mcp-servers.jsonl`

The `system`/`init` of a session on Claude Code 2.1.292, recorded on 8 October
2026 in an empty directory with `--strict-mcp-config --setting-sources ""` and
an `--mcp-config` naming three servers: `notes`, a stdio server that answers
`initialize` and lists two tools, `search` and `fetch`; `broken`, whose
command does not exist; and `remote docs`, an HTTP server at a port nothing
listens on. The prompt was `/mcp`, which the CLI answers itself without a
model request: `3 MCP server(s): 1 connected, 2 not connected, 0 disabled.
Use /mcp in the terminal for details.`, at a cost of nothing. Only the `init`
line is kept, cut down to the keys that say what ran, with its `cwd`
rewritten to `/repo` and its `tools` cut to five of the CLI's own and the two
of `notes`.

What it settles is where the servers are listed without asking:

- **`init` lists them, under `mcp_servers`**, each as `{name, status,
  source}` — `notes` `connected`, `broken` and `remote docs` `failed`, all
  three from the `dynamic` source a server given with `--mcp-config` comes
  from. Why one failed is not there.
- **A server's tools are among `init`'s `tools`**, as `mcp__notes__fetch` and
  `mcp__notes__search`; a failed server has none.
- `tests/stream.rs` folds it and expects the session to hold the three
  servers in that order, `notes` with `fetch` and `search`, and no prompt
  sent.

## `mcp-status.jsonl`

A session on Claude Code 2.1.292, recorded on 8 October 2026 with the same
three servers, flags and empty directory as `mcp-servers.jsonl`, driven over
the control channel: `initialize`, the prompt `/mcp`, then `mcp_status`
(`niobe-2`), `mcp_reconnect` of `notes` (`niobe-3`) and of `broken`
(`niobe-4`), and `mcp_status` again (`niobe-5`), each sent once the one
before was answered. None of it is a model request; the session cost nothing.
Kept are the turn's `init`, cut as in `mcp-servers.jsonl`, and the four
answers whole, with the path of the `notes` server rewritten to
`/repo/notes.py`. The answer to `initialize` is left out: it names the
signed-in account.

What it settles is what the CLI says of a server when asked, and that a
reconnect changes nothing it keeps:

- **`mcp_status` answers `{mcpServers: [...]}`**, a server each in `init`'s
  order, as `{name, status, error, config, scope, source, serverInfo,
  tools}`. `error` is on the two that failed only — `broken` `ENOENT: no such
  file or directory, posix_spawn 'stdio'`, `remote docs` `ECONNREFUSED: Unable
  to connect. Is the computer able to access the url?` — and `serverInfo`
  (`notes` `1.0.0`) and `tools` (`search`, then `fetch`: the server's order,
  where `init` sorts them) on the one that connected only. `scope` and
  `source` are both `dynamic` for a server given with `--mcp-config`.
  `config` is the server's configuration as written — `{type: "stdio",
  command, args}` or `{type: "http", url}` — of which the bridge keeps the
  transport and the command or the address, never `args`, `env` or
  `headers`.
- **`mcp_reconnect` takes `serverName`.** For `notes` it is answered with a
  bare `success`; for `broken`, which cannot start, with `subtype: "error"`
  and the same `error` as the status gives. Nothing the CLI keeps on disk is
  named by either request, and the second `mcp_status` is byte for byte the
  first but for its `request_id`: the reconnect left the servers as they
  stood.
- `tests/stream.rs` folds the recording and expects the session to hold the
  three servers with those errors, scopes, endpoints (`stdio · python3`,
  `stdio · /nonexistent/server`, `http · http://127.0.0.1:9/mcp`) and
  `notes 1.0.0`; one warning, naming `broken` and its error, for the refused
  reconnect; and, with the status read before the `init`, the same servers
  with the tools in `init`'s order.

Enabling or disabling a server (`mcp_toggle`) and signing in to one were not
recorded, since each changes what the CLI keeps past the session — a server
turned off stays off for the next one, and signing in stores a credential —
and Niobe offers neither.

## `hand-written.jsonl`

**Written by hand, not recorded**, for two shapes of the protocol no
recording here holds: the CLI withdrawing a permission prompt with
`control_cancel_request` — which it does when the turn waiting on the answer
is interrupted — and a turn ended by the budget, `result` with subtype
`error_max_budget_usd`. Each line follows the shape the recordings above and
the CLI's own schema give it; the budget line's all-zero `usage` beside a real
`modelUsage` is how the CLI was seen to write one (18 September 2026). They are
here so that the shape inventory in `tests/conformance.rs` names them, and so
that `tests/stream.rs` folds them: the withdrawn prompt is withdrawn from the
session, and the budget's end is a failure that says what stopped the turn.

## `lifecycle.jsonl`

**Written by hand, not recorded**, for two shapes Claude Code 2.1.292 sends
and a short headless session did not: `command_lifecycle`, a top-level `type`
carrying the `command_uuid` the operator's message was sent with and a `state`
of `queued`, `started`, `completed` or `cancelled` — the key as
`queued-prompts.jsonl` recorded it from 2.1.323, where the hand-written lines
first said `uuid` — and `system`/
`permission_check_status`, carrying the `tool_use_id` of the call being
checked and a `status` of `checking` (sent when the permission classifier has
taken more than four seconds) or `done`. The lines follow the shapes in the
CLI's own source, which also adds an `agent_id` to the second inside a
sub-agent. Two live runs under the driver's flags (`--input-format
stream-json`, `--permission-prompt-tool stdio`) sent neither, so a recording
is still wanted. The message is `queued` and `started` before the turn's
`init`, as `queued-prompts.jsonl` recorded a message sent while the CLI is
idle: one queued once a turn is under way is held behind it.

`tests/stream.rs` folds it and asserts the session says nothing about either
shape and still holds the one `Bash` call between them; `tests/conformance.rs`
lists both.

## `queued-prompts.jsonl`

Four prompts sent to one session, two of them while the CLI was busy,
recorded from Claude Code 2.1.323 on 13 November 2026 on Sonnet, headless with
`--input-format stream-json`, each prompt sent with a `uuid` as the driver
sends it:

1. "Use the Bash tool to run `sleep 8`, then reply with exactly the word:
   done", sent while the CLI was idle;
2. "Reply with exactly the word: kiwi", sent once the `sleep` call had
   started;
3. `/compact`, sent once the turn had ended;
4. "Reply with exactly the word: plum", sent once the CLI said it was
   compacting.

The lines are the CLI's own, in the order it printed them. The only edits: the
answer to `initialize` cut to an empty `commands` list and the keys that say
what state the session is in; `commands_changed` cut to an empty list;
`system`/`init` cut down to the keys that say what ran, its `cwd` rewritten to
`/repo`; the path of the CLI's transcript in the compaction's summary
rewritten under `/home/user`; and the sign-in's expiry left out of each
`result`.

What it settles, and what `tests/stream.rs` expects of it:

- **Every prompt is `queued`, then `started`, then `completed`**, each a
  `command_lifecycle` line whose `command_uuid` is the `uuid` the prompt was
  sent with. The line's own `uuid` is the line's.
- **A prompt sent while the CLI is idle is never held**: its `queued` and
  `started` are consecutive lines, before the turn's `init` (prompts 1 and 3).
- **A prompt sent while a call runs is taken into the same turn** (prompt 2):
  `queued` as it arrived, then nothing of it for eighteen seconds until the
  call's `tool_result`, straight after which it is `started` and the next
  request's `status` lists both prompts' ids under `user_message_uuids`. The
  model answers "kiwi" in that turn, which ends with one `result` and
  `queued_turn_count` 0.
- **A prompt sent while compacting waits for the compaction's turn to end**
  (prompt 4): `queued` a second after it was sent, `started` after the
  compaction's `result` and the `/compact`'s `completed`, and answered in a
  turn of its own.

The test expects `Event::PromptTaken` twice — between the call's end and
the "kiwi" reply, and between the compaction's turn end and the "plum"
reply — three turn ends, and no notice or warning.

## `question-answered-while-working.jsonl`

A question sent while the session's agent worked, recorded from Claude Code
2.1.358 on 27 December 2026 on `opus`, which the CLI ran as
`claude-opus-5-6`, headless with the driver's `--input-format stream-json`,
`--output-format stream-json`, `--verbose` and `--include-partial-messages`,
each prompt sent with a `uuid`:

1. "Start two sub-agents in parallel, each in the background: one counts the
   lines of every .py file here, the other lists every TODO comment. Then,
   while they run, run these four shell commands yourself, one after another
   and not in the background, each as its own call: python3 -c "import time;
   time.sleep(12)" four times. Only after all four, give me one short summary
   of everything.", sent while the CLI was idle;
2. "are the subagents running truly in parallel, or they're conflicting for
   resources?", sent eight seconds after the two agents were launched, while
   the first `sleep` ran.

The lines are the CLI's own, in the order it printed them. The only edits: the
answer to `initialize` cut to an empty `commands` list and the keys that say
what state the session is in; the auto-memory path, the messaging socket and
the sign-in's organisation left out; `system`/`init` cut to the CLI's own
tools, agents and commands, with no MCP server, plugin or skill;
`commands_changed` cut to its non-MCP commands; the home directory rewritten
to `/Users/operator`, the scratch directory's two names to `work` and `probe`
and the user id in the CLI's task directory to 501.

What it settles, read off it with `jq`:

- **The question is held, then taken in beside a call's result** (lines 99
  and 102): `queued` while the first `sleep` ran, `started` on the line after
  that call's `tool_result`, as `queued-prompts.jsonl` recorded on Sonnet.
- **The model answers it in a thinking block and writes no text** (line 126):
  the session's next message holds one `thinking` block with words in it —
  "Both reads ran fully in parallel and finished in about 5.7s and 4.3s; I'm
  continuing with the remaining three." — and the message after it the
  second `sleep`'s `tool_use`. Its only `text` is the summary at line 216,
  which does not come back to the question.
- **One turn, ended in one `result`** (line 221): `success`, `num_turns` 7,
  `queued_turn_count` 0.

```sh
jq -r 'select(.type=="command_lifecycle") | "\(input_line_number) \(.state)"' question-answered-while-working.jsonl
jq -r 'select(.type=="assistant" and .parent_tool_use_id==null) | "\(input_line_number) " + ([.message.content[].type] | join(","))' question-answered-while-working.jsonl
jq -c 'select(.type=="result") | {subtype, num_turns, queued_turn_count}' question-answered-while-working.jsonl
```

`tests/stream.rs` expects the words of that thinking block as the session's
reply, after `Event::PromptTaken`, with no narration of the session's after
it and no notice that the turn ended without a reply; the binary's
`tests/answered.rs` types both prompts where they were sent and expects the
transcript to draw them as the agent's reply under the question, live and
folded again.

## `background-agent-outlives-turn.jsonl`

A sub-agent started in the background that is still at work once the turn
that started it has ended, recorded from Claude Code 2.1.358 on 27 December
2026 on `claude-sonnet-5-6`, headless with the driver's `--input-format
stream-json`, `--output-format stream-json`, `--verbose` and
`--include-partial-messages`, one prompt sent while the CLI was idle: "Start
one sub-agent in the background, with run_in_background set, whose whole task
is: run the shell command `sleep 25` with Bash, then reply with the single
word: done. Do not wait for it. As soon as it has started, reply with the
single word: started, and end your turn."

The lines are the CLI's own, in the order it printed them, edited as
`question-answered-while-working.jsonl` is.

What it settles, read off it with `jq`:

- **The first turn ends with the agent still at work** (lines 21, 24 and 37):
  the session's `Agent` call, `task_started` for the agent, and the turn's
  `result` — `success`, `num_turns` 2, "started".
- **The agent works after that end** (lines 39 to 47): its `Bash` call, its
  words "done", and `task_notification` `completed` for it.
- **The CLI starts a turn of its own on the news** (lines 49 and 62): a bare
  `init` that no prompt started, and its `result` — `success`, `num_turns` 1.

```sh
jq -r 'select(.type=="assistant") | "\(input_line_number) \(.parent_tool_use_id // "session") " + ([.message.content[] | .type + (if .type=="tool_use" then ":"+.name else "" end)] | join(","))' background-agent-outlives-turn.jsonl
jq -r 'select(.type=="system") | "\(input_line_number) \(.subtype) \(.task_id // "") \(.status // "")"' background-agent-outlives-turn.jsonl
jq -c 'select(.type=="result") | {line: input_line_number, subtype, num_turns, result}' background-agent-outlives-turn.jsonl
```

`tests/stream.rs` expects the agent spawned before the first `TurnEnded`, its
`Bash` call after it and its `AgentExit` before the second; the binary's
`tests/at_work.rs` types the prompt, folds the first 39 lines and expects the
menu row to read `● 1 agent at work` and the foot to list the agent, then
folds the rest and expects the session idle.

## `wakeup-fires.jsonl` and `wakeup-refused.jsonl`

A wakeup the agent asked the CLI for, recorded twice from Claude Code
2.1.358 on 28 December 2026 on `claude-sonnet-5-6`, headless as
`background-agent-outlives-turn.jsonl` was and edited as it is, one prompt
sent while the CLI was idle: "Call the ScheduleWakeup tool exactly once with
delaySeconds 60, reason "probe", noop false, and prompt "Reply with the single
word: woke." Then reply with the single word: scheduled, and end your turn."
`wakeup-fires.jsonl` ran with the CLI's scheduler on; `wakeup-refused.jsonl`
with `CLAUDE_CODE_DISABLE_CRON=1`, as Niobe starts every CLI unless the user's
config turns the scheduler on.

What they settle, read off them with `jq`:

- **With the scheduler on, the call's report says when it fires** (line 19
  of `wakeup-fires.jsonl`): `scheduledFor` 1798415640000 milliseconds, the
  minute after the one asked for, beside the sentence "Next wakeup scheduled
  for 00:54:00 (in 116s)". The turn ends at line 32: `success`, `num_turns` 2,
  "scheduled".
- **It fires on a `command_lifecycle` of its own** (line 34): `started`,
  `wakeup_source` `loop_wakeup`, `scheduled_for` the same 1798415640000, before
  the bare `init` of a turn no prompt started, which ends at line 45 with
  "woke".
- **With the scheduler off, the CLI refuses the call** (line 22 of
  `wakeup-refused.jsonl`), as an error whose report is its words: "Error:
  Scheduled tasks are turned off in this session, so no wakeup was
  scheduled. Reminders and timed check-ins aren't available here." No turn
  follows the one that asked (line 50).

```sh
jq -c 'select(.type=="user") | {line: input_line_number, r: .tool_use_result}' wakeup-fires.jsonl wakeup-refused.jsonl
jq -c 'select(.type=="command_lifecycle" and .wakeup_source) | {line: input_line_number, state, wakeup_source, scheduled_for}' wakeup-fires.jsonl
jq -c 'select(.type=="result") | {line: input_line_number, subtype, num_turns, result}' wakeup-fires.jsonl wakeup-refused.jsonl
```

`tests/stream.rs` expects `Event::Wakeup` at 1798415640 seconds before the
first `TurnEnded` and a `Wakeup` with none pending between the two, and of
the refused call a failed `ScheduleWakeup` carrying the CLI's words and no
`Wakeup` at all.

## `cut-off.jsonl`

**Assembled, not recorded as a whole**, from a session on Claude Code 2.1.288
(4 October 2026) in which one reply's stream was cut off. What the session
showed, in the CLI's own transcript and in Niobe's store:

- The reply — a thinking block and the text "Writing the six tasks now." —
  arrived as a `message_start`, its text deltas and its `assistant` lines, and
  then nothing: no `message_delta`, no `message_stop`. Its `assistant` lines
  carried 2 input, 8 output, 118,070 cache read and 2,811 cache write tokens.
- About twelve and a half minutes later the CLI carried the same turn on by
  itself, writing a `user` message marked `isMeta` (and `turnCompanion` in its
  transcript): "Your response above was cut off mid-stream. Resume directly
  from where it stops — no apology, no recap. If none of it survived, answer
  the request from the start." Whether the live stream carries that line was
  not seen; the fixture holds it in the shape the transcript gave it, so the
  tests show it is not taken for the operator's prompt if it does.
- The turn's `result.usage` counted the cut reply at the figures on its
  `assistant` lines, on top of every other message's `message_delta`: the
  turn's per-message records fell short by exactly those 2, 8, 118,070 and
  2,811 tokens.

The fixture keeps three of that turn's messages, under their own ids and
request ids and with their own counts: the reply before the cut, the cut reply,
and the first reply after the CLI's prompt. Their content is shortened, the
two complete replies are text rather than the tool calls they were, and the
line framing — `stream_event` envelopes, `content_block_*`, `message_stop`,
the `result` keys — follows `interrupted.jsonl`, recorded from 2.1.287, which
is the release its `init` names. The `result` is written from those counts:
its `usage` is their sum, `modelUsage` restates it for `claude-opus-5-5`, and
the cost on both is the bundled price table's for that model with every cache
write bought for the hour, not a figure the CLI printed. The tests assert no
money from it.

### The arithmetic the tests assert

| message | in | out | cache read | cache write | counted from |
| ------- | -- | --- | ---------- | ----------- | ------------ |
| `msg_011Cfh9Bk1N5bT94HZstUJBU` | 2 | 2,291 | 113,494 | 4,576 | its `message_delta` |
| `msg_011Cfh9DZarQmXXnvywwTKDD` | 2 | 8 | 118,070 | 2,811 | its last `assistant` line |
| `msg_011CfhAAYqEyMTb7iECg8oEr` | 4 | 6,876 | 120,881 | 109 | its `message_delta` |
| the turn's `result.usage` | 8 | 9,175 | 352,445 | 7,496 | |

Counting each message from its `message_delta`, and a message that has none
from its last `assistant` line, reproduces the `result`:

```sh
jq -s -c '
  def counts: {in: .input_tokens, out: .output_tokens,
               read: .cache_read_input_tokens, write: .cache_creation_input_tokens};
  def plus($u): {in: (.in + $u.in), out: (.out + $u.out),
                 read: (.read + $u.read), write: (.write + $u.write)};
  def close: if .open == null then . else .open as $o | .sum |= plus($o) | .open = null end;
  reduce .[] as $line ({sum: {in: 0, out: 0, read: 0, write: 0}, open: null, cut: []};
    if $line.type == "stream_event" and $line.event.type == "message_start" then
      (if .open != null then .cut += [.id] else . end) | close
      | .open = {in: 0, out: 0, read: 0, write: 0} | .id = $line.event.message.id
    elif $line.type == "assistant" and .open != null then .open = ($line.message.usage | counts)
    elif $line.type == "stream_event" and $line.event.type == "message_delta" then
      .open = null | .sum |= plus($line.event.usage | counts)
    elif $line.type == "result" then
      (if .open != null then .cut += [.id] else . end) | close
      | .reported = ($line.usage | counts)
    else . end)
  | {per_message: .sum, reported, cut}' cut-off.jsonl
```

prints `per_message` and `reported` both as 8 in, 9,175 out, 352,445 cache
read and 7,496 cache write, and `cut` as `["msg_011Cfh9DZarQmXXnvywwTKDD"]`.
Without the cut reply, the messages come to 6 in, 9,167 out, 234,375 cache
read and 4,685 cache write.

## `api-errors.jsonl`, `api-errors-transcript.jsonl`

One session of six turns, recorded from Claude Code 2.1.296 on 9 October 2026
on both carriers: the live stream under the driver's flags (`--input-format
stream-json --output-format stream-json --verbose --include-partial-messages
--permission-mode default`, plus `--setting-sources project --model
claude-sonnet-5`), and the transcript the CLI kept of it.

**The requests went to a stand-in for the API, not to Anthropic's.** The CLI
was pointed at a local server with `ANTHROPIC_BASE_URL` and a placeholder
`ANTHROPIC_API_KEY`, and `CLAUDE_CODE_MAX_RETRIES=2`. The server answered by
the operator's words: `Say hello.` with a one-word reply; `RETRY please` with
a `529 overloaded_error` twice and then the reply; `REFUSE this` with a reply
whose `stop_reason` is `refusal` (twice, since the CLI asks once more after
its safeguards stop a reply); `FAIL now` with a 529 on every attempt; and
`DENIED now` with a `400 invalid_request_error` the CLI files as
`billing_error`. `/context` made no request. The project's settings ran a
`Stop` hook and a `UserPromptSubmit` hook that each echo a word. So the
tokens, costs and model names are the stand-in's and the CLI's arithmetic on
them, and the tests assert no money from either file; what the recording is
for is which `system` messages the CLI writes, on which carrier, around a
failing request. Nothing else was provoked this way that a real account could
not produce: a request that is retried, one that is refused, one that runs out
of retries.

The edits: in `api-errors.jsonl`, `system`/`init` cut down to the keys that
say what ran, with its `cwd` rewritten to `/repo`, and the answer to
`initialize`, `system`/`status`, `content_block_start`, `content_block_stop`
and `message_stop` left out. In `api-errors-transcript.jsonl`, only the
`user`, `assistant`, `system` and `cost-state` records kept — the
`attachment` records alone were 215 KB of skill and tool listings — with
every `cwd` rewritten to `/repo`. The lines kept are the CLI's own.

### Which `system` subtypes each carrier holds

| subtype | live stream | transcript | what the bridge does |
| ------- | ----------- | ---------- | -------------------- |
| `init` | every turn | — | read |
| `api_retry` | 4 | — | an error entry per retry: the status and the CLI's kind of failure, the attempt and the wait |
| `api_error` | — | 4 | the same entry, with the CLI's own sentence for the failure (`error.formatted`) |
| `informational` | 1 | 1 | shown in the CLI's words at its `level`: `notice` a notice, `warning` or `error` a warning |
| `model_refusal_no_fallback` | 1 | 1 | a warning naming the model, and the API's category and words where it gave them |
| `stop_hook_summary` | — | 2 | passed over in the transcript: the hooks ran and nothing failed |
| `local_command` | — | 1 | the command's output, a notice, as the user-turn form it replaced is read |

The live stream carries the retries under another name than the transcript:
the CLI writes `api_error` for itself and sends the operator `api_retry`,
with `attempt`, `max_retries`, `retry_delay_ms`, `error_status` and `error`
(its kind of failure — `overloaded`) but no sentence. The `/context` turn is
on the live stream as a `<synthetic>` reply and a `result`; neither hook is.
The request that ran out of retries and the one the API refused outright end
the same way on both carriers: a `<synthetic>` reply in the CLI's words, which
the live `result` repeats with `is_error: true`. The bridge reads each as the
turn's failure, one error entry in those words on both carriers, and not as a
reply: the transcript has no `result` to say it, and a live turn would
otherwise show the words twice.

**Not observed on the live stream**, from Claude Code 2.1.296, though the
transcripts on the machine this was written on carry them: `turn_duration`,
`away_summary` (a recap written for an operator who stepped away from the
CLI's own screen), `scheduled_task_fire` (a `/loop` or scheduled prompt
firing) and `agents_killed`. The transcript reader passes over
`turn_duration`, `away_summary` and `agents_killed` and shows
`scheduled_task_fire` as a notice, each with its reason in `transcript.rs`;
on the live stream any of them would arrive as the one notice a subtype
nobody has read gets.

### What the tests assert

The four retries, in order, from either file:

```sh
jq -c 'select(.subtype == "api_retry") | [.error_status, .error, .attempt, .max_retries, .retry_delay_ms]' api-errors.jsonl
# [529,"overloaded",1,2,544]
# [529,"overloaded",2,2,1234]
# [529,"overloaded",1,2,592]
# [529,"overloaded",2,2,1141]
jq -c 'select(.subtype == "api_error") | [.error.formatted, .retryAttempt, .maxRetries, .retryInMs]' api-errors-transcript.jsonl
# ["529 Overloaded",1,2,544]
# ["529 Overloaded",2,2,1234]
# ["529 Overloaded",1,2,592]
# ["529 Overloaded",2,2,1141]
```

Each wait is shown to the tenth of a second, rounded half up: 0.5, 1.2, 0.6
and 1.1 s. `tests/stream.rs` folds the live file and asserts those four
entries, the refusal of `claude-sonnet-5`, the banner as a notice, and no
notice that a subtype could not be read; `tests/transcript.rs` folds the
transcript and asserts the same entries in the CLI's sentence, and that its
only notices are the banner and the output of `/context`.

The stand-in closed every message with a `message_delta` that counts the
output alone, and the CLI passed it on as it came; the prompt is counted
only in the `message_start`, and the CLI's `result` bills it all the same:

```sh
jq -c 'select(.event.type == "message_start") | .event.message.usage.input_tokens' api-errors.jsonl
# 10   (each of the four messages)
jq -c 'select(.event.type == "message_delta") | .event.usage' api-errors.jsonl
# {"output_tokens":5}   (each of the four)
jq -c 'select(.type == "result") | [.usage.input_tokens, .usage.output_tokens]' api-errors.jsonl
# [10,5]
# [10,5]
# [20,10]
# [0,0]
# [0,0]
# [0,0]
```

So `tests/stream.rs` asserts that the messages add up to every `result`'s
`usage` with no `TurnTotalDiffers`, that each message is filed at 10 input
and 5 output tokens, and that the context the meter reads after each is the
10-token prompt rather than nothing.

## `prompt-suggestion.jsonl`

Three turns on `claude-sonnet-5-5`, recorded from Claude Code 2.1.333 on 2
December 2026 under

```sh
claude -p --input-format stream-json --output-format stream-json --verbose \
  --include-partial-messages --setting-sources project --model sonnet \
  --permission-prompt-tool stdio
```

in an empty directory, the driver's own flags, with the session opened by an
`initialize` request carrying `"promptSuggestions": true` and every
permission prompt allowed. The prompts were: create `hello.py` printing hello
world; add a `greet(name)` function to it and call it from `main`; add a
docstring to `greet`. The lines are the CLI's own. The only edits: the answer
to `initialize` and `system`/`commands_changed` left out, since they hold the
account's sign-in and the machine's commands; `system`/`init` cut down to the
keys that say what ran; `system`/`status`, `content_block_start`,
`content_block_stop` and `message_stop` left out, because the bridge reads
none of them; and the working directory rewritten to `/repo`.

It exists for the two `prompt_suggestion` lines, each a second or so after a
turn's `result`:

```sh
jq -c 'select(.type=="prompt_suggestion") | .suggestion' prompt-suggestion.jsonl
```

| After turn | `suggestion` |
| ---------- | ------------ |
| 1 | none: the CLI guesses nothing while the conversation has fewer than two replies |
| 2 | `run it` |
| 3 | `run hello.py` |

Each guess is a request of its own on the session's model, which no turn's
`message_delta` counts and the CLI bills into its running totals, so the
`result` after it reports it. Each `result`'s own `usage` against the
difference its cumulative `modelUsage` made:

```sh
jq -c 'select(.type=="result") | [.usage.input_tokens, .usage.output_tokens,
  .usage.cache_read_input_tokens, .usage.cache_creation_input_tokens,
  (.modelUsage[] | [.inputTokens, .outputTokens, .cacheReadInputTokens,
  .cacheCreationInputTokens, .costUSD])]' prompt-suggestion.jsonl
```

| Turn | `usage` (in, out, read, write) | cumulative `modelUsage` | difference beyond `usage` |
| ---- | ------------------------------ | ----------------------- | ------------------------- |
| 1 | 4, 149, 33,982, 19,848 | 4, 149, 33,982, 19,848 | none |
| 2 | 6, 236, 66,778, 290 | 10, 385, 100,760, 20,138 | none |
| 3 | 6, 186, 67,460, 219 | 522, 575, 201,858, 20,443 | 506, 4, 33,638, 86 |

The third row's difference is the guess after turn 2. The `message_delta`
counts add up to the three turns' `usage` (16, 571, 168,220, 20,357), and the
guess after turn 3 is in no `result` the recording holds. The last
`total_cost_usd` is $0.1087518.

`tests/stream.rs` folds it and asserts the two suggestions and no notice or
warning, that the session offers `run hello.py` after its three turns, and that
its totals are the last cumulative `modelUsage` whole — 522, 575, 201,858,
20,443 and $0.1087518 — the guess after turn 2 included and the one after turn
3 in none of them; `tests/conformance.rs` lists the shape. Each guess is owed
for from the line that brings it until a `result` settles it, so the
translator's unit test folds the recording line by line, nothing read after
its end — as a shell that quits reads nothing more — and finds the session's
figure a floor after each guess and whole after each `result`, and the last
guess, which no `result` follows, owed under `claude-sonnet-5-5`, the id the
bills name.

## `resumed-agent.jsonl`

One sub-agent spawned, finished, and sent another message, recorded from
Claude Code 2.1.345 on 12 December 2026 with `claude-sonnet-5-5` and the agent
on `claude-haiku-5-5`, in an empty directory. Two prompts: spawn an agent in
the background that echoes `one`; once it has finished, send it a message to
sleep three seconds and echo `two`. The lines are the CLI's own. The only
edits: `system`/`init` cut down to the keys that say what ran;
`system`/`commands_changed`, `system`/`thinking_tokens` and
`rate_limit_event` left out, since they hold the machine's commands or
nothing the recording is for; and the paths rewritten to `/repo` and
`/tmp/tasks`.

It exists for how the CLI reports an agent at work a second time. Its task id
stays, `a7a2689a8a483bdf3`, and its own messages go on naming the `Agent` call
that spawned it, but `task_started`, `task_progress` and `task_notification`
name the `SendMessage` call:

```sh
jq -nc --argjson calls \
  '["toolu_01452RiiCM1aJMxeGyqPYd8K", "toolu_01TxT4Lc74vHBmEziF11Sff3"]' '
  foreach inputs as $l ({calls: 0};
    .calls += ([$l | select(.type == "assistant") | .message.content[] |
                select(.type == "tool_use")] | length) |
    .said = ($l |
      if .subtype == "task_started" and .task_type == "local_agent"
      then "at work under " + .tool_use_id
      elif .subtype == "task_notification" and (.tool_use_id | IN($calls[]))
      then .status else null end);
    select(.said) | [.calls, .said])' resumed-agent.jsonl
```

| Calls made | What the CLI said of the agent |
| ---------- | ------------------------------ |
| 1 | at work under `toolu_01452RiiCM1aJMxeGyqPYd8K`, the `Agent` call |
| 3 | completed |
| 5 | at work under `toolu_01TxT4Lc74vHBmEziF11Sff3`, the `SendMessage` call |
| 7 | completed |

`tests/stream.rs` folds it and asserts one agent running from call 1 to 3 and
from 5 to 7, and none otherwise; and, read from the `SendMessage` call on, as
a CLI started again on the conversation would send it, the same agent running
from call 1 to 3, counted from there.

## `logos-decide.jsonl`

A `niobe -p "Record the decision"` session on Claude Code 2.1.357, recorded on
25 December 2026 through `NIOBE_STREAM_DIR`, in a git repository where
`logos init` had run, with Logos' MCP server (`logos mcp`) handed to the CLI by
`--mcp-config` under the name `memory`, and `--allow mcp__memory__decide`. The
CLI was the real one; the model was a stand-in Messages API on the loopback
interface, answering the prompt with one call to the server's `decide` and then
the text `Recorded.`, so the session cost nothing and no account was signed
in. Kept are the CLI's output lines from the turn's first `command_lifecycle`
on; the answers to `initialize`, `get_usage` and `get_settings` are left out,
since they hold the machine's commands and settings files. The repository's
path is rewritten to `/repo`, the binary's to `/usr/local/bin/logos` and the
CLI's memory directory to `/home/.claude/projects/-repo/memory/`.

It exists for which server is Logos': the operator's name for it is `memory`,
and only the answer to `mcp_status` says what it calls itself:

```sh
jq -rc 'select(.type == "control_response") | .response.response.mcpServers[]? |
        [.name, .serverInfo.name]' logos-decide.jsonl
jq -rc 'select(.type == "assistant") | .message.content[] |
        select(.type == "tool_use") | [.name, .input.what]' logos-decide.jsonl
jq -rc 'select(.type == "user") | .message.content[] |
        select(.type == "tool_result") | [.tool_use_id, (.is_error // false)]' logos-decide.jsonl
```

| Server named | Calls itself | Call | Decided | Failed |
| ------------ | ------------ | ---- | ------- | ------ |
| `memory` | `logos` | `mcp__memory__decide` | Keep area a plain product of its sides. | no |

`tests/stream.rs` folds it and asserts the call's end carries that decision and
the session keeps it as the agent's own; `niobe-cli`'s `tests/read_back.rs`
holds that a store read back keeps it too.
