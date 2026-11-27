//! Range ends whose line was deleted ("dead ends") and the objects that vanish with them.
//!
//! A line edit moves a range's ends as numbers, and two edits that cross (a delete that takes a
//! range's start line, an insert next to it) land on different numbers depending on the order
//! they reach a client. Once an end's line is deleted its place is the line's id instead: the
//! number is worked out from the line id list (which every client has in the same order), so
//! every client agrees. An end that is alive stays a plain number: it is the rank of its line.
//!
//! * A start whose line is dead sits on the first alive line behind it, an end on the last alive
//!   line before it. A range with no line between them is empty.
//! * An object whose ranges are all empty is hidden, not dropped: the object and its ends stay
//!   here, and come back when a line is put between the dead ends (an insert that raced with the
//!   delete). That makes "which objects exist" a function of the list state, not of the order.
//!
//! The records are made lazily, when a delete first takes an end of an object.

use std::collections::HashMap;

use serde_json::Value as Json;

use gridcraft_model::{Anchor, AnchorMode, Sheet};

use crate::sync::{Lids, SheetId};
use crate::sync_ids::{LineIds, initial_id};
use crate::sync_obj::{ObjEdit, ObjKind};

/// One end of a range: the line's number while it is alive, its id once it is deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    At(u32),
    Dead(u64),
}

/// A range: `[rows, cols]`, each `[start, end]`.
pub type Part = [[End; 2]; 2];

/// What is kept of an object that lost an end.
#[derive(Clone, Debug, PartialEq)]
pub struct Rec {
    /// All the ranges the object has, empty ones too.
    pub parts: Vec<Part>,
    /// The object as it was when hidden (`None` while it is shown).
    pub hidden: Option<Json>,
    /// A floating object: its far corner's offset into its cell, and whether it is sized by cells.
    pub float: Option<(f32, f32, bool)>,
}

/// The records of the objects of every sheet, by sheet, kind and key.
pub type Deads = HashMap<(SheetId, ObjKind, u64), Rec>;

/// The kinds whose position is a list of ranges.
pub fn is_range_kind(kind: ObjKind) -> bool {
    matches!(kind, ObjKind::Merge | ObjKind::CondFormat | ObjKind::Validation | ObjKind::EditRange | ObjKind::Table | ObjKind::Filter)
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

/// A line edit as the objects see it.
pub struct LineOp<'a> {
    pub s: SheetId,
    pub rows: bool,
    pub at: u32,
    pub count: u32,
    pub insert: bool,
    /// Offsets (into the span) and lengths of the lines a delete leaves.
    pub holes: &'a [(u32, u32)],
    /// The ids of the lines of the span (`at..at+count`) before the edit, in line order.
    pub span: &'a [(u64, u32)],
}

impl LineOp<'_> {
    /// Where the line `v` goes: `Err(id)` when this edit deletes it (and which line that was).
    fn map(&self, v: u32) -> Result<u32, Option<u64>> {
        if self.insert {
            return Ok(if v >= self.at { v.saturating_add(self.count) } else { v });
        }
        if v < self.at {
            return Ok(v);
        }
        if v >= self.at.saturating_add(self.count) {
            let held: u32 = self.holes.iter().map(|h| h.1).sum();
            return Ok(v - self.count + held);
        }
        let off = v - self.at;
        // Kept lines stand at the span's start.
        let mut before = 0;
        for &(o, len) in self.holes {
            if off >= o && off < o + len {
                return Ok(self.at + before + off - o);
            }
            before += len;
        }
        let mut n = off;
        for &(id, len) in self.span {
            if n < len {
                return Err(Some(id + u64::from(n)));
            }
            n -= len;
        }
        Err(None)
    }
}

/// The id list of a sheet's rows or columns (the starting one when nothing was edited).
fn lids_of(l: &Lids, s: SheetId, rows: bool) -> LineIds {
    l.get(&(s, rows)).cloned().unwrap_or_else(|| LineIds::new(initial_id(s, rows, 0)))
}

/// The number a dead end stands for: a start on the alive line behind it, an end before.
fn resolve(e: End, is_end: bool, l: &LineIds) -> Option<i64> {
    match e {
        End::At(v) => Some(i64::from(v)),
        End::Dead(id) => {
            let (n, alive) = l.rank(id)?;
            Some(if alive || !is_end { i64::from(n) } else { i64::from(n) - 1 })
        }
    }
}

fn plain(e: End) -> Option<i64> {
    match e {
        End::At(v) => Some(i64::from(v)),
        End::Dead(_) => None,
    }
}

/// Moves the alive ends of `part` for `op`; an end whose line `op` deletes becomes dead. Returns
/// whether one did.
fn step_part(part: &mut Part, op: &LineOp) -> bool {
    let mut died = false;
    let axis = usize::from(!op.rows);
    for e in part[axis].iter_mut() {
        if let End::At(v) = *e {
            match op.map(v) {
                Ok(n) => *e = End::At(n),
                Err(Some(id)) => {
                    *e = End::Dead(id);
                    died = true;
                }
                // The edit does not name the line (a delete whose ids are not known): leave the
                // end where the numbers put it.
                Err(None) => *e = End::At(op.at),
            }
        }
    }
    died
}

/// The kinds that float over the cells.
pub fn is_float_kind(kind: ObjKind) -> bool {
    matches!(kind, ObjKind::Chart | ObjKind::Image | ObjKind::Shape)
}

/// The anchor of a floating object, when it follows the cells.
fn anchor_of(item: &Json) -> Option<Anchor> {
    let a: Anchor = serde_json::from_value(item.get("anchor")?.clone()).ok()?;
    (a.mode != AnchorMode::Absolute).then_some(a)
}

/// A floating object's near cell and far corner (measured on `sh`) as ends, and the far corner's offsets.
fn float_parts(sh: &Sheet, item: &Json) -> Option<(Vec<Part>, (f32, f32, bool))> {
    let a = anchor_of(item)?;
    let (tc, tr, tdx, tdy) = crate::cmd::sheet::anchor_corner(sh, &a);
    let p = [[End::At(a.cell.row), End::At(tr)], [End::At(a.cell.col), End::At(tc)]];
    Some((vec![p], (tdx, tdy, a.mode == AnchorMode::MoveAndSize)))
}

fn parts_of_item(kind: ObjKind, item: &Json) -> Option<Vec<Part>> {
    Some(read_parts(kind, item)?.into_iter().map(|[rs, re, cs, ce]| [[End::At(rs), End::At(re)], [End::At(cs), End::At(ce)]]).collect())
}

/// The objects of the sheet `op` names, kind by kind, as they are before the edit (key and
/// item), moved by `op` and with the records kept.
pub struct Lines<'a> {
    pub deads: &'a mut Deads,
}

impl Lines<'_> {
    /// Moves the objects of one kind over `op`. `shift` is the plain move of one item (what the
    /// command does: `None` when it removes the object).
    pub fn step(
        &mut self,
        kind: ObjKind,
        cur: Vec<(u64, Json)>,
        op: &LineOp,
        pre: Option<&Sheet>,
        shift: &dyn Fn(&Json) -> Option<Json>,
    ) -> Vec<(u64, Json)> {
        let mut out = Vec::with_capacity(cur.len());
        let mut seen = Vec::new();
        for (k, it) in cur {
            let moved = shift(&it);
            let rk = (op.s, kind, k);
            seen.push(k);
            let mut tracked = false;
            if let Some(rec) = self.deads.get_mut(&rk) {
                rec.parts.iter_mut().for_each(|p| {
                    step_part(p, op);
                });
                tracked = true;
            } else {
                let made = if is_float_kind(kind) {
                    pre.and_then(|sh| float_parts(sh, &it)).map(|(p, f)| (p, Some(f)))
                } else {
                    parts_of_item(kind, &it).map(|p| (p, None))
                };
                if let Some((mut parts, float)) = made {
                    // The first end to die starts a record (made from the numbers before the edit).
                    let mut died = false;
                    for p in parts.iter_mut() {
                        died |= step_part(p, op);
                    }
                    // A floating object over a delete that holds lines is worked out from the ids as
                    // well (the plain move would count the held lines).
                    if died || (is_float_kind(kind) && !op.insert && !op.holes.is_empty()) {
                        self.deads.insert(rk, Rec { parts, hidden: None, float });
                        tracked = true;
                    } else if !op.insert && !op.holes.is_empty() && !is_float_kind(kind) {
                        // Lines a delete leaves stand at its start: the ranges that have only those
                        // (or none of the deleted ones) are worked out here, not by the plain move.
                        let shown: Vec<[i64; 4]> =
                            parts.iter().filter_map(|p| Some([plain(p[0][0])?, plain(p[0][1])?, plain(p[1][0])?, plain(p[1][1])?])).collect();
                        if shown.len() == parts.len() {
                            let mut item = moved.clone().unwrap_or_else(|| it.clone());
                            write_parts(kind, &mut item, &shown);
                            out.push((k, item));
                            continue;
                        }
                    }
                }
            }
            match (tracked, moved) {
                (true, m) => out.push((k, m.unwrap_or(it))),
                (false, Some(m)) => out.push((k, m)),
                (false, None) => {}
            }
        }
        // The ones not in the list move too (hidden, or not shown for want of an item).
        let hidden: Vec<(SheetId, ObjKind, u64)> =
            self.deads.iter().filter(|(rk, _)| rk.0 == op.s && rk.1 == kind && !seen.contains(&rk.2)).map(|(rk, _)| *rk).collect();
        for rk in hidden {
            if let Some(rec) = self.deads.get_mut(&rk) {
                rec.parts.iter_mut().for_each(|p| {
                    step_part(p, op);
                });
            }
        }
        out
    }

    /// After the edits: each record's ranges worked out from the line ids; the objects that have
    /// nothing left are taken out of `cur`, the ones that have something again put back.
    pub fn finish(&mut self, s: SheetId, kind: ObjKind, mut cur: Vec<(u64, Json)>, lids: &mut Lids) -> Vec<(u64, Json)> {
        let keys: Vec<u64> = self.deads.keys().filter(|rk| rk.0 == s && rk.1 == kind).map(|rk| rk.2).collect();
        let mut keys = keys;
        keys.sort_unstable();
        let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
        // The ones that are back are put in after all the others have their ranges (a merge must
        // not come back over another that has not grown to its place yet).
        let mut back: Vec<(u64, Vec<[i64; 4]>)> = Vec::new();
        for k in keys {
            let rk = (s, kind, k);
            let Some(rec) = self.deads.get(&rk).cloned() else { continue };
            let mut shown = Vec::new();
            for p in &rec.parts {
                let (Some(rs), Some(re), Some(cs), Some(ce)) =
                    (resolve(p[0][0], false, &rl), resolve(p[0][1], true, &rl), resolve(p[1][0], false, &cl), resolve(p[1][1], true, &cl))
                else {
                    continue;
                };
                // Merged cells are two or more.
                let empty = rs > re || cs > ce || rs < 0 || cs < 0 || (kind == ObjKind::Merge && rs == re && cs == ce);
                if !empty {
                    shown.push([rs, re, cs, ce]);
                }
            }
            let pos = cur.iter().position(|(ck, _)| *ck == k);
            if shown.is_empty() {
                if let Some(i) = pos {
                    let (_, item) = cur.remove(i);
                    if let Some(r) = self.deads.get_mut(&rk) {
                        r.hidden = Some(item);
                    }
                }
            } else {
                match pos {
                    Some(i) => write_parts(kind, &mut cur[i].1, &shown),
                    None => back.push((k, shown)),
                }
            }
        }
        for (k, shown) in back {
            let rk = (s, kind, k);
            let mut item = self.deads.get(&rk).and_then(|r| r.hidden.clone()).unwrap_or(Json::Null);
            if item.is_null() {
                continue;
            }
            // Merges never overlap: one that would come back over another stays away
            // (the one that is there stands; the same on every client).
            if kind == ObjKind::Merge && cur.iter().any(|(_, m)| shown.iter().any(|a| overlaps_merge(m, a))) {
                continue;
            }
            write_parts(kind, &mut item, &shown);
            cur.push((k, item));
            if let Some(r) = self.deads.get_mut(&rk) {
                r.hidden = None;
            }
        }
        cur
    }
}

/// Whether a merge (as JSON) shares a cell with the rows `[r0, r1, c0, c1]`.
fn overlaps_merge(m: &Json, a: &[i64; 4]) -> bool {
    let (Some((r0, c0)), Some((r1, c1))) = (cell_of(m, "start"), cell_of(m, "end")) else { return false };
    (r0 as i64) <= a[1] && a[0] <= r1 as i64 && (c0 as i64) <= a[3] && a[2] <= c1 as i64
}

impl Lines<'_> {
    /// [`finish`](Lines::finish) for the floating objects: the cell, and the size they have when
    /// they follow the cells, worked out from the line ids on the sheet as the edit left it.
    pub fn finish_floats(&mut self, s: SheetId, kind: ObjKind, mut cur: Vec<(u64, Json)>, lids: &mut Lids, sh: &Sheet) -> Vec<(u64, Json)> {
        let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
        for (k, it) in cur.iter_mut() {
            let Some(rec) = self.deads.get(&(s, kind, *k)) else { continue };
            let (Some(p), Some((tdx, tdy, size))) = (rec.parts.first(), rec.float) else { continue };
            let Some(a) = anchor_of(it) else { continue };
            let near = (resolve(p[0][0], false, &rl).unwrap_or(0).max(0) as u32, resolve(p[1][0], false, &cl).unwrap_or(0).max(0) as u32);
            // A far corner whose line is gone collapses onto the near cell.
            let far = |e: End, n: u32| match e {
                End::At(v) => v,
                End::Dead(_) => n,
            };
            let (fr, fc) = (far(p[0][1], near.0), far(p[1][1], near.1));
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
}

/// An object op against the records: what it does to them. Returns whether it was all there was
/// to do (the object is hidden: it is changed or removed here, not in the sheet).
/// The properties that hold an object's position.
pub fn is_range_field(p: &str) -> bool {
    matches!(p, "range" | "ranges" | "start" | "end" | "anchor")
}

pub fn note_obj(deads: &mut Deads, s: SheetId, kind: ObjKind, key: u64, edit: &ObjEdit) -> bool {
    let rk = (s, kind, key);
    let Some(rec) = deads.get_mut(&rk) else { return false };
    let hidden = rec.hidden.is_some();
    match edit {
        ObjEdit::Del => {
            deads.remove(&rk);
            hidden
        }
        ObjEdit::Put { props: None, .. } => {
            deads.remove(&rk);
            false
        }
        ObjEdit::Put { item, props: Some(props), ends } => {
            // With ends the record is made again from them.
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
                    deads.remove(&rk);
                }
                return true;
            }
            if moves {
                deads.remove(&rk);
            }
            false
        }
    }
}

/// The ids of the lines an object's range ends stand on, in the order of its ranges (row start,
/// row end, column start, column end); empty when the object has no such ranges or a line has no id.
pub fn ends_of(kind: ObjKind, item: &Json, s: SheetId, lids: &Lids, sh: Option<&Sheet>) -> Vec<u64> {
    if is_float_kind(kind) {
        // The near cell and the far corner (row start, row end, column start, column end), and the
        // far corner's offsets in its cell.
        let (Some(sh), Some(a)) = (sh, anchor_of(item)) else { return Vec::new() };
        let (tc, tr, tdx, tdy) = crate::cmd::sheet::anchor_corner(sh, &a);
        let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
        let ids = [rl.id_at(a.cell.row), rl.id_at(tr), cl.id_at(a.cell.col), cl.id_at(tc)];
        if ids.iter().any(Option::is_none) {
            return Vec::new();
        }
        let mut out: Vec<u64> = ids.into_iter().flatten().collect();
        out.extend([u64::from(tdx.to_bits()), u64::from(tdy.to_bits())]);
        return out;
    }
    let Some(parts) = read_parts(kind, item) else { return Vec::new() };
    let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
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

/// Works an object's ranges out from the ids its op carried: ends on alive lines are those
/// lines' places, ends on dead lines are kept as such (the object is hidden when nothing is left).
pub fn apply_ends(
    deads: &mut Deads,
    lids: &mut Lids,
    s: SheetId,
    kind: ObjKind,
    key: u64,
    ends: &[u64],
    cur: Vec<(u64, Json)>,
    sh: &Sheet,
) -> Vec<(u64, Json)> {
    if is_float_kind(kind) {
        let Some(it) = cur.iter().find(|(k, _)| *k == key).map(|x| &x.1) else { return cur };
        let (Some(a), true) = (anchor_of(it), ends.len() == 6) else {
            deads.remove(&(s, kind, key));
            return cur;
        };
        let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
        let end = |id: u64, l: &LineIds| match l.rank(id) {
            Some((n, true)) => End::At(n),
            _ => End::Dead(id),
        };
        let part = [[end(ends[0], &rl), end(ends[1], &rl)], [end(ends[2], &cl), end(ends[3], &cl)]];
        let float = (f32::from_bits(ends[4] as u32), f32::from_bits(ends[5] as u32), a.mode == AnchorMode::MoveAndSize);
        deads.insert((s, kind, key), Rec { parts: vec![part], hidden: None, float: Some(float) });
        let done = Lines { deads }.finish_floats(s, kind, cur, lids, sh);
        // Nothing of it is dead: the numbers are enough.
        let dead = part.iter().flatten().any(|e| matches!(e, End::Dead(_)));
        if !dead {
            deads.remove(&(s, kind, key));
        }
        return done;
    }
    let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
    let end = |id: u64, l: &LineIds| match l.rank(id) {
        Some((n, true)) => End::At(n),
        _ => End::Dead(id),
    };
    let parts: Vec<Part> = ends.as_chunks::<4>().0.iter().map(|c| [[end(c[0], &rl), end(c[1], &rl)], [end(c[2], &cl), end(c[3], &cl)]]).collect();
    let rk = (s, kind, key);
    let dead = parts.iter().flatten().flatten().any(|e| matches!(e, End::Dead(_)));
    let hidden = deads.get(&rk).and_then(|r| r.hidden.clone());
    if !dead && hidden.is_none() {
        deads.remove(&rk);
    } else {
        deads.insert(rk, Rec { parts, hidden, float: None });
    }
    // Plain ends are numbers already in the item (the ones the author's numbers moved to)
    // unless a record exists: the ids' ranks are what they are.
    let mut cur = cur;
    if !dead && let Some((_, it)) = cur.iter_mut().find(|(k, _)| *k == key) {
        let shown: Vec<[i64; 4]> = ends
            .as_chunks::<4>()
            .0
            .iter()
            .filter_map(|c| Some([rl.rank(c[0])?.0, rl.rank(c[1])?.0, cl.rank(c[2])?.0, cl.rank(c[3])?.0].map(i64::from)))
            .collect();
        write_parts(kind, it, &shown);
    }
    if deads.contains_key(&rk) {
        return Lines { deads }.finish(s, kind, cur, lids);
    }
    cur
}
