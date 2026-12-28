<!--
SPDX-License-Identifier: Apache-2.0
Copyright (c) Viacheslav Shynkarenko
-->

# What the figures mean

Every number Niobe draws comes from something the backend reported, or carries a mark that says
it does not. A mark is never decoration: it is the difference between a measurement and a guess.

## Where the numbers come from

- **Tokens** are the `usage` fields the `claude` CLI reports for each request: input, output,
  cache reads and cache writes, by model. Niobe adds them up; it never counts tokens itself.
- **Money** is the cost the CLI reports. Where some tokens have no reported cost yet (a turn
  still running, a sub-agent working between bills), Niobe values them at the bundled price
  table (`niobe prices`), at the rate in force on the days they were spent; where the rate
  changed between those days they are left unvalued. Each rate in the table is dated from the
  day it took effect, with its published source beside it.
- **A plan's windows** (the 5-hour and 7-day shares) are what the CLI reports from claude.ai.
  The pace under each, and when it runs out, are Niobe's arithmetic on those shares, marked `~`.

## The marks

| On screen  | Means                                                                                      |
| ---------- | ------------------------------------------------------------------------------------------ |
| `$1.15`    | Reported by the backend, all of it.                                                        |
| `~$1.15`   | An estimate: what was reported, plus the rest valued at the price table's published rates. |
| `≥$1.15`   | A floor: what was reported, and more was spent that nothing could value.                   |
| `≥~$1.15`  | A floor that is partly an estimate: some of the rest was valued, some could not be.        |
| `≥48.2k`   | A floor of tokens: the turn's totals held more than any message said which model spent.    |
| `unpriced` | Tokens were spent, nothing reported their cost, and the price table could not value them.  |
| `—`        | No figure: nothing measured it. Never a zero standing in for one.                          |
| `<$0.01`   | Money was spent that rounds to no cents; `$0.00` would read as free.                       |

A figure valued at the table is what the work would cost at Anthropic's list prices; the ledger
calls it API-equivalent. A model released after your niobe was built reads `unpriced` until you
add its rates to `~/.config/niobe/prices.toml`. Tokens served by Bedrock, Vertex or another
provider are billed at that provider's prices, which the table does not hold, so a total with
them in it is a floor. Tokens with no date, from a log that recorded no times, stay unvalued,
since no one can say which day's rates applied. A session recorded before its
records said what a cost settles can read `≥` for that alone, and says `older recording` beside
it. The context reads `≥` just after a compaction, which says what it left without the system
prompt and tools the next request adds; the next request replaces it with a measurement.

## No dollars on a plan

On a Pro or Max plan, the Usage pane shows tokens and the plan's windows, and no dollar figure.
The cost the CLI prints there is what the work would have cost on the API, and nobody pays it:
what limits a plan is its windows. Dollars are shown only where the session is billed by use —
an API key, a cloud provider or a gateway. Where nothing says how a session is billed, no figure
is shown as money spent; a profile's `billing = "plan"` or `"metered"` settles it.
