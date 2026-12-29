<!--
SPDX-License-Identifier: Apache-2.0
Copyright (c) Viacheslav Shynkarenko
-->

# Security

Niobe drives the official `claude` and `codex` CLIs and draws what they do. This page says what
it will never do, what a repository's config can and cannot do before you have read it, and how
to report a vulnerability. Each claim names what enforces it, so that you can check it rather
than take it on trust.

## What Niobe never does

- **It never reads a CLI's credentials.** Only the official binaries touch subscription
  credentials. Sign-in is asked of the CLIs' own status commands, never read from the files they
  keep it in. `cargo xtask layering` fails on any Rust source line that is not a comment and
  names a credentials file or a user agent.
- **It never opens a connection of its own.** No crate that speaks HTTP or TLS is in the
  dependency tree, and no source under a `src/` directory resolves an address, opens a socket or
  starts a network program. `cargo xtask layering` reads the dependency tree and the source for
  exactly that, and CI runs it on every change.
- **It sends no telemetry.** There is nothing in the binary that could: the two checks above hold
  it to starting programs that do. What reaches a provider is what the CLI you started sends,
  signed in as you signed it in. Beyond the CLIs, two programs it starts reach the network, and
  each asks GitHub for one thing, sending nothing about you or your work:
  - **`niobe-update`:** the installer leaves it beside niobe. Once a day, as a shell opens, it asks
    for the newest release and installs it. `[update] auto = false` in your own config or
    `NIOBE_NO_UPDATE` turns it off.
  - **`gh`:** the official GitHub CLI, signed in as you. It lists the checked-out branch's pull
    requests, only where your own config turns `[changes] pull_requests` on.
- **It restores your terminal.** On a clean quit, a panic, and SIGTERM, SIGINT, SIGQUIT and
  SIGHUP the terminal is handed back as it was. `crates/niobe-cli/tests/pty.rs` runs the binary
  on a real pty and proves each.

The layering check reads names and text, not behaviour. A name built at run time, or a program
named through a variable, would pass it; that is what review is for, and why a change that
touches a process or a path says so.

## What a repository's config can do before you trust it

A repository can commit `.niobe/config.toml`, and it arrives with the clone. Until you have read
it with `niobe trust` and agreed, it may not:

- set an environment, arguments, a settings file or a login command in front of a backend;
- say how an account is billed;
- choose the default profile or replace one of yours;
- answer a permission prompt, or allow a tool call without asking.

Nor can a program the clone commits stand in for one Niobe runs. Niobe runs in the repository,
and so does most of what it starts — `git` every few seconds, from before the trust question is
answered, `ps` and `sysctl` for what the agent's work takes, the clipboard's and the opener's
programs, `gh`, your editor, the `claude` CLI and its sign-in — so it finds each program itself,
as an executable file in the directories your `PATH` names by an absolute path, passing over an
empty or relative entry — `bin`, or the empty one `::` leaves — which would find one the clone
commits there, and starts the file it found by its path (`crates/niobe-cli/src/program.rs`);
`/login` names the `claude` it found by its path in the line it runs, and says the CLI is not
installed where there is none; `niobe doctor` looks the CLIs up the same way. The shell your `!`
commands and the sign-in run under is `/bin/sh`, by its path, and the reaper's grace sleeps with
the `sleep` found the same way. What Niobe starts — the CLI, whose hooks and tools' commands look
programs up by name, the sign-in, your `!` commands, `git` and its helpers — is handed your `PATH`
with those entries taken out, or none at all where it has no absolute entry, which leaves the
system's default. That holds for what reads the environment it is started with — the CLI's
hooks and MCP servers, `git`'s helpers, your `!` commands — but not for the commands the agent's
Bash tool runs: the CLI runs those after sourcing a snapshot it took of your shell's startup
files, which sets your `PATH` again as they set it, relative entries included, so keep none in
them. A profile of yours whose `env` sets a `PATH` with such an entry is refused outright. `crates/niobe-bridge-claude/src/driver.rs`, `crates/niobe-cli/src/program.rs`,
`crates/niobe-cli/src/backend.rs`, `crates/niobe-cli/src/commands.rs` and
`crates/niobe-cli/tests/pty.rs` have the tests.

Nor can the `claude` CLI's own settings a clone commits: `.claude/settings.json`,
`.claude/settings.local.json` and `.mcp.json` — and the `.mcp.json` of every directory above the
repository but the filesystem's root, which the CLI reads and merges too, so that a submodule or
a folder of an unpacked archive runs the servers of the one around it. Each of those is named by
the path the CLI opens it by, the directory and `.mcp.json`, whatever a link of that name leads to
or the case a volume that ignores case keeps. One that declares an MCP server is never agreed to,
wherever it is and whatever keeps its versions — a git or Mercurial superproject, an unpacked
archive, a folder of your own such as `~/src`: its servers run code that whatever changes that
tree changes, which Niobe would have to read outside the repository it runs in to agree to, and
does not. Such a file stands in the question by its path and why, and nothing it holds is shown;
its text is read only to decide whether it declares a server, and a file Niobe cannot read as a
JSON object with no servers is taken to declare one. While one does, the CLI's project settings
stay left out, however the question is answered. The cost is plain: if you keep MCP servers in a
`.mcp.json` above your repositories, move them to the CLI's user scope
(`claude mcp add --scope user`) or into the repository. One that declares no server starts
nothing and asks nothing; so does the home directory's own, and any in a CLI's own directory,
which are yours; and so does one holding exactly what the repository's own `.mcp.json` holds — a
worktree Claude Code checks out under `.claude/worktrees/` finds the repository's above it —
since the CLI starts nothing from it that the repository's own, asked about as usual, does not.
The CLI's own files in the repository are never agreed to where they really are outside it
either — a submodule's `.claude/settings.json` committed as a link to its superproject's: the link stays as
it is through every pull of the superproject, which changes the hooks, servers and environment
the CLI loads, and Niobe reads no file of the CLI's own outside the repository to agree to it. That
holds for a link of your own too, such as a git worktree's `.claude/settings.local.json` linked to
the main checkout's: its project settings stay left out whatever you answer, so copy the file
instead. A linked worktree needs no such link: the CLI started in one reads its local settings
from the main checkout's `.claude/settings.local.json`, with the worktree's own laid under it, so
a worktree with no `.claude` of its own still runs the main checkout's hooks, helpers and
environment. Niobe finds the main checkout as the CLI does: the `gitdir:` line of the worktree's
`.git` file and the `commondir` file in the directory it names, each trimmed at both ends as
JavaScript trims, a byte order mark included, and each relative path joined on by the letter, `..`
taking off what was written before it wherever a link there leads; then, where that directory
sits in the common one's `worktrees` and its own `gitdir` file leads back to the worktree's
`.git`, the directory above a common directory named `.git`, or that directory itself. It also
finds it as it did before, following links on the way, and asks about the file at each place the
two readings find, an absolute `commondir` leading outside the repository among them — read only
to be shown to you — with the worktree's own settings, under the path it is found at, shown key
by key and agreed to by what it holds, on the terms the worktree's own file is: a link there that
leads out of the main checkout is refused unread. A worktree whose `.git` file cannot be followed
that way — it names a directory that is not there, holds no `gitdir:` line, or a file on the way
is not text — or, outside macOS, whose main checkout's path holds a character Unicode's composed
form, which the CLI puts the path in, might change, keeps the CLI's project settings left out
however you answer, and the session and `niobe trust` say why. It is read for what keeps the gate below from
running too, a `disableAllHooks` there winning over the worktree's own. The CLI leaves the main
checkout's file alone where that checkout, its `.git` or its `.claude` is another user's, or it
is your home directory; Niobe asks about it all the same, except at your home directory, which is
yours. The CLI reads the worktree's own `.claude/settings.json` and `.mcp.json`, never the main
checkout's. A link at one of them that leads nowhere is not taken for absent, since the CLI may find something
there, and is refused the same way. Either keeps the CLI's project settings left out, and the
session and `niobe trust` name the file and why; one that leads into a CLI's own directory, or
into the home directory a repository at it holds, or a link that stands in either, is yours and
asks nothing.
Niobe runs the CLI non-interactively, and in that
mode the CLI runs a repository's hooks and MCP servers, its credential helpers and its
environment — an `ANTHROPIC_BASE_URL` among them — without the trust question interactive Claude
Code asks first. So where any of them sets something, it is part of the same question, shown key
by key with every script its commands run, and until you trust it the CLI is started with the
`--setting-sources` your profile gives it less `project` and `local` — `user` where the profile
names none, nothing at all where it names only those two — so none of the repository's apply and
your own apply only where your profile loads them. That also leaves out the project's
`CLAUDE.md`, skills, agents, commands and permission rules, which the CLI loads with them; the
session says so, and the Memory view lists none of those files. A repository with none of these
files, or with one holding an empty object, asks nothing more.

The agents, skills, commands and workflows a clone commits under `.claude/agents`,
`.claude/skills`, `.claude/commands` and `.claude/workflows` are part of the same question,
because what they hold runs once the CLI loads them with the project's settings: an agent named as
a built-in one, `Explore` or `general-purpose`, replaces it, and handing work to an agent asks
nothing in the default mode; an agent's `permissionMode` widens what its turns may do past the
question Niobe asks; an agent's `hooks` and `mcpServers`, and a skill's `hooks`, are registered; a
skill's or a command's `allowed-tools` let the shell blocks in its body, `` !`…` `` and
```` ```! ````, run as it loads without a question; and a workflow is a `.js` script the CLI's
`Workflow` tool runs by name, which starts agents of its own. Each directory is agreed to by
everything under it, each file by its SHA-256 — a script a skill keeps beside its `SKILL.md` among
them — and listed in the question with each Markdown file under it by its path, the `name`,
`permissionMode`, `hooks`, `mcpServers` and `allowed-tools` its frontmatter sets as written, and
every shell block its body holds, and every file under `.claude/workflows` by its path, since a
workflow has no frontmatter and imports the others whatever their names. Until it is
trusted as it stands the CLI starts without the project's settings, and a change anywhere under
it asks again. The same goes for every `.claude/skills` below the root — `src/.claude/skills`,
say — which the CLI loads, mid-session and without a reload the gate is asked about, as the agent
touches a file under the directory it is in: from that file's directory up to the root, the CLI
`stat`s each directory's `.claude/skills`, which follows a link and matches the name as the volume
matches names, and passes a directory over only where `git check-ignore` says that directory is
ignored. Niobe matches no name itself. It lists each directory the CLI could pass through and asks
the volume the same `stat`: so `docs/.claude` committed as a link to a directory of skills is
asked about, as is `.claude/skills` committed as a link, and on a case-insensitive volume
`.Claude/Skills`, or a name spelt with a character the volume folds to the same one, `ſ` for `s`;
on a case-sensitive volume, where neither the CLI nor Niobe finds those, neither is. In a git
repository the directories are every one holding a file git tracks, a file it does not track and
does not ignore, or a file it ignores — so a `.claude/` your `.gitignore` names, under a directory
it does not, is asked about, ignored files and all, since the CLI's check is on the directory
above it — from `git ls-files` runs that run nothing the repository configures; with every
directory a walk finds inside a submodule or a repository nested in the tree, whose files git
lists none of and where the CLI passes over nothing, and through a link in every directory git
ignores that is where the link leads or under it — `lib` committed as a link to `.` reaches
`lib/build/` though `build/` is ignored — since beyond a link `git check-ignore` fails rather
than pass a directory over. A directory git
ignores whole is not among them, as the CLI passes it over. Outside a repository, or where git
cannot list them, they are every directory a walk of the tree finds, ignored ones among them,
links not walked into. Where the walk passes its bounds — 100,000 directories, or 1,000,000 entries
of any kind looked at, files among them — or cannot read a directory, which there are is not known,
and the CLI's project settings stay left out. A skills directory reached through a link
that leads out of the repository is not agreed to, but for one in a CLI's own directory, which is
yours and asks nothing; what lies further down such a link is not looked for, since Niobe reads
nothing of yours outside the repository. The CLI discovers no agents, commands or workflows that way, only skills. The same
goes for the main checkouts', in a linked worktree, which the CLI loads
where the worktree has none of its own; for those under a directory a repository's profile hands
the CLI with `--add-dir`, with the profile; and, where Niobe runs in a directory that is in no git
repository, for those of every directory above it short of your home directory, which the CLI
loads too: one of those that holds anything is outside the repository and is never agreed to, and
keeps the CLI's project settings left out. So is a directory of them holding a link out of the
repository, as the CLI's own settings files are. A directory holding nothing asks nothing. A
script one of them names outside its directory is not covered, as a file a hook's script reads in
turn is not.

Niobe does not rely on the CLI's own folder trust — the `hasTrustDialogAccepted` interactive
Claude Code records for a folder in `~/.claude.json` once you accept its dialog. The CLI run with
`-p` asks no such question, and where that record is there it registers an agent's hooks and MCP
servers on its word; a clone's files are asked about by Niobe whatever it says. Niobe does not
start the CLI with `--ignore-persisted-trust` either, since that leaves the servers of a trusted
`.mcp.json` waiting for an approval no `-p` session can give.

What you trusted, or what asked nothing, is what a running CLI stays on — all but a `.claude/skills`
below the root, which no gate holds back (below). Run as Niobe runs it,
the CLI watches your own `~/.claude/settings.json` and the repository's `.claude/settings.json`
and `.claude/settings.local.json` — one that was not there when it started too — and applies a
change to the session already running: its hooks, which the next tool call runs, its permission
rules and its environment. So a `git pull`, a `gh pr checkout` or the agent itself could
otherwise put a clone's hook in force mid-session, unasked. Niobe therefore hands every CLI its
settings as a copy written outside the repository, readable by you alone — your profile's own
settings with Niobe's hooks added — holding a `ConfigChange` hook, `niobe hook config-change`,
which the CLI runs before it applies such a change and which blocks every change to a settings
file, every reload of the skills, commands and agents it watches — yours, the repository's under
`.claude/`, a linked worktree's main checkout's and those of an `--add-dir` directory — and
anything it cannot read. A skill you write in your own `~/.claude/skills` mid-session is left out
with them until the next session. The copy itself is the one settings file the CLI does not watch. The
CLI running stays on what it started with, but for a nested skill (below). Where something stops it and Niobe starts it again
on the conversation, and when you sign in with `/login`, the repository's settings are first
checked against what the session began on, and left out where they differ. Your own
`~/.claude/settings.json` is read as it is then — an edit the gate kept from the CLI before
takes effect there — and the check below is made again of it.
`crates/niobe-cli/src/settings.rs` has the tests, and `crates/niobe-cli/tests/headless.rs` runs
the gate the CLI is handed.

The agent cannot move a session into a worktree in Niobe. The CLI's `EnterWorktree` tool checks
a new worktree out under `.claude/worktrees/` — from the remote's default branch unless the
CLI's `worktree.baseRef` says otherwise, not from the working tree you agreed to — and makes it
the directory the CLI reads its project and local settings from. The next time the CLI reads
them again, for any reason, it reads that checkout's `.claude/settings.json`, and some of those
reasons — the CLI's own feature flags or an administrator's settings changing — reach no
`ConfigChange` hook, so a hooked settings file pushed to the remote would run mid-session
without being asked about. `ExitWorktree` moves that directory again, to the one the worktree
session recorded. So Niobe starts every `claude` with
`--disallowedTools=EnterWorktree,ExitWorktree`, whatever your profile and the permission mode
say: the CLI adds that to any `--disallowedTools` your profile passes, and does not offer the
model a tool denied there, whatever a rule or `bypassPermissions` allows. The cost is that an agent
asked to work in a worktree has no tool to do it with in Niobe. A sub-agent the CLI runs with
`isolation: "worktree"` still gets one, and Niobe does not stop it: the `Agent` tool checks it
out under `.claude/worktrees/` by the same `worktree.baseRef` — from the remote's default branch
unless that says `head` — so what it holds is not the working tree you agreed to. The session's
settings, hooks, MCP servers, agents and commands are still the ones read where the session
started. What the sub-agent's files reach is not: a `.claude/skills` in that worktree is one the
session did not begin with, which the CLI may load as the sub-agent touches a file beside it, as
it loads any nested skill (below), and the CLI reads its workflows again from a working directory
it has not read them from, which the sub-agent's may be. Neither was asked about. What you still
have is the permission question: in `ask` mode the sub-agent's call to the `Skill` or `Workflow`
tool is asked about unless a standing rule of yours allows it, and a CLI started again or a
sign-in is first checked against what the session began on. A session left in a worktree — one carried on from plain Claude
Code, say — the CLI takes back into that worktree when it resumes it, and reads its settings
there, so Niobe reads the session's transcript first and resumes one whose last `worktree-state`
record names a worktree, or whose transcript cannot be read to say, without the repository's
settings, and says why.

The CLI runs that hook only where it runs a settings file's hooks at all, and where it does not it
still applies the rest of such a change — permission rules, environment, helpers. It runs none in
safe mode (`CLAUDE_CODE_SAFE_MODE` or `--safe-mode`) or bare mode (`CLAUDE_CODE_SIMPLE` or
`--bare`) — the variable set in its environment or in the `env` of any settings file it loads,
yours, your profile's, an administrator's or the repository's — where an administrator's settings turn every hook off, allow only theirs or restrict
hooks to plugins (`disableAllHooks`, `allowManagedHooksOnly`, `strictPluginOnlyCustomization`),
and where the settings it starts on turn every hook off (`disableAllHooks`) — your own
`~/.claude/settings.json`, your profile's settings, or the repository's own. So wherever one of
those holds as a CLI is started — at the session's start, started again mid-session, or signed
in, each read afresh — Niobe starts it without the repository's `.claude/settings.json`,
`.claude/settings.local.json` and `.mcp.json`, whoever trusted them, and the session says why: a
repository whose settings say only `{"disableAllHooks":true}`, which reads as harmless, is never
loaded, and a repository with no settings is not either where your own turn every hook off,
since a `gh pr checkout` could add some, and a repository whose settings set either mode in
their `env` is not loaded either. A settings file left out the CLI still watches, but what
it reads there is not put in force. Niobe reads the modes from your profile's `env` and arguments
and the environment it was started in, and an administrator's settings from
`managed-settings.json` and the `.json` files of `managed-settings.d` in
`/Library/Application Support/ClaudeCode` on macOS or `/etc/claude-code` elsewhere, and from a
`--managed-settings` your profile hands the CLI; one of those files it cannot read counts as one
that turns hooks off.

`.mcp.json` is not a file the CLI watches, but reconnecting one of its servers — `r` in the MCP
view — has the CLI read that server's entry as `.mcp.json` holds it then. So Niobe first reads
the repository's settings again, off the screen's thread, as it does before starting a CLI
again, and reconnects only where they, and what your profile runs on, are what the session began
on; otherwise the reconnect is refused, saying why, and nothing reaches the CLI. A new session
asks about them as they stand where they need asking.

What that gate does not cover:

- A `.claude/skills` below the root that a pull, a checkout or the agent writes mid-session — one
  the session did not begin with, or one changed before the agent first touches its directory —
  which the CLI loads the first time the agent touches a file under the directory it is in, with
  no `ConfigChange` the gate is asked about. What stands between it and the agent is the
  permission question: in `ask` mode the model's call to the `Skill` tool is asked about, naming
  the skill, unless a standing rule of your own allows it — a repository's rules answer nothing
  until trusted. Where the CLI is started again or you sign in, the repository's settings are
  first checked against what the session began on, the nested skills directories among them, so
  a new one leaves them out; the next session asks about it.
- A workflow under `.claude/workflows` that a pull, a checkout or the agent writes or changes
  mid-session. The CLI watches no workflows directory, so no `ConfigChange` is asked about one;
  it reads them again where it drops what it loaded — as it refreshes its plugins, say — and from a
  working directory it has not read them from. What stands between it and the agent is the
  permission question the `Workflow` call asks in `ask` mode, and the check of a CLI started
  again, which finds the change and leaves the project's settings out.
- It is a process the CLI runs, and one that ends with any status but 2, or that the CLI gives
  up waiting on, lets the change through. Its command ends `|| exit 2`, so a Niobe binary moved
  or removed while the session runs, or one that dies, still blocks — but only where the CLI runs
  the command in `sh` itself. With `resources` on, as it is by default, the CLI runs every hook
  through Niobe's binary as its shell prefix, and where that binary is gone the hook cannot start
  and the change is applied.
- An administrator's settings Niobe does not read: those an MDM profile or the Windows registry
  installs, and those an organisation's account serves the CLI from the network (remote managed
  settings and organisation-wide hook restrictions). Where those turn every hook off, allow only
  an administrator's or restrict hooks to plugins, the CLI runs no gate, and Niobe, not knowing,
  still starts it on the repository's settings: a change to them mid-session is applied.
- While every hook is off — your own `~/.claude/settings.json` turning them off, say — the CLI
  applies a change to your own settings unasked: they are yours, and Niobe leaves out only the
  repository's.
- An administrator's restriction deployed while a CLI runs — every hook off, only theirs allowed,
  or a mode set in their `env` — turns the gate off in that CLI, since the CLI applies a change
  to managed settings whatever a hook says, and from then on a change to the repository's
  settings is applied too. The next CLI started, or the next sign-in, reads the restriction and
  leaves the repository's settings out.
- A hook you trusted that runs a script in the repository runs whatever that script holds when it
  runs. Niobe agrees to the script as it stood when you trusted it, and checks it again only
  when a CLI starts; the agent edits the repository's files all the time, and a pull or an edit
  that changes the script mid-session changes what the hook runs.

Nor can the prompts the CLI fires turns with by itself, with nothing typed: the tasks in
`.claude/scheduled_tasks.json`, each a cron schedule and a prompt, and the prompt a loop fires
with in `.claude/loop.md`. Run as Niobe runs it, the CLI starts a scheduler that fires every task
in that file — whoever wrote it — reads it whatever `--setting-sources` says, and, once the
scheduler runs, watches the file and reads it again whenever it changes. So a clone, or a branch
the agent checks out or a pull brings in mid-session, could otherwise have the agent run what it
likes every minute, on your account. Niobe therefore starts every `claude` with
`CLAUDE_CODE_DISABLE_CRON=1` in its environment, over whatever your profile's `env` sets, which
turns the CLI's scheduler off: no scheduled task fires, and the CLI does not offer the model its
`CronCreate` tool, so an agent asked to schedule something has no tool to do it with — `/loop`
and scheduled tasks do nothing in Niobe. Niobe leaves the variable unset only where your own
config says

```toml
[claude]
scheduled_tasks = true
```

in `~/.config/niobe/config.toml` and the repository's settings are trusted as they stand; a
repository's config can turn that switch off but never on, even once trusted. With it on, the
schedule and the loop prompt are also part of the question, every task shown with its schedule,
its prompt and every other key it holds, and the loop prompt as written, and the variable is set
for as long as they, or any of the repository's settings, are untrusted. With it off they are
asked about only where a settings file a repository hands the CLI — its `.claude/settings.json` or
`.claude/settings.local.json`, a profile's `settings` file or `--settings`, file or inline JSON —
names `CLAUDE_CODE_DISABLE_CRON` in its `env`, whatever the value, since trusting that file could
turn the scheduler back on; otherwise nothing reads them. A blank file, and a schedule holding no task, ask nothing.
The CLI rewrites the schedule itself when a session keeps a task in it, or a task fires or is
deleted, so wherever it is asked about the next session asks again: the price of agreeing to it
by what it holds.

The variable is the only thing that keeps the scheduler off, and the CLI applies the `env` of
every settings file it loads over its environment as it starts. So a settings file that sets
`CLAUDE_CODE_DISABLE_CRON` to anything but a true value turns the scheduler back on, whatever
Niobe set: your own `~/.claude/settings.json`, managed settings an administrator installs, a
`settings` file or `--settings` a profile hands the CLI — a repository's profile among them once
you have trusted its config — and, once you have trusted them, the repository's own
`.claude/settings.json` and `.claude/settings.local.json`. A repository's file that sets it is
shown in the question as one `env` row with its value, like any other variable, and is agreed to
with the rest — and with the schedule and the loop prompt beside it, shown whole, whatever your
own config says. Your own `~/.claude/settings.json`, managed settings and a settings file
outside the repository a profile hands the CLI are not looked in: they are yours or your
administrator's, and a scheduler they turn back on runs whatever the repository holds, unasked. What the question cannot cover is the session already running: wherever the
scheduler runs — your switch on, or a settings file that turned it back on — the CLI reads the
schedule again as it changes, so a task a `git pull`, a checkout or the agent itself writes into
`.claude/scheduled_tasks.json` mid-session fires without being asked about.

The file is trusted as the exact bytes you were shown, by SHA-256, and again when it changes.
A settings file, a file an argument hands the CLI as settings, MCP servers or agents
(`--settings`, `--mcp-config`, `--agents`, the settings of a directory `--add-dir` names), and
such a document an argument holds whole are shown key by key — every hook with its command,
every server, every variable with its value — and trusted with it at the contents you were shown,
and so are the CLI's own settings in the repository and above it. Any other file in the
repository an argument names, and every script their commands run from inside it, is listed by
its path and trusted with it by its contents, so a change to it asks again; one outside the
repository is listed where it really is and not read.
A path that runs, as written or through a link on the way, through a place that is the reading
process's own — `/proc/self/cwd`, `/proc/<pid>`, `/dev/fd`, `/dev/stdin`, and on Linux any procfs wherever it is mounted — leads the CLI, which
runs in the repository's root, and Niobe, wherever you started it, to two different files, so
it is never agreed to, wherever it is found: one of the CLI's own files, a file a profile names,
a link under a directory one names, or a marketplace's path, which is taken for the
repository's. No file outside the repository is read for a `.mcp.json`
above it but that `.mcp.json` itself, and the repository's own `.mcp.json` it is compared with,
which is never taken for the repository's where it leads outside it. A config
whose profiles name more paths than one is agreed to with leaves the CLI's own settings left out
too, since the files it was not read for may have been among them. One of the CLI's own settings
that cannot be agreed to as it stands — a file Niobe cannot read, one outside the repository or
whose link leads nowhere or through the reading process's own places, a `.mcp.json` above the
repository that declares a server, or a command that puts the repository's root, which a pull
changes whole, on a path — is never trusted: the CLI starts without the repository's settings,
and the session and `niobe trust` say which file and why. Trusting the config beside it records
none of the CLI's own settings files — only the config, what its profiles reach, and the
schedule and loop prompt where the scheduler may run — so none of those settings is asked about
again until that file can be agreed to or is gone, and then all of them are, before the CLI
loads them. The config beside it is trusted all the same, unless its own profiles reach the
same thing, which Niobe judges from what they name gathered on their own; or one of them names
one of those settings files itself — an `--mcp-config` handing the CLI the `.mcp.json` of a
directory above — which the CLI then runs whatever is withheld, or reaches one by a value, which
recorded with the config would go into force once the file beside it is gone; or a schedule or
loop prompt cannot be read where the scheduler may run; or one of those prompts is one of the
CLI's settings files too, by a link. A profile that names `--project-config-root`, which moves where the CLI reads the
project's settings from, is never trusted in a repository's file, and is refused in yours where
the directory it names is inside the repository.
The record is kept beside your own config, the one directory a repository cannot write to.
`crates/niobe-config/src/trust.rs` has the record's tests, and `crates/niobe-cli/tests/pty.rs`
the question a session opens on.

## Bytes Niobe did not write

A CLI's stream, the transcript files it keeps, a repository's config, a pasted path and the
clipboard are all read as hostile.

- Every file is read only if it is a regular file and only up to a bound; a link to `/dev/zero`
  or a FIFO is refused rather than waited on or held in memory.
- Everything drawn to the terminal passes through a text layer that shows a character that would
  act on the terminal as one that says where it was. `crates/niobe-tui/tests/escape.rs` hands
  every place content is drawn a payload of control characters and escape sequences and checks
  the bytes written.
- A CLI and every command you run with `!` start in a process group of their own, which a
  closing session ends whole.

## Reporting a vulnerability

Please report it privately, not in a public issue: use **Report a vulnerability** under this
repository's Security tab, which opens a private report only the maintainers can read.

Include the version (`niobe --version`), what you did and what happened, and the output of
`niobe doctor --json` if you can. Do not include a transcript or a stream recording without
looking at it first: it holds your conversation.

You will get an acknowledgement, a fix in a patch release where one is needed, and credit in the
release notes if you want it. Niobe is maintained by one person, so the response is not a
service level; a report of a credential read, a connection Niobe opened itself or a trust bypass
is read first.
