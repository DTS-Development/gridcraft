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

use gridcraft_model::{Anchor, AnchorMode, Sheet, Workbook};

use crate::sync::{Lids, SheetId};
use crate::sync_ids::{LineIds, initial_id};
use crate::sync_obj::{ObjEdit, ObjKind};

/// The ids a range stands on: `[rows, cols]`, each `[start, end]`.
pub type Part = [[u64; 2]; 2];

/// What is kept of an object: the ids its ends stand on, and the object while it is hidden.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Rec {
    /// All the ranges the object has.
    pub parts: Vec<Part>,
    /// The object as it was when hidden (`None` while it is shown).
    pub hidden: Option<Json>,
    /// A floating object: its far corner's offset into its cell, and whether it is sized by cells.
    pub float: Option<(f32, f32, bool)>,
    /// A chart: the references of its series texts.
    pub series: Vec<Slot>,
}

/// The fields of a chart series that hold a reference, in the order their ends travel.
pub const SERIES_FIELDS: [&str; 4] = ["values", "categories", "name", "bubble_sizes"];

/// One reference in a chart series text, standing on line ids. `meta` holds the way it is written:
/// bit 0 a single cell, bits 1..=4 the `$` flags of the two corners, bit 5 a named sheet, the
/// sheet's id from bit 8.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Slot {
    pub series: usize,
    pub field: usize,
    pub part: Part,
    pub meta: u64,
}

/// The anchors of the objects of every sheet, and the full order of each list (hidden ones too).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Anchors {
    pub recs: HashMap<(SheetId, ObjKind, u64), Rec>,
    pub order: HashMap<(SheetId, ObjKind), Vec<u64>>,
}

impl Anchors {
    /// Whether a chart of the sheet has series references (they follow the lines of other sheets too).
    /// Whether a chart of sheet `s` has a series reference on the lines of one of the sheets `on`.
    pub fn has_series_on(&self, s: SheetId, on: &[SheetId]) -> bool {
        self.recs.iter().any(|(rk, r)| rk.0 == s && rk.1 == ObjKind::Chart && r.series.iter().any(|x| on.contains(&(x.meta >> 8))))
    }

    /// Whether any object of the sheet's kind has anchors.
    pub fn any(&self, s: SheetId, kind: ObjKind) -> bool {
        self.recs.keys().any(|rk| rk.0 == s && rk.1 == kind)
    }
}

impl Anchors {
    /// Every range end the objects stand on, with its list (sheet, rows) and whether it is an end
    /// (`true`) or a start, for [`crate::sync_ids::LineIds::gc`] to move. A floating object's near
    /// cell is a start; its far corner is not one (it counts only an alive line, see
    /// [`settle_floats`], so a dead one is the same as one a list has dropped).
    pub fn ends_mut(&mut self, f: &mut dyn FnMut(SheetId, bool, &mut u64, bool)) {
        for ((s, kind, _), rec) in self.recs.iter_mut() {
            let float = is_float_kind(*kind);
            for p in &mut rec.parts {
                f(*s, true, &mut p[0][0], false);
                f(*s, false, &mut p[1][0], false);
                if !float {
                    f(*s, true, &mut p[0][1], true);
                    f(*s, false, &mut p[1][1], true);
                }
            }
            for slot in &mut rec.series {
                let t = slot.meta >> 8;
                if t != 0 {
                    let p = &mut slot.part;
                    f(t, true, &mut p[0][0], false);
                    f(t, true, &mut p[0][1], true);
                    f(t, false, &mut p[1][0], false);
                    f(t, false, &mut p[1][1], true);
                }
            }
        }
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
    matches!(p, "range" | "ranges" | "start" | "end" | "anchor" | "series")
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
    if kind == ObjKind::Chart {
        // The series references stand on ids: the ones `src` has are the ones to keep.
        for (i, se) in src.get("series").and_then(Json::as_array).into_iter().flatten().enumerate() {
            for f in SERIES_FIELDS {
                if let (Some(v), Some(d)) = (se.get(f), dst.get_mut("series").and_then(|x| x.get_mut(i)).and_then(|x| x.get_mut(f))) {
                    *d = v.clone();
                }
            }
        }
    }
    if let Some(parts) = read_parts(kind, src) {
        let shown: Vec<[i64; 4]> = parts.iter().map(|p| p.map(i64::from)).collect();
        write_parts(kind, dst, &shown);
    }
}

/// The id list of a sheet's rows or columns (the starting one when nothing was edited).
fn lids_of(l: &Lids, s: SheetId, rows: bool) -> std::borrow::Cow<'_, LineIds> {
    l.get(&(s, rows)).map_or_else(|| std::borrow::Cow::Owned(LineIds::new(initial_id(s, rows, 0))), std::borrow::Cow::Borrowed)
}

/// Where the ranges of `p` stand on the id lists, `[row start, row end, col start, col end]`:
/// a start on its line or the alive one behind it, an end on its line or the alive one before
/// (see [`LineIds::resolve`]).
/// `None` when an id is not in the lists.
fn place(p: &Part, rl: &LineIds, cl: &LineIds) -> Option<[i64; 4]> {
    Some([rl.resolve(p[0][0], false)?, rl.resolve(p[0][1], true)?, cl.resolve(p[1][0], false)?, cl.resolve(p[1][1], true)?])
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
pub fn ends_of(kind: ObjKind, item: &Json, s: SheetId, lids: &Lids, wb: &Workbook) -> Vec<u64> {
    let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
    let sh = wb.sheets.iter().find(|x| x.sync_id == s).map(|x| &**x);
    if is_float_kind(kind) {
        let head = sh.zip(anchor_of(item)).and_then(|(sh, a)| {
            let (tc, tr, tdx, tdy) = crate::cmd::sheet::anchor_corner(sh, &a);
            let ids = [rl.id_at(a.cell.row), rl.id_at(tr), cl.id_at(a.cell.col), cl.id_at(tc)];
            if ids.iter().any(Option::is_none) {
                return None;
            }
            let mut out: Vec<u64> = ids.into_iter().flatten().collect();
            out.extend([u64::from(tdx.to_bits()), u64::from(tdy.to_bits())]);
            Some(out)
        });
        // A chart's series references follow the lines of the sheets they name.
        let tail = if kind == ObjKind::Chart { series_ends(item, s, lids, wb) } else { Vec::new() };
        return match (head, tail.is_empty()) {
            (Some(h), true) => h,
            (Some(mut h), false) => {
                h.extend(tail);
                h
            }
            (None, false) => {
                let mut h = vec![0; 6];
                h.extend(tail);
                h
            }
            (None, true) => Vec::new(),
        };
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

/// The sheet a chart's reference names: `Current` is the chart's own sheet; a wire name is `#id`.
fn ref_sheet(sel: &gridcraft_formula::SheetSel, own: SheetId, wb: &Workbook) -> Option<(SheetId, bool)> {
    match sel {
        gridcraft_formula::SheetSel::Current => Some((own, false)),
        gridcraft_formula::SheetSel::Named(n) => match n.strip_prefix('#').and_then(|d| d.parse::<SheetId>().ok()) {
            Some(id) => Some((id, true)),
            None => wb.sheets.iter().find(|x| x.name.eq_ignore_ascii_case(n)).map(|x| (x.sync_id, true)),
        },
        gridcraft_formula::SheetSel::Span(..) => None,
    }
}

/// The ids of every series reference of a chart: for each series its four fields, five numbers
/// each (row start, row end, column start, column end, how it is written), zeros where a field
/// has no plain cell or range reference.
fn series_ends(item: &Json, s: SheetId, lids: &Lids, wb: &Workbook) -> Vec<u64> {
    let mut out = Vec::new();
    let mut any = false;
    for se in item.get("series").and_then(Json::as_array).into_iter().flatten() {
        for f in SERIES_FIELDS {
            let g = se.get(f).and_then(Json::as_str).and_then(|t| ref_ends(t, s, lids, wb));
            any |= g.is_some();
            out.extend(g.unwrap_or([0; 5]));
        }
    }
    if any { out } else { Vec::new() }
}

fn ref_ends(text: &str, own: SheetId, lids: &Lids, wb: &Workbook) -> Option<[u64; 5]> {
    use gridcraft_formula::{Expr, RefKind};
    let Ok(Expr::Ref(r)) = gridcraft_formula::parse(text) else { return None };
    let Some((t, named)) = ref_sheet(&r.sheet, own, wb) else {
        // A name no sheet has (the sheet it named is gone): the reference reads `#REF!` everywhere.
        return matches!(r.sheet, gridcraft_formula::SheetSel::Named(_)).then_some([1, 1, 1, 1, 1 << 5]);
    };
    let (a, b, cell) = match &r.kind {
        RefKind::Cell(a) => (*a, *a, true),
        RefKind::Range(a, b) => (*a, *b, false),
        _ => return None,
    };
    let (rl, cl) = (lids_of(lids, t, true), lids_of(lids, t, false));
    let ids = [rl.id_at(a.row.min(b.row))?, rl.id_at(a.row.max(b.row))?, cl.id_at(a.col.min(b.col))?, cl.id_at(a.col.max(b.col))?];
    let flags = [a.row_abs, a.col_abs, b.row_abs, b.col_abs];
    let mut meta = u64::from(cell) | (u64::from(named) << 5) | (t << 8);
    for (n, f) in flags.iter().enumerate() {
        meta |= u64::from(*f) << (1 + n);
    }
    Some([ids[0], ids[1], ids[2], ids[3], meta])
}

/// The text of a series reference on the id lists now (`#REF!` when nothing is left of it).
fn slot_text(slot: &Slot, own: SheetId, lids: &Lids, names: &HashMap<SheetId, String>) -> Option<String> {
    use gridcraft_formula::{Anchor as RAnchor, Expr, RefKind, Reference, SheetSel};
    let t = slot.meta >> 8;
    if t == 0 {
        return Some("#REF!".to_string());
    }
    let (rl, cl) = (lids_of(lids, t, true), lids_of(lids, t, false));
    let r = place(&slot.part, &rl, &cl)?;
    let gone = r[0] > r[1] || r[2] > r[3] || r[0] < 0 || r[2] < 0;
    let named = slot.meta >> 5 & 1 == 1;
    let name = names.get(&t);
    if gone || (named && name.is_none()) || (!named && t != own) {
        return Some("#REF!".to_string());
    }
    let flag = |n: u32| slot.meta >> n & 1 == 1;
    let a = RAnchor { row: r[0] as u32, col: r[2] as u32, row_abs: flag(1), col_abs: flag(2) };
    let b = RAnchor { row: r[1] as u32, col: r[3] as u32, row_abs: flag(3), col_abs: flag(4) };
    let kind = if slot.meta & 1 == 1 { RefKind::Cell(a) } else { RefKind::Range(a, b) };
    let sheet = if named { SheetSel::Named(name.cloned().unwrap_or_default()) } else { SheetSel::Current };
    Some(gridcraft_formula::print(&Expr::Ref(Reference { sheet, kind })))
}

/// Gives an object the anchors `ends` name (see [`ends_of`]); `item` is the object as it is in the
/// model (a floating one needs its anchor mode). A floating object whose `ends` do not fit loses
/// its anchors; for the other kinds nothing changes then.
pub fn set_anchors(an: &mut Anchors, s: SheetId, kind: ObjKind, key: u64, ends: &[u64], item: Option<&Json>) {
    let rk = (s, kind, key);
    let hidden = an.recs.get(&rk).and_then(|r| r.hidden.clone());
    if is_float_kind(kind) {
        if ends.len() < 6 || !(ends.len() - 6).is_multiple_of(5) {
            an.recs.remove(&rk);
            return;
        }
        let series: Vec<Slot> = ends[6..]
            .chunks(5)
            .enumerate()
            .filter(|(_, g)| g[0] != 0)
            .map(|(n, g)| Slot { series: n / 4, field: n % 4, part: [[g[0], g[1]], [g[2], g[3]]], meta: g[4] })
            .collect();
        if ends[0] == 0 {
            // No near cell and far corner (the chart is not placed by cells): only its series follow the lines.
            if kind == ObjKind::Chart && !series.is_empty() {
                an.recs.insert(rk, Rec { parts: Vec::new(), hidden, float: None, series });
            } else {
                an.recs.remove(&rk);
            }
            return;
        }
        let Some(a) = item.and_then(anchor_of) else {
            an.recs.remove(&rk);
            return;
        };
        let float = (f32::from_bits(ends[4] as u32), f32::from_bits(ends[5] as u32), a.mode == AnchorMode::MoveAndSize);
        an.recs.insert(rk, Rec { parts: vec![[[ends[0], ends[1]], [ends[2], ends[3]]]], hidden, float: Some(float), series });
    } else if is_range_kind(kind) && !ends.is_empty() && ends.len().is_multiple_of(4) {
        let parts = ends.as_chunks::<4>().0.iter().map(|c| [[c[0], c[1]], [c[2], c[3]]]).collect();
        an.recs.insert(rk, Rec { parts, hidden, float: None, series: Vec::new() });
    }
}

/// [`set_anchors`] for a write of the properties `props` (`None`: the whole object): a chart's
/// series references move only with its series, its place only with its place (the ends carry
/// both, as the author saw them).
pub fn set_anchors_of(an: &mut Anchors, s: SheetId, kind: ObjKind, key: u64, ends: &[u64], item: Option<&Json>, props: Option<&[String]>) {
    let rk = (s, kind, key);
    let old = if kind == ObjKind::Chart && props.is_some() { an.recs.get(&rk).cloned() } else { None };
    set_anchors(an, s, kind, key, ends, item);
    let (Some(old), Some(p)) = (old, props) else { return };
    let series = p.iter().any(|f| f == "series");
    let place = p.iter().any(|f| f != "series" && is_range_field(f));
    match an.recs.get_mut(&rk) {
        Some(r) => {
            if !series {
                r.series = old.series;
            }
            if !place {
                r.parts = old.parts;
                r.float = old.float;
            }
        }
        None => {
            let mut keep = old;
            if series {
                keep.series = Vec::new();
            }
            if place {
                keep.parts = Vec::new();
                keep.float = None;
            }
            if !keep.parts.is_empty() || !keep.series.is_empty() {
                an.recs.insert(rk, keep);
            }
        }
    }
}

/// Gives every object of `sh` that has no anchors the ones its numbers stand for on `lids`
/// (right when no line edit is on its way: the numbers and the lists agree).
pub fn ensure_sheet(an: &mut Anchors, wb: &Workbook, sh: &Sheet, keys: &mut crate::sync_obj::Keys, lids: &Lids) {
    let s = sh.sync_id;
    // The stand-in sheet is never shared: its objects have no keys to keep.
    if s == crate::sync::FALLBACK {
        return;
    }
    for kind in crate::sync_obj::ALL {
        if !is_range_kind(kind) && !is_float_kind(kind) {
            continue;
        }
        // (Made into JSON only when an object has no anchors yet.)
        let n = kind.count(sh);
        if n == 0 || crate::sync_obj::keys_for(keys, s, kind, n).iter().all(|k| an.recs.contains_key(&(s, kind, *k))) {
            continue;
        }
        let items = kind.items(sh);
        let ks = crate::sync_obj::keys_for(keys, s, kind, items.len()).clone();
        for (k, it) in ks.into_iter().zip(&items) {
            if !an.recs.contains_key(&(s, kind, k)) {
                let ends = ends_of(kind, it, s, lids, wb);
                set_anchors(an, s, kind, k, &ends, Some(it));
            }
        }
    }
}

/// The sizes (`f32` bits) of the lines under a floating object sized by its cells, by line id:
/// the rows from its near cell's to its far corner's (that one not included), then the columns.
pub fn span_sizes(kind: ObjKind, item: &Json, s: SheetId, lids: &Lids, wb: &Workbook) -> Vec<(u64, u32)> {
    let Some(sh) = wb.sheets.iter().find(|x| x.sync_id == s) else { return Vec::new() };
    let Some(a) = anchor_of(item).filter(|a| is_float_kind(kind) && a.mode == AnchorMode::MoveAndSize) else { return Vec::new() };
    let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
    let (tc, tr, _, _) = crate::cmd::sheet::anchor_corner(sh, &a);
    let rows = (a.cell.row..tr).map(|r| rl.id_at(r).map(|id| (id, sh.row_height(r).to_bits())));
    let cols = (a.cell.col..tc).map(|c| cl.id_at(c).map(|id| (id, sh.col_width(c).to_bits())));
    rows.chain(cols).collect::<Option<Vec<_>>>().unwrap_or_default()
}

/// The size a floating object sized by its cells has here when it came as `author` (its anchor as
/// its author made it) with the author's line sizes: the author's size, plus the lines under it
/// the author had not seen, less the ones the author saw that are gone. `None` when it is not
/// sized by cells or its far corner's line is gone (the ids alone place it then).
pub fn author_size(an: &Anchors, (s, kind, key): (SheetId, ObjKind, u64), author: &Json, sizes: &[(u64, u32)], lids: &Lids, sh: &Sheet) -> Option<(f32, f32)> {
    let rec = an.recs.get(&(s, kind, key)).filter(|r| r.hidden.is_none())?;
    let (p, (_, _, true)) = (rec.parts.first()?, rec.float?) else { return None };
    let a = anchor_of(author)?;
    let known: HashMap<u64, u32> = sizes.iter().copied().collect();
    let mut out = [f64::from(a.height), f64::from(a.width)];
    for (axis, rows) in [(0, true), (1, false)] {
        let l = lids_of(lids, s, rows);
        // The near cell stands where `settle_floats` puts it (one whose line is gone too).
        let pn = u32::try_from(l.resolve(p[axis][0], false)?).ok()?;
        let Some((pf, true)) = l.rank(p[axis][1]) else { return None };
        for pos in pn..pf {
            let id = l.id_at(pos)?;
            if !known.contains_key(&id) {
                out[axis] += f64::from(if rows { sh.row_height(pos) } else { sh.col_width(pos) });
            }
        }
        for (id, bits) in &known {
            // A line of this axis (its list has it) the author saw that is gone here.
            if matches!(l.rank(*id), Some((_, false))) {
                out[axis] -= f64::from(f32::from_bits(*bits));
            }
        }
    }
    Some((out[1].max(0.0) as f32, out[0].max(0.0) as f32))
}

/// A row or column of `sh` changed size: the far corner of each object sized by its cells is set
/// again from the size it has now. The grid keeps an object's size when a line under it is
/// resized, so a later line edit must size it from where its corner stands now, not from where
/// it stood before (each model does this when it takes the resize in, so all agree).
pub fn refit_floats(an: &mut Anchors, wb: &Workbook, sh: &Sheet, keys: &mut crate::sync_obj::Keys, lids: &Lids) {
    let s = sh.sync_id;
    for kind in crate::sync_obj::ALL.into_iter().filter(|k| is_float_kind(*k)) {
        let items = kind.items(sh);
        if items.is_empty() {
            continue;
        }
        let ks = crate::sync_obj::keys_for(keys, s, kind, items.len()).clone();
        for (k, it) in ks.into_iter().zip(&items) {
            let sized = an.recs.get(&(s, kind, k)).is_some_and(|r| r.hidden.is_none() && r.float.is_some_and(|f| f.2));
            if !sized {
                continue;
            }
            set_far(an, (s, kind, k), it, lids, wb);
        }
    }
}

/// Sets the far corner of a floating object sized by its cells from the size it has now (its
/// near cell keeps its line ids: one whose line is gone stays where the ids put it).
pub fn set_far(an: &mut Anchors, rk: (SheetId, ObjKind, u64), item: &Json, lids: &Lids, wb: &Workbook) {
    let ends = ends_of(rk.1, item, rk.0, lids, wb);
    if ends.len() < 6 || ends[0] == 0 {
        return;
    }
    if let Some(rec) = an.recs.get_mut(&rk)
        && let (Some(p), Some(f)) = (rec.parts.first_mut(), rec.float.as_mut())
    {
        p[0][1] = ends[1];
        p[1][1] = ends[3];
        f.0 = f32::from_bits(ends[4] as u32);
        f.1 = f32::from_bits(ends[5] as u32);
    }
}

/// An object op against the anchors: what it does to them. Returns whether it was all there was
/// to do (the object is hidden: it is changed or removed here, not in the sheet).
pub fn note_obj(an: &mut Anchors, s: SheetId, kind: ObjKind, key: u64, edit: &ObjEdit) -> bool {
    let rk = (s, kind, key);
    // The filter is one per sheet: a new one takes the place of a hidden one too, which so can
    // never come back next to it.
    if kind == ObjKind::Filter && matches!(edit, ObjEdit::Put { props: None, .. }) {
        an.recs.retain(|k, r| !(k.0 == s && k.1 == ObjKind::Filter && k.2 != key && r.hidden.is_some()));
    }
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
        ObjEdit::Put { item, props: Some(props), ends, .. } => {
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
pub fn settle_floats(
    an: &Anchors,
    s: SheetId,
    kind: ObjKind,
    mut cur: Vec<(u64, Json)>,
    lids: &Lids,
    sh: &Sheet,
    names: &HashMap<SheetId, String>,
) -> Vec<(u64, Json)> {
    let (rl, cl) = (lids_of(lids, s, true), lids_of(lids, s, false));
    for (k, it) in cur.iter_mut() {
        let Some(rec) = an.recs.get(&(s, kind, *k)) else { continue };
        for slot in &rec.series {
            if let Some(text) = slot_text(slot, s, lids, names)
                && let Some(v) = it.get_mut("series").and_then(|x| x.get_mut(slot.series)).and_then(|x| x.get_mut(SERIES_FIELDS.get(slot.field)?))
            {
                *v = Json::String(text);
            }
        }
        let (Some(p), Some((tdx, tdy, size))) = (rec.parts.first(), rec.float) else { continue };
        let Some(a) = anchor_of(it) else { continue };
        let near_of = |id: u64, l: &LineIds| l.resolve(id, false).map_or(0, |v| u32::try_from(v).unwrap_or(0));
        let near = (near_of(p[0][0], &rl), near_of(p[1][0], &cl));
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

/// Columns of a sheet were deleted (`pre` is its column id list before): a hidden table loses the
/// columns that died between its ends, as a table that was shown does, so the one that comes back
/// has the names the others have. Only the ids that were alive and are dead now count (a delete of
/// lines dead already takes nothing), and only while the names are one per alive column.
pub fn delete_from_hidden(an: &mut Anchors, s: SheetId, pre: &LineIds, lids: &Lids) {
    let now = lids_of(lids, s, false);
    let keys: Vec<u64> = an.recs.iter().filter(|(rk, r)| rk.0 == s && rk.1 == ObjKind::Table && r.hidden.is_some()).map(|(rk, _)| rk.2).collect();
    for k in keys {
        let Some(rec) = an.recs.get_mut(&(s, ObjKind::Table, k)) else { continue };
        let (Some(part), Some(item)) = (rec.parts.first(), rec.hidden.as_mut()) else { continue };
        let (Some(from), Some(to)) = (pre.resolve(part[1][0], false), pre.resolve(part[1][1], true)) else { continue };
        let (Ok(from), Ok(to)) = (u32::try_from(from), u32::try_from(to)) else { continue };
        let names = item.get("columns").and_then(Json::as_array).map_or(0, Vec::len);
        if to < from || names != (to - from + 1) as usize {
            continue;
        }
        let gone: Vec<u32> = (from..=to).filter(|c| pre.id_at(*c).and_then(|id| now.rank(id)).is_some_and(|r| !r.1)).collect();
        if gone.is_empty() || gone.len() == names {
            continue;
        }
        item["range"]["start"]["col"] = Json::from(from);
        item["range"]["end"]["col"] = Json::from(to);
        // The later runs first, so the earlier positions still hold.
        for c in gone.into_iter().rev() {
            if let Some(n) = crate::sync_obj::shift_item(ObjKind::Table, item, false, c, 1, false) {
                *item = n;
            }
        }
    }
}

/// Lines were put in on one axis of a sheet (`pre` is its id list before, `now` after, `base` the
/// first new id): a table that is hidden gets the columns a table that was shown would, when the
/// new lines stand between its ends (the dead lines counted) and the ends take them in, so the
/// table that comes back is the one the others have.
pub fn insert_into_hidden(an: &mut Anchors, s: SheetId, rows: bool, pre: &LineIds, lids: &Lids, base: u64, count: u32) {
    let now = lids_of(lids, s, rows);
    let (Some(p), Some((at, _))) = (now.full_pos(base), now.rank(base)) else { return };
    let other = lids_of(lids, s, !rows);
    let keys: Vec<u64> = an.recs.iter().filter(|(rk, r)| rk.0 == s && rk.1 == ObjKind::Table && r.hidden.is_some()).map(|(rk, _)| rk.2).collect();
    for k in keys {
        let Some(rec) = an.recs.get_mut(&(s, ObjKind::Table, k)) else { continue };
        let (Some(part), Some(item)) = (rec.parts.first(), rec.hidden.as_mut()) else { continue };
        let (own, off) = if rows { (part[0], part[1]) } else { (part[1], part[0]) };
        // Only lines that the ends take in (as they would for a shown table): one who had seen
        // the table's end lines die put theirs outside it.
        let (from, to) = (now.resolve(own[0], false), now.resolve(own[1], true));
        if !(from.is_some_and(|x| x <= i64::from(at)) && to.is_some_and(|x| i64::from(at) + i64::from(count) - 1 <= x)) {
            continue;
        }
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
