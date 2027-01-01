<!--
SPDX-License-Identifier: Apache-2.0
Copyright (c) Viacheslav Shynkarenko
-->

# Niobe

A terminal coding agent that keeps you aware of what is being built and how: what the agent
did, decided and touched, what it is doing now and what it cost, on screen while it happens.
Every cost figure is either one the backend reported or labelled as an estimate; where there
is no figure, the screen shows an em dash. [`docs/figures.md`](docs/figures.md) says what each
label and mark means.

![Niobe in the cyber theme: the agent's replies with its calls summed up between them, a
failed test run, and beside them the plan's windows and the tokens, the branch and the working
tree as a tree of its directories, and the sub-agent and the tools at work](crates/niobe-tui/tests/snapshots/cyber-120x30.svg)

The same session in the other themes — `classic`, `neo`, `stellar` and `nexus`, chosen with
`--theme`:

| classic | neo |
| --- | --- |
| ![classic](crates/niobe-tui/tests/snapshots/classic-120x30.svg) | ![neo](crates/niobe-tui/tests/snapshots/neo-120x30.svg) |
| **stellar** | **nexus** |
| ![stellar](crates/niobe-tui/tests/snapshots/stellar-120x30.svg) | ![nexus](crates/niobe-tui/tests/snapshots/nexus-120x30.svg) |

These pictures are drawn by the shell's own snapshot tests, so they show what the code draws
today, on a terminal that draws 24-bit colour. Where the terminal draws only the sixteen
colours it names, every theme is drawn in those, and your scheme decides what they look like.

Niobe drives the official `claude` CLI as a subprocess, so a session runs on whatever that CLI
is already signed in with. Niobe never reads the CLI's credential files and opens no network
connection of its own: the helper the installer leaves beside it checks for a newer release once a
day, and `gh` lists pull requests only where you turn that on. Profiles for the `codex` CLI can be written, but that bridge does not start
the CLI yet, so a session under one has nowhere to send a prompt and says so.

## What Niobe is, and is not

Niobe keeps the official harness and adds awareness: the `claude` CLI does the work, and Niobe
draws what it did, decided and touched, and what that cost, while it happens, without asking you
to approve every step.

It is not an IDE, not a proxy in front of a provider, and not a new agent loop: it starts the
CLI you already have and reads what the CLI says. It does not read the CLI's credential files,
set a user agent or open a connection of its own; [SECURITY.md](SECURITY.md) names the check
that enforces each of those.

It is not Claude Code's own screen either. The CLI it drives says `/vim`, `/terminal-setup`,
`/statusline`, `/privacy-settings`, `/upgrade`, `/plugin`, `/add-dir` and `/tasks` are not
available there, and Niobe does not draw them in their place. `/fast` is refused by the CLI to a
session it is driven in. Claude Code's names for what Niobe has its own of open Niobe's views
instead: `/status` the settings, `/permissions` the standing answers, `/export` the transcript
export, `/bug` the bug report, and the rest F1 lists. `/login` runs the CLI's own sign-in in the
session, under the profile's settings and environment, so a login that expired mid-session is
renewed without leaving it; the transcript says so where a request fails for want of one. A
command the CLI does not list, such as `/todos`, is held on the first Enter, since the CLI would
hand it to the model as text and spend a turn.

## Install

On macOS (arm64, x86_64) or Linux (x86_64, arm64):

```sh
curl -fsSL https://github.com/niobe-dev/niobe/releases/latest/download/install.sh | sh
```

The script puts `niobe` in `~/.local/bin` and, beside it, the `logos` binary of
[Logos](https://github.com/niobe-dev/logos) of the same version — niobe `x.y.z` comes with logos
`x.y.z`, and every niobe release has its Logos release — each checked against the SHA-256 published
beside its archive. The two are installed together or not at all: where `logos` cannot be fetched,
checked or run, or says another version, nothing is installed and the script says why.
`NIOBE_INSTALL_DIR` puts them elsewhere and `NIOBE_VERSION` picks a release; a `logos` already on
your `PATH` somewhere else is left as it is, and named where it comes first. It edits no shell
profile and asks for no `sudo`.

Niobe keeps itself up to date. Once a day, as it opens, it asks for the newest release and, where
that is newer, installs it over the binary on disk; the session already running goes on with the
copy it started from, says so, and the next start runs the new one. Logos is updated with it, to
the same version. The download goes through `niobe-update`, a short script the installer leaves
beside `niobe`, and is checked against its SHA-256 as the first install was; niobe's own binary
reaches no address but the backends'. `niobe update` updates now. To turn the daily check off, put

```toml
[update]
auto = false
```

in `~/.config/niobe/config.toml` (a repository's config cannot turn it on or off), or set
`NIOBE_NO_UPDATE=1`, as a CI job would. A niobe installed by Homebrew is updated by
`brew upgrade niobe`, and one built from source is left as it is.

On Windows, run the same line inside WSL: Niobe has no native Windows build yet, and under WSL it
is the Linux binary.

You need the [`claude` CLI](https://code.claude.com/docs/en/setup) installed and signed in.

## Use

Run `niobe` in a repository. Type a prompt and press Enter; Shift+Enter (or Ctrl+J) opens a new
line, F1 lists the keys, Shift+Tab changes the permission mode and Ctrl+Q quits. The session
draws what you send as a messenger does, on the right in a bubble of its own, and an answer you
give a question the agent asks stays there the same way, with the question quoted in it.

On a terminal at least 100 columns wide, a column beside the session shows what it stands at.
Usage has the plan's windows or the money, the tokens by model and the context. Under each
window is how long it has until it resets, how fast it has been used since it began, and whether
it lasts to the reset at that pace or when it would run out, marked `~` as an estimate. Changes has the
branch, the commits made since niobe opened — those not pushed listed, the pushed and the merged
each folded to a row that counts them — and the working tree as a tree of its directories,
each of which Enter folds once Tab has put the keyboard in the pane; Enter on a file there, or on a
commit, opens what changed in it in a dialog. The View menu hides and shows each.

What is at work is drawn at the foot of the session, under the line that says what the turn is
doing: each shell command running — with how long it has run and, where the same command ran to
the end earlier, a bar of this run against that one, marked as an estimate since the backend
reports no progress of its own — and each sub-agent running, with what it is doing, its model
and how long it has run. An agent the session started as a program of its own, a
`claude -p` in the background of a shell command, is listed with them by its prompt, read off the
machine's process list; what it is doing is not known, and what it spends is not in the session's
figures. A command the backend moved to the background stays listed,
under `still running`, after the turn that started it ends, and so does a process a command left
running once it came back — a server or a simulation started with `&` inside `( … )` — read off the
same list, until it ends; the menu row says how many, rather than calling the session idle.

`/btw <question>` asks the agent a side question while it works, without stopping or steering it:
the CLI answers it from the conversation as it stands, in a request of its own the conversation
never takes in, and the answer opens in a dialog. `p` there puts the question and the answer in the
prompt, for you to say what the agent is to do with them and send; nothing reaches the agent until
you do. `/btw` alone opens the last answer again. The CLI reports no figure for a side question of
its own: what it cost is in the session's figures from the CLI's next report, and owed until then.

At a question the agent puts to you, `?` asks about it the same way, without answering it or closing
it: the side question carries the whole question, its answers and what each means, and what you
asked about it before, and what you are told is drawn in the question's frame under its answers,
which stay there to choose. Once something you asked was answered, `r` hands the agent what you asked
and were told and has it put the question again. What you asked and were told stays in the
transcript ahead of your answer.

F3 (or Esc then 3) opens the Editor: the repository's files as git lists them, in a tree beside
the file open, highlighted in its language — a Markdown file's fenced code in the language each
fence names. Enter in the tree opens a directory or a file, Ctrl+P
opens one by a few letters of its path, `:42` there goes to a line, and Ctrl+F finds in the file.
A file opens to be read, and the foot of its pane says `VIEW`: what is typed changes nothing, and
Tab moves between the tree and the file. `e` edits it where it is drawn, the foot then saying
`EDIT` — typed into, Shift and the arrows selecting, Ctrl+Z and Ctrl+Y undoing and doing again,
Ctrl+C, Ctrl+X and Ctrl+V copying, cutting and pasting, Tab indenting and Ctrl+/ commenting — and
Esc goes back to reading it. Ctrl+S saves it, but only where it still holds what it was edited
from: where the agent changed it meanwhile, nothing is written, and the Editor asks whether to
compare the two, write over the change or take it. Quitting, or opening another session, with
edits unsaved asks first. Ctrl+B moves between the tree and the file while Tab indents; Alt+← and
Alt+→ (or Alt+b and Alt+f) step through the files open, and Ctrl+W, or a click on the `×` after
a file's name, closes one — iTerm2's own tab keys are Cmd chords, which never reach it. A PNG or a
JPEG opens as its picture, with its size in pixels and in bytes under it, where the terminal draws
24-bit colour. The session runs on meanwhile, and a question it waits on is said at the file's foot, with the keys
that reach it, and marks the Session's key on the bar in the theme's warning colour; Esc in the
Editor's tree stops a running turn, but not one waiting on a question, and Esc in a file stops none. F2 goes back to the Session, and
Ctrl+L flips between the two. What the agents are doing is marked as it happens: a file or
directory being edited carries `✎` and the agent's tag, one being read or searched `»`, and the
file's name takes the colour of what is being done to it, so the files being worked on now read
apart from the ones already changed; a folded directory carries the glyph of the most the agents
under it are doing. Every file the working tree changed says `+12 −3`, the lines it added and
removed since the last commit, and a folded directory what the files under it add up to; `c` in the
tree lists only those files, and `c` again every file. The agents at work are listed under the tree
with what each is doing and for how long. Each line that is new or changed since the last commit is
barred beside its number, its number in the added colour — the session's own lines with the
heavier bar, while they still hold what the session wrote, and where one no longer does, the file's
head says some changes are not located. Lines only taken out leave no line to mark, and are not
marked. A file open is read again when it
changes, keeping your place, and the lines that changed flash for a moment; `f` follows the agents,
opening whichever file the newest call works in, at the first line the session changed there.

F4 (or `/logos`) opens the Logos view, where [Logos](https://github.com/niobe-dev/logos) is
installed. It opens on what the repository is made of: its components, each a box that says what it
is for, laid out above the ones it uses. The names and what each is for come from
`.logos/structure.toml`, which you or an agent write and review like code; the lines between them
are read off the code, and the view says where the file no longer fits it. Without that file, the
components are the packages the manifests name, and inside one the modules, put into groups by the
uses between them. Enter goes into a component, then a module, then the types and functions in it,
and Backspace back out. Beside it is what the component chosen is for, what it uses and what uses
it, each a bar beside its count, and what it holds. `f` turns to the folders and files instead.

The arrows choose a box, and each is coloured by what Logos knows of it: the tokens shared out to
it or the lines changed, and in the code graph the bug fixes or the decisions too, `c` turning
between them. For a part of the code, the panel shows its
decisions, the work done on it, and the tokens each model spent on it. The work is a bar for each
type of work, as long as the lines its commits added and removed, then the agents' own edits. The
tokens are a bar for each model, the most first, shared out among the places each turn worked on —
an estimate, with the cache reads said beside the bar and in none of it. `d` shows the detail:
every decision with why, and each model's tokens by kind.

`w` takes a decision back, for one you no longer hold. It lists the part's decisions, ↑↓ choose one,
and before anything is done it says what becomes of the decision's file: one no commit holds is
deleted, and one a commit holds is left as it is, with a withdrawal recorded beside it. Enter
withdraws it and Esc keeps it, and the part is read again once Logos has answered.

Niobe works out no figure there; one Logos did not read is an em dash. Each answer comes from the
`logos serve` the session already runs, never waited on, and nothing is written into the repository
to read it: only `w` changes what Logos keeps. Without Logos, the view says so and where it is installed from.

The Editor asks Logos too. A line where a part with a decision recorded on it starts carries `◆`
beside its number, in the accent; `◇`, dim, where every decision there may be someone else's,
committed under an email that is not yours. The marks are read as a file opens and again once a
save is written, and move with the lines as you edit. `l` in a file being read opens the card of
the part under the cursor beside the file: the same four facets, for the narrowest part Logos finds
holding that line. Without Logos, the Editor says once that no decisions are marked, and draws
nothing.

F5 (or `/terminal`) opens the Terminal view: your own shell, `$SHELL` as a login shell, on a
terminal of its own in the repository, for what the agent says to run in another window — a
server, a watcher, a sign-in that asks for a code. Full-screen programs run in it. Every key goes
to the shell, Ctrl+C, Ctrl+Z, Ctrl+L and Esc included, but the F-keys and Alt with a digit, which
stand for an F-key where the machine takes those; F2 goes back to the Session. It keeps running
while another view is on screen, Enter starts it again once it has ended, and the session's end
hangs it up and ends what is left in its session. What it prints is read into a screen Niobe
draws itself, so nothing it prints acts on your terminal, and what you type there is not handed
to the agent.

With no config file naming a profile it runs the `claude` on your `PATH` with that CLI's own
settings — the first executable one found in a directory `PATH` names by an absolute path, an empty
or relative entry passed over, since the CLI starts in the repository, where such an entry would
find a `claude` the clone commits, as every program niobe starts by name — `git`, `ps`, `gh`, the
clipboard's — is found, and handed a `PATH` without those entries — under a profile it calls `claude`; the `[permissions]` rules niobe writes into the
repository's `.niobe/config.toml` when you answer a question for good leave it running. `niobe --help` lists the commands, the config keys and the keys the
shell answers to; `niobe sessions` lists the sessions you can carry on with
`niobe --resume <id>`, the one used last first, and `niobe --resume` alone opens the shell on that
list to choose one.

A turn that spends more than three times the tokens the session's earlier turns averaged is
named in the transcript when it ends, with how many times the average it spent.
A turn that changed files without an edit call saying so — a `sed` or a formatter run through the
shell — names them when it ends, read from git, so the session's own edit figures are not taken
for the whole of what it changed.

To choose how a backend is run, write a profile in `~/.config/niobe/config.toml`. A user's
config file, or a repository's that defines a profile, replaces the implied profile, so name the
one you want as the default:

```toml
default_profile = "personal"

[profiles.personal]
backend = "claude"
```

`niobe doctor` checks that the `claude` CLI is installed and signed in, which `logos` is
installed, the config, the models the newest session ran that the price table does not know, and the
terminal, and says how to fix what is not; `niobe doctor --json` prints the same for an issue.
`niobe prices` lists the bundled price table, each rate with the day it took effect. A model
released after your niobe was built reads "unpriced" until it is listed: put its published rates
and context window, in the same shape as the bundled `prices.toml`, in
`~/.config/niobe/prices.toml`, which is laid over the bundled table and named beside each row it
sets.
`niobe profiles` lists the profiles in force and, where none is written, the three lines that
make the implied one explicit.

`niobe -p "fix the failing test"` runs one turn with no terminal, for a script or a CI job, and
prints the reply. The `[permissions]` rules answer the calls they allow and every other call is
refused, and the session is saved like any other. It exits 0 when the turn finished, 1 when it
failed and 3 when it stopped on its `--budget`, so a job can tell "this cost too much" from "this
did not work". Stopped by SIGTERM, as a job's timeout does, or by Ctrl+C, it asks the agent to
stop the turn, saves what the turn spent, reports the turn as failed and then ends by that
signal, which a shell reads as 143 or 130. `--json` prints the outcome, the reply and the spend in the shape
[`schema/print.schema.json`](schema/print.schema.json) publishes. A GitHub Actions step that puts
the cost in the job summary:

```yaml
- name: Ask niobe
  run: |
    status=0
    niobe -p "fix the failing test" --budget 2 --json > turn.json || status=$?
    jq -r '"**niobe** \(.outcome) · \(.tokens.total // "—") tokens · $\(.cost.reported_usd // "—")"' \
      turn.json >> "$GITHUB_STEP_SUMMARY"
    exit $status
```

`niobe bench bench/` runs each task of a suite as its own `-p` turn, in a copy of the files the
task starts from, and judges it by the task's own check. It prints the pass rate, the tokens and
time each turn took, and where each left the five-hour window. `--json` prints it in the shape
[`schema/bench.schema.json`](schema/bench.schema.json) publishes. [`bench/`](bench/README.md)
holds twenty small tasks to compare one profile or setting against another; `--ab terse` runs
the suite without terse replies and then with them, and sets the two side by side. Each turn may
edit and write files inside its copy, but for the dot-named entries at its root that the CLI
and Niobe run with, such as `.claude/`; `--allow "Bash(python3 *)"` gives it more, for that run
alone, as `--allow` does for `-p`.

`terse = true` at the top of a config asks each new conversation for terse replies, with code,
commands, paths, errors and security warnings kept whole, and `--terse on|off` switches it for one
run. It is off by default. On the bench it cut output tokens by 14% with every task still passing.

Each new conversation in the shell is asked to state the choices it makes — work left out of scope,
one approach taken over another — on a line that opens `DECISION:`. The project overview —
`niobe overview`, or `o` in a side pane — lists them, marked as the agent's own account of its
reasoning, which it may have wrong. Where [Logos](https://github.com/niobe-dev/logos) is installed
and its MCP server connects as the session starts, Niobe leaves the request out and Logos' own
instructions ask the agent to record each decision with its `decide` tool instead, so it is asked
once; the overview lists those too, beside the `DECISION:` lines, where the call succeeded. Which
server is Logos' is what the server calls itself, whatever you named it. Logos records each with
the Niobe session and the model that made it. In a repository that keeps Logos' records, each
commit that appears on the branch while a session runs is told to Logos with that session, which
`logos history` names beside the commit. `decisions = false` at the top of a config stops Niobe
asking, and Logos' instructions then ask for none either; `niobe -p` never asks.

Each new conversation in the shell is also asked to put what it waits on to you with the question
dialog, after the work that does not turn on the answer, and to start any question it asks in its
reply instead with `QUESTION:`, again each time it says it is still waiting. The rule above the
prompt counts the ones you have not answered, and `/questions`, or Session › Questions asked…,
lists them in the agent's own words, the one under the cursor in full. Enter puts
`Your question: …` and `My answer: ` in an empty prompt for you to finish and send, and the list
marks the question answered. `niobe -p`, which has nobody to ask, is not asked.

The Usage pane says what the agent's work has taken from the machine: how busy the `claude`
process and everything it started keep the machine's processors now, the share of the machine's
memory they hold now and how much that is, and how much the repository's directory has grown
since the session began — build output included, Niobe's own `.niobe/` not. `niobe resources`
adds the CPU time they have used and the most memory they were seen holding.
So that a build's compilers and a test run's binaries, which mostly end between two readings, are
counted, the CLI runs each shell command through `niobe` (`CLAUDE_CODE_SHELL_PREFIX`), which runs
it in the shell the CLI would have and says what it took as it ends; a prefix you set yourself
still wraps each command. Each new conversation is told it can read these figures with
`niobe resources` and asked to be sparing with the machine: build and test what a change touches
before everything, stop what it leaves running. `resources = false` at the top of a config turns
both off, and the CPU time `niobe resources` reports is then only what was seen running, marked
`at least`. A `CLAUDE_CODE_SHELL_PREFIX`
a settings file's `env` sets takes the CLI's commands out of Niobe's reach, with the same result.
How much the words save is not measured yet.

A command typed after `!` in the shell runs in your own shell, and once it ends and no turn is
running, the agent is sent the command, how it ended and the last 30,000 bytes of what it
printed, as a turn of its own, so it carries on from the result; the transcript says so under the
command, with how many bytes went. `hand_commands = false` at the top of a config keeps what your
commands print from the agent. A repository's config can turn it off, and can turn it back on only
once you have trusted it.

```toml
[changes]
pull_requests = true
```

in your own `~/.config/niobe/config.toml` lists the checked-out branch's pull requests in the
Changes pane — open, draft, merged or closed — under a header counting the open and the merged.
They are asked of GitHub by the official `gh` CLI with its own sign-in, for a branch whose upstream
is on `github.com`, once its upstream is known and again after each commit and push, and every two
minutes otherwise. Besides fetching its own updates, this is the one network call Niobe makes that
is not a backend's, so it is off by default, and a repository's config can turn it off but never on, even once trusted.

```toml
[claude]
scheduled_tasks = true
```

in your own config lets the `claude` CLI run its scheduler: the tasks in a repository's
`.claude/scheduled_tasks.json`, `/loop` and the model's `CronCreate` tool. It is off by default,
and every `claude` Niobe starts gets `CLAUDE_CODE_DISABLE_CRON=1`: the CLI fires each task in that
file as a turn nobody typed and reads the file again whenever it changes, so a branch checked out
or pulled mid-session could otherwise run what it likes, unasked, every minute. While it is off,
`/loop` and scheduled tasks do nothing in Niobe, and the model is not offered `CronCreate`, so an
agent asked to schedule something has no tool to do it with. A repository's config can turn it
off but never on, even once trusted. With it on, the schedule and `.claude/loop.md` join the trust
question, and the CLI still starts with the scheduler off until they and the rest of the
repository's settings are trusted — but a task a pull or a checkout writes into the schedule
mid-session fires without being asked about, since the CLI rereads the file while it runs. The
variable is all that keeps the scheduler off, and a settings file the CLI loads can set it back
through its `env`: your own `~/.claude/settings.json`, managed settings, a profile's `settings`
or `--settings`, and, once you have trusted them, the repository's `.claude/settings.json` or
`.claude/settings.local.json`, whose `env` row in the question shows it. Where a settings file
inside the repository that it hands the CLI, or JSON a profile hands `--settings`, names the variable, with any value, the schedule and
the loop prompt are shown in the question beside it whatever this switch says; one outside it is
yours, and is not read. Once such a file turns the scheduler
back on, it runs whatever this switch says, and the same mid-session gap applies.

`trim = true` at the top of a config has the agent read a cargo command's output without cargo's
build progress and the tests that passed. Every failure, panic, compiler error and `test result:`
line is kept, and the whole output is written to `.niobe/trim/` and named under what the agent
reads, so it can read the rest when it needs to; the hook deletes those files fourteen days after
they were written. It is off
by default. On the cargo runs recorded in
[`crates/niobe-core/tests/fixtures/trim/`](crates/niobe-core/tests/fixtures/trim/README.md) it
left 7% of the bytes, before the line it adds saying where the rest is. Only a command that
succeeds is trimmed: the `claude` CLI hands a failing one
to the agent as it is, and lets no hook change it. A command succeeds on the status of its last
part, so a failing test run piped into `tail`, or followed by `; echo done`, is trimmed too, and
keeps every failure line. A command RTK already filtered is left alone,
and so is one that hands cargo's output to `grep`, `sed`, `awk`, `perl` or another program that picks
lines out by what they say: every line left is one the agent asked for.
The whole output stays under `.niobe/trim/` for fourteen days, named in the note the agent reads.
The hook reaches the CLI through a copy of the profile's settings with the hook added, which is
kept outside the repository, in a directory of the session's own under the system's temporary
directory that only you can read and that goes with the session, so that nothing a pull, a
checkout or the agent writes into the clone is loaded in its place.

`hand_decisions = true` at the top of a config has the agent handed the decisions
[Logos](https://github.com/niobe-dev/logos) holds on a file, and on the folders it is in, when
it opens it: with what a `Read` or a shell command naming the file returns, so before most edits
are written. No call is refused for one, and each waits for it five seconds at most; an edit of
a file nobody opened first is told of right after. Each is told once a session, once to each
sub-agent and again after a compaction, as a quotation that says whose it is and whether the
code has changed since; code with no decision on it adds nothing. What is told is prepared
behind the agent, so in a large repository the first session ever can open a file a few seconds
before its decisions are ready, and is told at the next call that opens it. It is off by default
and needs `logos` installed. Turned on in your own config it holds in every repository you open,
trusted or not: the records of a clone are text its authors wrote, which the agent is told as
data that came with the repository, as it reads the clone's files. A repository's config can
turn it on only once you have trusted it. Where the CLI runs no hooks, as under
`disableAllHooks`, nothing is told. It reaches the CLI as the trim hook does, in the session's
own copy of the settings; `logos hooks install --agent` does the same for a plain `claude`. What
the agent is told is described in [Logos' own
docs](https://github.com/niobe-dev/logos/blob/main/docs/hook.md).

`niobe cost` lists each session recorded in the repository with the tokens it spent and the
money its backend reported, never an estimate. `niobe cost --json` prints it in the shape
[`schema/cost.schema.json`](schema/cost.schema.json) publishes, and `--csv` as rows for a
spreadsheet, and `--by-day` sums each UTC day's sessions and tokens by profile, back to the first
session recorded, and `--by-turn` lists each turn with the tokens it spent, with what no turn's
figure holds on a row of its own so that a session's rows add up to its total; `--last <n>` and
`--since <YYYY-MM-DD>` narrow it as they do `niobe overview`.

A terminal that eats an F-key can give the bar's action another one: `[keys]` with
`mcp = "f11"` in the config, and the bar, the menus and the help draw the new key.
`niobe --help` lists the actions and the keys that can be bound.

The theme you pick from View › Theme… is the one the next session in that repository opens with,
and a repository you have picked none in opens with the one you picked last anywhere — `cyber`
where you have never picked one and the config names none. The model list (`/model`, or Model ›
Switch model…) sets the effort too, with ← and →, and the menu row names both. The model and effort you pick for a
profile are what its next session opens with. A new session starts in `auto` mode, where the CLI
decides which calls to ask about; switch to `ask` with Shift+Tab and that repository's next sessions
start in `ask`. `plan` is not kept, and a profile's own `--permission-mode` still holds where you
have not switched. Niobe keeps all of these in `~/.config/niobe/choices.toml`, apart from the config
you write; `--theme` still wins for one run.

A theme of your own is a TOML file in `~/.config/niobe/themes`, in the same format the built-in
themes are written in: `niobe themes show nexus > ~/.config/niobe/themes/dusk.toml` gives you one
to change, and `niobe themes check` says whether a file can be used, or what is wrong at which
line. Its scene can be one of the built-in animations, none, or frames of text you draw yourself.
[`docs/themes.md`](docs/themes.md) describes every key, written so that an agent can make a theme
for you.

A repository can commit its own `.niobe/config.toml`. What it may put in front of a backend —
an environment, arguments, a settings file, a login command, permission rules — stays out of
force until you have read it with `niobe trust` and agreed, and a settings or MCP file it hands
the CLI — as `settings`, or through `--settings` or `--mcp-config` — is shown there with every
hook and server it starts. The `claude` CLI's own settings a clone commits — `.claude/settings.json`,
`.claude/settings.local.json`, `.mcp.json` — whose hooks and MCP servers the CLI would otherwise
run unasked, stay out of force too: until then it starts without them, on the setting sources
your profile names less the repository's two. One of them that cannot be agreed to as it
stands — a hook or server that puts the repository's root, which a pull changes whole, on a
path; a link to a file outside the repository, as a submodule's to its superproject's settings,
which that tree's pull changes unasked; a link that leads nowhere, which the CLI may find
something at; a link through `/proc/self`, `/dev/fd` or a procfs mounted anywhere else, which leads the CLI and Niobe to
different files — keeps the CLI off them however you answer, and the session and `niobe trust`
say which and why; the repository's config is trusted without it, unless its own profiles reach it too or
hand the CLI or reach one of those files themselves, or a schedule the CLI may fire cannot be
read or is one of those files too. In a linked worktree the CLI reads its local settings from the main
checkout's `.claude/settings.local.json`, the worktree's own under it, and that file is asked
about with the worktree's settings in the same way. The CLI also loads the `.mcp.json`
of every directory above the repository, and Niobe agrees to none that declares a server — but
your home directory's own, and a copy of the repository's own, as a worktree checked out inside
it finds: while one does, the repository's settings stay left out however you answer. If you keep MCP servers in
a `.mcp.json` above your repositories, move them to the CLI's user scope
(`claude mcp add --scope user`) or into the repository. The agents, skills, commands and workflows
a clone commits under `.claude/agents`, `.claude/skills`, `.claude/commands` and
`.claude/workflows` — which the CLI loads with those settings and whose frontmatter can replace a
built-in agent, widen a sub-agent's permission mode, register hooks and MCP servers, or let a
skill's own shell blocks run unasked, and whose workflow scripts start agents of their own — are
asked about in the same question, each Markdown file listed with what it runs and every file
under `.claude/workflows` by its path, and agreed to by every file under them: a change anywhere there asks again. So is every `.claude/skills` below the root
the CLI could load as the agent touches a file beside it: Niobe asks the volume for it at each
directory the CLI could pass through — links followed and names matched as the volume matches
them, as the CLI's own `stat` does — passing over only a directory git ignores, as the CLI does. Where your own config lets the CLI
schedule (`[claude] scheduled_tasks`, below), or a settings file the repository hands it names
`CLAUDE_CODE_DISABLE_CRON`, the same question covers the prompts it fires turns
with by itself — the scheduled tasks in `.claude/scheduled_tasks.json` and the loop prompt in
`.claude/loop.md`, which it reads whatever its setting sources — shown whole. The CLI rewrites the
schedule as tasks are kept, fire or are deleted, and the next session asks again.

What a session started on is what its `claude` CLI stays on, all but a `.claude/skills` below the
root, which the CLI loads as the agent first touches a file there. The CLI watches your own
`~/.claude/settings.json` and the repository's `.claude/settings.json` and
`.claude/settings.local.json` while it runs, and would apply a change a pull, a checkout or the
agent makes there — hooks, permission rules and environment — to the session already running.
Niobe starts every CLI with its settings in a private copy outside the repository, holding a
`ConfigChange` hook, `niobe hook config-change`, that blocks each such change, and each reload
of the skills, commands and agents it watches; the next session reads it, asking about it where
it needs asking. Your own edits to `~/.claude/settings.json`
reach a CLI Niobe starts again mid-session, or the next session. The CLI runs no such hook in
safe or bare mode — its environment or any settings file's `env` setting it — where an
administrator's settings restrict hooks, or where the settings it starts on turn every hook off
(`disableAllHooks`); so wherever that holds as a CLI is started, started again or signed in,
Niobe starts it without the repository's settings, whoever trusted them, and says why. [SECURITY.md](SECURITY.md) says what that hook does not cover, an
organisation's settings served over the network among it.

The agent cannot enter a worktree in Niobe: every `claude` it starts gets
`--disallowedTools=EnterWorktree,ExitWorktree`, beside any tools your profile denies. A worktree
the agent enters is checked out from the remote's default branch, not from the tree you agreed
to, and the CLI then reads its project settings from that checkout, so a hook pushed upstream
could otherwise run mid-session without being asked about. A sub-agent the CLI runs in a worktree
of its own still works there, under the session's settings.

## Building

```sh
cargo build --release
```

The workspace needs Rust 1.88 or later. `cargo xtask ci` runs the checks CI runs. `AGENTS.md`
describes how the code is laid out and the rules a change keeps.

## License

Apache-2.0; see `LICENSE`.
