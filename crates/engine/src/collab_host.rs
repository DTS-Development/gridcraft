//! What the host bridge needs beyond [`crate::sync`]'s own calls: the batch on its way (to match a
//! refusal against it), sending it again after a `stale` refusal, the server's floor, the largest
//! id a saved copy uses (`minFrom` of a lease), and carrying the unconfirmed edits over a reset
//! (the host reopened the room's saved copy).

use std::collections::HashSet;

use gridcraft_core::{CellRef, RangeRef};

use crate::DocState;
use crate::sync::{LineRef, Lids, Op, SheetId, apply_to_doc, lids_for, line_edits, put_ends_mut, replay_lids};
use crate::sync_ids::{LineIds, initial_id};
use crate::sync_obj::{self, ObjEdit};
use craft_collab_ot::core::Transform;

impl DocState {
    /// The seq of my batch on its way to the server, if one is.
    pub fn sync_inflight_seq(&self) -> Option<u64> {
        self.sync.as_ref()?.client.resend().map(|b| b.seq)
    }

    /// How many ops my batch on its way holds, if one is.
    pub fn sync_inflight_len(&self) -> Option<usize> {
        self.sync.as_ref()?.client.resend().map(|b| b.ops.len())
    }

    /// My batch on its way was refused (`stale`, `missing-blob`, `invalid`, `limit`): its edits go
    /// back in front of the waiting ones and go out again, as a new batch on the revision the page
    /// has now, with the transform log kept. `false` when no batch was on its way.
    pub fn sync_requeue(&mut self) -> bool {
        self.sync_outside_command();
        self.sync.as_mut().is_some_and(|st| {
            st.old_looked = None;
            st.out = false;
            st.client.requeue()
        })
    }

    /// My batch on its way was turned down for good (not `stale`): it is taken off the client and
    /// kept, with what it was made on, for [`Unconfirmed::after_turned_down`], so a reset does not
    /// lay it again (the server would turn it down again, and the page would resync in a loop).
    /// `None` when no batch was on its way.
    pub fn sync_abandon(&mut self) -> Option<Unconfirmed> {
        self.sync_outside_command();
        let st = self.sync.as_mut()?;
        let ops = st.client.abandon();
        st.out = false;
        // (Nothing on its way now: the waiting edits are looked at again.)
        st.old_looked = None;
        (!ops.is_empty()).then(|| Unconfirmed { turned_down: ops.len(), ops, clids: st.clids.clone(), over: 0 })
    }

    /// The floor a `collab-apply` names: transform material at or below it is dropped.
    pub fn sync_set_floor(&mut self, floor: u64) {
        self.sync_outside_command();
        if let Some(st) = self.sync.as_mut() {
            st.client.set_floor(floor);
            st.floor = st.floor.max(floor);
        }
        self.sync_gc();
    }

    /// The floor the server's welcome (`collab-sync-state`) names, taken as it is.
    pub fn sync_welcome_floor(&mut self, floor: u64) {
        self.sync_outside_command();
        if let Some(st) = self.sync.as_mut() {
            st.client.welcome_floor(floor);
            // (The lists are cleared at the next floor or after my edits are laid again: they
            // still name lines the reopened copy may have dropped.)
            st.floor = st.floor.max(floor);
        }
    }

    /// Holds places (a sheet index and a range, as the others' cursors give them) by the ids of
    /// their sheet and edge lines, so that [`Self::sync_find_places`] finds them again after the
    /// others' edits: a row put in above moves them down, as a caret moves in a text. `None` when
    /// not syncing.
    pub fn sync_hold_places(&mut self, places: &[(usize, RangeRef)]) -> Option<HeldPlaces> {
        self.sync_collect();
        let st = self.sync.as_mut()?;
        let held = places
            .iter()
            .map(|&(i, r)| {
                let s = self.wb.sheets.get(i)?.sync_id;
                let mut at = |rows: bool, pos: u32| lids_for(&mut st.lids, s, rows).id_at(pos);
                Some(HeldPlace { s, ids: [at(true, r.start.row), at(false, r.start.col), at(true, r.end.row), at(false, r.end.col)], range: r })
            })
            .collect();
        Some(HeldPlaces(held))
    }

    /// Where the places held by [`Self::sync_hold_places`] are now, in order: `None` for one whose
    /// sheet is gone. A range whose lines were all deleted shrinks to the line after them; a line
    /// without an id (past the ones any edit reached) keeps its number.
    pub fn sync_find_places(&mut self, held: HeldPlaces) -> Vec<Option<(usize, RangeRef)>> {
        self.sync_find_places_alive(held).into_iter().map(|p| p.map(|(i, r, _)| (i, r))).collect()
    }

    /// As [`Self::sync_find_places`], with whether the first cell of each range is still there
    /// (its row and its column were not deleted; a line without an id counts as there).
    pub fn sync_find_places_alive(&mut self, held: HeldPlaces) -> Vec<Option<(usize, RangeRef, bool)>> {
        self.sync_collect();
        let Some(st) = self.sync.as_mut() else { return vec![None; held.0.len()] };
        held.0
            .into_iter()
            .map(|h| {
                let h = h?;
                let i = self.wb.sheets.iter().position(|x| x.sync_id == h.s)?;
                let mut now = |rows: bool, id: Option<u64>, old: u32, end: bool| {
                    let Some((pos, alive)) = id.and_then(|id| lids_for(&mut st.lids, h.s, rows).rank(id)) else { return (old, true) };
                    // A dead line's rank is the next alive line: the end of a range steps back to the one before.
                    (if end && !alive { pos.saturating_sub(1) } else { pos }, alive)
                };
                let ((r1, row_alive), (c1, col_alive)) =
                    (now(true, h.ids[0], h.range.start.row, false), now(false, h.ids[1], h.range.start.col, false));
                let ((r2, _), (c2, _)) = (now(true, h.ids[2], h.range.end.row, true), now(false, h.ids[3], h.range.end.col, true));
                let start = CellRef { row: r1, col: c1 };
                let end = CellRef { row: r2.max(r1), col: c2.max(c1) };
                Some((i, RangeRef { start, end }, row_alive && col_alive))
            })
            .collect()
    }

    /// Takes my unconfirmed edits out (and what they were made on) before the workbook is closed
    /// for a reset; [`Self::sync_reapply`] lays them on the reopened saved copy. `None` when not syncing.
    pub fn sync_take_unconfirmed(&mut self) -> Option<Unconfirmed> {
        self.sync_collect();
        let st = self.sync.as_ref()?;
        // Past my leases (see `DocState::sync_take_local`): the edits not sent yet are not laid
        // again (they name ids another client may have; the command that went past is among them).
        let over = if st.next_id.over { st.client.buffered().len() } else { 0 };
        Some(Unconfirmed { ops: st.client.pending(), clids: st.clids.clone(), turned_down: 0, over })
    }

    /// After a reset (the saved copy reopened and joined): lays the edits [`Self::sync_take_unconfirmed`]
    /// took on it as my own unconfirmed edits, so the next take sends them. The lines they name are
    /// found again by their ids, so a row the others put in meanwhile moves my cells down with it.
    /// An edit already in the saved copy (confirmed before the reset) is not laid twice, nor is the
    /// batch the server turned down (only the places of the edits after it). Returns how many of the
    /// other edits could not be kept (their sheet or lines are gone).
    pub fn sync_reapply(&mut self, u: Unconfirmed) -> Result<usize, String> {
        self.sync_outside_command();
        self.sync_collect();
        let Some(mut st) = self.sync.take() else { return Err("simultaneous editing is not on".into()) };
        let seen = st.client.rev();
        // Lines that died this long ago may be gone from the others' lists: the edits laid again
        // name none (see `DocState::sync_gc`).
        let limit = seen.saturating_sub(st.gc_window);
        let mut sheets: HashSet<SheetId> = self.wb.sheets.iter().map(|s| s.sync_id).collect();
        // The lines as each edit saw them (the old saved state with my edits before it), and as
        // they are here (the new one with the edits kept so far).
        let (mut old, mut new) = (u.clids, st.clids.clone());
        let (mut kept, mut lost) = (Vec::new(), u.over);
        let upto = u.ops.len() - u.over;
        for (i, op) in u.ops.into_iter().take(upto).enumerate() {
            if i < u.turned_down {
                old = replay_lids(&old, std::slice::from_ref(&op));
                continue;
            }
            match rebase(&op, &mut old, &mut new, &mut sheets, seen, limit) {
                Some(ops) => {
                    new = replay_lids(&new, &ops);
                    kept.extend(ops);
                }
                None => lost += 1,
            }
            old = replay_lids(&old, std::slice::from_ref(&op));
        }
        if !kept.is_empty() {
            // My edits laid again are put in as they were made (as local commands are: no merge
            // check). One that overlaps a merge here stands behind it (`settle` keeps it away)
            // until that goes, and the server decides as it does for any of mine.
            let none = HashSet::new();
            let mut gate = sync_obj::Gate::new(sync_obj::GateMode::Off, &none, Some(&st.ckeys)).with_anchors(&st.canchors);
            apply_to_doc(self, &kept, &mut st.keys, Some(&mut st.lids), Some(&mut st.anchors), &mut gate, true, seen);
            // The local lists are the confirmed ones with my unconfirmed line edits on them (as
            // `sync_apply` keeps them), and the next diff starts from here.
            st.lids = replay_lids(&st.clids, &kept);
            st.last = self.wb.clone();
            st.client.local_edit(kept);
            st.old_looked = None;
        }
        self.sync = Some(st);
        self.sync_gc();
        Ok(lost)
    }

    /// The largest id from a lease that a saved copy uses (sheets, object keys, line edits and
    /// their authors): a lease for it must start above (`minFrom`). Without `meta` (a fresh
    /// workbook) the sheets are numbered `1..=sheets`.
    pub fn sync_max_id(meta: Option<&str>, sheets: usize) -> u64 {
        meta.and_then(crate::sync::meta_top_id).unwrap_or(0).max(sheets as u64)
    }
}

/// Places held by their line ids (see [`DocState::sync_hold_places`]).
pub struct HeldPlaces(Vec<Option<HeldPlace>>);

struct HeldPlace {
    s: SheetId,
    /// The ids of the first row, first column, last row and last column.
    ids: [Option<u64>; 4],
    range: RangeRef,
}

/// My unconfirmed edits, taken out for a reset (see [`DocState::sync_take_unconfirmed`]).
#[derive(Clone, Debug)]
pub struct Unconfirmed {
    ops: Vec<Op>,
    /// The confirmed line ids they were made on.
    clids: Lids,
    /// How many of the first `ops` are the batch the server turned down (not laid again).
    turned_down: usize,
    /// How many of the last `ops` took ids past my leases or came after (not laid again, lost).
    over: usize,
}

impl Unconfirmed {
    /// How many edits.
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// The edits of the batch the server turned down (lost to the reset).
    pub fn turned_down(&self) -> usize {
        self.turned_down
    }

    /// `self` (a batch [`DocState::sync_abandon`] took) with the edits made after it (`later`, taken
    /// by [`DocState::sync_take_unconfirmed`] on the same confirmed lines).
    pub fn after_turned_down(mut self, later: Unconfirmed) -> Unconfirmed {
        self.ops.extend(later.ops);
        self.over = later.over;
        self
    }
}

/// `op` (made on the lines of `old`) on the lines of `new`, or `None` when it cannot be kept (its
/// sheet or the lines it writes are gone). A line edit is found again by its ids; every other edit
/// goes through the transform the sync path uses, over the line edits that take `old` to `new`
/// ([`line_edits`]), so the formulas, objects and areas in it move as they would have had it been
/// sent before the reset.
fn rebase(op: &Op, old: &mut Lids, new: &mut Lids, sheets: &mut HashSet<SheetId>, seen: u64, limit: u64) -> Option<Vec<Op>> {
    let live = |s: &SheetId| sheets.contains(s);
    // A line the new lists have, not dead since `limit` or before.
    let fresh = |l: &LineIds, id: u64| l.rank(id).is_some() && l.died_at(id).is_none_or(|d| d > limit);
    Some(match op {
        Op::Lines { s, rows, count, insert: true, ids, .. } if live(s) => {
            let l = lids_for(new, *s, *rows);
            if ids.base == 0 {
                return None;
            }
            if l.rank(ids.base).is_some() {
                // In the saved copy already: the server had confirmed it.
                return Some(Vec::new());
            }
            // A line the new lists dropped (it died long ago, see `DocState::sync_gc`) is looked
            // for by its neighbours on the old ones: the nearest the new lists have stands in.
            let o = lids_for(old, *s, *rows);
            let found = |id: u64| -> u64 {
                if id == 0 || fresh(l, id) {
                    return id;
                }
                let back = id == ids.after;
                o.ids_from(id, back).into_iter().find(|&x| fresh(l, x)).unwrap_or(0)
            };
            let (after, before) = (found(ids.after), found(ids.before));
            // Right behind the line the author saw before the new ones, else in front of the one after.
            let pos = match (after, before) {
                (0, 0) => 0,
                (0, b) => l.rank(b)?.0,
                (a, _) => match l.rank(a)? {
                    (p, true) => p + 1,
                    (p, false) => p,
                },
            };
            let ids = LineRef { seen, after, before, ..ids.clone() };
            vec![Op::Lines { s: *s, rows: *rows, at: pos, count: *count, insert: true, holes: Vec::new(), ids }]
        }
        Op::Lines { s, rows, insert: false, ids, .. } if live(s) => {
            // The lines it deletes that stand here, as runs of positions (from the bottom up, so
            // each delete leaves the places of the next one alone). Lines gone already stay gone,
            // but a delete of none (count 0, first) still names them: the lists note that I saw
            // them go, as the sync transform keeps such a delete.
            let l = lids_for(new, *s, *rows);
            let mut alive: Vec<(u32, u64)> = Vec::new();
            let mut dead: Vec<(u64, u32)> = Vec::new();
            let mut dead_at = None;
            let mut known = false;
            for &(first, len) in &ids.del {
                for id in (0..u64::from(len)).map(|k| first + k) {
                    known |= l.rank(id).is_some();
                    match l.rank(id) {
                        Some((p, true)) => alive.push((p, id)),
                        Some((p, false)) => {
                            dead_at.get_or_insert(p);
                            match dead.last_mut() {
                                Some((f, n)) if *f + u64::from(*n) == id => *n += 1,
                                _ => dead.push((id, 1)),
                            }
                        }
                        // Dropped from the new lists: long dead there.
                        None => {}
                    }
                }
            }
            if !known {
                return None;
            }
            let none = dead_at.map(|at| Op::Lines { s: *s, rows: *rows, at, count: 0, insert: false, holes: Vec::new(), ids: LineRef { del: dead, seen, ..ids.clone() } });
            alive.sort_unstable();
            let mut runs: Vec<(u32, Vec<(u64, u32)>, u32)> = Vec::new();
            for (p, id) in alive {
                match runs.last_mut() {
                    Some((start, del, count)) if *start + *count == p => {
                        match del.last_mut() {
                            Some((f, n)) if *f + u64::from(*n) == id => *n += 1,
                            _ => del.push((id, 1)),
                        }
                        *count += 1;
                    }
                    _ => runs.push((p, vec![(id, 1)], 1)),
                }
            }
            none.into_iter()
                .chain(runs.into_iter().rev().map(|(at, del, count)| Op::Lines {
                    s: *s,
                    rows: *rows,
                    at,
                    count,
                    insert: false,
                    holes: Vec::new(),
                    ids: LineRef { del, seen, ..ids.clone() },
                }))
                .collect()
        }
        Op::SheetAdd { id, .. } => {
            if !sheets.insert(*id) {
                // In the saved copy already.
                return Some(Vec::new());
            }
            vec![op.clone()]
        }
        Op::SheetDelete { id } => {
            if !sheets.remove(id) {
                return Some(Vec::new());
            }
            vec![op.clone()]
        }
        Op::SheetMove { id, .. } if live(id) => vec![op.clone()],
        Op::Obj { s, .. } if live(s) => {
            let mut ops = over_line_edits(op, old, new)?;
            for o in &mut ops {
                fresh_ends(o, old, new, limit);
            }
            ops
        }
        Op::Cells { s, .. } | Op::Row { s, .. } | Op::Col { s, .. } | Op::Prop { s, .. } if live(s) => over_line_edits(op, old, new)?,
        Op::Name { .. } | Op::Book { .. } | Op::CellStyle { .. } => over_line_edits(op, old, new)?,
        _ => return None,
    })
}

/// The id list of a sheet's rows or columns (the starting one when nothing was edited).
fn list(l: &Lids, s: SheetId, rows: bool) -> std::borrow::Cow<'_, LineIds> {
    l.get(&(s, rows)).map_or_else(|| std::borrow::Cow::Owned(LineIds::new(initial_id(s, rows, 0))), std::borrow::Cow::Borrowed)
}

/// An object write laid again names only lines every client still has (see `too_old` in
/// [`crate::sync`]): an end on a line dead since `limit` or before, or that the new lists dropped,
/// moves to where it lands ([`LineIds::land`], 0 when nowhere), and the sizes of such lines go.
fn fresh_ends(op: &mut Op, old: &Lids, new: &Lids, limit: u64) {
    let Op::Obj { s, kind, edit: ObjEdit::Put { ends, sizes, .. }, .. } = op else { return };
    let stale = |l: &LineIds, id: u64| l.died_at(id).is_some_and(|d| d <= limit);
    put_ends_mut(*kind, *s, ends, &mut |t, rows, id, is_end| {
        let l = list(new, t, rows);
        if *id <= 1 || (l.rank(*id).is_some() && !stale(&l, *id)) {
            return;
        }
        let dropped = |_: u64, _: u32, alive: bool, died: u64| !alive && died <= limit;
        *id = if l.rank(*id).is_some() {
            l.land(*id, is_end, &dropped)
        } else {
            // Gone from the new lists: found by its walk on the lines it was made on.
            let away = |first: u64, len: u32, alive: bool, died: u64| dropped(first, len, alive, died) || l.rank(first).is_none() || stale(&l, first);
            list(old, t, rows).land(*id, is_end, &away).filter(|x| l.rank(*x).is_some())
        }
        .unwrap_or(0);
    });
    let (rl, cl) = (list(new, *s, true), list(new, *s, false));
    // (A size names its line without the axis, and the rows' list may reach into the ids of the
    // columns: one stale in either list goes, as the send check looks at both.)
    sizes.retain(|&(id, _)| (rl.rank(id).is_some() || cl.rank(id).is_some()) && !stale(&rl, id) && !stale(&cl, id));
}

/// `op` transformed over the others' line edits (theirs ordered first, as the server did). `None`
/// when a cell or line it writes went with them.
fn over_line_edits(op: &Op, old: &mut Lids, new: &mut Lids) -> Option<Vec<Op>> {
    let theirs = line_edits(old, new);
    let mut cur = vec![op.clone()];
    for by in &theirs {
        cur = cur.iter().flat_map(|o| o.transform(by, false)).collect();
    }
    let writes = |ops: &[Op]| -> usize {
        ops.iter()
            .map(|o| match o {
                Op::Cells { items, .. } => items.len(),
                Op::Row { .. } | Op::Col { .. } => 1,
                _ => 0,
            })
            .sum()
    };
    (writes(&cur) == writes(std::slice::from_ref(op))).then_some(cur)
}

#[cfg(test)]
mod tests {
    use craft_collab_ot::client::{Batch, Entry};
    use gridcraft_core::CellRef;
    use serde_json::json;

    use crate::sync::Op;
    use crate::{DocState, Session};

    /// A server that only orders batches, and the pages that send them.
    #[derive(Default)]
    struct Server {
        log: Vec<(usize, u64, Vec<Op>)>,
    }

    impl Server {
        fn submit(&mut self, from: usize, out: Vec<Batch<Op>>) {
            self.log.extend(out.into_iter().map(|b| (from, b.base, b.ops)));
        }
        /// The entries after `seen` as page `i` gets them.
        fn entries(&self, i: usize, seen: usize) -> Vec<Entry<Op>> {
            self.log[seen..]
                .iter()
                .enumerate()
                .map(|(k, (from, base, ops))| Entry { rev: (seen + k + 1) as u64, base: *base, own: *from == i, ops: ops.clone() })
                .collect()
        }
    }

    fn page(wb: &gridcraft_model::Workbook, from: u64) -> Session {
        let mut s = Session::new();
        s.add_document(DocState::new(wb.clone(), None, "t".into()));
        s.active_mut().unwrap().sync_enable(&[1], (from, 1000), 0, 0).unwrap();
        s
    }

    fn book() -> gridcraft_model::Workbook {
        let mut s = Session::new();
        s.new_workbook();
        s.execute("range.setValues", json!({ "range": "A1", "values": [["a1"], ["a2"], ["a3"], ["a4"]] })).unwrap();
        (*s.doc().unwrap().wb).clone()
    }

    fn text(s: &Session, cell: &str) -> String {
        let wb = &s.doc().unwrap().wb;
        crate::display::cell_text(wb, &wb.sheets[0], CellRef::parse(cell).unwrap())
    }

    fn column(s: &Session) -> Vec<String> {
        (1..=8).map(|r| text(s, &format!("A{r}"))).collect()
    }

    /// The saved copy of `s` opened again and joined, as the host does after a reset.
    fn reopen(s: &Session, from: u64) -> Session {
        let (wb, meta, rev) = s.doc().unwrap().sync_snapshot().unwrap();
        let mut r = Session::new();
        r.add_document(DocState::new(wb, None, "t".into()));
        r.active_mut().unwrap().sync_join(&meta, (from, 1000), rev, 0).unwrap();
        r
    }

    /// The edits the server never confirmed are laid on the reopened copy where their lines went:
    /// rows the others put in move them down, a line edit is laid by its ids, and an edit on a row
    /// the others deleted is lost (and counted). The room then comes out the same everywhere.
    #[test]
    fn unconfirmed_edits_are_laid_on_the_reopened_copy_by_their_line_ids() {
        let wb = book();
        let (mut a, mut b) = (page(&wb, 1000), page(&wb, 5000));
        let mut server = Server::default();
        // Mine, never confirmed: a cell on row 3, a row put in above row 2, a cell on row 4.
        a.execute("cell.set", json!({ "cell": "B3", "input": "mine" })).unwrap();
        a.execute("home.insertRows", json!({ "rows": "2:2" })).unwrap();
        a.execute("cell.set", json!({ "cell": "B5", "input": "on a4" })).unwrap();
        a.execute("cell.set", json!({ "cell": "B2", "input": "new row" })).unwrap();
        // Theirs, confirmed: two rows on top, and row 4 (a4) gone.
        b.execute("home.deleteRows", json!({ "rows": "4:4" })).unwrap();
        b.execute("home.insertRows", json!({ "rows": "1:2" })).unwrap();
        b.execute("cell.set", json!({ "cell": "A1", "input": "theirs" })).unwrap();
        server.submit(1, b.active_mut().unwrap().sync_take_local());
        let got = server.entries(1, 0);
        b.active_mut().unwrap().sync_apply(&got).unwrap();
        server.submit(1, b.active_mut().unwrap().sync_take_local());
        let got = server.entries(1, 1);
        b.active_mut().unwrap().sync_apply(&got).unwrap();
        assert_eq!(b.doc().unwrap().sync_pending(), 0);
        assert_eq!(column(&b), ["theirs", "", "a1", "a2", "a3", "", "", ""]);

        let u = a.active_mut().unwrap().sync_take_unconfirmed().unwrap();
        assert_eq!(u.len(), 4);
        let mut a = reopen(&b, 2000);
        let lost = a.active_mut().unwrap().sync_reapply(u).unwrap();
        assert_eq!(lost, 1, "the cell on the deleted row");
        assert_eq!(column(&a), ["theirs", "", "a1", "", "a2", "a3", "", ""], "my row went in above a2");
        assert_eq!((text(&a, "B4"), text(&a, "B6")), ("new row".into(), "mine".into()));
        assert!(a.doc().unwrap().is_dirty(), "the laid edits are unsaved");
        assert_eq!(crate::sync::ID_MISMATCH_HERE.with(|c| c.get()), 0, "the ids and the positions agree");

        // They go out and every page ends the same.
        let seen = server.log.len();
        server.submit(0, a.active_mut().unwrap().sync_take_local());
        assert_eq!(server.log.len(), seen + 1, "one batch");
        let got = server.entries(0, seen);
        a.active_mut().unwrap().sync_apply(&got).unwrap();
        let got = server.entries(1, seen);
        b.active_mut().unwrap().sync_apply(&got).unwrap();
        assert_eq!(a.doc().unwrap().sync_pending(), 0);
        for s in [&a, &b] {
            assert_eq!(column(s), ["theirs", "", "a1", "", "a2", "a3", "", ""]);
            assert_eq!((text(s, "B4"), text(s, "B6")), ("new row".into(), "mine".into()));
        }
    }

    /// The formulas laid again point where they pointed before the others' line edits, as the
    /// sync path moves them: a row put in above moves the reference down, a deleted one makes it
    /// `#REF!`. The objects and the print area move the same way (one transform).
    #[test]
    fn formulas_laid_again_follow_the_others_line_edits() {
        let wb = book();
        let (mut a, mut b) = (page(&wb, 1000), page(&wb, 5000));
        let mut server = Server::default();
        a.execute("cell.set", json!({ "cell": "C1", "input": "=A4" })).unwrap();
        a.execute("cell.set", json!({ "cell": "D1", "input": "=SUM(A1:A4)&A2" })).unwrap();
        b.execute("home.deleteRows", json!({ "rows": "2:2" })).unwrap();
        b.execute("home.insertRows", json!({ "rows": "1:2" })).unwrap();
        server.submit(1, b.active_mut().unwrap().sync_take_local());
        let got = server.entries(1, 0);
        b.active_mut().unwrap().sync_apply(&got).unwrap();
        let u = a.active_mut().unwrap().sync_take_unconfirmed().unwrap();
        let mut a = reopen(&b, 2000);
        assert_eq!(a.active_mut().unwrap().sync_reapply(u).unwrap(), 0);
        let f = |s: &Session, c: &str| {
            let wb = &s.doc().unwrap().wb;
            wb.sheets[0].cell(CellRef::parse(c).unwrap()).and_then(|x| x.formula.as_ref()).map(|f| f.text.clone()).unwrap_or_default()
        };
        assert_eq!(f(&a, "C3"), "A5");
        assert_eq!(text(&a, "C3"), "a4");
        assert_eq!(f(&a, "D3"), "SUM(A3:A5)&#REF!");
        // And the others get the same.
        let seen = server.log.len();
        server.submit(0, a.active_mut().unwrap().sync_take_local());
        let got = server.entries(1, seen);
        b.active_mut().unwrap().sync_apply(&got).unwrap();
        assert_eq!((f(&b, "C3"), text(&b, "C3")), ("A5".to_string(), "a4".to_string()));
    }

    /// An edit the server had confirmed just before the reset is in the saved copy: not laid twice.
    #[test]
    fn an_edit_in_the_saved_copy_is_not_laid_again() {
        let wb = book();
        let mut a = page(&wb, 1000);
        let mut server = Server::default();
        a.execute("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        a.execute("cell.set", json!({ "cell": "A1", "input": "top" })).unwrap();
        server.submit(0, a.active_mut().unwrap().sync_take_local());
        // Confirmed, but the page never heard: the copy the server saved has it.
        let mut saved = page(&wb, 9000);
        let got = server.entries(1, 0);
        saved.active_mut().unwrap().sync_apply(&got).unwrap();
        let u = a.active_mut().unwrap().sync_take_unconfirmed().unwrap();
        let mut a = reopen(&saved, 2000);
        assert_eq!(a.active_mut().unwrap().sync_reapply(u).unwrap(), 0);
        assert_eq!(column(&a)[..3], ["top", "a1", "a2"], "one new row, not two");
    }

    /// `minFrom`: above every leased id the saved copy holds (sheets, keys, lines).
    #[test]
    fn the_largest_id_of_a_saved_copy() {
        assert_eq!(DocState::sync_max_id(None, 3), 3, "a fresh workbook: sheets 1..=3");
        let wb = book();
        let mut a = page(&wb, 70_000);
        let mut server = Server::default();
        a.execute("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        a.execute("home.mergeCells", json!({ "range": "C1:D2" })).unwrap();
        a.execute("home.insertSheet", json!({})).unwrap();
        server.submit(0, a.active_mut().unwrap().sync_take_local());
        let got = server.entries(0, 0);
        a.active_mut().unwrap().sync_apply(&got).unwrap();
        let (_, meta, _) = a.doc().unwrap().sync_snapshot().unwrap();
        let top = DocState::sync_max_id(Some(&meta), 2);
        assert!((70_000..71_000).contains(&top), "{top}");
        assert!(top >= 70_002, "three ids handed out: {top}");
        // The line ids alone (packed in the meta) give the lease too.
        let mut lines: serde_json::Value = serde_json::from_str(&meta).unwrap();
        for k in ["sheets", "keys", "order"] {
            lines[k] = json!([]);
        }
        let top = DocState::sync_max_id(Some(&lines.to_string()), 0);
        assert!((70_000..71_000).contains(&top), "from the line ids: {top}");
        // So do the object keys alone (review 12-04 core B W4).
        let mut keys: serde_json::Value = serde_json::from_str(&meta).unwrap();
        for k in ["sheets", "lids", "order"] {
            keys[k] = json!([]);
        }
        let top = DocState::sync_max_id(Some(&keys.to_string()), 0);
        assert!((70_000..71_000).contains(&top), "from the object keys: {top}");
    }

    /// Seed 370 after a reset: someone deletes a table's columns while I (unconfirmed) delete its
    /// last column and put one in after the column left. Laid again on the saved copy, my delete
    /// of lines gone already still goes out (count 0) and names them, as the sync transform keeps
    /// it, and my column stays outside the table everywhere. (Here `seen` alone covers the saved
    /// copy's deaths; the delete of none keeps the lists the same as the transform makes them.)
    #[test]
    fn a_delete_of_lines_gone_already_is_laid_again_as_seen() {
        let mut s = Session::new();
        s.new_workbook();
        s.execute("insert.table", json!({ "range": "L1:M3", "header": true })).unwrap();
        let wb = (*s.doc().unwrap().wb).clone();
        let (mut a, mut b) = (page(&wb, 1000), page(&wb, 5000));
        let mut server = Server::default();
        a.execute("home.deleteColumns", json!({ "cols": "M:M" })).unwrap();
        a.execute("home.insertColumns", json!({ "cols": "M:M" })).unwrap();
        b.execute("home.deleteColumns", json!({ "cols": "L:M" })).unwrap();
        server.submit(1, b.active_mut().unwrap().sync_take_local());
        let got = server.entries(1, 0);
        b.active_mut().unwrap().sync_apply(&got).unwrap();

        let u = a.active_mut().unwrap().sync_take_unconfirmed().unwrap();
        let mut a = reopen(&b, 2000);
        assert_eq!(a.active_mut().unwrap().sync_reapply(u).unwrap(), 0);
        let seen = server.log.len();
        let out = a.active_mut().unwrap().sync_take_local();
        let none = out.iter().flat_map(|b| &b.ops).filter(|o| matches!(o, Op::Lines { insert: false, count: 0, ids, .. } if !ids.del.is_empty())).count();
        assert_eq!(none, 1, "my delete of the column gone already goes out as a delete of none");
        server.submit(0, out);
        let got = server.entries(0, seen);
        a.active_mut().unwrap().sync_apply(&got).unwrap();
        let got = server.entries(1, seen);
        b.active_mut().unwrap().sync_apply(&got).unwrap();
        let tables = |s: &Session| -> Vec<String> { s.doc().unwrap().wb.sheets[0].tables.iter().map(|t| t.range.a1()).collect() };
        for s in [&a, &b] {
            assert!(tables(s).is_empty(), "{:?}", tables(s));
            let confirmed = s.doc().unwrap().sync_confirmed().unwrap();
            assert!(confirmed.sheets[0].tables.is_empty());
        }
    }
}
