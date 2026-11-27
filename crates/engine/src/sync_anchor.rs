//! Where range objects stand, as a function of the line ids.
//!
//! Merges, conditional formats, validations, protected ranges, tables, filters (ranges) and
//! charts, images, shapes (floating, with a near cell and a far corner) are kept with the ids of
//! the lines their ends stand on. The ids never change after the object is made (or its range is
//! set by a change of it); the numbers in the sheet are worked out from them against the id list
//! of the model ([`settle`]), the same way on every client, for the local model and the
//! confirmed one alike. So what the objects look like is a function of (anchors, id list):
//!
//! * A start whose line is alive stands on it; a dead one on the first alive line behind it.
//! * An end whose line is alive stands on it; a dead one on the last alive line before it.
//! * A range with no line between its start and end is empty: the object is hidden. It stays in
//!   the full order of the objects (`Anchors::order`), so it comes back in the same place when a
//!   line is put between its ends (a line put in while the delete was on its way stands in the
//!   deleted lines' gap, so it is inside the range; a line put in after the delete stands before
//!   the gap, so it is not).

use std::collections::{HashMap, HashSet};

use serde_json::Value as Json;

use gridcraft_model::{Anchor, AnchorMode, Sheet};

use crate::sync::{Lids, SheetId};
use crate::sync_ids::{LineIds, initial_id};
use crate::sync_obj::{ObjEdit, ObjKind};

/// The ids a range stands on: `[rows, cols]`, each `[start, end]`.
pub type Part = [[u64; 2]; 2];

/// What is kept of an object: the ids its ends stand on, and the object while it is hidden.
#[derive(Clone, Debug, PartialEq)]
pub struct Rec {
    /// All the ranges the object has.
    pub parts: Vec<Part>,
    /// The object as it was when hidden (`None` while it is shown).
    pub hidden: Option<Json>,
    /// A floating object: its far corner's offset into its cell, and whether it is sized by cells.
    pub float: Option<(f32, f32, bool)>,
}

/// The anchors of the objects of every sheet, and the full order of each list (hidden ones too).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Anchors {
    pub recs: HashMap<(SheetId, ObjKind, u64), Rec>,
    pub order: HashMap<(SheetId, ObjKind), Vec<u64>>,
}

impl Anchors {
    /// Whether any object of the sheet's kind has anchors.
    pub fn any(&self, s: SheetId, kind: ObjKind) -> bool {
        self.recs.keys().any(|rk| rk.0 == s && rk.1 == kind)
    }
}

/// The kinds whose position is a list of ranges.
pub fn is_range_kind(kind: ObjKind) -> bool {
    matches!(kind, ObjKind::Merge | ObjKind::CondFormat | ObjKind::Validation | ObjKind::EditRange | ObjKind::Table | ObjKind::Filter)
}

/// The kinds that float over the cells.
pub fn is_float_kind(kind: ObjKind) -> bool {
    matches!(kind, ObjKind::Chart | ObjKind::Image | ObjKind::Shape)
}

/// The properties that hold an object's position.
pub fn is_range_field(p: &str) -> bool {
    matches!(p, "range" | "ranges" | "start" | "end" | "anchor")
}

fn cell_of(v: &Json, k: &str) -> Option<(u32, u32)> {
    Some((v.get(k)?.get("row")?.as_u64()? as u32, v.get(k)?.get("col")?.as_u64()? as u32))
}

fn range_to_part(r: &Json) -> Option<[u32; 4]> {
    let (rs, cs) = cell_of(r, "start")?;
    let (re, ce) = cell_of(r, "end")?;
    Some([rs, re, cs, ce])
}

fn part_to_range(p: [i64; 4]) -> Json {
    serde_json::json!({"start": {"row": p[0], "col": p[2]}, "end": {"row": p[1], "col": p[3]}})
}

/// The ranges of an object as `[row start, row end, col start, col end]`.
pub fn read_parts(kind: ObjKind, item: &Json) -> Option<Vec<[u32; 4]>> {
    match kind {
        ObjKind::Merge => Some(vec![range_to_part(item)?]),
        ObjKind::CondFormat | ObjKind::Validation | ObjKind::EditRange => item.get("ranges")?.as_array()?.iter().map(range_to_part).collect(),
        ObjKind::Table | ObjKind::Filter => Some(vec![range_to_part(item.get("range")?)?]),
        _ => None,
    }
}

/// Puts the shown ranges into `item`.
fn write_parts(kind: ObjKind, item: &mut Json, shown: &[[i64; 4]]) {
    match kind {
        ObjKind::Merge => {
            if let (Some(p), Some(o)) = (shown.first(), item.as_object_mut()) {
                let r = part_to_range(*p);
                o.insert("start".into(), r["start"].clone());
                o.insert("end".into(), r["end"].clone());
            }
        }
        ObjKind::CondFormat | ObjKind::Validation | ObjKind::EditRange => {
            item["ranges"] = Json::Array(shown.iter().map(|p| part_to_range(*p)).collect());
        }
        ObjKind::Table | ObjKind::Filter => {
            if let Some(p) = shown.first() {
                item["range"] = part_to_range(*p);
            }
        }
        _ => {}
    }
}

/// Puts the ranges of `src` (an object of the same kind) into `dst`.
pub fn copy_ranges(kind: ObjKind, dst: &mut Json, src: &Json) {
    if let Some(parts) = read_parts(kind, src) {
        let shown: Vec<[i64; 4]> = parts.iter().map(|p| p.map(i64::from)).collect();
        write_parts(kind, dst, &shown);
    }
}

/// The id list of a sheet's rows or columns (the starting one when nothing was edited).
fn lids_of(l: &Lids, s: SheetId, rows: bool) -> LineIds {
    l.get(&(s, rows)).cloned().unwrap_or_else(|| LineIds::new(initial_id(s, rows, 0)))
}

/// Where the ranges of `p` stand on the id lists, `[row start, row end, col start, col end]`:
/// a start on its line or the alive one behind it, an end on its line or the alive one before.
/// `None` when an id is not in the lists.
fn place(p: &Part, rl: &LineIds, cl: &LineIds) -> Option<[i64; 4]> {
    let at = |id: u64, l: &LineIds, is_end: bool| -> Option<i64> {
        let (n, alive) = l.rank(id)?;
        Some(if alive || !is_end { i64::from(n) } else { i64::from(n) - 1 })
    };
    Some([at(p[0][0], rl, false)?, at(p[0][1], rl, true)?, at(p[1][0], cl, false)?, at(p[1][1], cl, true)?])
}

/// The anchor of a floating object, when it follows the cells.
fn anchor_of(item: &Json) -> Option<Anchor> {
    let a: Anchor = serde_json::from_value(item.get("anchor")?.clone()).ok()?;
    (a.mode != AnchorMode::Absolute).then_some(a)
}

/// The ids of the lines an object's range ends stand on, in the order of its ranges (row start,
/// row end, column start, column end); empty when the object has no such ranges or a line has no
/// id. A floating object gives its near cell and far corner the same way, and then the far
/// corner's offsets (`f32` bits).
pub fn ends_of(kind: ObjKind, item: &Json, s: SheetId, lids: &Lids, sh: Option<&Sheet>) -> Vec<u64> {
    let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
    if is_float_kind(kind) {
        let (Some(sh), Some(a)) = (sh, anchor_of(item)) else { return Vec::new() };
        let (tc, tr, tdx, tdy) = crate::cmd::sheet::anchor_corner(sh, &a);
        let ids = [rl.id_at(a.cell.row), rl.id_at(tr), cl.id_at(a.cell.col), cl.id_at(tc)];
        if ids.iter().any(Option::is_none) {
            return Vec::new();
        }
        let mut out: Vec<u64> = ids.into_iter().flatten().collect();
        out.extend([u64::from(tdx.to_bits()), u64::from(tdy.to_bits())]);
        return out;
    }
    let Some(parts) = read_parts(kind, item) else { return Vec::new() };
    let mut out = Vec::with_capacity(parts.len() * 4);
    for [rs, re, cs, ce] in parts {
        let ids = [rl.id_at(rs), rl.id_at(re), cl.id_at(cs), cl.id_at(ce)];
        if ids.iter().any(Option::is_none) {
            return Vec::new();
        }
        out.extend(ids.into_iter().flatten());
    }
    out
}

/// Gives an object the anchors `ends` name (see [`ends_of`]); `item` is the object as it is in the
/// model (a floating one needs its anchor mode). A floating object whose `ends` do not fit loses
/// its anchors; for the other kinds nothing changes then.
pub fn set_anchors(an: &mut Anchors, s: SheetId, kind: ObjKind, key: u64, ends: &[u64], item: Option<&Json>) {
    let rk = (s, kind, key);
    let hidden = an.recs.get(&rk).and_then(|r| r.hidden.clone());
    if is_float_kind(kind) {
        let (Some(a), true) = (item.and_then(anchor_of), ends.len() == 6) else {
            an.recs.remove(&rk);
            return;
        };
        let float = (f32::from_bits(ends[4] as u32), f32::from_bits(ends[5] as u32), a.mode == AnchorMode::MoveAndSize);
        an.recs.insert(rk, Rec { parts: vec![[[ends[0], ends[1]], [ends[2], ends[3]]]], hidden, float: Some(float) });
    } else if is_range_kind(kind) && !ends.is_empty() && ends.len().is_multiple_of(4) {
        let parts = ends.as_chunks::<4>().0.iter().map(|c| [[c[0], c[1]], [c[2], c[3]]]).collect();
        an.recs.insert(rk, Rec { parts, hidden, float: None });
    }
}

/// Gives every object of `sh` that has no anchors the ones its numbers stand for on `lids`
/// (right when no line edit is on its way: the numbers and the lists agree).
pub fn ensure_sheet(an: &mut Anchors, sh: &Sheet, keys: &mut crate::sync_obj::Keys, lids: &Lids) {
    let s = sh.sync_id;
    for kind in crate::sync_obj::ALL {
        if !is_range_kind(kind) && !is_float_kind(kind) {
            continue;
        }
        let items = kind.items(sh);
        if items.is_empty() {
            continue;
        }
        let ks = crate::sync_obj::keys_for(keys, s, kind, items.len()).clone();
        for (k, it) in ks.into_iter().zip(&items) {
            if !an.recs.contains_key(&(s, kind, k)) {
                let ends = ends_of(kind, it, s, lids, Some(sh));
                set_anchors(an, s, kind, k, &ends, Some(it));
            }
        }
    }
}

/// An object op against the anchors: what it does to them. Returns whether it was all there was
/// to do (the object is hidden: it is changed or removed here, not in the sheet).
pub fn note_obj(an: &mut Anchors, s: SheetId, kind: ObjKind, key: u64, edit: &ObjEdit) -> bool {
    let rk = (s, kind, key);
    let Some(rec) = an.recs.get_mut(&rk) else { return false };
    let hidden = rec.hidden.is_some();
    match edit {
        ObjEdit::Del => {
            an.recs.remove(&rk);
            hidden
        }
        ObjEdit::Put { props: None, .. } => {
            an.recs.remove(&rk);
            false
        }
        ObjEdit::Put { item, props: Some(props), ends } => {
            // A change of the position without ids has no anchors to give: they are made again from the numbers.
            let moves = ends.is_empty() && props.iter().any(|p| is_range_field(p));
            if let (true, Some(h)) = (hidden, rec.hidden.as_mut()) {
                // A change to a hidden object sticks: it can come back.
                if let (Some(dst), Some(src)) = (h.as_object_mut(), item.as_object()) {
                    for name in props {
                        match src.get(name) {
                            Some(v) => {
                                dst.insert(name.clone(), v.clone());
                            }
                            None => {
                                dst.remove(name);
                            }
                        }
                    }
                }
                if moves {
                    an.recs.remove(&rk);
                }
                return true;
            }
            if moves {
                an.recs.remove(&rk);
            }
            false
        }
    }
}

/// The full order of a list (hidden objects too) after the sheet's list was changed outside of
/// this module (an op added or removed an object, a line edit took one out of the sheet): the
/// shown ones in their order, each hidden one right behind the object that stood before it.
fn reconcile(prev: &[u64], shown: &[u64], hidden: &HashSet<u64>) -> Vec<u64> {
    let shown_set: HashSet<u64> = shown.iter().copied().collect();
    // The hidden ones, by the shown or hidden object that stood before them.
    let mut behind: HashMap<Option<u64>, Vec<u64>> = HashMap::new();
    let mut last: Option<u64> = None;
    let mut placed: HashSet<u64> = HashSet::new();
    for k in prev {
        if shown_set.contains(k) {
            last = Some(*k);
        } else if hidden.contains(k) {
            behind.entry(last).or_default().push(*k);
            placed.insert(*k);
            last = Some(*k);
        }
    }
    let mut out = Vec::with_capacity(shown.len() + placed.len());
    fn emit(k: u64, behind: &HashMap<Option<u64>, Vec<u64>>, out: &mut Vec<u64>) {
        out.push(k);
        for h in behind.get(&Some(k)).into_iter().flatten() {
            emit(*h, behind, out);
        }
    }
    for h in behind.get(&None).into_iter().flatten() {
        emit(*h, &behind, &mut out);
    }
    for k in shown {
        emit(*k, &behind, &mut out);
    }
    // Hidden objects the old order did not know (a record made after a list change).
    let mut rest: Vec<u64> = hidden.iter().filter(|k| !placed.contains(k) && !shown_set.contains(k)).copied().collect();
    rest.sort_unstable();
    out.extend(rest);
    out
}

/// Whether two ranges (`[row start, row end, col start, col end]`) share a cell.
fn overlap(a: &[i64; 4], b: &[i64; 4]) -> bool {
    a[0] <= b[1] && b[0] <= a[1] && a[2] <= b[3] && b[2] <= a[3]
}

/// One sheet's `kind` objects after anything that can move them: each object's ranges worked out
/// from its anchors on the id lists; the objects that have nothing left are taken out of `cur`
/// (kept in `Rec::hidden`), the ones that have something again put back in their place. `conf` is
/// the confirmed model's anchors when this is the local model (its order of the objects wins).
pub fn settle(an: &mut Anchors, conf: Option<&Anchors>, s: SheetId, kind: ObjKind, cur: Vec<(u64, Json)>, lids: &Lids) -> Vec<(u64, Json)> {
    let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
    let hidden: HashSet<u64> = an.recs.iter().filter(|(rk, r)| rk.0 == s && rk.1 == kind && r.hidden.is_some()).map(|(rk, _)| rk.2).collect();
    let shown: Vec<u64> = cur.iter().map(|x| x.0).collect();
    let prev = an.order.remove(&(s, kind)).unwrap_or_default();
    let mut full = reconcile(&prev, &shown, &hidden);
    // The local model lists the objects the confirmed one has as it does; mine that are not
    // confirmed yet stand behind them, in the order they were put.
    if let Some(order) = conf.and_then(|c| c.order.get(&(s, kind))) {
        let at: HashMap<u64, usize> = order.iter().enumerate().map(|(i, k)| (*k, i)).collect();
        full.sort_by_key(|k| at.get(k).copied().unwrap_or(usize::MAX));
    }
    let mut items: HashMap<u64, Json> = cur.into_iter().collect();
    // Where each object stands (none: nothing of it is left).
    let mut stand: Vec<(u64, Vec<[i64; 4]>)> = Vec::with_capacity(full.len());
    for k in &full {
        let Some(rec) = an.recs.get(&(s, kind, *k)) else { continue };
        let mut now = Vec::new();
        for p in &rec.parts {
            let Some(r) = place(p, &rl, &cl) else { continue };
            // Merged cells are two or more.
            let empty = r[0] > r[1] || r[2] > r[3] || r[0] < 0 || r[2] < 0 || (kind == ObjKind::Merge && r[0] == r[1] && r[2] == r[3]);
            if !empty {
                now.push(r);
            }
        }
        stand.push((*k, now));
    }
    if kind == ObjKind::Merge {
        // Merges never overlap: of two that would, the one listed first stands and the other is
        // kept away (the same on every client, whatever came back when).
        let mut taken: Vec<[i64; 4]> = Vec::new();
        for (_, now) in stand.iter_mut() {
            if now.first().is_some_and(|r| taken.iter().any(|t| overlap(t, r))) {
                now.clear();
            } else if let Some(r) = now.first() {
                taken.push(*r);
            }
        }
    }
    for (k, now) in stand {
        let Some(rec) = an.recs.get_mut(&(s, kind, k)) else { continue };
        if now.is_empty() {
            if let Some(it) = items.remove(&k) {
                rec.hidden = Some(it);
            }
        } else if let Some(it) = items.get_mut(&k) {
            write_parts(kind, it, &now);
        } else if let Some(mut it) = rec.hidden.take() {
            write_parts(kind, &mut it, &now);
            items.insert(k, it);
        }
    }
    let out: Vec<(u64, Json)> = full.iter().filter_map(|k| items.remove(k).map(|it| (*k, it))).collect();
    an.order.insert((s, kind), full);
    out
}

/// [`settle`] for the floating objects: the near cell, and the size they have when they follow the
/// cells, worked out from the ids on the sheet `sh` as the edit left it (a delete that held
/// lines, a dead end, or two edits that crossed all come out the same this way).
pub fn settle_floats(an: &Anchors, s: SheetId, kind: ObjKind, mut cur: Vec<(u64, Json)>, lids: &Lids, sh: &Sheet) -> Vec<(u64, Json)> {
    let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
    for (k, it) in cur.iter_mut() {
        let Some(rec) = an.recs.get(&(s, kind, *k)) else { continue };
        let (Some(p), Some((tdx, tdy, size))) = (rec.parts.first(), rec.float) else { continue };
        let Some(a) = anchor_of(it) else { continue };
        let near = (rl.rank(p[0][0]).map_or(0, |x| x.0), cl.rank(p[1][0]).map_or(0, |x| x.0));
        // A far corner whose line is gone collapses onto the near cell.
        let far = |id: u64, l: &LineIds, n: u32| match l.rank(id) {
            Some((v, true)) => v,
            _ => n,
        };
        let (fr, fc) = (far(p[0][1], &rl, near.0), far(p[1][1], &cl, near.1));
        let mut na = Anchor { cell: gridcraft_core::CellRef::new(near.0, near.1), ..a };
        if size {
            let (x1, y1) = (sh.col_left(near.1) + f64::from(a.dx), sh.row_top(near.0) + f64::from(a.dy));
            let (xn, yn) = (sh.col_left(fc) + f64::from(tdx), sh.row_top(fr) + f64::from(tdy));
            na.width = (xn - x1).max(0.0) as f32;
            na.height = (yn - y1).max(0.0) as f32;
        }
        if let Ok(v) = serde_json::to_value(na) {
            it["anchor"] = v;
        }
    }
    cur
}

/// A line edit moved the objects of one kind (`shift` is the plain move of one item: `None` when
/// it removes the object). One that has anchors is not lost when the plain move drops it: its
/// ranges are worked out from the ids, so it is kept hidden until they say it is back. Returns
/// the objects that are left, with their keys.
pub fn step(an: &mut Anchors, s: SheetId, kind: ObjKind, cur: Vec<(u64, Json)>, shift: &dyn Fn(&Json) -> Option<Json>) -> Vec<(u64, Json)> {
    let mut out = Vec::with_capacity(cur.len());
    for (k, it) in cur {
        match shift(&it) {
            Some(m) => out.push((k, m)),
            None => match an.recs.get_mut(&(s, kind, k)) {
                // A floating object stays (a dead end moves it to where the ids say).
                Some(_) if is_float_kind(kind) => out.push((k, it)),
                Some(rec) => rec.hidden = Some(it),
                None => {}
            },
        }
    }
    out
}

/// Lines were put in on one axis of a sheet (`pre` is its id list before, `now` after, `base` the
/// first new id): a table that is hidden gets the columns a table that was shown would, when the
/// new lines stand between its ends (the dead lines counted), so the table that comes back is the
/// one the others have.
pub fn insert_into_hidden(an: &mut Anchors, s: SheetId, rows: bool, pre: &LineIds, lids: &Lids, base: u64, count: u32) {
    let Some(p) = lids_of(lids, s, rows).full_pos(base) else { return };
    let other = lids_of(lids, s, !rows);
    let keys: Vec<u64> = an.recs.iter().filter(|(rk, r)| rk.0 == s && rk.1 == ObjKind::Table && r.hidden.is_some()).map(|(rk, _)| rk.2).collect();
    for k in keys {
        let Some(rec) = an.recs.get_mut(&(s, ObjKind::Table, k)) else { continue };
        let (Some(part), Some(item)) = (rec.parts.first(), rec.hidden.as_mut()) else { continue };
        let (own, off) = if rows { (part[0], part[1]) } else { (part[1], part[0]) };
        let (Some(a), Some(b), Some(c), Some(d)) = (pre.full_pos(own[0]), pre.full_pos(own[1]), other.full_pos(off[0]), other.full_pos(off[1])) else {
            continue;
        };
        let v = if rows { [a, b, c, d] } else { [c, d, a, b] };
        write_parts(ObjKind::Table, item, &[v.map(i64::from)]);
        if let Some(n) = crate::sync_obj::shift_item(ObjKind::Table, item, rows, p, count, true) {
            *item = n;
        }
    }
}
