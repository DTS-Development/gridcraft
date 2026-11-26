//! Simultaneous editing.
//!
//! The server orders every change; a client applies the ordered stream. Three kinds of op:
//!
//! * **Registers** (cell, row, column, sheet property): what an edit changed is found afterwards
//!   by comparing the workbook with the one last synced (so every edit path counts, not only
//!   [`crate::Session::execute`]): one op per changed key holding the *resolved* new content (a
//!   `Style`, not a workbook-local `StyleId`; no calculated values, which every client derives
//!   itself). The last op in server order wins. A client keeps its own unconfirmed ops on top: a
//!   remote op on a key it has an unconfirmed op on is applied to the confirmed model only.
//! * **Lines** (insert/delete rows or columns): the command is replayed by every client (the
//!   formulas of the whole workbook are rewritten by the same code), and the unconfirmed local ops
//!   are transformed over it (and it over them): see `sync_xform.rs`.
//! * **Sheet list** (add, delete, move): by sheet id and an anchor sheet, never by index. The
//!   order is rebuilt from the confirmed order plus the unconfirmed sheet ops, so two people
//!   adding after the same sheet end in the same order. A sheet's own cells follow as registers.
//!
//! Other structural commands (move columns, insert cells, sort, paste…) travel as the cell
//! registers they changed: they converge, but formulas elsewhere that point into the moved cells
//! are not rewritten in a concurrent edit. Not here yet: object lists (tables, charts, merges,
//! conditional formats…), defined names, and an undo that leaves other people's cells alone;
//! snapshot undo restores whole workbooks, so a document in sync mode must not offer it.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use gridcraft_core::{CellRef, MAX_COLS, MAX_ROWS, RangeRef, Value};
use gridcraft_formula::adjust::Axis;
use gridcraft_model::{Cell, Color, Formula, LineInfo, Sheet, Style, Visibility, Workbook};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::DocState;

/// A sheet's identity in the room.
pub type SheetId = u64;

/// The sheet a workbook keeps when every sheet was deleted (two people deleting the last two at
/// the same time): never sent, and gone as soon as a sheet is added.
pub const FALLBACK: SheetId = u64::MAX;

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

/// A document-level sheet setting (shared by everyone). Zoom, scroll position, selection and the
/// view mode are per person and never travel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SheetProp {
    Name(String),
    Freeze(Option<(u32, u32)>),
    TabColor(Option<Color>),
    Visibility(Visibility),
    Gridlines(bool),
    Headings(bool),
    Formulas(bool),
    Zeros(bool),
    Rtl(bool),
    ColWidth(f32),
    RowHeight(f32),
}

impl SheetProp {
    fn slot(&self) -> u8 {
        match self {
            SheetProp::Name(_) => 0,
            SheetProp::Freeze(_) => 1,
            SheetProp::TabColor(_) => 2,
            SheetProp::Visibility(_) => 3,
            SheetProp::Gridlines(_) => 4,
            SheetProp::Headings(_) => 5,
            SheetProp::Formulas(_) => 6,
            SheetProp::Zeros(_) => 7,
            SheetProp::Rtl(_) => 8,
            SheetProp::ColWidth(_) => 9,
            SheetProp::RowHeight(_) => 10,
        }
    }
    fn read(sh: &Sheet) -> Vec<SheetProp> {
        vec![
            SheetProp::Name(sh.name.clone()),
            SheetProp::Freeze(sh.freeze),
            SheetProp::TabColor(sh.tab_color),
            SheetProp::Visibility(sh.visibility),
            SheetProp::Gridlines(sh.show_gridlines),
            SheetProp::Headings(sh.show_headings),
            SheetProp::Formulas(sh.show_formulas),
            SheetProp::Zeros(sh.show_zeros),
            SheetProp::Rtl(sh.right_to_left),
            SheetProp::ColWidth(sh.default_col_width),
            SheetProp::RowHeight(sh.default_row_height),
        ]
    }
    fn write(&self, sh: &mut Sheet) {
        match self {
            SheetProp::Name(v) => sh.name = v.clone(),
            SheetProp::Freeze(v) => sh.freeze = *v,
            SheetProp::TabColor(v) => sh.tab_color = *v,
            SheetProp::Visibility(v) => sh.visibility = *v,
            SheetProp::Gridlines(v) => sh.show_gridlines = *v,
            SheetProp::Headings(v) => sh.show_headings = *v,
            SheetProp::Formulas(v) => sh.show_formulas = *v,
            SheetProp::Zeros(v) => sh.show_zeros = *v,
            SheetProp::Rtl(v) => sh.right_to_left = *v,
            SheetProp::ColWidth(v) => sh.default_col_width = *v,
            SheetProp::RowHeight(v) => sh.default_row_height = *v,
        }
    }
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
    Prop {
        s: SheetId,
        p: SheetProp,
    },
    /// Insert (or delete) `count` rows (or columns) at `at`.
    Lines {
        s: SheetId,
        rows: bool,
        at: u32,
        count: u32,
        insert: bool,
    },
    /// A new sheet after `after` (`None` = first). `shell` is the sheet without its cells, rows
    /// and columns, which follow as registers.
    SheetAdd {
        id: SheetId,
        after: Option<SheetId>,
        shell: Json,
    },
    SheetDelete {
        id: SheetId,
    },
    SheetMove {
        id: SheetId,
        after: Option<SheetId>,
    },
}

/// What a register op writes: two ops with the same key are in conflict, the later one wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Cell(SheetId, u32, u32),
    Row(SheetId, u32),
    Col(SheetId, u32),
    Prop(SheetId, u8),
}

impl Op {
    /// The register an op writes, `None` for structure.
    pub fn key(&self) -> Option<Key> {
        match self {
            Op::Cell { s, r, c, .. } => Some(Key::Cell(*s, *r, *c)),
            Op::Row { s, i, .. } => Some(Key::Row(*s, *i)),
            Op::Col { s, i, .. } => Some(Key::Col(*s, *i)),
            Op::Prop { s, p } => Some(Key::Prop(*s, p.slot())),
            _ => None,
        }
    }
    fn is_list(&self) -> bool {
        matches!(self, Op::SheetAdd { .. } | Op::SheetDelete { .. } | Op::SheetMove { .. })
    }
}

/// One entry of the ordered stream. `rev` is its place in the order, `base_rev` the last entry
/// its author had applied when it sent it (the entries between are what it did not know of).
/// `own_seq` is set when the entry is this client's own batch coming back (its ops are then the
/// local, already transformed ones; `ops` is ignored).
#[derive(Clone, Debug)]
pub struct Incoming {
    pub rev: u64,
    pub base_rev: u64,
    pub own_seq: Option<u64>,
    pub ops: Vec<Op>,
}

/// A batch to send. At most one is on its way at a time: the next goes out when this one is
/// ordered back, so the server never has to know what an author had seen of its own batches.
#[derive(Clone, Debug)]
pub struct Outgoing {
    pub seq: u64,
    pub base_rev: u64,
    pub ops: Vec<Op>,
}

/// How many ordered entries a client keeps to transform late arrivals over (an author that is
/// further behind than this must start again from a saved copy).
pub const HISTORY: usize = 4096;

#[derive(Clone, Debug)]
pub struct SyncState {
    /// The server's state as of the last entry applied: what a saved copy is made from.
    confirmed: Box<DocState>,
    /// The local workbook as of the last diff: the base of the next one.
    last: Arc<Workbook>,
    /// The batch on its way, and the ops made since (sent when the first comes back).
    inflight: Option<Outgoing>,
    buffer: Vec<Op>,
    next_seq: u64,
    /// The rev of the last entry applied.
    applied_rev: u64,
    /// The ordered entries as they apply to the confirmed state, newest last.
    history: VecDeque<(u64, Vec<Op>)>,
    /// Structural ops the commands that just ran report (see [`DocState::sync_log_lines`]).
    struct_log: Vec<Op>,
    /// The next sheet id this client may hand out (its leased range).
    next_id: u64,
    /// Names of deleted sheets: an entry still on its way may hold formulas that point at one.
    graveyard: HashMap<SheetId, String>,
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

fn sheet_ids(wb: &Workbook) -> Vec<SheetId> {
    wb.sheets.iter().map(|s| s.sync_id).filter(|id| *id != 0 && *id != FALLBACK).collect()
}

/// The sheet order after one sheet-list op, on ids alone (the same rule rebuilds a local order
/// from the confirmed one plus the unconfirmed ops).
pub(crate) fn order_apply(order: &mut Vec<SheetId>, op: &Op) {
    let place = |order: &mut Vec<SheetId>, id: SheetId, after: Option<SheetId>| {
        let at = match after {
            None => 0,
            Some(a) => order.iter().position(|x| *x == a).map_or(order.len(), |p| p + 1),
        };
        order.insert(at, id);
    };
    match op {
        Op::SheetAdd { id, after, .. } if !order.contains(id) => place(order, *id, *after),
        Op::SheetDelete { id } if order.len() > 1 => order.retain(|x| x != id),
        Op::SheetMove { id, after } if order.contains(id) && *after != Some(*id) => {
            order.retain(|x| x != id);
            place(order, *id, *after);
        }
        _ => {}
    }
}

fn diff_sheet(old: &Workbook, o: &Sheet, new: &Workbook, sh: &Sheet, ops: &mut Vec<Op>) {
    let id = sh.sync_id;
    for (a, b) in SheetProp::read(o).into_iter().zip(SheetProp::read(sh)) {
        if a != b {
            ops.push(Op::Prop { s: id, p: b });
        }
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

/// The sheet without what travels as registers.
fn shell_of(sh: &Sheet) -> Json {
    let mut s = Sheet::new(sh.name.clone());
    s.name = sh.name.clone();
    let mut copy = sh.clone();
    copy.cells = s.cells;
    copy.rows.clear();
    copy.cols.clear();
    serde_json::to_value(&copy).unwrap_or(Json::Null)
}

/// What changed between `old` and `new`, as ops: sheets added, deleted and moved first, then the
/// registers of every sheet. Sheets are matched by their sync id (unnumbered sheets are skipped).
pub fn diff(old: &Workbook, new: &Workbook) -> Vec<Op> {
    let mut ops = Vec::new();
    let (old_ids, new_ids) = (sheet_ids(old), sheet_ids(new));
    for id in old_ids.iter().filter(|i| !new_ids.contains(i)) {
        ops.push(Op::SheetDelete { id: *id });
    }
    let mut order: Vec<SheetId> = old_ids.iter().copied().filter(|i| new_ids.contains(i)).collect();
    for (k, id) in new_ids.iter().enumerate() {
        if old_ids.contains(id) {
            continue;
        }
        let after = k.checked_sub(1).map(|p| new_ids[p]);
        if let Some(sh) = new.sheets.iter().find(|s| s.sync_id == *id) {
            let op = Op::SheetAdd { id: *id, after, shell: shell_of(sh) };
            order_apply(&mut order, &op);
            ops.push(op);
        }
    }
    for (k, id) in new_ids.iter().enumerate() {
        if order.get(k) != Some(id) {
            let op = Op::SheetMove { id: *id, after: k.checked_sub(1).map(|p| new_ids[p]) };
            order_apply(&mut order, &op);
            ops.push(op);
        }
    }
    let olds: HashMap<SheetId, &Arc<Sheet>> = old.sheets.iter().filter(|s| s.sync_id != 0 && s.sync_id != FALLBACK).map(|s| (s.sync_id, s)).collect();
    for sh in new.sheets.iter().filter(|s| s.sync_id != 0 && s.sync_id != FALLBACK) {
        match olds.get(&sh.sync_id) {
            Some(o) if Arc::ptr_eq(o, sh) => {}
            Some(o) => diff_sheet(old, o, new, sh, &mut ops),
            None => {
                let mut empty = Sheet::new(sh.name.clone());
                empty.sync_id = sh.sync_id;
                // The name travels with the shell; a new sheet's other settings too.
                empty.name = sh.name.clone();
                diff_sheet(old, &empty, new, sh, &mut ops);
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

/// Writes register ops into `wb`. Ops for a sheet the workbook doesn't have, or outside the grid,
/// are dropped (the stream is untrusted).
fn apply_registers<'a>(wb: &mut Workbook, ops: impl IntoIterator<Item = &'a Op>, t: &mut Touched) {
    let index: HashMap<SheetId, usize> = wb.sheets.iter().enumerate().filter(|(_, s)| s.sync_id != 0).map(|(i, s)| (s.sync_id, i)).collect();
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
            Op::Prop { s, p } => {
                if let Some(&si) = index.get(s)
                    && let Some(sh) = wb.sheet_mut(si)
                {
                    p.write(sh);
                }
            }
            _ => {}
        }
    }
}

/// Adds, removes or moves a sheet of `wb`.
fn apply_list_op(wb: &mut Workbook, op: &Op) {
    let mut order = sheet_ids(wb);
    order_apply(&mut order, op);
    match op {
        Op::SheetAdd { id, shell, .. } => {
            if wb.sheets.iter().any(|s| s.sync_id == *id) {
                return;
            }
            wb.sheets.retain(|s| s.sync_id != FALLBACK);
            if let Ok(mut sh) = serde_json::from_value::<Sheet>(shell.clone()) {
                sh.sync_id = *id;
                wb.sheets.push(Arc::new(sh));
            }
        }
        Op::SheetDelete { id } => {
            if let Some(at) = wb.sheets.iter().position(|s| s.sync_id == *id) {
                // Formulas of the sheets left that point at it become #REF!, as when the sheet is
                // deleted by hand (the deleter's own diff only covers the formulas it knew of).
                let name = wb.sheets[at].name.clone();
                let order: Vec<String> = wb.sheets.iter().map(|s| s.name.clone()).collect();
                wb.sheets.remove(at);
                for sh in wb.sheets.iter_mut() {
                    let keys: Vec<(CellRef, Arc<gridcraft_model::Formula>)> =
                        sh.cells.iter().filter_map(|(c, x)| x.formula.clone().map(|f| (c, f))).collect();
                    if keys.is_empty() {
                        continue;
                    }
                    let sh = Arc::make_mut(sh);
                    for (c, f) in keys {
                        if let Some(e) = f.expr() {
                            let ne = gridcraft_formula::adjust::delete_sheet(e.clone(), &name, &order);
                            if ne != e
                                && let Some(cell) = sh.cells.get_mut(c)
                            {
                                cell.formula = Some(Arc::new(gridcraft_model::Formula::from_expr(ne)));
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    reorder(wb, &order);
    if wb.sheets.is_empty() {
        let mut sh = Sheet::new("Sheet1".to_string());
        sh.sync_id = FALLBACK;
        wb.sheets.push(Arc::new(sh));
        wb.active_sheet = 0;
    }
}

/// Puts the sheets of `wb` in `order` (sheets not named go last, in their old order).
/// Takes the fallback sheet away once a real sheet exists.
fn drop_fallback(wb: &mut Workbook) {
    if wb.sheets.len() > 1 && wb.sheets.iter().any(|s| s.sync_id == FALLBACK) {
        wb.sheets.retain(|s| s.sync_id != FALLBACK);
        wb.active_sheet = wb.active_sheet.min(wb.sheets.len() - 1);
    }
}

fn reorder(wb: &mut Workbook, order: &[SheetId]) {
    wb.sheets.sort_by_key(|s| order.iter().position(|x| *x == s.sync_id).unwrap_or(usize::MAX));
}

/// Applies `ops` to a document: register ops except those flagged in `skip` (parallel to `ops`); `Lines` and the sheet
/// list through the same code the commands use. One calculation for the whole slice.
fn apply_to_doc(d: &mut DocState, ops: &[Op], skip: &[bool]) -> bool {
    let active_id = d.wb.sheets.get(d.wb.active_sheet).map(|s| s.sync_id);
    let mut t = Touched::default();
    let (mut structural, mut changed) = (false, false);
    let mut run: Vec<&Op> = Vec::new();
    let flush = |d: &mut DocState, run: &mut Vec<&Op>, t: &mut Touched| {
        if !run.is_empty() {
            apply_registers(Arc::make_mut(&mut d.wb), run.drain(..), t);
        }
    };
    for (n, op) in ops.iter().enumerate() {
        match op {
            Op::Cell { .. } | Op::Row { .. } | Op::Col { .. } | Op::Prop { .. } => {
                if skip.get(n).copied().unwrap_or(false) {
                    continue;
                }
                run.push(op);
                changed = true;
            }
            Op::Lines { s, rows, at, count, insert } => {
                flush(d, &mut run, &mut t);
                let Some(si) = d.wb.sheets.iter().position(|x| x.sync_id == *s) else { continue };
                let (axis, limit) = if *rows { (Axis::Rows, MAX_ROWS) } else { (Axis::Cols, MAX_COLS) };
                if *count == 0 || *at >= limit || at.checked_add(*count).is_none_or(|e| e > limit) {
                    continue;
                }
                let r = crate::cmd::commit(d, |cx| {
                    if *insert {
                        crate::cmd::sheet::insert_lines_core(cx, si, axis, *at, *count)?;
                    } else {
                        crate::cmd::sheet::delete_lines_core(cx, si, axis, *at, *count)?;
                    }
                    crate::tables::sync_headers(cx);
                    Ok(())
                });
                if let Err(e) = r {
                    log::warn!("sync: a replayed line edit failed: {e}");
                }
                structural = true;
                changed = true;
            }
            Op::SheetAdd { .. } | Op::SheetDelete { .. } | Op::SheetMove { .. } => {
                flush(d, &mut run, &mut t);
                apply_list_op(Arc::make_mut(&mut d.wb), op);
                structural = true;
                changed = true;
            }
        }
    }
    flush(d, &mut run, &mut t);
    if !changed {
        return false;
    }
    t.cells.sort_unstable();
    t.cells.dedup();
    t.rows.sort_unstable();
    t.rows.dedup();
    let wb = Arc::make_mut(&mut d.wb);
    drop_fallback(wb);
    if let Some(i) = active_id.and_then(|id| wb.sheets.iter().position(|s| s.sync_id == id)) {
        wb.active_sheet = i;
    } else {
        wb.active_sheet = wb.active_sheet.min(wb.sheets.len().saturating_sub(1));
    }
    if structural {
        d.calc.recalc_all(wb);
        d.sheet_selections.clear();
    } else {
        d.calc.cells_changed(wb, &t.cells);
    }
    for (si, row) in t.rows {
        crate::cmd::auto_row_height(wb, si, row);
    }
    d.revision += 1;
    true
}

// ------------------------------------------------------------------ the document side

impl DocState {
    /// Starts simultaneous editing: gives the sheets their room ids (one per sheet, in order) and
    /// makes the current workbook the confirmed state as of `rev`. `id_base` is the first id this
    /// client may give a sheet it creates. Errors when the count doesn't match.
    pub fn sync_enable(&mut self, ids: &[SheetId], id_base: SheetId, rev: u64) -> Result<(), String> {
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
        let confirmed = Box::new(DocState { sync: None, ..self.clone() });
        self.sync = Some(Box::new(SyncState {
            confirmed,
            last: self.wb.clone(),
            inflight: None,
            buffer: Vec::new(),
            next_seq: 1,
            applied_rev: rev,
            history: VecDeque::new(),
            struct_log: Vec::new(),
            next_id: id_base.max(1),
            graveyard: HashMap::new(),
        }));
        Ok(())
    }

    pub fn sync_active(&self) -> bool {
        self.sync.is_some()
    }

    /// A command just inserted or deleted lines (rows when `rows`): reported so the other clients
    /// replay it instead of seeing every moved cell.
    pub(crate) fn sync_log_lines(&mut self, sheet: usize, rows: bool, at: u32, count: u32, insert: bool) {
        let s = self.wb.sheets.get(sheet).map_or(0, |s| s.sync_id);
        if let Some(st) = self.sync.as_mut()
            && s != 0
        {
            st.struct_log.push(Op::Lines { s, rows, at, count, insert });
        }
    }

    fn queue(st: &mut SyncState, ops: Vec<Op>) {
        st.buffer.extend(ops);
    }

    /// Finds what the local edits changed since the last call. The result is a batch to send when
    /// none is on its way (else it waits, and goes out when the one on its way is ordered back).
    pub fn sync_take_local(&mut self) -> Vec<Outgoing> {
        self.sync_collect();
        let Some(st) = self.sync.as_mut() else { return Vec::new() };
        if st.inflight.is_none() && !st.buffer.is_empty() {
            let out = Outgoing { seq: st.next_seq, base_rev: st.applied_rev, ops: std::mem::take(&mut st.buffer) };
            st.next_seq += 1;
            st.inflight = Some(out.clone());
            return vec![out];
        }
        Vec::new()
    }

    /// [`sync_take_local`](Self::sync_take_local) without sending: the diff of what runs before
    /// and after every command.
    pub(crate) fn sync_collect(&mut self) {
        let Some(st) = self.sync.as_mut() else { return };
        if !st.struct_log.is_empty() {
            // A structural command ran: its effect is exactly these ops, not a diff.
            let ops = std::mem::take(&mut st.struct_log);
            Self::queue(st, ops);
            st.last = self.wb.clone();
            return;
        }
        // Sheets without an id (new, or a copy: a copy is given id 0 by its command) get one.
        if self.wb.sheets.iter().any(|s| s.sync_id == 0) {
            let wb = Arc::make_mut(&mut self.wb);
            for sh in wb.sheets.iter_mut().filter(|s| s.sync_id == 0) {
                Arc::make_mut(sh).sync_id = st.next_id;
                st.next_id += 1;
            }
        }
        if self.wb.sheets.len() > 1 && self.wb.sheets.iter().any(|s| s.sync_id == FALLBACK) {
            drop_fallback(Arc::make_mut(&mut self.wb));
        }
        if !Arc::ptr_eq(&st.last, &self.wb) {
            let ops = diff(&st.last, &self.wb);
            st.last = self.wb.clone();
            if !ops.is_empty() {
                Self::queue(st, ops);
            }
        }
    }

    /// Applies entries of the ordered stream. Local edits are diffed first, so none is lost
    /// under a remote op. An entry from someone else is first transformed over the entries it
    /// did not know of (the ones after its `base_rev`), which gives it its place in the order
    /// the same way on every client; then over my unconfirmed ops (and they over it) before it
    /// is applied to the local workbook. The calculation runs once per run of ops. A document
    /// that was unchanged stays unchanged. Returns the batch to send next, if any.
    pub fn sync_apply(&mut self, incoming: &[Incoming]) -> Result<Vec<Outgoing>, String> {
        self.sync_collect();
        let Some(mut st) = self.sync.take() else { return Err("simultaneous editing is not on".into()) };
        let clean = !self.is_dirty();
        let mut result = Ok(());
        let mut changed = false;
        let mut list_touched = false;
        for entry in incoming {
            if entry.rev <= st.applied_rev {
                continue; // a replay
            }
            let canonical: Vec<Op> = match entry.own_seq {
                Some(seq) => {
                    let Some(done) = st.inflight.take_if(|o| o.seq == seq) else {
                        result = Err(format!("batch {seq} came back out of order"));
                        break;
                    };
                    done.ops
                }
                None => {
                    let mut names: HashMap<SheetId, String> = st.graveyard.clone();
                    names.extend(st.confirmed.wb.sheets.iter().map(|s| (s.sync_id, s.name.clone())));
                    // Sheets my unconfirmed ops add or rename: formulas of mine may be on them.
                    for op in st.inflight.iter().flat_map(|o| o.ops.iter()).chain(st.buffer.iter()) {
                        note_name(&mut names, op);
                    }
                    for op in &entry.ops {
                        note_name(&mut names, op);
                    }
                    // The entries its author had not seen.
                    let first = st.history.iter().position(|(r, _)| *r > entry.base_rev);
                    if st.history.front().is_some_and(|(r, _)| *r > entry.base_rev + 1) {
                        result = Err(format!("rev {} is based on rev {}, older than the history kept", entry.rev, entry.base_rev));
                        break;
                    }
                    let unseen: Vec<Op> = first.map(|i| st.history.iter().skip(i).flat_map(|(_, o)| o.iter().cloned()).collect()).unwrap_or_default();
                    let (_, mine) = crate::sync_xform::transform_seq(unseen, entry.ops.clone(), &names);
                    // Over my unconfirmed ops: it lands after them, they after it. One remote op at
                    // a time, so each is compared with my pending ops in its own coordinates (a
                    // row inserted earlier in the same entry moves what comes after it).
                    let mut remote: Vec<Op> = Vec::new();
                    let mut skip: Vec<bool> = Vec::new();
                    let mut keys = pending_key_set(&st);
                    let pend_struct = st
                        .inflight
                        .iter()
                        .flat_map(|o| o.ops.iter())
                        .chain(st.buffer.iter())
                        .any(|o| matches!(o, Op::Lines { .. } | Op::SheetDelete { .. }));
                    for op in &mine {
                        // Sheets this very entry adds or renames have names the formulas after
                        // them in it may point at.
                        note_name(&mut names, op);
                        let moves_pending = matches!(op, Op::Lines { .. } | Op::SheetDelete { .. });
                        let transform = moves_pending || pend_struct;
                        // With no line edit on either side the registers are the same on both
                        // (a set lookup); otherwise the transformation settles who wins (it also
                        // moves the register to where the other side's edits put it).
                        let skipped = !transform && op.key().is_some_and(|k| keys.contains(&k));
                        let mut piece = vec![op.clone()];
                        if transform {
                            let mut batches: Vec<&mut Vec<Op>> = Vec::new();
                            if let Some(inf) = st.inflight.as_mut() {
                                batches.push(&mut inf.ops);
                            }
                            batches.push(&mut st.buffer);
                            for batch in batches {
                                let (p2, b2) = crate::sync_xform::transform_seq(piece, std::mem::take(batch), &names);
                                piece = p2;
                                *batch = b2;
                            }
                        }
                        skip.extend(std::iter::repeat_n(skipped, piece.len()));
                        remote.extend(piece);
                        if moves_pending {
                            keys = pending_key_set(&st);
                        }
                    }
                    if apply_to_doc(self, &remote, &skip) {
                        changed = true;
                    }
                    list_touched |= remote.iter().any(Op::is_list);
                    mine
                }
            };
            for op in &canonical {
                if let Op::SheetDelete { id } = op
                    && let Some(sh) = st.confirmed.wb.sheets.iter().find(|s| s.sync_id == *id)
                {
                    st.graveyard.insert(*id, sh.name.clone());
                }
            }
            apply_to_doc(&mut st.confirmed, &canonical, &[]);
            if entry.own_seq.is_some() {
                list_touched |= canonical.iter().any(Op::is_list);
            }
            st.applied_rev = entry.rev;
            st.history.push_back((entry.rev, canonical));
            while st.history.len() > HISTORY {
                st.history.pop_front();
            }
        }
        if list_touched {
            // Two people adding after the same sheet: the order is the confirmed one with my
            // unconfirmed sheet ops replayed on it (and after my own batch is confirmed, it
            // is the confirmed one).
            let mut order = sheet_ids(&st.confirmed.wb);
            for op in st.inflight.iter().flat_map(|o| o.ops.iter()).chain(st.buffer.iter()).filter(|o| o.is_list()) {
                order_apply(&mut order, op);
            }
            let active_id = self.wb.sheets.get(self.wb.active_sheet).map(|s| s.sync_id);
            if sheet_ids(&self.wb) != order {
                let wb = Arc::make_mut(&mut self.wb);
                reorder(wb, &order);
                if let Some(i) = active_id.and_then(|id| wb.sheets.iter().position(|s| s.sync_id == id)) {
                    wb.active_sheet = i;
                }
                changed = true;
            }
        }
        if result.is_ok() && st.inflight.is_none() && st.buffer.is_empty() && !incoming.is_empty() {
            // Nothing of mine is on its way: the workbook is what the server has. Edits that were
            // transformed over each other in a different order (the ranges of a formula after a
            // delete and an insert that crossed) can differ in their effect; the ordered result wins.
            let ops = diff(&self.wb, &st.confirmed.wb);
            if !ops.is_empty() && apply_to_doc(self, &ops, &[]) {
                changed = true;
            }
        }
        if changed {
            // The workbook now has the remote content: the next diff starts from here.
            st.last = self.wb.clone();
            if clean {
                self.saved = self.wb.clone();
            }
        }
        self.sync = Some(st);
        result?;
        Ok(self.sync_take_local())
    }

    /// The confirmed workbook with its values calculated: what a saved copy is made from.
    pub fn sync_confirmed(&self) -> Option<Workbook> {
        let st = self.sync.as_ref()?;
        let mut wb = (*st.confirmed.wb).clone();
        let mut calc = gridcraft_calc::Calc::new();
        calc.recalc_all(&mut wb);
        Some(wb)
    }

    /// Batches not yet ordered back (the one on its way, and what waits behind it).
    pub fn sync_pending(&self) -> usize {
        self.sync.as_ref().map_or(0, |s| usize::from(s.inflight.is_some()) + usize::from(!s.buffer.is_empty()))
    }

    /// The rev of the last entry applied.
    pub fn sync_rev(&self) -> u64 {
        self.sync.as_ref().map_or(0, |s| s.applied_rev)
    }
}

/// Keeps `names` (sheet id to name) up to date with a sheet added or renamed by `op`.
fn note_name(names: &mut HashMap<SheetId, String>, op: &Op) {
    match op {
        Op::SheetAdd { id, shell, .. } => {
            if let Some(n) = shell.get("name").and_then(Json::as_str) {
                names.insert(*id, n.to_string());
            }
        }
        Op::Prop { s, p: SheetProp::Name(n) } => {
            names.insert(*s, n.clone());
        }
        _ => {}
    }
}

/// The keys of the registers my unconfirmed ops write.
fn pending_key_set(st: &SyncState) -> std::collections::HashSet<Key> {
    st.inflight.iter().flat_map(|o| o.ops.iter()).chain(st.buffer.iter()).filter_map(Op::key).collect()
}

impl crate::Session {
    /// A command inserted or deleted lines of sheet `sheet` of the active document.
    pub(crate) fn sync_log_lines(&mut self, sheet: usize, axis: Axis, at: u32, count: u32, insert: bool) {
        if let Ok(d) = self.doc_mut() {
            d.sync_log_lines(sheet, axis == Axis::Rows, at, count, insert);
        }
    }
}
