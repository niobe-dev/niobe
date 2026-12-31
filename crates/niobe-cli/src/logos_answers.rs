// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! What `logos serve` answers the Logos view and the Editor with, read into
//! the shell's plain types: a level laid out, of what the repository is made
//! of (`structure`) or of its code graph (`drawn`), a part's four facets
//! (`node`), and the lines of a file decisions stand on (`marks`).
//!
//! Every figure is Logos' own, carried over as it gave it: nothing is summed,
//! shared out or worked out here, so the view says what an agent asking Logos
//! the same question is told. A figure Logos did not read stays unknown — the
//! facet carries Logos' reason instead of a zero. Logos is a program of the
//! operator's, but what it answers quotes a clone's records and code, so each
//! list is held to a bound and every text is drawn through the shell's text
//! layer.

use niobe_tui::logos::{
    Boxes, Component, Decided, Drawing, Edits, Facets, FileMarks, Level, LevelPart, Matrix,
    ModelTokens, PartMark, Placed, Route, Standing, Structure, Totals, Uses, Whose, Withdrawn,
    WorkRow,
};
use serde_json::Value;

/// The most parts, boxes, lines, rows of any facet or turns of one line read
/// from an answer: Logos keeps an answer to its budget, far under this.
const MOST_ITEMS: usize = 10_000;

/// The level `answer`, the result of `structure`, holds.
pub(crate) fn structure(answer: &Value) -> Result<Structure, String> {
    let read = field(answer, "structure")?;
    Ok(Structure {
        at: texts(read, "at")?,
        said: text(read, "said")?,
        components: list(read, "components")?
            .map(component)
            .collect::<Result<_, _>>()?,
        links: list(read, "links")?
            .map(|link| {
                Ok(Uses {
                    from: text(link, "from")?,
                    to: text(link, "to")?,
                    uses: number(link, "uses")?,
                })
            })
            .collect::<Result<_, String>>()?,
        tests: count(read, "tests")?,
        // Left out where everything written fits.
        unfit: match read.get("unfit") {
            Some(_) => texts(read, "unfit")?,
            None => Vec::new(),
        },
        left_out: count(field(read, "left_out")?, "parts")?,
        drawing: drawing(field(answer, "drawing")?)?,
    })
}

fn component(one: &Value) -> Result<Component, String> {
    let said = |key: &str| one.get(key).and_then(Value::as_str).map(str::to_owned);
    Ok(Component {
        name: text(one, "name")?,
        kind: text(one, "is")?,
        purpose: said("purpose"),
        label: texts(one, "label")?,
        holds: texts(one, "holds")?,
        more_held: count(one, "more_held")?,
        part: said("part"),
        files: count(one, "files")?,
        opens: one
            .get("opens")
            .and_then(Value::as_bool)
            .ok_or_else(|| unreadable("opens"))?,
        tokens: number(one, "tokens")?,
        cache_read: number(one, "cache_read")?,
        lines: read_number(one, "lines")?,
    })
}

/// The level `answer`, the result of `drawn`, holds under `at`.
pub(crate) fn level(answer: &Value) -> Result<Level, String> {
    let graph = field(answer, "graph")?;
    let parts = list(graph, "parts")?
        .map(level_part)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Level {
        at: text(graph, "at")?,
        parts,
        left_out: count(field(graph, "left_out")?, "parts")?,
        drawing: drawing(field(answer, "drawing")?)?,
    })
}

/// The facets `answer`, the result of `node`, gives its part with the parts
/// under it.
pub(crate) fn facets(answer: &Value) -> Result<Facets, String> {
    let decisions = field(answer, "decisions")?;
    let work = field(answer, "work")?;
    let work_unread = unread(work)?;
    // Logos counts no commit of a history it did not read, and the panel then
    // draws why in place of the count.
    let commits = |key| match work_unread {
        Some(_) => Ok(0),
        None => number(work, key),
    };
    let attention = field(answer, "attention")?;
    let agents = field(field(work, "agents")?, "with_parts_under")?;
    Ok(Facets {
        part: text(answer, "part")?,
        kind: text(answer, "kind")?,
        decisions: list(decisions, "shown")?
            .map(decided)
            .collect::<Result<_, _>>()?,
        decisions_total: count(decisions, "total")?,
        work: list(work, "with_parts_under")?
            .map(work_row)
            .collect::<Result<_, _>>()?,
        commits_read: commits("commits_read")?,
        commits_in_all: commits("commits_in_all")?,
        work_unread,
        tokens: list(attention, "with_parts_under")?
            .map(model_tokens)
            .collect::<Result<_, _>>()?,
        tokens_unread: unread(attention)?,
        agents: Edits {
            edits: number(agents, "edits")?,
            counted: number(agents, "counted")?,
            added: number(agents, "added")?,
            removed: number(agents, "removed")?,
        },
    })
}

/// The marks `answer`, the result of `marks`, gives a file: each part of
/// it a decision stands on, by its lines.
pub(crate) fn marks(answer: &Value) -> Result<FileMarks, String> {
    Ok(FileMarks {
        file: standing(field(answer, "file")?)?,
        parts: list(answer, "marks")?
            .map(part_mark)
            .collect::<Result<_, _>>()?,
        left_out: count(answer, "left_out")?,
    })
}

fn part_mark(mark: &Value) -> Result<PartMark, String> {
    Ok(PartMark {
        part: text(mark, "part")?,
        first: count(mark, "first")?,
        last: count(mark, "last")?,
        standing: standing(mark)?,
    })
}

fn standing(value: &Value) -> Result<Standing, String> {
    Ok(Standing {
        decisions: number(value, "decisions")?,
        rules: number(value, "rules")?,
        theirs: number(value, "theirs")?,
    })
}

fn level_part(part: &Value) -> Result<LevelPart, String> {
    let totals = field(part, "totals")?;
    Ok(LevelPart {
        part: text(part, "part")?,
        name: text(part, "name")?,
        kind: text(part, "kind")?,
        children: count(part, "children")?,
        totals: Totals {
            tokens: number(totals, "tokens")?,
            cache_read: number(totals, "cache_read")?,
            lines: read_number(totals, "lines")?,
            fixes: read_number(totals, "fixes")?,
            decisions: number(totals, "decisions")?,
        },
    })
}

/// A level's drawing: `{"boxes": …}` or `{"matrix": …}`, as serde writes
/// Logos' enum.
fn drawing(drawing: &Value) -> Result<Drawing, String> {
    if let Some(boxes) = drawing.get("boxes") {
        return Ok(Drawing::Boxes(Boxes {
            columns: cell(boxes, "columns")?,
            rows: cell(boxes, "rows")?,
            boxes: list(boxes, "boxes")?
                .map(placed)
                .collect::<Result<_, _>>()?,
            lines: list(boxes, "lines")?.map(route).collect::<Result<_, _>>()?,
        }));
    }
    if let Some(matrix) = drawing.get("matrix") {
        return Ok(Drawing::Matrix(Matrix {
            why: text(matrix, "why")?,
            parts: list(matrix, "parts")?
                .map(|part| as_text(part, "matrix.parts"))
                .collect::<Result<_, _>>()?,
            uses: list(matrix, "uses")?
                .map(|row| {
                    bounded(row.as_array(), "matrix.uses")?
                        .map(|uses| uses.as_u64().ok_or_else(|| unreadable("matrix.uses")))
                        .collect()
                })
                .collect::<Result<_, _>>()?,
        }));
    }
    Err(unreadable("drawing"))
}

fn placed(placed: &Value) -> Result<Placed, String> {
    Ok(Placed {
        part: text(placed, "part")?,
        column: cell(placed, "column")?,
        row: cell(placed, "row")?,
        width: cell(placed, "width")?,
        height: cell(placed, "height")?,
    })
}

fn route(line: &Value) -> Result<Route, String> {
    Ok(Route {
        rises: line
            .get("rises")
            .and_then(Value::as_bool)
            .ok_or_else(|| unreadable("rises"))?,
        cells: list(line, "route")?
            .map(|at| match at.as_array().map(Vec::as_slice) {
                Some([column, row]) => Ok((as_cell(column)?, as_cell(row)?)),
                _ => Err(unreadable("route")),
            })
            .collect::<Result<_, _>>()?,
    })
}

/// What `answer`, the result of `withdraw`, says was done.
pub(crate) fn withdrawn(answer: &Value) -> Result<Withdrawn, String> {
    Ok(Withdrawn {
        said: list(answer, "done")?
            .map(|done| text(done, "said"))
            .collect::<Result<_, _>>()?,
        stands_again: answer.get("stands_again").is_some_and(Value::is_string),
    })
}

fn decided(decision: &Value) -> Result<Decided, String> {
    let quoted = field(decision, "quoted")?;
    Ok(Decided {
        record: text(decision, "record")?,
        what: text(quoted, "what")?,
        why: quoted.get("why").and_then(Value::as_str).map(str::to_owned),
        by: by(field(decision, "by")?)?,
        at: text(decision, "at")?,
        whose: whose(decision),
        committed: decision
            .get("introduced")
            .is_none_or(|introduced| introduced.get("commit").is_some_and(Value::is_string)),
        superseded_by_others: decision
            .get("superseded_by_someone_else")
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
            // Logos names the first few and counts the rest.
            .saturating_add(count(decision, "superseded_by_more").unwrap_or(0)),
    })
}

/// Whose a decision is, by the commit that brought its record in: an answer
/// that does not say, from a Logos older than the word or with a word newer
/// than this Niobe, is read as not known, so a record is never drawn as the
/// operator's on a guess.
fn whose(decision: &Value) -> Whose {
    match decision
        .get("introduced")
        .and_then(|introduced| introduced.get("whose"))
        .and_then(Value::as_str)
    {
        Some("yours") => Whose::Yours,
        Some("someone_else") => Whose::SomeoneElse,
        Some("not_committed") => Whose::NotCommitted,
        Some("this_machine") => Whose::ThisMachine,
        Some(_) | None => Whose::NotKnown,
    }
}

/// Who decided, in words: Logos tags a person and an agent, the agent with
/// its model where it is known.
fn by(by: &Value) -> Result<String, String> {
    match by.get("kind").and_then(Value::as_str) {
        Some("person") => Ok("a person".to_owned()),
        Some("agent") => Ok(by.get("model").and_then(Value::as_str).map_or_else(
            || "an agent".to_owned(),
            |model| format!("an agent, {model}"),
        )),
        _ => Err(unreadable("by")),
    }
}

fn work_row(row: &Value) -> Result<WorkRow, String> {
    Ok(WorkRow {
        work: text(row, "work")?,
        commits: number(row, "commits")?,
        added: number(row, "added")?,
        removed: number(row, "removed")?,
    })
}

fn model_tokens(row: &Value) -> Result<ModelTokens, String> {
    Ok(ModelTokens {
        model: text(row, "model")?,
        input: number(row, "input")?,
        output: number(row, "output")?,
        cache_write: number(row, "cache_write")?,
        cache_read: number(row, "cache_read")?,
    })
}

/// Why a facet was not read — Logos' `said` where its `read` is false — or
/// `None` where it was.
fn unread(facet: &Value) -> Result<Option<String>, String> {
    let read = facet
        .get("read")
        .and_then(Value::as_bool)
        .ok_or_else(|| unreadable("read"))?;
    Ok((!read).then(|| {
        facet
            .get("unread")
            .or_else(|| facet.get("said"))
            .and_then(Value::as_str)
            .unwrap_or("Logos did not read it.")
            .to_owned()
    }))
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a Value, String> {
    value.get(key).ok_or_else(|| unreadable(key))
}

fn list<'a>(
    value: &'a Value,
    key: &str,
) -> Result<impl Iterator<Item = &'a Value> + use<'a>, String> {
    bounded(field(value, key)?.as_array(), key)
}

fn bounded<'a>(
    items: Option<&'a Vec<Value>>,
    key: &str,
) -> Result<impl Iterator<Item = &'a Value> + use<'a>, String> {
    items
        .map(|items| items.iter().take(MOST_ITEMS))
        .ok_or_else(|| unreadable(key))
}

fn texts(value: &Value, key: &str) -> Result<Vec<String>, String> {
    list(value, key)?.map(|item| as_text(item, key)).collect()
}

fn text(value: &Value, key: &str) -> Result<String, String> {
    as_text(field(value, key)?, key)
}

fn as_text(value: &Value, key: &str) -> Result<String, String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| unreadable(key))
}

fn number(value: &Value, key: &str) -> Result<u64, String> {
    field(value, key)?.as_u64().ok_or_else(|| unreadable(key))
}

/// A figure Logos leaves out where it had nothing to read it from, as what the
/// commits did in a folder that is in no git repository.
fn read_number(value: &Value, key: &str) -> Result<Option<u64>, String> {
    value.get(key).map(|_| number(value, key)).transpose()
}

fn count(value: &Value, key: &str) -> Result<usize, String> {
    usize::try_from(number(value, key)?).map_err(|_| unreadable(key))
}

fn cell(value: &Value, key: &str) -> Result<u32, String> {
    as_cell(field(value, key)?)
}

fn as_cell(value: &Value) -> Result<u32, String> {
    value
        .as_u64()
        .and_then(|cell| u32::try_from(cell).ok())
        .ok_or_else(|| unreadable("a cell"))
}

/// Why an answer could not be read: a Logos newer or older than this Niobe
/// reads, named by the first field that is not as expected.
fn unreadable(key: &str) -> String {
    format!("Logos answered in a shape this Niobe does not read (at `{key}`)")
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRAWN: &str = include_str!("../tests/fixtures/logos/drawn.json");
    const STRUCTURE: &str = include_str!("../tests/fixtures/logos/structure.json");
    const NODE: &str = include_str!("../tests/fixtures/logos/node.json");
    const MARKS: &str = include_str!("../tests/fixtures/logos/marks.json");
    const WHOSE: &str = include_str!("../tests/fixtures/logos/whose.json");
    const WITHDRAWN: &str = include_str!("../tests/fixtures/logos/withdrawn.json");

    fn parsed(json: &str) -> Value {
        serde_json::from_str(json).expect("the fixture is the JSON logos printed")
    }

    #[test]
    fn a_files_marks_are_read_with_each_parts_lines_and_counts_as_logos_gave_them() {
        let read = marks(&parsed(MARKS)).expect("logos' own answer reads");

        assert_eq!(
            read.file,
            Standing {
                decisions: 1,
                rules: 0,
                theirs: 0
            }
        );
        let parts: Vec<_> = read
            .parts
            .iter()
            .map(|part| {
                (
                    part.part.as_str(),
                    part.first,
                    part.last,
                    part.standing.decisions,
                    part.standing.rules,
                    part.standing.theirs,
                )
            })
            .collect();
        assert_eq!(
            parts,
            [
                ("cargo repo . header/Header#", 1, 3, 1, 0, 0),
                ("cargo repo . header/impl#[Header]read().", 6, 8, 1, 1, 0),
            ]
        );
        assert_eq!(read.left_out, 0);
    }

    #[test]
    fn marks_in_a_shape_this_niobe_does_not_read_say_where() {
        let mut answer = parsed(MARKS);
        answer["marks"][1]["first"] = Value::from("six");

        let why = marks(&answer).expect_err("a line is a number");

        assert!(why.contains("`first`"), "{why}");
    }

    #[test]
    fn a_level_of_the_structure_is_read_with_what_each_component_is_for_as_logos_gave_it() {
        let read = structure(&parsed(STRUCTURE)).expect("logos' own answer reads");

        assert_eq!((read.at.len(), read.tests, read.left_out), (0, 0, 0));
        assert_eq!(read.unfit, Vec::<String>::new());
        let components: Vec<_> = read
            .components
            .iter()
            .map(|one| {
                (
                    one.name.as_str(),
                    one.kind.as_str(),
                    one.purpose.as_deref(),
                    one.label.len(),
                    one.part.as_deref(),
                    (one.files, one.opens),
                    (one.tokens, one.cache_read, one.lines),
                )
            })
            .collect();
        assert_eq!(
            components,
            [
                (
                    "reports",
                    "component",
                    Some("What is said of a shape: its area, once and twice."),
                    3,
                    None,
                    (2, true),
                    (676, 2_296, Some(16))
                ),
                (
                    "shapes",
                    "component",
                    Some("What a shape is."),
                    2,
                    Some("src/shapes.py"),
                    (1, false),
                    (669, 2_292, Some(9))
                ),
            ]
        );
        let links: Vec<_> = read
            .links
            .iter()
            .map(|link| (link.from.as_str(), link.to.as_str(), link.uses))
            .collect();
        assert_eq!(links, [("reports", "shapes", 6)]);
        let Drawing::Boxes(boxes) = read.drawing else {
            panic!("two components and one link are drawn as boxes");
        };
        assert_eq!((boxes.columns, boxes.rows), (28, 11));
    }

    #[test]
    fn a_figure_logos_left_out_with_no_repository_is_none_and_one_it_garbled_is_refused() {
        let mut drawn = parsed(DRAWN);
        let totals = &mut drawn["graph"]["parts"][0]["totals"];
        let totals = totals.as_object_mut().expect("a part has its totals");
        totals.remove("lines").expect("a repository's has lines");
        totals.remove("fixes").expect("a repository's has fixes");
        let read = level(&drawn).expect("a folder's answer reads");
        assert_eq!(read.parts[0].totals.lines, None);
        assert_eq!(read.parts[0].totals.fixes, None);
        assert_eq!(read.parts[1].totals.lines, Some(8));

        let mut made_of = parsed(STRUCTURE);
        let one = &mut made_of["structure"]["components"][0];
        one.as_object_mut()
            .expect("a component")
            .remove("lines")
            .expect("a repository's has lines");
        let read = structure(&made_of).expect("a folder's answer reads");
        assert_eq!(read.components[0].lines, None);

        made_of["structure"]["components"][0]["lines"] = Value::from("many");
        let why = structure(&made_of).expect_err("a word is no figure");
        assert!(why.contains("`lines`"), "{why}");
    }

    #[test]
    fn a_structure_in_a_shape_this_niobe_does_not_read_says_where() {
        let mut answer = parsed(STRUCTURE);
        answer["structure"]["components"][0]["opens"] = Value::from("yes");

        let why = structure(&answer).expect_err("it opens or it does not");

        assert!(why.contains("`opens`"), "{why}");
    }

    #[test]
    fn a_drawn_level_is_read_with_each_parts_totals_and_place_as_logos_gave_them() {
        let level = level(&parsed(DRAWN)).expect("logos' own answer reads");
        assert_eq!(level.at, "src");
        assert_eq!(level.left_out, 0);
        let parts: Vec<_> = level
            .parts
            .iter()
            .map(|part| {
                let totals = part.totals;
                (
                    part.name.as_str(),
                    part.kind.as_str(),
                    part.children,
                    totals.tokens,
                    totals.cache_read,
                    totals.lines,
                    totals.decisions,
                )
            })
            .collect();
        assert_eq!(
            parts,
            [
                ("shapes.py", "file", 2, 669, 2292, Some(9), 1),
                ("more.py", "file", 1, 0, 0, Some(8), 0),
                ("report.py", "file", 1, 338, 1148, Some(8), 0),
            ]
        );
        let Drawing::Boxes(boxes) = level.drawing else {
            panic!("three parts and two uses are drawn as boxes");
        };
        assert_eq!((boxes.columns, boxes.rows), (28, 9));
        let placed: Vec<_> = boxes
            .boxes
            .iter()
            .map(|at| (at.part.as_str(), at.column, at.row, at.width, at.height))
            .collect();
        assert_eq!(
            placed,
            [
                ("src/shapes.py", 0, 6, 13, 3),
                ("src/more.py", 1, 0, 11, 3),
                ("src/report.py", 15, 0, 13, 3),
            ]
        );
        let lines: Vec<_> = boxes
            .lines
            .iter()
            .map(|line| (line.rises, line.cells.len()))
            .collect();
        assert_eq!(lines, [(false, 2), (false, 4)]);
    }

    #[test]
    fn whose_each_decision_is_and_how_many_others_supersede_it_are_read_as_logos_gave_them() {
        let facets = facets(&parsed(WHOSE)).expect("logos' own answer reads");

        let read: Vec<_> = facets
            .decisions
            .iter()
            .map(|decided| {
                (
                    decided.what.as_str(),
                    decided.whose,
                    decided.superseded_by_others,
                )
            })
            .collect();
        assert_eq!(
            read,
            [
                ("Try a cache later.", Whose::ThisMachine, 0),
                ("Keep area in one function.", Whose::NotCommitted, 0),
                ("Area is width times height.", Whose::Yours, 1),
                ("Round the area down.", Whose::SomeoneElse, 0),
            ]
        );
    }

    #[test]
    fn a_decision_is_read_with_its_record_and_whether_a_commit_holds_it() {
        let read = facets(&parsed(WHOSE)).expect("logos' own answer reads");
        let committed: Vec<_> = read.decisions.iter().map(|one| one.committed).collect();
        assert_eq!(committed, [false, false, true, true]);
        assert_eq!(
            read.decisions[2].record,
            "5dc164b9f488939d8c011365ea524d9716cdbe4b03ae8891ea62d7fb94530b7e.md"
        );
    }

    #[test]
    fn records_superseding_a_decision_that_logos_counted_and_did_not_name_are_counted() {
        let mut answer = parsed(WHOSE);
        answer["decisions"]["shown"][2]["superseded_by_more"] = Value::from(196);
        let read = facets(&answer).expect("logos' own answer reads");
        assert_eq!(read.decisions[2].superseded_by_others, 197);
    }

    #[test]
    fn what_a_withdrawal_did_is_read_in_logos_words() {
        let recorded = parsed(WITHDRAWN);
        assert_eq!(
            withdrawn(&recorded),
            Ok(Withdrawn {
                said: vec![
                    "committed, so its file is left as it is and a withdrawal is recorded"
                        .to_owned()
                ],
                stands_again: true,
            })
        );
        assert!(withdrawn(&serde_json::json!({ "record": "a.md" })).is_err());
    }

    #[test]
    fn a_decision_logos_did_not_say_the_owner_of_is_read_as_not_known_never_as_yours() {
        let older = facets(&parsed(NODE)).expect("an older logos' answer reads");
        assert_eq!(older.decisions[0].whose, Whose::NotKnown);

        let mut answer = parsed(WHOSE);
        answer["decisions"]["shown"][2]["introduced"]["whose"] = Value::from("a_new_word");
        let newer = facets(&answer).expect("a word this niobe does not know reads");
        assert_eq!(newer.decisions[2].whose, Whose::NotKnown);
    }

    #[test]
    fn a_parts_facets_are_read_as_logos_gave_them_with_nothing_summed() {
        let facets = facets(&parsed(NODE)).expect("logos' own answer reads");
        assert_eq!(facets.part, "src/shapes.py");
        assert_eq!(facets.decisions_total, 1);
        assert_eq!(facets.decisions[0].what, "Area is width times height.");
        assert_eq!(facets.decisions[0].by, "a person");
        assert_eq!((facets.commits_read, facets.commits_in_all), (2, 2));
        assert_eq!((&facets.work_unread, &facets.tokens_unread), (&None, &None));
        let work: Vec<_> = facets
            .work
            .iter()
            .map(|row| (row.work.as_str(), row.commits, row.added, row.removed))
            .collect();
        assert_eq!(work, [("unknown", 1, 9, 0)]);
        let tokens: Vec<_> = facets
            .tokens
            .iter()
            .map(|row| {
                (
                    row.model.as_str(),
                    row.input,
                    row.output,
                    row.cache_write,
                    row.cache_read,
                )
            })
            .collect();
        assert_eq!(
            tokens,
            [
                ("claude-haiku-5-5", 6, 6, 8, 8),
                ("claude-opus-5-5", 61, 64, 524, 2284),
            ]
        );
        assert_eq!(
            facets.agents,
            Edits {
                edits: 1,
                counted: 1,
                added: 1,
                removed: 1,
            }
        );
    }

    /// The panel drawn from Logos' answers, as the loop hands them to the
    /// shell: each figure it shows is one `node --json` gave.
    #[test]
    fn the_panel_shows_the_figures_logos_node_answered() {
        use niobe_tui::logos::{Answer, Asked};
        let mut app = niobe_tui::App::new(niobe_tui::app::Repo::default());
        app.perform(niobe_tui::menu::Action::Screen(
            niobe_tui::screen::Screen::Logos,
        ));
        let key = |code| {
            ratatui::crossterm::event::KeyEvent::new(
                code,
                ratatui::crossterm::event::KeyModifiers::NONE,
            )
        };
        assert_eq!(app.take_logos_asks(), [Asked::Structure(Vec::new())]);
        app.logos_answered(Answer::Structure {
            at: Vec::new(),
            read: structure(&parsed(STRUCTURE)),
        });
        assert_eq!(app.take_logos_asks(), [], "`reports` is no one part");
        app.on_key(key(ratatui::crossterm::event::KeyCode::Down));
        assert_eq!(
            app.take_logos_asks(),
            [Asked::Part("src/shapes.py".to_owned())]
        );
        app.logos_answered(Answer::Part {
            part: "src/shapes.py".to_owned(),
            read: facets(&parsed(NODE)),
        });
        // The detail, which holds each model's tokens by kind.
        app.on_key(key(ratatui::crossterm::event::KeyCode::Char('d')));

        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 60))
            .expect("a terminal in memory");
        terminal
            .draw(|frame| niobe_tui::ui::draw(frame, &mut app))
            .expect("drawn in memory");
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect()
            })
            .collect();
        let shown = rows.join("\n");
        for figure in [
            "Decisions 1",
            "Area is width times height.",
            "a person",
            "2 commits read",
            "unknown",
            "haiku-5-5",
            "in 6 · out 6 · cache write 8",
            "cache read 8",
            "opus-5-5",
            "in 61 · out 64 · cache write 524",
            "cache read 2,284",
            "+9 −0",
            "1 edit",
            "+1 −1",
            "shared out",
        ] {
            assert!(shown.contains(figure), "no `{figure}` in:\n{shown}");
        }
    }

    #[test]
    fn a_folders_part_is_read_with_no_count_of_commits_and_a_repositorys_is_not() {
        let mut answer = parsed(NODE);
        let work = answer["work"].as_object_mut().expect("the work facet");
        work.remove("commits_read").expect("a repository's count");
        work.remove("commits_in_all").expect("a repository's count");
        let why = facets(&answer).expect_err("a history read has its count");
        assert!(why.contains("`commits_read`"), "{why}");

        answer["work"]["read"] = Value::from(false);
        answer["work"]["said"] = Value::from("there is no git repository here");
        let read = facets(&answer).expect("a folder's answer reads");

        assert_eq!(
            read.work_unread.as_deref(),
            Some("there is no git repository here")
        );
    }

    #[test]
    fn a_part_logos_did_not_read_the_history_of_has_its_reason_not_a_zero() {
        let work = serde_json::json!({"read": false, "said": "no git history here"});
        assert_eq!(unread(&work), Ok(Some("no git history here".to_owned())));
        let read = serde_json::json!({"read": true, "said": "read"});
        assert_eq!(unread(&read), Ok(None));
    }

    #[test]
    fn who_decided_is_said_in_words_with_the_agents_model() {
        let words = |value| by(&value);
        assert_eq!(
            words(serde_json::json!({"kind": "person"})),
            Ok("a person".to_owned())
        );
        assert_eq!(
            words(serde_json::json!({"kind": "agent", "model": "claude-opus-5-6"})),
            Ok("an agent, claude-opus-5-6".to_owned())
        );
        assert_eq!(
            words(serde_json::json!({"kind": "agent"})),
            Ok("an agent".to_owned())
        );
        assert!(words(serde_json::json!({"kind": "robot"})).is_err());
    }

    #[test]
    fn an_answer_of_another_shape_says_where_it_stopped_reading() {
        let read = level(&serde_json::json!({"graph": {"at": "."}}));
        assert_eq!(
            read,
            Err("Logos answered in a shape this Niobe does not read (at `parts`)".to_owned())
        );
    }

    #[test]
    fn a_line_turning_at_a_cell_past_any_terminal_is_refused() {
        let line = serde_json::json!({"rises": false, "route": [[0, 0], [5_000_000_000u64, 1]]});
        assert!(route(&line).is_err());
    }
}
