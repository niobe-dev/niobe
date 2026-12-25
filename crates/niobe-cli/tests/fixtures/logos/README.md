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
- `node.json` — `logos node src/shapes.py --json`, the answer to a `node`
  request for the level's first part, which the view asks for first. Its
  tokens add up to that part's totals in `drawn.json`: 61 + 64 + 524 + 6 + 6 +
  8 = 669, and its cache reads 2,284 + 8 = 2,292.

`src/logos_answers.rs` reads both and draws the Logos view's panel from them.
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

Re-run both after replacing either file, and change the tests to match.
