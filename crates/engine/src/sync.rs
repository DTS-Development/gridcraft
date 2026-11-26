//! Simultaneous editing: the cell-level part (register ops).
//!
//! The server orders every change; a client applies the ordered stream. What an edit changed is
//! found afterwards by comparing the workbook with the one last synced (so every edit path counts,
//! not only [`crate::Session::execute`]): one op per changed cell, row or column, holding the
//! *resolved* new content (a `Style`, not a workbook-local `StyleId`; no calculated values, which
//! every client derives itself). Registers need no transformation: the last op in server order
//! wins. A client keeps its own unconfirmed ops on top: a remote op on a key it has an unconfirmed
//! op on is applied to the confirmed model only (its own op is ordered later and wins).
//!
//! Not here yet: row/column/sheet structure (a command replayed by every client), object lists,
//! and an undo that leaves other people's cells alone. Until then structural commands show up as
//! many cell ops and snapshot undo restores whole workbooks, so a document in sync mode must not
//! offer them (the host wiring comes after those parts).

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use gridcraft_core::{CellRef, MAX_COLS, MAX_ROWS, RangeRef, Value};
use gridcraft_model::{Cell, Formula, LineInfo, Style, Workbook};
use serde::{Deserialize, Serialize};

use crate::DocState;

/// A sheet's identity in the room.
pub type SheetId = u64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireFormula {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub array: Option<RangeRef>,
}

/// A cell as it travels. A formula cell carries no value (the receiver calculates it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireCell {
    #[serde(default)]
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<WireFormula>,
    pub style: Style,
}

/// A row or column setting. An automatic row height is derived from the content on each client
/// and never travels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireLine {
    pub size: Option<f32>,
    pub hidden: bool,
    pub outline: u8,
    pub collapsed: bool,
    pub custom: bool,
    pub style: Option<Style>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k")]
pub enum Op {
    /// `cell: None` clears the cell.
    Cell {
        s: SheetId,
        r: u32,
        c: u32,
        cell: Option<WireCell>,
    },
    /// `line: None` resets the row to its default.
    Row {
        s: SheetId,
        i: u32,
        line: Option<WireLine>,
    },
    Col {
        s: SheetId,
        i: u32,
        line: Option<WireLine>,
    },
}

/// What an op writes: two ops with the same key are in conflict, the later one wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Cell(SheetId, u32, u32),
    Row(SheetId, u32),
    Col(SheetId, u32),
}

impl Op {
    pub fn key(&self) -> Key {
        match self {
            Op::Cell { s, r, c, .. } => Key::Cell(*s, *r, *c),
            Op::Row { s, i, .. } => Key::Row(*s, *i),
            Op::Col { s, i, .. } => Key::Col(*s, *i),
        }
    }
}

/// One entry of the ordered stream. `own_seq` is set when the entry is this client's own batch
/// coming back (its ops are then taken from what was sent, `ops` is ignored).
#[derive(Clone, Debug)]
pub struct Incoming {
    pub own_seq: Option<u64>,
    pub ops: Vec<Op>,
}

/// A batch to send: the client-side sequence number and its ops.
pub type Outgoing = (u64, Vec<Op>);

#[derive(Clone, Debug)]
pub struct SyncState {
    /// The server's state as of the last entry applied: what a saved copy is made from.
    confirmed: Arc<Workbook>,
    /// The local workbook as of the last diff: the base of the next one.
    last: Arc<Workbook>,
    /// Batches sent and not yet ordered back, oldest first.
    pending: VecDeque<Outgoing>,
    pending_keys: HashMap<Key, u32>,
    next_seq: u64,
    /// Batches found by a diff and not yet handed to the caller.
    outbox: Vec<Outgoing>,
}

// ------------------------------------------------------------------ wire conversion

fn wire_cell(wb: &Workbook, c: &Cell) -> WireCell {
    let formula = c.formula.as_ref().map(|f| WireFormula { text: f.text.clone(), array: f.array });
    let value = if formula.is_some() { Value::Empty } else { c.value.clone() };
    WireCell { value, formula, style: wb.styles.get(c.style).clone() }
}

fn wire_line(wb: &Workbook, l: &LineInfo, row: bool) -> Option<WireLine> {
    // A row's automatic height is not a setting.
    let size = if row && !l.custom { None } else { l.size };
    let line = WireLine {
        size,
        hidden: l.hidden,
        outline: l.outline,
        collapsed: l.collapsed,
        custom: l.custom,
        style: l.style.map(|s| wb.styles.get(s).clone()),
    };
    let default = WireLine { size: None, hidden: false, outline: 0, collapsed: false, custom: false, style: None };
    (line != default).then_some(line)
}

fn cell_same(a_wb: &Workbook, a: &Cell, b_wb: &Workbook, b: &Cell) -> bool {
    let content = match (&a.formula, &b.formula) {
        (Some(x), Some(y)) => x.text == y.text && x.array == y.array,
        (None, None) => a.value == b.value,
        _ => false,
    };
    // Style ids mean something only inside their own table: compare what they resolve to.
    content && a_wb.styles.get(a.style) == b_wb.styles.get(b.style)
}

/// What changed between `old` and `new`, as ops. Sheets are matched by their sync id; a sheet
/// present on one side only is structure and not this function's business.
pub fn diff(old: &Workbook, new: &Workbook) -> Vec<Op> {
    let mut ops = Vec::new();
    let olds: HashMap<SheetId, &Arc<gridcraft_model::Sheet>> = old.sheets.iter().filter(|s| s.sync_id != 0).map(|s| (s.sync_id, s)).collect();
    for sh in new.sheets.iter().filter(|s| s.sync_id != 0) {
        let id = sh.sync_id;
        let Some(o) = olds.get(&id) else { continue };
        if Arc::ptr_eq(o, sh) {
            continue;
        }
        for at in o.cells.diff_with(&sh.cells, &|a, b| cell_same(old, a, new, b)) {
            ops.push(Op::Cell { s: id, r: at.row, c: at.col, cell: sh.cells.get(at).map(|c| wire_cell(new, c)) });
        }
        for (is_row, om, nm) in [(true, &o.rows, &sh.rows), (false, &o.cols, &sh.cols)] {
            let keys: BTreeSet<u32> = om.keys().chain(nm.keys()).copied().collect();
            for i in keys {
                let ol = om.get(&i).and_then(|l| wire_line(old, l, is_row));
                let nl = nm.get(&i).and_then(|l| wire_line(new, l, is_row));
                if ol != nl {
                    ops.push(if is_row { Op::Row { s: id, i, line: nl } } else { Op::Col { s: id, i, line: nl } });
                }
            }
        }
    }
    ops
}

/// The cells and rows an application touched, by sheet index.
#[derive(Default)]
struct Touched {
    cells: Vec<(usize, CellRef)>,
    rows: Vec<(usize, u32)>,
}

fn line_info(wb: &mut Workbook, l: &WireLine) -> LineInfo {
    LineInfo {
        size: l.size,
        hidden: l.hidden,
        outline: l.outline,
        collapsed: l.collapsed,
        custom: l.custom,
        style: l.style.clone().map(|s| wb.styles.intern(s)),
    }
}

/// Writes `ops` into `wb`. Ops for a sheet the workbook doesn't have, or outside the grid, are
/// dropped (the stream is untrusted).
fn apply_ops<'a>(wb: &mut Workbook, ops: impl IntoIterator<Item = &'a Op>) -> Touched {
    let index: HashMap<SheetId, usize> = wb.sheets.iter().enumerate().filter(|(_, s)| s.sync_id != 0).map(|(i, s)| (s.sync_id, i)).collect();
    let mut t = Touched::default();
    for op in ops {
        match op {
            Op::Cell { s, r, c, cell } => {
                let (Some(&si), at) = (index.get(s), CellRef::new(*r, *c)) else { continue };
                if !at.is_valid() {
                    continue;
                }
                match cell {
                    Some(w) => {
                        let formula = w.formula.as_ref().map(|f| {
                            let mut p = Formula::new(&f.text);
                            p.array = f.array;
                            Arc::new(p)
                        });
                        let style = wb.styles.intern(w.style.clone());
                        let value = if formula.is_some() { Value::Empty } else { w.value.clone() };
                        if let Some(sh) = wb.sheet_mut(si) {
                            sh.set_cell(at, Cell { value, formula, style });
                        }
                    }
                    None => {
                        if let Some(sh) = wb.sheet_mut(si) {
                            sh.remove_cell(at);
                        }
                    }
                }
                t.cells.push((si, at));
                t.rows.push((si, at.row));
            }
            Op::Row { s, i, line } | Op::Col { s, i, line } => {
                let is_row = matches!(op, Op::Row { .. });
                let Some(&si) = index.get(s) else { continue };
                if *i >= if is_row { MAX_ROWS } else { MAX_COLS } {
                    continue;
                }
                let info = line.as_ref().map(|l| line_info(wb, l));
                if let Some(sh) = wb.sheet_mut(si) {
                    let map = if is_row { &mut sh.rows } else { &mut sh.cols };
                    match info {
                        Some(l) => {
                            map.insert(*i, l);
                        }
                        None => {
                            map.remove(i);
                        }
                    }
                }
                if is_row {
                    t.rows.push((si, *i));
                }
            }
        }
    }
    t
}

// ------------------------------------------------------------------ the document side

impl DocState {
    /// Starts simultaneous editing: gives the sheets their room ids (one per sheet, in order) and
    /// makes the current workbook the confirmed state. Errors when the count doesn't match.
    pub fn sync_enable(&mut self, ids: &[SheetId]) -> Result<(), String> {
        if ids.len() != self.wb.sheets.len() || ids.contains(&0) {
            return Err(format!("sheet id count mismatch: {} ids for {} sheets", ids.len(), self.wb.sheets.len()));
        }
        let clean = !self.is_dirty();
        let wb = Arc::make_mut(&mut self.wb);
        for (sh, id) in wb.sheets.iter_mut().zip(ids) {
            if sh.sync_id != *id {
                Arc::make_mut(sh).sync_id = *id;
            }
        }
        // History taken before the ids existed would bring the old (id-less) sheets back.
        self.undo.clear();
        self.redo.clear();
        if clean {
            self.saved = self.wb.clone();
        }
        self.sync = Some(Box::new(SyncState {
            confirmed: self.wb.clone(),
            last: self.wb.clone(),
            pending: VecDeque::new(),
            pending_keys: HashMap::new(),
            next_seq: 1,
            outbox: Vec::new(),
        }));
        Ok(())
    }

    pub fn sync_active(&self) -> bool {
        self.sync.is_some()
    }

    /// Finds what the local edits changed since the last call and queues it as one batch (the
    /// batches found so far are returned and must be sent, in order).
    pub fn sync_take_local(&mut self) -> Vec<Outgoing> {
        let Some(st) = self.sync.as_mut() else { return Vec::new() };
        if !Arc::ptr_eq(&st.last, &self.wb) {
            let ops = diff(&st.last, &self.wb);
            st.last = self.wb.clone();
            if !ops.is_empty() {
                let seq = st.next_seq;
                st.next_seq += 1;
                for op in &ops {
                    *st.pending_keys.entry(op.key()).or_insert(0) += 1;
                }
                st.pending.push_back((seq, ops.clone()));
                st.outbox.push((seq, ops));
            }
        }
        std::mem::take(&mut st.outbox)
    }

    /// Applies entries of the ordered stream. Local edits are diffed first, so none is lost
    /// under a remote op; the batches that diff found are returned to be sent. The calculation
    /// runs once for the whole slice. A document that was unchanged stays unchanged.
    pub fn sync_apply(&mut self, incoming: &[Incoming]) -> Result<Vec<Outgoing>, String> {
        let mut out = self.sync_take_local();
        let Some(mut st) = self.sync.take() else { return Err("simultaneous editing is not on".into()) };
        let clean = !self.is_dirty();
        let mut touched = Touched::default();
        let mut result = Ok(());
        for entry in incoming {
            let ops: Vec<Op> = match entry.own_seq {
                Some(seq) => match st.pending.front() {
                    Some((front, _)) if *front == seq => {
                        let (_, ops) = st.pending.pop_front().unwrap_or_default();
                        for op in &ops {
                            let k = op.key();
                            if let Some(n) = st.pending_keys.get_mut(&k) {
                                *n -= 1;
                                if *n == 0 {
                                    st.pending_keys.remove(&k);
                                }
                            }
                        }
                        apply_ops(Arc::make_mut(&mut st.confirmed), &ops);
                        continue;
                    }
                    _ => {
                        result = Err(format!("batch {seq} came back out of order"));
                        break;
                    }
                },
                None => entry.ops.clone(),
            };
            apply_ops(Arc::make_mut(&mut st.confirmed), &ops);
            // My unconfirmed ops on the same keys come later in the order: they stay.
            let live: Vec<&Op> = ops.iter().filter(|o| !st.pending_keys.contains_key(&o.key())).collect();
            if live.is_empty() {
                continue;
            }
            apply_ops(Arc::make_mut(&mut st.last), live.iter().copied());
            let t = apply_ops(Arc::make_mut(&mut self.wb), live.iter().copied());
            touched.cells.extend(t.cells);
            touched.rows.extend(t.rows);
        }
        if !touched.cells.is_empty() || !touched.rows.is_empty() {
            self.finish_remote(touched);
            // The workbook now has the remote content: the next diff starts from here.
            st.last = self.wb.clone();
            if clean {
                self.saved = self.wb.clone();
            }
        }
        self.sync = Some(st);
        result?;
        out.extend(self.sync_take_local());
        Ok(out)
    }

    /// Recalculates what the remote ops touched (once) and refits the rows.
    fn finish_remote(&mut self, mut t: Touched) {
        t.cells.sort_unstable();
        t.cells.dedup();
        t.rows.sort_unstable();
        t.rows.dedup();
        let wb = Arc::make_mut(&mut self.wb);
        self.calc.cells_changed(wb, &t.cells);
        for (si, row) in t.rows {
            crate::cmd::auto_row_height(wb, si, row);
        }
        self.revision += 1;
    }

    /// The confirmed workbook with its values calculated: what a saved copy is made from.
    pub fn sync_confirmed(&self) -> Option<Workbook> {
        let st = self.sync.as_ref()?;
        let mut wb = (*st.confirmed).clone();
        let mut calc = gridcraft_calc::Calc::new();
        calc.recalc_all(&mut wb);
        Some(wb)
    }

    /// Ops not yet ordered back.
    pub fn sync_pending(&self) -> usize {
        self.sync.as_ref().map_or(0, |s| s.pending.len())
    }
}
