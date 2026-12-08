//! Operational transformation of simultaneous-editing ops (see [`crate::sync`]).
//!
//! The transform of [`crate::sync::Op`] for [`craft_collab_ot`]: `a.transform(b, a_first)` is `a`
//! as it applies after `b`. Only line inserts/deletes and sheet deletes change other ops;
//! registers and the rest of the sheet list pass through, except that of two writes of one
//! register the one ordered first is dropped. A position inside deleted lines drops the op.

use std::collections::HashSet;

use craft_collab_ot::core::Transform;
use gridcraft_formula::adjust::{Axis, Edit, adjust};

use crate::sync::{LineRef, Op, SheetId, SheetProp, WireFormula, host_name, map_sheet_names, next_sheet_name};
use crate::sync_anchor;
use crate::sync_obj::{self, ObjEdit, ObjKind};

type TablePut<'a> = (&'a serde_json::Value, &'a Vec<String>, &'a Vec<u64>);

/// Two changes of one table's properties at once (`x` after `by`). Its column span and its column
/// list go together (a list as long as the span), so they are one register, written by a change
/// that names `columns`; its rows are another, written by one that names `range`. Of each the
/// change ordered later wins, as of the other properties; a change that wins one of the two and
/// writes the range writes it with the rows and the span of the winners. `None`: nothing of `x`
/// is left.
fn table_put_over((item, mine, ends): TablePut, (theirs_item, theirs, theirs_ends): TablePut, x_later: bool) -> Option<(serde_json::Value, Vec<String>, Vec<u64>)> {
    let has = |p: &[String], f: &str| p.iter().any(|x| x == f);
    let wins = |f: &str| has(mine, f) && (x_later || !has(theirs, f));
    let (rows, cols) = (wins("range"), wins("columns"));
    let mut props: Vec<String> =
        mine.iter().filter(|p| *p != "range" && *p != "columns" && (x_later || !theirs.contains(p))).cloned().collect();
    // The range is written by a change that wrote it, or that wins a column list against one
    // that changed the list and its span (its span must go with its list). A change of the
    // names alone (`columns` without `range`) keeps the span, which the ids give: writing the
    // range then would put the rows by their numbers where the ids put them elsewhere.
    if !has(mine, "range") && !(cols && has(theirs, "columns") && has(theirs, "range")) {
        if cols {
            props.push("columns".into());
        }
        return if props.is_empty() { None } else { Some((item.clone(), props, Vec::new())) };
    }
    if !rows && !cols {
        return if props.is_empty() { None } else { Some((item.clone(), props, Vec::new())) };
    }
    // Where the rows and the span come from: mine where I win them or no one else wrote them.
    let rows_mine = rows || !has(theirs, "range");
    let cols_mine = cols || !has(theirs, "columns");
    let mut item = item.clone();
    let (r_src, c_src) = (if rows_mine { &item } else { theirs_item }, if cols_mine { &item } else { theirs_item });
    let range = |src: &serde_json::Value, end: &str, f: &str| src.get("range").and_then(|r| r.get(end)).and_then(|e| e.get(f)).cloned();
    let merged = [("start", "row", r_src), ("end", "row", r_src), ("start", "col", c_src), ("end", "col", c_src)]
        .map(|(end, f, src)| range(src, end, f));
    if let Some(r) = item.get_mut("range") {
        for ((end, f), v) in [("start", "row"), ("end", "row"), ("start", "col"), ("end", "col")].into_iter().zip(merged) {
            // (An end that is no object is left: indexing it would panic.)
            if let (Some(e), Some(v)) = (r.get_mut(end).and_then(serde_json::Value::as_object_mut), v) {
                e.insert(f.to_string(), v);
            }
        }
    }
    // The ids of the ends the same way (none when either side has none: the positions place it).
    // A change of the names alone over my change of the range alone leaves the span where my ids
    // have it (if I changed the list too, my span went with my list, which lost).
    let ends = match (rows_mine && (cols_mine || !has(theirs, "range") && !has(mine, "columns")), ends.len(), theirs_ends.len()) {
        (true, _, _) => ends.clone(),
        (false, 4, 4) => {
            let (r, c) = (if rows_mine { ends } else { theirs_ends }, if cols_mine { ends } else { theirs_ends });
            vec![r[0], r[1], c[2], c[3]]
        }
        _ => Vec::new(),
    };
    if cols {
        props.push("columns".into());
    }
    props.push("range".into());
    Some((item, props, ends))
}

/// `a.transform(b, a_first)`: `a` as it applies after `b` (see [`Transform`]). Stateless: formulas
/// travel with sheet ids in place of names ([`crate::sync`]), so no sheet list is needed here.
impl Transform for Op {
    fn transform(&self, other: &Op, a_first: bool) -> Vec<Op> {
        let mut out = over(self, other, !a_first);
        // A step-aside rename keeps the name it gave up when a line edit moves its table (the
        // item goes through the model's table type there, which has no such field).
        if let (Some((old, _)), Op::Obj { s, key, .. }) = (step_aside(self), self) {
            for o in &mut out {
                if let Op::Obj { s: s2, kind: ObjKind::Table, key: k2, edit: ObjEdit::Put { item, props: Some(_), .. } } = o
                    && (*s2, *k2) == (*s, *key)
                    && item.get(STEPPED_FROM).is_none()
                {
                    item[STEPPED_FROM] = serde_json::Value::String(old.to_string());
                }
            }
        }
        out
    }
}

/// On a thread put on a cell, transformed past a later thread put on it at once: the key of that
/// later thread, which steps down under this one (its replies come along).
pub const JOINS: &str = "joins";

/// Two new comments that join on one cell: two threads, or a thread and a note (neither one's text
/// is lost). Two notes do not: the later note stands, as a note written twice does.
fn both_threads(kind: ObjKind, a: &serde_json::Value, b: &serde_json::Value) -> bool {
    let threaded = |x: &serde_json::Value| x.get("threaded").and_then(serde_json::Value::as_bool).unwrap_or(false);
    kind == ObjKind::Comment && (threaded(a) || threaded(b))
}

/// `x` after `by`. `x_later`: `x` is ordered after `by` (decides a tie of two inserts at one index).
fn over(x: &Op, by: &Op, x_later: bool) -> Vec<Op> {
    if let (
        Op::Obj { s, kind: ObjKind::Table, key, edit: ObjEdit::Put { item, props: Some(mine), ends, .. } },
        Op::Obj { s: s2, kind: ObjKind::Table, key: key2, edit: ObjEdit::Put { item: theirs_item, props: Some(theirs), ends: theirs_ends, .. } },
    ) = (x, by)
        && (s, key) == (s2, key2)
    {
        return table_put_over((item, mine, ends), (theirs_item, theirs, theirs_ends), x_later)
            .map(|(item, props, ends)| Op::Obj { s: *s, kind: ObjKind::Table, key: *key, edit: ObjEdit::Put { item, props: Some(props), ends, sizes: Vec::new() } })
            .into_iter()
            .collect();
    }
    // Two threads (or a thread and a note) started on one cell at once: the later joins the earlier
    // as a reply (a cell has one thread, as in Excel). Made here, so that what comes after (the
    // earlier one turned into a note, or deleted) meets a reply on every client (see
    // [`sync_obj::apply`] for the client whose thread it was).
    if x_later
        && let (Op::Obj { s, kind: ObjKind::Comment, key, edit: ObjEdit::Put { item, props: None, .. } }, Op::Obj { s: s2, kind: ObjKind::Comment, key: key2, edit: ObjEdit::Put { item: other, props: None, .. } }) = (x, by)
        && s == s2
        && key != key2
        && item.get("at") == other.get("at")
        && both_threads(ObjKind::Comment, item, other)
    {
        let mut reply = serde_json::json!({"at": item["at"].clone(), "author": item["author"].clone(), "text": item["text"].clone(), "t": *key2});
        if let Some(d) = item.get("date") {
            reply["date"] = d.clone();
        }
        return vec![Op::Obj { s: *s, kind: ObjKind::Reply, key: *key, edit: ObjEdit::Put { item: reply, props: None, ends: Vec::new(), sizes: Vec::new() } }];
    }
    // Two writes of one register: the one ordered last wins, the other is not applied at all.
    if !x_later {
        match (x, by) {
            (Op::Row { s, i, .. }, Op::Row { s: s2, i: i2, .. }) | (Op::Col { s, i, .. }, Op::Col { s: s2, i: i2, .. }) if s == s2 && i == i2 => {
                return vec![];
            }
            (Op::Prop { s, p }, Op::Prop { s: s2, p: p2 }) if s == s2 && p.slot() == p2.slot() => return vec![],
            (Op::Name { scope, key, .. }, Op::Name { scope: s2, key: k2, .. }) if scope == s2 && key == k2 => return vec![],
            (Op::Book { p }, Op::Book { p: p2 }) if p.slot() == p2.slot() => return vec![],
            (Op::CellStyle { key, .. }, Op::CellStyle { key: k2, .. }) if key == k2 => return vec![],
            (
                Op::Obj { s, kind, key, edit: ObjEdit::Put { item, props: Some(mine), ends, sizes } },
                Op::Obj { s: s2, kind: k2, key: key2, edit: ObjEdit::Put { props: Some(theirs), .. } },
            ) if s == s2 && kind == k2 && key == key2 => {
                // Of one property the later write wins; other properties of the object both stay.
                let keep: Vec<String> = mine.iter().filter(|p| !theirs.contains(p)).cloned().collect();
                return if keep.is_empty() {
                    vec![]
                } else {
                    {
                        let (ends, sizes) =
                            if keep.iter().any(|p| sync_anchor::is_range_field(p)) { (ends.clone(), sizes.clone()) } else { (Vec::new(), Vec::new()) };
                        vec![Op::Obj { s: *s, kind: *kind, key: *key, edit: ObjEdit::Put { item: item.clone(), props: Some(keep), ends, sizes } }]
                    }
                };
            }
            // Two threads (or a thread and a note) put on one cell: the earlier stays, and the later
            // steps down under it as its first reply (the later turns into a reply op, see `over`'s
            // first rule): what comes on to the later one's replies follows it ([`JOINS`]).
            (
                Op::Obj { s, kind: ObjKind::Comment, key, edit: ObjEdit::Put { item, props: None, ends, sizes } },
                Op::Obj { s: s2, kind: ObjKind::Comment, key: key2, edit: ObjEdit::Put { item: other, props: None, .. } },
            ) if s == s2 && key != key2 && item.get("at") == other.get("at") && both_threads(ObjKind::Comment, item, other) => {
                let mut item = item.clone();
                item[JOINS] = serde_json::Value::from(*key2);
                return vec![Op::Obj { s: *s, kind: ObjKind::Comment, key: *key, edit: ObjEdit::Put { item, props: None, ends: ends.clone(), sizes: sizes.clone() } }];
            }
            // A note or link put on one cell twice: the later one stays. (Two threads, or a thread
            // and a note, put on one cell both stay: see above.)
            (
                Op::Obj { s, kind, edit: ObjEdit::Put { item, props: None, .. }, .. },
                Op::Obj { s: s2, kind: k2, edit: ObjEdit::Put { item: other, props: None, .. }, .. },
            ) if s == s2 && kind == k2 && kind.at_keyed() && item.get("at") == other.get("at") && !both_threads(*kind, item, other) => return vec![],
            (Op::Cells { s, items }, Op::Cells { s: s2, items: other }) if s == s2 => {
                let taken: HashSet<(u32, u32)> = other.iter().map(|(r, c, _)| (*r, *c)).collect();
                let keep: Vec<_> = items.iter().filter(|(r, c, _)| !taken.contains(&(*r, *c))).cloned().collect();
                return if keep.is_empty() { vec![] } else { vec![Op::Cells { s: *s, items: keep }] };
            }
            _ => {}
        }
    }
    // Two sheets given one name at once (two copies of a sheet, two renames): the one ordered first
    // keeps it, the later one is renamed `Name (2)` (Excel refuses a file with two sheets of one
    // name). The first one as it applies after the later carries that rename, put first so that
    // no two sheets have one name even for a moment.
    if let (Some((xs, xn)), Some((bs, bn))) = (sheet_name_of(x), sheet_name_of(by))
        && xs != bs
        && xn.eq_ignore_ascii_case(bn)
    {
        return if x_later {
            vec![with_sheet_name(x, next_sheet_name(xn))]
        } else {
            vec![Op::Prop { s: bs, p: SheetProp::Name(next_sheet_name(bn)) }, x.clone()]
        };
    }
    // Two tables given one name at once (names are unique in the workbook, as for sheets): the
    // later one becomes `Name_2`. (Formulas pointing at the name keep pointing at the name.)
    if let (Some((xs, xk, xn)), Some((bs, bk, bn))) = (table_name_of(x), table_name_of(by))
        && (xs, xk) != (bs, bk)
        && xn.eq_ignore_ascii_case(bn)
    {
        return if x_later {
            vec![with_table_name(x, next_table_name(xn))]
        } else {
            let Op::Obj { edit: ObjEdit::Put { item, .. }, .. } = &with_table_name(by, next_table_name(bn)) else { return vec![x.clone()] };
            // (The name it gives up goes along, for my formulas that named it: see [`step_aside`].)
            let mut item = item.clone();
            item[STEPPED_FROM] = serde_json::Value::String(bn.to_string());
            let rename = Op::Obj {
                s: bs,
                kind: ObjKind::Table,
                key: bk,
                edit: ObjEdit::Put { item, props: Some(vec!["name".into()]), ends: Vec::new(), sizes: Vec::new() },
            };
            vec![rename, x.clone()]
        };
    }
    // My formulas that named my table by the name it gave up name it by its new one.
    if let Some((old, new)) = step_aside(by)
        && matches!(x, Op::Cells { .. } | Op::Name { .. })
    {
        return vec![rename_table_in(x, old, new)];
    }
    // A new comment put on a reply's cell: one the reply's thread steps down under (see
    // [`JOINS`]) takes the reply on; one that takes the cell from the reply's thread or note drops
    // it, as a delete of that one would.
    if let (Op::Obj { s, kind: ObjKind::Reply, key, edit: ObjEdit::Put { item, props: None, ends, sizes } }, Op::Obj { s: s2, kind: ObjKind::Comment, key: head, edit: ObjEdit::Put { item: other, props: None, .. } }) = (x, by)
        && s == s2
        && item.get("at") == other.get("at")
        && let Some(t) = sync_obj::reply_thread(item)
        && t != *head
    {
        if other.get(JOINS).and_then(serde_json::Value::as_u64) != Some(t) {
            return vec![];
        }
        let mut item = item.clone();
        item["t"] = serde_json::Value::from(*head);
        return vec![Op::Obj { s: *s, kind: ObjKind::Reply, key: *key, edit: ObjEdit::Put { item, props: None, ends: ends.clone(), sizes: sizes.clone() } }];
    }
    // A reply to a thread another op has deleted goes with the thread (the delete wins).
    if let (Op::Obj { s, kind: ObjKind::Reply, edit: ObjEdit::Put { item, props: None, .. }, .. }, Op::Obj { s: s2, kind: ObjKind::Comment, key, edit: ObjEdit::Del }) = (x, by)
        && s == s2
        && sync_obj::reply_thread(item) == Some(*key)
    {
        return vec![];
    }
    // A change to an object another op has removed is gone with it.
    if let (Op::Obj { s, kind, key, edit: ObjEdit::Put { props: Some(_), .. } }, Op::Obj { s: s2, kind: k2, key: key2, edit: ObjEdit::Del }) = (x, by)
        && s == s2
        && kind == k2
        && key == key2
    {
        return vec![];
    }
    match by {
        Op::Lines { s, rows, at, count, insert, holes, ids } => over_lines(x, *s, *rows, *at, *count, *insert, holes, ids, x_later),
        // A name given to no sheet yet (on the wire every sheet that exists is an id) is the new
        // sheet's from now on, as it is where the sheet came first.
        Op::SheetAdd { id, shell, .. } => match (x, shell.get("name").and_then(|v| v.as_str())) {
            (Op::Name { scope, key, def: Some(d) }, Some(n)) => {
                let mut d = d.clone();
                d.formula = bind_sheet_name(&d.formula, n, *id);
                vec![Op::Name { scope: *scope, key: key.clone(), def: Some(d) }]
            }
            (Op::Cells { s, items }, Some(n)) => {
                let items = items
                    .iter()
                    .map(|(r, c, cell)| {
                        let mut cell = cell.clone();
                        if let Some(f) = cell.as_mut().and_then(|c| c.formula.as_mut()) {
                            f.text = bind_sheet_name(&f.text, n, *id);
                        }
                        (*r, *c, cell)
                    })
                    .collect();
                vec![Op::Cells { s: *s, items }]
            }
            _ => vec![x.clone()],
        },
        Op::SheetDelete { id } => match x {
            // A step-aside rename of my table whose sheet I deleted still says what my formulas
            // elsewhere that named the table name now (it finds no table to rename).
            Op::Obj { .. } if step_aside(x).is_some() => vec![x.clone()],
            Op::Cells { s, .. } | Op::Row { s, .. } | Op::Col { s, .. } | Op::Prop { s, .. } | Op::Lines { s, .. } | Op::Obj { s, .. } if s == id => {
                vec![]
            }
            Op::SheetMove { id: m, .. } if m == id => vec![],
            // A sheet's names go with it.
            Op::Name { scope, .. } if scope == id => vec![],
            _ => vec![x.clone()],
        },
        _ => vec![x.clone()],
    }
}

/// `text` with the sheet `name` (not an id) as the id `id`.
fn bind_sheet_name(text: &str, name: &str, id: SheetId) -> String {
    let Ok(e) = gridcraft_formula::parse(text) else { return text.to_string() };
    let hit = std::cell::Cell::new(false);
    let e = map_sheet_names(e, &|n| {
        (!n.starts_with('#') && n.eq_ignore_ascii_case(name)).then(|| {
            hit.set(true);
            host_name(id)
        })
    });
    if hit.get() { gridcraft_formula::print(&e) } else { text.to_string() }
}

/// The key of a step-aside rename's item holding the name the table gave up. Only the listed
/// property (`name`) of a rename is taken in, so it never reaches a model or a file.
const STEPPED_FROM: &str = "steppedFrom";

/// A rename made here for a table that stepped aside (see [`over`]): the name it gave up and
/// the one it has now. Only the client whose table it is gets one, in the ops it takes in.
pub(crate) fn step_aside(op: &Op) -> Option<(&str, &str)> {
    let Op::Obj { kind: ObjKind::Table, edit: ObjEdit::Put { item, props: Some(_), .. }, .. } = op else { return None };
    Some((item.get(STEPPED_FROM)?.as_str()?, item.get("name")?.as_str()?))
}

/// `x` with its formulas naming the table `old` naming `new` (a bare name too: a defined name of
/// the table's name is not looked at here, on the wire).
fn rename_table_in(x: &Op, old: &str, new: &str) -> Op {
    // (A formula that does not name it keeps its text as it is.)
    let text = |t: &str| {
        let Ok(e) = gridcraft_formula::parse(t) else { return t.to_string() };
        let n = crate::cmd::insert::rename_table_refs(e.clone(), old, new, true);
        if n == e { t.to_string() } else { gridcraft_formula::print(&n) }
    };
    match x {
        Op::Cells { s, items } => {
            let items = items
                .iter()
                .map(|(r, c, cell)| {
                    let mut cell = cell.clone();
                    if let Some(f) = cell.as_mut().and_then(|c| c.formula.as_mut()) {
                        f.text = text(&f.text);
                    }
                    (*r, *c, cell)
                })
                .collect();
            Op::Cells { s: *s, items }
        }
        Op::Name { scope, key, def: Some(d) } => {
            let mut d = d.clone();
            d.formula = text(&d.formula);
            Op::Name { scope: *scope, key: key.clone(), def: Some(d) }
        }
        _ => x.clone(),
    }
}

/// The table an op names and the name it gives it (a new table, a rename).
fn table_name_of(op: &Op) -> Option<(SheetId, u64, &str)> {
    match op {
        Op::Obj { s, kind: ObjKind::Table, key, edit: ObjEdit::Put { item, props, .. } } if props.as_ref().is_none_or(|p| p.iter().any(|x| x == "name")) => {
            item.get("name").and_then(|v| v.as_str()).map(|n| (*s, *key, n))
        }
        _ => None,
    }
}

/// `op` (see [`table_name_of`]) giving its table `name` instead.
fn with_table_name(op: &Op, name: String) -> Op {
    let mut op = op.clone();
    if let Op::Obj { edit: ObjEdit::Put { item, .. }, .. } = &mut op {
        item["name"] = serde_json::Value::String(name);
    }
    op
}

/// `Table1` → `Table1_2` → `Table1_3` (letters, digits and `_` stay a valid table name).
fn next_table_name(name: &str) -> String {
    let (base, k) = match name.rsplit_once('_') {
        Some((b, d)) if !b.is_empty() && !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()) => {
            (b, d.parse::<u32>().ok().and_then(|k| k.checked_add(1)).filter(|k| *k >= 2).unwrap_or(2))
        }
        _ => (name, 2),
    };
    let suffix = format!("_{k}");
    format!("{}{suffix}", base.chars().take(255usize.saturating_sub(suffix.len())).collect::<String>())
}

/// The sheet an op names and the name it gives it (a new sheet, a rename).
fn sheet_name_of(op: &Op) -> Option<(SheetId, &str)> {
    match op {
        Op::SheetAdd { id, shell, .. } => shell.get("name").and_then(|v| v.as_str()).map(|n| (*id, n)),
        Op::Prop { s, p: SheetProp::Name(n) } => Some((*s, n.as_str())),
        _ => None,
    }
}

/// `op` (see [`sheet_name_of`]) giving its sheet `name` instead.
fn with_sheet_name(op: &Op, name: String) -> Op {
    match op {
        Op::SheetAdd { id, after, shell } => {
            let mut shell = shell.clone();
            shell["name"] = serde_json::Value::String(name);
            Op::SheetAdd { id: *id, after: *after, shell }
        }
        Op::Prop { s, .. } => Op::Prop { s: *s, p: SheetProp::Name(name) },
        other => other.clone(),
    }
}

fn map_insert(i: u32, at: u32, n: u32) -> u32 {
    if i >= at { i.saturating_add(n) } else { i }
}

fn map_delete(i: u32, at: u32, n: u32) -> Option<u32> {
    if i < at {
        Some(i)
    } else if i >= at.saturating_add(n) {
        Some(i - n)
    } else {
        None
    }
}

fn map_line(i: u32, at: u32, n: u32, insert: bool) -> Option<u32> {
    if insert { Some(map_insert(i, at, n)) } else { map_delete(i, at, n) }
}

/// A formula that lives on sheet `host` (a room id), after a line edit on sheet `target`.
fn adjust_formula(f: &WireFormula, host: SheetId, target: SheetId, edit: &Edit) -> WireFormula {
    let text = match gridcraft_formula::parse(&f.text) {
        Ok(e) => gridcraft_formula::print(&adjust(e, &host_name(host), &host_name(target), edit)),
        Err(_) => f.text.clone(),
    };
    WireFormula { text, array: f.array }
}

#[allow(clippy::too_many_arguments)]
/// The rows of a table put whose ends are ids follow a row edit as numbers too: the ids place it,
/// but a change of the table by someone else that wins its columns (see [`table_put_over`])
/// leaves it with no ids, and then the numbers place it. Rows that all go leave it as it is.
fn follow_rows(item: &mut serde_json::Value, at: u32, count: u32, insert: bool, holes: &[(u32, u32)]) {
    let Some(r) = item.get("range").and_then(|r| serde_json::from_value::<gridcraft_core::RangeRef>(r.clone()).ok()) else { return };
    let map = crate::cmd::sheet::map_range;
    let held: u32 = holes.iter().map(|h| h.1).sum();
    let moved = match (holes.is_empty(), insert) {
        (true, true) => map(r, &Edit::Insert { axis: Axis::Rows, at, count }),
        (true, false) => map(r, &Edit::Delete { axis: Axis::Rows, at, count }),
        (false, _) => map(r, &Edit::Delete { axis: Axis::Rows, at, count }).and_then(|r| map(r, &Edit::Insert { axis: Axis::Rows, at, count: held })),
    };
    if let Some(m) = moved.and_then(|m| serde_json::to_value(m).ok()) {
        item["range"] = m;
    }
}

fn over_lines(x: &Op, s: SheetId, rows: bool, at: u32, count: u32, insert: bool, holes: &[(u32, u32)], by_ids: &LineRef, x_later: bool) -> Vec<Op> {
    // A delete of lines that were all gone already moves nothing (it only notes in the ids that
    // its author saw them go).
    if !insert && count == 0 {
        return vec![x.clone()];
    }
    // A name's formula follows the edit as the replay moves names (they live on no sheet).
    if let Op::Name { scope, key, def: Some(w) } = x {
        let axis = if rows { Axis::Rows } else { Axis::Cols };
        let edit = match (holes.is_empty(), insert) {
            (false, _) => Edit::DeleteKeep { axis, at, count, keep: holes.to_vec() },
            (true, true) => Edit::Insert { axis, at, count },
            (true, false) => Edit::Delete { axis, at, count },
        };
        let mut w = w.clone();
        if let Ok(e) = gridcraft_formula::parse(&w.formula) {
            w.formula = gridcraft_formula::print(&adjust(e, "\u{0}", &host_name(s), &edit));
        }
        return vec![Op::Name { scope: *scope, key: key.clone(), def: Some(w) }];
    }
    // The print area moves as the replay moves it (a delete with holes: the span goes, then the
    // lines that stand come back at its start); one whose lines all go is cleared, not dropped.
    if let Op::Prop { s: xs, p: SheetProp::PrintArea(Some(r)) } = x
        && *xs == s
    {
        let axis = if rows { Axis::Rows } else { Axis::Cols };
        let map = crate::cmd::sheet::map_range;
        let held: u32 = holes.iter().map(|h| h.1).sum();
        let moved = if holes.is_empty() {
            map(*r, &if insert { Edit::Insert { axis, at, count } } else { Edit::Delete { axis, at, count } })
        } else {
            map(*r, &Edit::Delete { axis, at, count }).and_then(|r| map(r, &Edit::Insert { axis, at, count: held }))
        };
        return vec![Op::Prop { s, p: SheetProp::PrintArea(moved) }];
    }
    // A change to something other than where a range object is stands whether or not the range
    // goes: the object may only be hidden (its ends are ids), and the change must reach it.
    if let Op::Obj { s: xs, kind, key, edit: ObjEdit::Put { item, props: Some(p), ends, .. } } = x
        && ends.is_empty()
        && sync_anchor::is_range_kind(*kind)
        && !p.iter().any(|f| sync_anchor::is_range_field(f))
    {
        let mut item = item.clone();
        let axis = if rows { Axis::Rows } else { Axis::Cols };
        // The item moves as it would (a table's columns follow an insert), but it is not dropped when its range goes.
        let moved = if holes.is_empty() {
            sync_obj::adjust_texts(*kind, &mut item, *xs, s, rows, at, count, insert);
            if *xs == s { sync_obj::shift_item(*kind, &item, rows, at, count, insert) } else { Some(item.clone()) }
        } else {
            let keep = Edit::DeleteKeep { axis, at, count, keep: holes.to_vec() };
            sync_obj::adjust_texts_by(*kind, &mut item, *xs, s, &keep);
            if *xs == s { sync_obj::shift_item_keep(*kind, &item, rows, at, count, holes) } else { Some(item.clone()) }
        };
        let mut p = p.clone();
        match moved {
            Some(m) => item = m,
            // A table whose columns all go: a change to its columns was to columns that are gone
            // (as when it comes first: the table that is hidden drops their names with them).
            None if *kind == ObjKind::Table && !rows => {
                p.retain(|f| f != "columns");
                if p.is_empty() {
                    return vec![];
                }
            }
            None => {}
        }
        return vec![Op::Obj { s: *xs, kind: *kind, key: *key, edit: ObjEdit::Put { item, props: Some(p), ends: Vec::new(), sizes: Vec::new() } }];
    }
    if !holes.is_empty()
        && let Op::Obj { s: xs, kind, key, edit: ObjEdit::Put { item, props, ends, sizes } } = x
    {
        if !ends.is_empty() {
            // Where it is stands on ids; the formulas in it still follow the edit.
            let mut item = item.clone();
            let keep = Edit::DeleteKeep { axis: if rows { Axis::Rows } else { Axis::Cols }, at, count, keep: holes.to_vec() };
            sync_obj::adjust_texts_by(*kind, &mut item, *xs, s, &keep);
            // A table's columns are lines of their own: its list follows the edit (the ids give
            // where it ends).
            if *xs == s
                && *kind == ObjKind::Table
                && !rows
                && let Some(moved) = sync_obj::shift_item_keep(*kind, &item, rows, at, count, holes)
            {
                item = moved;
            }
            if *xs == s && *kind == ObjKind::Table && rows {
                follow_rows(&mut item, at, count, false, holes);
            }
            return vec![Op::Obj { s: *xs, kind: *kind, key: *key, edit: ObjEdit::Put { item, props: props.clone(), ends: ends.clone(), sizes: sizes.clone() } }];
        }
        {
            // An object sees it as the replay does (see [`sync_obj::shift_item_keep`]).
            let mut item = item.clone();
            let keep = Edit::DeleteKeep { axis: if rows { Axis::Rows } else { Axis::Cols }, at, count, keep: holes.to_vec() };
            sync_obj::adjust_texts_by(*kind, &mut item, *xs, s, &keep);
            if *xs == s && kind.cell_bound() {
                // A cell's own object stays with its cell when its line is one that stands.
                match sync_obj::keep_at_item(&item, rows, at, count, holes) {
                    Some(moved) => item = moved,
                    None => return vec![],
                }
            } else if *xs == s {
                match sync_obj::shift_item_keep(*kind, &item, rows, at, count, holes) {
                    Some(moved) => item = moved,
                    None => return vec![],
                }
            }
            return vec![Op::Obj { s: *xs, kind: *kind, key: *key, edit: ObjEdit::Put { item, props: props.clone(), ends: ends.clone(), sizes: sizes.clone() } }];
        }
    }
    if !holes.is_empty()
        && let Op::Cells { s: xs, items } = x
    {
        {
            let axis = if rows { Axis::Rows } else { Axis::Cols };
            let keep = Edit::DeleteKeep { axis, at, count, keep: holes.to_vec() };
            let mut out = Vec::with_capacity(items.len());
            for (r, c, cell) in items {
                let cell = cell.as_ref().map(|w| {
                    let mut w = w.clone();
                    if let Some(f) = &w.formula {
                        w.formula = Some(adjust_formula(f, *xs, s, &keep));
                    }
                    w
                });
                let pos = |v: u32| if *xs == s { gridcraft_formula::adjust::map_index_keep(v, at, count, holes) } else { Some(v) };
                let (r2, c2) = if rows { (pos(*r), Some(*c)) } else { (Some(*r), pos(*c)) };
                if let (Some(r), Some(c)) = (r2, c2) {
                    out.push((r, c, cell));
                }
            }
            return if out.is_empty() { vec![] } else { vec![Op::Cells { s: *xs, items: out }] };
        }
    }
    if !holes.is_empty() && !matches!(x, Op::Lines { s: xs, rows: xr, .. } if *xs == s && *xr == rows) {
        // What other ops see of a delete with holes: the lines it removes, upper run first.
        let mut cur = vec![x.clone()];
        for (a, n) in deleted_runs(at, count, holes).into_iter().rev() {
            cur = cur.iter().flat_map(|o| over_lines(o, s, rows, a, n, false, &[], &LineRef::default(), x_later)).collect();
        }
        return cur;
    }
    let axis = if rows { Axis::Rows } else { Axis::Cols };
    let edit = if insert { Edit::Insert { axis, at, count } } else { Edit::Delete { axis, at, count } };
    match x {
        Op::Cells { s: xs, items } => {
            // A formula anywhere may point into the sheet that changed.
            let mut out = Vec::with_capacity(items.len());
            for (r, c, cell) in items {
                let cell = cell.as_ref().map(|w| {
                    let mut w = w.clone();
                    if let Some(f) = &w.formula {
                        w.formula = Some(adjust_formula(f, *xs, s, &edit));
                    }
                    w
                });
                if *xs != s {
                    out.push((*r, *c, cell));
                    continue;
                }
                let (r2, c2) = if rows { (map_line(*r, at, count, insert), Some(*c)) } else { (Some(*r), map_line(*c, at, count, insert)) };
                if let (Some(r), Some(c)) = (r2, c2) {
                    out.push((r, c, cell));
                }
            }
            if out.is_empty() { vec![] } else { vec![Op::Cells { s: *xs, items: out }] }
        }
        Op::Obj { s: xs, kind, key, edit: ObjEdit::Put { item, props, ends, sizes } } => {
            // The ends of a range stand on line ids: no line edit moves them as numbers (the formulas in it follow).
            if !ends.is_empty() {
                let mut item = item.clone();
                sync_obj::adjust_texts(*kind, &mut item, *xs, s, rows, at, count, insert);
                // A table's columns are lines of their own: its list follows the edit (the ids
                // give where it ends).
                if *xs == s
                    && *kind == ObjKind::Table
                    && !rows
                    && let Some(moved) = sync_obj::shift_item(*kind, &item, rows, at, count, insert)
                {
                    item = moved;
                }
                if *xs == s && *kind == ObjKind::Table && rows {
                    follow_rows(&mut item, at, count, insert, &[]);
                }
                return vec![Op::Obj { s: *xs, kind: *kind, key: *key, edit: ObjEdit::Put { item, props: props.clone(), ends: ends.clone(), sizes: sizes.clone() } }];
            }
            let mut item = item.clone();
            if *xs != s {
                // Only the formulas of a chart or sparkline can point at the sheet that changed.
                sync_obj::adjust_texts(*kind, &mut item, *xs, s, rows, at, count, insert);
            } else {
                sync_obj::adjust_texts(*kind, &mut item, *xs, s, rows, at, count, insert);
                match sync_obj::shift_item(*kind, &item, rows, at, count, insert) {
                    Some(moved) => item = moved,
                    None => return vec![],
                }
            }
            vec![Op::Obj { s: *xs, kind: *kind, key: *key, edit: ObjEdit::Put { item, props: props.clone(), ends: Vec::new(), sizes: Vec::new() } }]
        }
        Op::Row { s: xs, i, line } if *xs == s && rows => {
            map_line(*i, at, count, insert).map(|i| Op::Row { s: *xs, i, line: line.clone() }).into_iter().collect()
        }
        Op::Col { s: xs, i, line } if *xs == s && !rows => {
            map_line(*i, at, count, insert).map(|i| Op::Col { s: *xs, i, line: line.clone() }).into_iter().collect()
        }
        Op::Lines { s: xs, rows: xrows, at: xa, count: xn, insert: xi, holes: xh, ids: xids } if *xs == s && *xrows == rows => {
            // Two inserts at one index: when the ids say that one stands past a line the other
            // is in front of, that is the order (positions alone cannot see a dead line between).
            let both = *xi && insert && *xa == at && xids.base != 0 && by_ids.base != 0;
            let by_ids_side = if !both {
                None
            } else if let Some(o) = cmp_after(xids.after, by_ids.after) {
                // New lines go right behind the line they follow, so who follows the later
                // line is behind the other.
                match o {
                    std::cmp::Ordering::Less => Some(true),
                    std::cmp::Ordering::Greater => Some(false),
                    std::cmp::Ordering::Equal => None,
                }
            } else if xids.before != 0 && le_ids(xids.before, by_ids.after) {
                Some(true)
            } else if xids.after != 0 && le_ids(by_ids.before, xids.after) {
                Some(false)
            } else {
                None
            };
            lines_over_lines((*xa, *xn, *xi, xh.clone()), (at, count, insert, holes.to_vec()), by_ids_side.unwrap_or(x_later))
                .into_iter()
                .map(|(a, n, h)| {
                    let mut ids = xids.clone();
                    // Two inserts at one index: the new lines now stand next to the other's, and
                    // the ids remember on which side (the other may be deleted by the time they
                    // are put in the list).
                    if both && by_ids_side.is_none() {
                        // Only the neighbour the two share is replaced by the other's line.
                        if a == *xa + count && ids.after == by_ids.after {
                            ids.after = (by_ids.base + u64::from(count)).saturating_sub(1);
                        }
                    }
                    Op::Lines { s: *xs, rows, at: a, count: n, insert: *xi, holes: h, ids }
                })
                .collect()
        }
        _ => vec![x.clone()],
    }
}

/// Whether line `a` is known to stand at or before line `b`: they are the same line, or both
/// lines the sheet started with or a delete left at the end (their ids follow their order).
pub(crate) fn le_ids(a: u64, b: u64) -> bool {
    use crate::sync_ids::in_id_order as first;
    a == b || (a != 0 && b != 0 && first(a) && first(b) && a < b)
}

/// How the lines two inserts follow stand to each other, when it is known: 0 is the start, the
/// lines the sheet started with are in the order of their ids, anything else only equals itself.
fn cmp_after(a: u64, b: u64) -> Option<std::cmp::Ordering> {
    let rank = |i: u64| {
        if i == 0 {
            Some(0)
        } else if crate::sync_ids::in_id_order(i) {
            Some(i)
        } else {
            None
        }
    };
    if a == b {
        return Some(std::cmp::Ordering::Equal);
    }
    Some(rank(a)?.cmp(&rank(b)?))
}

/// A line edit: `(at, count, insert, holes)`.
type LineEdit = (u32, u32, bool, Vec<(u32, u32)>);

/// The runs `(at, len)` a delete removes: its span without the holes.
pub(crate) fn deleted_runs(at: u32, count: u32, holes: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut from = 0;
    for &(off, len) in holes {
        if off > from {
            out.push((at.saturating_add(from), off - from));
        }
        from = off.saturating_add(len);
    }
    if count > from {
        out.push((at.saturating_add(from), count - from));
    }
    out
}

/// How many of the lines below `v` the runs remove.
fn removed_below(runs: &[(u32, u32)], v: u32) -> u32 {
    runs.iter().map(|&(s, l)| v.saturating_sub(s).min(l)).sum()
}

/// `x` after `by`, on the same sheet and axis: what x becomes. A delete whose lines are all gone
/// already stays as a delete of none (count 0): it moves nothing, and its ids tell the lists that
/// its author saw those lines go. An insert that falls into lines a delete removes stays, and the
/// delete then leaves it standing (a hole) instead of being split around it.
fn lines_over_lines(x: LineEdit, by: LineEdit, x_later: bool) -> Vec<(u32, u32, Vec<(u32, u32)>)> {
    let (a, n, x_insert, xh) = x;
    let (p, m, by_insert, bh) = by;
    match (x_insert, by_insert) {
        (true, true) => {
            // Two inserts at one index: the later-ordered one goes first (stays at `a`).
            let a2 = if p < a || (p == a && !x_later) { a.saturating_add(m) } else { a };
            vec![(a2, n, vec![])]
        }
        (true, false) => {
            let runs = deleted_runs(p, m, &bh);
            vec![(a - removed_below(&runs, a), n, vec![])]
        }
        (false, true) => {
            if n == 0 {
                // A delete of none: only its place follows (nothing for the new lines to stand in).
                return vec![(if p <= a { a.saturating_add(m) } else { a }, 0, vec![])];
            }
            if p < a {
                return vec![(a.saturating_add(m), n, xh)];
            }
            if p > a.saturating_add(n) {
                return vec![(a, n, xh)];
            }
            // New lines inside or touching the span stand as holes in it, and the delete goes
            // on as if they were put in after it (that is how a client that deleted first sees it).
            let q = p - a;
            let mut holes: Vec<(u32, u32)> = Vec::new();
            for (off, len) in xh {
                if off.saturating_add(len) <= q {
                    holes.push((off, len));
                } else if off >= q {
                    holes.push((off.saturating_add(m), len));
                } else {
                    holes.push((off, q - off));
                    holes.push((q.saturating_add(m), off.saturating_add(len) - q));
                }
            }
            holes.push((q, m));
            vec![(a, n.saturating_add(m), merge_runs(holes))]
        }
        (false, false) => {
            let gone = deleted_runs(p, m, &bh);
            let (lo, hi) = (a - removed_below(&gone, a), a.saturating_add(n) - removed_below(&gone, a.saturating_add(n)));
            // The lines this delete still has to remove, where they stand after `by`.
            let mut left: Vec<(u32, u32)> = Vec::new();
            for (s, l) in deleted_runs(a, n, &xh) {
                let mut at = s;
                let end = s.saturating_add(l);
                for &(gs, gl) in &gone {
                    if gs >= end || gs.saturating_add(gl) <= at {
                        continue;
                    }
                    if gs > at {
                        left.push((at, gs - at));
                    }
                    at = gs.saturating_add(gl).min(end).max(at);
                }
                if at < end {
                    left.push((at, end - at));
                }
            }
            let left: Vec<(u32, u32)> = left.into_iter().map(|(s, l)| (s - removed_below(&gone, s), l)).collect();
            if left.is_empty() {
                return vec![(lo, 0, vec![])];
            }
            // What stands in the span: everything else.
            let mut holes = Vec::new();
            let mut from = lo;
            for (s, l) in merge_runs(left) {
                if s > from {
                    holes.push((from - lo, s - from));
                }
                from = s.saturating_add(l);
            }
            if hi > from {
                holes.push((from - lo, hi - from));
            }
            vec![(lo, hi - lo, holes)]
        }
    }
}

/// Runs sorted and joined where they touch.
fn merge_runs(mut runs: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    runs.retain(|r| r.1 > 0);
    runs.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::new();
    for (s, l) in runs {
        match out.last_mut() {
            Some(last) if last.0.saturating_add(last.1) >= s => last.1 = last.0.saturating_add(last.1).max(s.saturating_add(l)) - last.0,
            _ => out.push((s, l)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::lines_over_lines;

    /// A table change whose range ends are no objects (it fails the checks, but the transform
    /// must not panic on it either) moved over my change of the columns.
    #[test]
    fn a_table_range_of_the_wrong_form_does_not_panic_the_transform() {
        let bad = serde_json::json!({"range": {"start": 1, "end": 1}});
        let mine = serde_json::json!({"range": {"start": {"row": 0, "col": 0}, "end": {"row": 4, "col": 2}}, "columns": ["a", "b", "c"]});
        let (range, columns) = (vec!["range".to_string()], vec!["columns".to_string()]);
        let got = super::table_put_over((&bad, &range, &Vec::new()), (&mine, &columns, &Vec::new()), true);
        assert!(got.is_some());
    }

    /// Two changes of one table at once that write its rows, its columns or both: in either order
    /// of the server, both clients end with the same table, and its column list fits its span
    /// (seed 2213: rows taken back by an undo while a column went in).
    #[test]
    fn two_changes_of_a_table_agree_and_keep_its_columns_fitting() {
        use crate::sync::Op;
        use crate::sync_obj::{ObjEdit, ObjKind};
        use serde_json::{Value, json};
        let put = |rows: [u32; 2], cols: [u32; 2], names: &[&str], props: &[&str], tag: u64| Op::Obj {
            s: 1,
            kind: ObjKind::Table,
            key: 9,
            edit: ObjEdit::Put {
                item: json!({"range": {"start": {"row": rows[0], "col": cols[0]}, "end": {"row": rows[1], "col": cols[1]}}, "columns": names, "style": tag}),
                props: Some(props.iter().map(|p| p.to_string()).collect()),
                ends: vec![tag, tag + 1, tag + 2, tag + 3],
                sizes: Vec::new(),
            },
        };
        // The table and what each change wrote, field by field.
        let apply = |t: &mut Value, op: &[Op]| {
            for o in op {
                if let Op::Obj { edit: ObjEdit::Put { item, props: Some(p), .. }, .. } = o {
                    for f in p {
                        t[f.as_str()] = item[f.as_str()].clone();
                    }
                }
            }
        };
        let fits = |t: &Value| {
            let w = t["range"]["end"]["col"].as_u64().unwrap() - t["range"]["start"]["col"].as_u64().unwrap() + 1;
            t["columns"].as_array().unwrap().len() as u64 == w
        };
        let start = json!({"range": {"start": {"row": 0, "col": 3}, "end": {"row": 2, "col": 3}}, "columns": ["b"], "style": 0});
        // Rows changed (undo of a row delete), a column put in, a header renamed, the table moved
        // down, a style changed.
        let edits = [
            put([0, 3], [3, 3], &["b"], &["range"], 10),
            put([0, 2], [2, 3], &["a", "b"], &["columns", "range"], 20),
            put([0, 2], [3, 3], &["B"], &["columns"], 30),
            put([1, 4], [3, 3], &["b"], &["range", "style"], 40),
            put([0, 2], [3, 3], &["b"], &["style"], 50),
        ];
        for a in &edits {
            for b in &edits {
                // `a` ordered first, `b` after it.
                let (mut one, mut two) = (start.clone(), start.clone());
                apply(&mut one, std::slice::from_ref(a));
                apply(&mut one, &super::over(b, a, true));
                apply(&mut two, std::slice::from_ref(b));
                apply(&mut two, &super::over(a, b, false));
                assert_eq!(one, two, "{a:?} then {b:?}");
                assert!(fits(&one), "{a:?} then {b:?}: {one}");
            }
        }
    }

    fn e(at: u32, n: u32, ins: bool) -> super::LineEdit {
        (at, n, ins, vec![])
    }

    #[test]
    fn deletes_that_overlap_remove_only_what_is_left() {
        // x deletes 2..6, by deleted 4..8: 2..4 is left.
        assert_eq!(lines_over_lines(e(2, 4, false), e(4, 4, false), true), vec![(2, 2, vec![])]);
        // x inside by: a delete of none is left (its ids still say what its author saw go).
        assert_eq!(lines_over_lines(e(5, 2, false), e(4, 4, false), true), vec![(4, 0, vec![])]);
        // And it stays one over later edits.
        assert_eq!(lines_over_lines(e(4, 0, false), e(1, 3, false), true), vec![(1, 0, vec![])]);
        assert_eq!(lines_over_lines(e(4, 0, false), e(2, 3, true), true), vec![(7, 0, vec![])]);
        // by before x: x moves up.
        assert_eq!(lines_over_lines(e(6, 2, false), e(2, 3, false), true), vec![(3, 2, vec![])]);
    }

    #[test]
    fn an_insert_inside_a_delete_leaves_a_hole() {
        // x deletes 2..8 (6 lines); by inserts 3 at 5: the three new lines stand in the middle.
        assert_eq!(lines_over_lines(e(2, 6, false), e(5, 3, true), true), vec![(2, 9, vec![(3, 3)])]);
        // Touching the span counts as inside.
        assert_eq!(lines_over_lines(e(2, 6, false), e(2, 1, true), true), vec![(2, 7, vec![(0, 1)])]);
        assert_eq!(lines_over_lines(e(2, 6, false), e(8, 1, true), true), vec![(2, 7, vec![(6, 1)])]);
    }

    #[test]
    fn two_inserts_at_one_index_are_ordered() {
        assert_eq!(lines_over_lines(e(4, 2, true), e(4, 3, true), true), vec![(4, 2, vec![])]);
        assert_eq!(lines_over_lines(e(4, 3, true), e(4, 2, true), false), vec![(6, 3, vec![])]);
    }

    /// The lines after an edit: a delete removes its span except the holes.
    fn run(mut v: Vec<u32>, op: &super::LineEdit, tag: u32) -> Vec<u32> {
        let (a, n, ins, holes) = op;
        if *ins {
            let at = (*a as usize).min(v.len());
            for k in 0..*n {
                v.insert(at + k as usize, tag + k);
            }
        } else {
            for (s, l) in super::deleted_runs(*a, *n, holes).into_iter().rev() {
                let (s, l) = (s as usize, l as usize);
                if s < v.len() {
                    v.drain(s..(s + l).min(v.len()));
                }
            }
        }
        v
    }

    /// Whatever the order two line edits reach a client in, the lines end up the same.
    #[test]
    fn line_edits_commute_after_transformation() {
        // (A delete of none too: what is left of one whose lines were all gone.)
        let all: Vec<super::LineEdit> = (0..7).flat_map(|a| (1..4).flat_map(move |n| [e(a, n, true), e(a, n, false)]).chain([e(a, 0, false)])).collect();
        for a in &all {
            for b in &all {
                let base: Vec<u32> = (0..10).collect();
                let mut left = run(base.clone(), a, 100);
                for p in super::lines_over_lines(b.clone(), a.clone(), true) {
                    left = run(left, &(p.0, p.1, b.2, p.2), 200);
                }
                let mut right = run(base, b, 200);
                for p in super::lines_over_lines(a.clone(), b.clone(), false) {
                    right = run(right, &(p.0, p.1, a.2, p.2), 100);
                }
                assert_eq!(left, right, "a {a:?} b {b:?}");
            }
        }
    }

    use crate::sync::{Op, WireCell};
    use craft_collab_ot::core::transform_seq;
    use gridcraft_core::Value;
    use gridcraft_model::Style;

    /// Rows of one sheet, each holding the tag of the cell set in column 0 (0 = none).
    fn apply(rows: &mut Vec<u32>, op: &Op) {
        match op {
            Op::Lines { at, count, insert, holes, .. } => {
                if *insert {
                    let at = (*at as usize).min(rows.len());
                    rows.splice(at..at, std::iter::repeat_n(0, *count as usize));
                } else {
                    for (s, l) in super::deleted_runs(*at, *count, holes).into_iter().rev() {
                        let (s, l) = (s as usize, l as usize);
                        if s < rows.len() {
                            rows.drain(s..(s + l).min(rows.len()));
                        }
                    }
                }
            }
            Op::Cells { items, .. } => {
                for (r, _, cell) in items {
                    let r = *r as usize;
                    if r < rows.len() {
                        rows[r] = match cell {
                            Some(w) => match w.value {
                                Value::Number(x) => x as u32,
                                _ => 0,
                            },
                            None => 0,
                        };
                    }
                }
            }
            _ => {}
        }
    }

    struct R(u64);
    impl R {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// A random sequence of edits that is valid on `len` rows (it tracks the length).
    fn random_seq(r: &mut R, mut len: u32, tag: u32) -> Vec<Op> {
        let mut out = Vec::new();
        for k in 0..(1 + r.below(5)) {
            match r.below(3) {
                0 if len > 0 => out.push(Op::Cells {
                    s: 1,
                    items: vec![(
                        r.below(len as u64) as u32,
                        0,
                        Some(WireCell { value: Value::Number((tag + k as u32) as f64), formula: None, style: Style::default() }),
                    )],
                }),
                1 => {
                    let (at, n) = (r.below(len as u64 + 1) as u32, 1 + r.below(2) as u32);
                    out.push(Op::Lines { s: 1, rows: true, at, count: n, insert: true, holes: vec![], ids: Default::default() });
                    len += n;
                }
                _ if len > 0 => {
                    let at = r.below(len as u64) as u32;
                    let n = (1 + r.below(2) as u32).min(len - at);
                    out.push(Op::Lines { s: 1, rows: true, at, count: n, insert: false, holes: vec![], ids: Default::default() });
                    len -= n;
                }
                _ => {}
            }
        }
        out
    }

    /// Two sequences made from one state converge whichever is ordered first.
    #[test]
    fn sequences_converge_after_transformation() {
        let mut r = R(0x9E37_79B9_7F4A_7C15);
        for case in 0..20_000 {
            let a = random_seq(&mut r, 8, 100);
            let b = random_seq(&mut r, 8, 200);
            let (a2, b2) = transform_seq(&a, &b, true);
            let mut left: Vec<u32> = vec![0; 8];
            for op in a.iter().chain(&b2) {
                apply(&mut left, op);
            }
            let mut right: Vec<u32> = vec![0; 8];
            for op in b.iter().chain(&a2) {
                apply(&mut right, op);
            }
            assert_eq!(left, right, "case {case}\n a {a:?}\n b {b:?}\n a2 {a2:?}\n b2 {b2:?}");
        }
    }
}
