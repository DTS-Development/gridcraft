//! The checks an op from another editor passes before it is taken in. The server orders ops and
//! does not read them, so an op may be anything that parses: one with a span past the grid, holes
//! out of order, or a run of ids four billion long would stall or crash every editor in the room.
//!
//! The checks read the op alone (no document state), so every editor turns the same ops down. An
//! entry with an op that fails is taken in with no ops (see [`crate::DocState::sync_apply`]): its
//! server order still counts, so the room goes on, and a saved copy never stops before it.

use gridcraft_core::{MAX_COLS, MAX_ROWS};

use crate::sync::{BookProp, FALLBACK, LineRef, Op, SheetId, SheetProp, WireLine};
use crate::sync_anchor;
use crate::sync_obj::ObjEdit;

/// Sheet ids, keys and leases stay below this (a line id holds a sheet id in 40 bits, see
/// [`crate::sync_ids::initial_id`]; the server hands ids out below 2^53).
pub const MAX_ID: u64 = 1 << 40;

/// The most a position or a count may be on the wire. Above the grid: an edit moved over other
/// edits can stand past its end (the grid drops it when applied); far below `u32::MAX`, so the
/// sums the transform makes do not wrap.
pub const MAX_WIRE: u32 = 1 << 24;

/// Whether every op of an entry may be taken in.
pub fn check_ops(ops: &[Op]) -> Result<(), String> {
    ops.iter().try_for_each(check_op)
}

/// Whether `op` may be taken in (see the module comment).
pub fn check_op(op: &Op) -> Result<(), String> {
    match op {
        Op::Cells { s, items } => {
            sheet(*s)?;
            items.iter().try_for_each(|(r, c, _)| pos(*r, "row").and(pos(*c, "column")))
        }
        Op::Row { s, i, line } | Op::Col { s, i, line } => {
            sheet(*s)?;
            pos(*i, "line")?;
            line.as_ref().map_or(Ok(()), wire_line)
        }
        Op::Prop { s, p } => {
            sheet(*s)?;
            prop(p)
        }
        Op::Lines { s, at, count, insert, holes, ids, .. } => {
            sheet(*s)?;
            lines(*at, *count, *insert, holes, ids)
        }
        Op::SheetAdd { id, after, shell } => {
            sheet(*id)?;
            if let Some(a) = after {
                sheet(*a)?;
            }
            let name = shell.get("name").and_then(|v| v.as_str()).ok_or("a new sheet has no name")?;
            sheet_name(name)
        }
        Op::SheetDelete { id } => sheet(*id),
        Op::SheetMove { id, after } => {
            sheet(*id)?;
            after.map_or(Ok(()), sheet)
        }
        Op::Name { scope, key, def } => {
            if *scope != 0 {
                sheet(*scope)?;
            }
            if key.is_empty() || key.chars().count() > 255 {
                return Err("a name that is empty or too long".into());
            }
            match def {
                Some(d) if d.name.to_lowercase() != *key => Err("a name that is not its key".into()),
                _ => Ok(()),
            }
        }
        Op::Book { p } => book(p),
        Op::CellStyle { key, def } => {
            if key.is_empty() || key.chars().count() > 255 {
                return Err("a style name that is empty or too long".into());
            }
            match def {
                Some((n, _)) if n.to_lowercase() != *key => Err("a style name that is not its key".into()),
                _ => Ok(()),
            }
        }
        Op::Obj { s, kind, edit, .. } => {
            sheet(*s)?;
            if let ObjEdit::Put { sizes, .. } = edit
                && !sizes.is_empty()
            {
                // The author's sizes of the lines under a floating object: no more than two axes have.
                if !sync_anchor::is_float_kind(*kind) || sizes.len() > 2 * crate::sync_ids::AXIS_LEN as usize {
                    return Err("line sizes on an object that has none, or too many".into());
                }
                sizes.iter().try_for_each(|(_, b)| finite(f32::from_bits(*b), "a line size"))?;
            }
            if let ObjEdit::Put { ends, .. } = edit
                && sync_anchor::is_float_kind(*kind)
                && ends.len() >= 6
            {
                // A floating object's offsets in its corner cells, as f32 bits.
                for e in &ends[4..6] {
                    let v = u32::try_from(*e).map(f32::from_bits).map_err(|_| "an object offset is not a number")?;
                    finite(v, "an object offset")?;
                }
            }
            Ok(())
        }
    }
}

fn book(p: &BookProp) -> Result<(), String> {
    match p {
        BookProp::Calc(c) => {
            if !(1..=gridcraft_model::CalcSettings::MAX_ITERATIONS).contains(&c.max_iterations) {
                return Err("iterations out of range".into());
            }
            if c.max_change.is_finite() && c.max_change >= 0.0 { Ok(()) } else { Err("a maximum change that is not a number".into()) }
        }
        // (A spin count past the maximum would make unlocking hang.)
        BookProp::Structure(_, Some(gridcraft_model::PasswordHash::Iterated { spin_count, .. })) if *spin_count > gridcraft_model::password::MAX_SPIN_COUNT => {
            Err("a spin count past the maximum".into())
        }
        _ => Ok(()),
    }
}

fn sheet(id: SheetId) -> Result<(), String> {
    if id == 0 || id == FALLBACK || id >= MAX_ID { Err(format!("bad sheet id {id}")) } else { Ok(()) }
}

fn pos(v: u32, what: &str) -> Result<(), String> {
    if v >= MAX_WIRE { Err(format!("a {what} past the grid: {v}")) } else { Ok(()) }
}

fn finite(v: f32, what: &str) -> Result<(), String> {
    if v.is_finite() && v >= 0.0 { Ok(()) } else { Err(format!("{what} is not a size: {v}")) }
}

fn wire_line(l: &WireLine) -> Result<(), String> {
    l.size.map_or(Ok(()), |v| finite(v, "a line size"))
}

fn prop(p: &SheetProp) -> Result<(), String> {
    match p {
        SheetProp::Name(n) => sheet_name(n),
        SheetProp::Freeze(Some((r, c))) if *r > MAX_ROWS || *c > MAX_COLS => Err("a freeze past the grid".into()),
        SheetProp::ColWidth(v) | SheetProp::RowHeight(v) => finite(*v, "a default size"),
        SheetProp::PrintArea(Some(r)) => {
            pos(r.start.row, "row").and(pos(r.end.row, "row")).and(pos(r.start.col, "column")).and(pos(r.end.col, "column"))
        }
        SheetProp::Print(p) => {
            p.margins.iter().try_for_each(|v| finite(*v, "a margin"))?;
            let lines = [p.title_rows, p.title_cols].into_iter().flatten().flat_map(|(a, b)| [a, b]);
            lines.chain(p.row_breaks.iter().copied()).chain(p.col_breaks.iter().copied()).try_for_each(|v| pos(v, "line"))?;
            if p.row_breaks.len() + p.col_breaks.len() > crate::sync_ids::AXIS_LEN as usize {
                return Err("too many page breaks".into());
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The rules a sheet name keeps (a name already taken is told apart by the editors, see
/// [`crate::sync::next_sheet_name`]).
pub fn sheet_name(name: &str) -> Result<(), String> {
    gridcraft_model::Workbook::sheet_name_rules(name)
}

/// A line edit: the span, the holes in it (sorted, apart, inside it) and the ids it carries.
fn lines(at: u32, count: u32, insert: bool, holes: &[(u32, u32)], ids: &LineRef) -> Result<(), String> {
    pos(at, "line")?;
    if count > MAX_WIRE || at.checked_add(count).is_none_or(|e| e > MAX_WIRE) {
        return Err(format!("a line span past the grid: {at} + {count}"));
    }
    if insert && !holes.is_empty() {
        return Err("an insert with holes".into());
    }
    let mut from = 0u32;
    for &(off, len) in holes {
        let end = off.checked_add(len).filter(|e| len > 0 && off >= from && *e <= count).ok_or("holes out of order or past the span")?;
        from = end;
    }
    if ids.base != 0 && (ids.base >> 63 != 1 || ids.base & ((1 << 22) - 1) != 0 || (ids.base >> 22) & ((1 << 41) - 1) >= MAX_ID) {
        return Err("a line id lease of the wrong form".into());
    }
    if insert && !ids.del.is_empty() {
        return Err("an insert that deletes ids".into());
    }
    let mut total = 0u64;
    for &(first, len) in &ids.del {
        if len == 0 || first.checked_add(u64::from(len)).is_none() {
            return Err("a deleted id run of the wrong form".into());
        }
        total += u64::from(len);
    }
    // Not bounded by `count`: a delete moved over another one keeps the ids the author saw, the
    // lines already gone included. The author never sees more lines than an axis has.
    if total > u64::from(crate::sync_ids::AXIS_LEN) {
        return Err("more deleted ids than an axis has".into());
    }
    if ids.by >= MAX_ID || ids.n >= MAX_ID {
        return Err("an edit count out of range".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lines(at: u32, count: u32, insert: bool, holes: Vec<(u32, u32)>, ids: LineRef) -> Op {
        Op::Lines { s: 1, rows: true, at, count, insert, holes, ids }
    }
    fn del(runs: Vec<(u64, u32)>) -> LineRef {
        LineRef { del: runs, ..LineRef::default() }
    }

    #[test]
    fn holes_must_be_sorted_apart_and_inside_the_span() {
        let ok = |h: Vec<(u32, u32)>| check_op(&lines(0, 10, false, h, LineRef::default())).is_ok();
        assert!(ok(vec![(0, 2), (4, 6)]));
        assert!(!ok(vec![(0, u32::MAX)]));
        assert!(!ok(vec![(4, 2), (0, 2)]));
        assert!(!ok(vec![(0, 3), (2, 2)]));
        assert!(!ok(vec![(3, 0)]));
        assert!(!ok(vec![(9, 2)]));
        assert!(!ok(vec![(u32::MAX, 2)]));
        assert!(check_op(&lines(0, 3, true, vec![(0, 1)], LineRef::default())).is_err());
    }

    #[test]
    fn workbook_settings_keep_their_limits() {
        let calc = |n: u32, d: f64| check_op(&Op::Book { p: BookProp::Calc(Box::new(gridcraft_model::CalcSettings { max_iterations: n, max_change: d, ..Default::default() })) });
        assert!(calc(100, 0.001).is_ok());
        assert!(calc(0, 0.001).is_err());
        assert!(calc(100, f64::NAN).is_err());
        let spin = |n: u32| {
            let pw = gridcraft_model::PasswordHash::Iterated { algorithm: "SHA-512".into(), hash: String::new(), salt: String::new(), spin_count: n };
            check_op(&Op::Book { p: BookProp::Structure(true, Some(pw)) })
        };
        assert!(spin(100_000).is_ok());
        assert!(spin(u32::MAX).is_err());
        let style = |k: &str, n: &str| check_op(&Op::CellStyle { key: k.into(), def: Some((n.into(), Default::default())) });
        assert!(style("mine", "Mine").is_ok());
        assert!(style("mine", "Other").is_err());
    }

    #[test]
    fn a_name_is_its_key_and_on_a_real_sheet() {
        let def = |n: &str| Some(crate::sync::WireName { name: n.into(), formula: "1".into(), comment: String::new(), hidden: false });
        let name = |scope: u64, key: &str, d| check_op(&Op::Name { scope, key: key.into(), def: d });
        assert!(name(0, "rate", def("Rate")).is_ok());
        assert!(name(7, "rate", None).is_ok());
        assert!(name(0, "rate", def("Other")).is_err());
        assert!(name(0, "", None).is_err());
        assert!(name(0, &"a".repeat(256), None).is_err());
        assert!(name(FALLBACK, "rate", None).is_err());
        assert!(name(MAX_ID, "rate", None).is_err());
    }

    #[test]
    fn spans_and_ids_stay_in_range() {
        assert!(check_op(&lines(5, 3, false, vec![], del(vec![(7, 3)]))).is_ok());
        assert!(check_op(&lines(u32::MAX, 1, true, vec![], LineRef::default())).is_err());
        assert!(check_op(&lines(1, u32::MAX, true, vec![], LineRef::default())).is_err());
        assert!(check_op(&lines(MAX_WIRE - 1, 2, true, vec![], LineRef::default())).is_err());
        assert!(check_op(&lines(0, 1, false, vec![], del(vec![(1, u32::MAX)]))).is_err());
        assert!(check_op(&lines(0, 1, false, vec![], del(vec![(1, 4), (9, 4)]))).is_ok());
        assert!(check_op(&lines(0, 1, false, vec![], del(vec![(u64::MAX, 2)]))).is_err());
        assert!(check_op(&lines(0, 1, false, vec![], del(vec![(4, 0)]))).is_err());
        let base = |b: u64| check_op(&lines(0, 1, true, vec![], LineRef { base: b, ..LineRef::default() })).is_ok();
        assert!(base((1 << 63) | (5 << 22)));
        assert!(!base(u64::MAX));
        assert!(!base(5 << 22));
        assert!(!base((1 << 63) | (5 << 22) | 1));
    }

    #[test]
    fn sheets_names_and_sizes_keep_the_rules() {
        assert!(check_op(&Op::SheetDelete { id: 0 }).is_err());
        assert!(check_op(&Op::SheetDelete { id: FALLBACK }).is_err());
        assert!(check_op(&Op::SheetMove { id: 2, after: Some(MAX_ID) }).is_err());
        let name = |n: &str| check_op(&Op::Prop { s: 1, p: SheetProp::Name(n.into()) }).is_ok();
        assert!(name("Plan (2)"));
        for bad in ["", "a:b", "x".repeat(40).as_str(), "'a", "History"] {
            assert!(!name(bad), "{bad}");
        }
        let add = |shell| check_op(&Op::SheetAdd { id: 3, after: None, shell }).is_ok();
        assert!(add(json!({"name": "New"})));
        assert!(!add(json!({"name": "a/b"})));
        assert!(!add(json!({})));
        assert!(check_op(&Op::Prop { s: 1, p: SheetProp::ColWidth(f32::NAN) }).is_err());
        assert!(check_op(&Op::Prop { s: 1, p: SheetProp::RowHeight(-1.0) }).is_err());
        assert!(check_op(&Op::Prop { s: 1, p: SheetProp::Freeze(Some((MAX_ROWS + 1, 0))) }).is_err());
        let line = WireLine { size: Some(f32::INFINITY), hidden: false, outline: 0, collapsed: false, custom: true, style: None };
        assert!(check_op(&Op::Row { s: 1, i: 0, line: Some(line) }).is_err());
        assert!(check_op(&Op::Cells { s: 1, items: vec![(u32::MAX, 0, None)] }).is_err());
        let put = |kind, sizes| check_op(&Op::Obj { s: 1, kind, key: 5, edit: ObjEdit::Put { item: json!({}), props: None, ends: vec![], sizes } }).is_ok();
        assert!(put(crate::sync_obj::ObjKind::Chart, vec![(7, 20f32.to_bits())]));
        assert!(!put(crate::sync_obj::ObjKind::Chart, vec![(7, f32::NAN.to_bits())]));
        assert!(!put(crate::sync_obj::ObjKind::Chart, vec![(7, (-1f32).to_bits())]));
        assert!(!put(crate::sync_obj::ObjKind::Merge, vec![(7, 20f32.to_bits())]));
    }
}
