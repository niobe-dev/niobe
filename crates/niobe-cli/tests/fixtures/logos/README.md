<!--
SPDX-License-Identifier: Apache-2.0
Copyright (c) Viacheslav Shynkarenko
-->

# Logos answers

What `logos` printed for the scenario its own `tests/node.rs` lays out: a
Python repository of three files under `src/`, two commits (one a feature),
a decision recorded on `area()` in `src/shapes.py`, and two agents' turns in
Niobe's store.

- `drawn.json` — `logos graph src --json`, which is what `logos serve` answers
  a `drawn` request for `src` with (Logos' `tests/mcp.rs` holds the two
  equal).
- `structure.json` — `logos structure --json`, which is what `logos serve` answers a `structure`
  request with, for the same scenario with a `.logos/structure.toml` of two components:
  `reports`, "What is said of a shape: its area, once and twice.", holding `src`, and `shapes`,
  "What a shape is.", holding `src/shapes.py`. What `shapes` holds is no longer `reports`', so
  their figures add up to all of `src`: 676 + 669 = 1,345 tokens, the turn's whole spend in the
  scenario's own README.
- `node.json` — `logos node src/shapes.py --json`, the answer to a `node`
  request for the level's first part, which the view asks for first. Its
  tokens add up to that part's totals in `drawn.json`: 61 + 64 + 524 + 6 + 6 +
  8 = 669, and its cache reads 2,284 + 8 = 2,292.

- `marks.json` — what `logos serve` answered a `marks` request for `src/header.rs` with, in a
  Rust repository of one crate whose `src/header.rs` holds `struct Header` (lines 1–3) and
  `impl Header` with `read()` (lines 6–8), after three decisions: "Add one to the size." about
  line 7, with a rule; "Keep the size." about line 2, which lands on the struct, since a field is
  no part; and "Mine." about the file. The first part is the struct with one decision, the second
  `read()` with one setting a rule, and the file itself holds one.

- `whose.json` — `logos node src/shapes.py --json`, printed by Logos 0.1.0 as built on
  27 Dec 2026, in a scratch repository of one file, `src/shapes.py`, committed by the operator
  (`operator@example.com`), with four decisions about it, newest first: "Try a cache later.",
  kept with `--private`; "Keep area in one function.", not committed; "Area is width times
  height.", committed by the operator; and "Round the area down.", which `--supersedes` the
  operator's and was committed by `other@example.com`. `node.json` was printed by a Logos older
  than `introduced.whose`, which the view reads as not known.

- `withdrawn.json` — what `logos serve`, as built on 31 Dec 2026, answered a `withdraw` request
  made by a person with, in a scratch repository of one file, `src/shapes.py`: "Area is width plus
  height.", committed, then "Area is width times height.", which supersedes it, committed too and
  the one withdrawn. Its file is left as it is, and the first decision stands again.

`src/logos_answers.rs` reads all six and draws the Logos view's panel from them.
The figures its tests hold were read off the files with `jq`, never off the
code under test:

```sh
jq -c '{part: .part, decisions: .decisions.total, what: .decisions.shown[0].quoted.what,
  by: .decisions.shown[0].by.kind, read: .work.commits_read,
  all: .work.commits_in_all,
  work: [.work.with_parts_under[] | [.work, .commits, .added, .removed]],
  tokens: [.attention.with_parts_under[] |
    [.model, .input, .output, .cache_write, .cache_read]],
  agents: .work.agents.with_parts_under}' node.json
```

```json
{"part":"src/shapes.py","decisions":1,"what":"Area is width times height.","by":"person",
 "read":2,"all":2,"work":[["unknown",1,9,0]],
 "tokens":[["claude-haiku-5-5",6,6,8,8],["claude-opus-5-5",61,64,524,2284]],
 "agents":{"edits":1,"counted":1,"added":1,"removed":1}}
```

```sh
jq -c '{components: [.structure.components[] | [.name, .is, .purpose, (.label | length), .part,
    .files, .opens, .tokens, .cache_read, .lines]],
  links: [.structure.links[] | [.from, .to, .uses]], tests: .structure.tests,
  columns: .drawing.boxes.columns, rows: .drawing.boxes.rows}' structure.json
```

```json
{"components":[["reports","component","What is said of a shape: its area, once and twice.",3,null,
  2,true,676,2296,16],["shapes","component","What a shape is.",2,"src/shapes.py",1,false,669,2292,9]],
 "links":[["reports","shapes",6]],"tests":0,"columns":28,"rows":11}
```

```sh
jq -c '{at: .graph.at,
  parts: [.graph.parts[] | [.name, .kind, .children, .totals.tokens,
    .totals.cache_read, .totals.lines, .totals.decisions]],
  left_out: .graph.left_out.parts, columns: .drawing.boxes.columns,
  rows: .drawing.boxes.rows,
  boxes: [.drawing.boxes.boxes[] | [.part, .column, .row, .width, .height]],
  lines: [.drawing.boxes.lines[] | [.rises, (.route|length)]]}' drawn.json
```

```json
{"at":"src","parts":[["shapes.py","file",2,669,2292,9,1],["more.py","file",1,0,0,8,0],
 ["report.py","file",1,338,1148,8,0]],"left_out":0,"columns":28,"rows":9,
 "boxes":[["src/shapes.py",0,6,13,3],["src/more.py",1,0,11,3],["src/report.py",15,0,13,3]],
 "lines":[[false,2],[false,4]]}
```

```sh
jq -c '{file: .file, marks: [.marks[] | [.part, .first, .last, .decisions, .rules, .theirs]],
  left_out: .left_out}' marks.json
```

```json
{"file":{"decisions":1,"rules":0,"theirs":0},"marks":[["cargo repo . header/Header#",1,3,1,0,0],
 ["cargo repo . header/impl#[Header]read().",6,8,1,1,0]],"left_out":0}
```

```sh
jq -c '[.decisions.shown[] | [.quoted.what, .introduced.whose,
  (.superseded_by_someone_else // [] | length)]], .decisions.total' whose.json
```

```json
[["Try a cache later.","this_machine",0],["Keep area in one function.","not_committed",0],
 ["Area is width times height.","yours",1],["Round the area down.","someone_else",0]]
4
```

Re-run each after replacing its file, and change the tests to match.
